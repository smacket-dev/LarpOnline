//! Read-only diagnostics for the game's character-switch controller.

use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use crate::{log, player::read};

const SWITCH_QUERY: u64 = 0x051e_d070;
const CONTROLLER_KIND: u64 = 0x076d_4a40;
const POSITION_SWITCH_PHASE: u64 = 0x076d_4b10;
const POSITION_SWITCH_FLAGS: u64 = 0x076d_4a90;
const POSITION_SWITCH_READY: u64 = 0x076d_4ab4;
const SCENE_QUERY: u64 = 0x0265_18a9;
const DESTINATION_SCENE: u64 = 0x07c2_60e0;
const SCENE_RESOURCE_SCAN: u64 = 0x0540_6e82;
const SCENE_RESOURCE_SCAN_CODE: [u8; 21] = [
    0x48, 0x8d, 0x05, 0x03, 0xe7, 0x2c, 0x02, 0x83, 0xbe, 0xc4, 0x00, 0x00, 0x00, 0x02,
    0x0f, 0x84, 0x81, 0x00, 0x00, 0x00, 0x8a,
];
const SCENE_RESOURCE_FILTER: u64 = 0x0540_6ee7;
const SCENE_RESOURCE_FILTER_CODE: [u8; 20] = [
    0x45, 0x0f, 0xb6, 0x89, 0x84, 0x00, 0x00, 0x00, 0x41, 0xf6, 0xc1, 0x48, 0x75, 0xcb,
    0x41, 0xf6, 0xc1, 0x03, 0x74, 0xc5,
];
const DESTINATION_RESOURCE_BIT: u64 = 0x076d_558c;
const STREAMING_RESOURCE_LIST: u64 = 0x076b_8fb0;
const MAX_SCENE_RESOURCES: u64 = 16_384;
const SCENE_QUERY_CODE: [u8; 18] = [
    0x48, 0x8d, 0x0d, 0x30, 0x48, 0x5d, 0x05, 0x48, 0x83, 0xc4, 0x28, 0x5b, 0x5e, 0xe9,
    0x85, 0x25, 0x7d, 0x02,
];
const START_POSITION_SWITCH: u64 = 0x0447_dfa0;
const CONTINUE_POSITION_SWITCH: u64 = 0x0448_7c30;
const SET_POSITION_SWITCH_DESTINATION: u64 = 0x0447_e9e0;
const ABORT_POSITION_SWITCH: u64 = 0x0265_ad30;
const PREVIEW_TIMEOUT: Duration = Duration::from_secs(15);
const POSITION_PAUSE_FLAG: u32 = 0x20;
const POSITION_NEEDS_DESTINATION: u32 = 0x200;
const POSITION_PAUSE_READY: u8 = 0x5f;
const QUERY_CODE: [u8; 45] = [
    0x8b, 0x0d, 0xca, 0x79, 0x4e, 0x02, 0xb8, 0x10, 0x00, 0x00, 0x00, 0x83, 0xc1, 0xfd, 0x83,
    0xf9, 0x02, 0x77, 0x0d, 0x89, 0xc8, 0x48, 0x8d, 0x15, 0xa4, 0x14, 0x4e, 0x01, 0x48, 0x8b,
    0x04, 0xc2, 0x48, 0x8d, 0x0d, 0xa9, 0x79, 0x4e, 0x02, 0x0f, 0xb6, 0x44, 0x08, 0x38, 0xc3,
];

type SwitchQuery = unsafe extern "system" fn() -> u8;
type StartPositionSwitch = unsafe extern "system" fn(&PositionSwitch);
type ContinuePositionSwitch = unsafe extern "system" fn();
type SetPositionSwitchDestination = unsafe extern "system" fn(&SwitchPoint, f32);

#[repr(C, align(16))]
#[derive(Clone, Copy)]
struct SwitchPoint([f32; 4]);

// The title reads both vectors with aligned loads and copies its request fields.
#[repr(C, align(16))]
struct PositionSwitch {
    origin: [f32; 4],
    destination: [f32; 4],
    unused: [u8; 16],
    heading: f32,
    style: u8,
    defer_reveal: u8,
    padding: [u8; 2],
    flags: u32,
    request_kind: u32,
}

const _: () = {
    assert!(std::mem::size_of::<PositionSwitch>() == 0x40);
    assert!(std::mem::offset_of!(PositionSwitch, destination) == 0x10);
    assert!(std::mem::offset_of!(PositionSwitch, heading) == 0x30);
    assert!(std::mem::offset_of!(PositionSwitch, flags) == 0x38);
};

const START_CODE: [u8; 97] = [
    0x56, 0x48, 0x83, 0xec, 0x50, 0x48, 0x85, 0xc9, 0x74, 0x50, 0x83, 0x79, 0x3c, 0x03,
    0x48, 0x89, 0xce, 0x74, 0x47, 0xe8, 0xb8, 0xf0, 0xd6, 0x00, 0x84, 0xc0, 0x75, 0x3e,
    0xc5, 0xf8, 0x28, 0x46, 0x10, 0x48, 0x8d, 0x54, 0x24, 0x40, 0xb8, 0x00, 0x01, 0x00,
    0x00, 0x0b, 0x46, 0x38, 0x44, 0x8a, 0x46, 0x35, 0x44, 0x8a, 0x4e, 0x34, 0xc5, 0xfa,
    0x10, 0x56, 0x30, 0x48, 0x8d, 0x4c, 0x24, 0x30, 0xc5, 0xf8, 0x29, 0x02, 0xc5, 0xf8,
    0x28, 0x06, 0x89, 0x44, 0x24, 0x28, 0x44, 0x88, 0x44, 0x24, 0x20, 0xc5, 0xf8, 0x29,
    0x01, 0xe8, 0x36, 0xd2, 0x1d, 0xfe, 0x90, 0x48, 0x83, 0xc4, 0x50, 0x5e, 0xc3,
];
const CONTINUE_CODE: [u8; 28] = [
    0x48, 0x83, 0xec, 0x28, 0xe8, 0x37, 0x54, 0xd6, 0x00, 0x84, 0xc0, 0x74, 0x09, 0x48,
    0x83, 0xc4, 0x28, 0xe9, 0xaa, 0x45, 0x1d, 0xfe, 0x90, 0x48, 0x83, 0xc4, 0x28, 0xc3,
];
const CONTINUE_BODY: u64 = 0x0265_c1f0;
const CONTINUE_BODY_CODE: [u8; 35] = [
    0x48, 0x83, 0xec, 0x28, 0xe8, 0xe7, 0xd7, 0xd0, 0xfd, 0x84, 0xc0, 0x74, 0x10, 0xb9,
    0x20, 0x00, 0x00, 0x00, 0x31, 0xd2, 0x48, 0x83, 0xc4, 0x28, 0xe9, 0x73, 0xfc, 0xff,
    0xff, 0x90, 0x48, 0x83, 0xc4, 0x28, 0xc3,
];
const DESTINATION_CODE: [u8; 63] = [
    0x56, 0x48, 0x83, 0xec, 0x40, 0xc5, 0xf8, 0x29, 0x74, 0x24, 0x30, 0xc5, 0xf8, 0x28,
    0xf1, 0x48, 0x89, 0xce, 0xe8, 0x79, 0xe6, 0xd6, 0x00, 0x84, 0xc0, 0x74, 0x18, 0xc5,
    0xf8, 0x28, 0x06, 0x48, 0x8d, 0x54, 0x24, 0x20, 0x31, 0xc9, 0xc5, 0xf8, 0x28, 0xd6,
    0xc5, 0xf8, 0x29, 0x02, 0xe8, 0xfd, 0xd8, 0x1d, 0xfe, 0xc5, 0xf8, 0x28, 0x74, 0x24,
    0x30, 0x48, 0x83, 0xc4, 0x40, 0x5e, 0xc3,
];
const ABORT_CODE: [u8; 72] = [
    0x48, 0x83, 0xec, 0x28, 0xe8, 0x37, 0x23, 0xb9, 0x02, 0x84, 0xc0, 0x74, 0x35, 0x8b,
    0x0d, 0xfd, 0x9c, 0x07, 0x05, 0xb8, 0x10, 0x00, 0x00, 0x00, 0x83, 0xc1, 0xfd, 0x83,
    0xf9, 0x02, 0x77, 0x0d, 0x89, 0xc8, 0x48, 0x8d, 0x15, 0xd7, 0x37, 0x07, 0x04, 0x48,
    0x8b, 0x04, 0xc2, 0x48, 0x8d, 0x0d, 0xdc, 0x9c, 0x07, 0x05, 0xb2, 0x01, 0x48, 0x01,
    0xc1, 0x48, 0x83, 0xc4, 0x28, 0xe9, 0xee, 0x49, 0xff, 0xff, 0x90, 0x48, 0x83, 0xc4,
    0x28, 0xc3,
];

enum Preview {
    Requested,
    Running { deadline: Instant, continued: bool, supplied_destination: bool },
}

#[derive(PartialEq, Eq)]
struct Sample {
    active: bool,
    kind: u32,
    ped: Option<u64>,
    phase: Option<u32>,
    flags: Option<u32>,
    ready: Option<u8>,
    destination_scene: Option<DestinationScene>,
}

#[derive(Debug, PartialEq, Eq)]
struct DestinationScene {
    active: u8,
    streaming: u8,
    mode: u32,
    resources_ready: u8,
    loader_ready: u8,
    direct_dependencies: u32,
    streaming_groups: u32,
}

struct Trace {
    until: Instant,
    last: Option<Sample>,
    next_resource_sample: Instant,
    last_resource_blockers: Option<u32>,
}

static TRACE: Mutex<Option<Trace>> = Mutex::new(None);
static QUERY: OnceLock<Option<SwitchQuery>> = OnceLock::new();
static PREVIEW: Mutex<Option<Preview>> = Mutex::new(None);

pub fn start(base: u64) {
    let query = QUERY.get_or_init(|| {
        (read(base + SWITCH_QUERY) == Some(QUERY_CODE)).then(|| {
            // SAFETY: the checked body has no arguments and returns the active switch byte.
            unsafe { std::mem::transmute::<u64, SwitchQuery>(base + SWITCH_QUERY) }
        })
    });
    if query.is_none() {
        log::line("character switch: unavailable on this title build");
        return;
    }
    *TRACE.lock().unwrap_or_else(|error| error.into_inner()) = Some(Trace {
        until: Instant::now() + Duration::from_secs(120),
        last: None,
        next_resource_sample: Instant::now(),
        last_resource_blockers: None,
    });
    log::line("character switch: tracing on the game thread for two minutes");
}

/// Queues a Story-only, in-place test that uses the title's camera controller.
pub fn request_preview(base: u64) {
    if read(base + START_POSITION_SWITCH) != Some(START_CODE)
        || read(base + CONTINUE_POSITION_SWITCH) != Some(CONTINUE_CODE)
        || read(base + CONTINUE_BODY) != Some(CONTINUE_BODY_CODE)
        || read(base + SET_POSITION_SWITCH_DESTINATION) != Some(DESTINATION_CODE)
        || read(base + ABORT_POSITION_SWITCH) != Some(ABORT_CODE)
    {
        log::line("character switch preview: title signatures unavailable");
        return;
    }
    start(base);
    if QUERY.get().copied().flatten().is_some() {
        let mut preview = PREVIEW.lock().unwrap_or_else(|error| error.into_inner());
        preview.get_or_insert(Preview::Requested);
    }
}

pub fn tick_preview(base: u64, ped: u64, position: [f32; 3], heading: f32) {
    let mut preview = PREVIEW.lock().unwrap_or_else(|error| error.into_inner());
    let Some(request) = preview.as_mut() else { return };
    let Some(query) = QUERY.get().copied().flatten() else { return };
    // SAFETY: this is the game tick, and the query only reads the verified title state.
    let active = unsafe { query() } != 0;
    match request {
        Preview::Requested => {
            if active
                || crate::online::is_online_fast()
                || !crate::vehicle::confirmed_on_foot(ped)
                || !position.into_iter().all(f32::is_finite)
                || !heading.is_finite()
            {
                *preview = None;
                log::line("character switch preview: return to on-foot Story free roam first");
                return;
            }
            let at = [position[0], position[1], position[2], 0.0];
            let request = PositionSwitch {
                origin: at,
                destination: at,
                unused: [0; 16],
                heading,
                style: 0,
                defer_reveal: 0,
                padding: [0; 2],
                flags: 0x62,
                request_kind: 0,
            };
            // SAFETY: the signature was checked when the action was queued.
            // The aligned request uses the verified field offsets; the engine copies its vectors.
            let begin: StartPositionSwitch = unsafe { std::mem::transmute(base + START_POSITION_SWITCH) };
            unsafe { begin(&request) };
            if unsafe { query() } != 0 {
                *preview = Some(Preview::Running {
                    deadline: Instant::now() + PREVIEW_TIMEOUT,
                    continued: false,
                    supplied_destination: false,
                });
                log::line("character switch preview: title started the camera transition");
            } else {
                *preview = None;
                log::line("character switch preview: title declined the request");
            }
        }
        Preview::Running { supplied_destination, .. } if !active => {
            log::line(&format!("character switch preview: title ended the transition (destination supplied: {supplied_destination})"));
            *preview = None;
        }
        Preview::Running { deadline, .. } if Instant::now() >= *deadline => {
            let kind = read(base + CONTROLLER_KIND).map(u32::from_le_bytes);
            if kind == Some(1) {
                // SAFETY: the checked cancellation routine releases only our active
                // position switch through the title's own cleanup on the game thread.
                let abort: unsafe extern "system" fn() = unsafe {
                    std::mem::transmute(base + ABORT_POSITION_SWITCH)
                };
                unsafe { abort() };
                log::line("character switch preview: canceled after 15 seconds");
            }
            *preview = None;
        }
        Preview::Running { continued, supplied_destination, .. } => {
            let kind = read(base + CONTROLLER_KIND).map(u32::from_le_bytes);
            let phase = read(base + POSITION_SWITCH_PHASE).map(u32::from_le_bytes);
            let flags = read(base + POSITION_SWITCH_FLAGS).map(u32::from_le_bytes);
            let ready = read::<1>(base + POSITION_SWITCH_READY).map(|value| value[0]);
            if !*continued && kind == Some(1) && phase == Some(8)
                && flags.is_some_and(|flags| flags & POSITION_PAUSE_FLAG != 0)
                && ready.is_some_and(|ready| ready & POSITION_PAUSE_READY == POSITION_PAUSE_READY)
            {
                // SAFETY: the engine is waiting at its tested position-switch handoff.
                // Its native continuation leaves the remaining readiness checks in place.
                let resume: ContinuePositionSwitch = unsafe { std::mem::transmute(base + CONTINUE_POSITION_SWITCH) };
                unsafe { resume() };
                *continued = true;
                log::line("character switch preview: continued through the title readiness gate");
            }
            if !*supplied_destination && kind == Some(1) && phase == Some(6)
                && flags.is_some_and(|flags| flags & POSITION_NEEDS_DESTINATION != 0)
            {
                let destination = SwitchPoint([position[0], position[1], position[2], 0.0]);
                // SAFETY: the checked coordinate wrapper copies the aligned vector and
                // supplies the destination to the active controller on the game thread.
                let set: SetPositionSwitchDestination = unsafe {
                    std::mem::transmute(base + SET_POSITION_SWITCH_DESTINATION)
                };
                unsafe { set(&destination, heading) };
                *supplied_destination = true;
                log::line("character switch preview: supplied the on-foot destination");
            }
        }
    }
}

pub fn on_tick(base: u64, ped: Option<u64>) {
    let mut trace = TRACE.lock().unwrap_or_else(|error| error.into_inner());
    let Some(current) = trace.as_mut() else { return };
    if Instant::now() >= current.until {
        *trace = None;
        log::line("character switch: trace ended");
        return;
    }
    let Some(query) = QUERY.get().copied().flatten() else { return };
    let Some(kind) = read(base + CONTROLLER_KIND).map(u32::from_le_bytes) else {
        return;
    };
    // SAFETY: this runs on the game thread and the verified query only reads the controller.
    let active = unsafe { query() } != 0;
    let (phase, flags, ready) = if active && kind == 1 {
        (
            read(base + POSITION_SWITCH_PHASE).map(u32::from_le_bytes),
            read(base + POSITION_SWITCH_FLAGS).map(u32::from_le_bytes),
            read::<1>(base + POSITION_SWITCH_READY).map(|value| value[0]),
        )
    } else {
        (None, None, None)
    };
    let destination_scene = (phase == Some(8)).then(|| sample_destination_scene(base)).flatten();
    if destination_scene.as_ref().is_some_and(|scene| {
        scene.active == 1 && scene.streaming == 1 && scene.mode != 2
            && scene.loader_ready == 1 && scene.resources_ready == 0
    }) {
        let now = Instant::now();
        if now >= current.next_resource_sample {
            current.next_resource_sample = now + Duration::from_millis(250);
            if let Some(blockers) = scene_resource_blockers(base)
                && current.last_resource_blockers != Some(blockers)
            {
                log::line(&format!("character switch: destination resources pending={blockers}"));
                current.last_resource_blockers = Some(blockers);
            }
        }
    } else {
        current.last_resource_blockers = None;
    }
    let sample = Sample { active, kind, ped, phase, flags, ready, destination_scene };
    if current.last.as_ref() != Some(&sample) {
        log::line(&format!(
            "character switch: active={active} controller={kind} phase={phase:?} flags={flags:x?} ready={ready:x?} player={ped:x?} scene={:?}",
            sample.destination_scene
        ));
        current.last = Some(sample);
    }
}

fn sample_destination_scene(base: u64) -> Option<DestinationScene> {
    if read(base + SCENE_QUERY) != Some(SCENE_QUERY_CODE) {
        return None;
    }
    let fields = read::<0xf6>(base + DESTINATION_SCENE)?;
    Some(DestinationScene {
        active: fields[0],
        streaming: fields[0xc0],
        mode: u32::from_le_bytes(fields[0xc4..0xc8].try_into().unwrap()),
        resources_ready: fields[0xf4],
        loader_ready: fields[0xf5],
        direct_dependencies: u32::from_le_bytes(fields[0x44..0x48].try_into().unwrap()),
        streaming_groups: u32::from_le_bytes(fields[0x84..0x88].try_into().unwrap()),
    })
}

/// Mirrors the title's read-only filter for the destination's resource list.
fn scene_resource_blockers(base: u64) -> Option<u32> {
    if read(base + SCENE_RESOURCE_SCAN) != Some(SCENE_RESOURCE_SCAN_CODE)
        || read(base + SCENE_RESOURCE_FILTER) != Some(SCENE_RESOURCE_FILTER_CODE)
    {
        return None;
    }
    let bit = read::<1>(base + DESTINATION_RESOURCE_BIT)?[0];
    let mask = 1u64.checked_shl(u32::from(bit))?;
    let list = base + STREAMING_RESOURCE_LIST;
    let range = read::<16>(list)?;
    let start = u64::from_le_bytes(range[..8].try_into().unwrap());
    let end = u64::from_le_bytes(range[8..].try_into().unwrap());
    let bytes = end.checked_sub(start)?;
    if bytes % 0x20 != 0 || bytes / 0x20 > MAX_SCENE_RESOURCES {
        return None;
    }
    if bytes == 0 {
        return Some(0);
    }
    let mut entries = vec![0; bytes as usize];
    if !crate::player::read_into(start, &mut entries) {
        return None;
    }
    let mut blockers = 0;
    for entry in entries.chunks_exact(0x20) {
        let object = u64::from_le_bytes(entry[..8].try_into().unwrap());
        let scenes = u64::from_le_bytes(entry[0x10..0x18].try_into().unwrap());
        if object == 0 || (scenes >> 8) & mask == 0 {
            continue;
        }
        let resource = crate::player::qword(object.checked_add(0x20)?)?;
        if resource != 0 {
            let flags = read::<1>(resource.checked_add(0x84)?)?[0];
            blockers += u32::from(flags & 0x48 == 0 && flags & 3 != 0);
        }
    }
    (read(list) == Some(range)).then_some(blockers)
}
