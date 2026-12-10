//! Shared rules for predicting and validating a player hit.

use std::time::Duration;

use crate::proto::UNARMED_HASH;

pub const SHOT_INTERVAL: Duration = Duration::from_millis(120);

pub fn base_damage_for_weapon(hash: u32) -> f32 {
    match hash {
        0 | UNARMED_HASH => 10.0,
        0x1d07_3a89 | 0x05fc_3c11 => 45.0,
        0xbfef_ff6d | 0x83bf_0278 => 24.0,
        _ => 20.0,
    }
}

/// Closest peer within the aim cone. Heading is in radians in the game's
/// Z-up coordinate system, where heading zero points along positive Y.
pub fn aimed_target(
    from: [f32; 3],
    heading: f32,
    candidates: impl IntoIterator<Item = (u16, [f32; 3])>,
) -> Option<u16> {
    let (sin, cos) = heading.sin_cos();
    let mut best: Option<(f32, u16)> = None;
    for (id, position) in candidates {
        let dx = position[0] - from[0];
        let dy = position[1] - from[1];
        let dz = (position[2] - from[2]).abs();
        let distance_sq = dx * dx + dy * dy;
        if !(0.25..=45.0 * 45.0).contains(&distance_sq) || dz > 3.5 {
            continue;
        }
        let dot = (-dx * sin + dy * cos) / distance_sq.sqrt();
        if dot >= 0.94 && best.is_none_or(|entry| (distance_sq, id) < entry) {
            best = Some((distance_sq, id));
        }
    }
    best.map(|(_, id)| id)
}
