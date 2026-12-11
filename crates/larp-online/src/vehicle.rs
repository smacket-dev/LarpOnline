//! M4: local vehicle detection, remote vehicle proxies, and ped seat sync.

use std::collections::{HashMap, HashSet};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use larp_online_net::proto::{MAX_VEHICLE_SEAT, TRAFFIC_LIMIT, TRAFFIC_SEATS, TrafficCar, VehicleState};

use crate::builds::Player;
use crate::online::PeerView;
use crate::experiment::{PED_SEAT, PED_VEHICLE, PUT_PED_IN_VEH, VEHICLE_BASE, VEH_SEAT_INFO, automobile_token_for_asset, despawn_vehicle, first_loaded_veh_model, is_loaded_veh_model, set_matrix_full, spawn_vehicle_at, vehicle_asset_hash};
use crate::log;
use crate::player::{heading_from_quat, matrix_to_quat, qword, quat_to_matrix, read, unpack};
use crate::puppet::{Puppet, release_puppet, spawn_peer_model};

type PutPedInVehFn = unsafe extern "system" fn(u64, u64, i32, u64, f32);
type PedVehicleFn = unsafe extern "system" fn(u32) -> u64;
type VehSeatInfoFn = unsafe extern "system" fn(u32) -> u64;
type PedSeatFn = unsafe extern "system" fn(u64, u64) -> i32;
type SeatOccupantFn = unsafe extern "system" fn(u64, u32) -> u64;
type Ecs47Fn = unsafe extern "system" fn(u32) -> u64;
type Clear47VehFn = unsafe extern "system" fn(u64, u64);
type Set47FlagFn = unsafe extern "system" fn(u64, u32, u8);
type ClearSeatActiveFn = unsafe extern "system" fn(u64, u64, i32);
type ClearSeatPendingFn = unsafe extern "system" fn(u64, u64);

const GRACED_ORPHAN: Duration = Duration::from_secs(2);
const SHOW_WITHIN: f32 = 120.0;
const HIDE_BEYOND: f32 = 140.0;
const SEAT_OCCUPANT: u64 = 0x04db_6390;
const SEAT_OCCUPANT_ENTRY: [u8; 54] = [
    0x83, 0xfa, 0x0f, 0x77, 0x5f, 0x89, 0xd0, 0x8b, 0x54, 0x81, 0x44, 0x48, 0x81, 0xfa,
    0xff, 0xff, 0x01, 0x00, 0x75, 0x03, 0x31, 0xc0, 0xc3, 0x48, 0x8b, 0x0d, 0x6a, 0x05,
    0xe0, 0x05, 0x89, 0xd0, 0x81, 0xe2, 0x00, 0x00, 0xfe, 0xff, 0x25, 0xff, 0xff, 0x01,
    0x00, 0x4c, 0x8b, 0x41, 0x28, 0x45, 0x8b, 0x04, 0x80, 0xc4, 0x62, 0x38,
];

#[derive(Clone, Copy, PartialEq, Eq)]
struct VehicleEntity {
    comp: u64,
    ent: u64,
    handle: u32,
}

impl VehicleEntity {
    fn read(comp: u64) -> Option<Self> {
        let bytes = read::<0xa0>(comp)?;
        if bytes[0x30] != 2 {
            return None;
        }
        let ent = u64::from_le_bytes(bytes[0x38..0x40].try_into().unwrap());
        let handle = u32::from_le_bytes(bytes[0x9c..0xa0].try_into().unwrap());
        (ent != 0 && handle != 0).then_some(Self { comp, ent, handle })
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
    proxy_asset: u64,
    controller: Option<u16>,
    last_seen: Instant,
}

impl VehicleBinding {
    fn new(entity: VehicleEntity, proxy: bool, now: Instant) -> Self {
        Self { entity, proxy, proxy_asset: 0, controller: None, last_seen: now }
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

    fn update_presence(&mut self, id: u32, occupied_here: bool, remote_nearby: bool, now: Instant) -> bool {
        if !remote_nearby {
            self.release_control(id);
        }
        if occupied_here || remote_nearby {
            self.last_seen = now;
        }
        self.proxy && now.duration_since(self.last_seen) >= GRACED_ORPHAN
    }
}

#[derive(Default)]
struct State {
    vehicles: HashMap<u32, VehicleBinding>,
    local_owner: u16,
    next_seq: u16,
    retry: HashMap<u32, Instant>,
    traffic: HashMap<u32, TrafficReplica>,
}

struct TrafficReplica {
    entity: VehicleEntity,
    model: u64,
    target: (u32, TrafficCar, Instant),
    occupants: [Option<Puppet>; TRAFFIC_SEATS],
    next_occupant_attempt: [Option<Instant>; TRAFFIC_SEATS],
}

impl TrafficReplica {
    fn clear_occupants(&mut self, base: u64, player: &Player) {
        for occupant in &mut self.occupants {
            if let Some(puppet) = occupant.take() {
                release_puppet(base, player, 0, puppet, "shared traffic occupant removed");
            }
        }
    }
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
    let veh_comp = ped_vehicle(ped_comp).filter(|&vehicle| vehicle != 0)?;
    let veh_h = handle_of(veh_comp);
    let si = VEH_SEAT_INFO.get().map(|&f| unsafe { std::mem::transmute::<u64, VehSeatInfoFn>(f)(veh_h) }).unwrap_or(0);
    let seat = if si != 0 {
        PED_SEAT.get().map(|&f| unsafe { std::mem::transmute::<u64, PedSeatFn>(f)(si + 0x40, ped_comp) }).unwrap_or(-1)
    } else {
        -1
    };
    Some((veh_comp, seat))
}

/// Requires a valid native query. A missing vehicle snapshot can also mean a
/// seat is changing or the vehicle's network representation is unavailable.
pub fn confirmed_on_foot(ped: u64) -> bool {
    qword(ped + 0x48).and_then(ped_vehicle) == Some(0)
}

fn ped_vehicle(ped_comp: u64) -> Option<u64> {
    let ped_h = handle_of(ped_comp);
    if ped_h == 0 {
        return None;
    }
    let &pv = PED_VEHICLE.get()?;
    // SAFETY: game thread, validated entry bytes, valid handle.
    Some(unsafe { std::mem::transmute::<u64, PedVehicleFn>(pv)(ped_h) })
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
            if (0..=i32::from(MAX_VEHICLE_SEAT)).contains(&seat) {
                let seats = si + 0x40;
                let offset = seat as u64 * 4;
                // The seat query and the engine's entry routine use +0x44.
                // +0x84 is a separate slot used when exiting a seat.
                let occupant = seats + 0x44 + offset;
                if read::<4>(occupant) == Some(ped_h.to_le_bytes()) {
                    write_bytes(occupant, &0x1ffff_u32.to_le_bytes());
                }
                if read::<4>(seats + 0x84 + offset) == Some(ped_h.to_le_bytes()) {
                    // SAFETY: game thread, verified seat index, same occupant.
                    unsafe {
                        std::mem::transmute::<u64, ClearSeatActiveFn>(base + 0x3770410)(seats, 0, seat);
                    }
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
    if st.traffic.values().any(|replica| replica.entity.comp == veh_comp) {
        // Traffic replicas do not yet participate in player vehicle ownership.
        return None;
    }
    if !(0..=i32::from(MAX_VEHICLE_SEAT)).contains(&seat) {
        return None;
    }
    let entity = VehicleEntity::read(veh_comp)?;
    let m = read_matrix(entity.ent)?;
    let mut block = [0u8; 16];
    block.copy_from_slice(&m[48..]);
    let position = unpack(block);
    let quat = matrix_to_quat(&m);
    let velocity = read_velocity(base, player, entity.ent);
    let id = st.local_id(entity, Instant::now());
    let bound = &st.vehicles[&id];
    let model = if bound.proxy {
        bound.proxy_asset
    } else {
        qword(veh_comp + 0x20).and_then(vehicle_asset_hash).unwrap_or(0)
    };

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

pub(crate) fn network_vehicle(id: u32) -> Option<u64> {
    let guard = STATE.try_lock().ok()?;
    let entity = guard.as_ref()?.vehicles.get(&id)?.entity;
    entity.is_live().then_some(entity.comp)
}

fn controller_priority(peer_id: u16, seat: i32) -> (bool, u16) {
    (seat != 0, peer_id)
}

fn pick_controlling_peer(a: (u16, VehicleState), b: (u16, VehicleState)) -> (u16, VehicleState) {
    if controller_priority(a.0, i32::from(a.1.seat)) <= controller_priority(b.0, i32::from(b.1.seat)) { a } else { b }
}

fn remote_drives(local_seat: Option<i32>, local_peer: u16, remote: (u16, VehicleState)) -> bool {
    // A passenger reports the car they are riding in. Feeding that transform
    // back when the driver gets out makes a parked or coasting car jump.
    remote.1.seat == 0 && local_seat.is_none_or(|seat| seat != 0 || remote.0 < local_peer)
}

fn horiz_dist(a: [f32; 3], b: [f32; 3]) -> f32 {
    ((a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2)).sqrt()
}

pub(crate) fn sample_traffic(base: u64, player: &Player, ped: u64, here: [f32; 3], radius: f32) -> [Option<TrafficCar>; TRAFFIC_LIMIT] {
    let mut cars = [None; TRAFFIC_LIMIT];
    let Ok(guard) = STATE.try_lock() else { return cars };
    let local_vehicle = qword(ped + 0x48).and_then(ped_vehicle);
    let mut nearby: Vec<_> = crate::puppet::pool_members(base + player.veh_pool, 2048)
        .into_iter().filter_map(|comp| {
            if local_vehicle == Some(comp)
                || guard.as_ref().is_some_and(|state| state.vehicles.values().any(|bound| bound.entity.comp == comp))
            {
                return None;
            }
            let entity = VehicleEntity::read(comp)?;
            let position = crate::player::block(entity.ent)?;
            let distance = position.into_iter().zip(here).map(|(a, b)| (a - b).powi(2)).sum::<f32>();
            if !distance.is_finite() || distance > radius * radius { return None; }
            let model = vehicle_asset_hash(qword(comp + 0x20)?)?;
            automobile_token_for_asset(model)?;
            let matrix = read_matrix(entity.ent)?;
            let quat = matrix_to_quat(&matrix);
            let velocity = read_velocity(base, player, entity.ent);
            Some((distance, entity, TrafficCar { id: entity.handle, model, position, quat, velocity, occupants: [0; TRAFFIC_SEATS] }))
        }).collect();
    nearby.sort_unstable_by(|a, b| a.0.total_cmp(&b.0));
    let seat_query = read(base + SEAT_OCCUPANT) == Some(SEAT_OCCUPANT_ENTRY);
    for (slot, (_, entity, mut car)) in cars.iter_mut().zip(nearby) {
        if seat_query {
            car.occupants = sample_traffic_occupants(base, player, entity);
        }
        *slot = Some(car);
    }
    cars
}

fn sample_traffic_occupants(base: u64, player: &Player, entity: VehicleEntity) -> [u64; TRAFFIC_SEATS] {
    let Some(&info) = VEH_SEAT_INFO.get() else { return [0; TRAFFIC_SEATS] };
    // SAFETY: the game thread owns this live vehicle and checked the query entry.
    let info = unsafe { std::mem::transmute::<u64, VehSeatInfoFn>(info)(entity.handle) };
    if info == 0 { return [0; TRAFFIC_SEATS]; }
    // SAFETY: sample_traffic verified the engine's seat lookup before calling here.
    let occupant = unsafe { std::mem::transmute::<u64, SeatOccupantFn>(base + SEAT_OCCUPANT) };
    std::array::from_fn(|seat| {
        // SAFETY: the seat block is live and the native bounds checks the seat index.
        let comp = unsafe { occupant(info + 0x40, seat as u32) };
        if comp == 0 || qword(comp) != Some(base + player.companion_vtable) { return 0; }
        qword(comp + 0x38).and_then(crate::experiment::ped_model_token)
            .and_then(crate::experiment::ped_asset_hash).unwrap_or(0)
    })
}

pub(crate) fn clear_traffic(base: u64, player: &Player, ped: u64) {
    let Ok(mut guard) = STATE.try_lock() else { return };
    let Some(state) = guard.as_mut().filter(|state| !state.traffic.is_empty()) else { return };
    let local_ped = qword(ped + 0x48);
    let occupied = local_ped.and_then(ped_vehicle);
    for (id, mut replica) in state.traffic.drain() {
        replica.clear_occupants(base, player);
        crate::pin::release_vehicle(replica.entity.ent);
        if replica.entity.is_live() {
            if occupied == Some(replica.entity.comp) && let Some(local_ped) = local_ped {
                unseat_ped(local_ped);
            }
            let removed = despawn_vehicle(replica.entity.comp);
            log::line(&format!("traffic: removed shared car {id:#010x} on source change or leave, ok={removed}"));
        }
    }
}

pub(crate) fn sync_traffic(
    base: u64, player: &Player, set: u64, ped: u64, here: [f32; 3],
    update: Option<(u32, &[Option<TrafficCar>; TRAFFIC_LIMIT])>, radius: f32,
) -> Vec<u64> {
    let Ok(mut guard) = STATE.try_lock() else { return Vec::new() };
    let state = guard.get_or_insert_with(State::default);
    let local = qword(ped + 0x48).and_then(ped_vehicle);
    let visible: Vec<_> = update.iter().flat_map(|(_, cars)| cars.iter().flatten())
        .filter(|car| horiz_dist(here, car.position) <= radius && (here[2] - car.position[2]).abs() < 20.0)
        .collect();
    state.traffic.retain(|id, replica| {
        if !replica.entity.is_live() {
            crate::pin::release_vehicle(replica.entity.ent);
            replica.clear_occupants(base, player);
            return false;
        }
        if local == Some(replica.entity.comp) {
            crate::pin::release_vehicle(replica.entity.ent);
            return true;
        }
        if visible.iter().any(|car| car.id == *id && car.model == replica.model) { return true; }
        crate::pin::release_vehicle(replica.entity.ent);
        replica.clear_occupants(base, player);
        let removed = despawn_vehicle(replica.entity.comp);
        log::line(&format!("traffic: removed shared car {id:#010x}, ok={removed}"));
        false
    });
    let Some((seq, _)) = update else { return Vec::new() };
    let now = Instant::now();
    let mut needed = Vec::new();
    for car in visible {
        if let std::collections::hash_map::Entry::Vacant(entry) = state.traffic.entry(car.id) {
            let Some(model) = automobile_token_for_asset(car.model) else { continue };
            if !is_loaded_veh_model(model) {
                crate::native::request_remote_model(model, car.model);
                needed.push(car.model);
                continue;
            }
            let Some(comp) = crate::native::while_model_is_available(|| {
                spawn_vehicle_at(model, car.position, heading_from_quat(car.quat))
            }) else { continue };
            let Some(entity) = VehicleEntity::read(comp) else {
                despawn_vehicle(comp);
                continue;
            };
            log::line(&format!("traffic: spawned shared car {:#010x}, asset {:#018x}", car.id, car.model));
            entry.insert(TrafficReplica {
                entity, model: car.model, target: (seq, *car, now),
                occupants: [None; TRAFFIC_SEATS], next_occupant_attempt: [None; TRAFFIC_SEATS],
            });
        }
        let replica = state.traffic.get_mut(&car.id).unwrap();
        if local == Some(replica.entity.comp) { continue; }
        if replica.target.0 != seq { replica.target = (seq, *car, now); }
        let entity = replica.entity;
        let (_, snapshot, received) = replica.target;
        let horizon = now.duration_since(received).as_secs_f32().min(0.35);
        let goal = std::array::from_fn::<_, 3, _>(|axis| snapshot.position[axis] + snapshot.velocity[axis] * horizon);
        let from = crate::player::block(entity.ent).unwrap_or(goal);
        let at = std::array::from_fn(|axis| from[axis] + (goal[axis] - from[axis]) * 0.2);
        let matrix = quat_to_matrix(snapshot.quat, at);
        crate::pin::hold_vehicle(entity.ent, &matrix);
        set_matrix_full(set, entity.ent, &matrix);
        apply_veh_motion(base, player, entity.comp, entity.ent, &matrix, snapshot.velocity);
        sync_traffic_occupants(base, player, car, replica, at, now, &mut needed);
    }
    needed
}

fn sync_traffic_occupants(
    base: u64, player: &Player, car: &TrafficCar, replica: &mut TrafficReplica,
    at: [f32; 3], now: Instant, needed: &mut Vec<u64>,
) {
    for (seat, &model) in car.occupants.iter().enumerate() {
        let occupant = &mut replica.occupants[seat];
        let retry = &mut replica.next_occupant_attempt[seat];
        if let Some(puppet) = *occupant
            && (puppet.model != Some(model) || handle_of(puppet.companion) != puppet.handle)
        {
            release_puppet(base, player, 0, puppet, "shared traffic seat changed");
            *occupant = None;
            *retry = None;
        }
        if model == 0 { continue; }
        if occupant.is_none() {
            needed.push(model);
            if retry.is_some_and(|next| now < next) { continue; }
            *retry = Some(now + Duration::from_millis(400));
            *occupant = spawn_peer_model(model, at, heading_from_quat(car.quat));
        }
        let Some(puppet) = *occupant else { continue };
        let target = (replica.entity.comp, seat as i32);
        if ped_seat_state(puppet.companion) == Some(target) { continue; }
        seat_ped(puppet.companion, target.0, seat as u8);
        if ped_seat_state(puppet.companion) == Some(target) {
            log::line(&format!("traffic: seated asset {model:#018x} in car {:#010x} seat {seat}", car.id));
        } else {
            release_puppet(base, player, 0, puppet, "shared traffic seat unavailable");
            *occupant = None;
            *retry = Some(now + Duration::from_secs(2));
        }
    }
}

/// Updates remote vehicles and returns assets that still need a streaming request.
pub fn sync_remote(
    base: u64,
    player: &Player,
    set_matrix: u64,
    ped: u64,
    here: [f32; 3],
    peers: &[PeerView],
    far: &HashSet<u16>,
    online: bool,
) -> Vec<u64> {
    let Ok(mut guard) = STATE.try_lock() else { return Vec::new() };
    let st = guard.get_or_insert_with(State::default);
    if !online {
        st.clear(ped);
        st.local_owner = 0;
        return Vec::new();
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
        let remote_nearby = owners.get(&vid).is_some_and(|(_, v)| horiz_dist(here, v.position) <= HIDE_BEYOND);
        if bound.update_presence(vid, occupied_here, remote_nearby, now) {
            despawn_vehicle(entity.comp);
            log::line(&format!("vehicle: despawned remote {vid:#x}"));
            return false;
        }
        true
    });
    st.retry.retain(|id, _| owners.contains_key(id));

    let mut needed_assets = Vec::new();
    for (vid, (owner_id, v)) in owners {
        let dist = horiz_dist(here, v.position);
        if !st.vehicles.contains_key(&vid) {
            if dist > SHOW_WITHIN {
                continue;
            }
            let requested_model = (v.model != 0).then(|| automobile_token_for_asset(v.model)).flatten();
            let retry_due = st.retry.get(&vid).is_none_or(|t| now >= *t);
            if let Some(token) = requested_model {
                needed_assets.push(v.model);
                if !is_loaded_veh_model(token) {
                    // Wait for the real car before allowing a local player to board.
                    crate::native::request_remote_model(token, v.model);
                    continue;
                }
            }
            if !retry_due { continue; }
            let model = requested_model.or_else(first_loaded_veh_model);
            let Some(model) = model else {
                st.retry.insert(vid, now + Duration::from_secs(3));
                continue;
            };
            let Some(comp) = crate::native::while_model_is_available(|| {
                spawn_vehicle_at(model, v.position, heading_from_quat(v.quat))
            }) else {
                log::line(&format!("vehicle: failed spawning remote {vid:#x} (model {model:#x})"));
                st.retry.insert(vid, now + Duration::from_secs(3));
                continue;
            };
            let Some(entity) = VehicleEntity::read(comp) else {
                despawn_vehicle(comp);
                continue;
            };
            let mut bound = VehicleBinding::new(entity, true, now);
            bound.proxy_asset = v.model;
            st.vehicles.insert(vid, bound);
            st.retry.remove(&vid);
            if requested_model.is_some() {
                needed_assets.pop();
            }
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
    needed_assets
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
        assert!(!remote_drives(Some(1), 4, passenger));
        assert!(!remote_drives(None, 2, passenger));
        assert!(remote_drives(None, 2, driver));
        // Both clients converge on the same driver when their seat changes cross in flight.
        assert!(remote_drives(Some(0), 4, driver));
        assert!(!remote_drives(Some(0), 3, (4, dummy_veh(0))));
    }

    #[test]
    fn a_local_passenger_keeps_the_vehicle_when_the_remote_driver_disappears() {
        let start = Instant::now();
        let entity = VehicleEntity { comp: 101, ent: 102, handle: 103 };
        let mut proxy = VehicleBinding::new(entity, true, start);
        proxy.controller = Some(3);
        assert!(!proxy.update_presence(42, true, true, start));
        assert_eq!(proxy.controller, Some(3));

        let now = start + GRACED_ORPHAN;
        assert!(!proxy.update_presence(42, true, false, now));
        assert_eq!(proxy.controller, None);
        assert_eq!(proxy.last_seen, now);
        assert!(!proxy.update_presence(42, false, false, now));
        assert!(proxy.update_presence(42, false, false, now + GRACED_ORPHAN));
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
