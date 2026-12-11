//! The online mode. Story is the default: the mod stays off the network.
//! [`go_online`] joins the configured server and remembers where the player
//! was in story; [`go_story`] leaves (the others see the player go) and
//! puts the player back there. Either can happen at any time.
//!
//! While online, the tick hands over the player's state each frame
//! ([`publish`]); the network thread sends the latest about 20 times a
//! second and reports the other players, logged once a second each.

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU16, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use larp_online_net::client::{self, Client, Event};
use larp_online_net::proto::{LocalState, MissionPhase, PROLOGUE_PROGRAM, State, VehicleState, WorldState};

use crate::config::Settings;
use crate::log;

/// The local player's latest state and when the tick saw it.
static LOCAL: Mutex<Option<(LocalState, Instant)>> = Mutex::new(None);
static PROFILE: Mutex<ProfileState> = Mutex::new(ProfileState::Disabled);
const PLAYER_STATE_LIFETIME: Duration = Duration::from_secs(1);

#[derive(Default)]
struct MissionSync {
    host: u16,
    sent_phase: Option<MissionPhase>,
    missing_once: bool,
    revision: u32,
    host_phase: Option<MissionPhase>,
    reported_phase: Option<MissionPhase>,
}

static MISSION: std::sync::LazyLock<Mutex<MissionSync>> =
    std::sync::LazyLock::new(|| Mutex::new(MissionSync::default()));
static LOCAL_PROLOGUE: AtomicBool = AtomicBool::new(false);

pub(crate) fn local_prologue_active() -> bool {
    LOCAL_PROLOGUE.load(Ordering::Acquire)
}

/// Called from the game thread each frame with the player's state.
pub fn publish(state: LocalState) {
    if let Ok(mut l) = LOCAL.try_lock() {
        *l = Some((state, Instant::now()));
    }
}

/// The state to send: none if the tick has not run for a second (loading,
/// menus), so others don't see a frozen player as present.
fn local() -> Option<LocalState> {
    let profile = PROFILE.lock().ok()?;
    if matches!(*profile, ProfileState::Restoring(_)) {
        return None;
    }
    let l = LOCAL.lock().ok()?;
    let (mut s, at) = (*l)?;
    s.save_checkpoint &= matches!(*profile, ProfileState::Writable);
    s.save_checkpoint &= !local_prologue_active();
    (at.elapsed() < PLAYER_STATE_LIFETIME).then_some(s)
}

/// Render delay behind the latest network time for smooth 20 Hz -> frame-rate interpolation.
const INTERP_DELAY: Duration = Duration::from_millis(100);
const MAX_SNAPSHOTS: usize = 16;

#[derive(Clone, Copy)]
struct TimedState {
    state: State,
    at: Instant,
}

struct Peer {
    name: String,
    latest: Option<State>,
    snapshots: VecDeque<TimedState>,
    logged: Option<[f32; 3]>,
}

impl Peer {
    fn record_state(&mut self, state: State, at: Instant) {
        if self.latest.is_some_and(|last| !state.is_newer_than(&last)) {
            return;
        }

        if self.snapshots.back().is_some_and(|last| {
            at.duration_since(last.at) >= PLAYER_STATE_LIFETIME
        }) {
            self.snapshots.clear();
        }
        if self.snapshots.len() == MAX_SNAPSHOTS {
            self.snapshots.pop_front();
        }
        self.latest = Some(state);
        self.snapshots.push_back(TimedState { state, at });
    }
}

static PEERS: Mutex<Option<HashMap<u16, Peer>>> = Mutex::new(None);

fn on_event(e: Event, has_profile_key: bool) {
    let mut peers = PEERS.lock().unwrap_or_else(|e| e.into_inner());
    let peers = peers.get_or_insert_with(HashMap::new);
    match e {
        Event::Connecting(addr) => {
            log::line(&format!("online: connecting to {addr}"));
            crate::overlay::set_connection("Connecting", Some(&addr.to_string()));
        }
        Event::Connected { id, fingerprint, pinned } => {
            *LOCAL.lock().unwrap_or_else(|e| e.into_inner()) = None;
            *PROFILE.lock().unwrap_or_else(|e| e.into_inner()) = if has_profile_key {
                ProfileState::Writable
            } else {
                ProfileState::Disabled
            };
            MY_ID.store(id, Ordering::Release);
            peers.clear();
            log::line(&format!("online: connected as player {id}"));
            if !pinned {
                log::line(&format!("online: server fingerprint {fingerprint} (not pinned: add it to larp_online.ini)"));
            }
            crate::world::on_connected();
            crate::overlay::set_connection(&format!("Online (#{id})"), None);
            crate::overlay::push_notice(&format!("Connected as player #{id}"));
            crate::overlay::set_peers(&[]);
        }
        Event::ProfilePosition(position) => {
            *PROFILE.lock().unwrap_or_else(|e| e.into_inner()) = ProfileState::Restoring(ProfileRestore::new(position));
            log::line("profile: waiting for free roam to resume online position");
        }
        Event::Joined { id, name } => {
            log::line(&format!("online: {name:?} (player {id}) is here"));
            crate::overlay::push_notice(&format!("{name} joined"));
            peers.insert(id, Peer { name, latest: None, snapshots: VecDeque::with_capacity(MAX_SNAPSHOTS), logged: None });
            let list: Vec<(u16, String)> = peers.iter().map(|(&pid, p)| (pid, p.name.clone())).collect();
            crate::overlay::set_peers(&list);
        }
        Event::Left { id } => {
            crate::secrets::on_peer_left(id);
            let name = peers.remove(&id).map(|p| p.name).unwrap_or_default();
            log::line(&format!("online: {name:?} (player {id}) left"));
            if !name.is_empty() {
                crate::overlay::push_notice(&format!("{name} left"));
            }
            let list: Vec<(u16, String)> = peers.iter().map(|(&pid, p)| (pid, p.name.clone())).collect();
            crate::overlay::set_peers(&list);
        }
        Event::Chat { id, name, text } => {
            log::line(&format!("chat: {name:?} (player {id}): {text:?}"));
            if id == 0 && name == "race" {
                crate::overlay::push_notice(&text);
            } else {
                crate::overlay::push_chat(&name, id, &text);
            }
        }
        Event::World(world) => {
            crate::world::on_remote_world(world);
        }
        Event::Door { hash, open } => {
            crate::native::queue_server_door(hash, open);
        }
        Event::AmbientSource(id) => crate::puppet::ambient_source(id),
        Event::Ambient { source, frame } => crate::puppet::receive_ambient(source, frame),
        Event::Arena(arena) => crate::arena::receive(arena),
        Event::Mission { host, revision, phase, ready } => {
            let mut mission = MISSION.lock().unwrap_or_else(|e| e.into_inner());
            if mission.host != host {
                *mission = MissionSync { host, ..MissionSync::default() };
            }
            if mission.revision != revision {
                mission.revision = revision;
                mission.reported_phase = None;
            }
            mission.host_phase = phase;
            if let Some(phase) = phase {
                log::line(&format!("mission: host={host} program={:#010x} instance={} phase={:#010x} aligned guests={ready:?}",
                    phase.program, phase.instance, phase.phase));
            } else {
                log::line(&format!("mission: host={host} has no active native mission"));
            }
        }
        Event::Hit { attacker, target, weapon, amount } => {
            crate::combat::on_hit_received(attacker, target, weapon, amount);
        }
        Event::SecretFound { id, zone } => {
            if id == MY_ID.load(Ordering::Acquire) {
                crate::secrets::on_confirmed(zone);
            } else if peers.contains_key(&id) {
                crate::secrets::on_remote_found(id, zone);
            }
        }
        Event::Peer { id, state } => {
            if let Some(p) = peers.get_mut(&id) {
                p.record_state(state, Instant::now());
            }
        }
        Event::Disconnected(why) => {
            *PROFILE.lock().unwrap_or_else(|e| e.into_inner()) = ProfileState::Disabled;
            MY_ID.store(0, Ordering::Release);
            {
                let mut mission = MISSION.lock().unwrap_or_else(|e| e.into_inner());
                LOCAL_PROLOGUE.store(false, Ordering::Release);
                *mission = MissionSync::default();
            }
            crate::native::retain_remote_model(|_| false);
            crate::native::clear_server_doors();
            crate::puppet::ambient_source(0);
            crate::arena::clear();
            crate::secrets::on_disconnected();
            peers.clear();
            crate::world::on_disconnected();
            crate::overlay::set_connection("Disconnected", Some(&why));
            crate::overlay::push_notice(&format!("Disconnected: {why}"));
            crate::overlay::set_peers(&[]);
            log::line(&format!("online: disconnected: {why}"));
        }
    }
}

/// Logs each other player's position once a second while it changes.
fn log_peers() {
    loop {
        std::thread::sleep(Duration::from_secs(1));
        let mut peers = PEERS.lock().unwrap_or_else(|e| e.into_inner());
        for (id, p) in peers.iter_mut().flatten() {
            let Some(s) = p.latest else { continue };
            let moved = p.logged.is_none_or(|l| l.iter().zip(s.position).any(|(a, b)| (a - b).abs() >= 0.1));
            if moved {
                let [x, y, z] = s.position;
                log::line(&format!("online: {:?} (player {id}) at {x:.2} {y:.2} {z:.2}", p.name));
                p.logged = Some(s.position);
            }
        }
    }
}

fn lerp3(a: [f32; 3], b: [f32; 3], t: f32) -> [f32; 3] {
    [a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t, a[2] + (b[2] - a[2]) * t]
}

fn lerp_angle(a: f32, b: f32, t: f32) -> f32 {
    let diff = (b - a + std::f32::consts::PI).rem_euclid(std::f32::consts::TAU) - std::f32::consts::PI;
    a + diff * t
}

fn horiz_dist(a: [f32; 3], b: [f32; 3]) -> f32 {
    ((b[0] - a[0]).powi(2) + (b[1] - a[1]).powi(2)).sqrt()
}

fn nlerp_quat(a: [f32; 4], mut b: [f32; 4], t: f32) -> [f32; 4] {
    let dot = a[0] * b[0] + a[1] * b[1] + a[2] * b[2] + a[3] * b[3];
    if dot < 0.0 {
        b = [-b[0], -b[1], -b[2], -b[3]];
    }
    let q = [
        a[0] + (b[0] - a[0]) * t,
        a[1] + (b[1] - a[1]) * t,
        a[2] + (b[2] - a[2]) * t,
        a[3] + (b[3] - a[3]) * t,
    ];
    let n = q.iter().map(|v| v * v).sum::<f32>().sqrt();
    if n < 1e-6 { b } else { [q[0] / n, q[1] / n, q[2] / n, q[3] / n] }
}

fn interp_vehicle(a: Option<VehicleState>, b: Option<VehicleState>, alpha: f32) -> Option<VehicleState> {
    let b = b?;
    let Some(a) = a.filter(|va| va.id == b.id && horiz_dist(va.position, b.position) <= 100.0) else {
        return Some(b);
    };
    Some(VehicleState {
        id: b.id,
        model: b.model,
        seat: b.seat,
        position: lerp3(a.position, b.position, alpha),
        quat: nlerp_quat(a.quat, b.quat, alpha),
        velocity: lerp3(a.velocity, b.velocity, alpha),
    })
}

/// `(position, heading, speed, model, weapon, health, combat_flags, vehicle)`.
fn sample_snapshots(
    snapshots: &VecDeque<TimedState>,
    now: Instant,
) -> Option<([f32; 3], f32, f32, Option<u64>, u32, f32, u8, Option<VehicleState>)> {
    let last = *snapshots.back()?;
    // A peer can stay connected while their game is loading and sends no position.
    if now.duration_since(last.at) >= PLAYER_STATE_LIFETIME {
        return None;
    }
    let first = *snapshots.front()?;
    let target = now.checked_sub(INTERP_DELAY).unwrap_or(first.at);

    if target <= first.at || snapshots.len() == 1 {
        return Some((
            first.state.position,
            first.state.heading,
            0.0,
            first.state.model,
            first.state.weapon,
            first.state.health,
            first.state.combat_flags,
            first.state.vehicle,
        ));
    }

    if target >= last.at {
        let prev = snapshots.get(snapshots.len() - 2)?;
        let seg_dt = last.at.saturating_duration_since(prev.at).as_secs_f32();
        let since_last = target.saturating_duration_since(last.at).as_secs_f32();
        if (0.01..=0.4).contains(&seg_dt) {
            let d = horiz_dist(prev.state.position, last.state.position);
            let spd = d / seg_dt;
            if spd > 120.0 {
                return Some((
                    last.state.position,
                    last.state.heading,
                    0.0,
                    last.state.model,
                    last.state.weapon,
                    last.state.health,
                    last.state.combat_flags,
                    last.state.vehicle,
                ));
            }
            if since_last <= 0.12 && d > 0.005 {
                let extra = since_last / seg_dt;
                let pos = lerp3(prev.state.position, last.state.position, 1.0 + extra);
                let veh = last.state.vehicle.map(|mut v| {
                    if let Some(pv) = prev.state.vehicle.filter(|pv| pv.id == v.id && horiz_dist(pv.position, v.position) <= 100.0) {
                        v.position = lerp3(pv.position, v.position, 1.0 + extra);
                    }
                    v
                });
                return Some((
                    pos,
                    last.state.heading,
                    spd,
                    last.state.model,
                    last.state.weapon,
                    last.state.health,
                    last.state.combat_flags,
                    veh,
                ));
            }
            // Decay speed if the peer has stopped sending fresh movement.
            let stale = now.saturating_duration_since(last.at).as_secs_f32();
            let live_spd = if stale > 0.35 || d <= 0.01 { 0.0 } else { spd };
            return Some((
                last.state.position,
                last.state.heading,
                live_spd,
                last.state.model,
                last.state.weapon,
                last.state.health,
                last.state.combat_flags,
                last.state.vehicle,
            ));
        }
        return Some((
            last.state.position,
            last.state.heading,
            0.0,
            last.state.model,
            last.state.weapon,
            last.state.health,
            last.state.combat_flags,
            last.state.vehicle,
        ));
    }

    for i in 0..snapshots.len() - 1 {
        let a = snapshots[i];
        let b = snapshots[i + 1];
        if target >= a.at && target <= b.at {
            let dt = b.at.saturating_duration_since(a.at).as_secs_f32();
            if dt < 1e-4 {
                return Some((
                    b.state.position,
                    b.state.heading,
                    0.0,
                    b.state.model,
                    b.state.weapon,
                    b.state.health,
                    b.state.combat_flags,
                    b.state.vehicle,
                ));
            }
            let d = horiz_dist(a.state.position, b.state.position);
            let spd = d / dt;
            if spd > 120.0 {
                // Teleport / warp: snap without interpolating across the map.
                return Some((
                    b.state.position,
                    b.state.heading,
                    0.0,
                    b.state.model,
                    b.state.weapon,
                    b.state.health,
                    b.state.combat_flags,
                    b.state.vehicle,
                ));
            }
            let alpha = (target.saturating_duration_since(a.at).as_secs_f32() / dt).clamp(0.0, 1.0);
            return Some((
                lerp3(a.state.position, b.state.position, alpha),
                lerp_angle(a.state.heading, b.state.heading, alpha),
                spd,
                b.state.model,
                b.state.weapon,
                b.state.health,
                b.state.combat_flags,
                interp_vehicle(a.state.vehicle, b.state.vehicle, alpha),
            ));
        }
    }

    Some((
        last.state.position,
        last.state.heading,
        0.0,
        last.state.model,
        last.state.weapon,
        last.state.health,
        last.state.combat_flags,
        last.state.vehicle,
    ))
}

/// A remote player as the tick sees it: interpolated position, heading, speed, combat, and vehicle.
#[derive(Debug, Clone, Copy)]
pub struct PeerView {
    pub id: u16,
    pub position: [f32; 3],
    pub heading: f32,
    pub speed: f32,
    pub model: Option<u64>,
    pub weapon: u32,
    pub health: f32,
    pub combat_flags: u8,
    pub vehicle: Option<VehicleState>,
}

/// The other players' interpolated states
/// (None if the list is busy: the game thread does not wait).
pub fn peer_positions() -> Option<Vec<PeerView>> {
    let peers = PEERS.try_lock().ok()?;
    let now = Instant::now();
    Some(
        peers
            .iter()
            .flatten()
            .filter_map(|(id, p)| {
                sample_snapshots(&p.snapshots, now).map(
                    |(position, heading, speed, model, weapon, health, combat_flags, vehicle)| PeerView {
                        id: *id,
                        position,
                        heading,
                        speed,
                        model,
                        weapon,
                        health,
                        combat_flags,
                        vehicle,
                    },
                )
            })
            .collect(),
    )
}

static ONLINE_FAST: AtomicBool = AtomicBool::new(false);
static RESTORING_STORY: AtomicBool = AtomicBool::new(false);
static MY_ID: AtomicU16 = AtomicU16::new(0);

/// This client's assigned peer id while connected (0 otherwise).
pub fn my_id() -> u16 {
    MY_ID.load(Ordering::Acquire)
}

/// Lock-free check for whether the client is in online mode (including connecting).
pub fn is_online_fast() -> bool {
    ONLINE_FAST.load(Ordering::Acquire)
}

pub fn blocks_story_saves() -> bool {
    is_online_fast() || RESTORING_STORY.load(Ordering::Acquire)
}

/// Online, without waiting (None if the client is busy changing).
pub fn online_now() -> Option<bool> {
    CLIENT.try_lock().ok().map(|c| c.is_some())
}

static CLIENT: Mutex<Option<Client>> = Mutex::new(None);
static MODE_CHANGE: Mutex<()> = Mutex::new(());
/// Where the player was in story when going online.
static STORY_AT: Mutex<Option<[f32; 3]>> = Mutex::new(None);
static STORY_RETURN: Mutex<Option<PendingPosition>> = Mutex::new(None);

struct PendingPosition {
    target: [f32; 3],
    last_move: Option<Instant>,
    arrived_since: Option<Instant>,
    moved: bool,
}

impl PendingPosition {
    fn new(target: [f32; 3]) -> Self {
        Self { target, last_move: None, arrived_since: None, moved: false }
    }

    fn confirm(&mut self, position: [f32; 3], now: Instant, move_to: impl FnOnce([f32; 3]) -> bool) -> bool {
        let near = horiz_dist(self.target, position) <= 1.5 && (self.target[2] - position[2]).abs() <= 2.0;
        if near {
            return now.duration_since(*self.arrived_since.get_or_insert(now)) >= Duration::from_millis(150);
        }
        self.arrived_since = None;
        if self.last_move.is_none_or(|last| now.duration_since(last) >= Duration::from_secs(1)) {
            self.last_move = Some(now);
            self.moved |= move_to(self.target);
        }
        false
    }
}

const PROFILE_RESUME_TIMEOUT: Duration = Duration::from_secs(10);
const PROFILE_RETURN_TIMEOUT: Duration = Duration::from_secs(4);

enum ProfileState {
    Disabled,
    Writable,
    Restoring(ProfileRestore),
    Protected,
}

struct ProfileRestore {
    movement: PendingPosition,
    deadline: Option<Instant>,
    returning_to_entry: bool,
}

#[derive(Debug, PartialEq, Eq)]
enum ProfileProgress {
    Waiting,
    Resumed,
    Preserved,
}

impl ProfileRestore {
    fn new(target: [f32; 3]) -> Self {
        Self { movement: PendingPosition::new(target), deadline: None, returning_to_entry: false }
    }

    fn update(
        &mut self,
        position: [f32; 3],
        on_foot: bool,
        now: Instant,
        entry: Option<[f32; 3]>,
        move_to: impl FnOnce([f32; 3]) -> bool,
    ) -> ProfileProgress {
        let deadline = *self.deadline.get_or_insert(now + PROFILE_RESUME_TIMEOUT);
        if now >= deadline {
            if !self.returning_to_entry && self.movement.moved && let Some(entry) = entry {
                self.movement = PendingPosition::new(entry);
                self.deadline = Some(now + PROFILE_RETURN_TIMEOUT);
                self.returning_to_entry = true;
                return ProfileProgress::Waiting;
            }
            return ProfileProgress::Preserved;
        }
        if on_foot && self.movement.confirm(position, now, move_to) {
            return if self.returning_to_entry { ProfileProgress::Preserved } else { ProfileProgress::Resumed };
        }
        ProfileProgress::Waiting
    }
}

/// Startup can join before a character loads. Record the first live position.
pub fn remember_story_position(position: [f32; 3]) {
    if let Ok(mut story) = STORY_AT.try_lock()
        && is_online_fast()
    {
        story.get_or_insert(position);
    }
}

/// Runs on the game thread before broadcasting a position to the server.
pub fn resume_profile(ped: u64, position: [f32; 3]) -> bool {
    let Ok(mut profile) = PROFILE.try_lock() else { return true };
    let ProfileState::Restoring(resume) = &mut *profile else { return false };
    if local_prologue_active() {
        *profile = ProfileState::Protected;
        log::line("profile: kept saved checkpoint while the native prologue is active");
        return false;
    }
    let entry = *STORY_AT.lock().unwrap_or_else(|e| e.into_inner());
    let on_foot = crate::vehicle::confirmed_on_foot(ped);
    let progress = resume.update(position, on_foot, Instant::now(), entry, |target| crate::experiment::move_on_foot(ped, target));
    if progress == ProfileProgress::Waiting { return true; }
    *LOCAL.lock().unwrap_or_else(|e| e.into_inner()) = None;
    if progress == ProfileProgress::Resumed {
        *profile = ProfileState::Writable;
        log::line(&format!("profile: resumed online position {:.2} {:.2} {:.2}", position[0], position[1], position[2]));
        crate::overlay::push_notice("Resumed your online position");
    } else {
        *profile = ProfileState::Protected;
        log::line("profile: resume timed out, continuing online with the saved checkpoint protected");
        crate::overlay::push_notice("Saved checkpoint kept. Use /checkpoint here to save a new position.");
    }
    true
}

pub fn checkpoint_here() {
    let mut profile = PROFILE.lock().unwrap_or_else(|e| e.into_inner());
    let notice = match *profile {
        ProfileState::Protected => {
            *profile = ProfileState::Writable;
            log::line("profile: enabled checkpoint updates at the player's request");
            "Checkpoint updates enabled. Your next on-foot position can be saved."
        }
        ProfileState::Writable => "Checkpoint updates are already enabled",
        ProfileState::Restoring(_) => "Wait for your checkpoint to finish loading",
        ProfileState::Disabled => "No private online profile is connected",
    };
    crate::overlay::push_notice(notice);
}

/// Runs after remote characters and vehicles are removed on the game thread.
pub fn restore_story_position(ped: u64, position: [f32; 3]) -> bool {
    if !RESTORING_STORY.load(Ordering::Acquire) || is_online_fast() {
        return false;
    }
    let Ok(mut pending) = STORY_RETURN.try_lock() else { return true };
    let Some(restore) = pending.as_mut() else { return true };
    if !restore.confirm(position, Instant::now(), |target| crate::experiment::move_on_foot(ped, target)) {
        return true;
    }
    let mut local = LOCAL.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((state, timestamp)) = local.as_mut() {
        state.position = position;
        state.vehicle = None;
        *timestamp = Instant::now();
    }
    *pending = None;
    log::line(&format!("mode: restored story position {:.2} {:.2} {:.2}", position[0], position[1], position[2]));
    RESTORING_STORY.store(false, Ordering::Release);
    true
}

/// Starts the peer log when the title loads.
pub fn init() {
    std::thread::Builder::new().name("larp-online peers".into()).spawn(log_peers).ok();
}

pub fn is_online() -> bool {
    CLIENT.lock().map(|c| c.is_some()).unwrap_or(false)
}

pub fn send_chat(text: &str) {
    let client = CLIENT.lock().unwrap_or_else(|e| e.into_inner());
    let result = client.as_ref().ok_or("switch to online first").and_then(|client| client.send_chat(text.trim()));
    if let Err(reason) = result {
        log::line(&format!("chat: {reason}"));
        crate::overlay::push_notice(reason);
    }
}

pub fn send_world(world: WorldState) {
    let client = CLIENT.lock().unwrap_or_else(|e| e.into_inner());
    let result = client.as_ref().ok_or("switch to online first").and_then(|client| client.send_world(world));
    if let Err(reason) = result {
        log::line(&format!("world: {reason}"));
    }
}

/// Queues verified local phases on the private session's reliable control stream.
pub(crate) fn poll_mission() {
    let id = my_id();
    if id == 0 { return; }
    let Ok(client) = CLIENT.try_lock() else { return };
    let Some(client) = client.as_ref() else { return };
    let mut mission = MISSION.lock().unwrap_or_else(|e| e.into_inner());
    if my_id() != id { return; }
    let Some(snapshot) = crate::native::script_threads() else { return };
    if snapshot.unmatched != 0 { return; }
    let mut threads = snapshot.threads.iter().filter(|thread| thread.hash == PROLOGUE_PROGRAM && thread.state != 7);
    let phase = if let Some(thread) = threads.next() {
        mission.missing_once = false;
        LOCAL_PROLOGUE.store(true, Ordering::Release);
        if threads.next().is_some() { return; }
        let Some(phase) = thread.prologue_phase else { return };
        Some(MissionPhase { program: thread.hash, instance: thread.id, phase })
    } else {
        if local_prologue_active() && !std::mem::replace(&mut mission.missing_once, true) {
            return;
        }
        LOCAL_PROLOGUE.store(false, Ordering::Release);
        None
    };
    if mission.host == id {
        if phase != mission.sent_phase && client.send_mission(phase).is_ok() {
            mission.sent_phase = phase;
        }
    } else if mission.host_phase.is_some() && phase != mission.reported_phase
        && client.observe_mission(mission.host, mission.revision, phase).is_ok()
    {
        mission.reported_phase = phase;
    }
}

pub fn send_hit(target: u16, weapon: u32, amount: f32) {
    let client = CLIENT.lock().unwrap_or_else(|e| e.into_inner());
    let result = client
        .as_ref()
        .ok_or("switch to online first")
        .and_then(|client| client.send_hit(target, weapon, amount));
    if let Err(reason) = result {
        log::line(&format!("combat: {reason}"));
    }
}

pub fn send_secret(zone: u32) {
    let client = CLIENT.lock().unwrap_or_else(|e| e.into_inner());
    let result = client
        .as_ref()
        .ok_or("switch to online first")
        .and_then(|client| client.send_secret(zone));
    if let Err(reason) = result {
        log::line(&format!("secrets: {reason}"));
    }
}

pub fn toggle_mode(dir: &std::path::Path) {
    let _transition = MODE_CHANGE.lock().unwrap_or_else(|e| e.into_inner());
    if is_online_fast() {
        leave();
    } else {
        join(crate::config::load(dir));
    }
}

/// Joins an explicit address or `larp://` invite URL, preserving the local player's configured name.
pub fn join_target(dir: &std::path::Path, target: &str) {
    let name = crate::config::load(dir)
        .ok()
        .map(|s| s.name)
        .unwrap_or_else(|| "player".into());
    let cfg = larp_online_net::client::Config {
        server: target.trim().to_owned(),
        name,
        ..Default::default()
    }
    .resolve_invite();
    let config = match cfg {
        Ok(config) => config,
        Err(e) => {
            crate::overlay::push_notice(&format!("Invite error: {e}"));
            return;
        }
    };
    let _transition = MODE_CHANGE.lock().unwrap_or_else(|e| e.into_inner());
    if is_online_fast() {
        leave();
    }
    join(Ok(Settings {
        name: config.name.clone(),
        server: Some(config),
        start: crate::config::Mode::Online,
        servers_source: None,
        secrets_source: None,
    }));
}

/// Story to online: joins with the settings read for this attempt.
pub fn go_online(settings: Result<Settings, String>) {
    let _transition = MODE_CHANGE.lock().unwrap_or_else(|e| e.into_inner());
    join(settings);
}

fn join(settings: Result<Settings, String>) {
    // During a fast rejoin, let the game finish returning to the story position
    // before using it as the new session's origin.
    let until = Instant::now() + Duration::from_secs(1);
    while RESTORING_STORY.load(Ordering::Acquire) {
        if Instant::now() >= until {
            crate::overlay::push_notice("Return to free roam before going online again");
            log::line("mode: waiting for story position to be restored");
            return;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    let mut client = CLIENT.lock().unwrap_or_else(|e| e.into_inner());
    if client.is_some() {
        log::line("mode: already online");
        return;
    }
    if crate::save::hooks_failed() {
        log::line("mode: save protection failed to install: staying in story");
        crate::overlay::push_notice("Online unavailable because save protection failed");
        return;
    }
    let config = match settings {
        Ok(Settings { server: Some(config), .. }) => config,
        Ok(_) => {
            log::line("mode: no server in larp_online.ini: staying in story");
            crate::overlay::push_notice("No server in larp_online.ini");
            return;
        }
        Err(e) => {
            log::line(&format!("mode: story (larp_online.ini: {e})"));
            crate::overlay::push_notice(&format!("Config error: {e}"));
            return;
        }
    };
    let here = local();
    *STORY_AT.lock().unwrap_or_else(|e| e.into_inner()) = here.map(|s| s.position);
    ONLINE_FAST.store(true, Ordering::Release);
    crate::overlay::set_connection("Online (joining)", Some(&config.server));
    crate::overlay::push_notice(&format!("Joining {}...", config.server));
    log::line(&format!("mode: online, joining {} as {:?}", config.server, config.name));
    let has_profile_key = config.profile_key.is_some();
    match client::spawn(config, Box::new(local), Box::new(move |event| on_event(event, has_profile_key))) {
        Ok(c) => *client = Some(c),
        Err(e) => {
            ONLINE_FAST.store(false, Ordering::Release);
            crate::overlay::set_connection("Story", None);
            log::line(&format!("mode: no network thread ({e}): staying in story"));
        }
    }
}

/// Online to story: leaves the server and puts the player back where story left off.
pub fn go_story() {
    let _transition = MODE_CHANGE.lock().unwrap_or_else(|e| e.into_inner());
    leave();
}

fn leave() {
    let Some(client) = CLIENT.lock().unwrap_or_else(|e| e.into_inner()).take() else {
        log::line("mode: already in story");
        return;
    };
    client.stop();
    MY_ID.store(0, Ordering::Release);
    LOCAL_PROLOGUE.store(false, Ordering::Release);
    crate::world::on_disconnected();
    crate::overlay::set_connection("Story", None);
    crate::overlay::set_peers(&[]);
    crate::overlay::push_notice("Switched to Story");
    if let Some(p) = PEERS.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
        p.clear();
    }
    let mut story = STORY_AT.lock().unwrap_or_else(|e| e.into_inner());
    match story.take() {
        Some(at) => {
            *STORY_RETURN.lock().unwrap_or_else(|e| e.into_inner()) = Some(PendingPosition::new(at));
            RESTORING_STORY.store(true, Ordering::Release);
            log::line(&format!("mode: story, returning to {:.2} {:.2} {:.2}", at[0], at[1], at[2]));
        }
        None => log::line("mode: story"),
    }
    ONLINE_FAST.store(false, Ordering::Release);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::net::UdpSocket;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn seated_checkpoint_resume_expires_without_attempting_to_move() {
        let at = Instant::now() + Duration::from_secs(60);
        let mut restore = ProfileRestore::new([100.0, 10.0, 3.0]);
        let entry = [40.0, 10.0, 3.0];
        let no_move = |_| panic!("a seated player must stay in place");
        assert_eq!(restore.update(entry, false, at, Some(entry), no_move), ProfileProgress::Waiting);
        assert_eq!(
            restore.update(entry, false, at + PROFILE_RESUME_TIMEOUT, Some(entry), no_move),
            ProfileProgress::Preserved,
        );
    }

    #[test]
    fn checkpoint_resume_confirms_arrival_and_bounds_recovery() {
        let at = Instant::now();
        let entry = [40.0, 10.0, 3.0];
        let target = [100.0, 10.0, 3.0];
        let arrival_delay = Duration::from_millis(150);
        let mut resume = ProfileRestore::new(target);
        assert_eq!(resume.update(entry, true, at, Some(entry), |to| to == target), ProfileProgress::Waiting);
        assert_eq!(resume.update(target, true, at, Some(entry), |_| false), ProfileProgress::Waiting);
        assert_eq!(resume.update(target, true, at + arrival_delay, Some(entry), |_| false), ProfileProgress::Resumed);

        let mut failed = ProfileRestore::new(target);
        assert_eq!(failed.update(entry, true, at, Some(entry), |to| to == target), ProfileProgress::Waiting);
        let deadline = at + PROFILE_RESUME_TIMEOUT;
        let misplaced = [95.0, 5.0, 3.0];
        assert_eq!(failed.update(misplaced, true, deadline, Some(entry), |_| false), ProfileProgress::Waiting);
        assert_eq!(failed.update(misplaced, true, deadline, Some(entry), |to| to == entry), ProfileProgress::Waiting);
        assert_eq!(
            failed.update(misplaced, true, deadline + PROFILE_RETURN_TIMEOUT, Some(entry), |_| false),
            ProfileProgress::Preserved,
        );
    }

    #[test]
    fn joining_again_uses_the_edited_config_file() {
        let stamp = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let dir = std::env::temp_dir().join(format!("larp-online-rejoin-{}-{stamp}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        let file = dir.join(crate::config::FILE);
        let first = UdpSocket::bind("127.0.0.1:0").unwrap();
        let second = UdpSocket::bind("127.0.0.1:0").unwrap();
        let try_relay = |relay: &UdpSocket, fingerprint: &str| {
            let addr = relay.local_addr().unwrap();
            fs::write(&file, format!("server = {addr}\nfingerprint = {fingerprint}\nmode = story\n")).unwrap();
            go_online(crate::config::load(&dir));
        };

        try_relay(&first, "invalid");
        assert!(!is_online());

        for (relay, pin) in [(&first, "ab".repeat(32)), (&second, "cd".repeat(32))] {
            relay.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
            try_relay(relay, &pin);
            let mut packet = [0; 2048];
            let received = relay.recv_from(&mut packet);
            go_story();
            received.expect("expected a handshake at the address in the edited file");
        }

        fs::remove_file(file).unwrap();
        fs::remove_dir(dir).unwrap();
    }

    #[test]
    fn angle_wraps_shortest_arc() {
        let a = std::f32::consts::PI - 0.1;
        let b = -std::f32::consts::PI + 0.1;
        let mid = lerp_angle(a, b, 0.5);
        assert!((mid.abs() - std::f32::consts::PI).abs() < 0.01, "got {mid}");
    }

    #[test]
    fn interpolates_buffered_snapshots() {
        let t0 = Instant::now();
        let mut buf = VecDeque::new();
        buf.push_back(TimedState {
            state: State {
                seq: 1,
                position: [0.0, 0.0, 10.0],
                heading: 0.0,
                model: Some(0x1234),
                weapon: larp_online_net::proto::UNARMED_HASH,
                health: 100.0,
                combat_flags: 0,
                vehicle: None,
            },
            at: t0,
        });
        buf.push_back(TimedState {
            state: State {
                seq: 2,
                position: [2.0, 0.0, 10.0],
                heading: 1.0,
                model: Some(0x5678),
                weapon: larp_online_net::proto::UNARMED_HASH,
                health: 100.0,
                combat_flags: 0,
                vehicle: None,
            },
            at: t0 + Duration::from_millis(100),
        });
        // Sample at t0 + 150ms -> target = t0 + 50ms -> midpoint between seq 1 and 2.
        let (pos, h, spd, model, _, _, _, veh) = sample_snapshots(&buf, t0 + Duration::from_millis(150)).unwrap();
        assert!((pos[0] - 1.0).abs() < 1e-3);
        assert!((h - 0.5).abs() < 1e-3);
        assert!((spd - 20.0).abs() < 0.1);
        assert_eq!(model, Some(0x5678));
        assert!(veh.is_none());
    }

    #[test]
    fn missing_peer_state_expires_and_resumes_without_interpolating_the_gap() {
        let start = Instant::now();
        let mut peer = Peer {
            name: "peer".into(),
            latest: None,
            snapshots: VecDeque::new(),
            logged: None,
        };
        let before = State {
            seq: 8,
            position: [1.0, 2.0, 3.0],
            heading: 0.0,
            model: None,
            weapon: larp_online_net::proto::UNARMED_HASH,
            health: 100.0,
            combat_flags: 0,
            vehicle: None,
        };
        peer.record_state(before, start);
        let resumed_at = start + PLAYER_STATE_LIFETIME;
        assert!(sample_snapshots(&peer.snapshots, resumed_at - Duration::from_millis(1)).is_some());

        peer.record_state(before, resumed_at);
        assert_eq!(sample_snapshots(&peer.snapshots, resumed_at), None);

        let after = State {
            seq: 9,
            position: [6.0, 2.0, 3.0],
            heading: 1.0,
            model: None,
            weapon: larp_online_net::proto::UNARMED_HASH,
            health: 90.0,
            combat_flags: 0,
            vehicle: None,
        };
        peer.record_state(after, resumed_at);
        assert_eq!(
            sample_snapshots(&peer.snapshots, resumed_at),
            Some((after.position, after.heading, 0.0, after.model, after.weapon, after.health, after.combat_flags, None)),
        );
    }
}
