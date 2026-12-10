//! `larp_online.log`, beside the DLL, plus the console larp writes to.

use std::fs::File;
use std::io::Write;
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

use windows_sys::Win32::Foundation::HINSTANCE;
use windows_sys::Win32::System::LibraryLoader::GetModuleFileNameW;

static FILE: Mutex<Option<File>> = Mutex::new(None);
static START: OnceLock<Instant> = OnceLock::new();
static DIR: OnceLock<PathBuf> = OnceLock::new();

/// The folder the DLL is in (set by [`open_beside`]).
pub fn dir() -> Option<&'static PathBuf> {
    DIR.get()
}

fn own_path(module: HINSTANCE) -> Option<PathBuf> {
    use std::os::windows::ffi::OsStringExt;
    let mut buf = vec![0u16; 1024];
    // SAFETY: the buffer's length is passed; `module` is this DLL.
    let n = unsafe { GetModuleFileNameW(module, buf.as_mut_ptr(), buf.len() as u32) } as usize;
    (n > 0 && n < buf.len()).then(|| PathBuf::from(std::ffi::OsString::from_wide(&buf[..n])))
}

/// Opens (truncates) `larp_online.log` in the DLL's folder.
pub fn open_beside(module: HINSTANCE) {
    START.get_or_init(Instant::now);
    let Some(dll) = own_path(module) else { return };
    if let Some(d) = dll.parent() {
        DIR.get_or_init(|| d.to_path_buf());
    }
    let path = dll.with_file_name("larp_online.log");
    if let Ok(file) = File::create(&path) {
        *FILE.lock().unwrap_or_else(|e| e.into_inner()) = Some(file);
    }
}

/// One line, with the time since the mod loaded.
pub fn line(text: &str) {
    let ms = START.get_or_init(Instant::now).elapsed().as_millis();
    let text = format!("[{:>7}.{:03}] {text}", ms / 1000, ms % 1000);
    eprintln!("larp-online: {text}");
    if let Some(file) = FILE.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
        let _ = writeln!(file, "{text}");
        let _ = file.flush();
    }
}
