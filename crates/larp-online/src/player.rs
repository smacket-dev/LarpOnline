//! M1: the local player's position, read once a second and logged.
//!
//! Reads go through `ReadProcessMemory` on our own process, so a chain that
//! goes stale (a freed object, a null) fails the read instead of faulting.
//! Reading from this thread is safe enough for logging; writing to the game
//! will need the game-thread tick (M1's second half).

use std::time::Duration;

use windows_sys::Win32::System::Diagnostics::Debug::ReadProcessMemory;
use windows_sys::Win32::System::Threading::GetCurrentProcess;

use crate::builds::Player;
use crate::log;

pub fn read<const N: usize>(addr: u64) -> Option<[u8; N]> {
    let mut buf = [0u8; N];
    read_into(addr, &mut buf).then_some(buf)
}

/// Reads one bounded region of the current process.
pub(crate) fn read_into(addr: u64, buf: &mut [u8]) -> bool {
    let mut got = 0usize;
    // SAFETY: the buffer's length is passed; a bad address fails the call.
    let ok = unsafe { ReadProcessMemory(GetCurrentProcess(), addr as *const _, buf.as_mut_ptr().cast(), buf.len(), &mut got) };
    ok != 0 && got == buf.len()
}

pub fn qword(addr: u64) -> Option<u64> {
    read::<8>(addr).map(u64::from_le_bytes)
}

/// Follows one chain from `base`; the pointer it ends at.
pub fn follow(base: u64, chain: &[u64], qword: impl Fn(u64) -> Option<u64>) -> Option<u64> {
    let (&rva, offsets) = chain.split_first()?;
    let mut at = base + rva;
    for off in offsets {
        at = qword(at)?.checked_add(*off)?;
    }
    qword(at).filter(|&p| p != 0)
}

/// The local player's ped, and which chain found it.
pub fn ped(base: u64, player: &Player) -> Option<(u64, usize)> {
    player.ped_chains.iter().enumerate().find_map(|(i, chain)| {
        let ped = follow(base, chain, qword)?;
        (qword(ped)? == base + player.ped_vtable).then_some((ped, i))
    })
}

/// The size of the engine's position cells: a transform holds the cell
/// (x and y, as i16 in the 4th lane) and the offset within it.
pub const CELL: f32 = 32.0;

/// A transform's position block (`+0x80` in a ped): local x, y, z and the
/// packed cell, to world coordinates.
pub fn unpack(block: [u8; 16]) -> [f32; 3] {
    let f = |o: usize| f32::from_le_bytes(block[o..o + 4].try_into().unwrap());
    let cx = i16::from_le_bytes([block[12], block[13]]) as f32;
    let cy = i16::from_le_bytes([block[14], block[15]]) as f32;
    [f(0) + cx * CELL, f(4) + cy * CELL, f(8)]
}

/// World coordinates to a position block (nearest cell).
pub fn pack(world: [f32; 3]) -> [u8; 16] {
    let cx = (world[0] / CELL).round();
    let cy = (world[1] / CELL).round();
    let mut b = [0u8; 16];
    b[0..4].copy_from_slice(&(world[0] - cx * CELL).to_le_bytes());
    b[4..8].copy_from_slice(&(world[1] - cy * CELL).to_le_bytes());
    b[8..12].copy_from_slice(&world[2].to_le_bytes());
    b[12..14].copy_from_slice(&(cx as i16).to_le_bytes());
    b[14..16].copy_from_slice(&(cy as i16).to_le_bytes());
    b
}

/// A transform at world `world` facing `heading` (radians from +x, toward
/// +y), upright: rows right, forward, up, then the position block. The
/// game's rows have the same order (forward is the second).
pub fn matrix(world: [f32; 3], heading: f32) -> [u8; 64] {
    let (s, c) = heading.sin_cos();
    let rows = [[s, -c, 0.0, 0.0], [c, s, 0.0, 0.0], [0.0, 0.0, 1.0, 0.0]];
    let mut m = [0u8; 64];
    for (r, row) in rows.iter().enumerate() {
        for (i, v) in row.iter().enumerate() {
            m[r * 16 + i * 4..][..4].copy_from_slice(&v.to_le_bytes());
        }
    }
    m[48..].copy_from_slice(&pack(world));
    m
}

fn normalize_quat(q: [f32; 4]) -> [f32; 4] {
    let n2 = q.iter().map(|v| v * v).sum::<f32>();
    if !n2.is_finite() || n2 < 1e-12 {
        return [0.0, 0.0, 0.0, 1.0];
    }
    let inv = n2.sqrt().recip();
    [q[0] * inv, q[1] * inv, q[2] * inv, q[3] * inv]
}

/// Converts a 64-byte entity matrix (`+0x50`) into a unit quaternion `[x, y, z, w]`.
pub fn matrix_to_quat(m: &[u8; 64]) -> [f32; 4] {
    let f = |r: usize, c: usize| f32::from_le_bytes(m[r * 16 + c * 4..][..4].try_into().unwrap());
    let (m00, m01, m02) = (f(0, 0), f(0, 1), f(0, 2));
    let (m10, m11, m12) = (f(1, 0), f(1, 1), f(1, 2));
    let (m20, m21, m22) = (f(2, 0), f(2, 1), f(2, 2));
    let tr = m00 + m11 + m22;
    let q = if tr > 0.0 {
        let s = (tr + 1.0).sqrt() * 2.0;
        [(m12 - m21) / s, (m20 - m02) / s, (m01 - m10) / s, 0.25 * s]
    } else if m00 > m11 && m00 > m22 {
        let s = (1.0 + m00 - m11 - m22).sqrt() * 2.0;
        [0.25 * s, (m01 + m10) / s, (m02 + m20) / s, (m12 - m21) / s]
    } else if m11 > m22 {
        let s = (1.0 + m11 - m00 - m22).sqrt() * 2.0;
        [(m01 + m10) / s, 0.25 * s, (m12 + m21) / s, (m20 - m02) / s]
    } else {
        let s = (1.0 + m22 - m00 - m11).sqrt() * 2.0;
        [(m02 + m20) / s, (m12 + m21) / s, 0.25 * s, (m01 - m10) / s]
    };
    normalize_quat(q)
}

/// Converts a unit quaternion `[x, y, z, w]` and world position into a 64-byte entity matrix.
pub fn quat_to_matrix(q: [f32; 4], world: [f32; 3]) -> [u8; 64] {
    let [x, y, z, w] = normalize_quat(q);
    let rows = [
        [1.0 - 2.0 * (y * y + z * z), 2.0 * (x * y + w * z), 2.0 * (x * z - w * y), 0.0],
        [2.0 * (x * y - w * z), 1.0 - 2.0 * (x * x + z * z), 2.0 * (y * z + w * x), 0.0],
        [2.0 * (x * z + w * y), 2.0 * (y * z - w * x), 1.0 - 2.0 * (x * x + y * y), 0.0],
    ];
    let mut m = [0u8; 64];
    for (r, row) in rows.iter().enumerate() {
        for (i, v) in row.iter().enumerate() {
            m[r * 16 + i * 4..][..4].copy_from_slice(&v.to_le_bytes());
        }
    }
    m[48..].copy_from_slice(&pack(world));
    m
}

/// Heading (radians, forward = row 1) implied by a quaternion `[x, y, z, w]`.
pub fn heading_from_quat(q: [f32; 4]) -> f32 {
    let [x, y, z, w] = normalize_quat(q);
    let fx = 2.0 * (x * y - w * z);
    let fy = 1.0 - 2.0 * (x * x + z * z);
    fy.atan2(fx)
}

/// Where `ped` faces: its forward row (+0x60), as [`matrix`] takes it.
pub fn heading(ped: u64) -> Option<f32> {
    let b = read::<8>(ped + 0x60)?;
    let (x, y) = (f32::from_le_bytes(b[..4].try_into().unwrap()), f32::from_le_bytes(b[4..].try_into().unwrap()));
    (x.is_finite() && y.is_finite() && (x != 0.0 || y != 0.0)).then(|| y.atan2(x))
}

/// Offset of the position block in a ped.
pub const BLOCK: u64 = 0x80;

/// The ped's authoritative position (from its position block).
pub fn block(ped: u64) -> Option<[f32; 3]> {
    read::<16>(ped + BLOCK).map(unpack)
}

/// The player's position, the ped and the chain that found it.
pub fn position(base: u64, player: &Player) -> Option<([f32; 3], u64, usize)> {
    let (ped, chain) = ped(base, player)?;
    let b = read::<12>(ped + player.position)?;
    let v = [0, 4, 8].map(|o| f32::from_le_bytes(b[o..o + 4].try_into().unwrap()));
    // While the world loads, the chain can reach a placeholder ped at the
    // origin: not the player yet.
    let placed = v.iter().all(|f| f.is_finite()) && (v[0].abs() > 1.0 || v[1].abs() > 1.0);
    placed.then_some((v, ped, chain))
}

/// Moves smaller than this (idle animation sway) are not logged.
const LOG_STEP: f32 = 0.1;

fn distance(a: [f32; 3], b: [f32; 3]) -> f32 {
    a.iter().zip(b).map(|(a, b)| (a - b).powi(2)).sum::<f32>().sqrt()
}

/// Logs the player's position once a second while it moves, and any
/// change of ped or chain.
pub fn run(base: u64, player: Player) {
    let mut last: Option<([f32; 3], u64, usize)> = None;
    let mut missing = false;
    loop {
        match position(base, &player) {
            Some((v, ped, chain)) => {
                let new_ped = last.is_none_or(|l| l.1 != ped || l.2 != chain);
                if new_ped {
                    log::line(&format!("player ped at {ped:#x} (chain {chain})"));
                }
                if new_ped || last.is_none_or(|l| distance(l.0, v) >= LOG_STEP) {
                    log::line(&format!("player at {:.2} {:.2} {:.2}", v[0], v[1], v[2]));
                    last = Some((v, ped, chain));
                }
                missing = false;
            }
            None if !missing => {
                log::line("player not found (loading?)");
                missing = true;
                last = None;
            }
            None => {}
        }
        std::thread::sleep(Duration::from_secs(1));
    }
}

#[cfg(test)]
mod tests {
    use super::{follow, matrix, unpack};

    #[test]
    fn follows_chains() {
        // A tiny fake memory: base 0x1000.
        let mem = |a: u64| match a {
            0x1010 => Some(0x2000),
            0x2008 => Some(0x3000),
            0x3018 => Some(0x4000),
            0x1020 => Some(0),
            _ => None,
        };
        assert_eq!(follow(0x1000, &[0x10], mem), Some(0x2000));
        assert_eq!(follow(0x1000, &[0x10, 0x8, 0x18], mem), Some(0x4000));
        assert_eq!(follow(0x1000, &[0x10, 0x10], mem), None);
        assert_eq!(follow(0x1000, &[0x20], mem), None);
        assert_eq!(follow(0x1000, &[], mem), None);
    }

    #[test]
    fn matrix_faces_its_heading() {
        let m = matrix([100.0, -40.0, 5.0], std::f32::consts::FRAC_PI_2);
        let row = |r: usize| [0, 1, 2].map(|i| f32::from_le_bytes(m[r * 16 + i * 4..][..4].try_into().unwrap()));
        let close = |a: [f32; 3], b: [f32; 3]| a.iter().zip(b).all(|(x, y)| (x - y).abs() < 1e-6);
        assert!(close(row(1), [0.0, 1.0, 0.0]), "forward is +y");
        assert!(close(row(0), [1.0, 0.0, 0.0]), "right is +x");
        assert!(close(row(2), [0.0, 0.0, 1.0]));
        let mut block = [0u8; 16];
        block.copy_from_slice(&m[48..]);
        assert!(close(unpack(block), [100.0, -40.0, 5.0]));
    }

    #[test]
    fn quat_and_matrix_round_trip() {
        use super::{heading_from_quat, matrix_to_quat, quat_to_matrix};
        for h in [0.0f32, 0.7, std::f32::consts::FRAC_PI_2, -2.1] {
            let m = matrix([10.0, -20.0, 3.0], h);
            let q = matrix_to_quat(&m);
            let m2 = quat_to_matrix(q, [10.0, -20.0, 3.0]);
            for i in 0..12 {
                let a = f32::from_le_bytes(m[i * 4..][..4].try_into().unwrap());
                let b = f32::from_le_bytes(m2[i * 4..][..4].try_into().unwrap());
                assert!((a - b).abs() < 1e-5, "h={h} i={i} a={a} b={b}");
            }
            assert!((heading_from_quat(q) - h).abs() < 1e-5);
        }
    }

    #[test]
    fn cells() {
        use super::{pack, unpack};
        // Seen in game: local (2.272, 7.064), cell word 0x006dff59, world (-5341.728, 3495.064).
        let mut b = [0u8; 16];
        b[0..4].copy_from_slice(&2.272f32.to_le_bytes());
        b[4..8].copy_from_slice(&7.064f32.to_le_bytes());
        b[8..12].copy_from_slice(&66.5f32.to_le_bytes());
        b[12..16].copy_from_slice(&0x006dff59u32.to_le_bytes());
        let w = unpack(b);
        assert!((w[0] + 5341.728).abs() < 0.01 && (w[1] - 3495.064).abs() < 0.01, "{w:?}");
        assert_eq!(&pack(w)[12..], &b[12..]);
        let back = unpack(pack([-6727.555, 4202.27, 2.0]));
        assert!((back[0] + 6727.555).abs() < 0.01 && (back[1] - 4202.27).abs() < 0.01);
        assert_eq!(u32::from_le_bytes(pack([-6727.555, 4202.27, 2.0])[12..].try_into().unwrap()), 0x0083ff2e);
    }
}
