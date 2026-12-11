//! Finding the title's module: already loaded, or when larp maps it.

use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicPtr, Ordering};

use windows_sys::Win32::Foundation::HMODULE;
use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
use windows_sys::Win32::System::ProcessStatus::{EnumProcessModules, GetModuleBaseNameW};
use windows_sys::Win32::System::Threading::GetCurrentProcess;

use crate::{builds, log, pe, title_hash_prefix};

#[repr(C)]
struct UnicodeString {
    length: u16,
    maximum_length: u16,
    buffer: *const u16,
}

/// `LDR_DLL_NOTIFICATION_DATA` (the loaded and unloaded halves share it).
#[repr(C)]
struct NotificationData {
    flags: u32,
    full_dll_name: *const UnicodeString,
    base_dll_name: *const UnicodeString,
    dll_base: *mut c_void,
    size_of_image: u32,
}

const LDR_DLL_NOTIFICATION_REASON_LOADED: u32 = 1;

type Notification = unsafe extern "system" fn(u32, *const NotificationData, *mut c_void);

type Register = unsafe extern "system" fn(u32, Notification, *mut c_void, *mut *mut c_void) -> i32;

/// `ntdll!LdrRegisterDllNotification`, which the SDK's `ntdll.lib` does not
/// export: looked up in the already-loaded `ntdll.dll` (no library load
/// under the loader lock).
fn register_function() -> Option<Register> {
    let name: Vec<u16> = "ntdll.dll\0".encode_utf16().collect();
    // SAFETY: NUL-terminated name; ntdll is in every process.
    let ntdll = unsafe { GetModuleHandleW(name.as_ptr()) };
    if ntdll.is_null() {
        return None;
    }
    // SAFETY: NUL-terminated name.
    let proc = unsafe { GetProcAddress(ntdll, c"LdrRegisterDllNotification".as_ptr().cast()) }?;
    // SAFETY: the export has this signature (documented in `ntldr.h`).
    Some(unsafe { std::mem::transmute::<unsafe extern "system" fn() -> isize, Register>(proc) })
}

static FOUND: AtomicBool = AtomicBool::new(false);
static COOKIE: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());

/// Looks at the modules already loaded, then registers for new ones.
pub fn watch() {
    for (base, name) in loaded_modules() {
        if title_hash_prefix(&name).is_some() {
            found(base as usize, name);
            return;
        }
    }
    let Some(register) = register_function() else {
        log::line("LdrRegisterDllNotification not found: staying off");
        return;
    };
    let mut cookie = std::ptr::null_mut();
    // SAFETY: `on_load` matches `PLDR_DLL_NOTIFICATION_FUNCTION`; the DLL is
    // never unloaded while larp runs.
    let status = unsafe { register(0, on_load, std::ptr::null_mut(), &mut cookie) };
    if status < 0 {
        log::line(&format!("could not watch for the title (NTSTATUS {status:#010x}): staying off"));
    } else {
        COOKIE.store(cookie, Ordering::SeqCst);
        log::line("waiting for larp to map the title");
    }
}

fn loaded_modules() -> Vec<(HMODULE, String)> {
    let mut modules: Vec<HMODULE> = vec![std::ptr::null_mut(); 1024];
    let mut needed = 0u32;
    // SAFETY: the buffer's size in bytes is passed.
    let ok = unsafe {
        EnumProcessModules(
            GetCurrentProcess(),
            modules.as_mut_ptr(),
            (modules.len() * size_of::<HMODULE>()) as u32,
            &mut needed,
        )
    };
    if ok == 0 {
        return Vec::new();
    }
    modules.truncate((needed as usize / size_of::<HMODULE>()).min(modules.len()));
    modules
        .into_iter()
        .filter_map(|m| {
            let mut buf = [0u16; 260];
            // SAFETY: the buffer's length in characters is passed.
            let n = unsafe { GetModuleBaseNameW(GetCurrentProcess(), m, buf.as_mut_ptr(), buf.len() as u32) };
            (n > 0).then(|| (m, String::from_utf16_lossy(&buf[..n as usize])))
        })
        .collect()
}

/// Called by the loader, under its lock, for every DLL loaded or unloaded.
unsafe extern "system" fn on_load(reason: u32, data: *const NotificationData, _context: *mut c_void) {
    if reason != LDR_DLL_NOTIFICATION_REASON_LOADED || data.is_null() || FOUND.load(Ordering::SeqCst) {
        return;
    }
    // SAFETY: the loader passes valid data and name for the call's duration.
    let (base, name) = unsafe {
        let data = &*data;
        let name = &*data.base_dll_name;
        let chars = std::slice::from_raw_parts(name.buffer, usize::from(name.length) / 2);
        (data.dll_base as usize, String::from_utf16_lossy(chars))
    };
    if title_hash_prefix(&name).is_some() {
        found(base, name);
    }
}

/// The title is mapped at `base`: the rest happens on a thread of its own,
/// out of the loader lock.
fn found(base: usize, name: String) {
    if FOUND.swap(true, Ordering::SeqCst) {
        return;
    }
    std::thread::Builder::new()
        .name("larp-online".into())
        .spawn(move || identify(base, &name))
        .ok();
}

fn identify(base: usize, name: &str) {
    let prefix = title_hash_prefix(name).unwrap_or_default();
    // SAFETY: a mapped image's first page holds its headers and stays mapped
    // for the run.
    let first_page = unsafe { std::slice::from_raw_parts(base as *const u8, 0x1000) };
    let headers = pe::headers(first_page);
    log::line(&format!("title mapped at {base:#x} as {name}"));
    if let Some(h) = headers {
        log::line(&format!(
            "  headers: stamp {:#010x}, size {:#x}, preferred base {:#x}",
            h.time_date_stamp, h.size_of_image, h.image_base
        ));
    } else {
        log::line("  headers: not a PE32+ image?");
    }
    match builds::identify(prefix) {
        Some(build) => {
            log::line(&format!("build {} ({}): watching the player", build.label, build.blake3));
            let (tick, player) = (build.tick, build.player);
            crate::online::init();
            if let Some(dir) = crate::log::dir().cloned() {
                let title = base as u64;
                crate::watch::set_title(title);
                crate::experiment::init(title, &player);
                crate::native::init(title);
                if let Ok(filter) = std::env::var("LARP_ONLINE_TRACE_SCRIPT") {
                    crate::script_trace::start(&filter);
                }
                crate::world::init(title, &player);
                crate::combat::init(title, &player);
                crate::save::install(title, &player);
                crate::overlay::init(dir.clone());
                match crate::config::load(&dir) {
                    Ok(settings) => {
                        crate::secrets::init(&dir, settings.secrets_source.as_deref());
                        match settings.start {
                            crate::config::Mode::Story => log::line("mode: story (switch with `online` in larp_online.cmd)"),
                            crate::config::Mode::Online => crate::online::go_online(Ok(settings)),
                        }
                    }
                    Err(e) => log::line(&format!("mode: story (larp_online.ini: {e})")),
                }
                // Process manual commands after applying the configured startup mode.
                std::thread::Builder::new().name("larp-online test".into()).spawn(move || crate::experiment::watch(dir, title)).ok();
            }
            std::thread::Builder::new()
                .name("larp-online tick".into())
                .spawn(move || {
                    crate::tick::install(base as u64, tick, player);
                    crate::tick::log_rate();
                })
                .ok();
            crate::player::run(base as u64, build.player);
        }
        None => log::line(&format!("build {prefix}... is not one larp-online knows: staying off")),
    }
}
