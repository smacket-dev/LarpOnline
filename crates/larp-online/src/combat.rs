//! M6: weapon, aim/fire, and health/damage sync on the game thread.
//!
//! Reads the local ped's equipped weapon hash (`comp 0x4b + 0x1410`) and
//! health (`comp 0x18 -> +0x20 -> +0x68 -> +0x40`), replicates peer weapon/
//! health state onto stand-in puppets, detects aimed shots toward remote
//! players, and applies relayed [`Hit`] damage on the game thread.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

use larp_online_net::combat::{SHOT_INTERVAL, aimed_target, base_damage_for_weapon};
use larp_online_net::proto::{COMBAT_AIM, COMBAT_FIRE, UNARMED_HASH};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_LBUTTON, VK_RBUTTON};

use crate::builds::Player;
use crate::online::PeerView;
use crate::log;
use crate::player::{qword, read};

type HealthCompFn = unsafe extern "system" fn(u32) -> u64;
type WeaponCompFn = unsafe extern "system" fn(u32) -> u64;
type EquippedWeaponFn = unsafe extern "system" fn(u64, u32) -> u32;

static PED_HEALTH_COMP: OnceLock<u64> = OnceLock::new();
static PED_WEAPON_COMP: OnceLock<u64> = OnceLock::new();
static PED_EQUIPPED_WEAPON: OnceLock<u64> = OnceLock::new();

#[derive(Default)]
struct CombatState {
    pending_damage: f32,
    prev_firing: bool,
    last_shot_at: Option<Instant>,
}

static STATE: Mutex<CombatState> = Mutex::new(CombatState {
    pending_damage: 0.0,
    prev_firing: false,
    last_shot_at: None,
});

static READY: AtomicBool = AtomicBool::new(false);

pub fn init(base: u64, player: &Player) {
    crate::experiment::check_fn(
        base,
        player.ped_health_comp,
        player.ped_health_comp_entry,
        &PED_HEALTH_COMP,
        "ped-health-comp",
    );
    crate::experiment::check_fn(
        base,
        player.ped_weapon_comp,
        player.ped_weapon_comp_entry,
        &PED_WEAPON_COMP,
        "ped-weapon-comp",
    );
    crate::experiment::check_fn(
        base,
        player.ped_equipped_weapon,
        player.ped_equipped_weapon_entry,
        &PED_EQUIPPED_WEAPON,
        "ped-equipped-weapon",
    );
    READY.store(true, Ordering::Release);
}

pub fn weapon_label(hash: u32) -> String {
    match hash {
        0 | UNARMED_HASH => "Unarmed".into(),
        0x1b06_d571 => "Pistol".into(),
        0x5ef9_fec4 => "Combat Pistol".into(),
        0x2be6_766b => "SMG".into(),
        0xbfef_ff6d => "Assault Rifle".into(),
        0x83bf_0278 => "Carbine Rifle".into(),
        0x1d07_3a89 => "Pump Shotgun".into(),
        0x05fc_3c11 => "Sniper Rifle".into(),
        other => format!("{other:#010x}"),
    }
}

fn read_u32(addr: u64) -> Option<u32> {
    read::<4>(addr).map(u32::from_le_bytes)
}

fn read_f32(addr: u64) -> Option<f32> {
    read::<4>(addr).map(f32::from_le_bytes)
}

fn health_block(ped_comp: u64) -> Option<u64> {
    let f = *PED_HEALTH_COMP.get()?;
    let ped_h = read_u32(ped_comp + 0x9c)?;
    // SAFETY: game thread only, verified entry bytes.
    let comp = unsafe { std::mem::transmute::<u64, HealthCompFn>(f)(ped_h) };
    if comp == 0 {
        return None;
    }
    let mgr = qword(comp + 0x20)?;
    if mgr == 0 {
        return None;
    }
    let blk = qword(mgr + 0x68)?;
    (blk != 0).then_some(blk)
}

pub fn read_ped_health(ped_comp: u64) -> Option<(f32, f32)> {
    let blk = health_block(ped_comp)?;
    let max_hp = read_f32(blk + 0x38).filter(|v| v.is_finite() && *v > 0.0)?;
    let cur_hp = read_f32(blk + 0x40).filter(|v| v.is_finite())?;
    Some((cur_hp.max(0.0), max_hp))
}

pub fn write_ped_health(ped_comp: u64, hp: f32) -> bool {
    let Some(blk) = health_block(ped_comp) else { return false };
    let max_hp = read_f32(blk + 0x38).filter(|v| v.is_finite() && *v > 0.0).unwrap_or(200.0);
    let clamped = hp.clamp(0.0, max_hp.max(200.0));
    // SAFETY: game thread only, validated live health block pointer.
    unsafe { std::ptr::write((blk + 0x40) as *mut f32, clamped) };
    true
}

pub fn read_ped_weapon(ped_comp: u64) -> u32 {
    let (Some(&wc_fn), Some(&eq_fn)) = (PED_WEAPON_COMP.get(), PED_EQUIPPED_WEAPON.get()) else {
        return UNARMED_HASH;
    };
    let Some(ped_h) = read_u32(ped_comp + 0x9c) else {
        return UNARMED_HASH;
    };
    // SAFETY: game thread only, verified entry bytes.
    let wcomp = unsafe { std::mem::transmute::<u64, WeaponCompFn>(wc_fn)(ped_h) };
    if wcomp == 0 {
        return UNARMED_HASH;
    }
    // SAFETY: game thread only, verified entry bytes on live weapon component.
    let hash = unsafe { std::mem::transmute::<u64, EquippedWeaponFn>(eq_fn)(wcomp + 0x1410, 0) };
    if hash == 0 { UNARMED_HASH } else { hash }
}

pub fn on_hit_received(attacker: u16, target: u16, weapon: u32, amount: f32) {
    if !amount.is_finite() || amount <= 0.0 {
        return;
    }
    let wname = weapon_label(weapon);
    if target == crate::online::my_id() && target != 0 {
        STATE.lock().unwrap_or_else(|e| e.into_inner()).pending_damage += amount;
        log::line(&format!("combat: hit by player {attacker} ({wname}) for {amount:.1} dmg"));
        crate::overlay::push_notice(&format!("-{amount:.0} HP ({wname} from #{attacker})"));
    } else {
        log::line(&format!("combat: player {attacker} hit player {target} ({wname}) for {amount:.1}"));
    }
}

/// Checks if a shooter at `from` facing `heading` (radians, Z-up GTA basis:
/// forward `(-sin(h), cos(h))`) is aiming within range & cone of `target`.
pub fn aimed_target_hit(from: [f32; 3], heading: f32, peers: &[PeerView]) -> Option<u16> {
    aimed_target(from, heading, peers.iter().filter(|p| p.health > 0.0).map(|p| (p.id, p.position)))
}

pub fn on_tick(ped: u64, position: [f32; 3], heading: f32, peers: &[PeerView], online: bool) -> (u32, f32, u8) {
    if !READY.load(Ordering::Acquire) {
        return (UNARMED_HASH, 100.0, 0);
    }
    let Some(ped_comp) = qword(ped + 0x48) else {
        return (UNARMED_HASH, 100.0, 0);
    };

    let dmg = {
        let mut st = STATE.lock().unwrap_or_else(|e| e.into_inner());
        let dmg = st.pending_damage;
        st.pending_damage = 0.0;
        dmg
    };
    if dmg > 0.0
        && let Some((cur, _)) = read_ped_health(ped_comp)
    {
        let next = (cur - dmg).max(0.0);
        write_ped_health(ped_comp, next);
    }

    let (hp, max_hp) = read_ped_health(ped_comp).unwrap_or((100.0, 100.0));
    let weapon = read_ped_weapon(ped_comp);
    let wname = weapon_label(weapon);
    crate::overlay::set_combat_status(hp, max_hp, &wname);

    let active_focus = crate::overlay::game_focused_and_no_chat();
    let (aiming, firing) = if active_focus {
        // SAFETY: side-effect-free key state query.
        unsafe { ((GetAsyncKeyState(VK_RBUTTON as i32) as u16 & 0x8000) != 0, (GetAsyncKeyState(VK_LBUTTON as i32) as u16 & 0x8000) != 0) }
    } else {
        (false, false)
    };

    if online {
        let should_fire_hit = {
            let mut st = STATE.lock().unwrap_or_else(|e| e.into_inner());
            let rising = firing && !st.prev_firing;
            st.prev_firing = firing;
            rising && st.last_shot_at.is_none_or(|t| t.elapsed() >= SHOT_INTERVAL)
        };
        if should_fire_hit && let Some(target_id) = aimed_target_hit(position, heading, peers) {
            STATE.lock().unwrap_or_else(|e| e.into_inner()).last_shot_at = Some(Instant::now());
            let amount = base_damage_for_weapon(weapon);
            crate::online::send_hit(target_id, weapon, amount);
        }
    }

    let mut flags = 0u8;
    if aiming {
        flags |= COMBAT_AIM;
    }
    if firing {
        flags |= COMBAT_FIRE;
    }
    (weapon, hp, flags)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn aim_cone_detects_target_in_front() {
        let shooter = [0.0, 0.0, 10.0];
        let peers = vec![
            PeerView {
                id: 1,
                position: [-15.0, 0.0, 10.0],
                heading: 0.0,
                speed: 0.0,
                model: None,
                weapon: UNARMED_HASH,
                health: 100.0,
                combat_flags: 0,
                vehicle: None,
            },
            PeerView {
                id: 2,
                position: [0.0, 12.0, 10.0],
                heading: 0.0,
                speed: 0.0,
                model: None,
                weapon: UNARMED_HASH,
                health: 100.0,
                combat_flags: 0,
                vehicle: None,
            },
        ];
        // Heading 0 -> forward +Y -> matches peer #2 at (0, 12).
        assert_eq!(aimed_target_hit(shooter, 0.0, &peers), Some(2));
        // Heading +pi/2 -> forward -X -> matches peer #1 at (-15, 0).
        assert_eq!(aimed_target_hit(shooter, std::f32::consts::FRAC_PI_2, &peers), Some(1));
        // Heading pi -> forward -Y -> matches neither.
        assert_eq!(aimed_target_hit(shooter, std::f32::consts::PI, &peers), None);
    }

    #[test]
    fn weapon_labels_format_known_and_hex() {
        assert_eq!(weapon_label(UNARMED_HASH), "Unarmed");
        assert_eq!(weapon_label(0x1b06_d571), "Pistol");
        assert_eq!(weapon_label(0xdead_beef), "0xdeadbeef");
    }
}
