//! M3 groundwork: does writing a ped's position from the tick stick?
//!
//! A development channel: put a line in `larp_online.cmd` beside the DLL and
//! the mod runs it on the game thread, then logs the player's position for
//! a few seconds. The file is deleted once read.
//!
//! ```text
//! nudge DX DY DZ          add the offset to the position once
//! goto X Y Z              put the player at world X Y Z once
//! hold DX DY DZ FRAMES    keep position = (position when it started) + offset for FRAMES frames
//! place DX DY DZ          move the player by the offset through the engine's set-matrix (marks it moved)
//! watch ped+OFF [SECS]    log what writes 8 bytes at the player ped + OFF (hex), for SECS (default 20)
//! watch title+RVA [SECS]  the same at the title + RVA (hex)
//! watchx title+RVA [SECS] log calls of the code at title + RVA (callers and rcx, rdx, r8, r9)
//! online | story          switch mode (see `online`)
//!
//! Writes go to the ped's position block (local offset plus packed cell,
//! [`crate::player::pack`]) as one 16-byte write on the game thread.
//! ```

use std::sync::Mutex;
use std::time::Duration;

use windows_sys::Win32::System::Diagnostics::Debug::WriteProcessMemory;
use windows_sys::Win32::System::Threading::GetCurrentProcess;

use crate::log;

pub const FILE: &str = "larp_online.cmd";

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Command {
    Nudge([f32; 3]),
    Goto([f32; 3]),
    Place([f32; 3]),
    /// To world coordinates through the engine's set-matrix (used by the mode switch).
    Hold { offset: [f32; 3], frames: u32 },
    SpawnPed,
    DespawnPed,
    Vehs,
    PopulationScanCompare,
    SpawnVeh(Option<u32>),
    DespawnVeh,
    SeatMe(u32),
    SeatNetworkVehicle(u32, u8),
    SeatPed(u32),
    Unseat,
    Clock(u32, u32),
    Weather(u32),
    NativeTimer,
    DoorStatus(Option<u64>),
    DoorSet(u64, bool),
    ScriptContext,
    ArenaStatus,
}

/// Where a watch goes, resolved when it starts.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Spot {
    Ped(u64),
    Title(u64),
}

pub fn parse_watch(line: &str) -> Option<(Spot, u64, crate::watch::Kind)> {
    let mut words = line.split_whitespace();
    let kind = match words.next()? {
        "watch" => crate::watch::Kind::Write,
        "watchx" => crate::watch::Kind::Execute,
        _ => return None,
    };
    let spot = words.next()?;
    let secs = words.next().map_or(Some(20), |s| s.parse().ok())?;
    let hex = |s: &str| u64::from_str_radix(s.trim_start_matches("0x"), 16).ok();
    let spot = if let Some(o) = spot.strip_prefix("ped+") {
        Spot::Ped(hex(o)?)
    } else {
        Spot::Title(hex(spot.strip_prefix("title+")?)?)
    };
    Some((spot, secs, kind))
}

pub fn parse(line: &str) -> Option<Command> {
    let mut words = line.split_whitespace();
    let verb = words.next()?;
    if verb == "seatnet" {
        let id = u32::from_str_radix(words.next()?.trim_start_matches("0x"), 16).ok()?;
        let seat: u8 = words.next()?.parse().ok()?;
        return (id != 0 && seat <= 15 && words.next().is_none()).then_some(Command::SeatNetworkVehicle(id, seat));
    }
    if verb == "door-status" {
        return match (words.next(), words.next()) {
            (None, _) => Some(Command::DoorStatus(None)),
            (Some(hash), None) => u64::from_str_radix(hash.trim_start_matches("0x"), 16).ok()
                .filter(|&hash| hash != 0).map(|hash| Command::DoorStatus(Some(hash))),
            _ => None,
        };
    }
    if verb == "door-set" {
        let hash = u64::from_str_radix(words.next()?.trim_start_matches("0x"), 16).ok()?;
        let open = match words.next()? { "open" => true, "close" => false, _ => return None };
        return (hash != 0 && words.next().is_none()).then_some(Command::DoorSet(hash, open));
    }
    if verb == "spawnveh" {
        return match (words.next(), words.next()) {
            (None, _) => Some(Command::SpawnVeh(None)),
            (Some(s), None) => {
                let m = if let Some(h) = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
                    u32::from_str_radix(h, 16).ok()?
                } else {
                    s.parse().ok()?
                };
                Some(Command::SpawnVeh(Some(m)))
            }
            _ => None,
        };
    }
    if verb == "weather" {
        return match (words.next(), words.next()) {
            (Some(w), None) => crate::world::parse_weather(w).map(Command::Weather),
            _ => None,
        };
    }
    let nums: Vec<f32> = words.map(str::parse).collect::<Result<_, _>>().ok()?;
    match (verb, nums.as_slice()) {
        ("nudge", [x, y, z]) => Some(Command::Nudge([*x, *y, *z])),
        ("goto", [x, y, z]) => Some(Command::Goto([*x, *y, *z])),
        ("place", [x, y, z]) => Some(Command::Place([*x, *y, *z])),
        ("hold", [x, y, z, n]) if *n >= 1.0 => Some(Command::Hold { offset: [*x, *y, *z], frames: *n as u32 }),
        ("spawnped", []) => Some(Command::SpawnPed),
        ("despawnped", []) => Some(Command::DespawnPed),
        ("vehs", []) => Some(Command::Vehs),
        ("population-scan-compare", []) => Some(Command::PopulationScanCompare),
        ("despawnveh", []) => Some(Command::DespawnVeh),
        ("seatme", [s]) if *s >= 0.0 => Some(Command::SeatMe(*s as u32)),
        ("seatped", [s]) if *s >= 0.0 => Some(Command::SeatPed(*s as u32)),
        ("unseat", []) => Some(Command::Unseat),
        ("native-timer", []) => Some(Command::NativeTimer),
        ("script-context", []) => Some(Command::ScriptContext),
        ("arena-status", []) => Some(Command::ArenaStatus),
        ("clock", [h, m]) if (0.0..24.0).contains(h) && (0.0..60.0).contains(m) => Some(Command::Clock(*h as u32, *m as u32)),
        _ => None,
    }
}

/// What the tick is doing: a command waiting, or a hold in progress.
enum Running {
    Idle,
    Pending(Command),
    Holding { target: [f32; 3], left: u32 },
    /// Log the position for this many more frames after a write.
    Watching { frames: u32, every: u32 },
}

static STATE: Mutex<Running> = Mutex::new(Running::Idle);

/// Puts `ped` at world `to` (its position block, one 16-byte write).
fn write(ped: u64, to: [f32; 3]) -> bool {
    let bytes = crate::player::pack(to);
    let mut n = 0usize;
    // SAFETY: our own process; a bad address fails the call.
    let ok = unsafe {
        WriteProcessMemory(GetCurrentProcess(), (ped + crate::player::BLOCK) as *const _, bytes.as_ptr().cast(), 16, &mut n)
    };
    ok != 0 && n == 16
}

fn fmt(v: [f32; 3]) -> String {
    format!("{:.2} {:.2} {:.2}", v[0], v[1], v[2])
}

const WATCH_FRAMES: u32 = 150;

type SetMatrix = unsafe extern "system" fn(u64, *const u8);
type CreatePedFn = unsafe extern "system" fn(*const u8, u32, *const f32, *const f32) -> u64;
type SetPedTypeFn = unsafe extern "system" fn(u64, u32);
type SetCompPosFn = unsafe extern "system" fn(u64, *const f32);
type AssetLookupFn = unsafe extern "system" fn(u64, *mut u32, u8) -> u64;
static ASSET_LOOKUP: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
#[repr(C, align(16))]
struct AlignedPos([f32; 4]);
type DeletePedFn = unsafe extern "system" fn(u64);
type CreateVehFn = unsafe extern "system" fn(*const u8) -> u64;
type VehDescCtorFn = unsafe extern "system" fn(*mut u8) -> u64;
type DeleteVehFn = unsafe extern "system" fn(u64, u8) -> u8;
type VehSeatInfoFn = unsafe extern "system" fn(u32) -> u64;
type AddVehToWorldFn = unsafe extern "system" fn(u64, u64, *const u8);
type InitVehSeatsFn = unsafe extern "system" fn(u64);
type PutPedInVehFn = unsafe extern "system" fn(u64, u64, i32, u64, f32);
type PedVehicleFn = unsafe extern "system" fn(u32) -> u64;
type PedSeatFn = unsafe extern "system" fn(u64, u64) -> i32;

/// The engine's set-matrix, once its entry bytes check out.
pub static SET_MATRIX: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
pub static CREATE_PED: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
pub static SET_PED_TYPE: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
pub static SET_COMP_POS: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
pub static DELETE_PED: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
pub static CREATE_VEH: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
pub static VEH_DESC_CTOR: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
pub static ADD_VEH_WORLD: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
pub static ATTACH_SEAT: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
pub static SNAP_SEATS: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
pub static DETACH_SEAT: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
pub static INIT_VEH_SEATS: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
pub static PUT_PED_IN_VEH: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
pub static PED_VEHICLE: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
pub static PED_SEAT: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
pub static VEHICLE_BASE: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
pub static WORLD_MGR_ADDR: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
pub static DELETE_VEH: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
pub static PED_ATTACHED: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
pub static VEH_SEAT_INFO: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
static MODEL_TABLE: std::sync::OnceLock<[u64; 3]> = std::sync::OnceLock::new();
static PED_VTABLE: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
static PED_POOLS: std::sync::OnceLock<(u64, [u64; 2])> = std::sync::OnceLock::new();
static ENTITY_POOL_ADDR: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
static VEH_POOL_ADDR: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
static LAST_SPAWNED_COMP: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static LAST_SPAWNED_VEH: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

pub(crate) fn check_fn(base: u64, rva: u64, expected: &[u8], slot: &std::sync::OnceLock<u64>, name: &str) {
    let at = base + rva;
    // SAFETY: the title's mapped code.
    let entry = unsafe { std::slice::from_raw_parts(at as *const u8, expected.len()) };
    if entry == expected {
        slot.get_or_init(|| at);
        log::line(&format!("test: {name} at t+{rva:#x}"));
    } else {
        log::line(&format!("test: {name} entry bytes differ ({entry:02x?})"));
    }
}

/// Checks and keeps the engine's set-matrix and spawn functions.
pub fn init(base: u64, player: &crate::builds::Player) {
    check_fn(base, 0x000b_f810, &[
        0x56, 0x57, 0x55, 0x53, 0x48, 0x85, 0xc9, 0x74, 0x4b, 0x44, 0x8b, 0x15, 0xb4, 0x64, 0x61,
        0x07, 0x4d, 0x85, 0xd2, 0x74, 0x3f, 0x49, 0x89, 0xd1, 0x48, 0x89, 0xc8, 0x31, 0xd2, 0x49,
        0xf7, 0xf2, 0x4c, 0x8d, 0x15, 0x99, 0x64, 0x61, 0x07, 0x48, 0x6b, 0xd2, 0x58, 0x42, 0x8b,
        0x44, 0x12, 0x0c, 0x48, 0x85, 0xc0,
    ], &ASSET_LOOKUP, "model-asset-lookup");
    check_fn(base, player.set_matrix, player.set_matrix_entry, &SET_MATRIX, "set-matrix");
    check_fn(base, player.create_ped, player.create_ped_entry, &CREATE_PED, "create-ped");
    check_fn(base, player.set_ped_type, player.set_ped_type_entry, &SET_PED_TYPE, "set-ped-type");
    check_fn(base, player.set_comp_pos, player.set_comp_pos_entry, &SET_COMP_POS, "set-comp-pos");
    check_fn(base, player.delete_ped, player.delete_ped_entry, &DELETE_PED, "delete-ped");
    check_fn(base, player.create_veh, player.create_veh_entry, &CREATE_VEH, "create-veh");
    check_fn(base, player.veh_desc_ctor, player.veh_desc_ctor_entry, &VEH_DESC_CTOR, "veh-desc-ctor");
    check_fn(base, player.add_veh_to_world, player.add_veh_to_world_entry, &ADD_VEH_WORLD, "add-veh-world");
    check_fn(base, player.attach_seat, player.attach_seat_entry, &ATTACH_SEAT, "attach-seat");
    check_fn(base, player.snap_seats, player.snap_seats_entry, &SNAP_SEATS, "snap-seats");
    check_fn(base, player.detach_seat, player.detach_seat_entry, &DETACH_SEAT, "detach-seat");
    check_fn(base, player.init_veh_seats, player.init_veh_seats_entry, &INIT_VEH_SEATS, "init-veh-seats");
    check_fn(base, player.put_ped_in_vehicle, player.put_ped_in_vehicle_entry, &PUT_PED_IN_VEH, "put-ped-in-veh");
    check_fn(base, player.ped_vehicle, player.ped_vehicle_entry, &PED_VEHICLE, "ped-vehicle");
    check_fn(base, player.ped_seat, player.ped_seat_entry, &PED_SEAT, "ped-seat");
    VEHICLE_BASE.get_or_init(|| base);
    WORLD_MGR_ADDR.get_or_init(|| base + player.world_mgr);
    check_fn(base, player.delete_veh, player.delete_veh_entry, &DELETE_VEH, "delete-veh");
    check_fn(base, player.ped_attached, player.ped_attached_entry, &PED_ATTACHED, "ped-attached");
    check_fn(base, player.veh_seat_info, player.veh_seat_info_entry, &VEH_SEAT_INFO, "veh-seat-info");
    MODEL_TABLE.get_or_init(|| player.model_table.map(|rva| base + rva));
    PED_VTABLE.get_or_init(|| base + player.ped_vtable);
    PED_POOLS.get_or_init(|| (base, player.create_ped_pools));
    ENTITY_POOL_ADDR.get_or_init(|| base + player.entity_pool);
    VEH_POOL_ADDR.get_or_init(|| base + player.veh_pool);
}

/// The factory dereferences its model lookup without a null check. Check
/// the slot before calling it and ensure it names a live ped model.
fn spawn_model(ped: u64) -> Option<u32> {
    use crate::player::{qword, read};

    let comp = qword(ped + 0x48)?;
    let model = qword(comp + 0x20)?;
    let token = u32::from_le_bytes(read::<4>(model + 0x5c)?);
    ped_model_matches(model, token, *MODEL_TABLE.get()?).then_some(token)
}

pub(crate) fn ped_model_token(ped: u64) -> Option<u32> {
    spawn_model(ped)
}

fn ped_model_matches(model: u64, token: u32, [slots, stride, occupancy]: [u64; 3]) -> bool {
    use crate::player::{qword, read};

    let index = u64::from(token & 0x003f_ffff);
    if index == 0x003f_ffff {
        return false;
    }
    let (Some(slots), Some(stride), Some(bitmap)) = (qword(slots), read::<4>(stride), qword(occupancy)) else {
        return false;
    };
    let stride = u64::from(u32::from_le_bytes(stride));
    if slots == 0 || bitmap == 0 || stride < 8 || index >= 8192 * 8 {
        return false;
    }
    let Some([bits]) = bitmap.checked_add(index / 8).and_then(read::<1>) else { return false };
    if bits & (1 << (index % 8)) == 0 {
        return false;
    }
    // The index is 22 bits and the stride is 32 bits.
    let registered = slots.checked_add(stride * index).and_then(qword);
    registered == Some(model)
        && read::<4>(model + 0x5c) == Some(token.to_le_bytes())
        && read::<1>(model + 0x84).is_some_and(|[flags]| flags & 8 != 0)
}

fn registered_model(token: u32) -> Option<u64> {
    use crate::player::{qword, read};

    let &[slots_g, stride_g, bitmap_g] = MODEL_TABLE.get()?;
    let (Some(slots), Some(stride_bytes), Some(bitmap)) = (qword(slots_g), read::<4>(stride_g), qword(bitmap_g)) else {
        return None;
    };
    let stride = u64::from(u32::from_le_bytes(stride_bytes));
    let index = u64::from(token & 0x003f_ffff);
    if stride < 8 || index >= 8192 * 8 {
        return None;
    }
    let [bits] = read::<1>(bitmap.checked_add(index / 8)?)?;
    if bits & (1 << (index % 8)) == 0 {
        return None;
    }
    let model = qword(slots.checked_add(stride.checked_mul(index)?)?).filter(|&p| p != 0)?;
    (read::<4>(model + 0x5c) == Some(token.to_le_bytes())).then_some(model)
}

pub(crate) fn loaded_ped_model(token: u32) -> Option<u32> {
    let model = registered_model(token)?;
    crate::player::read::<1>(model + 0x84).is_some_and(|[flags]| flags & 8 != 0).then_some(token)
}

/// Resolves the asset hash for a registered ped even when the factory cannot use it yet.
pub(crate) fn ped_asset_hash(token: u32) -> Option<u64> {
    let model = registered_model(token)?;
    model_asset_hash(model, 6)
}

/// Resolves a peer's asset hash to this game's current registry token on the game tick.
pub(crate) fn ped_token_for_asset(hash: u64) -> Option<u32> {
    model_token_for_asset(hash, 6)
}

fn model_asset_hash(model: u64, kind: u8) -> Option<u64> {
    if crate::player::read::<1>(model + 0x99)?[0] & 7 != kind {
        return None;
    }
    crate::player::qword(model + 0x60).filter(|&hash| hash != 0)
}

fn model_token_for_asset(hash: u64, kind: u8) -> Option<u32> {
    let &lookup = ASSET_LOOKUP.get()?;
    let mut index = 0x003f_ffff;
    // SAFETY: the lookup is signature-checked, takes an asset hash and writes a token to the out pointer.
    let model = unsafe { std::mem::transmute::<u64, AssetLookupFn>(lookup)(hash, &mut index, 0) };
    if model == 0 { return None; }
    let token = u32::from_le_bytes(crate::player::read::<4>(model + 0x5c)?);
    (token & 0x003f_ffff == index & 0x003f_ffff
        && registered_model(token) == Some(model)
        && model_asset_hash(model, kind) == Some(hash)).then_some(token)
}

/// This vehicle factory is verified for automobile models.
fn is_automobile(model: u64) -> bool {
    crate::player::read::<4>(model + 0x1dc) == Some([0; 4])
}

pub(crate) fn vehicle_asset_hash(model: u64) -> Option<u64> {
    model_asset_hash(model, 5)
}

pub(crate) fn automobile_token_for_asset(hash: u64) -> Option<u32> {
    let token = model_token_for_asset(hash, 5)?;
    is_automobile(registered_model(token)?).then_some(token)
}

fn pool_has_free_slot(global: u64) -> bool {
    use crate::player::{qword, read};

    let Some(pool) = qword(global).filter(|&pool| pool != 0) else { return false };
    let storage = qword(pool).is_some_and(|storage| storage != 0);
    // The allocator compares the low 32 bits to 0x1fffe before popping its free list.
    storage && read::<4>(pool + 0x20).is_some_and(|head| u32::from_le_bytes(head) < 0x1fffe)
}

/// Resolves `CPed` from a companion's handle (`[companion + 0x9c]`) using the ECS table.
pub fn resolve_cped(base: u64, player: &crate::builds::Player, companion: u64) -> Option<u64> {
    use crate::player::{qword, read};

    let handle = u32::from_le_bytes(read::<4>(companion + 0x9c)?);
    if handle & 0x3e_0000 != 0x6_0000 {
        return None;
    }
    let idx = u64::from(handle & 0x1_ffff);
    let [stride_rva, slots_rva, pools_rva] = player.ecs_tables;
    let stride = u64::from(u32::from_le_bytes(read::<4>(base + stride_rva)?));
    let slots = qword(base + slots_rva).filter(|&p| p != 0)?;
    let slot = u16::from_le_bytes(read::<2>(slots + (idx * stride + 0x2c) * 2)?);
    if slot == 0xffff {
        return None;
    }
    let pools = qword(base + pools_rva).filter(|&p| p != 0)?;
    let ped_stride = qword(pools + 0x2c8)?;
    let ped_base = qword(pools + 0x2c0).filter(|&p| p != 0)?;
    Some(ped_base + u64::from(slot) * ped_stride)
}

/// Spawns an owned non-player ped on the game thread at `at` facing `heading`
/// using the model from `model_ped` (e.g. the local player's ped).
/// Returns `(entity, companion)` if the created ped passes link checks.
pub fn spawn_ped_at(model_ped: u64, at: [f32; 3], heading: f32) -> Option<(u64, u64)> {
    spawn_ped_model_at(spawn_model(model_ped)?, at, heading)
}

/// Spawns an owned non-player ped with a validated, currently loaded model token.
pub fn spawn_ped_model_at(model_token: u32, at: [f32; 3], heading: f32) -> Option<(u64, u64)> {
    let &cp = CREATE_PED.get()?;
    let model_idx = loaded_ped_model(model_token)?;
    let &(base, pools) = PED_POOLS.get()?;
    if pools.into_iter().any(|rva| !pool_has_free_slot(base + rva)) {
        return None;
    }
    if !at.iter().all(|v| v.is_finite()) || !heading.is_finite() {
        return None;
    }
    // Bit 1 (`flag = 2`) marks the ped as a player ped and enters the 1-slot
    // player component allocator; `flag = 0` keeps it as an ambient-class ped.
    let flag = 0u8;
    #[repr(C, align(16))]
    struct AlignedMat([f32; 16]);
    let (s, c) = heading.sin_cos();
    let mat = AlignedMat([
        s, -c, 0.0, 0.0,
        c, s, 0.0, 0.0,
        0.0, 0.0, 1.0, 0.0,
        0.0, 0.0, 0.0, 0.0,
    ]);
    let pos = AlignedPos([at[0], at[1], at[2], 0.0]);
    // SAFETY: game thread, entry bytes checked, valid aligned buffers.
    let new_comp = unsafe { std::mem::transmute::<u64, CreatePedFn>(cp)(&flag, model_idx, mat.0.as_ptr(), pos.0.as_ptr()) };
    if new_comp == 0 {
        return None;
    }
    let ent = crate::player::qword(new_comp + 0x38).unwrap_or(0);
    if ent == 0
        || crate::player::qword(ent) != PED_VTABLE.get().copied()
        || crate::player::qword(ent + 0x48) != Some(new_comp)
    {
        return None;
    }
    if let Some(&spt) = SET_PED_TYPE.get() {
        // SAFETY: game thread, entry checked and companion linked to the ped.
        unsafe { std::mem::transmute::<u64, SetPedTypeFn>(spt)(new_comp, 6) };
    }
    if let Some(&scp) = SET_COMP_POS.get() {
        // SAFETY: game thread, entry checked, linked companion and aligned pos.
        unsafe { std::mem::transmute::<u64, SetCompPosFn>(scp)(new_comp, pos.0.as_ptr()) };
    }
    if let Some(&sm) = SET_MATRIX.get() {
        let m = crate::player::matrix(at, heading);
        set_matrix_full(sm, ent, &m);
    }
    Some((ent, new_comp))
}

/// Despawns a ped previously returned by [`spawn_ped_at`] on the game thread.
pub fn despawn_ped(companion: u64) -> bool {
    let Some(&dp) = DELETE_PED.get() else { return false };
    // SAFETY: game thread, entry checked, live companion from CreatePed.
    unsafe { std::mem::transmute::<u64, DeletePedFn>(dp)(companion) };
    true
}

pub(crate) fn first_loaded_veh_model() -> Option<u32> {
    use crate::player::{qword, read};

    let &[slots_g, stride_g, bitmap_g] = MODEL_TABLE.get()?;
    let slots = qword(slots_g).filter(|&p| p != 0)?;
    let stride = u64::from(u32::from_le_bytes(read::<4>(stride_g)?));
    let bitmap = qword(bitmap_g).filter(|&p| p != 0)?;
    if stride < 8 {
        return None;
    }
    for byte_idx in 0u64..8192 {
        let [bits] = read::<1>(bitmap + byte_idx)?;
        if bits == 0 {
            continue;
        }
        for bit in 0u64..8 {
            if bits & (1 << bit) == 0 {
                continue;
            }
            let idx = byte_idx * 8 + bit;
            let Some(model) = qword(slots + idx * stride).filter(|&p| p != 0) else { continue };
            let [flags] = read::<1>(model + 0x84).unwrap_or([0]);
            let [kind] = read::<1>(model + 0x99).unwrap_or([0]);
            let sub = u32::from_le_bytes(read::<4>(model + 0x1dc).unwrap_or([0xff; 4]));
            let token = u32::from_le_bytes(read::<4>(model + 0x5c).unwrap_or([0xff; 4]));
            if flags & 8 != 0 && (kind & 7) == 5 && sub == 0 && (token & 0x3f_ffff) == idx as u32 {
                return Some(token);
            }
        }
    }
    None
}

pub(crate) fn is_loaded_veh_model(token: u32) -> bool {
    let Some(model) = registered_model(token) else { return false };
    crate::player::read::<1>(model + 0x84).is_some_and(|[flags]| flags & 8 != 0)
        && vehicle_asset_hash(model).is_some()
        && is_automobile(model)
}

pub(crate) fn despawn_vehicle(comp: u64) -> bool {
    let Some(&df) = DELETE_VEH.get() else { return false };
    // SAFETY: game thread, live companion returned by spawn_vehicle_at.
    unsafe { std::mem::transmute::<u64, DeleteVehFn>(df)(comp, 0) != 0 }
}

/// Spawns a vehicle on the game thread via `VehicleCreationDesc::ctor` + `CreateVehicle`.
pub fn spawn_vehicle_at(model_idx: u32, at: [f32; 3], heading: f32) -> Option<u64> {
    let &ctor = VEH_DESC_CTOR.get()?;
    let &cv = CREATE_VEH.get()?;
    if !at.iter().all(|v| v.is_finite()) {
        return None;
    }
    #[repr(C, align(16))]
    struct VehDesc([u8; 0x740]);
    let mut desc = VehDesc([0u8; 0x740]);
    // SAFETY: game thread, entry checked, 16-byte aligned 0x740-byte descriptor.
    unsafe { std::mem::transmute::<u64, VehDescCtorFn>(ctor)(desc.0.as_mut_ptr()) };

    let (s, c) = heading.sin_cos();
    let mat: [f32; 16] = [
        s, -c, 0.0, 0.0,
        c, s, 0.0, 0.0,
        0.0, 0.0, 1.0, 0.0,
        at[0], at[1], at[2], 0.0,
    ];
    desc.0[0] = 2; // companion type = Vehicle
    for (i, f) in mat.iter().enumerate() {
        let bytes = f.to_le_bytes();
        desc.0[0x08 + i * 4..][..4].copy_from_slice(&bytes);
        desc.0[0x650 + i * 4..][..4].copy_from_slice(&bytes);
    }
    desc.0[0x630..0x634].copy_from_slice(&model_idx.to_le_bytes());
    desc.0[0x634..0x638].copy_from_slice(&5u32.to_le_bytes());
    desc.0[0x638..0x63c].copy_from_slice(&6u32.to_le_bytes());
    desc.0[0x129] = 0;
    desc.0[0x6e0] = 1;

    // SAFETY: game thread, initialized descriptor.
    let comp = unsafe { std::mem::transmute::<u64, CreateVehFn>(cv)(desc.0.as_ptr()) };
    if comp == 0 {
        return None;
    }
    if let (Some(&mgr_addr), Some(&add_fn)) = (WORLD_MGR_ADDR.get(), ADD_VEH_WORLD.get())
        && let Some(mgr) = crate::player::qword(mgr_addr).filter(|&p| p != 0)
    {
        // SAFETY: game thread, live world manager + newly created companion + initialized desc.
        unsafe { std::mem::transmute::<u64, AddVehToWorldFn>(add_fn)(mgr, comp, desc.0.as_ptr()) };
    }
    if let Some(&init_fn) = INIT_VEH_SEATS.get() {
        // SAFETY: game thread, vehicle companion added to world.
        unsafe { std::mem::transmute::<u64, InitVehSeatsFn>(init_fn)(comp) };
    }
    Some(comp)
}

fn log_vehicles_and_models(ped: u64, player_pos: [f32; 3]) {
    use crate::player::{qword, read};

    if let (Some(&vp_addr), Some(&si_fn)) = (VEH_POOL_ADDR.get(), VEH_SEAT_INFO.get())
        && let Some(pool) = qword(vp_addr).filter(|&p| p != 0)
        && let (Some(storage), Some(meta), Some(words), Some(mask_b)) =
            (qword(pool), read::<8>(pool + 8), qword(pool + 0x28), read::<4>(pool + 0x30))
    {
        let stride = u64::from(u32::from_le_bytes(meta[..4].try_into().unwrap()));
        let cap = u64::from(u32::from_le_bytes(meta[4..].try_into().unwrap())).min(2048);
        let mask = u32::from_le_bytes(mask_b);
        let mut found = 0usize;
        for i in 0..cap {
            let Some(w) = read::<4>(words + i * 4).map(u32::from_le_bytes) else { break };
            if (w & mask) != mask {
                continue;
            }
            let comp = storage + i * stride;
            let [kind] = read::<1>(comp + 0x30).unwrap_or([0]);
            if kind != 2 {
                continue;
            }
            let ent = qword(comp + 0x38).unwrap_or(0);
            let pos = crate::player::block(ent).unwrap_or([0.0; 3]);
            let d2 = (pos[0] - player_pos[0]).powi(2) + (pos[1] - player_pos[1]).powi(2);
            let handle = read::<4>(comp + 0x9c).map(u32::from_le_bytes).unwrap_or(0);
            let si = if handle != 0 { unsafe { std::mem::transmute::<u64, VehSeatInfoFn>(si_fn)(handle) } } else { 0 };
            let drv = if si != 0 { read::<4>(si + 0x84).map(u32::from_le_bytes).unwrap_or(0) } else { 0 };
            let s0 = if si != 0 { read::<4>(si + 0x44).map(u32::from_le_bytes).unwrap_or(0) } else { 0 };
            let body = if ent != 0 { qword(ent + 0x20).unwrap_or(0) } else { 0 };
            let vel = if body != 0 {
                crate::player::read::<12>(body + 0xd0).map(|b| [
                    f32::from_le_bytes(b[0..4].try_into().unwrap()),
                    f32::from_le_bytes(b[4..8].try_into().unwrap()),
                    f32::from_le_bytes(b[8..12].try_into().unwrap()),
                ])
            } else {
                None
            };
            if found < 12 || d2 < 2500.0 {
                log::line(&format!(
                    "test: veh {comp:#x} ent {ent:#x} h {handle:#x} pos {} d {:.1} si {si:#x} s0 {s0:#x} drv {drv:#x} vel {vel:?}",
                    fmt(pos),
                    d2.sqrt(),
                ));
            }
            found += 1;
        }
        log::line(&format!("test: vehs total in CVehicle pool: {found}"));
    }
    if let Some(comp) = qword(ped + 0x48) {
        let ped_h = read::<4>(comp + 0x9c).map(u32::from_le_bytes).unwrap_or(0);
        let in_veh = PED_VEHICLE.get().map(|&f| unsafe { std::mem::transmute::<u64, PedVehicleFn>(f)(ped_h) }).unwrap_or(0);
        let in_seat = if in_veh != 0 {
            let vh = read::<4>(in_veh + 0x9c).map(u32::from_le_bytes).unwrap_or(0);
            let si = VEH_SEAT_INFO.get().map(|&f| unsafe { std::mem::transmute::<u64, VehSeatInfoFn>(f)(vh) }).unwrap_or(0);
            if si != 0 { PED_SEAT.get().map(|&f| unsafe { std::mem::transmute::<u64, PedSeatFn>(f)(si + 0x40, comp) }).unwrap_or(-2) } else { -3 }
        } else {
            -1
        };
        log::line(&format!("test: local ped_h {ped_h:#x} in_veh {in_veh:#x} seat {in_seat}"));
    }
}

/// Moves `ped` to world `to`, keeping its rotation, through the engine.
pub fn set_matrix(function: u64, ped: u64, to: [f32; 3]) -> bool {
    let mut m = [0u8; 64];
    let mut n = 0usize;
    // SAFETY: our own process; a bad address fails the call.
    let ok = unsafe {
        windows_sys::Win32::System::Diagnostics::Debug::ReadProcessMemory(
            GetCurrentProcess(), (ped + 0x50) as *const _, m.as_mut_ptr().cast(), 64, &mut n)
    };
    if ok == 0 || n != 64 {
        return false;
    }
    m[48..].copy_from_slice(&crate::player::pack(to));
    // SAFETY: the engine's own set-matrix, on the game thread, with a live
    // ped (just read) and 64 readable bytes.
    unsafe { std::mem::transmute::<u64, SetMatrix>(function)(ped, m.as_ptr()) };
    true
}

/// Moves a live on-foot ped through its companion's placement routine.
pub fn move_on_foot(ped: u64, to: [f32; 3]) -> bool {
    let (Some(&move_companion), Some(companion)) = (SET_COMP_POS.get(), crate::player::qword(ped + 0x48)) else {
        return false;
    };
    if companion == 0 || crate::player::qword(companion + 0x38) != Some(ped)
        || !crate::vehicle::confirmed_on_foot(ped)
    {
        return false;
    }
    let pos = AlignedPos([to[0], to[1], to[2], 0.0]);
    // SAFETY: the routine's entry was verified, the ped points back to its live
    // companion, the argument is aligned and this runs on the game thread.
    unsafe { std::mem::transmute::<u64, SetCompPosFn>(move_companion)(companion, pos.0.as_ptr()) };
    true
}

/// Sets `e`'s whole matrix through the engine.
pub fn set_matrix_full(function: u64, e: u64, m: &[u8; 64]) {
    // SAFETY: the engine's own set-matrix, on the game thread, with an
    // entity the caller checked and 64 readable bytes.
    unsafe { std::mem::transmute::<u64, SetMatrix>(function)(e, m.as_ptr()) };
}

/// Called by the tick each frame with the player's ped.
pub fn on_tick(ped: u64) {
    PED.store(ped, std::sync::atomic::Ordering::Relaxed);
    let Ok(mut state) = STATE.try_lock() else { return };
    if matches!(*state, Running::Idle) {
        return;
    }
    let Some(position) = crate::player::block(ped) else { return };
    match *state {
        Running::Idle => {}
        Running::Pending(Command::NativeTimer) => {
            crate::native::probe_timer();
            *state = Running::Idle;
        }
        Running::Pending(Command::DoorStatus(hash)) => {
            crate::native::probe_door(hash, None);
            *state = Running::Idle;
        }
        Running::Pending(Command::DoorSet(hash, open)) => {
            crate::native::probe_door(Some(hash), Some(open));
            *state = Running::Idle;
        }
        Running::Pending(Command::ScriptContext) => {
            crate::native::probe_script_context(ped);
            *state = Running::Idle;
        }
        Running::Pending(Command::ArenaStatus) => {
            crate::arena::probe(ped);
            *state = Running::Idle;
        }
        Running::Pending(Command::Nudge(d)) => {
            let to = [position[0] + d[0], position[1] + d[1], position[2] + d[2]];
            let ok = write(ped, to);
            log::line(&format!("test: nudge from {} to {} (write {})", fmt(position), fmt(to), if ok { "ok" } else { "FAILED" }));
            *state = Running::Watching { frames: WATCH_FRAMES, every: 15 };
        }
        Running::Pending(Command::Place(d)) => {
            let to = [position[0] + d[0], position[1] + d[1], position[2] + d[2]];
            let ok = SET_MATRIX.get().is_some_and(|set| set_matrix(*set, ped, to));
            log::line(&format!("test: place {} from {} ({})", fmt(to), fmt(position), if ok { "called" } else { "NOT CALLED" }));
            *state = Running::Watching { frames: WATCH_FRAMES, every: 15 };
        }
        Running::Pending(Command::Goto(to)) => {
            let ok = write(ped, to);
            log::line(&format!("test: goto {} from {} (write {})", fmt(to), fmt(position), if ok { "ok" } else { "FAILED" }));
            *state = Running::Watching { frames: WATCH_FRAMES, every: 15 };
        }
        Running::Pending(Command::Hold { offset, frames }) => {
            let target = [position[0] + offset[0], position[1] + offset[1], position[2] + offset[2]];
            log::line(&format!("test: holding {} for {frames} frames (from {})", fmt(target), fmt(position)));
            *state = Running::Holding { target, left: frames };
        }
        Running::Holding { target, left } => {
            if left % 15 == 0 {
                log::line(&format!("test: before write, position {}", fmt(position)));
            }
            write(ped, target);
            *state = if left <= 1 { Running::Watching { frames: WATCH_FRAMES, every: 15 } } else { Running::Holding { target, left: left - 1 } };
            if left <= 1 {
                log::line("test: hold over, watching");
            }
        }
        Running::Pending(Command::SpawnPed) => {
            *state = Running::Idle;
            let Some((ent, new_comp)) = spawn_ped_at(ped, [position[0] + 2.0, position[1], position[2]], 0.0) else {
                log::line("test: spawnped failed");
                return;
            };
            LAST_SPAWNED_COMP.store(new_comp, std::sync::atomic::Ordering::Relaxed);
            let handle = crate::player::read::<4>(new_comp + 0x9c).map(u32::from_le_bytes).unwrap_or(0);
            let placed = crate::player::block(ent);
            log::line(&format!("test: spawnped -> comp {new_comp:#x} ent {ent:#x} handle {handle:#x} (ent pos {placed:?})"));
        }
        Running::Pending(Command::DespawnPed) => {
            *state = Running::Idle;
            let comp = LAST_SPAWNED_COMP.swap(0, std::sync::atomic::Ordering::Relaxed);
            if comp == 0 {
                log::line("test: despawnped skipped, no spawned ped");
                return;
            }
            if despawn_ped(comp) {
                log::line(&format!("test: despawnped comp {comp:#x} returned"));
            } else {
                log::line("test: delete-ped unavailable");
            }
        }
        Running::Pending(Command::Vehs) => {
            *state = Running::Idle;
            log_vehicles_and_models(ped, position);
        }
        Running::Pending(Command::PopulationScanCompare) => {
            *state = Running::Idle;
            crate::puppet::compare_population_scan(ped);
        }
        Running::Pending(Command::SpawnVeh(model_req)) => {
            *state = Running::Idle;
            let model_idx = model_req.or_else(first_loaded_veh_model);
            let Some(model_idx) = model_idx else {
                log::line("test: spawnveh: no loaded vehicle model found");
                return;
            };
            let fwd = crate::player::read::<8>(ped + 0x60)
                .map(|b| [f32::from_le_bytes(b[..4].try_into().unwrap()), f32::from_le_bytes(b[4..].try_into().unwrap())])
                .filter(|v| v[0].is_finite() && v[1].is_finite() && (v[0] != 0.0 || v[1] != 0.0))
                .unwrap_or([1.0, 0.0]);
            let at = [position[0] + fwd[0] * 2.5, position[1] + fwd[1] * 2.5, position[2] + 0.5];
            let heading = fwd[1].atan2(fwd[0]);
            let Some(veh_comp) = spawn_vehicle_at(model_idx, at, heading) else {
                log::line(&format!("test: spawnveh model {model_idx:#x} failed"));
                return;
            };
            LAST_SPAWNED_VEH.store(veh_comp, std::sync::atomic::Ordering::Relaxed);
            let ent = crate::player::qword(veh_comp + 0x38).unwrap_or(0);
            let vtbl = crate::player::qword(ent).unwrap_or(0);
            let handle = crate::player::read::<4>(veh_comp + 0x9c).map(u32::from_le_bytes).unwrap_or(0);
            let si = VEH_SEAT_INFO.get().map(|&f| unsafe { std::mem::transmute::<u64, VehSeatInfoFn>(f)(handle) }).unwrap_or(0);
            let drv = if si != 0 { crate::player::read::<4>(si + 0x84).map(u32::from_le_bytes).unwrap_or(0) } else { 0 };
            let placed = crate::player::block(ent);
            log::line(&format!(
                "test: spawnveh model {model_idx:#x} -> comp {veh_comp:#x} ent {ent:#x} (vtbl {vtbl:#x}) h {handle:#x} si {si:#x} drv {drv:#x} (pos {placed:?})"
            ));
        }
        Running::Pending(Command::DespawnVeh) => {
            *state = Running::Idle;
            let comp = LAST_SPAWNED_VEH.swap(0, std::sync::atomic::Ordering::Relaxed);
            if comp == 0 {
                log::line("test: despawnveh skipped");
                return;
            }
            let ok = DELETE_VEH.get().is_some_and(|&f| unsafe { std::mem::transmute::<u64, DeleteVehFn>(f)(comp, 0) } != 0);
            log::line(&format!("test: despawnveh comp {comp:#x} -> {ok}"));
        }
        Running::Pending(Command::SeatMe(seat)) => {
            *state = Running::Idle;
            let veh_comp = LAST_SPAWNED_VEH.load(std::sync::atomic::Ordering::Relaxed);
            let ped_comp = crate::player::qword(ped + 0x48).unwrap_or(0);
            if veh_comp != 0 && ped_comp != 0 {
                let veh_h = crate::player::read::<4>(veh_comp + 0x9c).map(u32::from_le_bytes).unwrap_or(0);
                let ped_h = crate::player::read::<4>(ped_comp + 0x9c).map(u32::from_le_bytes).unwrap_or(0);
                if let Some(&f) = PUT_PED_IN_VEH.get() {
                    // SAFETY: game thread, live companion pointers, entry verified.
                    unsafe { std::mem::transmute::<u64, PutPedInVehFn>(f)(ped_comp, veh_comp, seat as i32, 0x18, -1.0) };
                }
                let in_veh = PED_VEHICLE.get().map(|&f| unsafe { std::mem::transmute::<u64, PedVehicleFn>(f)(ped_h) }).unwrap_or(0);
                let si = VEH_SEAT_INFO.get().map(|&f| unsafe { std::mem::transmute::<u64, VehSeatInfoFn>(f)(veh_h) }).unwrap_or(0);
                let got_seat = if si != 0 { PED_SEAT.get().map(|&f| unsafe { std::mem::transmute::<u64, PedSeatFn>(f)(si + 0x40, ped_comp) }).unwrap_or(-2) } else { -3 };
                let s44 = if si != 0 { crate::player::read::<4>(si + 0x44 + u64::from(seat) * 4).map(u32::from_le_bytes).unwrap_or(0) } else { 0 };
                let s84 = if si != 0 { crate::player::read::<4>(si + 0x84 + u64::from(seat) * 4).map(u32::from_le_bytes).unwrap_or(0) } else { 0 };
                log::line(&format!("test: seatme({seat}) -> in_veh={in_veh:#x} (want {veh_comp:#x}) seat={got_seat} si={si:#x} s44={s44:#x} s84={s84:#x}"));
            }
        }
        Running::Pending(Command::SeatNetworkVehicle(id, seat)) => {
            *state = Running::Idle;
            if let Some(vehicle) = crate::vehicle::network_vehicle(id)
                && let Some(ped_comp) = crate::player::qword(ped + 0x48).filter(|&comp| comp != 0)
            {
                crate::vehicle::seat_ped(ped_comp, vehicle, seat);
                let actual = crate::vehicle::ped_seat_state(ped_comp);
                let seated = actual == Some((vehicle, i32::from(seat)));
                log::line(&format!("test: seatnet {id:#010x} seat {seat} -> {seated}"));
            } else {
                log::line(&format!("test: seatnet vehicle {id:#010x} unavailable"));
            }
        }
        Running::Pending(Command::SeatPed(seat)) => {
            *state = Running::Idle;
            let veh_comp = LAST_SPAWNED_VEH.load(std::sync::atomic::Ordering::Relaxed);
            let ped_comp = LAST_SPAWNED_COMP.load(std::sync::atomic::Ordering::Relaxed);
            if veh_comp != 0 && ped_comp != 0 {
                let veh_h = crate::player::read::<4>(veh_comp + 0x9c).map(u32::from_le_bytes).unwrap_or(0);
                let ped_h = crate::player::read::<4>(ped_comp + 0x9c).map(u32::from_le_bytes).unwrap_or(0);
                if let Some(&f) = PUT_PED_IN_VEH.get() {
                    // SAFETY: game thread, live companion pointers, entry verified.
                    unsafe { std::mem::transmute::<u64, PutPedInVehFn>(f)(ped_comp, veh_comp, seat as i32, 0x18, -1.0) };
                }
                let in_veh = PED_VEHICLE.get().map(|&f| unsafe { std::mem::transmute::<u64, PedVehicleFn>(f)(ped_h) }).unwrap_or(0);
                let si = VEH_SEAT_INFO.get().map(|&f| unsafe { std::mem::transmute::<u64, VehSeatInfoFn>(f)(veh_h) }).unwrap_or(0);
                let got_seat = if si != 0 { PED_SEAT.get().map(|&f| unsafe { std::mem::transmute::<u64, PedSeatFn>(f)(si + 0x40, ped_comp) }).unwrap_or(-2) } else { -3 };
                log::line(&format!("test: seatped({seat}) -> in_veh={in_veh:#x} (want {veh_comp:#x}) seat={got_seat}"));
            }
        }
        Running::Pending(Command::Unseat) => {
            *state = Running::Idle;
            if let Some(ped_comp) = crate::player::qword(ped + 0x48) {
                let ok = crate::vehicle::unseat_ped(ped_comp);
                log::line(&format!("test: unseat local ped -> {ok}"));
            }
        }
        Running::Pending(Command::Clock(h, m)) => {
            *state = Running::Idle;
            crate::world::request_change(Some(h as u8), Some(m as u8), None);
        }
        Running::Pending(Command::Weather(hash)) => {
            *state = Running::Idle;
            crate::world::request_change(None, None, Some(hash));
        }
        Running::Watching { frames, every } => {
            if frames % every == 0 {
                log::line(&format!("test: position {}", fmt(position)));
            }
            *state = if frames <= 1 { Running::Idle } else { Running::Watching { frames: frames - 1, every } };
        }
    }
}

/// The player's ped, as the tick last saw it (for `watch ped+..`).
pub static PED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Polls for `larp_online.cmd` in `dir` four times a second.
pub fn watch(dir: std::path::PathBuf, base: u64) {
    let path = dir.join(FILE);
    loop {
        std::thread::sleep(Duration::from_millis(250));
        crate::script_trace::poll();
        crate::online::poll_mission();
        let Ok(text) = std::fs::read_to_string(&path) else { continue };
        let _ = std::fs::remove_file(&path);
        let line = text.trim();
        if let Some(filter) = line.strip_prefix("script-trace ").or_else(|| (line == "script-trace").then_some("")) {
            crate::script_trace::start(filter);
            continue;
        }
        if let Some(message) = line.strip_prefix("chat ") {
            crate::online::send_chat(message);
            continue;
        }
        if line.split_whitespace().next() == Some("race") {
            crate::online::send_chat(&format!("/{line}"));
            continue;
        }
        if let Some(target) = line.strip_prefix("join ") {
            match target.trim().parse::<usize>() {
                Ok(number) => crate::overlay::join_listed(&dir, number),
                Err(_) => crate::online::join_target(&dir, target),
            }
            continue;
        }
        if let Some(page) = line.strip_prefix("servers ").or_else(|| (line == "servers").then_some("1")) {
            if let Ok(page) = page.trim().parse::<usize>() {
                let dir = dir.clone();
                std::thread::spawn(move || crate::overlay::query_servers_list(&dir, page));
            }
            continue;
        }
        match line {
            "switch-trace" => {
                crate::transition::start(base);
                continue;
            }
            "switch-preview" => {
                crate::transition::request_preview(base);
                continue;
            }
            "menu" => {
                crate::overlay::request_menu();
                continue;
            }
            "online" => {
                crate::online::go_online(crate::config::load(&dir));
                continue;
            }
            "story" => {
                crate::online::go_story();
                continue;
            }
            "checkpoint here" => {
                crate::online::checkpoint_here();
                continue;
            }
            "script-hash" => {
                crate::native::request_script_hash();
                continue;
            }
            "script-status" => {
                crate::native::script_probe_status();
                continue;
            }
            _ => {}
        }
        if let Some(token) = line.strip_prefix("script-model ") {
            match u32::from_str_radix(token.trim().trim_start_matches("0x"), 16) {
                Ok(token) => crate::native::request_script_model(token),
                Err(_) => log::line("script model: expected a hexadecimal ped factory token"),
            }
            continue;
        }
        if let Some((spot, secs, kind)) = parse_watch(line) {
            let addr = match spot {
                Spot::Ped(off) => match PED.load(std::sync::atomic::Ordering::SeqCst) {
                    0 => {
                        log::line("test: no player ped yet");
                        continue;
                    }
                    ped => ped + off,
                },
                Spot::Title(rva) => base + rva,
            };
            log::line(&format!("test: watching {spot:?} at {addr:#x}"));
            std::thread::spawn(move || crate::watch::run(addr, secs, kind));
            continue;
        }
        match parse(line) {
            Some(c) => {
                log::line(&format!("test: command {c:?}"));
                *STATE.lock().unwrap_or_else(|e| e.into_inner()) = Running::Pending(c);
            }
            None => log::line(&format!("test: not a command: {line:?}")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spawn_pool_requires_storage_and_a_free_slot() {
        for (storage, head, expected) in [
            (0u64, 7u64, false),
            (1, 0x1_0001_fffe, false),
            (1, 0x1_0000_0007, true),
        ] {
            let pool = [storage, 0, 0, 0, head];
            let global = pool.as_ptr() as u64;
            assert_eq!(pool_has_free_slot((&global as *const u64) as u64), expected);
        }
    }

    #[test]
    fn factory_model_must_be_the_live_model_in_an_occupied_ped_slot() {
        let mut model = [0u8; 0x85];
        model[0x5c..0x60].copy_from_slice(&0x400001u32.to_le_bytes());
        model[0x84] = 8;
        let address = model.as_ptr() as u64;
        let slots = [0u64, address];
        let other_slots = [0u64, address + 1];
        let slot_base = slots.as_ptr() as u64;
        let other_base = other_slots.as_ptr() as u64;
        let stride = 8u32;
        let present = [0b0000_0010u8];
        let missing = [0u8];
        let present_base = present.as_ptr() as u64;
        let missing_base = missing.as_ptr() as u64;
        let table = |base: &u64, bitmap: &u64| {
            [std::ptr::from_ref(base) as u64, std::ptr::from_ref(&stride) as u64, std::ptr::from_ref(bitmap) as u64]
        };
        assert!(ped_model_matches(address, 0x400001, table(&slot_base, &present_base)));
        assert!(!ped_model_matches(address, 0x400002, table(&slot_base, &present_base)));
        assert!(!ped_model_matches(address, 0x3fffff, table(&slot_base, &present_base)));
        assert!(!ped_model_matches(address, 1, table(&slot_base, &missing_base)));
        assert!(!ped_model_matches(address, 1, table(&other_base, &present_base)));
    }

    #[test]
    fn commands() {
        assert_eq!(parse("nudge 5 0 0"), Some(Command::Nudge([5.0, 0.0, 0.0])));
        assert_eq!(parse("goto -5336.5 3495 66"), Some(Command::Goto([-5336.5, 3495.0, 66.0])));
        assert_eq!(parse("place 0 3 0"), Some(Command::Place([0.0, 3.0, 0.0])));
        assert_eq!(parse(" hold 0 3 1.5 60 "), Some(Command::Hold { offset: [0.0, 3.0, 1.5], frames: 60 }));
        assert_eq!(parse("hold 1 2 3"), None);
        assert_eq!(parse("jump"), None);
        use crate::watch::Kind::*;
        assert_eq!(parse_watch("watch ped+80"), Some((Spot::Ped(0x80), 20, Write)));
        assert_eq!(parse_watch("watch title+74db168 60"), Some((Spot::Title(0x74db168), 60, Write)));
        assert_eq!(parse_watch("watchx title+a845f0 30"), Some((Spot::Title(0xa845f0), 30, Execute)));
        assert_eq!(parse_watch("watch here"), None);
        assert_eq!(parse("nudge a b c"), None);
        assert_eq!(parse("door-set 0x9abcdef012345678 open"), Some(Command::DoorSet(0x9abc_def0_1234_5678, true)));
        assert_eq!(parse("door-set 0x9abcdef012345678 close"), Some(Command::DoorSet(0x9abc_def0_1234_5678, false)));
        assert_eq!(parse("door-set 0 close"), None);
        assert_eq!(parse("door-set 9abc unlock"), None);
    }
}
