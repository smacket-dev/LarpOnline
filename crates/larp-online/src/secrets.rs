//! W5: detect locally configured secret zones and relay discoveries to peers.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use larp_online_net::proto::MAX_SECRET_ZONES;

const MAX_FILE_BYTES: u64 = 1_048_576;
const REPORT_RETRY: Duration = Duration::from_secs(1);
const REPORT_INTERVAL: Duration = Duration::from_millis(150);

#[derive(Debug, Clone, PartialEq)]
struct SecretZone {
    id: u32,
    name: String,
    min: [f32; 3],
    max: [f32; 3],
}

impl SecretZone {
    fn contains(&self, position: [f32; 3]) -> bool {
        position
            .iter()
            .zip(self.min.iter().zip(self.max))
            .all(|(value, (min, max))| value.is_finite() && *value >= *min && *value <= max)
    }
}

#[derive(Default)]
struct Tracker {
    zones: Vec<SecretZone>,
    announced: HashSet<u32>,
    reported: HashSet<u32>,
    pending: HashMap<u32, Option<Instant>>,
    last_send: Option<Instant>,
    remote_discoveries: HashMap<u16, HashSet<u32>>,
}

impl Tracker {
    fn observe(
        &mut self,
        position: [f32; 3],
        online: bool,
        now: Instant,
    ) -> (Vec<(u32, String)>, Option<u32>) {
        let mut announce = Vec::new();
        for zone in &self.zones {
            if !zone.contains(position) {
                continue;
            }
            let id = zone.id;
            if self.announced.insert(id) {
                announce.push((id, zone.name.clone()));
            }
            if online && !self.reported.contains(&id) {
                self.pending.entry(id).or_insert(None);
            }
        }
        let report = if online && self.last_send.is_none_or(|sent| now.duration_since(sent) >= REPORT_INTERVAL) {
            self.pending.iter_mut()
                .filter(|(_, sent)| sent.is_none_or(|at| now.duration_since(at) >= REPORT_RETRY))
                .min_by_key(|(id, sent)| (**sent, **id))
                .map(|(&id, sent)| {
                    *sent = Some(now);
                    self.last_send = Some(now);
                    id
                })
        } else {
            None
        };
        (announce, report)
    }

    fn mark_reported(&mut self, zone: u32) {
        if self.pending.remove(&zone).is_some() {
            self.reported.insert(zone);
        }
    }

    fn mark_remote_discovery(&mut self, player: u16, zone: u32) -> bool {
        let zones = self.remote_discoveries.entry(player).or_default();
        zones.len() < MAX_SECRET_ZONES && zones.insert(zone)
    }

    fn reset_session(&mut self) {
        self.reported.clear();
        self.pending.clear();
        self.last_send = None;
        self.remote_discoveries.clear();
    }
}

static TRACKER: OnceLock<Mutex<Tracker>> = OnceLock::new();

fn tracker() -> &'static Mutex<Tracker> {
    TRACKER.get_or_init(|| Mutex::new(Tracker::default()))
}

pub fn init(mod_dir: &Path, source: Option<&str>) {
    let zones = match source.filter(|s| !s.trim().is_empty()) {
        None => {
            crate::log::line(
                "secrets: disabled (set `secrets =` in larp_online.ini to configure zones)",
            );
            Vec::new()
        }
        Some(source) => {
            let path = resolve_source(mod_dir, source);
            match load_zones(&path) {
                Ok(zones) => {
                    crate::log::line(&format!("secrets: loaded {} configured zones", zones.len()));
                    zones
                }
                Err(e) => {
                    crate::log::line(&format!("secrets: {e}"));
                    Vec::new()
                }
            }
        }
    };
    let mut state = tracker().lock().unwrap_or_else(|e| e.into_inner());
    state.zones = zones;
    state.announced.clear();
    state.reset_session();
}

fn load_zones(path: &Path) -> Result<Vec<SecretZone>, String> {
    let metadata =
        std::fs::metadata(path).map_err(|e| format!("reading {}: {e}", path.display()))?;
    if metadata.len() > MAX_FILE_BYTES {
        return Err(format!(
            "{} exceeds the 1 MiB zone-file limit",
            path.display()
        ));
    }
    let text =
        std::fs::read_to_string(path).map_err(|e| format!("reading {}: {e}", path.display()))?;
    parse_tsv(&text).map_err(|e| format!("{}: {e}", path.display()))
}

fn parse_tsv(text: &str) -> Result<Vec<SecretZone>, String> {
    let mut lines = text.lines();
    let header = lines.next().ok_or("missing TSV header")?;
    let header = header.strip_prefix('\u{feff}').unwrap_or(header);
    let columns: Vec<_> = header.split('\t').collect();
    let index = |name| {
        columns
            .iter()
            .position(|column| *column == name)
            .ok_or_else(|| format!("missing {name} column"))
    };
    let (id_i, asset_i, mode_i, min_x_i, min_y_i, min_z_i, max_x_i, max_y_i, max_z_i) = (
        index("asset_key32")?,
        index("asset")?,
        index("load_mode")?,
        index("min_x")?,
        index("min_y")?,
        index("min_z")?,
        index("max_x")?,
        index("max_y")?,
        index("max_z")?,
    );
    let mut zones = Vec::new();
    let mut ids = HashSet::new();
    for (line_no, line) in lines.enumerate() {
        if line.trim().is_empty() {
            continue;
        }
        let fields: Vec<_> = line.split('\t').collect();
        let field = |i: usize| {
            fields
                .get(i)
                .copied()
                .ok_or_else(|| format!("line {}: missing a column", line_no + 2))
        };
        if field(mode_i)? != "PlayerInBounds" {
            continue;
        }
        let raw_id = field(id_i)?;
        let id_text = raw_id
            .strip_prefix("0x")
            .or_else(|| raw_id.strip_prefix("0X"))
            .unwrap_or(raw_id);
        let id = u32::from_str_radix(id_text, 16)
            .map_err(|_| format!("line {}: invalid asset_key32", line_no + 2))?;
        if id == 0 || !ids.insert(id) {
            return Err(format!(
                "line {}: zero or duplicate asset_key32",
                line_no + 2
            ));
        }
        let parse_coord = |i| -> Result<f32, String> {
            let value = field(i)?
                .parse::<f32>()
                .map_err(|_| format!("line {}: invalid coordinate", line_no + 2))?;
            value
                .is_finite()
                .then_some(value)
                .ok_or_else(|| format!("line {}: non-finite coordinate", line_no + 2))
        };
        let min = [
            parse_coord(min_x_i)?,
            parse_coord(min_y_i)?,
            parse_coord(min_z_i)?,
        ];
        let max = [
            parse_coord(max_x_i)?,
            parse_coord(max_y_i)?,
            parse_coord(max_z_i)?,
        ];
        if (0..3).any(|axis| min[axis] > max[axis]) {
            return Err(format!("line {}: minimum exceeds maximum", line_no + 2));
        }
        let asset = field(asset_i)?;
        let file = asset.rsplit(['!', '/', '\\']).next().unwrap_or(asset);
        let stem = file.strip_suffix(".zmt").unwrap_or(file);
        let name: String = stem
            .strip_prefix("excon_")
            .unwrap_or(stem)
            .replace('_', " ");
        let name: String = name
            .chars()
            .filter(|ch| !ch.is_control())
            .take(64)
            .collect();
        zones.push(SecretZone { id, name, min, max });
        if zones.len() > MAX_SECRET_ZONES {
            return Err(format!("more than {MAX_SECRET_ZONES} zones"));
        }
    }
    Ok(zones)
}

pub fn on_tick(position: [f32; 3], online: bool) {
    let Ok(mut state) = tracker().try_lock() else {
        return;
    };
    let connected = online && crate::online::my_id() != 0;
    let (announce, report) = state.observe(position, connected, Instant::now());
    drop(state);
    for (id, name) in announce {
        let name = if name.is_empty() {
            format!("0x{id:08X}")
        } else {
            name
        };
        crate::overlay::push_notice(&format!("Entered secret region: {name}"));
    }
    if let Some(id) = report {
        crate::online::send_secret(id);
    }
}

pub fn on_confirmed(zone: u32) {
    tracker().lock().unwrap_or_else(|e| e.into_inner()).mark_reported(zone);
}

pub fn on_disconnected() {
    tracker().lock().unwrap_or_else(|e| e.into_inner()).reset_session();
}

pub fn on_peer_left(player: u16) {
    tracker().lock().unwrap_or_else(|e| e.into_inner()).remote_discoveries.remove(&player);
}

pub fn on_remote_found(player: u16, zone_id: u32) {
    let mut state = tracker().lock().unwrap_or_else(|e| e.into_inner());
    if !state.mark_remote_discovery(player, zone_id) {
        return;
    }
    let name = state
        .zones
        .iter()
        .find(|zone| zone.id == zone_id)
        .map(|zone| zone.name.as_str())
        .filter(|name| !name.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| format!("0x{zone_id:08X}"));
    drop(state);
    crate::overlay::push_notice(&format!("Player #{player} entered secret region: {name}"));
}

fn resolve_source(mod_dir: &Path, source: &str) -> PathBuf {
    let path = Path::new(source);
    if path.is_absolute() {
        path.to_owned()
    } else {
        mod_dir.join(path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TSV: &str = "asset_key32\tasset\tload_mode\tmin_x\tmin_y\tmin_z\tmax_x\tmax_y\tmax_z\n\
0x12345678\tpack/file!secrets/excon_hidden_room.zmt\tPlayerInBounds\t-2\t-3\t-4\t2\t3\t4\n\
0x87654321\tpack/file!secrets/excon_always.zmt\tAlways\t0\t0\t0\t0\t0\t0\n";

    #[test]
    fn parses_only_bounded_zones_without_retaining_asset_paths() {
        let zones = parse_tsv(TSV).unwrap();
        assert_eq!(
            zones,
            [SecretZone {
                id: 0x1234_5678,
                name: "hidden room".into(),
                min: [-2.0, -3.0, -4.0],
                max: [2.0, 3.0, 4.0]
            }]
        );
        assert!(zones[0].contains([0.0, 0.0, 0.0]));
        assert!(!zones[0].contains([2.1, 0.0, 0.0]));
    }

    #[test]
    fn accepts_utf8_bom_and_uppercase_hex_prefix() {
        let tsv = format!("\u{feff}{}", TSV.replace("0x12345678", "0X12345678"));
        assert_eq!(parse_tsv(&tsv).unwrap()[0].id, 0x1234_5678);
    }

    #[test]
    fn rejects_invalid_and_duplicate_zone_bounds() {
        assert!(
            parse_tsv("asset\tload_mode\n")
                .unwrap_err()
                .contains("asset_key32")
        );
        assert!(
            parse_tsv(&format!(
                "{TSV}0x12345678\tother\tPlayerInBounds\t0\t0\t0\t1\t1\t1\n"
            ))
            .unwrap_err()
            .contains("duplicate")
        );
        assert!(parse_tsv("asset_key32\tasset\tload_mode\tmin_x\tmin_y\tmin_z\tmax_x\tmax_y\tmax_z\n0x1\ta\tPlayerInBounds\t2\t0\t0\t1\t1\t1\n")
            .unwrap_err()
            .contains("minimum exceeds maximum"));
    }

    #[test]
    fn announces_once_and_retries_after_leaving_the_region_until_confirmed() {
        let zone = parse_tsv(TSV).unwrap().remove(0);
        let mut tracker = Tracker {
            zones: vec![zone],
            ..Default::default()
        };
        let start = Instant::now();
        assert_eq!(
            tracker.observe([0.0, 0.0, 0.0], false, start),
            (vec![(0x1234_5678, "hidden room".into())], None)
        );
        assert_eq!(
            tracker.observe([0.0, 0.0, 0.0], true, start),
            (vec![], Some(0x1234_5678))
        );
        assert_eq!(
            tracker.observe([0.0, 0.0, 0.0], true, start + Duration::from_millis(500)),
            (vec![], None)
        );
        assert_eq!(
            tracker.observe([99.0, 99.0, 0.0], true, start + REPORT_RETRY),
            (vec![], Some(0x1234_5678))
        );
        tracker.mark_reported(0x1234_5678);
        assert_eq!(
            tracker.observe([0.0, 0.0, 0.0], true, start + REPORT_RETRY * 2),
            (vec![], None)
        );
        tracker.reset_session();
        assert_eq!(
            tracker.observe([0.0, 0.0, 0.0], true, start + REPORT_RETRY * 3),
            (vec![], Some(0x1234_5678))
        );
    }

    #[test]
    fn remote_discovery_is_deduplicated_per_player_and_zone() {
        let mut tracker = Tracker::default();
        assert!(tracker.mark_remote_discovery(2, 0x1234_5678));
        assert!(!tracker.mark_remote_discovery(2, 0x1234_5678));
        assert!(tracker.mark_remote_discovery(3, 0x1234_5678));
    }

    #[test]
    fn relative_sources_resolve_beside_the_mod() {
        assert_eq!(
            resolve_source(Path::new("mods"), "zones.tsv"),
            PathBuf::from("mods").join("zones.tsv")
        );
    }
}
