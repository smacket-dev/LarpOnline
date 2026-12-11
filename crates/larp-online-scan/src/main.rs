//! `larp-online-scan <game_scarlett_master.exe>`: looks for the title's
//! script-command ("native") registration, the hook point larp-online's later
//! milestones build on. Prints offsets and counts only; reads the user's
//! file and writes nothing.
//!
//! Two shapes are looked for:
//!
//! * **Registration calls:** one function called very many times, each call
//!   preceded by a 64-bit immediate (a command's hash) and a RIP-relative
//!   `lea` of a function in the image (its handler).
//! * **Handler tables:** long runs of 8-byte values in data that each point
//!   into executable code.

use std::collections::HashMap;

use iced_x86::{Code, Decoder, DecoderOptions, FlowControl, Instruction, OpKind, Register};
use object::read::pe::PeFile64;
use object::{Object, ObjectSection, SectionKind};

mod native_stubs;

struct Section {
    name: String,
    va: u64,
    data: Vec<u8>,
    exec: bool,
}

#[derive(Default)]
struct Target {
    calls: usize,
    sample: Vec<(u64, u64, u64)>, // (call site, imm64, handler)
}

fn main() {
    let path = std::env::args().nth(1).expect("usage: larp-online-scan <exe>");
    let bytes = std::fs::read(&path).expect("read exe");
    let pe = PeFile64::parse(&*bytes).expect("PE32+");
    let base = pe.relative_address_base();
    let mut sections = Vec::new();
    for s in pe.sections() {
        let exec = matches!(s.kind(), SectionKind::Text);
        sections.push(Section {
            name: s.name().unwrap_or("?").to_owned(),
            va: s.address(),
            data: s.data().unwrap_or_default().to_vec(),
            exec,
        });
    }
    let args: Vec<String> = std::env::args().collect();
    if args.get(2).is_some_and(|arg| arg == "--native-stubs") {
        if let Err(error) = native_stubs::run(&pe, &sections, &args[3..]) {
            eprintln!("native stubs: {error}");
            std::process::exit(1);
        }
        return;
    }
    // `larp-online-scan EXE --bytes HEX`: find byte pattern across all sections, print RVAs.
    if args.get(2).map(String::as_str) == Some("--bytes") {
        let hex = args[3].trim_start_matches("0x").replace(' ', "");
        let pat: Vec<u8> = (0..hex.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).expect("hex byte"))
            .collect();
        for s in &sections {
            for (off, w) in s.data.windows(pat.len()).enumerate() {
                if w == pat.as_slice() {
                    println!("  {} rva {:#010x}", s.name, s.va - base + off as u64);
                }
            }
        }
        return;
    }
    // `larp-online-scan EXE --dis RVA [N]`: N instructions (default 60) from RVA.
    if args.get(2).map(String::as_str) == Some("--dis") {
        let rva = u64::from_str_radix(args[3].trim_start_matches("0x"), 16).expect("hex RVA");
        let n: usize = args.get(4).and_then(|s| s.parse().ok()).unwrap_or(60);
        let va = base + rva;
        let s = sections.iter().find(|s| va >= s.va && va < s.va + s.data.len() as u64).expect("RVA in a section");
        let mut d = Decoder::with_ip(64, &s.data[(va - s.va) as usize..], va, DecoderOptions::NONE);
        let mut f = iced_x86::IntelFormatter::new();
        let mut out = String::new();
        use iced_x86::Formatter;
        for _ in 0..n {
            let ins = d.decode();
            out.clear();
            f.format(&ins, &mut out);
            let note = if ins.is_call_near() || ins.is_jmp_near() { format!("   ; -> rva {:#x}", ins.near_branch64().wrapping_sub(base)) } else if ins.is_ip_rel_memory_operand() { format!("   ; [rva {:#x}]", ins.ip_rel_memory_address().wrapping_sub(base)) } else { String::new() };
            println!("  {:#010x}  {out}{note}", ins.ip() - base);
        }
        return;
    }
    // `larp-online-scan EXE --disp HEX`: instructions with memory displacement == HEX (read/write).
    if args.get(2).map(String::as_str) == Some("--disp") {
        let want = u64::from_str_radix(args[3].trim_start_matches("0x"), 16).expect("hex disp");
        let mut f = iced_x86::IntelFormatter::new();
        let mut out = String::new();
        use iced_x86::Formatter;
        for s in sections.iter().filter(|s| s.name == ".text") {
            let mut d = Decoder::with_ip(64, &s.data, s.va, DecoderOptions::NONE);
            let mut ins = Instruction::default();
            while d.can_decode() {
                d.decode_out(&mut ins);
                if (0..ins.op_count()).any(|i| ins.op_kind(i) == OpKind::Memory && !ins.is_ip_rel_memory_operand() && ins.memory_displacement64() == want) {
                    out.clear();
                    f.format(&ins, &mut out);
                    let wr = if ins.op_count() > 0 && ins.op_kind(0) == OpKind::Memory { "W" } else { "R" };
                    println!("  {:#010x}  [{wr}] {out}", ins.ip() - base);
                }
            }
        }
        return;
    }
    // `larp-online-scan EXE --xref RVA`: instructions referencing RVA (RIP-relative operand or near branch).
    if args.get(2).map(String::as_str) == Some("--xref") {
        let want = base + u64::from_str_radix(args[3].trim_start_matches("0x"), 16).expect("hex RVA");
        for s in sections.iter().filter(|s| s.name == ".text") {
            let mut d = Decoder::with_ip(64, &s.data, s.va, DecoderOptions::NONE);
            let mut ins = Instruction::default();
            while d.can_decode() {
                d.decode_out(&mut ins);
                let hit = (ins.is_ip_rel_memory_operand() && ins.ip_rel_memory_address() == want)
                    || ((ins.is_call_near() || ins.is_jmp_near()) && ins.near_branch64() == want);
                if hit {
                    println!("  {:#010x}  {:?}", ins.ip() - base, ins.mnemonic());
                }
            }
        }
        return;
    }
    // `larp-online-scan EXE --switches LO HI`: `cmp reg, N; ja` then `jmp reg` (a jump table), with LO <= N <= HI.
    if args.get(2).map(String::as_str) == Some("--switches") {
        let lo: u64 = args[3].parse().unwrap();
        let hi: u64 = args[4].parse().unwrap();
        for s in sections.iter().filter(|s| s.name == ".text") {
            let mut d = Decoder::with_ip(64, &s.data, s.va, DecoderOptions::NONE);
            let mut ins = Instruction::default();
            let mut bound: Option<(u64, u64)> = None; // (ip of cmp, N)
            let mut since = 0;
            while d.can_decode() {
                d.decode_out(&mut ins);
                since += 1;
                if ins.mnemonic() == iced_x86::Mnemonic::Cmp && ins.op_count() == 2 && ins.op0_kind() == OpKind::Register
                    && matches!(ins.op1_kind(), OpKind::Immediate8to32 | OpKind::Immediate32 | OpKind::Immediate8)
                {
                    bound = Some((ins.ip(), ins.immediate(1)));
                    since = 0;
                } else if ins.flow_control() == FlowControl::IndirectBranch && ins.op0_kind() == OpKind::Register {
                    if let Some((at, n)) = bound
                        && since < 10
                        && (lo..=hi).contains(&n)
                    {
                        println!("  switch at rva {:#010x}: {} cases, jmp at {:#010x}", at - base, n + 1, ins.ip() - base);
                    }
                    bound = None;
                }
            }
        }
        return;
    }
    // `larp-online-scan EXE --rotcall`: a rotate of a register shortly followed by an indirect call through it.
    if args.get(2).map(String::as_str) == Some("--rotcall") {
        for s in sections.iter().filter(|s| matches!(s.name.as_str(), ".text")) {
            let mut d = Decoder::with_ip(64, &s.data, s.va, DecoderOptions::NONE);
            let mut recent: Vec<(u64, Register, iced_x86::Mnemonic)> = Vec::new();
            let mut ins = Instruction::default();
            let mut hits = 0;
            while d.can_decode() {
                d.decode_out(&mut ins);
                use iced_x86::Mnemonic::*;
                if matches!(ins.mnemonic(), Rol | Ror) && ins.op0_kind() == OpKind::Register {
                    recent.push((ins.ip(), ins.op0_register().full_register(), ins.mnemonic()));
                } else if ins.flow_control() == FlowControl::IndirectCall && ins.op0_kind() == OpKind::Register {
                    let r = ins.op0_register();
                    if let Some((at, _, m)) = recent.iter().rev().find(|(at, reg, _)| *reg == r && ins.ip() - at < 48) {
                        println!("  rva {:#010x} {m:?} -> call at {:#010x}", at - base, ins.ip() - base);
                        hits += 1;
                    }
                    recent.clear();
                } else if ins.flow_control() == FlowControl::Return {
                    recent.clear();
                }
                if recent.len() > 8 {
                    recent.remove(0);
                }
            }
            println!("{hits} sites");
        }
        return;
    }
    let in_exec = |va: u64| sections.iter().any(|s| s.exec && va >= s.va && va < s.va + s.data.len() as u64);
    let in_image = |v: u64| sections.iter().any(|s| v >= s.va && v < s.va + s.data.len() as u64);
    println!("image base {base:#x}");
    for s in &sections {
        println!("  {:8} {:#012x} {:>12} {}", s.name, s.va, s.data.len(), if s.exec { "code" } else { "" });
    }

    // Registration calls.
    let mut targets: HashMap<u64, Target> = HashMap::new();
    for s in sections.iter().filter(|s| s.exec) {
        let mut decoder = Decoder::with_ip(64, &s.data, s.va, DecoderOptions::NONE);
        let mut window: [Instruction; 8] = Default::default();
        let mut n = 0usize;
        let mut ins = Instruction::default();
        while decoder.can_decode() {
            decoder.decode_out(&mut ins);
            if ins.flow_control() == FlowControl::Call && ins.op0_kind() == OpKind::NearBranch64 {
                let mut imm = None;
                let mut handler = None;
                for w in window.iter().take(n.min(8)) {
                    if w.code() == Code::Mov_r64_imm64 && !in_image(w.immediate64()) {
                        imm = Some(w.immediate64());
                    }
                    if w.code() == Code::Lea_r64_m && w.memory_base() == Register::RIP && in_exec(w.memory_displacement64()) {
                        handler = Some(w.memory_displacement64());
                    }
                }
                if let (Some(imm), Some(handler)) = (imm, handler) {
                    let t = targets.entry(ins.near_branch64()).or_default();
                    t.calls += 1;
                    if t.sample.len() < 3 {
                        t.sample.push((ins.ip(), imm, handler));
                    }
                }
                n = 0;
                continue;
            }
            if ins.flow_control() != FlowControl::Next {
                n = 0;
                continue;
            }
            window[n % 8] = ins;
            n += 1;
        }
    }
    let mut ranked: Vec<_> = targets.into_iter().filter(|(_, t)| t.calls >= 50).collect();
    ranked.sort_by_key(|(_, t)| std::cmp::Reverse(t.calls));
    println!("\ncalls preceded by imm64 + lea handler (>= 50 sites):");
    for (target, t) in ranked.iter().take(10) {
        println!("  {:#012x} rva {:#010x}: {} sites", target, target - base, t.calls);
        for (site, imm, handler) in &t.sample {
            println!("      at {:#010x}: imm {imm:#018x} handler rva {:#010x}", site - base, handler - base);
        }
    }

    // Handler tables.
    println!("\nruns of code pointers in data (>= 500 entries):");
    let mut runs: Vec<(u64, usize)> = Vec::new();
    for s in sections.iter().filter(|s| !s.exec) {
        let mut run_start = None;
        let mut i = 0;
        while i + 8 <= s.data.len() {
            let v = u64::from_le_bytes(s.data[i..i + 8].try_into().unwrap());
            let code = in_exec(v);
            match (code, run_start) {
                (true, None) => run_start = Some(i),
                (false, Some(start)) => {
                    let len = (i - start) / 8;
                    if len >= 500 {
                        runs.push((s.va + start as u64, len));
                    }
                    run_start = None;
                }
                _ => {}
            }
            i += 8;
        }
    }

    let read_qword = |va: u64| -> Option<u64> {
        let s = sections.iter().find(|s| va >= s.va && va + 8 <= s.va + s.data.len() as u64)?;
        let o = (va - s.va) as usize;
        Some(u64::from_le_bytes(s.data[o..o + 8].try_into().ok()?))
    };
    let code_at = |va: u64| -> Option<&[u8]> {
        let s = sections.iter().find(|s| s.exec && va >= s.va && va < s.va + s.data.len() as u64)?;
        let o = (va - s.va) as usize;
        Some(&s.data[o..(o + 64).min(s.data.len())])
    };
    // A handler reads its call context's argument pointer ([rcx+10h]) or
    // return pointer ([rcx]) early on.
    let reads_context = |va: u64| -> bool {
        let Some(code) = code_at(va) else { return false };
        let mut d = Decoder::with_ip(64, code, va, DecoderOptions::NONE);
        let mut ins = Instruction::default();
        for _ in 0..8 {
            if !d.can_decode() {
                break;
            }
            d.decode_out(&mut ins);
            for op in 0..ins.op_count() {
                if ins.op_kind(op) == OpKind::Memory
                    && ins.memory_base() == Register::RCX
                    && matches!(ins.memory_displacement64(), 0 | 0x10)
                {
                    return true;
                }
            }
            if ins.flow_control() != FlowControl::Next {
                break;
            }
        }
        false
    };
    let hash_like = |v: u64| v != 0 && !in_image(v) && (v >> 32) != 0 && (v as u32) != 0;

    // Code referencing each run's start (RIP-relative), one more pass.
    let starts: HashMap<u64, usize> = runs.iter().enumerate().map(|(i, r)| (r.0, i)).collect();
    let mut refs: Vec<Vec<u64>> = vec![Vec::new(); runs.len()];
    for s in sections.iter().filter(|s| s.exec) {
        let mut decoder = Decoder::with_ip(64, &s.data, s.va, DecoderOptions::NONE);
        let mut ins = Instruction::default();
        while decoder.can_decode() {
            decoder.decode_out(&mut ins);
            if ins.is_ip_rel_memory_operand()
                && let Some(&i) = starts.get(&ins.ip_rel_memory_address())
                && refs[i].len() < 3
            {
                refs[i].push(ins.ip());
            }
        }
    }

    for (i, &(va, len)) in runs.iter().enumerate() {
        let ptrs: Vec<u64> = (0..len as u64).filter_map(|k| read_qword(va + k * 8)).collect();
        let ctx = ptrs.iter().filter(|&&p| reads_context(p)).count();
        let unique: std::collections::HashSet<_> = ptrs.iter().collect();
        let before = (1..=len as u64).filter(|k| read_qword(va - k * 8).is_some_and(hash_like)).count();
        let after = (0..len as u64).filter(|k| read_qword(va + (len as u64 + k) * 8).is_some_and(hash_like)).count();
        println!(
            "  rva {:#010x}: {len:>5} ptrs, {:>5} distinct, {:>3}% read ctx, hash-like before {before:>5} after {after:>5}, refs {:x?}",
            va - base,
            unique.len(),
            ctx * 100 / len.max(1),
            refs[i].iter().map(|r| r - base).collect::<Vec<_>>()
        );
    }
}
