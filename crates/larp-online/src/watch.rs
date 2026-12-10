//! A hardware write watchpoint, for finding the code that writes a value
//! (development only). Debug register 0 is set on every thread of the
//! process; a vectored exception handler records where each write came
//! from (the instruction and the return addresses on the stack, as RVAs in
//! the title) and the hits are logged. It disarms itself after
//! [`MAX_HITS`] distinct writers.

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use windows_sys::Win32::Foundation::{CloseHandle, EXCEPTION_SINGLE_STEP};
use windows_sys::Win32::System::Diagnostics::Debug::{
    AddVectoredExceptionHandler, CONTEXT, CONTEXT_DEBUG_REGISTERS_AMD64, EXCEPTION_POINTERS, GetThreadContext,
    SetThreadContext,
};
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, TH32CS_SNAPTHREAD, THREADENTRY32, Thread32First, Thread32Next,
};
use windows_sys::Win32::System::Threading::{
    GetCurrentProcessId, GetCurrentThreadId, GetCurrentThreadStackLimits, OpenThread, ResumeThread, SuspendThread, THREAD_GET_CONTEXT,
    THREAD_SET_CONTEXT, THREAD_SUSPEND_RESUME,
};

use crate::log;

pub const MAX_HITS: usize = 16;

static BASE: AtomicU64 = AtomicU64::new(0);
static TEXT_LO: AtomicU64 = AtomicU64::new(0);
static TEXT_HI: AtomicU64 = AtomicU64::new(0);
static ARMED: AtomicBool = AtomicBool::new(false);
static HANDLER: AtomicBool = AtomicBool::new(false);

pub struct Hit {
    pub rip: u64,
    pub thread: u32,
    pub stack: Vec<u64>,
    /// rcx, rdx, r8, r9 at the hit (the arguments, for an execute watch).
    pub args: [u64; 4],
    /// The fifth to eighth arguments ([rsp+0x28..+0x48] on entry), for an execute watch.
    pub more: [u64; 4],
}

/// Break on writes to 8 bytes, or on executing an instruction.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Write,
    Execute,
}

static EXECUTE: AtomicBool = AtomicBool::new(false);

static HITS: Mutex<Vec<Hit>> = Mutex::new(Vec::new());

/// The title's `.text` bounds, from its headers.
pub fn set_title(base: u64) {
    // SAFETY: a mapped image's headers.
    let h = unsafe { std::slice::from_raw_parts(base as *const u8, 0x1000) };
    let pe = u32::from_le_bytes(h[0x3c..0x40].try_into().unwrap()) as usize;
    let nsec = u16::from_le_bytes(h[pe + 6..pe + 8].try_into().unwrap()) as usize;
    let opt = u16::from_le_bytes(h[pe + 20..pe + 22].try_into().unwrap()) as usize;
    for i in 0..nsec {
        let s = &h[pe + 24 + opt + i * 40..][..40];
        if &s[..5] == b".text" {
            let size = u32::from_le_bytes(s[8..12].try_into().unwrap()) as u64;
            let rva = u32::from_le_bytes(s[12..16].try_into().unwrap()) as u64;
            TEXT_LO.store(base + rva, Ordering::SeqCst);
            TEXT_HI.store(base + rva + size, Ordering::SeqCst);
        }
    }
    BASE.store(base, Ordering::SeqCst);
}

fn in_text(v: u64) -> bool {
    (TEXT_LO.load(Ordering::Relaxed)..TEXT_HI.load(Ordering::Relaxed)).contains(&v)
}

/// A return address: the bytes before it are a call.
fn after_call(ret: u64) -> bool {
    if !in_text(ret - 7) {
        return false;
    }
    // SAFETY: inside the title's mapped code.
    let b = unsafe { std::slice::from_raw_parts((ret - 7) as *const u8, 7) };
    b[2] == 0xe8 || (b[5] == 0xff && b[6] & 0x38 == 0x10) || (b[4] == 0xff && b[5] & 0x38 == 0x10) || (b[1] == 0xff && b[2] & 0x38 == 0x10)
}

unsafe extern "system" fn handler(info: *mut EXCEPTION_POINTERS) -> i32 {
    // SAFETY: the system passes valid pointers.
    let (record, ctx) = unsafe { (&*(*info).ExceptionRecord, &mut *(*info).ContextRecord) };
    if record.ExceptionCode != EXCEPTION_SINGLE_STEP || ctx.Dr6 & 1 == 0 {
        return 0; // EXCEPTION_CONTINUE_SEARCH
    }
    ctx.Dr6 = 0;
    // An execute breakpoint fires before the instruction: resume past it.
    if EXECUTE.load(Ordering::Relaxed) {
        ctx.EFlags |= 0x10000;
    }
    if !ARMED.load(Ordering::Relaxed) {
        ctx.Dr7 &= !1;
        return -1;
    }
    if let Ok(mut hits) = HITS.try_lock()
        && hits.len() < MAX_HITS
        // Writes: one hit per writer. Executes: one per distinct caller.
        && !hits.iter().any(|h| if EXECUTE.load(Ordering::Relaxed) {
            // SAFETY: the return address is at the top of the stack on entry.
            h.stack.first() == Some(&unsafe { (ctx.Rsp as *const u64).read() })
        } else {
            h.rip == ctx.Rip
        })
    {
        let mut stack = Vec::new();
        let (mut low, mut high) = (0usize, 0usize);
        // SAFETY: two out-pointers to locals.
        unsafe { GetCurrentThreadStackLimits(&mut low, &mut high) };
        let end = (ctx.Rsp + 0x4000).min(high as u64);
        let mut at = ctx.Rsp;
        // Scan up to 16 KiB of stack, never past its top, for return addresses.
        while at + 8 <= end && stack.len() < 24 {
            // SAFETY: between this thread's rsp and its stack's top: committed.
            let v = unsafe { (at as *const u64).read_volatile() };
            if in_text(v) && after_call(v) {
                stack.push(v);
            }
            at += 8;
        }
        let mut more = [0u64; 4];
        if EXECUTE.load(Ordering::Relaxed) && ctx.Rsp + 0x48 <= high as u64 {
            for (i, m) in more.iter_mut().enumerate() {
                // SAFETY: below this thread's stack top, checked above.
                *m = unsafe { ((ctx.Rsp + 0x28 + 8 * i as u64) as *const u64).read_volatile() };
            }
        }
        hits.push(Hit { rip: ctx.Rip, thread: unsafe { GetCurrentThreadId() }, stack, args: [ctx.Rcx, ctx.Rdx, ctx.R8, ctx.R9], more });
    }
    -1 // EXCEPTION_CONTINUE_EXECUTION
}

/// Sets (or clears, with `addr` None) debug register 0 on every other thread.
fn set_all(addr: Option<u64>, kind: Kind) -> usize {
    let mut set = 0;
    // SAFETY: Toolhelp enumeration; each thread is suspended while its
    // debug registers change, and resumed.
    unsafe {
        let snap = CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0);
        let mut e: THREADENTRY32 = std::mem::zeroed();
        e.dwSize = size_of::<THREADENTRY32>() as u32;
        let (me, this) = (GetCurrentProcessId(), GetCurrentThreadId());
        let mut ok = Thread32First(snap, &mut e);
        while ok != 0 {
            if e.th32OwnerProcessID == me && e.th32ThreadID != this {
                let h = OpenThread(THREAD_GET_CONTEXT | THREAD_SET_CONTEXT | THREAD_SUSPEND_RESUME, 0, e.th32ThreadID);
                if !h.is_null() {
                    if SuspendThread(h) != u32::MAX {
                        #[repr(C, align(16))]
                        struct Aligned(CONTEXT);
                        let mut c: Aligned = std::mem::zeroed();
                        c.0.ContextFlags = CONTEXT_DEBUG_REGISTERS_AMD64;
                        if GetThreadContext(h, &mut c.0) != 0 {
                            match addr {
                                Some(a) => {
                                    c.0.Dr0 = a;
                                    // L0 on; write: RW0 = 01, LEN0 = 10 (8 bytes); execute: RW0 = LEN0 = 00.
                                    let bits = match kind {
                                        Kind::Write => (0b01 << 16) | (0b10 << 18),
                                        Kind::Execute => 0,
                                    };
                                    c.0.Dr7 = (c.0.Dr7 & !0x000f_0003) | 1 | bits;
                                }
                                None => c.0.Dr7 &= !0x000f_0003,
                            }
                            c.0.Dr6 = 0;
                            if SetThreadContext(h, &c.0) != 0 {
                                set += 1;
                            }
                        }
                        ResumeThread(h);
                    }
                    CloseHandle(h);
                }
            }
            ok = Thread32Next(snap, &mut e);
        }
        CloseHandle(snap);
    }
    set
}

/// Watches `addr` (writes to its 8 bytes, or executing it) for up to `seconds`, then logs.
pub fn run(addr: u64, seconds: u64, kind: Kind) {
    EXECUTE.store(kind == Kind::Execute, Ordering::SeqCst);
    let addr = if kind == Kind::Write { addr & !7 } else { addr };
    // Added again at each watch, first in line: a handler added since (larp's)
    // could otherwise take the single-step exceptions before ours.
    let _ = HANDLER.swap(true, Ordering::SeqCst);
    // SAFETY: `handler` matches PVECTORED_EXCEPTION_HANDLER and lives forever.
    let cookie = unsafe { AddVectoredExceptionHandler(1, Some(handler)) };
    HITS.lock().unwrap().clear();
    ARMED.store(true, Ordering::SeqCst);
    let n = set_all(Some(addr), kind);
    log::line(&format!("watch: armed ({kind:?}) on {addr:#x} in {n} threads for {seconds} s"));
    let until = std::time::Instant::now() + std::time::Duration::from_secs(seconds);
    // Armed again every 50 ms, in case something resets a thread's debug registers.
    while std::time::Instant::now() < until && HITS.lock().unwrap().len() < MAX_HITS {
        std::thread::sleep(std::time::Duration::from_millis(50));
        set_all(Some(addr), kind);
    }
    ARMED.store(false, Ordering::SeqCst);
    set_all(None, kind);
    if !cookie.is_null() {
        // SAFETY: the handler this watch added.
        unsafe { windows_sys::Win32::System::Diagnostics::Debug::RemoveVectoredExceptionHandler(cookie) };
    }
    let base = BASE.load(Ordering::SeqCst);
    let rva = |v: u64| if in_text(v) { format!("t+{:#x}", v - base) } else { format!("{v:#x}") };
    let hits = std::mem::take(&mut *HITS.lock().unwrap());
    log::line(&format!("watch: disarmed, {} distinct writers", hits.len()));
    for h in &hits {
        let stack: Vec<String> = h.stack.iter().map(|&v| rva(v)).collect();
        let [a, b, c, d] = h.args;
        let [e, f, g, i] = h.more;
        log::line(&format!(
            "watch: hit at {} (thread {}) rcx {a:#x} rdx {b:#x} r8 {c:#x} r9 {d:#x} stack {e:#x} {f:#x} {g:#x} {i:#x} <- {}",
            rva(h.rip), h.thread, stack.join(" ")
        ));
    }
}
