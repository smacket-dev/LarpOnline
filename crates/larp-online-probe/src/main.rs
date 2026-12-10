//! `larp-online-probe`: finds where a running larp keeps the player's
//! position, by narrowing down candidates between moves (a development
//! tool for M1; it only reads the game's memory).
//!
//! ```text
//! larp-online-probe snap            every plausible 16-byte-aligned (x, y, z) in writable memory
//! larp-online-probe moved [min max] keep those that moved min..max m horizontally (default 1..60)
//! larp-online-probe still [eps]     keep those that moved less than eps m (default 0.05)
//! larp-online-probe show [n]        print up to n candidates (default 20)
//! larp-online-probe watch ADDR      print one address twice a second for 10 s
//! larp-online-probe near X Y [r]    keep those within r m (default 5) of (X, Y) horizontally
//! larp-online-probe dump ADDR [n]   print n qwords (default 32) from ADDR, as pointers and floats
//! larp-online-probe owners          for each candidate, the nearest vtable pointer above it (object start)
//! larp-online-probe chain ADDR      title globals reaching ADDR through one or two pointers (offsets < 0x400 / 0x200)
//! larp-online-probe resolve FILE VT follow each chain in FILE (as `chain` prints them); report those ending at vtable rva VT
//! larp-online-probe stacks [n]      per thread (name, rip): return addresses into title code, n deepest (default 24)
//! larp-online-probe codeptrs [min]  runs of >= min (default 64) consecutive pointers into title .text, outside the image
//! larp-online-probe rotptrs [min]   runs of >= min (default 16) qwords that are .text pointers rotated by a step-by-one amount
//! larp-online-probe hot N           N stack samples of title-main, frames as function rvas (from .pdata), one line per sample
//! larp-online-probe hashptrs        heap qwords pointing into .text next to a hash-like qword, grouped per 64 KiB
//! larp-online-probe poke ADDR X Y Z  write three f32 at ADDR (a one-shot test write), then print it for 3 s
//! larp-online-probe refs ADDR [span] every qword in writable memory pointing into ADDR..ADDR+span (default 8)
//! ```
//!
//! Candidates are kept in `%TEMP%\larp-online-probe.bin` between steps.

use std::io::{Read, Write};
use std::path::PathBuf;
use std::time::Duration;

use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE};
use windows_sys::Win32::System::Diagnostics::Debug::ReadProcessMemory;
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, MODULEENTRY32W, Module32FirstW, Module32NextW, PROCESSENTRY32W, Process32FirstW,
    Process32NextW, TH32CS_SNAPMODULE, TH32CS_SNAPPROCESS,
};
use windows_sys::Win32::System::Memory::{
    MEM_COMMIT, MEMORY_BASIC_INFORMATION, PAGE_GUARD, PAGE_READWRITE, PAGE_WRITECOPY, VirtualQueryEx,
};
use windows_sys::Win32::System::Threading::{OpenProcess, PROCESS_QUERY_INFORMATION, PROCESS_VM_READ};

#[derive(Clone, Copy)]
struct Cand {
    addr: u64,
    v: [f32; 3],
}

/// A position the map could hold: finite, inside generous bounds, and not
/// a small vector (normals, directions, scales).
fn plausible(v: [f32; 3]) -> bool {
    let [x, y, z] = v;
    v.iter().all(|f| f.is_finite() && (*f == 0.0 || f.abs() > 1e-3))
        && x.abs() <= 16000.0
        && y.abs() <= 16000.0
        && (-200.0..=3000.0).contains(&z)
        && (x.abs() > 5.0 || y.abs() > 5.0)
        && x.fract() != 0.0
        && y.fract() != 0.0
}

fn horizontal(a: [f32; 3], b: [f32; 3]) -> f32 {
    ((a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2)).sqrt()
}

fn find_larp() -> Option<u32> {
    // SAFETY: plain Toolhelp enumeration.
    unsafe {
        let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if snap == INVALID_HANDLE_VALUE {
            return None;
        }
        let mut e: PROCESSENTRY32W = std::mem::zeroed();
        e.dwSize = size_of::<PROCESSENTRY32W>() as u32;
        let mut found = None;
        let mut ok = Process32FirstW(snap, &mut e);
        while ok != 0 {
            let len = e.szExeFile.iter().position(|&c| c == 0).unwrap_or(0);
            if String::from_utf16_lossy(&e.szExeFile[..len]).eq_ignore_ascii_case("larp.exe") {
                found = Some(e.th32ProcessID);
                break;
            }
            ok = Process32NextW(snap, &mut e);
        }
        CloseHandle(snap);
        found
    }
}

struct Process(HANDLE, u32);
impl Drop for Process {
    fn drop(&mut self) {
        // SAFETY: our handle.
        unsafe { CloseHandle(self.0) };
    }
}

impl Process {
    fn open() -> Process {
        let pid = find_larp().expect("larp.exe is not running");
        // SAFETY: read-only access rights.
        let h = unsafe { OpenProcess(PROCESS_QUERY_INFORMATION | PROCESS_VM_READ, 0, pid) };
        assert!(!h.is_null(), "OpenProcess failed: {}", std::io::Error::last_os_error());
        Process(h, pid)
    }

    /// The title image (`larp-image-*.dll`): base and its sections as
    /// (name, start, end) in absolute addresses.
    fn title(&self) -> (u64, Vec<(String, u64, u64)>) {
        let mut base = None;
        // SAFETY: plain Toolhelp enumeration.
        unsafe {
            let snap = CreateToolhelp32Snapshot(TH32CS_SNAPMODULE, self.1);
            assert!(snap != INVALID_HANDLE_VALUE, "module snapshot failed");
            let mut e: MODULEENTRY32W = std::mem::zeroed();
            e.dwSize = size_of::<MODULEENTRY32W>() as u32;
            let mut ok = Module32FirstW(snap, &mut e);
            while ok != 0 {
                let len = e.szModule.iter().position(|&c| c == 0).unwrap_or(0);
                if String::from_utf16_lossy(&e.szModule[..len]).starts_with("larp-image-") {
                    base = Some(e.modBaseAddr as u64);
                    break;
                }
                ok = Module32NextW(snap, &mut e);
            }
            CloseHandle(snap);
        }
        let base = base.expect("title module not loaded");
        let mut h = vec![0u8; 0x1000];
        assert!(self.read(base, &mut h));
        let pe = u32::from_le_bytes(h[0x3c..0x40].try_into().unwrap()) as usize;
        let nsec = u16::from_le_bytes(h[pe + 6..pe + 8].try_into().unwrap()) as usize;
        let opt = u16::from_le_bytes(h[pe + 20..pe + 22].try_into().unwrap()) as usize;
        let first = pe + 24 + opt;
        let secs = (0..nsec)
            .map(|i| {
                let s = &h[first + i * 40..first + i * 40 + 40];
                let name = String::from_utf8_lossy(&s[..8]).trim_end_matches('\0').to_owned();
                let size = u32::from_le_bytes(s[8..12].try_into().unwrap()) as u64;
                let rva = u32::from_le_bytes(s[12..16].try_into().unwrap()) as u64;
                (name, base + rva, base + rva + size)
            })
            .collect();
        (base, secs)
    }

    /// Committed, writable, non-guard regions.
    fn regions(&self) -> Vec<(u64, usize)> {
        let mut out = Vec::new();
        let mut at = 0usize;
        loop {
            // SAFETY: plain query into a local.
            let mut mbi: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
            let n = unsafe { VirtualQueryEx(self.0, at as *const _, &mut mbi, size_of::<MEMORY_BASIC_INFORMATION>()) };
            if n == 0 {
                break;
            }
            let writable = mbi.Protect & (PAGE_READWRITE | PAGE_WRITECOPY) != 0 && mbi.Protect & PAGE_GUARD == 0;
            if mbi.State == MEM_COMMIT && writable {
                out.push((mbi.BaseAddress as u64, mbi.RegionSize));
            }
            at = mbi.BaseAddress as usize + mbi.RegionSize;
        }
        out
    }

    fn read(&self, addr: u64, buf: &mut [u8]) -> bool {
        let mut got = 0usize;
        // SAFETY: the buffer's length is passed.
        let ok = unsafe { ReadProcessMemory(self.0, addr as *const _, buf.as_mut_ptr().cast(), buf.len(), &mut got) };
        ok != 0 && got == buf.len()
    }
}

fn vec3(b: &[u8]) -> [f32; 3] {
    [0, 4, 8].map(|o| f32::from_le_bytes(b[o..o + 4].try_into().unwrap()))
}

fn state_path() -> PathBuf {
    std::env::temp_dir().join("larp-online-probe.bin")
}

fn save(c: &[Cand]) {
    let mut f = std::io::BufWriter::new(std::fs::File::create(state_path()).unwrap());
    for c in c {
        f.write_all(&c.addr.to_le_bytes()).unwrap();
        for v in c.v {
            f.write_all(&v.to_le_bytes()).unwrap();
        }
    }
}

fn load() -> Vec<Cand> {
    let mut bytes = Vec::new();
    std::fs::File::open(state_path()).expect("no snapshot: run `snap` first").read_to_end(&mut bytes).unwrap();
    bytes
        .as_chunks::<20>().0.iter()
        .map(|c| Cand { addr: u64::from_le_bytes(c[..8].try_into().unwrap()), v: vec3(&c[8..]) })
        .collect()
}

const CHUNK: usize = 1 << 20;

fn snap(p: &Process) -> Vec<Cand> {
    let regions = p.regions();
    let total: usize = regions.iter().map(|r| r.1).sum();
    eprintln!("{} writable regions, {:.1} GiB", regions.len(), total as f64 / (1u64 << 30) as f64);
    let mut out = Vec::new();
    let mut buf = vec![0u8; CHUNK];
    for (base, size) in regions {
        let mut off = 0;
        while off < size {
            let len = CHUNK.min(size - off);
            if p.read(base + off as u64, &mut buf[..len]) {
                for i in (0..len.saturating_sub(11)).step_by(16) {
                    let v = vec3(&buf[i..i + 12]);
                    if plausible(v) {
                        out.push(Cand { addr: base + (off + i) as u64, v });
                    }
                }
            }
            off += len;
        }
    }
    out
}

/// Re-reads every candidate (in address order, in bulk) and keeps those
/// `keep(old, new)` accepts, with their new values.
fn refine(p: &Process, cands: Vec<Cand>, keep: impl Fn([f32; 3], [f32; 3]) -> bool) -> Vec<Cand> {
    let mut out = Vec::new();
    let mut buf = vec![0u8; CHUNK];
    let mut i = 0;
    while i < cands.len() {
        let start = cands[i].addr;
        let mut j = i;
        while j < cands.len() && cands[j].addr + 12 <= start + CHUNK as u64 {
            j += 1;
        }
        let len = (cands[j - 1].addr + 12 - start) as usize;
        if p.read(start, &mut buf[..len]) {
            for c in &cands[i..j] {
                let o = (c.addr - start) as usize;
                let v = vec3(&buf[o..o + 12]);
                if plausible(v) && keep(c.v, v) {
                    out.push(Cand { addr: c.addr, v });
                }
            }
        } else {
            // A region freed or moved since: read one by one.
            for c in &cands[i..j] {
                let mut b = [0u8; 12];
                if p.read(c.addr, &mut b) {
                    let v = vec3(&b);
                    if plausible(v) && keep(c.v, v) {
                        out.push(Cand { addr: c.addr, v });
                    }
                }
            }
        }
        i = j;
    }
    out
}

/// The process's threads, with their names (`SetThreadDescription`).
fn threads(pid: u32) -> Vec<(u32, String)> {
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{TH32CS_SNAPTHREAD, THREADENTRY32, Thread32First, Thread32Next};
    use windows_sys::Win32::System::Threading::{GetThreadDescription, OpenThread, THREAD_QUERY_LIMITED_INFORMATION};
    let mut out = Vec::new();
    // SAFETY: plain Toolhelp enumeration and name query.
    unsafe {
        let snap = CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0);
        let mut e: THREADENTRY32 = std::mem::zeroed();
        e.dwSize = size_of::<THREADENTRY32>() as u32;
        let mut ok = Thread32First(snap, &mut e);
        while ok != 0 {
            if e.th32OwnerProcessID == pid {
                let mut name = String::new();
                let h = OpenThread(THREAD_QUERY_LIMITED_INFORMATION, 0, e.th32ThreadID);
                if !h.is_null() {
                    let mut w = std::ptr::null_mut();
                    if GetThreadDescription(h, &mut w) >= 0 && !w.is_null() {
                        let len = (0..).take_while(|&i| *w.add(i) != 0).count();
                        name = String::from_utf16_lossy(std::slice::from_raw_parts(w, len));
                        windows_sys::Win32::Foundation::LocalFree(w.cast());
                    }
                    CloseHandle(h);
                }
                out.push((e.th32ThreadID, name));
            }
            ok = Thread32Next(snap, &mut e);
        }
        CloseHandle(snap);
    }
    out
}

/// A thread's rip and rsp, read while it is suspended for a moment.
fn thread_context(tid: u32) -> Option<(u64, u64)> {
    use windows_sys::Win32::System::Diagnostics::Debug::{CONTEXT, CONTEXT_CONTROL_AMD64, GetThreadContext};
    use windows_sys::Win32::System::Threading::{
        OpenThread, ResumeThread, SuspendThread, THREAD_GET_CONTEXT, THREAD_SUSPEND_RESUME,
    };
    // SAFETY: the thread is resumed on every path after suspension.
    unsafe {
        let h = OpenThread(THREAD_GET_CONTEXT | THREAD_SUSPEND_RESUME, 0, tid);
        if h.is_null() {
            eprintln!("  OpenThread({tid}): {}", std::io::Error::last_os_error());
            return None;
        }
        // GetThreadContext needs a 16-byte-aligned CONTEXT.
        #[repr(C, align(16))]
        struct Aligned(CONTEXT);
        let mut ctx: Aligned = std::mem::zeroed();
        let ctx = &mut ctx.0;
        ctx.ContextFlags = CONTEXT_CONTROL_AMD64;
        let got = if SuspendThread(h) != u32::MAX {
            let ok = GetThreadContext(h, ctx) != 0;
            if !ok {
                eprintln!("  GetThreadContext({tid}): {}", std::io::Error::last_os_error());
            }
            ResumeThread(h);
            ok
        } else {
            false
        };
        CloseHandle(h);
        got.then_some((ctx.Rip, ctx.Rsp))
    }
}

fn hex(s: &str) -> u64 {
    u64::from_str_radix(s.trim_start_matches("0x"), 16).expect("hex ADDR")
}

fn show(c: &[Cand], n: usize) {
    for c in c.iter().take(n) {
        println!("  {:#014x}  {:>10.3} {:>10.3} {:>9.3}", c.addr, c.v[0], c.v[1], c.v[2]);
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let num = |i: usize, d: f32| args.get(i).and_then(|s| s.parse().ok()).unwrap_or(d);
    match args.first().map(String::as_str) {
        Some("snap") => {
            let p = Process::open();
            let c = snap(&p);
            println!("{} candidates", c.len());
            save(&c);
        }
        Some("moved") => {
            let (min, max) = (num(1, 1.0), num(2, 60.0));
            let p = Process::open();
            let before = load();
            let c = refine(&p, load(), |a, b| (min..=max).contains(&horizontal(a, b)) && (a[2] - b[2]).abs() < 10.0);
            println!("{} -> {} candidates (moved {min}..{max} m)", before.len(), c.len());
            show(&c, 10);
            save(&c);
        }
        Some("still") => {
            let eps = num(1, 0.05);
            let p = Process::open();
            let before = load();
            let c = refine(&p, load(), |a, b| horizontal(a, b) < eps && (a[2] - b[2]).abs() < eps);
            println!("{} -> {} candidates (still within {eps} m)", before.len(), c.len());
            show(&c, 10);
            save(&c);
        }
        Some("show") => {
            let c = load();
            println!("{} candidates", c.len());
            show(&c, num(1, 20.0) as usize);
        }
        Some("fscan") | Some("fkeep") => {
            // Float hunt: `fscan LO HI` keeps every 4-byte-aligned f32 in LO..=HI in writable
            // memory; `fkeep LO HI` keeps those of the kept that are still in LO..=HI.
            let (lo, hi) = (num(1, f32::NAN), num(2, f32::NAN));
            assert!(lo.is_finite() && hi.is_finite(), "fscan|fkeep LO HI");
            let file = std::env::temp_dir().join("larp-online-probe-f.bin");
            let p = Process::open();
            let t0 = std::time::Instant::now();
            let ok = |b: &[u8]| {
                let v = f32::from_le_bytes(b.try_into().unwrap());
                v >= lo && v <= hi
            };
            let mut out: Vec<u64> = Vec::new();
            if args[0] == "fscan" {
                let mut buf = vec![0u8; CHUNK];
                for (rb, size) in p.regions() {
                    let mut off = 0;
                    while off < size {
                        let len = CHUNK.min(size - off);
                        if p.read(rb + off as u64, &mut buf[..len]) {
                            for (i, q) in buf[..len].as_chunks::<4>().0.iter().enumerate() {
                                if ok(q) {
                                    out.push(rb + off as u64 + i as u64 * 4);
                                }
                            }
                        }
                        off += len;
                    }
                }
            } else {
                let bytes = std::fs::read(&file).expect("run fscan first");
                let kept: Vec<u64> = bytes.as_chunks::<8>().0.iter().map(|b| u64::from_le_bytes(*b)).collect();
                let before = kept.len();
                // Read in 4 KiB pages: candidates are sorted.
                let mut page = u64::MAX;
                let mut buf = [0u8; 4096];
                let mut good = false;
                for a in kept {
                    if a & !0xfff != page {
                        page = a & !0xfff;
                        good = p.read(page, &mut buf);
                    }
                    let o = (a & 0xfff) as usize;
                    if good && o + 4 <= 4096 && ok(&buf[o..o + 4]) {
                        out.push(a);
                    }
                }
                print!("{before} -> ");
            }
            println!("{} candidates ({:.1} s)", out.len(), t0.elapsed().as_secs_f64());
            let bytes: Vec<u8> = out.iter().flat_map(|a| a.to_le_bytes()).collect();
            std::fs::write(&file, bytes).expect("write candidates");
            if out.len() <= 40 {
                for a in &out {
                    let mut b = [0u8; 4];
                    p.read(*a, &mut b);
                    println!("  {a:#x}  {:.3}", f32::from_le_bytes(b));
                }
            }
        }
        Some("nsnap") => {
            // `nsnap ADDR NAME`: every f32 in the first 2 KiB of the objects within two pointer
            // hops of ADDR (heap pointers only), saved as NAME for `ndiff`.
            let root = hex(args.get(1).expect("ADDR"));
            let name = args.get(2).expect("NAME");
            let p = Process::open();
            let heap = |v: u64| (0x1_0000_0000..0x30_0000_0000).contains(&v) && v & 7 == 0;
            let mut seen = std::collections::BTreeMap::<u64, Vec<u8>>::new();
            let mut frontier = vec![root];
            for _depth in 0..5 {
                let mut next = Vec::new();
                for obj in frontier {
                    if seen.contains_key(&obj) || seen.len() > 200_000 {
                        continue;
                    }
                    let mut b = vec![0u8; 2048];
                    if !p.read(obj, &mut b) {
                        b.truncate(256);
                        if !p.read(obj, &mut b) {
                            continue;
                        }
                    }
                    for q in b.as_chunks::<8>().0 {
                        let v = u64::from_le_bytes(*q);
                        if heap(v) {
                            next.push(v);
                        }
                    }
                    seen.insert(obj, b);
                }
                frontier = next;
            }
            let mut out = Vec::new();
            for (a, b) in &seen {
                out.extend_from_slice(&a.to_le_bytes());
                out.extend_from_slice(&(b.len() as u32).to_le_bytes());
                out.extend_from_slice(b);
            }
            std::fs::write(std::env::temp_dir().join(format!("larp-online-n-{name}.bin")), out).unwrap();
            println!("{} objects", seen.len());
        }
        Some("psnap") => {
            // `psnap ENTITY NAME [DEPTH]`: like nsnap, but each object is keyed by its pointer
            // path from ENTITY (breadth first, lowest offsets first), so different entities can
            // be compared field by field with `pdiff`.
            let root = hex(args.get(1).expect("ENTITY"));
            let name = args.get(2).expect("NAME");
            let depth = num(3, 4.0) as usize;
            let every = args.get(4).is_some_and(|a| a == "all");
            let p = Process::open();
            let heap = |v: u64| (0x1_0000_0000..0x30_0000_0000).contains(&v) && v & 7 == 0;
            let mut seen = std::collections::HashSet::<u64>::new();
            let mut out = std::collections::BTreeMap::<String, Vec<u8>>::new();
            let mut frontier = vec![(root, String::new())];
            for _ in 0..depth {
                let mut next = Vec::new();
                for (obj, path) in frontier {
                    // `all`: every path, not just the first one to reach an object, so the
                    // same path means the same thing from every entity.
                    if out.len() > 200_000 || (!every && !seen.insert(obj)) || out.contains_key(&path) {
                        continue;
                    }
                    let mut b = vec![0u8; 1024];
                    if !p.read(obj, &mut b) {
                        b.truncate(256);
                        if !p.read(obj, &mut b) {
                            continue;
                        }
                    }
                    for (i, q) in b.as_chunks::<8>().0.iter().enumerate() {
                        let v = u64::from_le_bytes(*q);
                        if heap(v) {
                            next.push((v, format!("{path}>{:x}", i * 8)));
                        }
                    }
                    out.insert(path, b);
                }
                frontier = next;
            }
            let mut f = Vec::new();
            for (k, b) in &out {
                f.extend_from_slice(&(k.len() as u32).to_le_bytes());
                f.extend_from_slice(k.as_bytes());
                f.extend_from_slice(&(b.len() as u32).to_le_bytes());
                f.extend_from_slice(b);
            }
            std::fs::write(std::env::temp_dir().join(format!("larp-online-p-{name}.bin")), f).unwrap();
            println!("{} objects", out.len());
        }
        Some("pdiff") => {
            // `pdiff 0:A 1:B ...`: fields (f32) by path, near 0 in every `0:` snapshot and in
            // LO..HI (env, default 0.3..4) in every `1:` one.
            let lo: f32 = std::env::var("LO").ok().and_then(|v| v.parse().ok()).unwrap_or(0.3);
            let hi: f32 = std::env::var("HI").ok().and_then(|v| v.parse().ok()).unwrap_or(4.0);
            let load = |n: &str| {
                let b = std::fs::read(std::env::temp_dir().join(format!("larp-online-p-{n}.bin"))).unwrap();
                let mut m = std::collections::HashMap::<String, Vec<u8>>::new();
                let mut i = 0;
                while i + 4 <= b.len() {
                    let kl = u32::from_le_bytes(b[i..i + 4].try_into().unwrap()) as usize;
                    let k = String::from_utf8_lossy(&b[i + 4..i + 4 + kl]).into_owned();
                    i += 4 + kl;
                    let n = u32::from_le_bytes(b[i..i + 4].try_into().unwrap()) as usize;
                    m.insert(k, b[i + 4..i + 4 + n].to_vec());
                    i += 4 + n;
                }
                m
            };
            let snaps: Vec<(bool, std::collections::HashMap<String, Vec<u8>>)> =
                args[1..].iter().map(|a| (a.starts_with("1:"), load(&a[2..]))).collect();
            let mut keys: Vec<&String> = snaps[0].1.keys().collect();
            keys.sort();
            let mut hits = 0;
            for k in keys {
                let len = snaps[0].1[k].len();
                for off in (0..len).step_by(4) {
                    let val = |m: &std::collections::HashMap<String, Vec<u8>>| {
                        m.get(k).filter(|b| off + 4 <= b.len()).map(|b| f32::from_le_bytes(b[off..off + 4].try_into().unwrap()))
                    };
                    let good = snaps
                        .iter()
                        .all(|(moving, m)| val(m).is_some_and(|v| if *moving { (lo..=hi).contains(&v) } else { v.abs() < 0.02 }));
                    if good {
                        let vals: Vec<String> = snaps.iter().map(|(_, m)| format!("{:.3}", val(m).unwrap())).collect();
                        println!("  {k}+{off:x}  {}", vals.join(" "));
                        hits += 1;
                    }
                }
            }
            println!("{hits} fields");
        }
        Some("track") => {
            // `track [SECONDS]`: five times a second, every person's ten components (companion
            // +0xd8 -> the record's pointers at +0x10..+0x58) and the objects they point to, one
            // hop; then the f32 fields that best follow each person's speed, by correlation.
            let secs = num(1, 60.0);
            let p = Process::open();
            let (base, _) = p.title();
            let q = |a: u64| {
                let mut b = [0u8; 8];
                p.read(a, &mut b).then(|| u64::from_le_bytes(b))
            };
            let heap = |v: u64| (0x1_0000_0000..0x30_0000_0000).contains(&v) && v & 7 == 0;
            let player = q(base + 0x74db168).and_then(|r| q(r + 0x38));
            let pos = |e: u64| {
                let mut b = [0u8; 16];
                p.read(e + 0x80, &mut b).then(|| {
                    let f = |i: usize| f32::from_le_bytes(b[i..i + 4].try_into().unwrap());
                    let c = |i: usize| i16::from_le_bytes(b[i..i + 2].try_into().unwrap()) as f32;
                    [f(0) + 32.0 * c(12), f(4) + 32.0 * c(14), f(8)]
                })
            };
            let person = |e: u64| {
                q(e).is_some_and(|v| v == base + 0x651c380)
                    && q(e + 0x48).and_then(|c| q(c + 0x20)).is_some_and(|m| {
                        let mut b = [0u8; 28];
                        p.read(m + 0x30, &mut b) && {
                            let f = |i: usize| f32::from_le_bytes(b[i * 4..][..4].try_into().unwrap());
                            (-1.2..=-0.8).contains(&f(2)) && (0.6..=1.3).contains(&f(6)) && (0.2..=1.6).contains(&(f(4) - f(0)))
                        }
                    })
            };
            // key: (source_tag, hop offset or 0xffff, field offset) -> sums for the correlation
            #[derive(Default, Clone)]
            struct Acc { n: f64, x: f64, y: f64, xx: f64, yy: f64, xy: f64, m_n: f64, s_n: f64, nz_moving: f64, nz_still: f64 }
            let mut acc = std::collections::HashMap::<(u8, u16, u16), Acc>::new();
            let mut last = std::collections::HashMap::<u64, ([f32; 3], std::time::Instant)>::new();
            let (mut rows, mut moving_rows, mut still_rows) = (0u64, 0u64, 0u64);
            let t0 = std::time::Instant::now();
            let pool = q(base + 0x9e40a50).expect("pool");
            let (storage, sc, words, mask) = (q(pool).unwrap(), q(pool + 8).unwrap(), q(pool + 0x28).unwrap(), q(pool + 0x30).unwrap() & 0xffff_ffff);
            let (stride, cap) = (sc & 0xffff_ffff, sc >> 32);
            while t0.elapsed() < Duration::from_secs_f32(secs) {
                let tick = std::time::Instant::now();
                let me = player.and_then(pos).unwrap_or_default();
                let mut wb = vec![0u8; cap as usize * 4];
                p.read(words, &mut wb);
                for i in 0..cap {
                    let w = u32::from_le_bytes(wb[i as usize * 4..][..4].try_into().unwrap()) as u64;
                    let e = storage + i * stride;
                    if w & mask != mask || Some(e) == player || !person(e) {
                        continue;
                    }
                    let Some(at) = pos(e) else { continue };
                    if ((at[0] - me[0]).powi(2) + (at[1] - me[1]).powi(2)).sqrt() > 160.0 {
                        continue;
                    }
                    let now = std::time::Instant::now();
                    let prev = last.insert(e, (at, now));
                    let Some((pa, pt)) = prev else { continue };
                    let dt = now.duration_since(pt).as_secs_f32();
                    if dt < 0.05 { continue; }
                    let speed = ((at[0] - pa[0]).powi(2) + (at[1] - pa[1]).powi(2)).sqrt() / dt;
                    // Only compare clearly still (< 0.05 m/s) vs on-foot walking/jogging (0.6..4.5 m/s).
                    let moving = if speed < 0.05 {
                        false
                    } else if (0.6..=4.5).contains(&speed) {
                        true
                    } else {
                        continue;
                    };
                    let Some(comp_addr) = q(e + 0x48) else { continue };
                    let Some(d) = q(comp_addr + 0xd8) else { continue };
                    rows += 1;
                    if moving { moving_rows += 1; } else { still_rows += 1; }
                    let mut feed = |tag: u8, hop: u16, bytes: &[u8]| {
                        for (k, ff) in bytes.as_chunks::<4>().0.iter().enumerate() {
                            let v = f32::from_le_bytes(*ff) as f64;
                            if !v.is_finite() || v.abs() > 1e4 {
                                continue;
                            }
                            let a = acc.entry((tag, hop, (k * 4) as u16)).or_default();
                            let s = speed as f64;
                            a.n += 1.0; a.x += v; a.y += s; a.xx += v * v; a.yy += s * s; a.xy += v * s;
                            if moving { a.m_n += 1.0; } else { a.s_n += 1.0; }
                            if v.abs() > 0.05 { if moving { a.nz_moving += 1.0 } else { a.nz_still += 1.0 } }
                        }
                    };
                    // Companion (0x100 bytes)
                    let mut cbuf = [0u8; 0x100];
                    if p.read(comp_addr, &mut cbuf) {
                        feed(20, 0xffff, &cbuf);
                    }
                    // [[e+8]+0x20]
                    if let Some(skel) = q(e + 0x8).and_then(|d0| q(d0 + 0x20)).filter(|&v| heap(v)) {
                        let mut sbuf = vec![0u8; 0x300];
                        if p.read(skel, &mut sbuf) {
                            feed(21, 0xffff, &sbuf);
                        }
                    }
                    // Ten components, clipped at next identical vtable (pool slot boundary)
                    for ci in 0..10u8 {
                        let Some(comp) = q(d + 0x10 + ci as u64 * 8).filter(|&v| heap(v)) else { continue };
                        let mut cb = vec![0u8; 0x300];
                        if !p.read(comp, &mut cb) {
                            continue;
                        }
                        let vt0 = u64::from_le_bytes(cb[0..8].try_into().unwrap());
                        let mut end = cb.len();
                        for off in (0x20..cb.len()).step_by(8) {
                            if u64::from_le_bytes(cb[off..off + 8].try_into().unwrap()) == vt0 {
                                end = off;
                                break;
                            }
                        }
                        let slice = &cb[..end];
                        feed(ci, 0xffff, slice);
                        for (k, qq) in slice.as_chunks::<8>().0.iter().enumerate() {
                            let v = u64::from_le_bytes(*qq);
                            if heap(v) {
                                let mut ob = vec![0u8; 0x200];
                                if p.read(v, &mut ob) {
                                    feed(ci, (k * 8) as u16, &ob);
                                }
                            }
                        }
                    }
                }
                if let Some(rest) = Duration::from_millis(200).checked_sub(tick.elapsed()) {
                    std::thread::sleep(rest);
                }
            }
            println!("{rows} samples ({moving_rows} foot-moving, {still_rows} still), {} people", last.len());
            let corr = |a: &Acc| -> Option<f64> {
                let cov = a.xy / a.n - (a.x / a.n) * (a.y / a.n);
                let vx = a.xx / a.n - (a.x / a.n).powi(2);
                let vy = a.yy / a.n - (a.y / a.n).powi(2);
                (vx > 1e-6 && vy > 1e-6).then(|| cov / (vx * vy).sqrt())
            };
            let show_list = |title: &str, mut list: Vec<((u8, u16, u16), f64, &Acc)>, take: usize| {
                list.sort_by(|a, b| b.1.abs().total_cmp(&a.1.abs()));
                println!("=== {title} ===");
                for ((ci, hop, off), r, a) in list.iter().take(take) {
                    let head = match *ci { 20 => "companion".to_string(), 21 => "skel".to_string(), _ => format!("comp{ci}") };
                    let path = if *hop == 0xffff { format!("{head}+{off:#x}") } else { format!("{head}>{hop:#x}+{off:#x}") };
                    println!(
                        "  r={r:+.3}  {path:<24} mean {:.3}  nz mov {:.0}/{:.0} still {:.0}/{:.0}",
                        a.x / a.n, a.nz_moving, a.m_n, a.nz_still, a.s_n
                    );
                }
            };
            let universal: Vec<_> = acc
                .iter()
                .filter(|(_, a)| a.m_n >= moving_rows as f64 * 0.6 && a.s_n >= still_rows as f64 * 0.6)
                .filter_map(|(k, a)| Some((*k, corr(a)?, a)))
                .collect();
            show_list("UNIVERSAL (>=60% coverage)", universal, 30);
            let all: Vec<_> = acc
                .iter()
                .filter(|(_, a)| a.m_n >= 30.0 && a.s_n >= 30.0)
                .filter_map(|(k, a)| Some((*k, corr(a)?, a)))
                .collect();
            show_list("ALL (>=30 mov & still)", all, 20);
        }
        Some("trackcped") => {
            // `trackcped [SECONDS]`: resolves each nearby person's CPed (`0x6ef0` bytes via companion+0x9c)
            // and ranks every f32 inside CPed that tracks walking speed.
            let secs = num(1, 25.0);
            let p = Process::open();
            let (base, _) = p.title();
            let q = |a: u64| {
                let mut b = [0u8; 8];
                p.read(a, &mut b).then(|| u64::from_le_bytes(b))
            };
            let u32_at = |a: u64| {
                let mut b = [0u8; 4];
                p.read(a, &mut b).then(|| u32::from_le_bytes(b))
            };
            let u16_at = |a: u64| {
                let mut b = [0u8; 2];
                p.read(a, &mut b).then(|| u16::from_le_bytes(b))
            };
            let mul = u32_at(base + 0xabbeecc).expect("mul") as u64;
            let idx_table = q(base + 0xabbeed8).expect("idx_table");
            let cped_desc = q(base + 0xabbeee8).expect("cped_desc");
            let cped_storage = q(cped_desc + 0x2c0).expect("cped_storage");
            let cped_stride = q(cped_desc + 0x2c8).expect("cped_stride");
            let resolve_cped = |comp: u64| -> Option<u64> {
                let h = u32_at(comp + 0x9c)? as u64;
                if (h & 0x3e_0000) != 0x6_0000 { return None; }
                let slot = (h & 0x1_ffff) * mul + 0x2c;
                let wi = u16_at(idx_table + slot * 2)? as u64;
                if wi == 0xffff { return None; }
                let cp = cped_storage + wi * cped_stride;
                (q(cp + 8)? & !0xf == comp).then_some(cp)
            };
            let player = q(base + 0x74db168).and_then(|r| q(r + 0x38));
            let pos = |e: u64| {
                let mut b = [0u8; 16];
                p.read(e + 0x80, &mut b).then(|| {
                    let f = |i: usize| f32::from_le_bytes(b[i..i + 4].try_into().unwrap());
                    let c = |i: usize| i16::from_le_bytes(b[i..i + 2].try_into().unwrap()) as f32;
                    [f(0) + 32.0 * c(12), f(4) + 32.0 * c(14), f(8)]
                })
            };
            let person = |e: u64| {
                q(e).is_some_and(|v| v == base + 0x651c380)
                    && q(e + 0x48).and_then(|c| q(c + 0x20)).is_some_and(|m| {
                        let mut b = [0u8; 28];
                        p.read(m + 0x30, &mut b) && {
                            let f = |i: usize| f32::from_le_bytes(b[i * 4..][..4].try_into().unwrap());
                            (-1.2..=-0.8).contains(&f(2)) && (0.6..=1.3).contains(&f(6)) && (0.2..=1.6).contains(&(f(4) - f(0)))
                        }
                    })
            };
            #[derive(Default, Clone)]
            struct Acc { n: f64, x: f64, y: f64, xx: f64, yy: f64, xy: f64, m_n: f64, s_n: f64, nz_moving: f64, nz_still: f64 }
            let mut acc = vec![Acc::default(); (cped_stride as usize) / 4];
            let mut last = std::collections::HashMap::<u64, ([f32; 3], std::time::Instant)>::new();
            let (mut rows, mut moving_rows, mut still_rows) = (0u64, 0u64, 0u64);
            let t0 = std::time::Instant::now();
            let pool = q(base + 0x9e40a50).expect("pool");
            let (storage, sc, words, mask) = (q(pool).unwrap(), q(pool + 8).unwrap(), q(pool + 0x28).unwrap(), q(pool + 0x30).unwrap() & 0xffff_ffff);
            let (stride, cap) = (sc & 0xffff_ffff, sc >> 32);
            let mut cbuf = vec![0u8; cped_stride as usize];
            while t0.elapsed() < Duration::from_secs_f32(secs) {
                let tick = std::time::Instant::now();
                let me = player.and_then(pos).unwrap_or_default();
                let mut wb = vec![0u8; cap as usize * 4];
                p.read(words, &mut wb);
                for i in 0..cap {
                    let w = u32::from_le_bytes(wb[i as usize * 4..][..4].try_into().unwrap()) as u64;
                    let e = storage + i * stride;
                    if w & mask != mask || Some(e) == player || !person(e) {
                        continue;
                    }
                    let Some(at) = pos(e) else { continue };
                    if ((at[0] - me[0]).powi(2) + (at[1] - me[1]).powi(2)).sqrt() > 160.0 {
                        continue;
                    }
                    let now = std::time::Instant::now();
                    let prev = last.insert(e, (at, now));
                    let Some((pa, pt)) = prev else { continue };
                    let dt = now.duration_since(pt).as_secs_f32();
                    if dt < 0.05 { continue; }
                    let speed = ((at[0] - pa[0]).powi(2) + (at[1] - pa[1]).powi(2)).sqrt() / dt;
                    let moving = if speed < 0.05 {
                        false
                    } else if (0.6..=4.5).contains(&speed) {
                        true
                    } else {
                        continue;
                    };
                    let Some(comp_addr) = q(e + 0x48) else { continue };
                    let Some(cp) = resolve_cped(comp_addr) else { continue };
                    if !p.read(cp, &mut cbuf) { continue; }
                    rows += 1;
                    if moving { moving_rows += 1; } else { still_rows += 1; }
                    let s = speed as f64;
                    for (k, ff) in cbuf.as_chunks::<4>().0.iter().enumerate() {
                        let v = f32::from_le_bytes(*ff) as f64;
                        if !v.is_finite() || v.abs() > 1e4 { continue; }
                        let a = &mut acc[k];
                        a.n += 1.0; a.x += v; a.y += s; a.xx += v * v; a.yy += s * s; a.xy += v * s;
                        if moving { a.m_n += 1.0; } else { a.s_n += 1.0; }
                        if v.abs() > 0.05 { if moving { a.nz_moving += 1.0 } else { a.nz_still += 1.0 } }
                    }
                }
                if let Some(rest) = Duration::from_millis(200).checked_sub(tick.elapsed()) {
                    std::thread::sleep(rest);
                }
            }
            println!("{rows} CPed samples ({moving_rows} foot-moving, {still_rows} still), stride {cped_stride:#x}, {} people", last.len());
            let mut ranked: Vec<(usize, f64, &Acc)> = acc
                .iter()
                .enumerate()
                .filter(|(_, a)| a.m_n >= (moving_rows as f64 * 0.5).max(10.0) && a.s_n >= (still_rows as f64 * 0.5).max(10.0))
                .filter_map(|(k, a)| {
                    let cov = a.xy / a.n - (a.x / a.n) * (a.y / a.n);
                    let vx = a.xx / a.n - (a.x / a.n).powi(2);
                    let vy = a.yy / a.n - (a.y / a.n).powi(2);
                    (vx > 1e-6 && vy > 1e-6).then(|| (k * 4, cov / (vx * vy).sqrt(), a))
                })
                .collect();
            ranked.sort_by(|a, b| b.1.abs().total_cmp(&a.1.abs()));
            for (off, r, a) in ranked.iter().take(40) {
                println!(
                    "  r={r:+.3}  CPed+{off:#06x}  mean {:.3}  nz mov {:.0}/{:.0} still {:.0}/{:.0}",
                    a.x / a.n, a.nz_moving, a.m_n, a.nz_still, a.s_n
                );
            }
        }
        Some("cped") => {
            // `cped [SECONDS]`: watches the fastest foot-walker over SECONDS (default 3) and prints its CPed+0x2980..0x2c40.
            let secs = num(1, 3.0);
            let p = Process::open();
            let (base, _) = p.title();
            let q = |a: u64| { let mut b = [0u8; 8]; p.read(a, &mut b).then(|| u64::from_le_bytes(b)) };
            let u32_at = |a: u64| { let mut b = [0u8; 4]; p.read(a, &mut b).then(|| u32::from_le_bytes(b)) };
            let u16_at = |a: u64| { let mut b = [0u8; 2]; p.read(a, &mut b).then(|| u16::from_le_bytes(b)) };
            let mul = u32_at(base + 0xabbeecc).expect("mul") as u64;
            let idx_table = q(base + 0xabbeed8).expect("idx_table");
            let cped_desc = q(base + 0xabbeee8).expect("cped_desc");
            let cped_storage = q(cped_desc + 0x2c0).expect("cped_storage");
            let cped_stride = q(cped_desc + 0x2c8).expect("cped_stride");
            let pool = q(base + 0x9e40a50).expect("pool");
            let (storage, sc, words, mask) = (q(pool).unwrap(), q(pool + 8).unwrap(), q(pool + 0x28).unwrap(), q(pool + 0x30).unwrap() & 0xffff_ffff);
            let (stride, cap) = (sc & 0xffff_ffff, sc >> 32);
            let pos = |e: u64| {
                let mut b = [0u8; 16];
                p.read(e + 0x80, &mut b).then(|| {
                    let f = |i: usize| f32::from_le_bytes(b[i..i + 4].try_into().unwrap());
                    let c = |i: usize| i16::from_le_bytes(b[i..i + 2].try_into().unwrap()) as f32;
                    [f(0) + 32.0 * c(12), f(4) + 32.0 * c(14), f(8)]
                })
            };
            let snap = || {
                let mut wb = vec![0u8; cap as usize * 4];
                p.read(words, &mut wb);
                let mut m = std::collections::HashMap::new();
                for i in 0..cap {
                    let w = u32::from_le_bytes(wb[i as usize * 4..][..4].try_into().unwrap()) as u64;
                    let e = storage + i * stride;
                    if w & mask == mask && q(e) == Some(base + 0x651c380) {
                        if let Some(at) = pos(e) { m.insert(e, at); }
                    }
                }
                m
            };
            let s1 = snap();
            std::thread::sleep(Duration::from_secs_f32(secs));
            let s2 = snap();
            let mut movers: Vec<(u64, f32)> = s2.iter().filter_map(|(&e, &p2)| {
                let p1 = s1.get(&e)?;
                let d = ((p2[0]-p1[0]).powi(2) + (p2[1]-p1[1]).powi(2)).sqrt() / secs;
                ((0.6..=4.5).contains(&d)).then_some((e, d))
            }).collect();
            movers.sort_by(|a, b| b.1.total_cmp(&a.1));
            for (e, spd) in movers.iter().take(2) {
                let comp = q(e + 0x48).unwrap_or(0);
                let h = u32_at(comp + 0x9c).unwrap_or(0) as u64;
                let slot = (h & 0x1_ffff) * mul + 0x2c;
                let wi = u16_at(idx_table + slot * 2).unwrap_or(0xffff) as u64;
                let cp = cped_storage + wi * cped_stride;
                println!("entity {e:#x} comp {comp:#x} CPed {cp:#x} speed {spd:.2} m/s");
                for &off in &[0x0f00u64, 0x1350, 0x1480, 0x14c0, 0x2980, 0x2a70, 0x2bd0] {
                    let mut b = [0u8; 64];
                    if p.read(cp + off, &mut b) {
                        for (k, ch) in b.chunks_exact(8).enumerate() {
                            let v = u64::from_le_bytes(ch.try_into().unwrap());
                            let f0 = f32::from_le_bytes(ch[0..4].try_into().unwrap());
                            let f1 = f32::from_le_bytes(ch[4..8].try_into().unwrap());
                            println!("  +{:#06x}  {v:#018x}  {f0:>9.3} {f1:>9.3}", off + k as u64 * 8);
                        }
                    }
                }
            }
        }
        Some("ndiff") => {
            // `ndiff A B C ...`: fields (f32) whose value is near 0 in snapshots named `0:...`
            // and in 0.3..4 in those named `1:...`; same objects in all.
            let load = |n: &str| {
                let b = std::fs::read(std::env::temp_dir().join(format!("larp-online-n-{n}.bin"))).unwrap();
                let mut m = std::collections::HashMap::<u64, Vec<u8>>::new();
                let mut i = 0;
                while i + 12 <= b.len() {
                    let a = u64::from_le_bytes(b[i..i + 8].try_into().unwrap());
                    let n = u32::from_le_bytes(b[i + 8..i + 12].try_into().unwrap()) as usize;
                    m.insert(a, b[i + 12..i + 12 + n].to_vec());
                    i += 12 + n;
                }
                m
            };
            let snaps: Vec<(bool, std::collections::HashMap<u64, Vec<u8>>)> =
                args[1..].iter().map(|a| (a.starts_with("1:"), load(&a[2..]))).collect();
            let (_, first) = &snaps[0];
            let mut hits = 0;
            for (obj, b) in first {
                for off in (0..b.len()).step_by(4) {
                    let good = snaps.iter().all(|(moving, m)| {
                        m.get(obj).filter(|b| off + 4 <= b.len()).is_some_and(|b| {
                            let v = f32::from_le_bytes(b[off..off + 4].try_into().unwrap());
                            if *moving { (0.3..=4.0).contains(&v) } else { v.abs() < 0.02 }
                        })
                    });
                    if good {
                        let vals: Vec<String> = snaps
                            .iter()
                            .map(|(_, m)| format!("{:.3}", f32::from_le_bytes(m[obj][off..off + 4].try_into().unwrap())))
                            .collect();
                        println!("  {obj:#x}+{off:#x}  {}", vals.join(" "));
                        hits += 1;
                    }
                }
            }
            println!("{hits} fields");
        }
        Some("sample") => {
            // Reads 16 bytes as fast as it can for a second; prints each change, with the time.
            let addr = hex(args.get(1).expect("ADDR"));
            let p = Process::open();
            let t0 = std::time::Instant::now();
            let mut last = [0u8; 16];
            let mut reads = 0u64;
            while t0.elapsed() < Duration::from_secs(1) {
                let mut b = [0u8; 16];
                if p.read(addr, &mut b) {
                    reads += 1;
                    if b != last {
                        let f = |i: usize| f32::from_le_bytes(b[i..i + 4].try_into().unwrap());
                        let c = |i: usize| i16::from_le_bytes(b[i..i + 2].try_into().unwrap());
                        println!("  {:>7.2} ms  {:>9.3} {:>9.3} {:>8.3}  cell {} {}", t0.elapsed().as_secs_f64() * 1e3, f(0), f(4), f(8), c(12), c(14));
                        last = b;
                    }
                }
            }
            println!("{reads} reads");
        }
        Some("watch") => {
            let addr = hex(args.get(1).expect("ADDR"));
            let p = Process::open();
            for _ in 0..20 {
                let mut b = [0u8; 12];
                if p.read(addr, &mut b) {
                    let v = vec3(&b);
                    println!("  {:>10.3} {:>10.3} {:>9.3}", v[0], v[1], v[2]);
                }
                std::thread::sleep(Duration::from_millis(500));
            }
        }
        Some("near") => {
            let (x, y, r) = (num(1, f32::NAN), num(2, f32::NAN), num(3, 5.0));
            assert!(x.is_finite() && y.is_finite(), "near X Y [r]");
            let p = Process::open();
            let before = load();
            let c = refine(&p, load(), |_, b| horizontal([x, y, 0.0], b) < r);
            println!("{} -> {} candidates (within {r} m of {x}, {y})", before.len(), c.len());
            show(&c, 200);
            save(&c);
        }
        Some("pool") => {
            // The entity pool at title+0x9e40a50: [storage, stride u32 | capacity u32,
            // count, .., free head, slot words, used mask]. Lists the used slots.
            let p = Process::open();
            let (base, _) = p.title();
            let q = |a: u64| {
                let mut b = [0u8; 8];
                p.read(a, &mut b).then(|| u64::from_le_bytes(b))
            };
            let pool = q(base + 0x9e40a50).expect("pool");
            let storage = q(pool).unwrap();
            let sc = q(pool + 8).unwrap();
            let (stride, cap) = (sc & 0xffff_ffff, sc >> 32);
            let words = q(pool + 0x28).unwrap();
            let mask = q(pool + 0x30).unwrap() & 0xffff_ffff;
            let player = q(base + 0x74db168).and_then(|r| q(r + 0x38));
            let pos = |e: u64| {
                let mut b = [0u8; 16];
                p.read(e + 0x80, &mut b).then(|| {
                    let f = |i: usize| f32::from_le_bytes(b[i..i + 4].try_into().unwrap());
                    let c = |i: usize| i16::from_le_bytes(b[i..i + 2].try_into().unwrap()) as f32;
                    [f(0) + 32.0 * c(12), f(4) + 32.0 * c(14), f(8)]
                })
            };
            let me = player.and_then(pos).unwrap_or_default();
            println!("pool {pool:#x}: storage {storage:#x} stride {stride:#x} capacity {cap}, player {player:x?} at {me:.1?}");
            let mut wb = vec![0u8; cap as usize * 4];
            p.read(words, &mut wb);
            for i in 0..cap {
                let w = u32::from_le_bytes(wb[i as usize * 4..][..4].try_into().unwrap()) as u64;
                if w & mask != mask {
                    continue;
                }
                let e = storage + i * stride;
                let vt = q(e).unwrap_or(0);
                let mut t = [0u8; 1];
                p.read(e + 0x155, &mut t);
                let at = pos(e).unwrap_or_default();
                // A person's model box (companion +0x20, min +0x30 / max +0x40), as puppet.rs.
                let person = q(e + 0x48).and_then(|c| q(c + 0x20)).is_some_and(|m| {
                    let mut b = [0u8; 28];
                    p.read(m + 0x30, &mut b) && {
                        let f = |i: usize| f32::from_le_bytes(b[i * 4..][..4].try_into().unwrap());
                        let (w, dd) = (f(4) - f(0), f(5) - f(1));
                        (-1.2..=-0.8).contains(&f(2)) && (0.6..=1.3).contains(&f(6)) && (0.2..=1.6).contains(&w) && (0.1..=1.6).contains(&dd)
                    }
                });
                let d =((at[0] - me[0]).powi(2) + (at[1] - me[1]).powi(2) + (at[2] - me[2]).powi(2)).sqrt();
                println!(
                    "  {i:5} {e:#x} vt t+{:#x} type {:2} word {w:#010x} at {at:.1?} {d:.1} m{}{}",
                    vt.wrapping_sub(base), t[0], if person { " person" } else { "" }, if Some(e) == player { "  <- player" } else { "" }
                );
            }
        }
        Some("dump") => {
            let addr = hex(args.get(1).expect("ADDR"));
            let n = num(2, 32.0) as usize;
            let p = Process::open();
            let mut b = vec![0u8; n * 8];
            assert!(p.read(addr, &mut b), "unreadable");
            for (i, q) in b.as_chunks::<8>().0.iter().enumerate() {
                let v = u64::from_le_bytes(*q);
                let f = [f32::from_le_bytes(q[..4].try_into().unwrap()), f32::from_le_bytes(q[4..].try_into().unwrap())];
                println!("  +{:#05x}  {v:#018x}  {:>12.3} {:>12.3}", i * 8, f[0], f[1]);
            }
        }
        Some("owners") => {
            let p = Process::open();
            let (base, secs) = p.title();
            let rdata = secs.iter().find(|s| s.0 == ".rdata").expect(".rdata");
            let (lo, hi) = (rdata.1, rdata.2);
            let mut seen = std::collections::BTreeMap::<u64, (u64, Vec<u64>)>::new();
            for c in load() {
                let mut b = vec![0u8; 0x400];
                let start = c.addr.saturating_sub(0x3f8) & !7;
                if !p.read(start, &mut b) {
                    continue;
                }
                let n = ((c.addr - start) / 8) as usize;
                if let Some(k) = (0..=n).rev().find(|&k| {
                    let v = u64::from_le_bytes(b[k * 8..k * 8 + 8].try_into().unwrap());
                    (lo..hi).contains(&v)
                }) {
                    let obj = start + k as u64 * 8;
                    let vt = u64::from_le_bytes(b[k * 8..k * 8 + 8].try_into().unwrap());
                    seen.entry(obj).or_insert((vt, Vec::new())).1.push(c.addr - obj);
                }
            }
            println!("title at {base:#x}; {} objects", seen.len());
            for (obj, (vt, offs)) in &seen {
                println!("  {obj:#014x}  vtable rva {:#010x}  pos at {:x?}", vt - base, offs);
            }
        }
        Some("chain") => {
            let target = hex(args.get(1).expect("ADDR"));
            let p = Process::open();
            let (base, secs) = p.title();
            let heap = |v: u64| v > 0x10000 && v < 0x7ff0_0000_0000 && v & 7 == 0;
            let qwords = |b: &[u8]| b.as_chunks::<8>().0.iter().map(|q| u64::from_le_bytes(*q)).collect::<Vec<_>>();
            // Level 0: every heap pointer held in the title's writable sections.
            let mut roots = Vec::new();
            for (name, lo, hi) in secs.iter().filter(|s| s.0 == ".data") {
                let mut at = *lo;
                let mut buf = vec![0u8; CHUNK];
                while at < *hi {
                    let len = CHUNK.min((hi - at) as usize) & !7;
                    if p.read(at, &mut buf[..len]) {
                        for (i, v) in qwords(&buf[..len]).into_iter().enumerate() {
                            if heap(v) {
                                roots.push((at + i as u64 * 8, v));
                            }
                        }
                    }
                    at += len as u64;
                }
                eprintln!("{name}: {} heap pointers", roots.len());
            }
            let mut obj = vec![0u8; 0x400];
            let mut seen = std::collections::HashSet::new();
            let mut hits = 0;
            for &(g, a) in &roots {
                if a == target {
                    println!("  [title+{:#x}]", g - base);
                    hits += 1;
                }
                if !seen.insert(a) || !p.read(a, &mut obj) {
                    continue;
                }
                for (i, v) in qwords(&obj).into_iter().enumerate() {
                    if v == target {
                        println!("  [[title+{:#x}]+{:#x}]", g - base, i * 8);
                        hits += 1;
                    }
                }
                let mut inner = vec![0u8; 0x200];
                for (i, b) in qwords(&obj[..0x200]).into_iter().enumerate() {
                    if heap(b) && b != a && p.read(b, &mut inner) {
                        for (j, v) in qwords(&inner).into_iter().enumerate() {
                            if v == target {
                                println!("  [[[title+{:#x}]+{:#x}]+{:#x}]", g - base, i * 8, j * 8);
                                hits += 1;
                            }
                        }
                    }
                }
            }
            println!("{hits} chains");
        }
        Some("resolve") => {
            let text = std::fs::read_to_string(args.get(1).expect("FILE")).expect("read FILE");
            let want = hex(args.get(2).expect("VT"));
            let p = Process::open();
            let (base, _) = p.title();
            let qword = |a: u64| {
                let mut b = [0u8; 8];
                p.read(a, &mut b).then(|| u64::from_le_bytes(b))
            };
            let mut good = 0;
            for line in text.lines().map(str::trim).filter(|l| l.contains("title+")) {
                let nums: Vec<u64> = line
                    .split(|c: char| !c.is_ascii_alphanumeric())
                    .filter_map(|t| t.strip_prefix("0x"))
                    .map(hex)
                    .collect();
                let mut at = base + nums[0];
                let mut ok = true;
                for off in &nums[1..] {
                    match qword(at) {
                        Some(v) => at = v + off,
                        None => ok = false,
                    }
                }
                let target = if ok { qword(at) } else { None };
                let vt = target.and_then(qword);
                if vt == Some(base + want) {
                    let t = target.unwrap();
                    let mut b = [0u8; 12];
                    p.read(t + 0x90, &mut b);
                    let v = vec3(&b);
                    println!("  {line:40} -> {t:#x}  pos {:.3} {:.3} {:.3}", v[0], v[1], v[2]);
                    good += 1;
                }
            }
            println!("{good} chains reach vtable rva {want:#x}");
        }
        Some("stacks") => {
            let n = num(1, 24.0) as usize;
            let p = Process::open();
            let (base, secs) = p.title();
            let text = secs.iter().find(|s| s.0 == ".text").expect(".text").clone();
            let in_text = |v: u64| (text.1..text.2).contains(&v);
            // A return address follows a call: e8 rel32, or ff /2 of 2, 3, 6 or 7 bytes.
            let after_call = |ret: u64| {
                let mut b = [0u8; 7];
                if !p.read(ret - 7, &mut b) {
                    return false;
                }
                b[2] == 0xe8
                    || (b[5] == 0xff && b[6] & 0x38 == 0x10)
                    || (b[4] == 0xff && b[5] & 0x38 == 0x10)
                    || (b[1] == 0xff && b[2] & 0x38 == 0x10)
                    || (b[0] == 0xff && b[1] & 0x38 == 0x10)
            };
            let rva = |v: u64| if in_text(v) { format!("t+{:#x}", v - base) } else { format!("{v:#x}") };
            for (tid, name) in threads(p.1) {
                let Some((rip, rsp)) = thread_context(tid) else {
                    eprintln!("thread {tid} {name:?}: no context");
                    continue;
                };
                // The stack: from rsp to the end of its region.
                let mut mbi: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
                // SAFETY: plain query into a local.
                if unsafe { VirtualQueryEx(p.0, rsp as *const _, &mut mbi, size_of::<MEMORY_BASIC_INFORMATION>()) } == 0 {
                    continue;
                }
                let end = mbi.BaseAddress as u64 + mbi.RegionSize as u64;
                let mut stack = vec![0u8; (end - rsp).min(1 << 20) as usize & !7];
                if !p.read(rsp, &mut stack) {
                    continue;
                }
                let rets: Vec<u64> = stack
                    .as_chunks::<8>().0.iter()
                    .map(|q| u64::from_le_bytes(*q))
                    .filter(|&v| in_text(v) && after_call(v))
                    .collect();
                if rets.is_empty() && !in_text(rip) && std::env::var_os("ALL").is_none() {
                    continue;
                }
                println!("thread {tid} {name:?} rip {} ({} frames)", rva(rip), rets.len());
                let deep: Vec<String> = rets.iter().rev().take(n).rev().map(|&v| rva(v)).collect();
                println!("    {}", deep.join(" "));
            }
        }
        Some("codeptrs") => {
            let min = num(1, 64.0) as usize;
            let p = Process::open();
            let (base, secs) = p.title();
            let text = secs.iter().find(|s| s.0 == ".text").expect(".text").clone();
            let image_end = secs.iter().map(|s| s.2).max().unwrap();
            let mut buf = vec![0u8; CHUNK];
            for (rb, size) in p.regions() {
                if (base..image_end).contains(&rb) {
                    continue;
                }
                let mut off = 0;
                while off < size {
                    let len = CHUNK.min(size - off);
                    if p.read(rb + off as u64, &mut buf[..len]) {
                        let q: Vec<u64> = buf[..len].as_chunks::<8>().0.iter().map(|b| u64::from_le_bytes(*b)).collect();
                        let mut i = 0;
                        while i < q.len() {
                            let mut j = i;
                            while j < q.len() && (text.1..text.2).contains(&q[j]) {
                                j += 1;
                            }
                            if j - i >= min {
                                let run = &q[i..j];
                                let distinct: std::collections::HashSet<_> = run.iter().collect();
                                let at = rb + off as u64 + i as u64 * 8;
                                let mut h = [0u8; 16];
                                p.read(at - 16, &mut h);
                                println!(
                                    "  {at:#014x}: {:>5} ptrs, {:>5} distinct, first t+{:#x}, before {:#018x} {:#018x}",
                                    run.len(), distinct.len(), run[0] - base,
                                    u64::from_le_bytes(h[..8].try_into().unwrap()), u64::from_le_bytes(h[8..].try_into().unwrap())
                                );
                            }
                            i = j.max(i + 1);
                        }
                    }
                    off += len;
                }
            }
        }
        Some("rotptrs") => {
            let min = num(1, 16.0) as usize;
            let p = Process::open();
            let (base, secs) = p.title();
            let text = secs.iter().find(|s| s.0 == ".text").expect(".text").clone();
            let image_end = secs.iter().map(|s| s.2).max().unwrap();
            // The rotation (right) that turns q into a .text pointer, if exactly one does.
            let rot = |q: u64| -> Option<u32> {
                if q == 0 || (text.1..text.2).contains(&q) {
                    return None;
                }
                let ones = q.count_ones();
                if !(20..=48).contains(&ones) {
                    return None;
                }
                let mut found = None;
                for r in 1..64 {
                    if (text.1..text.2).contains(&q.rotate_right(r)) {
                        if found.is_some() {
                            return None;
                        }
                        found = Some(r);
                    }
                }
                found
            };
            let mut buf = vec![0u8; CHUNK];
            let mut shown = 0;
            for (rb, size) in p.regions() {
                if (base..image_end).contains(&rb) {
                    continue;
                }
                let mut off = 0;
                while off < size {
                    let len = CHUNK.min(size - off);
                    if p.read(rb + off as u64, &mut buf[..len]) {
                        let q: Vec<u64> = buf[..len].as_chunks::<8>().0.iter().map(|b| u64::from_le_bytes(*b)).collect();
                        let rots: Vec<Option<u32>> = q.iter().map(|&v| rot(v)).collect();
                        let mut i = 0;
                        while i < q.len() {
                            let Some(r0) = rots[i] else {
                                i += 1;
                                continue;
                            };
                            for dir in [1i32, -1] {
                                let mut j = i + 1;
                                let mut r = r0 as i32;
                                while j < q.len() {
                                    let next = (r + dir).rem_euclid(64);
                                    if rots[j] != Some(next as u32) {
                                        break;
                                    }
                                    r = next;
                                    j += 1;
                                }
                                if j - i >= min {
                                    let at = rb + off as u64 + i as u64 * 8;
                                    let first = q[i].rotate_right(r0) - base;
                                    println!("  {at:#014x}: {:>5} entries, rot {r0} step {dir:+}, first t+{first:#x}", j - i);
                                    shown += 1;
                                    i = j - 1;
                                    break;
                                }
                            }
                            i += 1;
                        }
                    }
                    off += len;
                }
            }
            println!("{shown} runs");
        }
        Some("hot") => {
            let n = num(1, 200.0) as usize;
            let p = Process::open();
            let (base, secs) = p.title();
            let text = secs.iter().find(|s| s.0 == ".text").expect(".text").clone();
            let pdata = secs.iter().find(|s| s.0 == ".pdata").expect(".pdata").clone();
            let mut raw = vec![0u8; (pdata.2 - pdata.1) as usize / 12 * 12];
            assert!(p.read(pdata.1, &mut raw));
            let funcs: Vec<(u32, u32)> = raw
                .as_chunks::<12>().0.iter()
                .map(|e| (u32::from_le_bytes(e[..4].try_into().unwrap()), u32::from_le_bytes(e[4..8].try_into().unwrap())))
                .filter(|f| f.0 != 0)
                .collect();
            let func_of = |va: u64| -> Option<u32> {
                let rva = (va.checked_sub(base)?) as u32;
                let i = funcs.partition_point(|f| f.0 <= rva).checked_sub(1)?;
                (rva < funcs[i].1).then_some(funcs[i].0)
            };
            let all = threads(p.1);
            for k in 0..n * all.len() {
                let (tid, ref tname) = all[k % all.len()];
                let Some((rip, rsp)) = thread_context(tid) else { continue };
                let mut mbi: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
                // SAFETY: plain query into a local.
                if unsafe { VirtualQueryEx(p.0, rsp as *const _, &mut mbi, size_of::<MEMORY_BASIC_INFORMATION>()) } == 0 {
                    continue;
                }
                let got = ((mbi.BaseAddress as u64 + mbi.RegionSize as u64 - rsp).min(1 << 20) as usize) & !7;
                let mut stack = vec![0u8; got];
                if !p.read(rsp, &mut stack) {
                    continue;
                }
                let mut line = vec![format!("{tid}:{}", tname.replace(' ', "_")), func_of(rip).map(|f| format!("{f:x}")).unwrap_or_else(|| "?".into())];
                for q in stack[..got].as_chunks::<8>().0 {
                    let v = u64::from_le_bytes(*q);
                    if (text.1..text.2).contains(&v) {
                        let mut b = [0u8; 7];
                        if p.read(v - 7, &mut b) && (b[2] == 0xe8 || (b[5] == 0xff && b[6] & 0x38 == 0x10) || (b[4] == 0xff && b[5] & 0x38 == 0x10) || (b[1] == 0xff && b[2] & 0x38 == 0x10)) {
                            if let Some(f) = func_of(v) {
                                line.push(format!("{f:x}"));
                            }
                        }
                    }
                }
                println!("{}", line.join(" "));
                if k % all.len() == 0 {
                    std::thread::sleep(Duration::from_millis(7));
                }
            }
        }
        Some("hashptrs") => {
            let p = Process::open();
            let (base, secs) = p.title();
            let text = secs.iter().find(|s| s.0 == ".text").expect(".text").clone();
            let image_end = secs.iter().map(|s| s.2).max().unwrap();
            let in_text = |v: u64| (text.1..text.2).contains(&v);
            let hashy = |v: u64| v.count_ones() >= 20 && v.count_ones() <= 44 && (v >> 48) != 0 && !(base..image_end).contains(&v);
            let mut groups: std::collections::BTreeMap<u64, (usize, std::collections::HashSet<u64>, i8)> = Default::default();
            let mut buf = vec![0u8; CHUNK];
            for (rb, size) in p.regions() {
                if (base..image_end).contains(&rb) {
                    continue;
                }
                let mut off = 0;
                while off < size {
                    let len = CHUNK.min(size - off);
                    if p.read(rb + off as u64, &mut buf[..len]) {
                        let q: Vec<u64> = buf[..len].as_chunks::<8>().0.iter().map(|b| u64::from_le_bytes(*b)).collect();
                        for i in 1..q.len().saturating_sub(1) {
                            if in_text(q[i]) {
                                let side = if hashy(q[i - 1]) { -1 } else if hashy(q[i + 1]) { 1 } else { 0 };
                                if side != 0 {
                                    let at = rb + off as u64 + i as u64 * 8;
                                    let g = groups.entry(at >> 16).or_default();
                                    g.0 += 1;
                                    g.1.insert(q[i]);
                                    g.2 = side;
                                }
                            }
                        }
                    }
                    off += len;
                }
            }
            let mut v: Vec<_> = groups.into_iter().collect();
            v.sort_by_key(|g| std::cmp::Reverse(g.1.1.len()));
            for (page, (n, distinct, side)) in v.iter().take(25) {
                println!("  {:#014x}: {n:>6} pairs, {:>6} distinct targets, hash {}", page << 16, distinct.len(), if *side < 0 { "before" } else { "after" });
            }
        }
        Some("poke") => {
            use windows_sys::Win32::System::Diagnostics::Debug::WriteProcessMemory;
            use windows_sys::Win32::System::Threading::{PROCESS_VM_OPERATION, PROCESS_VM_WRITE};
            let addr = hex(args.get(1).expect("ADDR"));
            let v = [num(2, f32::NAN), num(3, f32::NAN), num(4, f32::NAN)];
            assert!(v.iter().all(|f| f.is_finite()), "poke ADDR X Y Z");
            let pid = find_larp().expect("larp.exe is not running");
            // SAFETY: write access to one process, used for one 12-byte write.
            let h = unsafe { OpenProcess(PROCESS_VM_OPERATION | PROCESS_VM_WRITE | PROCESS_VM_READ | PROCESS_QUERY_INFORMATION, 0, pid) };
            assert!(!h.is_null(), "OpenProcess: {}", std::io::Error::last_os_error());
            let p = Process(h, pid);
            let bytes: Vec<u8> = v.iter().flat_map(|f| f.to_le_bytes()).collect();
            let mut n = 0usize;
            // SAFETY: the buffer's length is passed.
            let ok = unsafe { WriteProcessMemory(p.0, addr as *const _, bytes.as_ptr().cast(), 12, &mut n) };
            println!("write {}", if ok != 0 { "ok" } else { "failed" });
            for _ in 0..12 {
                let mut b = [0u8; 12];
                if p.read(addr, &mut b) {
                    let v = vec3(&b);
                    println!("  {:>10.3} {:>10.3} {:>9.3}", v[0], v[1], v[2]);
                }
                std::thread::sleep(Duration::from_millis(250));
            }
        }
        Some("refs") => {
            let target = hex(args.get(1).expect("ADDR"));
            let span = args.get(2).map(|s| hex(s)).unwrap_or(8);
            let p = Process::open();
            let (base, secs) = p.title();
            let mut buf = vec![0u8; CHUNK];
            let mut hits = 0;
            for (rb, size) in p.regions() {
                let mut off = 0;
                while off < size {
                    let len = CHUNK.min(size - off);
                    if p.read(rb + off as u64, &mut buf[..len]) {
                        for (i, q) in buf[..len].as_chunks::<8>().0.iter().enumerate() {
                            let v = u64::from_le_bytes(*q);
                            if v >= target && v < target + span {
                                let at = rb + off as u64 + i as u64 * 8;
                                let sec = secs.iter().find(|s| (s.1..s.2).contains(&at));
                                match sec {
                                    Some(s) => println!("  {at:#014x} -> {v:#x}   in title {} rva {:#x}", s.0, at - base),
                                    None => println!("  {at:#014x} -> {v:#x}"),
                                }
                                hits += 1;
                                if hits >= 200 {
                                    return;
                                }
                            }
                        }
                    }
                    off += len;
                }
            }
            println!("{hits} references");
        }
        _ => eprintln!("usage: larp-online-probe snap | moved [min max] | still [eps] | show [n] | watch ADDR | near X Y [r] | dump ADDR [n]"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plausibility() {
        assert!(plausible([1234.5, -2210.25, 31.7]));
        assert!(!plausible([0.0, 0.0, 0.0]));
        assert!(!plausible([0.5, 0.25, 0.1]));
        assert!(!plausible([100.0, 200.0, 10.0])); // whole numbers: constants, not positions
        assert!(!plausible([1234.5, 20000.5, 3.0]));
        assert!(!plausible([f32::NAN, 1.5, 2.0]));
        assert!(!plausible([1234.5, 222.5, 5000.0]));
    }

    #[test]
    fn distance() {
        assert_eq!(horizontal([0.0, 0.0, 9.0], [3.0, 4.0, 0.0]), 5.0);
    }
}
