//! M5: synchronized world time of day (`CClock` + mirror) and weather (`CWeather`).
//!
//! Reads and writes happen strictly on the game thread (`on_tick`). Incoming
//! [`WorldState`] updates from the relay are queued here and applied cleanly.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use larp_online_net::proto::WorldState;

use crate::builds::Player;
use crate::log;
use crate::player::{qword, read};

type ForceWeatherFn = unsafe extern "system" fn(u32, u32);

static CLOCK_ADDR: OnceLock<u64> = OnceLock::new();
static CLOCK_MIRROR_ADDR: OnceLock<u64> = OnceLock::new();
static WEATHER_ADDR: OnceLock<u64> = OnceLock::new();
static FORCE_WEATHER: OnceLock<u64> = OnceLock::new();

#[derive(Default)]
struct SyncState {
    connected_at: Option<Instant>,
    world_received: bool,
    initial_pushed: bool,
    synced: Option<WorldState>,
    pending_local: Option<(Option<u8>, Option<u8>, Option<u32>)>,
    last_weather_apply: Option<Instant>,
    last_logged_world: Option<WorldState>,
    clear_weather: bool,
    mission_pause: bool,
}

static STATE: Mutex<SyncState> = Mutex::new(SyncState {
    connected_at: None,
    world_received: false,
    initial_pushed: false,
    synced: None,
    pending_local: None,
    last_weather_apply: None,
    last_logged_world: None,
    clear_weather: false,
    mission_pause: false,
});

static READY: AtomicBool = AtomicBool::new(false);

pub const WEATHERS: &[(&str, u32)] = &[
    ("EXTRASUNNY", 0x97aa_0a79),
    ("CLEAR", 0x36a8_3d84),
    ("CLOUDS", 0x30fd_af5c),
    ("SMOG", 0x10dc_f4b5),
    ("FOGGY", 0xae73_7644),
    ("OVERCAST", 0xbb89_8d2d),
    ("RAIN", 0x54a6_9840),
    ("THUNDER", 0xb677_829f),
    ("CLEARING", 0x6db1_a50d),
    ("NEUTRAL", 0xa4ca_1326),
    ("SNOW", 0xefb6_eff6),
    ("BLIZZARD", 0x27ea_2814),
    ("SNOWLIGHT", 0x23fb_812b),
    ("XMAS", 0xaac9_c895),
    ("HALLOWEEN", 0xc91a_3202),
    ("SUNNY", 0x614a_1f91),
    ("SUNNY_WINDY", 0x8f22_734a),
    ("DRIZZLE", 0x995c_7f44),
    ("STORM", 0xf462_a809),
    ("HURRICANE", 0x320d_0951),
    ("LIGHT_RAIN", 0xc47a_9a63),
    ("HEAVY_RAIN", 0x09f8_f70c),
];

pub fn init(base: u64, player: &Player) {
    CLOCK_ADDR.get_or_init(|| base + player.clock);
    CLOCK_MIRROR_ADDR.get_or_init(|| base + player.clock_mirror);
    WEATHER_ADDR.get_or_init(|| base + player.weather_state);
    crate::experiment::check_fn(
        base,
        player.force_weather,
        player.force_weather_entry,
        &FORCE_WEATHER,
        "force-weather",
    );
    READY.store(true, Ordering::Release);
}

pub fn joaat(name: &str) -> u32 {
    let mut h = 0u32;
    for b in name.bytes() {
        h = h.wrapping_add(u32::from(b.to_ascii_lowercase()));
        h = h.wrapping_add(h << 10);
        h ^= h >> 6;
    }
    h = h.wrapping_add(h << 3);
    h ^= h >> 11;
    h = h.wrapping_add(h << 15);
    h
}

pub fn parse_weather(text: &str) -> Option<u32> {
    let s = text.trim();
    if s.is_empty() {
        return None;
    }
    if let Some(hex) = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
        return u32::from_str_radix(hex, 16).ok();
    }
    for &(name, hash) in WEATHERS {
        if name.eq_ignore_ascii_case(s) {
            return Some(hash);
        }
    }
    Some(joaat(s))
}

pub fn weather_label(hash: u32) -> String {
    if hash == 0 {
        return "auto".into();
    }
    for &(name, h) in WEATHERS {
        if h == hash {
            return name.to_owned();
        }
    }
    format!("{hash:#010x}")
}

fn read_u32(addr: u64) -> Option<u32> {
    read::<4>(addr).map(u32::from_le_bytes)
}

pub fn read_clock() -> Option<(u8, u8)> {
    let clk = *CLOCK_ADDR.get()?;
    let h = read_u32(clk + 0x18)?;
    let m = read_u32(clk + 0x1c)?;
    (h < 24 && m < 60).then_some((h as u8, m as u8))
}

pub fn write_clock(hour: u8, minute: u8) -> bool {
    if hour >= 24 || minute >= 60 {
        return false;
    }
    let (Some(&clk), Some(&mir)) = (CLOCK_ADDR.get(), CLOCK_MIRROR_ADDR.get()) else {
        return false;
    };
    let h = u32::from(hour);
    let m = u32::from(minute);
    let total = h * 60 + m;
    let hf = h as f32 + m as f32 / 60.0;
    // SAFETY: game thread only, valid .data globals.
    unsafe {
        std::ptr::write((clk + 0x18) as *mut u32, h);
        std::ptr::write((clk + 0x1c) as *mut u32, m);
        std::ptr::write((clk + 0x20) as *mut u32, 0);
        std::ptr::write((clk + 0x28) as *mut u32, total);
        std::ptr::write((clk + 0x2c) as *mut f32, hf);
        std::ptr::write((mir + 0x00) as *mut u32, h);
        std::ptr::write((mir + 0x04) as *mut u32, m);
        std::ptr::write((mir + 0x08) as *mut u32, 0);
    }
    true
}

pub fn read_weather() -> Option<u32> {
    let base = *WEATHER_ADDR.get()?;
    let count = read_u32(base)?.min(256);
    let idx = read_u32(base + 0x314)?;
    if idx >= count {
        return None;
    }
    let entries = qword(base + 0x38)?;
    if entries == 0 {
        return None;
    }
    read_u32(entries + u64::from(idx) * 0x38)
}

fn find_weather_index(hash: u32) -> Option<u32> {
    let base = *WEATHER_ADDR.get()?;
    let count = read_u32(base)?.min(256);
    let entries = qword(base + 0x38)?;
    if entries == 0 {
        return None;
    }
    for i in 0..count {
        if read_u32(entries + u64::from(i) * 0x38) == Some(hash) {
            return Some(i);
        }
    }
    None
}

pub fn write_weather(hash: u32) -> bool {
    if hash == 0 {
        return false;
    }
    let Some(idx) = find_weather_index(hash) else {
        return false;
    };
    let Some(&f) = FORCE_WEATHER.get() else {
        return false;
    };
    // SAFETY: game thread only, entry bytes verified, `idx < count`.
    unsafe { std::mem::transmute::<u64, ForceWeatherFn>(f)(idx, 1) };
    true
}

fn clear_weather_persist() {
    if let Some(&base) = WEATHER_ADDR.get() {
        // SAFETY: valid .data byte for `persist`.
        unsafe { std::ptr::write((base + 0x32c) as *mut u8, 0) };
    }
}

pub fn current_world() -> WorldState {
    let (hour, minute) = read_clock().unwrap_or((12, 0));
    let weather = read_weather().unwrap_or(0);
    WorldState { hour, minute, weather }
}

pub fn on_connected() {
    let mut s = STATE.lock().unwrap_or_else(|e| e.into_inner());
    s.connected_at = Some(Instant::now());
    s.world_received = false;
    s.initial_pushed = false;
    s.last_weather_apply = None;
}

pub fn on_disconnected() {
    let mut s = STATE.lock().unwrap_or_else(|e| e.into_inner());
    s.connected_at = None;
    s.world_received = false;
    s.initial_pushed = false;
    s.synced = None;
    s.last_weather_apply = None;
    s.last_logged_world = None;
    s.clear_weather = true;
}

pub fn on_remote_world(world: WorldState) {
    let mut s = STATE.lock().unwrap_or_else(|e| e.into_inner());
    s.world_received = true;
    s.synced = Some(world);
    s.last_weather_apply = None;
    crate::overlay::set_world_status(world.hour, world.minute, &weather_label(world.weather));
}

pub fn request_change(hour: Option<u8>, minute: Option<u8>, weather: Option<u32>) {
    let mut s = STATE.lock().unwrap_or_else(|e| e.into_inner());
    s.pending_local = Some((hour, minute, weather));
}

pub fn on_tick(online: bool) {
    if !READY.load(Ordering::Acquire) {
        return;
    }

    if online && crate::online::local_prologue_active() {
        let mut s = STATE.lock().unwrap_or_else(|e| e.into_inner());
        if !s.mission_pause {
            clear_weather_persist();
            s.mission_pause = true;
            log::line("world: paused free-roam clock and weather sync during the native prologue");
        }
        return;
    }

    let (pending, mut synced, push_initial, clear_weather) = {
        let mut s = STATE.lock().unwrap_or_else(|e| e.into_inner());
        s.mission_pause = false;
        let pending = s.pending_local.take();
        let push_initial = online
            && !s.world_received
            && !s.initial_pushed
            && s.connected_at.is_some_and(|t| t.elapsed() >= Duration::from_millis(600));
        if push_initial {
            s.initial_pushed = true;
        }
        (pending, s.synced, push_initial, std::mem::take(&mut s.clear_weather))
    };

    if clear_weather {
        clear_weather_persist();
    }

    if let Some((h, m, w)) = pending {
        let (cur_h, cur_m) = read_clock().unwrap_or((12, 0));
        let cur_w = read_weather().unwrap_or(0);
        let next = WorldState {
            hour: h.unwrap_or(cur_h),
            minute: m.unwrap_or(cur_m),
            weather: w.unwrap_or(cur_w),
        };
        let clock_ok = if h.is_some() || m.is_some() { write_clock(next.hour, next.minute) } else { true };
        let weather_ok = if let Some(wh) = w { write_weather(wh) } else { true };
        log::line(&format!(
            "world: set {:02}:{:02} {} (clock={clock_ok} weather={weather_ok})",
            next.hour,
            next.minute,
            weather_label(next.weather)
        ));
        crate::overlay::push_notice(&format!(
            "World: {:02}:{:02} {}",
            next.hour,
            next.minute,
            weather_label(next.weather)
        ));
        crate::overlay::set_world_status(next.hour, next.minute, &weather_label(next.weather));
        if online {
            crate::online::send_world(next);
            synced = Some(next);
            let mut s = STATE.lock().unwrap_or_else(|e| e.into_inner());
            s.synced = synced;
            s.world_received = true;
        }
    } else if push_initial {
        let cur = current_world();
        log::line(&format!(
            "world: pushing initial {:02}:{:02} {}",
            cur.hour,
            cur.minute,
            weather_label(cur.weather)
        ));
        crate::online::send_world(cur);
    }

    if !online {
        let (h, m) = read_clock().unwrap_or((12, 0));
        let w = read_weather().unwrap_or(0);
        crate::overlay::set_world_status(h, m, &weather_label(w));
        return;
    }

    if let Some(target) = synced {
        if read_clock() != Some((target.hour, target.minute)) {
            write_clock(target.hour, target.minute);
        }
        if target.weather != 0 && read_weather() != Some(target.weather) {
            let should_apply = {
                let mut s = STATE.lock().unwrap_or_else(|e| e.into_inner());
                let due = s.last_weather_apply.is_none_or(|t| t.elapsed() >= Duration::from_secs(1));
                if due {
                    s.last_weather_apply = Some(Instant::now());
                }
                due
            };
            if should_apply && write_weather(target.weather) {
                let mut s = STATE.lock().unwrap_or_else(|e| e.into_inner());
                if s.last_logged_world != Some(target) {
                    s.last_logged_world = Some(target);
                    log::line(&format!(
                        "world: synced to {:02}:{:02} {}",
                        target.hour,
                        target.minute,
                        weather_label(target.weather)
                    ));
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn weather_hashes_match_known_names() {
        assert_eq!(parse_weather("thunder"), Some(0xb677_829f));
        assert_eq!(parse_weather("RAIN"), Some(0x54a6_9840));
        assert_eq!(parse_weather("sunny"), Some(0x614a_1f91));
        assert_eq!(parse_weather("0xbb898d2d"), Some(0xbb89_8d2d));
        assert_eq!(weather_label(0xbb89_8d2d), "OVERCAST");
        assert_eq!(weather_label(0), "auto");
    }
}
