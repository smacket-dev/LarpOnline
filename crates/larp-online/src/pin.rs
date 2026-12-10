//! Turning a stand-in's AI off: its movement can't win.
//!
//! The game moves a dynamic entity by setting its companion's matrix through
//! one function (`t+0x11d0a0`: rcx = companion, rdx = 64-byte matrix, r8b =
//! pass it on to the entity), whatever moves it: its AI, its animation, a
//! script. That function is hooked: for a companion of a stand-in, the
//! matrix is replaced by the remote player's (position and heading), and
//! the call goes on as the game made it. Every
//! other call goes through untouched. The entity's own set-matrix
//! (`t+0xdb8cc0`) is hooked the same way, for whatever moves the entity
//! directly.

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};

use windows_sys::Win32::System::Diagnostics::Debug::{CONTEXT, CONTEXT_CONTROL_AMD64, FlushInstructionCache, GetThreadContext};
use windows_sys::Win32::System::Diagnostics::ToolHelp::{CreateToolhelp32Snapshot, TH32CS_SNAPTHREAD, THREADENTRY32, Thread32First, Thread32Next};
use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_EXECUTE_READ, PAGE_EXECUTE_READWRITE, VirtualAlloc, VirtualFree, VirtualProtect};
use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetCurrentProcessId, GetCurrentThreadId, OpenThread, ResumeThread, SuspendThread, THREAD_GET_CONTEXT, THREAD_SUSPEND_RESUME};
use windows_sys::Win32::Foundation::CloseHandle;

use crate::log;

/// RVA of the companion set-matrix and its first instructions (19 bytes, four
/// whole instructions, none relative to rip): moved to the trampoline.
pub const SET_COMPANION: u64 = 0x11d0a0;
const ENTRY: [u8; 19] = [
    0xc5, 0xfc, 0x10, 0x02, // vmovups ymm0,[rdx]
    0xc5, 0xfc, 0x10, 0x4a, 0x20, // vmovups ymm1,[rdx+20h]
    0xc5, 0xfc, 0x11, 0x49, 0x60, // vmovups [rcx+60h],ymm1
    0xc5, 0xfc, 0x11, 0x41, 0x40, // vmovups [rcx+40h],ymm0
];

/// RVA of the entity set-matrix (rcx = entity, rdx = 64-byte matrix) and its
/// first instructions (16 bytes: the pushes and `sub rsp,28h`).
pub const SET_ENTITY: u64 = 0xdb8cc0;
const ENTITY_ENTRY: [u8; 16] = [0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x56, 0x57, 0x55, 0x53, 0x48, 0x83, 0xec, 0x28];

/// RVA of `CPedMotionData` update (rcx = `CPed + 0x14B0`, whose first qword is
/// the companion) and its first 17 bytes (zero RIP-relative instructions).
pub const UPDATE_MOTION: u64 = 0x9072e0;
const MOTION_ENTRY: [u8; 17] = [
    0x56, // push rsi
    0x57, // push rdi
    0x53, // push rbx
    0x48, 0x83, 0xec, 0x40, // sub rsp, 40h
    0xc5, 0xfb, 0x10, 0x41, 0x20, // vmovsd xmm0, [rcx+20h]
    0x48, 0x8d, 0x7c, 0x24, 0x28, // lea rdi, [rsp+28h]
];

const SLOTS: usize = 16;
/// The entity of each slot (0: none).
static ENTITY: [AtomicU64; SLOTS] = [const { AtomicU64::new(0) }; SLOTS];
static VEH_ENTITY: [AtomicU64; SLOTS] = [const { AtomicU64::new(0) }; SLOTS];
static VEH_MATRIX: [[AtomicU64; 8]; SLOTS] = [const { [const { AtomicU64::new(0) }; 8] }; SLOTS];
static ENTITY_TRAMPOLINE: AtomicU64 = AtomicU64::new(0);
/// Companions pinned (0: free) and the position block each is held at.
static COMPANION: [AtomicU64; SLOTS] = [const { AtomicU64::new(0) }; SLOTS];
static MATRIX: [[AtomicU64; 8]; SLOTS] = [const { [const { AtomicU64::new(0) }; 8] }; SLOTS];
/// Desired move-blend ratio (f32 bits) for each slot (0.0 idle, ~0.8-1.2 walk, 2.0 run).
static BLEND: [AtomicU32; SLOTS] = [const { AtomicU32::new(0) }; SLOTS];
static ANY: AtomicBool = AtomicBool::new(false);
static TRAMPOLINE: AtomicU64 = AtomicU64::new(0);
static MOTION_TRAMPOLINE: AtomicU64 = AtomicU64::new(0);
static OVERRIDDEN: AtomicU64 = AtomicU64::new(0);
static MOTION_OVERRIDDEN: AtomicU64 = AtomicU64::new(0);

type SetCompanion = unsafe extern "system" fn(u64, *const u8, u64, u64, u64, u64) -> u64;
type UpdateMotion = unsafe extern "system" fn(u64, u64, u64, u64, u64, u64) -> u64;

unsafe extern "system" fn hooked(c: u64, m: *const u8, notify: u64, r9: u64, a5: u64, a6: u64) -> u64 {
    // SAFETY: set before the patch that makes this reachable.
    let original: SetCompanion = unsafe { std::mem::transmute(TRAMPOLINE.load(Ordering::Acquire)) };
    if ANY.load(Ordering::Relaxed)
        && let Some(i) = COMPANION.iter().position(|s| s.load(Ordering::Relaxed) == c)
    {
        let mine = held_matrix(i);
        OVERRIDDEN.fetch_add(1, Ordering::Relaxed);
        // SAFETY: the original with the caller's arguments but our matrix.
        return unsafe { original(c, mine.as_ptr(), notify, r9, a5, a6) };
    }
    // SAFETY: the original with the caller's arguments.
    unsafe { original(c, m, notify, r9, a5, a6) }
}

unsafe extern "system" fn hooked_entity(e: u64, m: *const u8, r8: u64, r9: u64, a5: u64, a6: u64) -> u64 {
    // SAFETY: set before the patch that makes this reachable.
    let original: SetCompanion = unsafe { std::mem::transmute(ENTITY_TRAMPOLINE.load(Ordering::Acquire)) };
    if ANY.load(Ordering::Relaxed) {
        if let Some(i) = ENTITY.iter().position(|s| s.load(Ordering::Relaxed) == e) {
            let mine = held_matrix_from(&MATRIX[i]);
            OVERRIDDEN.fetch_add(1, Ordering::Relaxed);
            // SAFETY: the original with the caller's arguments but our matrix.
            return unsafe { original(e, mine.as_ptr(), r8, r9, a5, a6) };
        }
        if let Some(i) = VEH_ENTITY.iter().position(|s| s.load(Ordering::Relaxed) == e) {
            let mine = held_matrix_from(&VEH_MATRIX[i]);
            OVERRIDDEN.fetch_add(1, Ordering::Relaxed);
            // SAFETY: the original with the caller's arguments but our matrix.
            return unsafe { original(e, mine.as_ptr(), r8, r9, a5, a6) };
        }
    }
    // SAFETY: the original with the caller's arguments.
    unsafe { original(e, m, r8, r9, a5, a6) }
}

unsafe extern "system" fn hooked_motion(motion_data: u64, rdx: u64, r8: u64, r9: u64, a5: u64, a6: u64) -> u64 {
    // SAFETY: set before the patch that makes this reachable.
    let original: UpdateMotion = unsafe { std::mem::transmute(MOTION_TRAMPOLINE.load(Ordering::Acquire)) };
    if ANY.load(Ordering::Relaxed) && motion_data > 0x10000 {
        // SAFETY: `rcx` is `CPed + 0x14B0`, whose first qword is the companion pointer.
        let comp = unsafe { *(motion_data as *const u64) };
        if let Some(i) = COMPANION.iter().position(|s| s.load(Ordering::Relaxed) == comp) {
            let blend = f32::from_bits(BLEND[i].load(Ordering::Relaxed));
            // Write desiredMoveBlendRatio.x before calling original, then lock currentMoveBlendRatio.x
            // as well as CPed+0x14A0 (scalar moveBlendRatio) and CPed+0x1490 (speed m/s) after.
            // SAFETY: `motion_data` is `CPed + 0x14B0` inside an active `CPed`.
            unsafe {
                *((motion_data + 0x10) as *mut f32) = blend;
            }
            let r = unsafe { original(motion_data, rdx, r8, r9, a5, a6) };
            // SAFETY: same `CPed` fields.
            unsafe {
                *((motion_data + 0x20) as *mut f32) = blend;
                *((motion_data - 0x10) as *mut f32) = blend;
                *((motion_data - 0x20) as *mut f32) = blend * 1.9;
            }
            MOTION_OVERRIDDEN.fetch_add(1, Ordering::Relaxed);
            return r;
        }
    }
    // SAFETY: the original with the caller's arguments.
    unsafe { original(motion_data, rdx, r8, r9, a5, a6) }
}

fn held_matrix_from(slot: &[AtomicU64; 8]) -> [u8; 64] {
    let mut m = [0u8; 64];
    for (k, q) in slot.iter().enumerate() {
        m[k * 8..][..8].copy_from_slice(&q.load(Ordering::Relaxed).to_le_bytes());
    }
    m
}

fn held_matrix(i: usize) -> [u8; 64] {
    held_matrix_from(&MATRIX[i])
}

fn store_matrix(slot: &[AtomicU64; 8], m: &[u8; 64]) {
    for (k, q) in slot.iter().enumerate() {
        q.store(u64::from_le_bytes(m[k * 8..][..8].try_into().unwrap()), Ordering::Relaxed);
    }
}

fn refresh_any() {
    let ped = COMPANION.iter().any(|s| s.load(Ordering::Relaxed) != 0);
    let veh = VEH_ENTITY.iter().any(|s| s.load(Ordering::Relaxed) != 0);
    ANY.store(ped || veh, Ordering::Relaxed);
}

/// Holds `companion` (and its `entity`) at matrix `m` and move-blend ratio
/// `blend` until [`release`] (or a later `hold`).
pub fn hold(entity: u64, companion: u64, m: &[u8; 64], blend: f32) {
    let slot = COMPANION
        .iter()
        .position(|s| s.load(Ordering::Relaxed) == companion)
        .or_else(|| COMPANION.iter().position(|s| s.compare_exchange(0, companion, Ordering::SeqCst, Ordering::SeqCst).is_ok()));
    if let Some(i) = slot {
        ENTITY[i].store(entity, Ordering::Relaxed);
        BLEND[i].store(blend.to_bits(), Ordering::Relaxed);
        store_matrix(&MATRIX[i], m);
        ANY.store(true, Ordering::Relaxed);
    }
}

pub fn release(companion: u64) {
    for (i, s) in COMPANION.iter().enumerate() {
        if s.load(Ordering::SeqCst) == companion {
            ENTITY[i].store(0, Ordering::SeqCst);
            BLEND[i].store(0, Ordering::Relaxed);
            s.store(0, Ordering::SeqCst);
        }
    }
    refresh_any();
}

/// Holds a remote vehicle entity at matrix `m` until [`release_vehicle`].
pub fn hold_vehicle(entity: u64, m: &[u8; 64]) {
    let slot = VEH_ENTITY
        .iter()
        .position(|s| s.load(Ordering::Relaxed) == entity)
        .or_else(|| VEH_ENTITY.iter().position(|s| s.compare_exchange(0, entity, Ordering::SeqCst, Ordering::SeqCst).is_ok()));
    if let Some(i) = slot {
        store_matrix(&VEH_MATRIX[i], m);
        ANY.store(true, Ordering::Relaxed);
    }
}

pub fn release_vehicle(entity: u64) {
    for s in &VEH_ENTITY {
        if s.load(Ordering::SeqCst) == entity {
            s.store(0, Ordering::SeqCst);
        }
    }
    refresh_any();
}

/// Calls replaced so far (for the log): `(matrix_moves, motion_updates)`.
pub fn overridden() -> (u64, u64) {
    (OVERRIDDEN.load(Ordering::Relaxed), MOTION_OVERRIDDEN.load(Ordering::Relaxed))
}

/// Installs the matrix and motion-data hooks.
pub fn install(base: u64) -> bool {
    let companion = patch(base + SET_COMPANION, &ENTRY, hooked as *const () as u64, &TRAMPOLINE);
    if companion {
        log::line(&format!("pin: hooked the companion set-matrix t+{SET_COMPANION:#x}"));
    } else {
        log::line("pin: companion set-matrix not hooked: stand-ins keep their AI");
    }
    let entity = patch(base + SET_ENTITY, &ENTITY_ENTRY, hooked_entity as *const () as u64, &ENTITY_TRAMPOLINE);
    if entity {
        log::line(&format!("pin: hooked the entity set-matrix t+{SET_ENTITY:#x}"));
    } else {
        log::line("pin: entity set-matrix not hooked");
    }
    let motion = patch(base + UPDATE_MOTION, &MOTION_ENTRY, hooked_motion as *const () as u64, &MOTION_TRAMPOLINE);
    if motion {
        log::line(&format!("pin: hooked the motion-data update t+{UPDATE_MOTION:#x}"));
    } else {
        log::line("pin: motion-data update not hooked");
    }
    companion || entity || motion
}

/// Redirects the function at `at`, which starts with `entry` (whole
/// instructions, none relative to rip, at least 14 bytes), to `hook`.
/// Publishes the trampoline before any thread can enter the hook.
pub(crate) fn patch(at: u64, entry: &[u8], hook: u64, original: &AtomicU64) -> bool {
    // SAFETY: the title's mapped code.
    if unsafe { std::slice::from_raw_parts(at as *const u8, entry.len()) } != entry {
        log::line(&format!("pin: entry bytes at {at:#x} differ"));
        return false;
    }
    // Trampoline: the moved instructions, then `jmp [rip]` back after them.
    // SAFETY: a fresh page of our own.
    let tramp = unsafe { VirtualAlloc(std::ptr::null(), 0x1000, MEM_RESERVE | MEM_COMMIT, PAGE_EXECUTE_READWRITE) };
    if tramp.is_null() {
        return false;
    }
    let mut code = entry.to_vec();
    code.extend_from_slice(&[0xff, 0x25, 0, 0, 0, 0]);
    code.extend_from_slice(&(at + entry.len() as u64).to_le_bytes());
    // SAFETY: our fresh page.
    unsafe {
        std::ptr::copy_nonoverlapping(code.as_ptr(), tramp as *mut u8, code.len());
        let mut old = 0;
        if VirtualProtect(tramp, 0x1000, PAGE_EXECUTE_READ, &mut old) == 0
            || FlushInstructionCache(GetCurrentProcess(), tramp, code.len()) == 0
        {
            VirtualFree(tramp, 0, MEM_RELEASE);
            return false;
        }
    }
    // The patch: `jmp [rip]; dq hook`, then nops to the end of the moved bytes.
    let mut code = vec![0xff, 0x25, 0, 0, 0, 0];
    code.extend_from_slice(&hook.to_le_bytes());
    code.resize(entry.len(), 0x90);

    for _attempt in 0..20 {
        let held = suspend_others();
        let clear = held.iter().all(|&(h, _)| {
            #[repr(C, align(16))]
            struct Aligned(CONTEXT);
            // SAFETY: a suspended thread's context into an aligned buffer.
            let mut c: Aligned = unsafe { std::mem::zeroed() };
            c.0.ContextFlags = CONTEXT_CONTROL_AMD64;
            (unsafe { GetThreadContext(h, &mut c.0) }) != 0 && !(at..at + entry.len() as u64).contains(&c.0.Rip)
        });
        let mut done = false;
        if clear {
            // SAFETY: every other thread is held and none is in these bytes.
            unsafe {
                let mut old = 0;
                if VirtualProtect(at as *const _, entry.len(), PAGE_EXECUTE_READWRITE, &mut old) != 0 {
                    original.store(tramp as u64, Ordering::Release);
                    std::ptr::copy_nonoverlapping(code.as_ptr(), at as *mut u8, code.len());
                    VirtualProtect(at as *const _, entry.len(), old, &mut old);
                    FlushInstructionCache(GetCurrentProcess(), at as *const _, entry.len());
                    done = true;
                }
            }
        }
        for (h, _) in held {
            // SAFETY: handles we opened and suspended.
            unsafe {
                ResumeThread(h);
                CloseHandle(h);
            }
        }
        if done {
            return true;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    // SAFETY: no patch was installed and no hook can reach the trampoline.
    unsafe { VirtualFree(tramp, 0, MEM_RELEASE) };
    log::line(&format!("pin: a thread kept running at {at:#x}: not hooked"));
    false
}

/// Suspends every other thread of the process; their handles and ids.
fn suspend_others() -> Vec<(windows_sys::Win32::Foundation::HANDLE, u32)> {
    // Room up front: nothing may allocate while the others are held (one may hold the heap lock).
    let mut out = Vec::with_capacity(4096);
    // SAFETY: Toolhelp enumeration; threads are suspended, never killed.
    unsafe {
        let snap = CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0);
        let mut e: THREADENTRY32 = std::mem::zeroed();
        e.dwSize = size_of::<THREADENTRY32>() as u32;
        let (me, this) = (GetCurrentProcessId(), GetCurrentThreadId());
        let mut ok = Thread32First(snap, &mut e);
        while ok != 0 {
            if e.th32OwnerProcessID == me && e.th32ThreadID != this {
                let h = OpenThread(THREAD_SUSPEND_RESUME | THREAD_GET_CONTEXT, 0, e.th32ThreadID);
                if !h.is_null() && out.len() < out.capacity() {
                    if SuspendThread(h) != u32::MAX {
                        out.push((h, e.th32ThreadID));
                    } else {
                        CloseHandle(h);
                    }
                }
            }
            ok = Thread32Next(snap, &mut e);
        }
        CloseHandle(snap);
    }
    out
}
