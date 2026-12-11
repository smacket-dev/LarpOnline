//! Read-only diagnostics for the game's character-switch controller.

use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use crate::{log, player::read};

const SWITCH_QUERY: u64 = 0x051e_d070;
const CONTROLLER_KIND: u64 = 0x076d_4a40;
const POSITION_SWITCH_PHASE: u64 = 0x076d_4b10;
const POSITION_SWITCH_FLAGS: u64 = 0x076d_4a90;
const QUERY_CODE: [u8; 45] = [
    0x8b, 0x0d, 0xca, 0x79, 0x4e, 0x02, 0xb8, 0x10, 0x00, 0x00, 0x00, 0x83, 0xc1, 0xfd, 0x83,
    0xf9, 0x02, 0x77, 0x0d, 0x89, 0xc8, 0x48, 0x8d, 0x15, 0xa4, 0x14, 0x4e, 0x01, 0x48, 0x8b,
    0x04, 0xc2, 0x48, 0x8d, 0x0d, 0xa9, 0x79, 0x4e, 0x02, 0x0f, 0xb6, 0x44, 0x08, 0x38, 0xc3,
];

type SwitchQuery = unsafe extern "system" fn() -> u8;

#[derive(PartialEq, Eq)]
struct Sample {
    active: bool,
    kind: u32,
    ped: Option<u64>,
    phase: Option<u32>,
    flags: Option<u32>,
}

struct Trace {
    until: Instant,
    last: Option<Sample>,
}

static TRACE: Mutex<Option<Trace>> = Mutex::new(None);
static QUERY: OnceLock<Option<SwitchQuery>> = OnceLock::new();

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
    });
    log::line("character switch: tracing on the game thread for two minutes");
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
    let (phase, flags) = if active && kind == 1 {
        (
            read(base + POSITION_SWITCH_PHASE).map(u32::from_le_bytes),
            read(base + POSITION_SWITCH_FLAGS).map(u32::from_le_bytes),
        )
    } else {
        (None, None)
    };
    let sample = Sample { active, kind, ped, phase, flags };
    if current.last.as_ref() != Some(&sample) {
        log::line(&format!(
            "character switch: active={active} controller={kind} phase={phase:?} flags={flags:x?} player={ped:x?}"
        ));
        current.last = Some(sample);
    }
}
