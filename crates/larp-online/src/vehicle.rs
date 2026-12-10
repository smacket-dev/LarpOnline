//! M4: local vehicle detection, remote vehicle proxies, and ped seat sync.

use std::collections::{HashMap, HashSet};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use larp_online_net::proto::VehicleState;

use crate::builds::Player;
use crate::online::PeerView;
use crate::experiment::{PED_SEAT, PED_VEHICLE, PUT_PED_IN_VEH, VEHICLE_BASE, VEH_SEAT_INFO, despawn_vehicle, first_loaded_veh_model, is_loaded_veh_model, set_matrix_full, spawn_vehicle_at};
use crate::log;
use crate::player::{heading_from_quat, matrix_to_quat, qword, quat_to_matrix, read, unpack};

type PutPedInVehFn = unsafe extern "system" fn(u64, u64, i32, u64, f32);
type PedVehicleFn = unsafe extern "system" fn(u32) -> u64;
type VehSeatInfoFn = unsafe extern "system" fn(u32) -> u64;
type PedSeatFn = unsafe extern "system" fn(u64, u64) -> i32;
type Ecs47Fn = unsafe extern "system" fn(u32) -> u64;
type Clear47VehFn = unsafe extern "system" fn(u64, u64);
type Set47FlagFn = unsafe extern "system" fn(u64, u32, u8);
type ClearSeatActiveFn = unsafe extern "system" fn(u64, u64, i32);
type ClearSeatPendingFn = unsafe extern "system" fn(u64, u64);

const GRACED_ORPHAN: Duration = Duration::from_secs(2);
const SHOW_WITHIN: f32 = 120.0;
const HIDE_BEYOND: f32 = 140.0;

#[derive(Clone, Copy, PartialEq, Eq)]
struct VehicleEntity {
    comp: u64,
    ent: u64,
    handle: u32,
}

impl VehicleEntity {
    fn read(comp: u64) -> Option<Self> {
        if read::<1>(comp + 0x30) != Some([2]) {
            return None;
        }
        let ent = qword(comp + 0x38).filter(|&e| e != 0)?;
        let handle = handle_of(comp);
        (handle != 0).then_some(Self { comp, ent, handle })
    }

    fn is_live(self) -> bool {
        Self::read(self.comp) == Some(self)
    }

    fn same_handle(self, other: Self) -> bool {
        self.comp == other.comp && self.handle == other.handle
    }
}

struct VehicleBinding {
    entity: VehicleEntity,
    proxy: bool,
    controller: Option<u16>,
    last_seen: Instant,
}

impl VehicleBinding {
    fn new(entity: VehicleEntity, proxy: bool, now: Instant) -> Self {
        Self { entity, proxy, controller: None, last_seen: now }
    }

    fn release_control(&mut self, id: u32) {
        if self.controller.take().is_some() {
            crate::pin::release_vehicle(self.entity.ent);
            log::line(&format!("vehicle: released remote control of {id:#x}"));
        }
    }

    fn update_entity(&mut self, id: u32, entity: VehicleEntity) {
        if self.entity != entity {
            self.release_control(id);
            self.entity = entity;
        }
    }
}

#[derive(Default)]
struct State {
    vehicles: HashMap<u32, VehicleBinding>,
    local_owner: u16,
    next_seq: u16,
    retry: HashMap<u32, Instant>,
}

impl State {
    fn local_id(&mut self, entity: VehicleEntity, now: Instant) -> u32 {
        if let Some((&id, bound)) = self.vehicles.iter_mut().find(|(_, bound)| bound.entity.same_handle(entity)) {
            bound.update_entity(id, entity);
            return id;
        }
        loop {
            self.next_seq = self.next_seq.wrapping_add(1).max(1);
            let id = (u32::from(self.local_owner) << 16) | u32::from(self.next_seq);
            if let std::collections::hash_map::Entry::Vacant(slot) = self.vehicles.entry(id) {
                slot.insert(VehicleBinding::new(entity, false, now));
                return id;
            }
        }
    }

    fn clear(&mut self, ped: u64) {
        let occupant = if self.vehicles.values().any(|bound| bound.proxy) {
            qword(ped + 0x48).and_then(|comp| ped_seat_state(comp).map(|(veh, _)| (comp, veh)))
        } else {
            None
        };
        let mut proxies = 0;
        for (id, mut bound) in self.vehicles.drain() {
            bound.release_control(id);
            if bound.proxy
                && let Some(entity) = VehicleEntity::read(bound.entity.comp).filter(|e| e.same_handle(bound.entity))
            {
                if let Some((ped_comp, comp)) = occupant && comp == entity.comp {
                    unseat_ped(ped_comp);
                }
                despawn_vehicle(entity.comp);
                proxies += 1;
            }
        }
        if proxies != 0 {
            log::line(&format!("vehicle: despawned {proxies} remote proxy vehicle(s) (leaving session)"));
        }
        self.retry.clear();
        self.next_seq = 0;
    }
}

static STATE: Mutex<Option<State>> = Mutex::new(None);

pub(crate) fn handle_of(comp: u64) -> u32 {
    read::<4>(comp + 0x9c).map(u32::from_le_bytes).unwrap_or(0)
}

fn model_token(comp: u64) -> Option<u32> {
    let model = qword(comp + 0x20)?;
    let token = u32::from_le_bytes(read::<4>(model + 0x5c)?);
    is_loaded_veh_model(token).then_some(token)
}

fn read_matrix(ent: u64) -> Option<[u8; 64]> {
    let mut m = [0u8; 64];
    let mut got = 0usize;
    // SAFETY: reading live entity transform inside current process.
    let ok = unsafe {
        windows_sys::Win32::System::Diagnostics::Debug::ReadProcessMemory(
            windows_sys::Win32::System::Threading::GetCurrentProcess(),
            (ent + 0x50) as *const _,
            m.as_mut_ptr().cast(),
            64,
            &mut got,
        )
    };
    (ok != 0 && got == 64).then_some(m)
}

fn read_velocity(base: u64, player: &Player, ent: u64) -> [f32; 3] {
    let Some(body) = qword(ent + 0x20).filter(|&b| b != 0) else { return [0.0; 3] };
    if qword(body) != Some(base + player.body_vtable) || qword(body + 8) != Some(ent) {
        return [0.0; 3];
    }
    let Some(b) = read::<12>(body + 0xd0) else { return [0.0; 3] };
    let v = [0, 4, 8].map(|o| f32::from_le_bytes(b[o..o + 4].try_into().unwrap()));
    if v.iter().all(|f| f.is_finite()) { v } else { [0.0; 3] }
}

fn write_bytes(at: u64, bytes: &[u8]) {
    let mut n = 0usize;
    // SAFETY: our own process; bad address fails cleanly.
    unsafe {
        windows_sys::Win32::System::Diagnostics::Debug::WriteProcessMemory(
            windows_sys::Win32::System::Threading::GetCurrentProcess(),
            at as *const _,
            bytes.as_ptr().cast(),
            bytes.len(),
            &mut n,
        )
    };
}

fn apply_veh_motion(base: u64, player: &Player, comp: u64, ent: u64, m: &[u8; 64], vel: [f32; 3]) {
    if let Some(body) = qword(ent + 0x20).filter(|&b| b != 0)
        && qword(body) == Some(base + player.body_vtable)
        && qword(body + 8) == Some(ent)
    {
        let mut buf = [0u8; 80];
        buf[..64].copy_from_slice(m);
        for (i, v) in vel.iter().enumerate() {
            buf[64 + i * 4..][..4].copy_from_slice(&v.to_le_bytes());
        }
        write_bytes(body + 0x90, &buf);
    }
    if comp != 0 {
        write_bytes(comp + 0x40, m);
    }
    if let Some(f) = qword(ent + 0x28).filter(|&f| f != 0)
        && qword(f + 0xc0) == Some(ent)
    {
        write_bytes(f, m);
        write_bytes(f + 0x40, m);
    }
}

/// Returns `(veh_comp, seat)` if `ped_comp` is currently inside a vehicle.
pub fn ped_seat_state(ped_comp: u64) -> Option<(u64, i32)> {
    let ped_h = handle_of(ped_comp);
    if ped_h == 0 {
        return None;
    }
    let &pv = PED_VEHICLE.get()?;
    // SAFETY: game thread, validated entry bytes, valid handle.
    let veh_comp = unsafe { std::mem::transmute::<u64, PedVehicleFn>(pv)(ped_h) };
    if veh_comp == 0 {
        return None;
    }
    let veh_h = handle_of(veh_comp);
    let si = VEH_SEAT_INFO.get().map(|&f| unsafe { std::mem::transmute::<u64, VehSeatInfoFn>(f)(veh_h) }).unwrap_or(0);
    let seat = if si != 0 {
        PED_SEAT.get().map(|&f| unsafe { std::mem::transmute::<u64, PedSeatFn>(f)(si + 0x40, ped_comp) }).unwrap_or(-1)
    } else {
        -1
    };
    Some((veh_comp, seat))
}

/// Warps `ped_comp` into `veh_comp`'s `seat` (`0` = driver) via `put_ped_in_vehicle`.
pub fn seat_ped(ped_comp: u64, veh_comp: u64, seat: u8) {
    let Some(&f) = PUT_PED_IN_VEH.get() else { return };
    // SAFETY: game thread, verified entry bytes, valid companions.
    unsafe { std::mem::transmute::<u64, PutPedInVehFn>(f)(ped_comp, veh_comp, i32::from(seat), 0x18, -1.0) };
}

/// Detaches `ped_comp` from any vehicle it currently occupies.
pub fn unseat_ped(ped_comp: u64) -> bool {
    let Some((veh_comp, seat)) = ped_seat_state(ped_comp) else { return false };
    let Some(&base) = VEHICLE_BASE.get() else { return false };
    let ped_h = handle_of(ped_comp);
    let veh_h = handle_of(veh_comp);
    if let Some(&si_fn) = VEH_SEAT_INFO.get() {
        // SAFETY: game thread, verified handle.
        let si = unsafe { std::mem::transmute::<u64, VehSeatInfoFn>(si_fn)(veh_h) };
        if si != 0 {
            if seat >= 0 {
                // SAFETY: game thread seat array clear (`0x3770410` + `0x14955a0`).
                unsafe {
                    std::mem::transmute::<u64, ClearSeatActiveFn>(base + 0x3770410)(si + 0x40, 0, seat);
                }
            }
            // SAFETY: game thread pending seat clear.
            unsafe {
                std::mem::transmute::<u64, ClearSeatPendingFn>(base + 0x14955a0)(si + 0x40, ped_comp);
            }
        }
    }
    // SAFETY: game thread `ECS[0x47]` clear matching `0x1628c2a`.
    unsafe {
        let ecs47 = std::mem::transmute::<u64, Ecs47Fn>(base + 0x4dd7540)(ped_h);
        if ecs47 != 0 {
            std::mem::transmute::<u64, Clear47VehFn>(base + 0x14ab410)(ecs47, 0);
            std::mem::transmute::<u64, Set47FlagFn>(base + 0x14ab3c0)(ecs47, 5, 0);
        }
    }
    true
}

/// Reads the local player's current vehicle state, if seated in one.
pub fn local_vehicle(base: u64, player: &Player, ped: u64) -> Option<VehicleState> {
    let owner = crate::online::my_id();
    if owner == 0 {
        return None;
    }
    let mut guard = STATE.try_lock().ok()?;
    let st = guard.get_or_insert_with(State::default);
    if st.local_owner != owner {
        st.clear(ped);
        st.local_owner = owner;
    }
    let ped_comp = qword(ped + 0x48)?;
    let (veh_comp, seat) = ped_seat_state(ped_comp)?;
    if seat < 0 || seat > 15 {
        return None;
    }
    let entity = VehicleEntity::read(veh_comp)?;
    let m = read_matrix(entity.ent)?;
    let mut block = [0u8; 16];
    block.copy_from_slice(&m[48..]);
    let position = unpack(block);
    let quat = matrix_to_quat(&m);
    let velocity = read_velocity(base, player, entity.ent);
    let model = model_token(veh_comp).unwrap_or(0);
    let id = st.local_id(entity, Instant::now());

    Some(VehicleState { id, model, seat: seat as u8, position, quat, velocity })
}

/// Finds a live vehicle and reserves the real player's seat for the local player.
pub fn seat_target(ped: u64, v: VehicleState) -> Option<(u64, i32)> {
    let guard = STATE.try_lock().ok()?;
    let bound = guard.as_ref()?.vehicles.get(&v.id)?;
    let seat = (bound.entity.comp, i32::from(v.seat));
    let local_seat = qword(ped + 0x48).and_then(ped_seat_state);
    (bound.entity.is_live() && local_seat != Some(seat)).then_some(seat)
}

fn pick_controlling_peer(a: (u16, VehicleState), b: (u16, VehicleState)) -> (u16, VehicleState) {
    match (a.1.seat == 0, b.1.seat == 0) {
        (true, false) => a,
        (false, true) => b,
        _ if a.0 <= b.0 => a,
        _ => b,
    }
}

fn remote_drives(local_seat: Option<i32>, local_peer: u16, remote: (u16, VehicleState)) -> bool {
    match local_seat {
        Some(0) => false,
        Some(_) => remote.1.seat == 0 || remote.0 < local_peer,
        None => true,
    }
}

fn horiz_dist(a: [f32; 3], b: [f32; 3]) -> f32 {
    ((a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2)).sqrt()
}

/// Updates all remote vehicle proxies for the current frame.
pub fn sync_remote(
    base: u64,
    player: &Player,
    set_matrix: u64,
    ped: u64,
    here: [f32; 3],
    peers: &[PeerView],
    far: &HashSet<u16>,
    online: bool,
) {
    let Ok(mut guard) = STATE.try_lock() else { return };
    let st = guard.get_or_insert_with(State::default);
    if !online {
        st.clear(ped);
        st.local_owner = 0;
        return;
    }

    let now = Instant::now();
    let mut owners: HashMap<u32, (u16, VehicleState)> = HashMap::new();
    for p in peers {
        if far.contains(&p.id) {
            continue;
        }
        if let Some(v) = p.vehicle {
            owners
                .entry(v.id)
                .and_modify(|cur| *cur = pick_controlling_peer(*cur, (p.id, v)))
                .or_insert((p.id, v));
        }
    }

    let local_seat = qword(ped + 0x48).and_then(ped_seat_state);
    let local_peer = st.local_owner;
    st.vehicles.retain(|&vid, bound| {
        let Some(entity) = VehicleEntity::read(bound.entity.comp).filter(|e| e.same_handle(bound.entity)) else {
            bound.release_control(vid);
            return false;
        };
        bound.update_entity(vid, entity);
        let occupied_here = local_seat.is_some_and(|(comp, _)| comp == entity.comp);
        if occupied_here || owners.get(&vid).is_some_and(|(_, v)| horiz_dist(here, v.position) <= HIDE_BEYOND) {
            bound.last_seen = now;
        } else {
            bound.release_control(vid);
            if bound.proxy && now.duration_since(bound.last_seen) >= GRACED_ORPHAN {
                despawn_vehicle(entity.comp);
                log::line(&format!("vehicle: despawned remote {vid:#x}"));
                return false;
            }
        }
        true
    });
    st.retry.retain(|id, _| owners.contains_key(id));

    for (vid, (owner_id, v)) in owners {
        let dist = horiz_dist(here, v.position);
        if !st.vehicles.contains_key(&vid) {
            if dist > SHOW_WITHIN {
                continue;
            }
            if st.retry.get(&vid).is_some_and(|t| now < *t) {
                continue;
            }
            let model = if v.model != 0 && is_loaded_veh_model(v.model) {
                Some(v.model)
            } else {
                first_loaded_veh_model()
            };
            let Some(model) = model else {
                st.retry.insert(vid, now + Duration::from_secs(3));
                continue;
            };
            let Some(comp) = spawn_vehicle_at(model, v.position, heading_from_quat(v.quat)) else {
                log::line(&format!("vehicle: failed spawning remote {vid:#x} (model {model:#x})"));
                st.retry.insert(vid, now + Duration::from_secs(3));
                continue;
            };
            let Some(entity) = VehicleEntity::read(comp) else {
                despawn_vehicle(comp);
                continue;
            };
            st.vehicles.insert(vid, VehicleBinding::new(entity, true, now));
            st.retry.remove(&vid);
            log::line(&format!("vehicle: spawned {vid:#x} model {model:#x} for player {owner_id} -> comp {comp:#x} ent {:#x}", entity.ent));
        }

        let Some(bound) = st.vehicles.get_mut(&vid) else { continue };
        let entity = bound.entity;
        let seat = local_seat.filter(|(comp, _)| *comp == entity.comp).map(|(_, seat)| seat);
        if dist > HIDE_BEYOND || !remote_drives(seat, local_peer, (owner_id, v)) {
            bound.release_control(vid);
            continue;
        }
        if bound.controller.replace(owner_id) != Some(owner_id) {
            let kind = if bound.proxy { "proxy" } else { "local vehicle" };
            log::line(&format!("vehicle: player {owner_id} controls {kind} {vid:#x} (comp {:#x})", entity.comp));
        }
        let m = quat_to_matrix(v.quat, v.position);
        crate::pin::hold_vehicle(entity.ent, &m);
        set_matrix_full(set_matrix, entity.ent, &m);
        apply_veh_motion(base, player, entity.comp, entity.ent, &m, v.velocity);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dummy_veh(seat: u8) -> VehicleState {
        VehicleState {
            id: 42,
            model: 0xb001d04,
            seat,
            position: [0.0; 3],
            quat: [0.0, 0.0, 0.0, 1.0],
            velocity: [0.0; 3],
        }
    }

    #[test]
    fn driver_seat_takes_priority_over_passenger() {
        let pass = (1, dummy_veh(1));
        let drv = (3, dummy_veh(0));
        assert_eq!(pick_controlling_peer(pass, drv).0, 3);
        assert_eq!(pick_controlling_peer(drv, pass).0, 3);
        assert_eq!(pick_controlling_peer((2, dummy_veh(1)), (5, dummy_veh(2))).0, 2);
    }

    #[test]
    fn a_driver_takes_over_the_existing_vehicle_and_passengers_do_not_echo_its_transform() {
        let driver = (3, dummy_veh(0));
        let passenger = (3, dummy_veh(1));
        assert!(remote_drives(Some(1), 2, driver));
        assert!(!remote_drives(Some(0), 2, driver));
        assert!(!remote_drives(Some(0), 4, passenger));
        assert!(!remote_drives(Some(1), 2, passenger));
        assert!(remote_drives(Some(1), 4, passenger));
        assert!(remote_drives(None, 2, driver));
    }

    #[test]
    fn a_vehicle_keeps_its_id_when_its_driver_or_render_entity_changes() {
        let now = Instant::now();
        let mut state = State { local_owner: 2, ..State::default() };
        let entity = VehicleEntity { comp: 1, ent: 2, handle: 3 };
        let local_id = state.local_id(entity, now);
        state.vehicles.get_mut(&local_id).unwrap().controller = Some(3);
        let moved_entity = VehicleEntity { ent: 4, ..entity };
        assert_eq!(state.local_id(moved_entity, now), local_id);
        assert_eq!(state.vehicles[&local_id].entity.ent, 4);
        assert!(!state.vehicles[&local_id].proxy);
        assert_eq!(state.vehicles[&local_id].controller, None);

        let proxy_id = 0x30001;
        let proxy = VehicleEntity { comp: 5, ent: 6, handle: 7 };
        state.vehicles.insert(proxy_id, VehicleBinding::new(proxy, true, now));
        assert_eq!(state.local_id(proxy, now), proxy_id);
        assert!(state.vehicles[&proxy_id].proxy);
        assert_ne!(state.local_id(VehicleEntity { handle: 8, ..proxy }, now), proxy_id);
    }
}
