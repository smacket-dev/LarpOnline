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

use crate::builds::Player;
use crate::log;
use crate::player::{qword, read};

/// How far from the local player an entity may be to be borrowed.
const REACH: f32 = 150.0;
const WALK_SAMPLE_INTERVAL: Duration = Duration::from_secs(1);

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
struct Puppet {
    entity: u64,
    companion: u64,
    owned: bool,
    model: Option<u32>,
    handle: u32,
}

#[derive(Default)]
struct State {
    /// The companion set-matrix hook: tried once, the first time online.
    hooked: Option<bool>,
    puppets: HashMap<u16, Puppet>,
    /// Smoothed move-blend ratio per peer so gait changes ease cleanly.
    peer_blend: HashMap<u16, f32>,
    /// When a peer without a puppet may look for one again.
    retry: HashMap<u16, Instant>,
    /// People nearby and where each was at the last look (about once a
    /// second), to tell the walking ones.
    seen: HashMap<u64, [f32; 3]>,
    walking: Option<Vec<u64>>,
    looked: Option<Instant>,
    /// Peers too far away for a stand-in (for logging the change once).
    far: std::collections::HashSet<u16>,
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

/// The pool's used entities.
fn entities(base: u64, player: &Player) -> Vec<u64> {
    let Some(pool) = qword(base + player.entity_pool) else { return Vec::new() };
    let (Some(storage), Some(sc), Some(words), Some(mask)) = (qword(pool), qword(pool + 8), qword(pool + 0x28), qword(pool + 0x30)) else {
        return Vec::new();
    };
    let (stride, cap) = (sc & 0xffff_ffff, (sc >> 32).min(0x2_0000));
    let mask = mask & 0xffff_ffff;
    // All the slot words in one read (this runs on the game thread).
    let mut wb = vec![0u8; cap as usize * 4];
    let mut got = 0usize;
    // SAFETY: our own process; the buffer's length is passed; a bad address fails the call.
    let ok = unsafe {
        windows_sys::Win32::System::Diagnostics::Debug::ReadProcessMemory(
            windows_sys::Win32::System::Threading::GetCurrentProcess(), words as *const _, wb.as_mut_ptr().cast(), wb.len(), &mut got)
    };
    if ok == 0 || got != wb.len() {
        return Vec::new();
    }
    (0..cap)
        .filter(|&i| u64::from(u32::from_le_bytes(wb[i as usize * 4..][..4].try_into().unwrap())) & mask == mask)
        .map(|i| storage + i * stride)
        .collect()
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

fn release_puppet(base: u64, player: &Player, id: u16, p: Puppet, why: &str) {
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

    crate::vehicle::sync_remote(base, player, set, me, here, &peers, &state.far, true);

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
    for (&id, p) in &state.puppets {
        if p.owned
            && let Some(seat) = crate::vehicle::ped_seat_state(p.companion)
            && targets.get(&id) != Some(&seat)
        {
            crate::vehicle::unseat_ped(p.companion);
        }
    }

    for &pv in &peers {
        let (id, at, heading, speed) = (pv.id, pv.position, pv.heading, pv.speed);
        if !near.contains(&id) {
            continue;
        }
        if let Some(model_token) = pv.model
            && let Some(existing) = state.puppets.get(&id).copied()
        {
            if existing.owned && existing.model != Some(model_token) {
                state.puppets.remove(&id);
                release_puppet(base, player, id, existing, "remote model changed");
                state.peer_blend.remove(&id);
                state.retry.remove(&id);
            } else if !existing.owned
                && state.retry.get(&id).is_none_or(|retry_at| Instant::now() >= *retry_at)
            {
                if let Some((entity, companion)) = crate::experiment::spawn_ped_model_at(model_token, at, heading) {
                    release_puppet(base, player, id, existing, "loaded remote model");
                    let handle = crate::vehicle::handle_of(companion);
                    state.puppets.insert(id, Puppet { entity, companion, owned: true, model: Some(model_token), handle });
                    state.retry.remove(&id);
                    log::line(&format!("puppet: player {id} replaced stand-in with model {model_token:#x}"));
                } else {
                    state.retry.insert(id, Instant::now() + Duration::from_secs(3));
                }
            }
        }
        if !state.puppets.contains_key(&id) {
            if state.retry.get(&id).is_some_and(|t| Instant::now() < *t) {
                continue;
            }
            let spawned = match pv.model {
                Some(model) => crate::experiment::spawn_ped_model_at(model, at, heading),
                None => crate::experiment::spawn_ped_at(me, at, heading),
            };
            if let Some((entity, companion)) = spawned {
                log::line(&format!(
                    "puppet: player {id} spawned {entity:#x} (comp {companion:#x})"
                ));
                let handle = crate::vehicle::handle_of(companion);
                let model = pv.model.or_else(|| crate::experiment::ped_model_token(me));
                state.puppets.insert(id, Puppet { entity, companion, owned: true, model, handle });
                state.retry.remove(&id);
            } else {
                look(base, player, me, here, state);
                let Some(walking) = &state.walking else { continue };
                let taken: Vec<u64> = state.puppets.values().map(|p| p.entity).collect();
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
