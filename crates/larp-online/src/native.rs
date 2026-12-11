//! Engine script context, remote model streaming, and local native diagnostics.

use std::collections::{BTreeMap, VecDeque};
use std::sync::{Mutex, OnceLock};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use crate::log;
use crate::player::{qword, read};

const TIMER_STUB: u64 = 0x03e8_5810;
const TIMER_IMPLEMENTATION: u64 = 0x005f_2ef0;
const TIMER_VALUE: u64 = 0x0abb_ef40;
const DOOR_PHYSICS: u64 = 0x03cd_02b0;
const DOOR_CLOSED: u64 = 0x03cd_3fe0;
const DOOR_TABLE: u64 = 0x07c2_2880;
const DOOR_LOOKUP: u64 = 0x0068_6700;
const DOOR_SET_RATIO: u64 = 0x005e_8200;
const DOOR_OPEN_RATIO: u64 = 0x05fc_6ed8;
const DOOR_TARGET_RATIO_OFFSET: u64 = 0xee;
const DOOR_RETRY_INTERVAL: Duration = Duration::from_millis(200);

#[derive(Default)]
struct ServerDoors {
    pending: BTreeMap<u64, bool>,
    original: BTreeMap<u64, f32>,
    restoring: BTreeMap<u64, f32>,
    last_tick: Option<Instant>,
}

static SERVER_DOORS: OnceLock<Mutex<ServerDoors>> = OnceLock::new();
const DOOR_LOOKUP_BYTES: [u8; 31] = [
    0x41, 0x57, 0x41, 0x56, 0x41, 0x54, 0x56, 0x57, 0x53, 0x48, 0x83, 0xec, 0x28, 0x8b, 0x05, 0x6d,
    0xc2, 0x59, 0x07, 0x48, 0x89, 0xce, 0x49, 0xbf, 0x00, 0x00, 0x00, 0x00, 0xff, 0xff, 0xff,
];
const DOOR_SET_RATIO_BYTES: [u8; 51] = [
    0x56, 0x57, 0x55, 0x53, 0x48, 0x83, 0xec, 0x48, 0xc5, 0xf8, 0x29, 0x74, 0x24, 0x30, 0xc5, 0xf8,
    0x28, 0xf1, 0x48, 0x89, 0xce, 0xc5, 0xf9, 0xc4, 0x8e, 0xea, 0x00, 0x00, 0x00, 0x00, 0x8b, 0x49,
    0x34, 0x44, 0x89, 0xcb, 0x45, 0x89, 0xc1, 0x44, 0x89, 0xc7, 0xc5, 0xf8, 0x28, 0xd6, 0xe8, 0xfd,
    0xfc, 0x62, 0x02,
];
const DOOR_PHYSICS_BYTES: [u8; 83] = [
    0x56, 0x57, 0x48, 0x83, 0xec, 0x28, 0x83, 0x79, 0x10, 0x00, 0x48, 0x89, 0xce, 0x78,
    0x32, 0x48, 0x8d, 0x3d, 0x1a, 0x42, 0xe0, 0x06, 0x48, 0x89, 0xf9, 0xe8, 0x72, 0x48,
    0x33, 0xfc, 0x48, 0x8b, 0x06, 0x48, 0x8b, 0x08, 0xe8, 0x67, 0x38, 0x01, 0x00, 0x48,
    0x8b, 0x4e, 0x08, 0x0f, 0xb6, 0xc0, 0x48, 0x89, 0x01, 0x48, 0x89, 0xf9, 0x48, 0x83,
    0xc4, 0x28, 0x5f, 0x5e, 0xe9, 0xbf, 0xd7, 0x0c, 0x01, 0x48, 0x8b, 0x06, 0x48, 0xb9,
    0x2b, 0x32, 0x68, 0x20, 0xcb, 0x02, 0xf7, 0x03, 0x48, 0x89, 0x08, 0xeb, 0xbc,
];
const DOOR_CLOSED_BYTES: [u8; 83] = [
    0x56, 0x57, 0x48, 0x83, 0xec, 0x28, 0x83, 0x79, 0x10, 0x00, 0x48, 0x89, 0xce, 0x78,
    0x32, 0x48, 0x8d, 0x3d, 0xea, 0x04, 0xe0, 0x06, 0x48, 0x89, 0xf9, 0xe8, 0x42, 0x0b,
    0x33, 0xfc, 0x48, 0x8b, 0x06, 0x48, 0x8b, 0x08, 0xe8, 0x07, 0xd3, 0x00, 0x00, 0x48,
    0x8b, 0x4e, 0x08, 0x0f, 0xb6, 0xc0, 0x48, 0x89, 0x01, 0x48, 0x89, 0xf9, 0x48, 0x83,
    0xc4, 0x28, 0x5f, 0x5e, 0xe9, 0x8f, 0x9a, 0x0c, 0x01, 0x48, 0x8b, 0x06, 0x48, 0xb9,
    0x75, 0x11, 0xce, 0x3a, 0xb6, 0x5e, 0xba, 0xee, 0x48, 0x89, 0x08, 0xeb, 0xbc,
];
const IMPLEMENTATION_BYTES: [u8; 7] = [0x8b, 0x05, 0x4a, 0xc0, 0x5c, 0x0a, 0xc3];
const STUB_BYTES: [u8; 52] = [
    0x56, 0x48, 0x83, 0xec, 0x20, 0x83, 0x79, 0x10, 0x00, 0x48, 0x89, 0xce, 0x78, 0x14,
    0xe8, 0xcd, 0xd6, 0x76, 0xfc, 0x48, 0x8b, 0x4e, 0x08, 0x48, 0x98, 0x48, 0x89, 0x01,
    0x48, 0x83, 0xc4, 0x20, 0x5e, 0xc3, 0x48, 0x8b, 0x06, 0x48, 0xb9, 0x13, 0x17, 0x98,
    0xb0, 0x98, 0x09, 0x2c, 0x58, 0x48, 0x89, 0x08, 0xeb, 0xda,
];

const THREAD_ID_ACCESSOR: u64 = 0x04f6_1f00;
const THREAD_LOOKUP: u64 = 0x04f6_1f4f;
const THREAD_TABLE: u64 = 0x098c_1840;
// MISC::SET_MISSION_FLAG and native 0xDDDB538E4C474272 share this byte.
const MISSION_FLAG: u64 = 0x098f_84a8;
const MISSION_FLAG_SETTER: u64 = 0x03e9_5dd0;
const MISSION_FLAG_GETTER: u64 = 0x03eb_0740;
const MISSION_FLAG_SETTER_BYTES: [u8; 7] = [0x88, 0x0d, 0xd2, 0x26, 0xa6, 0x05, 0xc3];
const MISSION_FLAG_GETTER_BYTES: [u8; 7] = [0x8a, 0x05, 0x62, 0x7d, 0xa4, 0x05, 0xc3];
const SCRIPT_UPDATE: u64 = 0x029d_1780;
const SCRIPT_UPDATE_SLOT: u64 = 0x0630_82a8;
const ACTIVE_SCRIPT_VTABLE: u64 = SCRIPT_UPDATE_SLOT - 0x18;
const PROLOGUE_HASH: u32 = 0xb5dd_d565;
const SCRIPT_PHASE: u64 = 0x424;
const SCRIPT_PHASE_INIT: u64 = 0x029d_5f6a;
const SCRIPT_PHASE_INIT_BYTES: [u8; 11] = [0xc7, 0x81, 0x24, 0x04, 0, 0, 0, 0, 0, 0, 0xc3];
const SCRIPT_BIND_AND_UPDATE: u64 = 0x03de_c220;
const ACTIVE_THREAD_QUERY: u64 = 0x04f6_1e80;
const SCRIPT_HASH_IMPLEMENTATION: u64 = 0x020f_36c0;
const REQUEST_MODEL: u64 = 0x0194_77f0;
const MODEL_LOADED: u64 = 0x01b9_5e00;
const RELEASE_MODEL: u64 = 0x0448_2280;
const REQUEST_ENTRY: [u8; 7] = [0x31, 0xd2, 0xe9, 0x09, 0x00, 0x00, 0x00];
const REQUEST_BODY: [u8; 36] = [
    0x41, 0x56, 0x56, 0x57, 0x53, 0x48, 0x81, 0xec, 0x88, 0x00, 0x00, 0x00, 0x89, 0xd3, 0x48,
    0x8d, 0x54, 0x24, 0x34, 0x45, 0x31, 0xc0, 0x48, 0x89, 0xce, 0xc7, 0x02, 0xff, 0xff, 0x3f,
    0x00, 0xe8, 0xec, 0x7f, 0x77, 0xfe,
];
const MODEL_LOADED_ENTRY: [u8; 34] = [
    0x56, 0x57, 0x53, 0x48, 0x83, 0xec, 0x40, 0xbb, 0xff, 0xff, 0x3f, 0x00, 0x48, 0x8d, 0x54,
    0x24, 0x2c, 0x45, 0x31, 0xc0, 0x31, 0xf6, 0x89, 0x1a, 0xe8, 0xf3, 0x99, 0x52, 0xfe, 0x48,
    0x85, 0xc0, 0x74, 0x27,
];
const RELEASE_ENTRY: [u8; 48] = [
    0x41, 0x57, 0x41, 0x56, 0x41, 0x54, 0x56, 0x57, 0x55, 0x53, 0x48, 0x83, 0xec, 0x40, 0x48,
    0x85, 0xc9, 0x0f, 0x84, 0x67, 0x01, 0x00, 0x00, 0x48, 0x8d, 0x54, 0x24, 0x3c, 0x45, 0x31,
    0xc0, 0x48, 0x89, 0xce, 0xc7, 0x02, 0xff, 0xff, 0x3f, 0x00, 0xe8, 0x63, 0xd5, 0xc3, 0xfb,
    0x48, 0x89, 0xc3,
];
const SCRIPT_UPDATE_ENTRY: [u8; 19] = [
    0x56, 0x57, 0x48, 0x83, 0xec, 0x28, 0x80, 0xb9, 0x9d, 0x03, 0x00, 0x00, 0x00, 0x0f, 0x85,
    0x9b, 0x00, 0x00, 0x00,
];
const SCRIPT_BIND_AND_UPDATE_BYTES: [u8; 29] = [
    0xc5, 0xf8, 0x77, 0xe8, 0x58, 0x9e, 0x27, 0xfc, 0x8a, 0x87, 0x44, 0x03, 0x00, 0x00, 0x3c,
    0x01, 0x74, 0x22, 0x48, 0x8b, 0x07, 0x48, 0x89, 0xf9, 0x89, 0xda, 0xff, 0x50, 0x18,
];
const ACTIVE_QUERY_ENTRY: [u8; 29] = [
    0x56, 0x57, 0x53, 0x48, 0x83, 0xec, 0x30, 0x48, 0x8d, 0x7c, 0x24, 0x2c, 0x48, 0x89, 0xce,
    0x48, 0x89, 0xf9, 0xe8, 0x69, 0x00, 0x00, 0x00, 0x8b, 0x0f, 0x31, 0xdb, 0x85, 0xc9,
];
const SCRIPT_HASH_BYTES: [u8; 37] = [
    0x56, 0x48, 0x83, 0xec, 0x30, 0x48, 0x8d, 0x74, 0x24, 0x2c, 0x48, 0x89, 0xf1, 0xe8, 0xae,
    0xe7, 0xe6, 0x02, 0x8b, 0x0e, 0xe8, 0x57, 0xe8, 0xe6, 0x02, 0x8b, 0x80, 0xb8, 0x02, 0x00,
    0x00, 0x48, 0x83, 0xc4, 0x30, 0x5e, 0xc3,
];
const THREAD_ACCESSOR_BYTES: [u8; 42] = [
    0x65, 0x48, 0x8b, 0x04, 0x25, 0x58, 0x00, 0x00, 0x00, 0x48, 0x8b, 0x00, 0x48, 0x8b, 0x90,
    0x78, 0x14, 0x00, 0x00, 0x31, 0xc0, 0x48, 0x85, 0xd2, 0x75, 0x03, 0x89, 0x01, 0xc3, 0x48,
    0x8b, 0x42, 0x08, 0x8b, 0x80, 0x48, 0x03, 0x00, 0x00, 0x89, 0x01, 0xc3,
];
const THREAD_LOOKUP_BYTES: [u8; 59] = [
    0x44, 0x8b, 0x05, 0xea, 0xf8, 0x95, 0x04, 0x45, 0x85, 0xc0, 0x0f, 0x84, 0xaa, 0x00, 0x00,
    0x00, 0x89, 0xf0, 0x41, 0xff, 0xc8, 0xc1, 0xe8, 0x10, 0x31, 0xf0, 0x69, 0xc0, 0x6b, 0xca,
    0xeb, 0x85, 0x89, 0xc2, 0xc1, 0xea, 0x0d, 0x31, 0xc2, 0x69, 0xd2, 0x35, 0xae, 0xb2, 0xc2,
    0x89, 0xd0, 0xc1, 0xe8, 0x10, 0x31, 0xd0, 0x48, 0x8b, 0x15, 0xbe, 0xf8, 0x95, 0x04,
];

#[repr(C)]
struct CallContext {
    arguments: *mut u64,
    result: *mut u64,
    slots: i32,
    reserved: u32,
}

#[repr(C, align(16))]
struct Slots<const N: usize>([u64; N]);

type NativeHandler = unsafe extern "system" fn(*mut CallContext);
static TITLE: OnceLock<u64> = OnceLock::new();
static SCRIPT_UPDATE_ORIGINAL: AtomicU64 = AtomicU64::new(0);
static SCRIPT_PROBE_PENDING: AtomicBool = AtomicBool::new(false);
static SCRIPT_PROBE_ACTIVITY: AtomicU64 = AtomicU64::new(0);
static TITLE_TLS_OFFSET: OnceLock<u64> = OnceLock::new();
static STREAM_PENDING: AtomicBool = AtomicBool::new(false);
static STREAM_REQUEST: Mutex<Option<StreamRequest>> = Mutex::new(None);
static CAN_STREAM: OnceLock<bool> = OnceLock::new();
static FAILED_MODELS: Mutex<VecDeque<(u64, Instant)>> = Mutex::new(VecDeque::new());
const MODEL_RETRY_DELAY: Duration = Duration::from_secs(30);
const MAX_FAILED_MODELS: usize = 8;

#[derive(Clone, Copy, PartialEq, Eq)]
struct StreamOwner {
    id: u32,
    script: u64,
    streamer: u64,
}

fn model_retry_ready(hash: u64, now: Instant, failed: &VecDeque<(u64, Instant)>) -> bool {
    !failed.iter().any(|&(asset, until)| asset == hash && now < until)
}

fn defer_failed_model(hash: u64) {
    if let Ok(mut failed) = FAILED_MODELS.lock() {
        let now = Instant::now();
        failed.retain(|&(asset, until)| asset != hash && now < until);
        if failed.len() == MAX_FAILED_MODELS {
            failed.pop_front();
        }
        failed.push_back((hash, now + MODEL_RETRY_DELAY));
    }
}

struct StreamRequest {
    token: u32,
    hash: u64,
    deadline: Instant,
    owner: Option<StreamOwner>,
    next_check: Instant,
    remote: bool,
    ready: bool,
    cancelled: bool,
}

pub fn init(base: u64) {
    let _ = TITLE.set(base);
    let streaming = verified_streaming(base) && install_script_probe(base);
    let _ = CAN_STREAM.set(streaming);
    if !streaming {
        log::line("script model: verified streaming routines unavailable");
    }
    if !verified_timer(base) {
        log::line("native timer: signature mismatch, probe unavailable");
    }
}

fn title_tls_offset(accessor: u64) -> Option<u64> {
    let actual = read::<42>(accessor)?;
    if actual[9..] != THREAD_ACCESSOR_BYTES[9..] {
        return None;
    }
    if actual[..9] == THREAD_ACCESSOR_BYTES[..9] {
        return Some(0);
    }
    // Larp redirects the guest TLS load to a thunk for the DLL's actual slot.
    if actual[0] != 0xe8 || actual[5..9] != [0x0f, 0x1f, 0x40, 0x00] {
        return None;
    }
    let relative = i32::from_le_bytes(actual[1..5].try_into().ok()?);
    let thunk = (accessor + 5).checked_add_signed(i64::from(relative))?;
    let code = read::<17>(thunk)?;
    if code[..9] != THREAD_ACCESSOR_BYTES[..9] || code[9..12] != [0x48, 0x8d, 0x80] || code[16] != 0xc3 {
        return None;
    }
    let offset = u32::from_le_bytes(code[12..16].try_into().ok()?);
    (offset < 8192 && offset % 8 == 0).then_some(u64::from(offset))
}

fn active_script_holder(tls_offset: u64) -> Option<u64> {
    let tls: u64;
    // SAFETY: reads the Windows x64 TLS array pointer of the current thread.
    unsafe { std::arch::asm!("mov {}, gs:[0x58]", out(reg) tls, options(nostack, readonly, preserves_flags)) };
    let title_tls = qword(tls + tls_offset).filter(|&slot| slot != 0)?;
    qword(title_tls + 0x1478).filter(|&holder| holder != 0)
}

/// Installs the diagnostic on demand from the local command worker.
pub fn request_script_hash() {
    if TITLE.get().is_some_and(|&base| read(base + SCRIPT_HASH_IMPLEMENTATION) == Some(SCRIPT_HASH_BYTES) && install_script_probe(base)) {
        SCRIPT_PROBE_ACTIVITY.store(0, Ordering::Relaxed);
        SCRIPT_PROBE_PENDING.store(true, Ordering::Release);
        log::line("script hash: waiting for a matching script update");
    } else {
        log::line("script hash: verified script query unavailable");
    }
}

pub fn script_probe_status() {
    let activity = SCRIPT_PROBE_ACTIVITY.load(Ordering::Relaxed);
    log::line(&format!("script hash: update seen {}, TLS script present {}, engine confirmed {}",
        activity & 1 != 0, activity & 2 != 0, activity & 4 != 0));
}

fn install_script_probe(base: u64) -> bool {
    if read(base + THREAD_LOOKUP) != Some(THREAD_LOOKUP_BYTES)
        || read(base + SCRIPT_BIND_AND_UPDATE) != Some(SCRIPT_BIND_AND_UPDATE_BYTES)
        || read(base + SCRIPT_UPDATE) != Some(SCRIPT_UPDATE_ENTRY)
        || read(base + ACTIVE_THREAD_QUERY) != Some(ACTIVE_QUERY_ENTRY)
    {
        return false;
    }
    let Some(offset) = title_tls_offset(base + THREAD_ID_ACCESSOR) else { return false };
    let _ = TITLE_TLS_OFFSET.set(offset);
    let slot = base + SCRIPT_UPDATE_SLOT;
    let hook = observe_script_update as *const () as u64;
    if qword(slot) == Some(hook) { return true; }
    let original = base + SCRIPT_UPDATE;
    if qword(slot) != Some(original) { return false; }
    // SAFETY: the supported image's validated vtable contains an aligned pointer.
    // Publish the original before atomically updating the slot used by the engine.
    unsafe {
        use windows_sys::Win32::System::Memory::{PAGE_READWRITE, VirtualProtect};
        let mut old = 0;
        if VirtualProtect(slot as *const _, 8, PAGE_READWRITE, &mut old) == 0 { return false; }
        SCRIPT_UPDATE_ORIGINAL.store(original, Ordering::Release);
        let pointer = AtomicU64::from_ptr(slot as *mut u64);
        let changed = pointer.compare_exchange(original, hook, Ordering::AcqRel, Ordering::Acquire).is_ok();
        VirtualProtect(slot as *const _, 8, old, &mut old);
        changed
    }
}

pub fn request_script_model(token: u32) {
    let Some(hash) = crate::experiment::ped_asset_hash(token) else {
        log::line(&format!("script model: no registered ped asset for token {token:#010x}"));
        return;
    };
    if CAN_STREAM.get() != Some(&true) {
        log::line("script model: verified streaming routines unavailable");
        return;
    }
    if !start_model_request(token, hash, false) {
        log::line("script model: a request is already in progress");
    }
}

fn verified_streaming(base: u64) -> bool {
    read(base + REQUEST_MODEL) == Some(REQUEST_ENTRY)
        && read(base + REQUEST_MODEL + 0x10) == Some(REQUEST_BODY)
        && read(base + MODEL_LOADED) == Some(MODEL_LOADED_ENTRY)
        && read(base + RELEASE_MODEL) == Some(RELEASE_ENTRY)
}

fn start_model_request(token: u32, hash: u64, remote: bool) -> bool {
    let Ok(mut state) = STREAM_REQUEST.try_lock() else { return false };
    if state.is_some() { return false; }
    let now = Instant::now();
    *state = Some(StreamRequest {
        token, hash, deadline: now + Duration::from_secs(15), owner: None,
        next_check: now, remote, ready: false, cancelled: false,
    });
    STREAM_PENDING.store(true, Ordering::Release);
    true
}

/// The game tick calls this after verifying the peer asset's identity and supported model type.
pub fn request_remote_model(token: u32, hash: u64) {
    if CAN_STREAM.get() == Some(&true) && !STREAM_PENDING.load(Ordering::Acquire)
        && FAILED_MODELS.try_lock().ok().is_some_and(|failed| model_retry_ready(hash, Instant::now(), &failed))
        && start_model_request(token, hash, true)
    {
        log::line(&format!("script model: queued remote asset {hash:#018x}"));
    }
}

/// Keeps our stream request from being released during an entity factory call.
pub fn while_model_is_available<T>(spawn: impl FnOnce() -> Option<T>) -> Option<T> {
    let _request = STREAM_REQUEST.try_lock().ok()?;
    spawn()
}

/// Reconcile the single outstanding request with the current set of nearby peers.
pub fn retain_remote_model(needed: impl FnOnce(u64) -> bool) {
    if !STREAM_PENDING.load(Ordering::Acquire) { return; }
    let Ok(mut state) = STREAM_REQUEST.try_lock() else { return };
    let Some(request) = state.as_mut() else { return };
    let expired = Instant::now() >= request.deadline;
    let stop = request.cancelled || expired || (request.remote && !needed(request.hash));
    if !stop { return; }
    if expired && !request.cancelled && !request.ready {
        if request.remote { defer_failed_model(request.hash); }
        log::line(&format!("script model: request expired for {:#018x}", request.hash));
    }
    if let Some(owner) = request.owner {
        if read::<4>(owner.script + 0x348) == Some(owner.id.to_le_bytes())
            && read::<1>(owner.script + 0x344).is_some_and(|[state]| state != 7)
            && qword(owner.script + 0x378) == Some(owner.streamer)
        {
            request.cancelled = true;
            return;
        }
        // An ended script's streaming context is destroyed by the engine.
        log::line(&format!("script model: owner ended for {:#018x}", request.hash));
    }
    *state = None;
    STREAM_PENDING.store(false, Ordering::Release);
}

type ScriptUpdate = unsafe extern "system" fn(u64, u32) -> u64;
type ScriptHash = unsafe extern "system" fn() -> u32;
type ActiveThreadQuery = unsafe extern "system" fn(*mut u32);

fn engine_tls_thread(base: u64) -> u32 {
    let mut id = 0;
    // SAFETY: installation verified this accessor and the loader's TLS thunk.
    unsafe { std::mem::transmute::<u64, ActiveThreadQuery>(base + THREAD_ID_ACCESSOR)(&mut id) };
    id
}

fn engine_active_thread(base: u64) -> u32 {
    let mut actual = 0;
    // SAFETY: the installation verified this query. The engine bound the thread's TLS.
    unsafe { std::mem::transmute::<u64, ActiveThreadQuery>(base + ACTIVE_THREAD_QUERY)(&mut actual) };
    actual
}

unsafe extern "system" fn observe_script_update(script: u64, flags: u32) -> u64 {
    let test_hash = SCRIPT_PROBE_PENDING.load(Ordering::Acquire);
    let test_model = STREAM_PENDING.load(Ordering::Acquire) && stream_request_due();
    if test_hash {
        SCRIPT_PROBE_ACTIVITY.fetch_or(1, Ordering::Relaxed);
    }
    if (test_hash || test_model)
        && let Some(&offset) = TITLE_TLS_OFFSET.get()
        && let Some(&base) = TITLE.get()
        && qword(script) == Some(base + ACTIVE_SCRIPT_VTABLE)
        && let Some(id) = read::<4>(script + 0x348).map(u32::from_le_bytes).filter(|&id| id != 0)
        && read::<1>(script + 0x344).is_some_and(|[state]| matches!(state, 2 | 3))
        && let Some(streamer) = qword(script + 0x378).filter(|&streamer| streamer != 0)
    {
        let owner = StreamOwner { id, script, streamer };
        let tls_id = engine_tls_thread(base);
        if tls_id == id {
            service_script_requests(base, owner, test_hash, test_model);
        } else if test_hash && SCRIPT_PROBE_ACTIVITY.fetch_or(16, Ordering::Relaxed) & 16 == 0 {
            let holder_vtable = active_script_holder(offset).and_then(qword).and_then(|vt| vt.checked_sub(base));
            log::line(&format!("script hash: update script {id}, holder vtable {holder_vtable:x?}, engine TLS script {tls_id}"));
        }
    }
    // SAFETY: the original vtable method and its argument types were verified at installation.
    unsafe { std::mem::transmute::<u64, ScriptUpdate>(SCRIPT_UPDATE_ORIGINAL.load(Ordering::Acquire))(script, flags) }
}

fn stream_request_due() -> bool {
    STREAM_REQUEST.try_lock().ok().is_some_and(|request| {
        request.as_ref().is_some_and(|request| {
            let now = Instant::now();
            now >= request.next_check && (!request.ready || request.cancelled || now >= request.deadline)
        })
    })
}

fn service_script_requests(base: u64, owner: StreamOwner, test_hash: bool, test_model: bool) {
    if test_hash {
        SCRIPT_PROBE_ACTIVITY.fetch_or(2, Ordering::Relaxed);
    }
    let actual_id = engine_active_thread(base);
    if actual_id != owner.id {
        if test_hash && SCRIPT_PROBE_ACTIVITY.fetch_or(8, Ordering::Relaxed) & 8 == 0 {
            let active = TITLE_TLS_OFFSET.get().and_then(|&offset| active_script_holder(offset))
                .and_then(|holder| qword(holder + 8)).unwrap_or(0);
            let tls_id = read::<4>(active + 0x348).map_or(0, u32::from_le_bytes);
            log::line(&format!("script hash: update script {}, engine query returned {actual_id}, TLS script {tls_id}", owner.id));
        }
        return;
    }
    if test_hash {
        SCRIPT_PROBE_ACTIVITY.fetch_or(4, Ordering::Relaxed);
        if let Some(expected) = read::<4>(owner.script + 0x2b8).map(u32::from_le_bytes)
            && SCRIPT_PROBE_PENDING.swap(false, Ordering::AcqRel)
        {
            // SAFETY: the engine confirmed the script scope before the verified call.
            let actual = unsafe { std::mem::transmute::<u64, ScriptHash>(base + SCRIPT_HASH_IMPLEMENTATION)() };
            if actual == expected {
                log::line(&format!("script hash: engine returned {actual:#010x}, matching active script {}", owner.id));
            } else {
                log::line(&format!("script hash: engine returned {actual:#010x}, observed {expected:#010x} for script {}", owner.id));
            }
        }
    }
    if test_model {
        poll_model_request(base, owner);
    }
}

fn poll_model_request(base: u64, owner: StreamOwner) {
    // If the engine invokes another script during streaming, the inner hook skips the locked job.
    let Ok(mut state) = STREAM_REQUEST.try_lock() else { return };
    let Some(probe) = state.as_mut() else { return };
    if probe.owner.is_some_and(|request_owner| request_owner != owner) { return; }
    let now = Instant::now();
    if now < probe.next_check { return; }
    let expired = now >= probe.deadline;
    if expired && probe.remote && !probe.cancelled && !probe.ready {
        defer_failed_model(probe.hash);
    }
    if probe.ready && !probe.cancelled && !expired { return; }
    probe.next_check = now + Duration::from_millis(200);
    let id = owner.id;
    type ModelLoaded = unsafe extern "system" fn(u64) -> u8;
    type ChangeRequest = unsafe extern "system" fn(u64);
    // SAFETY: called after the engine validated the live script, from its own TLS context.
    // The game tick or local command resolved the hash to a registered model.
    let loaded = !probe.cancelled && !expired
        && unsafe { std::mem::transmute::<u64, ModelLoaded>(base + MODEL_LOADED)(probe.hash) } != 0;
    if probe.owner.is_none() && !loaded && !probe.cancelled && !expired {
        // SAFETY: same verified script context and registry hash as the load query.
        unsafe { std::mem::transmute::<u64, ChangeRequest>(base + REQUEST_MODEL)(probe.hash) };
        probe.owner = Some(owner);
        log::line(&format!("script model: requested {:#018x} for token {:#010x} on script {id}", probe.hash, probe.token));
        return;
    }
    if !loaded && !probe.cancelled && !expired { return; }
    if loaded && probe.remote && probe.owner.is_some() {
        probe.ready = true;
        log::line(&format!("script model: {:#018x} loaded for remote entity creation", probe.hash));
        return;
    }
    if probe.owner.is_some() {
        // SAFETY: this is the same script and asset that issued the request.
        unsafe { std::mem::transmute::<u64, ChangeRequest>(base + RELEASE_MODEL)(probe.hash) };
        let status = if probe.cancelled { "released remote request for" } else if loaded { "loaded and released" } else { "timed out and released" };
        log::line(&format!("script model: {status} {:#018x} on script {id}", probe.hash));
    } else {
        log::line(&format!("script model: {:#018x} was {} on script {id}", probe.hash, if loaded { "already loaded" } else { "never requested" }));
    }
    *state = None;
    STREAM_PENDING.store(false, Ordering::Release);
}

/// Reports what the current game tick can see without binding a script thread.
pub fn probe_script_context(ped: u64) {
    let Some(&base) = TITLE.get().filter(|&&base| {
        read(base + THREAD_LOOKUP) == Some(THREAD_LOOKUP_BYTES)
    }) else {
        log::line("script context: title signatures unavailable");
        return;
    };
    let Some(tls_offset) = title_tls_offset(base + THREAD_ID_ACCESSOR) else {
        log::line("script context: title TLS accessor unavailable");
        return;
    };
    let active = active_script_holder(tls_offset).and_then(|holder| qword(holder + 8)).unwrap_or(0);
    let Some(snapshot) = script_threads() else {
        log::line("script context: thread table unavailable or changed during sampling");
        return;
    };
    let live = snapshot.threads.iter().filter(|thread| thread.state != 7).count();
    let live_with_streamer = snapshot.threads.iter().filter(|thread| thread.state != 7 && thread.has_streamer).count();
    let killed = snapshot.threads.len() - live;
    let current = snapshot.threads.iter().find(|thread| thread.address == active);
    let active = match (active, current) {
        (_, Some(thread)) => format!("id {}, script {:#010x}, state {}", thread.id, thread.hash, thread.state),
        (0, None) => "none".into(),
        _ => "absent from the table".into(),
    };
    let model = crate::experiment::ped_model_token(ped).map_or_else(|| "unknown".into(), |model| format!("{model:#010x}"));
    log::line(&format!("script context: TLS slot {}, active {active}; table {live} live ({live_with_streamer} with streaming engine), {killed} killed, {} unmatched, {} slots; local model {model}", tls_offset / 8, snapshot.unmatched, snapshot.capacity));
}

pub(crate) struct ScriptThread {
    address: u64,
    pub(crate) id: u32,
    pub(crate) hash: u32,
    pub(crate) state: u8,
    pub(crate) prologue_phase: Option<u32>,
    has_streamer: bool,
}

pub(crate) struct ScriptThreadSnapshot {
    capacity: u32,
    pub(crate) unmatched: usize,
    pub(crate) threads: Vec<ScriptThread>,
}

/// Reads the title's global mission flag without invoking a script native.
pub(crate) fn mission_flag() -> Option<bool> {
    let &base = TITLE.get()?;
    if read(base + MISSION_FLAG_SETTER) != Some(MISSION_FLAG_SETTER_BYTES)
        || read(base + MISSION_FLAG_GETTER) != Some(MISSION_FLAG_GETTER_BYTES)
    {
        return None;
    }
    match read::<1>(base + MISSION_FLAG)? {
        [0] => Some(false),
        [1] => Some(true),
        _ => None,
    }
}

/// Reads thread identities from a stable registry without binding to any script.
pub(crate) fn script_threads() -> Option<ScriptThreadSnapshot> {
    let &base = TITLE.get().filter(|&&base| {
        read(base + THREAD_LOOKUP) == Some(THREAD_LOOKUP_BYTES)
    })?;
    let table = base + THREAD_TABLE;
    let layout = || Some((u32::from_le_bytes(read::<4>(table)?), qword(table + 8)?));
    let (capacity, entries) = layout().filter(|&(capacity, entries)| {
        capacity.is_power_of_two() && capacity <= 16_384 && entries != 0
    })?;
    let mut threads = Vec::new();
    let mut unmatched = 0;
    for index in 0..u64::from(capacity) {
        let address = entries + index * 16;
        let slot = read::<16>(address)?;
        let id = u32::from_le_bytes(slot[..4].try_into().unwrap());
        if id == 0 { continue; }
        let thread = u64::from_le_bytes(slot[8..].try_into().unwrap());
        if thread == 0 || read::<4>(thread + 0x348) != Some(id.to_le_bytes()) {
            unmatched += 1;
            continue;
        }
        let (Some([state]), Some(streamer), Some(hash)) = (
            read::<1>(thread + 0x344), qword(thread + 0x378), read::<4>(thread + 0x2b8),
        ) else {
            unmatched += 1;
            continue;
        };
        let hash = u32::from_le_bytes(hash);
        let prologue_phase = if hash == PROLOGUE_HASH && state != 7
            && qword(thread) == Some(base + ACTIVE_SCRIPT_VTABLE)
            && read(base + SCRIPT_PHASE_INIT) == Some(SCRIPT_PHASE_INIT_BYTES)
        {
            read::<4>(thread + SCRIPT_PHASE).map(u32::from_le_bytes).filter(|&phase| phase != 0)
        } else {
            None
        };
        if read::<16>(address) != Some(slot) || read::<4>(thread + 0x348) != Some(id.to_le_bytes()) {
            unmatched += 1;
            continue;
        }
        threads.push(ScriptThread {
            address: thread, id, hash, state, prologue_phase, has_streamer: streamer != 0,
        });
    }
    (layout() == Some((capacity, entries))).then_some(ScriptThreadSnapshot { capacity, unmatched, threads })
}

fn verified_timer(base: u64) -> bool {
    read(base + TIMER_STUB) == Some(STUB_BYTES)
        && read(base + TIMER_IMPLEMENTATION) == Some(IMPLEMENTATION_BYTES)
}

unsafe fn call_native<const N: usize>(handler: NativeHandler, mut arguments: Slots<N>, slots: i32) -> u64 {
    let mut output = Slots([0; 4]);
    let mut context = CallContext {
        arguments: arguments.0.as_mut_ptr(),
        result: output.0.as_mut_ptr(),
        slots,
        reserved: 0,
    };
    // SAFETY: caller has verified the handler and is on the game thread.
    unsafe { handler(&mut context) };
    output.0[0]
}

fn first_loaded_door(base: u64, physics: NativeHandler) -> Option<u64> {
    let table = base + DOOR_TABLE;
    let groups = u32::from_le_bytes(read::<4>(table)?);
    let entries = qword(table + 8)?;
    if entries == 0 || !groups.is_power_of_two() || groups > 4096 { return None; }
    for index in 0..u64::from(groups) {
        let Some(group) = read::<0x110>(entries + 0x110 * index) else { break };
        for (control, entry) in group[..16].iter().zip(group[16..].chunks_exact(16)) {
            if *control >= 128 { continue; }
            let hash = u64::from_le_bytes(entry[..8].try_into().ok()?);
            let door = u64::from_le_bytes(entry[8..].try_into().ok()?);
            if hash == 0 || door == 0 || read::<4>(door + 0x2c) == Some(0x1ffffu32.to_le_bytes()) {
                continue;
            }
            // SAFETY: the caller verified the wrapper and this runs on the game thread.
            if unsafe { call_native(physics, Slots([hash]), 1) } == 1 {
                return Some(hash);
            }
        }
    }
    None
}

/// Queries registered world doors from the local game tick.
pub fn probe_door(hash: Option<u64>, open: Option<bool>) {
    let Some(&base) = TITLE.get().filter(|&&base| {
        read(base + DOOR_PHYSICS) == Some(DOOR_PHYSICS_BYTES)
            && read(base + DOOR_CLOSED) == Some(DOOR_CLOSED_BYTES)
    }) else {
        log::line("door status: title signatures unavailable");
        return;
    };
    // SAFETY: both wrappers match the supported title and are queried with one hash slot.
    let physics = unsafe { std::mem::transmute::<u64, NativeHandler>(base + DOOR_PHYSICS) };
    let closed = unsafe { std::mem::transmute::<u64, NativeHandler>(base + DOOR_CLOSED) };
    let Some(hash) = hash.or_else(|| first_loaded_door(base, physics)) else {
        log::line("door status: no streamed door found");
        return;
    };
    // SAFETY: both calls use the verified wrapper and a synchronous stack context.
    let loaded = unsafe { call_native(physics, Slots([hash]), 1) };
    if loaded != 1 {
        log::line(&format!("door status: {hash:#018x} is unavailable or its physics is still loading"));
        return;
    }
    if let Some(open) = open {
        if !set_door_ratio(base, hash, open) {
            log::line(&format!("door status: could not request movement for {hash:#018x}"));
        } else {
            log::line(&format!("door status: requested {} for {hash:#018x}", if open { "open" } else { "close" }));
        }
        return;
    }
    let result = unsafe { call_native(closed, Slots([hash]), 1) };
    let state = match result { 0 => "open", 1 => "closed", _ => "unknown" };
    log::line(&format!("door status: {hash:#018x} has loaded physics and is {state}"));
}

fn door_ratio(base: u64, open: bool) -> Option<f32> {
    if open {
        read::<4>(base + DOOR_OPEN_RATIO).map(f32::from_le_bytes).filter(|value| (0.5..=1.0).contains(value))
    } else {
        Some(0.0)
    }
}

fn registered_door(base: u64, hash: u64) -> Option<u64> {
    if read(base + DOOR_LOOKUP) != Some(DOOR_LOOKUP_BYTES)
        || read(base + DOOR_SET_RATIO) != Some(DOOR_SET_RATIO_BYTES)
    {
        return None;
    }
    type Lookup = unsafe extern "system" fn(u64) -> u64;
    // SAFETY: the game-thread call uses the registered-door lookup matching this title.
    let door = unsafe { std::mem::transmute::<u64, Lookup>(base + DOOR_LOOKUP)(hash) };
    (door != 0).then_some(door)
}

fn apply_door_ratio(base: u64, door: u64, ratio: f32) {
    type SetRatio = unsafe extern "system" fn(u64, f32, u32, u32);
    // SAFETY: the game tick just resolved the registry record and verified the setter.
    // The engine's own open/close helpers use these same mode arguments.
    unsafe { std::mem::transmute::<u64, SetRatio>(base + DOOR_SET_RATIO)(door, ratio, 0, 2) };
}

fn set_door_ratio(base: u64, hash: u64, open: bool) -> bool {
    let Some(ratio) = door_ratio(base, open) else { return false };
    let Some(door) = registered_door(base, hash) else { return false };
    apply_door_ratio(base, door, ratio);
    true
}

fn original_door_ratio(door: u64) -> Option<f32> {
    let bits = u16::from_le_bytes(read(door + DOOR_TARGET_RATIO_OFFSET)?);
    let exponent = i32::from((bits >> 10) & 31);
    let fraction = f32::from(bits & 1023);
    let magnitude = if exponent == 0 {
        fraction * 2.0_f32.powi(-24)
    } else {
        (1024.0 + fraction) * 2.0_f32.powi(exponent - 25)
    };
    let ratio = if bits & 0x8000 == 0 { magnitude } else { -magnitude };
    (-1.0..=1.0).contains(&ratio).then_some(ratio)
}

pub fn queue_server_door(hash: u64, open: bool) {
    let mut doors = SERVER_DOORS.get_or_init(Mutex::default).lock().unwrap();
    let tracked = |hash: &u64| doors.original.contains_key(hash) || doors.restoring.contains_key(hash);
    let count = doors.original.len() + doors.restoring.len()
        + doors.pending.keys().filter(|hash| !tracked(hash)).count();
    if doors.pending.contains_key(&hash) || tracked(&hash) || count < larp_online_net::proto::MAX_MANAGED_DOORS {
        doors.pending.insert(hash, open);
    }
}

pub fn clear_server_doors() {
    let Some(state) = SERVER_DOORS.get() else { return };
    let mut doors = state.lock().unwrap();
    doors.pending.clear();
    let original = std::mem::take(&mut doors.original);
    doors.restoring.extend(original);
}

/// Applies queued changes on the game thread once a door's physics has streamed in.
pub fn tick_server_doors() {
    let Some(state) = SERVER_DOORS.get() else { return };
    let mut doors = state.lock().unwrap();
    if doors.pending.is_empty() && doors.restoring.is_empty() { return; }
    let now = Instant::now();
    if doors.last_tick.is_some_and(|last| now.duration_since(last) < DOOR_RETRY_INTERVAL) { return; }
    doors.last_tick = Some(now);
    let Some(&base) = TITLE.get().filter(|&&base| read(base + DOOR_PHYSICS) == Some(DOOR_PHYSICS_BYTES)) else { return };
    // SAFETY: the title-specific wrapper was verified and is called on the game tick.
    let physics = unsafe { std::mem::transmute::<u64, NativeHandler>(base + DOOR_PHYSICS) };
    let ServerDoors { pending, original, restoring, .. } = &mut *doors;
    restoring.retain(|&hash, &mut ratio| {
        let Some(door) = registered_door(base, hash) else { return true };
        // The verified setter also updates the registry when physics is unloaded.
        apply_door_ratio(base, door, ratio);
        log::line(&format!("online door: restored {hash:#018x} to local target {ratio:.3}"));
        false
    });
    pending.retain(|&hash, &mut open| {
        if restoring.contains_key(&hash) { return true; }
        // SAFETY: the wrapper reads a single hash from a synchronous stack context.
        if unsafe { call_native(physics, Slots([hash]), 1) } != 1 { return true; }
        let Some(door) = registered_door(base, hash) else { return true };
        let Some(ratio) = door_ratio(base, open) else { return true };
        if let std::collections::btree_map::Entry::Vacant(entry) = original.entry(hash) {
            let Some(previous_ratio) = original_door_ratio(door) else { return true };
            entry.insert(previous_ratio);
        }
        apply_door_ratio(base, door, ratio);
        log::line(&format!("online door: requested {} for {hash:#018x}", if open { "open" } else { "close" }));
        false
    });
}

/// Call only from the game tick, via the local diagnostic command.
pub fn probe_timer() {
    let Some(&base) = TITLE.get().filter(|&&base| verified_timer(base)) else {
        log::line("native timer: unavailable for this title");
        return;
    };
    let read_clock = || read(base + TIMER_VALUE).map(u32::from_le_bytes);
    let Some(before) = read_clock() else { return };
    // SAFETY: both the wrapper and its read-only callee matched their full
    // signatures. This code runs on the same tick as the other game probes.
    let actual = unsafe { call_native(std::mem::transmute::<u64, NativeHandler>(base + TIMER_STUB), Slots([0; 32]), 0) };
    let Some(after) = read_clock() else { return };
    let observed = actual as u32;
    if (i64::from(observed as i32) as u64) == actual
        && observed.wrapping_sub(before) <= after.wrapping_sub(before)
    {
        log::line(&format!("native timer: wrapper returned {observed} ms, matching the game clock"));
    } else {
        log::line(&format!("native timer: wrapper returned {actual:#x}, clock observed {before}–{after} ms"));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failed_model_does_not_delay_another_asset() {
        let now = Instant::now();
        let failed = VecDeque::from([(17, now + MODEL_RETRY_DELAY)]);
        assert!(!model_retry_ready(17, now, &failed));
        assert!(model_retry_ready(43, now, &failed));
        assert!(model_retry_ready(17, now + MODEL_RETRY_DELAY, &failed));
    }

    #[test]
    fn timer_context_matches_the_verified_wrapper_layout() {
        assert_eq!(std::mem::offset_of!(CallContext, arguments), 0);
        assert_eq!(std::mem::offset_of!(CallContext, result), 8);
        assert_eq!(std::mem::offset_of!(CallContext, slots), 16);
        assert_eq!(std::mem::size_of::<CallContext>(), 24);
        unsafe extern "system" fn fake_timer(context: *mut CallContext) {
            // SAFETY: the test calls this with a live context and its result buffer.
            unsafe { (*context).result.write(0x1234_5678) };
        }
        assert_eq!(unsafe { call_native(fake_timer, Slots([0; 32]), 0) }, 0x1234_5678);
    }

    #[test]
    fn native_context_preserves_a_full_asset_hash() {
        unsafe extern "system" fn fake_door(context: *mut CallContext) {
            // SAFETY: this call supplies one initialized argument and a result buffer.
            unsafe {
                let context = &mut *context;
                let matched = context.slots == 1 && context.arguments.read() == 0x9abc_def0_1234_5678;
                context.result.write(u64::from(matched));
            }
        }
        assert_eq!(unsafe { call_native(fake_door, Slots([0x9abc_def0_1234_5678]), 1) }, 1);
    }
}
