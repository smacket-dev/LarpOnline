//! Client arena membership and restoration of the title's local wanted flag.

use std::sync::{Mutex, OnceLock};

use larp_online_net::arena::{Arena, MAX_ARENAS};

use crate::builds::Player;
use crate::player::{qword, read};

const LOOKUP: u64 = 0x020a_0320;
const SET_DISABLED: u64 = 0x03e9_5710;
const FLAGS: u64 = 0x14;
const DISABLED: u32 = 1 << 5;

const LOOKUP_BYTES: [u8; 19] = [
    0x48, 0x85, 0xc9, 0x74, 0x0b, 0x8b, 0x89, 0x9c, 0x00, 0x00, 0x00, 0xe9, 0xe0, 0x1a, 0xc6, 0xfe,
    0x31, 0xc0, 0xc3,
];
const SET_BYTES: [u8; 40] = [
    0x53, 0x48, 0x83, 0xec, 0x20, 0x89, 0xd3, 0xe8, 0x04, 0xac, 0x20, 0xfe, 0x48, 0x85, 0xc0, 0x74,
    0x11, 0x8b, 0x48, 0x14, 0x0f, 0xb6, 0xd3, 0xc1, 0xe2, 0x05, 0x83, 0xe1, 0xdf, 0x09, 0xd1, 0x89,
    0x48, 0x14, 0x48, 0x83, 0xc4, 0x20, 0x5b, 0xc3,
];
const LOOKUP_BODY: u64 = 0x00d0_1e10;
const LOOKUP_BODY_BYTES: [u8; 75] = [
    0x89, 0xc8, 0x25, 0x00, 0x00, 0x3e, 0x00, 0x3d, 0x00, 0x00, 0x06, 0x00, 0x75, 0x23, 0x81, 0xe1,
    0xff, 0xff, 0x01, 0x00, 0x0f, 0xaf, 0x0d, 0xa1, 0xd0, 0xeb, 0x09, 0x48, 0x8b, 0x05, 0xa6, 0xd0,
    0xeb, 0x09, 0x83, 0xc1, 0x4a, 0x0f, 0xb7, 0x04, 0x48, 0x48, 0x3d, 0xff, 0xff, 0x00, 0x00, 0x75,
    0x03, 0x31, 0xc0, 0xc3, 0x48, 0x8b, 0x0d, 0x9d, 0xd0, 0xeb, 0x09, 0x48, 0x0f, 0xaf, 0x81, 0xa8,
    0x04, 0x00, 0x00, 0x48, 0x03, 0x81, 0xa0, 0x04, 0x00, 0x00, 0xc3,
];

type Lookup = unsafe extern "system" fn(u64) -> u64;
type SetDisabled = unsafe extern "system" fn(u64, u8);

struct Engine {
    lookup: Lookup,
    set: SetDisabled,
}

impl Engine {
    fn for_title(base: u64) -> Option<&'static Self> {
        static ENGINE: OnceLock<Option<Engine>> = OnceLock::new();
        ENGINE.get_or_init(|| {
            if read(base + LOOKUP) != Some(LOOKUP_BYTES)
                || read(base + LOOKUP_BODY) != Some(LOOKUP_BODY_BYTES)
                || read(base + SET_DISABLED) != Some(SET_BYTES)
            {
                return None;
            }
            // SAFETY: the title's companion lookup and flag setter match their checked signatures.
            Some(unsafe {
                Self {
                    lookup: std::mem::transmute::<u64, Lookup>(base + LOOKUP),
                    set: std::mem::transmute::<u64, SetDisabled>(base + SET_DISABLED),
                }
            })
        }).as_ref()
    }

    fn target(&self, base: u64, player: &Player, ped: u64) -> Option<Target> {
        let companion = qword(ped + 0x48)?;
        let handle = crate::vehicle::handle_of(companion);
        if handle == 0 || qword(companion)? != base + player.companion_vtable || qword(companion + 0x38)? != ped {
            return None;
        }
        // SAFETY: the live ped and companion point to one another on the game thread.
        let record = unsafe { (self.lookup)(companion) };
        (record != 0).then_some(Target { ped, companion, handle, record })
    }
}

#[derive(Clone, Copy, PartialEq)]
struct Target {
    ped: u64,
    companion: u64,
    handle: u32,
    record: u64,
}

impl Target {
    fn disabled(self) -> Option<bool> {
        Some(u32::from_le_bytes(read(self.record + FLAGS)?) & DISABLED != 0)
    }

    fn set(self, engine: &Engine, disabled: bool) {
        // SAFETY: the caller has checked this identity and the setter only touches the wanted flag.
        unsafe { (engine.set)(self.companion, u8::from(disabled)) };
    }
}

static ARENAS: Mutex<Vec<Arena>> = Mutex::new(Vec::new());
static APPLIED: Mutex<Option<(Target, bool)>> = Mutex::new(None);

pub fn receive(arena: Arena) {
    let mut arenas = ARENAS.lock().unwrap();
    if arenas.len() < MAX_ARENAS {
        arenas.push(arena);
    }
}

pub fn clear() {
    ARENAS.lock().unwrap().clear();
}

pub fn on_tick(base: u64, player: &Player, ped: u64, position: [f32; 3], connected: bool) {
    let Ok(arenas) = ARENAS.try_lock() else { return };
    let arena = connected.then(|| arenas.iter().find(|arena| arena.contains(position))).flatten();
    let mut applied = APPLIED.lock().unwrap();
    if arena.is_none() && applied.is_none() { return; }
    let Some(engine) = Engine::for_title(base) else { return };
    let target = engine.target(base, player, ped);
    if let Some((previous, disabled)) = *applied
        && (arena.is_none() || Some(previous) != target)
    {
        if engine.target(base, player, previous.ped) == Some(previous) {
            previous.set(engine, disabled);
            if previous.disabled() != Some(disabled) { return; }
            crate::log::line(&format!("arena: restored wanted suppression to {disabled}"));
        }
        *applied = None;
    }
    let (Some(arena), Some(target)) = (arena, target) else { return };
    let Some(disabled) = target.disabled() else { return };
    if !disabled {
        target.set(engine, true);
        if target.disabled() != Some(true) { return; }
    }
    if applied.is_none() {
        *applied = Some((target, disabled));
        crate::log::line(&format!("arena: {} enabled wanted suppression (previously {disabled})", arena.name));
        crate::overlay::push_notice(&format!("Entered {}", arena.name));
    }
}

pub fn probe(ped: u64) {
    let Some((base, player)) = crate::tick::active_player() else { return };
    let status = Engine::for_title(*base).and_then(|engine| engine.target(*base, player, ped))
        .and_then(Target::disabled);
    crate::log::line(&format!("arena: wanted suppression probe {status:?}"));
}
