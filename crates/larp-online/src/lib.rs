//! larp-online: the client half of self-hosted online for larp, loaded as a
//! mod (larp loads every `.dll` in its `mods\` folders before it maps the
//! title).
//!
//! M0: find the title's module when larp maps it, say which build it is,
//! and stay off on a build we have no offsets for.
//! M1: log the local player's position once a second
//! ([`player`]) and a game-thread tick ([`tick`]).
//! M2: join a server from `larp_online.ini` ([`config`], [`online`]), send the
//! player's position, and log the other players'.
//!
//! larp maps the title from a prepared copy named
//! `larp-image-<first 16 hex digits of the original's BLAKE3>.dll`, so the
//! module's name is enough to identify the build ([`builds`]). Mods load
//! first, so [`DllMain`] registers for DLL load notifications and also
//! looks at what is already loaded, in case a later larp loads mods after
//! the title.

pub mod builds;
pub mod combat;
pub mod config;
pub mod online;
pub mod experiment;
pub mod log;
mod native;
mod transition;
mod script_trace;
mod arena;
pub mod overlay;
mod menu_pad;
pub mod pe;
pub mod secrets;
mod pin;
pub mod player;
mod puppet;
mod save;
pub mod tick;
pub mod vehicle;
pub mod watch;
pub mod world;
mod title;

use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, Ordering};

use windows_sys::Win32::Foundation::HINSTANCE;
use windows_sys::Win32::System::SystemServices::DLL_PROCESS_ATTACH;

/// The prefix of the title's prepared copy, as `larp_loader` names it.
pub const TITLE_PREFIX: &str = "larp-image-";

/// The build prefix (16 lowercase hex digits) in a module's file name, if
/// it is a title larp mapped.
pub fn title_hash_prefix(module_name: &str) -> Option<&str> {
    let lower_ok = module_name.len() == TITLE_PREFIX.len() + 16 + 4;
    let name = module_name.get(..TITLE_PREFIX.len())?;
    if !lower_ok || !name.eq_ignore_ascii_case(TITLE_PREFIX) {
        return None;
    }
    let rest = &module_name[TITLE_PREFIX.len()..];
    let (hex, ext) = rest.split_at(16);
    (ext.eq_ignore_ascii_case(".dll") && hex.bytes().all(|b| b.is_ascii_hexdigit())).then_some(hex)
}

static ATTACHED: AtomicBool = AtomicBool::new(false);

/// # Safety
/// Called by the Windows loader only.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn DllMain(module: HINSTANCE, reason: u32, _reserved: *mut c_void) -> i32 {
    if reason == DLL_PROCESS_ATTACH && !ATTACHED.swap(true, Ordering::SeqCst) {
        // Under the loader lock: open the log, register, look around. No
        // library loads and no waiting here; the work on the title runs on a
        // thread of its own (`title::found`).
        log::open_beside(module);
        log::line(&format!("larp-online {} loaded", env!("CARGO_PKG_VERSION")));
        title::watch();
    }
    1
}

#[cfg(test)]
mod tests {
    use super::title_hash_prefix;

    #[test]
    fn title_names() {
        assert_eq!(title_hash_prefix("larp-image-b99f876b74d4a77f.dll"), Some("b99f876b74d4a77f"));
        assert_eq!(title_hash_prefix("LARP-IMAGE-B99F876B74D4A77F.DLL"), Some("B99F876B74D4A77F"));
        assert_eq!(title_hash_prefix("larp-image-b99f876b74d4a77.dll"), None);
        assert_eq!(title_hash_prefix("larp-image-b99f876b74d4a77g.dll"), None);
        assert_eq!(title_hash_prefix("larp-image-b99f876b74d4a77f.exe"), None);
        assert_eq!(title_hash_prefix("winmm.dll"), None);
        assert_eq!(title_hash_prefix(""), None);
    }
}
