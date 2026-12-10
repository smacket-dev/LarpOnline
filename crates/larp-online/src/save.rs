//! Story save protection: prevents `XGameSave` writes and container deletes
//! while online, so online sessions cannot overwrite or corrupt story saves.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::builds::Player;
use crate::log;

/// `E_GAME_SAVE_NO_ACCESS` (`0x80830002`).
const NO_ACCESS: i32 = 0x8083_0002_u32 as i32;

static CREATE_TRAMP: AtomicU64 = AtomicU64::new(0);
static SUBMIT_TRAMP: AtomicU64 = AtomicU64::new(0);
static DELETE_TRAMP: AtomicU64 = AtomicU64::new(0);
static INSTALLED: OnceLock<bool> = OnceLock::new();

pub fn hooks_failed() -> bool {
    INSTALLED.get() == Some(&false)
}

type Save3 = unsafe extern "system" fn(u64, u64, u64) -> i32;
type Save2 = unsafe extern "system" fn(u64, u64) -> i32;

unsafe extern "system" fn hooked_create_update(container: u64, display: u64, out: u64) -> i32 {
    if crate::online::blocks_story_saves() {
        log::line("save: blocked XGameSaveCreateUpdate while online");
        return NO_ACCESS;
    }
    // SAFETY: set before the patch that makes this reachable.
    let original: Save3 = unsafe { std::mem::transmute(CREATE_TRAMP.load(Ordering::Acquire)) };
    unsafe { original(container, display, out) }
}

unsafe extern "system" fn hooked_submit_async(update: u64, async_block: u64) -> i32 {
    if crate::online::blocks_story_saves() {
        log::line("save: blocked XGameSaveSubmitUpdateAsync while online");
        return NO_ACCESS;
    }
    // SAFETY: set before the patch that makes this reachable.
    let original: Save2 = unsafe { std::mem::transmute(SUBMIT_TRAMP.load(Ordering::Acquire)) };
    unsafe { original(update, async_block) }
}

unsafe extern "system" fn hooked_delete_async(provider: u64, name: u64, async_block: u64) -> i32 {
    if crate::online::blocks_story_saves() {
        log::line("save: blocked XGameSaveDeleteContainerAsync while online");
        return NO_ACCESS;
    }
    // SAFETY: set before the patch that makes this reachable.
    let original: Save3 = unsafe { std::mem::transmute(DELETE_TRAMP.load(Ordering::Acquire)) };
    unsafe { original(provider, name, async_block) }
}

/// Installs the `XGameSave` write-blocking hooks for `player`.
pub fn install(base: u64, player: &Player) {
    let hooks = [
        (
            "XGameSaveCreateUpdate",
            player.save_create_update,
            player.save_create_update_entry,
            hooked_create_update as *const () as u64,
            &CREATE_TRAMP,
        ),
        (
            "XGameSaveSubmitUpdateAsync",
            player.save_submit_async,
            player.save_submit_async_entry,
            hooked_submit_async as *const () as u64,
            &SUBMIT_TRAMP,
        ),
        (
            "XGameSaveDeleteContainerAsync",
            player.save_delete_async,
            player.save_delete_async_entry,
            hooked_delete_async as *const () as u64,
            &DELETE_TRAMP,
        ),
    ];
    let mut all_installed = true;
    for (name, rva, entry, hook, slot) in hooks {
        if crate::pin::patch(base + rva, entry, hook, slot) {
            log::line(&format!("save: hooked {name} at t+{rva:#x}"));
        } else {
            all_installed = false;
            log::line(&format!("save: could not hook {name} at t+{rva:#x}"));
        }
    }
    let _ = INSTALLED.set(all_installed);
}
