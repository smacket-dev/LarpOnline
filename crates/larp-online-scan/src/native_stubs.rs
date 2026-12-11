//! Resolve candidates from the executable's x64 exception directory. See the
//! GTAVI-Native-Database runtime setup for the original discovery of the stub shape.

use std::collections::{BTreeMap, BTreeSet};

use iced_x86::{Decoder, DecoderOptions, FlowControl, Instruction, MemorySize, Mnemonic, OpKind, Register};
use object::pe::IMAGE_DIRECTORY_ENTRY_EXCEPTION;
use object::read::pe::PeFile64;
use object::{LittleEndian, Object};

use super::Section;

pub fn run(pe: &PeFile64<'_>, sections: &[Section], args: &[String]) -> Result<(), String> {
    let select = args.iter().map(|value| {
        u64::from_str_radix(value.trim_start_matches("0x").trim_start_matches("0X"), 16)
            .map_err(|_| format!("invalid hexadecimal hash {value:?}"))
    }).collect::<Result<BTreeSet<_>, _>>()?;

    let base = pe.relative_address_base();
    let directory = pe.data_directory(IMAGE_DIRECTORY_ENTRY_EXCEPTION).ok_or("missing PE exception directory")?;
    let directory_va = base + u64::from(directory.virtual_address.get(LittleEndian));
    let length = directory.size.get(LittleEndian) as usize;
    if length % 12 != 0 {
        return Err("x64 exception directory is not a whole number of function records".into());
    }
    let table = sections.iter().find_map(|section| {
        let offset = usize::try_from(directory_va.checked_sub(section.va)?).ok()?;
        section.data.get(offset..offset.checked_add(length)?)
    }).ok_or("PE exception directory is outside file-backed sections")?;
    let text = sections.iter().find(|s| s.name == ".text" && s.exec).ok_or("missing executable .text section")?;
    let text_rva = text.va.checked_sub(base).ok_or("invalid .text address")?;

    let mut mappings = BTreeMap::<u64, BTreeSet<u32>>::new();
    for entry in table.chunks_exact(12) {
        let begin = u32::from_le_bytes(entry[..4].try_into().unwrap());
        let end = u32::from_le_bytes(entry[4..8].try_into().unwrap());
        let Some(code) = u64::from(begin).checked_sub(text_rva).zip(u64::from(end).checked_sub(text_rva))
            .and_then(|(start, end)| text.data.get(start as usize..end as usize)) else { continue };
        if let Some(hash) = native_hash(code, u64::from(begin)) {
            mappings.entry(hash).or_default().insert(begin);
        }
    }

    let ambiguous = mappings.values().filter(|rvas| rvas.len() != 1).count();
    eprintln!("{} unique native stubs, {ambiguous} ambiguous hashes", mappings.len() - ambiguous);
    if select.is_empty() {
        for (hash, rvas) in mappings {
            if rvas.len() == 1 {
                println!("{hash:#018x}\t{:#010x}", rvas.first().unwrap());
            }
        }
    } else {
        for hash in select {
            let rvas = mappings.get(&hash).ok_or_else(|| format!("no confirmed stub shape for {hash:#018x}"))?;
            if rvas.len() != 1 {
                return Err(format!("multiple matching stubs for {hash:#018x}: {rvas:x?}"));
            }
            println!("{hash:#018x}\t{:#010x}", rvas.first().unwrap());
        }
    }
    Ok(())
}

fn native_hash(code: &[u8], start: u64) -> Option<u64> {
    let mut instructions = Decoder::with_ip(64, &code[..code.len().min(64)], start, DecoderOptions::NONE).into_iter();
    let check = instructions.find(|i| {
        i.mnemonic() == Mnemonic::Cmp && i.op0_kind() == OpKind::Memory && i.memory_base() == Register::RCX
            && i.memory_index() == Register::None && i.memory_displacement64() == 16
            && i.memory_size() == MemorySize::UInt32
            && i.op1_kind() == OpKind::Immediate8to32 && i.immediate8to32() == 0
    })?;
    let branch = instructions.take_while(|i| i.ip() < check.next_ip() + 16)
        .find(|i| i.flow_control() != FlowControl::Next || i.rflags_modified() != 0)?;
    if branch.mnemonic() != Mnemonic::Js {
        return None;
    }
    let diagnostic = branch.near_branch_target();
    if diagnostic <= branch.next_ip() {
        return None;
    }
    let tail = code.get(usize::try_from(diagnostic.checked_sub(start)?).ok()?..)?;
    let mut diagnostic_path = Decoder::with_ip(64, tail, diagnostic, DecoderOptions::NONE).into_iter();
    let arguments = diagnostic_path.next()?;
    let hash = diagnostic_path.next()?;
    let write = diagnostic_path.next()?;
    let resume = diagnostic_path.next()?;
    if arguments.mnemonic() != Mnemonic::Mov || arguments.op0_kind() != OpKind::Register
        || !memory_at(&arguments, 1, arguments.memory_base()) || arguments.memory_base() == Register::None
        || hash.mnemonic() != Mnemonic::Mov || hash.op0_kind() != OpKind::Register || hash.op1_kind() != OpKind::Immediate64
        || write.mnemonic() != Mnemonic::Mov || !memory_at(&write, 0, arguments.op0_register())
        || write.op1_kind() != OpKind::Register || write.op1_register() != hash.op0_register()
        || !resume.is_jmp_short_or_near() || !(branch.next_ip()..diagnostic).contains(&resume.near_branch_target())
    {
        return None;
    }
    let hash = hash.immediate64();
    (hash > u64::from(u32::MAX)).then_some(hash)
}

fn memory_at(instruction: &Instruction, operand: u32, base: Register) -> bool {
    instruction.op_kind(operand) == OpKind::Memory && instruction.memory_base() == base
        && instruction.memory_index() == Register::None && instruction.memory_displacement64() == 0
        && instruction.memory_size() == MemorySize::UInt64
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recognizes_only_an_in_range_branch_that_writes_the_hash_and_rejoins_the_body() {
        let mut stub = [
            0x83, 0x79, 0x10, 0x00, // cmp dword ptr [rcx+16], 0
            0x78, 0x02, // js diagnostic
            0x90, 0xc3, // normal path
            0x48, 0x8b, 0x11, // mov rdx, [rcx]
            0x49, 0xb8, 0x78, 0x56, 0x34, 0x12, 0xff, 0xee, 0xdd, 0xcc, // mov r8, hash
            0x4c, 0x89, 0x02, // mov [rdx], r8
            0xeb, 0xec, // jmp normal path
        ];
        let base = 0x1500;
        assert_eq!(native_hash(&stub, base), Some(0xccdd_eeff_1234_5678));
        assert_eq!(native_hash(&stub[..24], base), None);
        stub[23] = 0x01; // Write to [rcx] instead of the argument buffer.
        assert_eq!(native_hash(&stub, base), None);
    }
}
