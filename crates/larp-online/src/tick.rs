//! M1: a tick on the game thread.
//!
//! The title runs a state machine each frame; while in the world, its
//! dispatcher calls the in-world state's update (`Tick::target`) from one
//! call site (`Tick::call_site`, an `e8 rel32`). We point that call at a
//! small stub near the title, which jumps to [`hooked`]: it runs our tick,
//! then the original update. The patch is one 4-byte rel32, written while
//! the title's main thread is suspended, and only if the bytes there are
//! the expected call.

use std::ffi::c_void;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::CloseHandle;
use windows_sys::Win32::System::Diagnostics::Debug::FlushInstructionCache;
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, TH32CS_SNAPTHREAD, THREADENTRY32, Thread32First, Thread32Next,
};
use windows_sys::Win32::System::Memory::{
    MEM_COMMIT, MEM_RESERVE, PAGE_EXECUTE_READ, PAGE_EXECUTE_READWRITE, VirtualAlloc, VirtualProtect,
};
use windows_sys::Win32::System::Threading::{
    GetCurrentProcess, GetCurrentProcessId, GetThreadDescription, OpenThread, ResumeThread, SuspendThread,
    THREAD_QUERY_LIMITED_INFORMATION, THREAD_SUSPEND_RESUME,
};

use std::sync::OnceLock;

use crate::builds::{Player, Tick};
use crate::log;

type Update = unsafe extern "system" fn(*mut c_void) -> u64;

static ORIGINAL: AtomicU64 = AtomicU64::new(0);
static TICKS: AtomicU64 = AtomicU64::new(0);
/// The title's base and how to find the player, for [`hooked`].
static PLAYER: OnceLock<(u64, Player)> = OnceLock::new();

pub(crate) fn active_player() -> Option<&'static (u64, Player)> {
    PLAYER.get()
}

/// Runs on the game thread, once per in-world update.
unsafe extern "system" fn hooked(state: *mut c_void) -> u64 {
    TICKS.fetch_add(1, Ordering::Relaxed);
    if let Some((base, player)) = PLAYER.get() {
        let position = crate::player::position(*base, player);
        crate::transition::on_tick(*base, position.map(|(_, ped, _)| ped));
        if let Some((position, ped, _)) = position {
            update_player(*base, player, ped, position);
        }
    }
    let original: Update = unsafe { std::mem::transmute(ORIGINAL.load(Ordering::Relaxed)) };
    unsafe { original(state) }
}

fn update_player(base: u64, player: &Player, ped: u64, position: [f32; 3]) {
    let veh = crate::vehicle::local_vehicle(base, player, ped);
    let online = crate::online::is_online_fast();
    if online {
        crate::online::remember_story_position(position);
    }
    let heading = crate::player::heading(ped).unwrap_or(0.0);
    crate::transition::tick_preview(base, ped, position, heading);
    let model = crate::experiment::ped_model_token(ped).and_then(crate::experiment::ped_asset_hash);
    let peers = crate::online::peer_positions().unwrap_or_default();
    let (weapon, health, combat_flags) = crate::combat::on_tick(ped, position, heading, &peers, online);
    crate::world::on_tick(online);
    crate::native::tick_server_doors();
    crate::arena::on_tick(base, player, ped, position, online && crate::online::my_id() != 0);
    crate::secrets::on_tick(position, online);
    crate::experiment::on_tick(ped);
    crate::puppet::on_tick(base, player, ped, position);
    if !crate::online::restore_story_position(ped, position) && !crate::online::resume_profile(ped, position) {
        crate::online::publish(larp_online_net::proto::LocalState {
            position, heading, model, weapon, health, combat_flags, vehicle: veh,
            save_checkpoint: online && veh.is_none() && crate::vehicle::confirmed_on_foot(ped),
            ambient: online.then(crate::puppet::local_ambient).flatten(),
        });
    }
}

/// Calls counted so far (for the rate log).
pub fn ticks() -> u64 {
    TICKS.load(Ordering::Relaxed)
}

/// The `e8 rel32` at `site` calls `target`?
fn calls(site: u64, target: u64) -> bool {
    // SAFETY: the title's code is mapped and readable.
    let b = unsafe { std::slice::from_raw_parts(site as *const u8, 5) };
    b[0] == 0xe8 && (site + 5).wrapping_add(i32::from_le_bytes(b[1..5].try_into().unwrap()) as i64 as u64) == target
}

/// 14 bytes, within ±2 GiB of `near`: `jmp [rip+0]; dq to`.
fn stub_near(near: u64, to: u64) -> Option<u64> {
    const GRAN: u64 = 0x10000;
    for step in 1..0x7000u64 {
        for at in [near.checked_sub(step * GRAN), near.checked_add(step * GRAN)].into_iter().flatten() {
            let at = at & !(GRAN - 1);
            // SAFETY: asks for a fresh page at a hint; null if taken.
            let p = unsafe { VirtualAlloc(at as *const _, 0x1000, MEM_RESERVE | MEM_COMMIT, PAGE_EXECUTE_READWRITE) };
            if p.is_null() {
                continue;
            }
            let p = p as u64;
            if p.abs_diff(near) > 0x7fff_0000 {
                continue; // too far: leak the page, keep looking
            }
            let mut code = [0xff, 0x25, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
            code[6..].copy_from_slice(&to.to_le_bytes());
            // SAFETY: our fresh page.
            unsafe {
                std::ptr::copy_nonoverlapping(code.as_ptr(), p as *mut u8, code.len());
                let mut old = 0;
                VirtualProtect(p as *const _, 0x1000, PAGE_EXECUTE_READ, &mut old);
            }
            return Some(p);
        }
    }
    None
}

/// Thread ids in this process whose description is `name`.
fn thread_named(name: &str) -> Option<u32> {
    // SAFETY: plain Toolhelp enumeration and name queries.
    unsafe {
        let snap = CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0);
        let mut e: THREADENTRY32 = std::mem::zeroed();
        e.dwSize = size_of::<THREADENTRY32>() as u32;
        let mut ok = Thread32First(snap, &mut e);
        let me = GetCurrentProcessId();
        let mut found = None;
        while ok != 0 && found.is_none() {
            if e.th32OwnerProcessID == me {
                let h = OpenThread(THREAD_QUERY_LIMITED_INFORMATION, 0, e.th32ThreadID);
                if !h.is_null() {
                    let mut w = std::ptr::null_mut();
                    if GetThreadDescription(h, &mut w) >= 0 && !w.is_null() {
                        let len = (0..).take_while(|&i| *w.add(i) != 0).count();
                        if String::from_utf16_lossy(std::slice::from_raw_parts(w, len)) == name {
                            found = Some(e.th32ThreadID);
                        }
                        windows_sys::Win32::Foundation::LocalFree(w.cast());
                    }
                    CloseHandle(h);
                }
            }
            ok = Thread32Next(snap, &mut e);
        }
        CloseHandle(snap);
        found
    }
}

/// Installs the tick, then logs its rate for a while. Runs on the mod's thread.
pub fn install(base: u64, tick: Tick, player: Player) {
    PLAYER.get_or_init(|| (base, player));
    let site = base + tick.call_site;
    let target = base + tick.target;
    if !calls(site, target) {
        log::line(&format!("tick: no expected call at t+{:#x}: staying off", tick.call_site));
        return;
    }
    // Wait for the title's main thread, so it can be held during the patch.
    let started = Instant::now();
    let main = loop {
        if let Some(t) = thread_named("title-main") {
            break t;
        }
        if started.elapsed() > Duration::from_secs(300) {
            log::line("tick: no title-main thread: staying off");
            return;
        }
        std::thread::sleep(Duration::from_millis(100));
    };
    let Some(stub) = stub_near(site, hooked as *const () as u64) else {
        log::line("tick: no memory near the title for a stub: staying off");
        return;
    };
    ORIGINAL.store(target, Ordering::SeqCst);
    let rel = (stub as i64 - (site + 5) as i64) as i32;
    // SAFETY: the main thread is suspended while the call's rel32 changes;
    // the page's protection is restored after.
    unsafe {
        let h = OpenThread(THREAD_SUSPEND_RESUME, 0, main);
        let held = !h.is_null() && SuspendThread(h) != u32::MAX;
        let mut old = 0;
        if held && VirtualProtect(site as *const _, 5, PAGE_EXECUTE_READWRITE, &mut old) != 0 {
            std::ptr::write_unaligned((site + 1) as *mut i32, rel);
            VirtualProtect(site as *const _, 5, old, &mut old);
            FlushInstructionCache(GetCurrentProcess(), site as *const _, 5);
        }
        if held {
            ResumeThread(h);
        }
        if !h.is_null() {
            CloseHandle(h);
        }
    }
    if !calls(site, stub) {
        log::line("tick: patch did not take: staying off");
        return;
    }
    log::line(&format!("tick: hooked t+{:#x} (main thread {main}, stub {stub:#x})", tick.call_site));
}

/// Logs ticks per second every 10 s.
pub fn log_rate() {
    let mut last = ticks();
    loop {
        std::thread::sleep(Duration::from_secs(10));
        let now = ticks();
        log::line(&format!("tick: {:.1}/s", (now - last) as f64 / 10.0));
        last = now;
    }
}
