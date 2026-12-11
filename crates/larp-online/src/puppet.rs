//! M3: show the other players in the world as spawned AI-off characters
//! (falling back to borrowing a nearby ambient person if spawning is unavailable).
//!
//! Each remote player within range gets an owned ped created via the engine's
//! ped factory (`CreatePed`, `flag = 0` so it never touches the 1-slot player
//! component pool), pinned each frame through `pin` and `set_matrix`, and
//! removed via `DeletePed` when they leave, go out of range, or the local
//! player returns to story.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};
use larp_online_net::proto::{AMBIENT_LIMIT, AmbientFrame, AmbientPed};

use crate::builds::Player;
use crate::log;
use crate::player::{qword, read, read_into, unpack};

/// How far from the local player an entity may be to be borrowed.
const REACH: f32 = 150.0;
const WALK_SAMPLE_INTERVAL: Duration = Duration::from_secs(1);
const AMBIENT_SAMPLE_INTERVAL: Duration = Duration::from_millis(400);
const AMBIENT_TIMEOUT: Duration = Duration::from_secs(2);
const AMBIENT_RADIUS: f32 = 65.0;
const ENTITY_SCAN_CHUNK: usize = 64 * 1024;
const ENTITY_POSITION_END: usize = crate::player::BLOCK as usize + 16;

/// A remote player gets a stand-in only while this close to the local one
/// (horizontally), and loses it beyond [`HIDE_BEYOND`]; the gap keeps one at
/// the edge from flickering. Far away there is nothing to show: the game
/// drops a person moved out of the streamed area at once (a borrowed NPC
/// sent 1.2 km off despawned in 0.3 to 0.7 s, every time), and the mod would
/// borrow and lose another each second. Both are inside [`REACH`].
const SHOW_WITHIN: f32 = 120.0;
const HIDE_BEYOND: f32 = 140.0;

/// The type bytes (at +0x155) of dynamic entities with a companion.
const DYNAMIC: u8 = 9;
const DYNAMIC_RENDER: u8 = 13;

#[derive(Clone, Copy)]
pub(crate) struct Puppet {
    entity: u64,
    pub(crate) companion: u64,
    owned: bool,
    pub(crate) model: Option<u64>,
    pub(crate) handle: u32,
}

#[derive(Default)]
struct State {
    /// The companion set-matrix hook: tried once, the first time online.
    hooked: Option<bool>,
    puppets: HashMap<u16, Puppet>,
    /// Smoothed move-blend ratio per peer so gait changes ease cleanly.
    peer_blend: HashMap<u16, f32>,
    /// When a peer may spawn a missing puppet or retry a model change.
    retry: HashMap<u16, Instant>,
    /// People nearby and where each was at the last look (about once a
    /// second), to tell the walking ones.
    seen: HashMap<u64, [f32; 3]>,
    walking: Option<Vec<u64>>,
    looked: Option<Instant>,
    /// Peers too far away for a stand-in (for logging the change once).
    far: std::collections::HashSet<u16>,
    ambient_peds: HashMap<u32, Puppet>,
    ambient_source: u16,
    next_ambient_sample: Option<Instant>,
    next_ambient_spawn: Option<Instant>,
    entity_scan_buffer: Vec<u8>,
}

impl State {
    fn record_people(&mut self, at: Instant, people: HashMap<u64, [f32; 3]>) {
        self.walking = self.looked.replace(at)
            .filter(|&previous| at.duration_since(previous) <= WALK_SAMPLE_INTERVAL * 2)
            .map(|_| {
                people.iter()
                    .filter(|(entity, pos)| {
                        self.seen.get(entity).is_some_and(|old| (0.5..10.0).contains(&distance(**pos, *old)))
                    })
                    .map(|(&entity, _)| entity)
                    .collect()
            });
        self.seen = people;
    }
}

static STATE: Mutex<Option<State>> = Mutex::new(None);

struct AmbientRelay {
    source: u16,
    incoming: Option<(AmbientFrame, Instant)>,
    outgoing: Option<AmbientFrame>,
}

static AMBIENT: Mutex<AmbientRelay> = Mutex::new(AmbientRelay { source: 0, incoming: None, outgoing: None });

pub(crate) fn ambient_source(id: u16) {
    let mut relay = AMBIENT.lock().unwrap();
    if relay.source != id {
        *relay = AmbientRelay { source: id, incoming: None, outgoing: None };
    }
}

pub(crate) fn receive_ambient(source: u16, frame: AmbientFrame) {
    let mut relay = AMBIENT.lock().unwrap();
    if source == relay.source && relay.incoming.is_none_or(|(last, _)| frame.follows(last.seq)) {
        relay.incoming = Some((frame, Instant::now()));
    }
}

pub(crate) fn local_ambient() -> Option<AmbientFrame> {
    AMBIENT.try_lock().ok()?.outgoing
}

fn ambient_tick(state: &mut State, base: u64, player: &Player, set: u64, me: u64, here: [f32; 3]) -> Vec<u64> {
    let now = Instant::now();
    let (source, incoming, sequence) = {
        let Ok(relay) = AMBIENT.try_lock() else { return Vec::new() };
        (relay.source, relay.incoming, relay.outgoing.map_or(0, |frame| frame.seq))
    };
    if source != state.ambient_source {
        crate::vehicle::clear_traffic(base, player, me);
        for (_, puppet) in state.ambient_peds.drain() {
            release_puppet(base, player, 0, puppet, "ambient source changed");
        }
        state.ambient_source = source;
        state.next_ambient_sample = None;
    }
    if source == 0 { return Vec::new(); }
    if source == crate::online::my_id() {
        if state.next_ambient_sample.is_none_or(|next| now >= next) {
            state.next_ambient_sample = Some(now + AMBIENT_SAMPLE_INTERVAL);
            let mut nearby: Vec<_> = nearby_ped_entities(base, player, here, &mut state.entity_scan_buffer)
                .into_iter().filter_map(|(entity, position, range)| {
                if entity == me || state.puppets.values().any(|puppet| puppet.entity == entity) { return None; }
                let companion = free_companion(base, player, entity)?;
                if !is_person(companion) || crate::vehicle::ped_seat_state(companion).is_some() { return None; }
                let id = crate::vehicle::handle_of(companion);
                if id == 0 { return None; }
                let model = crate::experiment::ped_asset_hash(crate::experiment::ped_model_token(entity)?)?;
                let heading = crate::player::heading(entity)?;
                Some((range, AmbientPed { id, model, position, heading }))
            }).collect();
            nearby.sort_unstable_by(|a, b| a.0.total_cmp(&b.0));
            let mut frame = AmbientFrame {
                seq: sequence.wrapping_add(1), peds: [None; AMBIENT_LIMIT],
                cars: crate::vehicle::sample_traffic(base, player, me, here, AMBIENT_RADIUS),
            };
            for (slot, (_, ped)) in frame.peds.iter_mut().zip(nearby) {
                *slot = Some(ped);
            }
            let mut relay = AMBIENT.lock().unwrap();
            if relay.source == source { relay.outgoing = Some(frame); }
        }
        return Vec::new();
    }

    let frame = incoming.filter(|(_, at)| now.duration_since(*at) < AMBIENT_TIMEOUT);
    let visible: Vec<_> = frame.iter().flat_map(|(frame, _)| frame.peds.iter().flatten())
        .filter(|ped| distance(ped.position, here) <= AMBIENT_RADIUS).collect();
    state.ambient_peds.retain(|&id, puppet| {
        if visible.iter().any(|ped| ped.id == id && Some(ped.model) == puppet.model)
            && owned_companion(base, player, puppet.entity) == Some(puppet.companion)
            && crate::vehicle::handle_of(puppet.companion) == puppet.handle
        {
            return true;
        }
        release_puppet(base, player, 0, *puppet, "ambient pedestrian no longer in range");
        false
    });
    let traffic = frame.as_ref().map(|(frame, _)| (frame.seq, &frame.cars));
    let mut needed = crate::vehicle::sync_traffic(base, player, set, me, here, traffic, AMBIENT_RADIUS);
    for ped in visible {
        if let std::collections::hash_map::Entry::Vacant(entry) = state.ambient_peds.entry(ped.id) {
            needed.push(ped.model);
            if state.next_ambient_spawn.is_some_and(|next| now < next) { continue; }
            state.next_ambient_spawn = Some(now + Duration::from_millis(100));
            let Some(puppet) = spawn_peer_model(ped.model, ped.position, ped.heading) else { continue };
            log::line(&format!("ambient: spawned pedestrian {:#010x} from player {source}", ped.id));
            entry.insert(puppet);
        }
        let puppet = state.ambient_peds[&ped.id];
        let from = crate::player::block(puppet.entity).unwrap_or(ped.position);
        let at = std::array::from_fn(|i| from[i] + (ped.position[i] - from[i]) * 0.25);
        let blend = speed_to_blend(distance(from, ped.position) * 5.0);
        let matrix = crate::player::matrix(at, ped.heading);
        crate::pin::hold(puppet.entity, puppet.companion, &matrix, blend);
        crate::experiment::set_matrix_full(set, puppet.entity, &matrix);
        move_body(base, player, puppet.entity, &matrix);
        move_companion(puppet.entity, &matrix);
        move_frames(puppet.entity, &matrix);
        apply_cped_motion(base, player, puppet.companion, blend);
    }
    needed
}

/// The pool's used entities.
fn entities(base: u64, player: &Player) -> Vec<u64> {
    pool_members(base + player.entity_pool, 0x2_0000)
}

pub(crate) fn pool_members(global: u64, limit: u64) -> Vec<u64> {
    let Some(pool) = qword(global).filter(|&pool| pool != 0) else { return Vec::new() };
    let (Some(storage), Some(sc), Some(words), Some(mask)) = (qword(pool), qword(pool + 8), qword(pool + 0x28), qword(pool + 0x30)) else {
        return Vec::new();
    };
    let (stride, cap) = (sc & 0xffff_ffff, (sc >> 32).min(limit));
    let mask = mask & 0xffff_ffff;
    if storage == 0 || words == 0 || stride == 0 || cap == 0 || mask == 0 {
        return Vec::new();
    }
    // All the slot words in one read (this runs on the game thread).
    let mut wb = vec![0u8; cap as usize * 4];
    if !read_into(words, &mut wb) {
        return Vec::new();
    }
    (0..cap)
        .filter(|&i| u64::from(u32::from_le_bytes(wb[i as usize * 4..][..4].try_into().unwrap())) & mask == mask)
        .map(|i| storage + i * stride)
        .collect()
}

fn nearby_ped_entities(base: u64, player: &Player, here: [f32; 3], scratch: &mut Vec<u8>) -> Vec<(u64, [f32; 3], f32)> {
    let active = entities(base, player);
    let vtables = [base + player.ped_vtable, base + player.ped_render_vtable];
    let classify = |entity, bytes: &[u8]| {
        let vt = u64::from_le_bytes(bytes[..8].try_into().unwrap());
        if !vtables.contains(&vt) { return None; }
        let position = unpack(bytes[crate::player::BLOCK as usize..ENTITY_POSITION_END].try_into().unwrap());
        let range = distance(position, here);
        (range <= AMBIENT_RADIUS).then_some((entity, position, range))
    };
    let mut nearby = Vec::new();
    let mut remaining = active.as_slice();
    while let Some(&start) = remaining.first() {
        let count = remaining.partition_point(|&address| address - start <= (ENTITY_SCAN_CHUNK - ENTITY_POSITION_END) as u64);
        let (group, rest) = remaining.split_at(count);
        let length = (group[count - 1] - start) as usize + ENTITY_POSITION_END;
        scratch.resize(length, 0);
        if read_into(start, scratch) {
            nearby.extend(group.iter().filter_map(|&entity| {
                let offset = (entity - start) as usize;
                classify(entity, &scratch[offset..offset + ENTITY_POSITION_END])
            }));
        } else {
            // A gap in the pool can include an unreadable page.
            nearby.extend(group.iter().filter_map(|&entity| {
                classify(entity, &read::<ENTITY_POSITION_END>(entity)?)
            }));
        }
        remaining = rest;
    }
    nearby
}

pub(crate) fn compare_population_scan(ped: u64) {
    let Some((base, player)) = crate::tick::active_player() else { return };
    let Some(here) = crate::player::block(ped) else { return };
    let started = Instant::now();
    let before: Vec<_> = entities(*base, player).into_iter().filter(|&entity| {
        crate::player::block(entity).is_some_and(|position| distance(position, here) <= AMBIENT_RADIUS)
            && qword(entity).is_some_and(|vtable| [base + player.ped_vtable, base + player.ped_render_vtable].contains(&vtable))
    }).collect();
    let before_time = started.elapsed();
    let started = Instant::now();
    let after: Vec<_> = nearby_ped_entities(*base, player, here, &mut Vec::new())
        .into_iter().map(|(entity, _, _)| entity).collect();
    let after_time = started.elapsed();
    log::line(&format!("population scan: per-entity {:.3} ms, batched {:.3} ms, {} / {} candidates, match={}",
        before_time.as_secs_f64() * 1000.0, after_time.as_secs_f64() * 1000.0,
        before.len(), after.len(), before == after));
}

/// A dynamic entity with a live companion, regardless of seat attachment.
fn owned_companion(base: u64, player: &Player, e: u64) -> Option<u64> {
    let vt = qword(e)?;
    let et = read::<1>(e + 0x155)?[0];
    let ok_entity = (vt == base + player.ped_vtable && et == DYNAMIC)
        || (vt == base + player.ped_render_vtable && et == DYNAMIC_RENDER);
    if !ok_entity {
        return None;
    }
    let companion = qword(e + 0x48)?;
    if companion == 0 || qword(companion)? != base + player.companion_vtable || qword(companion + 0x38)? != e {
        return None;
    }
    Some(companion)
}

/// A dynamic entity with a live companion and no parent attachment.
fn free_companion(base: u64, player: &Player, e: u64) -> Option<u64> {
    let companion = owned_companion(base, player, e)?;
    // The attachment update can write directly to the entity's matrix. Its
    // record points back to the entity at +0x80 and to its parent record at +0x88.
    let attachment = qword(e + 0x38)?;
    if attachment != 0 && (qword(attachment + 0x80)? != e || qword(attachment + 0x88)? != 0) {
        return None;
    }
    Some(companion)
}

/// Whether a remote player `d` metres away (horizontally) gets a stand-in,
/// given whether they have one now.
fn in_view(shown: bool, d: f32) -> bool {
    d <= if shown { HIDE_BEYOND } else { SHOW_WITHIN }
}

fn horizontal(a: [f32; 3], b: [f32; 3]) -> f32 {
    ((a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2)).sqrt()
}

fn distance(a: [f32; 3], b: [f32; 3]) -> f32 {
    a.iter().zip(b).map(|(x, y)| (x - y) * (x - y)).sum::<f32>().sqrt()
}

/// A person: the model (companion +0x20) has a person's bounding box, which
/// sits at +0x30 (min x, y, z) and +0x40 (max x, y, z) in the model object,
/// around the hips: about 1.9 m tall, from 1 m below the origin, and under
/// a metre and a half across. Props, animals and vehicles fall outside.
fn is_person(companion: u64) -> bool {
    let Some(model) = qword(companion + 0x20) else { return false };
    let (Some(lo), Some(hi)) = (read::<12>(model + 0x30), read::<12>(model + 0x40)) else { return false };
    let f = |b: &[u8; 12], i: usize| f32::from_le_bytes(b[i * 4..][..4].try_into().unwrap());
    let (min_z, max_z) = (f(&lo, 2), f(&hi, 2));
    let (w, d) = (f(&hi, 0) - f(&lo, 0), f(&hi, 1) - f(&lo, 1));
    (-1.2..=-0.8).contains(&min_z) && (0.6..=1.3).contains(&max_z) && (0.2..=1.6).contains(&w) && (0.1..=1.6).contains(&d)
}

/// The nearest person to `near` that is not the player or taken, one who
/// is walking if there is one (their AI keeps the walk cycle playing while
/// the hooks place them).
fn borrow(base: u64, player: &Player, me: u64, near: [f32; 3], taken: &[u64], walking: &[u64]) -> Option<(Puppet, f32, bool)> {
    let people: Vec<_> = entities(base, player)
        .into_iter()
        .filter(|&e| e != me && !taken.contains(&e))
        .filter_map(|entity| {
            let companion = free_companion(base, player, entity).filter(|&c| is_person(c))?;
            let handle = crate::vehicle::handle_of(companion);
            Some((Puppet { entity, companion, owned: false, model: None, handle }, distance(crate::player::block(entity)?, near)))
        })
        .filter(|&(_, d)| d <= REACH)
        .collect();
    let nearest = |only_walking: bool| {
        people.iter().filter(|(p, _)| !only_walking || walking.contains(&p.entity)).min_by(|a, b| a.1.total_cmp(&b.1)).copied()
    };
    nearest(true)
        .map(|(p, d)| (p, d, true))
        .or_else(|| nearest(false).map(|(p, d)| (p, d, false)))
}

pub(crate) fn release_puppet(base: u64, player: &Player, id: u16, p: Puppet, why: &str) {
    crate::pin::release(p.companion);
    if p.owned
        && qword(p.companion) == Some(base + player.companion_vtable)
        && crate::vehicle::handle_of(p.companion) == p.handle
    {
        crate::vehicle::unseat_ped(p.companion);
        let ok = crate::experiment::despawn_ped(p.companion);
        log::line(&format!(
            "puppet: player {id}'s ped {:#x} despawned ({why}, ok={ok})",
            p.entity
        ));
    }
}

fn spawn_puppet(model: u32, at: [f32; 3], heading: f32) -> Option<Puppet> {
    let asset = crate::experiment::ped_asset_hash(model);
    let (entity, companion) = crate::native::while_model_is_available(|| {
        crate::experiment::spawn_ped_model_at(model, at, heading)
    })?;
    let handle = crate::vehicle::handle_of(companion);
    Some(Puppet { entity, companion, owned: true, model: asset, handle })
}

pub(crate) fn spawn_peer_model(asset: u64, at: [f32; 3], heading: f32) -> Option<Puppet> {
    let token = crate::experiment::ped_token_for_asset(asset)?;
    if crate::experiment::loaded_ped_model(token).is_none() {
        crate::native::request_remote_model(token, asset);
        return None;
    }
    spawn_puppet(token, at, heading)
}

/// Writes `blend` and `speed` directly onto `CPed` (`CPedMotionData` at `+0x14b0`)
/// so even a newly spawned ped whose locomotion task is idle animates its gait.
fn apply_cped_motion(base: u64, player: &Player, companion: u64, blend: f32) {
    let Some(cped) = crate::experiment::resolve_cped(base, player, companion) else { return };
    if qword(cped + 0x14b0) != Some(companion) {
        return;
    }
    let speed = blend * 1.9;
    write(cped + 0x1490, &speed.to_le_bytes());
    write(cped + 0x14a0, &blend.to_le_bytes());
    write(cped + 0x14c0, &blend.to_le_bytes());
    write(cped + 0x14d0, &blend.to_le_bytes());
}

/// Once a second: which people near `here` moved since the last look.
fn look(base: u64, player: &Player, me: u64, here: [f32; 3], state: &mut State) {
    let at = Instant::now();
    if state.looked.is_some_and(|t| at.duration_since(t) < WALK_SAMPLE_INTERVAL) {
        return;
    }
    let people = entities(base, player)
        .into_iter()
        .filter(|&e| e != me && free_companion(base, player, e).is_some_and(is_person))
        .filter_map(|e| Some((e, crate::player::block(e)?)))
        .filter(|&(_, p)| distance(p, here) <= REACH)
        .collect();
    state.record_people(at, people);
}

/// An entity with a physics body follows the body (the physics step copies
/// it over), so the body is moved too, and stopped.
fn move_body(base: u64, player: &Player, e: u64, m: &[u8; 64]) {
    let Some(body) = qword(e + 0x20).filter(|&b| b != 0) else { return };
    if qword(body) != Some(base + player.body_vtable) || qword(body + 8) != Some(e) {
        return;
    }
    // The matrix at +0x90, then the velocity (+0xd0) stopped.
    let mut bytes = [0u8; 80];
    bytes[..64].copy_from_slice(m);
    write(body + 0x90, &bytes);
}

/// An entity without a body is copied from its companion each frame (the
/// companion's position block at +0x70 is the one that counts), so the
/// companion is moved too.
fn move_companion(e: u64, m: &[u8; 64]) {
    let Some(c) = qword(e + 0x48).filter(|&c| c != 0) else { return };
    write(c + 0x40, m);
}

fn write(at: u64, bytes: &[u8]) {
    let mut n = 0usize;
    // SAFETY: our own process; a bad address fails the call.
    unsafe {
        windows_sys::Win32::System::Diagnostics::Debug::WriteProcessMemory(
            windows_sys::Win32::System::Threading::GetCurrentProcess(), at as *const _, bytes.as_ptr().cast(), bytes.len(), &mut n)
    };
}

/// Entity +0x28: two more matrices (+0x00 and +0x40, last frame's and this
/// one's, it seems), pointing back at the entity from +0xc0. Left alone they
/// pull the entity back between our writes.
fn move_frames(e: u64, m: &[u8; 64]) {
    let Some(f) = qword(e + 0x28).filter(|&f| f != 0) else { return };
    if qword(f + 0xc0) != Some(e) {
        return;
    }
    write(f, m);
    write(f + 0x40, m);
}

/// Maps horizontal speed (m/s) to GTA's move-blend ratio (0 idle, ~0.8-1.25 walk, 1.25-2.2 run, 2.2-3.0 sprint).
fn speed_to_blend(speed: f32) -> f32 {
    if speed < 0.25 {
        0.0
    } else if speed < 2.2 {
        (speed / 1.9).clamp(0.75, 1.25)
    } else if speed < 4.5 {
        1.25 + (speed - 2.2) / (4.5 - 2.2) * 0.95
    } else {
        (2.2 + (speed - 4.5) / 2.5 * 0.8).clamp(2.2, 3.0)
    }
}

/// Called by the tick each frame (game thread) after the player's update.
pub fn on_tick(base: u64, player: &Player, me: u64, here: [f32; 3]) {
    let Ok(mut state) = STATE.try_lock() else { return };
    let state = state.get_or_insert_with(State::default);
    match crate::online::online_now() {
        None => return,
        Some(false) => {
            crate::native::retain_remote_model(|_| false);
            crate::vehicle::clear_traffic(base, player, me);
            for (_, puppet) in state.ambient_peds.drain() {
                release_puppet(base, player, 0, puppet, "left shared pedestrians session");
            }
            state.ambient_source = 0;
            if !state.puppets.is_empty() {
                log::line(&format!("puppet: story: letting go of {}", state.puppets.len()));
                for (id, p) in state.puppets.drain() {
                    release_puppet(base, player, id, p, "return to story");
                }
            }
            if let Some(&set) = crate::experiment::SET_MATRIX.get() {
                crate::vehicle::sync_remote(base, player, set, me, here, &[], &state.far, false);
            }
            state.peer_blend.clear();
            state.retry.clear();
            state.far.clear();
            if state.looked.take().is_some() {
                state.seen.clear();
                state.walking = None;
            }
            return;
        }
        Some(true) => {}
    }
    if state.hooked.is_none() {
        state.hooked = Some(crate::pin::install(base));
    }
    let Some(peers) = crate::online::peer_positions() else { return };
    if !state.puppets.is_empty() && crate::tick::ticks().is_multiple_of(300) {
        let (mat, mot) = crate::pin::overridden();
        log::line(&format!("puppet: {mat} AI moves, {mot} motion updates replaced so far"));
    }
    let Some(&set) = crate::experiment::SET_MATRIX.get() else { return };

    // Which peers are close enough for a stand-in; log who crossed the line.
    let near: Vec<u16> = peers
        .iter()
        .filter(|pv| in_view(state.puppets.contains_key(&pv.id), horizontal(here, pv.position)))
        .map(|pv| pv.id)
        .collect();
    for pv in &peers {
        let id = &pv.id;
        let d = horizontal(here, pv.position);
        if near.contains(id) {
            if state.far.remove(id) {
                log::line(&format!("puppet: player {id} is in range again ({d:.0} m)"));
            }
        } else if state.far.insert(*id) {
            log::line(&format!(
                "puppet: player {id} is {d:.0} m away: no stand-in until they are within {SHOW_WITHIN} m"
            ));
        }
    }
    state.far.retain(|id| peers.iter().any(|pv| pv.id == *id));
    state.retry.retain(|id, _| peers.iter().any(|pv| pv.id == *id));

    // Peers gone or out of range, or entities no longer ours to move.
    state.puppets.retain(|id, p| {
        let peer = near.contains(id);
        let available = if crate::vehicle::handle_of(p.companion) != p.handle {
            false
        } else if p.owned {
            if qword(p.companion) == Some(base + player.companion_vtable)
                && let Some(cur) = qword(p.companion + 0x38)
                && owned_companion(base, player, cur) == Some(p.companion)
            {
                p.entity = cur;
                true
            } else {
                false
            }
        } else {
            free_companion(base, player, p.entity) == Some(p.companion)
        };
        if peer && !available {
            log::line(&format!("puppet: player {id}'s stand-in {:#x} went away or became attached", p.entity));
        }
        if !(peer && available) {
            let why = if !peers.iter().any(|pv| pv.id == *id) {
                "no current position"
            } else if !peer {
                "out of range"
            } else {
                "unavailable"
            };
            release_puppet(base, player, *id, *p, why);
            if !p.owned && !peers.iter().any(|pv| pv.id == *id) {
                log::line(&format!("puppet: player {id}'s stand-in {:#x} released: no current position", p.entity));
            }
        }
        peer && available
    });

    let vehicle_assets = crate::vehicle::sync_remote(base, player, set, me, here, &peers, &state.far, true);

    // Use the lowest peer ID for conflicting snapshots of the same seat. The
    // real local occupant keeps their seat. Empty old seats before filling new ones.
    let mut claims = HashMap::new();
    for peer in peers.iter().filter(|p| near.contains(&p.id)) {
        if let Some(v) = peer.vehicle {
            claims.entry((v.id, v.seat)).and_modify(|id: &mut u16| *id = (*id).min(peer.id)).or_insert(peer.id);
        }
    }
    let targets: HashMap<_, _> = peers.iter().filter_map(|p| {
        let v = p.vehicle?;
        (claims.get(&(v.id, v.seat)) == Some(&p.id)).then(|| crate::vehicle::seat_target(me, v)).flatten().map(|seat| (p.id, seat))
    }).collect();
    state.puppets.retain(|&id, p| {
        if p.owned
            && let Some(seat) = crate::vehicle::ped_seat_state(p.companion)
            && targets.get(&id) != Some(&seat)
        {
            // The engine can keep the driver task bound to a remote ped when
            // it is reseated in the same frame. A fresh ped leaves the shared
            // car intact and enters only the new seat.
            if seat.1 == 0 && targets.get(&id).is_some_and(|&(vehicle, _)| vehicle == seat.0) {
                release_puppet(base, player, id, *p, "changed from driver to passenger");
                return false;
            }
            crate::vehicle::unseat_ped(p.companion);
        }
        true
    });

    for &pv in &peers {
        let (id, at, heading, speed) = (pv.id, pv.position, pv.heading, pv.speed);
        if !near.contains(&id) {
            continue;
        }
        if let Some(asset) = pv.model
            && let Some(existing) = state.puppets.get(&id).copied()
            && existing.model != Some(asset)
            && state.retry.get(&id).is_none_or(|retry_at| Instant::now() >= *retry_at)
        {
            if let Some(replacement) = spawn_peer_model(asset, at, heading) {
                release_puppet(base, player, id, existing, "loaded remote model");
                state.puppets.insert(id, replacement);
                state.retry.remove(&id);
                log::line(&format!("puppet: player {id} upgraded to asset {asset:#018x}"));
            } else {
                state.retry.insert(id, Instant::now() + Duration::from_secs(3));
            }
        }
        if !state.puppets.contains_key(&id) {
            if state.retry.get(&id).is_some_and(|t| Instant::now() < *t) {
                continue;
            }
            let spawned = pv.model.and_then(|asset| spawn_peer_model(asset, at, heading)).or_else(|| {
                spawn_puppet(crate::experiment::ped_model_token(me)?, at, heading)
            });
            if let Some(puppet) = spawned {
                let Puppet { entity, companion, model, .. } = puppet;
                log::line(&format!(
                    "puppet: player {id} spawned {entity:#x} (comp {companion:#x})"
                ));
                state.puppets.insert(id, puppet);
                if pv.model.is_some() && model != pv.model {
                    state.retry.insert(id, Instant::now() + Duration::from_secs(3));
                    log::line(&format!("puppet: player {id} using the local model until their model is available"));
                } else {
                    state.retry.remove(&id);
                }
            } else {
                look(base, player, me, here, state);
                let Some(walking) = &state.walking else { continue };
                let taken: Vec<u64> = state.puppets.values().chain(state.ambient_peds.values()).map(|p| p.entity).collect();
                match borrow(base, player, me, here, &taken, walking) {
                    Some((puppet, d, walking)) => {
                        let how = if walking { "walking" } else { "standing: no one nearby is walking" };
                        let entity = puppet.entity;
                        log::line(&format!("puppet: player {id} borrows {entity:#x} ({d:.1} m from you, {how})"));
                        state.puppets.insert(id, puppet);
                        state.retry.remove(&id);
                    }
                    None => {
                        log::line(&format!("puppet: no ped spawned and no person within {REACH} m for player {id}"));
                        state.retry.insert(id, Instant::now() + Duration::from_secs(5));
                        continue;
                    }
                }
            }
        }
        if let Some(p) = state.puppets.get(&id) {
            if p.owned && let Some(&(veh_comp, seat)) = targets.get(&id) {
                crate::pin::release(p.companion);
                state.peer_blend.insert(id, 0.0);
                if crate::vehicle::ped_seat_state(p.companion) != Some((veh_comp, seat)) {
                    crate::vehicle::seat_ped(p.companion, veh_comp, seat as u8);
                }
            } else {
                let target = speed_to_blend(speed);
                let cur = state.peer_blend.entry(id).or_insert(0.0);
                *cur = *cur * 0.7 + target * 0.3;
                if *cur < 0.05 && target == 0.0 {
                    *cur = 0.0;
                }
                let blend = *cur;
                let m = crate::player::matrix(at, heading);
                crate::pin::hold(p.entity, p.companion, &m, blend);
                crate::experiment::set_matrix_full(set, p.entity, &m);
                move_body(base, player, p.entity, &m);
                move_companion(p.entity, &m);
                move_frames(p.entity, &m);
                apply_cped_motion(base, player, p.companion, blend);
            }
            if p.owned && pv.health > 0.0 {
                crate::combat::write_ped_health(p.companion, pv.health);
            }
        }
    }
    let pedestrian_assets = ambient_tick(state, base, player, set, me, here);
    crate::native::retain_remote_model(|hash| {
        vehicle_assets.contains(&hash) || pedestrian_assets.contains(&hash) || peers.iter().any(|peer| near.contains(&peer.id) && peer.model == Some(hash)
            && state.puppets.get(&peer.id).is_none_or(|puppet| puppet.model != Some(hash)))
    });
}

#[cfg(test)]
mod tests {
    use super::{HIDE_BEYOND, HashMap, Instant, SHOW_WITHIN, State, WALK_SAMPLE_INTERVAL, in_view, speed_to_blend};

    #[test]
    fn stand_ins_only_for_nearby_players_with_a_margin() {
        // Not shown yet: only within SHOW_WITHIN.
        assert!(in_view(false, 10.0));
        assert!(in_view(false, SHOW_WITHIN));
        assert!(!in_view(false, SHOW_WITHIN + 1.0));
        assert!(!in_view(false, 1200.0));
        // Shown: kept up to HIDE_BEYOND, so one at the edge doesn't flicker.
        assert!(in_view(true, SHOW_WITHIN + 1.0));
        assert!(in_view(true, HIDE_BEYOND));
        assert!(!in_view(true, HIDE_BEYOND + 1.0));
    }

    #[test]
    fn borrowing_waits_for_two_recent_walk_samples() {
        let mut state = State::default();
        let start = Instant::now();
        state.record_people(start, HashMap::from([(1, [0.0, 0.0, 0.0])]));
        assert!(state.walking.is_none());

        let resumed = start + WALK_SAMPLE_INTERVAL * 3;
        state.record_people(resumed, HashMap::from([(1, [1.0, 0.0, 0.0])]));
        assert!(state.walking.is_none());

        state.record_people(resumed + WALK_SAMPLE_INTERVAL, HashMap::from([(1, [2.0, 0.0, 0.0])]));
        assert_eq!(state.walking.as_deref(), Some(&[1][..]));
    }

    #[test]
    fn blend_gait_ranges() {
        assert_eq!(speed_to_blend(0.0), 0.0);
        assert_eq!(speed_to_blend(0.2), 0.0);
        let walk = speed_to_blend(1.5);
        assert!((0.75..=1.25).contains(&walk), "walk={walk}");
        let run = speed_to_blend(3.3);
        assert!((1.25..=2.2).contains(&run), "run={run}");
        let sprint = speed_to_blend(6.0);
        assert!((2.2..=3.0).contains(&sprint), "sprint={sprint}");
    }
}
