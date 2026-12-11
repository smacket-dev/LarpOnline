//! Host-authored street courses and server-side race timing.

use std::collections::BTreeMap;
use std::fs::File;
use std::io::Read;
use std::path::Path;
use std::time::{Duration, Instant};

use crate::profile::valid_position;
use crate::proto::State;

const COUNTDOWN: Duration = Duration::from_secs(5);
const RUN_LIMIT: Duration = Duration::from_secs(15 * 60);
const SNAPSHOT_AGE: Duration = Duration::from_millis(500);
const MAX_COURSE_BYTES: u64 = 16 * 1024;

#[derive(Debug, Clone)]
pub struct Course {
    name: String,
    gates: Vec<Gate>,
}

impl Course {
    pub fn load(path: &Path) -> Result<Self, String> {
        let mut text = String::new();
        let bytes = File::open(path)
            .and_then(|file| file.take(MAX_COURSE_BYTES + 1).read_to_string(&mut text))
            .map_err(|error| format!("{}: {error}", path.display()))?;
        if bytes as u64 > MAX_COURSE_BYTES {
            return Err("race course exceeds 16 KiB".into());
        }
        Self::parse(&text)
    }

    pub fn parse(text: &str) -> Result<Self, String> {
        let mut lines = text
            .trim_start_matches('\u{feff}')
            .lines()
            .enumerate()
            .map(|(index, line)| (index + 1, line.trim()))
            .filter(|(_, line)| !line.is_empty() && !line.starts_with('#'));
        let (_, name) = lines.next().ok_or("race course needs a name")?;
        if name.len() > 48 || name.chars().any(char::is_control) {
            return Err("race course name must be printable and at most 48 bytes".into());
        }
        let mut gates = Vec::<Gate>::new();
        for (line_no, line) in lines {
            let values = line
                .split_whitespace()
                .map(str::parse::<f32>)
                .collect::<Result<Vec<_>, _>>()
                .map_err(|_| format!("line {line_no}: expected x y z radius"))?;
            let [x, y, z, radius] = values.as_slice() else {
                return Err(format!("line {line_no}: expected x y z radius"));
            };
            let center = [*x, *y, *z];
            if !valid_position(center) || !(2.0..=35.0).contains(radius) {
                return Err(format!(
                    "line {line_no}: expected a valid position and a radius of 2 to 35 meters"
                ));
            }
            if let Some(previous) = gates.last()
                && distance_sq(previous.center, center) <= (previous.radius + radius).powi(2)
            {
                return Err(format!("line {line_no}: successive checkpoints overlap"));
            }
            gates.push(Gate {
                center,
                radius: *radius,
            });
            if gates.len() > 64 {
                return Err("a race course supports up to 64 checkpoints".into());
            }
        }
        if gates.len() < 2 {
            return Err("a race course needs a start and at least one checkpoint".into());
        }
        Ok(Self {
            name: name.into(),
            gates,
        })
    }
}

#[derive(Debug, Clone, Copy)]
struct Gate {
    center: [f32; 3],
    radius: f32,
}

fn distance_sq(a: [f32; 3], b: [f32; 3]) -> f32 {
    a.into_iter().zip(b).map(|(a, b)| (a - b).powi(2)).sum()
}

impl Gate {
    fn hit(self, position: [f32; 3], previous: Option<[f32; 3]>) -> bool {
        let Some(from) = previous else {
            return distance_sq(position, self.center) <= self.radius.powi(2);
        };
        let direction: [f32; 3] = std::array::from_fn(|axis| position[axis] - from[axis]);
        let length = distance_sq(from, position);
        if length < 1e-4 {
            return distance_sq(position, self.center) <= self.radius.powi(2);
        }
        let dot: f32 = (0..3)
            .map(|axis| (self.center[axis] - from[axis]) * direction[axis])
            .sum();
        let along = (dot / length).clamp(0.0, 1.0);
        let closest = std::array::from_fn(|axis| from[axis] + direction[axis] * along);
        distance_sq(closest, self.center) <= self.radius.powi(2)
    }
}

pub(crate) struct Notice {
    pub(crate) recipient: Option<u16>,
    pub(crate) text: String,
}

impl Notice {
    pub(crate) fn one(id: u16, text: impl Into<String>) -> Self {
        Self {
            recipient: Some(id),
            text: text.into(),
        }
    }

    fn all(text: impl Into<String>) -> Self {
        Self {
            recipient: None,
            text: text.into(),
        }
    }
}

#[derive(Clone, Copy)]
struct DrivingSample {
    position: [f32; 3],
    time: Instant,
    vehicle: u32,
}

impl DrivingSample {
    fn from_state(state: State, time: Instant) -> Option<Self> {
        let vehicle = state
            .vehicle
            .filter(|vehicle| vehicle.seat == 0 && vehicle.id != 0)?;
        (state.health > 0.0 && valid_position(vehicle.position)).then_some(Self {
            position: vehicle.position,
            time,
            vehicle: vehicle.id,
        })
    }

    fn contiguous_with(self, before: DrivingSample) -> bool {
        let dt = self.time.duration_since(before.time);
        self.vehicle == before.vehicle
            && dt <= SNAPSHOT_AGE
            && distance_sq(self.position, before.position)
                <= (100.0 * dt.as_secs_f32() + 8.0).powi(2)
    }
}

struct Entry {
    name: String,
    next: usize,
    previous: Option<DrivingSample>,
    result: Option<Duration>,
    withdrawn: bool,
}

#[derive(Clone, Copy)]
enum Phase {
    Lobby,
    Countdown { ends_at: Instant },
    Running { started_at: Instant },
}

pub(crate) struct Race {
    course: Course,
    entries: BTreeMap<u16, Entry>,
    phase: Phase,
    results: Vec<String>,
}

impl Race {
    pub(crate) fn new(course: Course) -> Self {
        Self {
            course,
            entries: BTreeMap::new(),
            phase: Phase::Lobby,
            results: Vec::new(),
        }
    }

    pub(crate) fn command(&mut self, id: u16, name: &str, args: &str, now: Instant) -> Vec<Notice> {
        let mut notices = self.tick(now);
        let response = match args.to_ascii_lowercase().as_str() {
            "" | "status" => {
                let state = match self.phase {
                    Phase::Countdown { ends_at } => {
                        format!("Starts in {:.1}s", ends_at.saturating_duration_since(now).as_secs_f32())
                    }
                    Phase::Running { .. } => "In progress".into(),
                    Phase::Lobby => format!(
                        "Lobby with {} racers. Use /race join, then /race start",
                        self.entries.len()
                    ),
                };
                notices.push(Notice::one(id, format!("{}. {state}", self.course.name)));
                let next = self.entries.get(&id).map_or(0, |entry| entry.next);
                if next < self.course.gates.len() {
                    notices.push(self.target(id, next));
                }
                return notices;
            }
            "results" => {
                if self.results.is_empty() {
                    Notice::one(id, "No completed race yet")
                } else {
                    notices.extend(
                        self.results
                            .iter()
                            .map(|result| Notice::one(id, result.clone())),
                    );
                    return notices;
                }
            }
            "join" | "start" if !matches!(self.phase, Phase::Lobby) => {
                Notice::one(id, "A race is already underway")
            }
            "join" => {
                self.entries.entry(id).or_insert_with(|| Entry {
                    name: name.into(),
                    next: 0,
                    previous: None,
                    result: None,
                    withdrawn: false,
                });
                notices.push(self.target(id, 0));
                Notice::one(
                    id,
                    "Joined. Drive to the start and use /race start when everyone is ready",
                )
            }
            "leave" => {
                notices.extend(self.depart(id));
                Notice::one(id, "Left the race")
            }
            "start" if !self.entries.contains_key(&id) || self.entries.len() < 2 => {
                Notice::one(id, "Join the race with at least one other driver first")
            }
            "start" => {
                if self.start_ready(now) {
                    self.phase = Phase::Countdown { ends_at: now + COUNTDOWN };
                    Notice::all(format!(
                        "{} starts in 5 seconds. Stay inside the start zone",
                        self.course.name
                    ))
                } else {
                    Notice::one(
                        id,
                        "Every registered racer must be driving a separate vehicle inside the start zone",
                    )
                }
            }
            _ => Notice::one(id, "Use /race status, join, start, leave, or results"),
        };
        notices.push(response);
        notices
    }

    fn start_ready(&self, now: Instant) -> bool {
        let start = self.course.gates[0];
        let mut vehicles = std::collections::HashSet::new();
        self.entries.values().all(|entry| {
            entry.previous.is_some_and(|last| {
                now.duration_since(last.time) <= SNAPSHOT_AGE
                    && start.hit(last.position, None)
                    && vehicles.insert(last.vehicle)
            })
        })
    }

    fn cancel_start(&mut self, reason: &str) -> Vec<Notice> {
        self.phase = Phase::Lobby;
        vec![Notice::all(format!("Countdown canceled. {reason} Restage and use /race start"))]
    }

    fn target(&self, id: u16, index: usize) -> Notice {
        let [x, y, z] = self.course.gates[index].center;
        let label = if index == 0 {
            "Start".into()
        } else {
            format!("Checkpoint {}/{}", index, self.course.gates.len() - 1)
        };
        Notice::one(
            id,
            format!(
                "{label} at {x:.1}, {y:.1}, {z:.1} ({} m radius)",
                self.course.gates[index].radius
            ),
        )
    }

    pub(crate) fn movement(&mut self, id: u16, state: State, now: Instant) -> Vec<Notice> {
        let Some(entry) = self
            .entries
            .get_mut(&id)
            .filter(|entry| !entry.withdrawn && entry.result.is_none())
        else {
            return Vec::new();
        };
        let sample = DrivingSample::from_state(state, now);
        let previous = std::mem::replace(&mut entry.previous, sample);
        if matches!(self.phase, Phase::Countdown { .. }) {
            if !sample.zip(previous).is_some_and(|(sample, previous)| {
                sample.vehicle == previous.vehicle
                    && now.duration_since(previous.time) <= SNAPSHOT_AGE
                    && self.course.gates[0].hit(sample.position, None)
            }) {
                return self.cancel_start("A driver left the start zone or changed vehicles.");
            }
            return Vec::new();
        }
        let (Phase::Running { started_at }, Some(sample)) = (self.phase, sample) else {
            return Vec::new();
        };
        let time = now.duration_since(started_at);
        if time >= RUN_LIMIT {
            return Vec::new();
        }
        let gate = self.course.gates[entry.next];
        let crossed = previous.is_some_and(|last| {
            sample.contiguous_with(last)
                && !gate.hit(last.position, None)
                && gate.hit(sample.position, Some(last.position))
        });
        if !crossed {
            return Vec::new();
        }
        entry.next += 1;
        let next = entry.next;
        if next < self.course.gates.len() {
            return vec![self.target(id, next)];
        }
        entry.result = Some(time);
        let mut notices = vec![Notice::all(format!(
            "{} (#{id}) finished in {:.2}s",
            entry.name,
            time.as_secs_f64()
        ))];
        notices.extend(self.finish_if_ready());
        notices
    }

    pub(crate) fn tick(&mut self, now: Instant) -> Vec<Notice> {
        match self.phase {
            Phase::Countdown { .. } if !self.start_ready(now) => {
                self.cancel_start("A driver lost connection or stopped sending movement.")
            }
            Phase::Countdown { ends_at } if now >= ends_at => {
                self.phase = Phase::Running { started_at: now };
                let mut notices = vec![Notice::all("Go!")];
                for entry in self.entries.values_mut() {
                    entry.next = 1;
                }
                notices.extend(self.entries.keys().map(|&id| self.target(id, 1)));
                notices
            }
            Phase::Running { started_at } if now.duration_since(started_at) >= RUN_LIMIT => {
                for entry in self.entries.values_mut().filter(|entry| entry.result.is_none()) {
                    entry.withdrawn = true;
                }
                self.finish_if_ready()
            }
            _ => Vec::new(),
        }
    }

    pub(crate) fn depart(&mut self, id: u16) -> Vec<Notice> {
        match self.phase {
            Phase::Lobby | Phase::Countdown { .. } => {
                if self.entries.remove(&id).is_some() && matches!(self.phase, Phase::Countdown { .. }) {
                    return self.cancel_start("A racer left.");
                }
            }
            Phase::Running { .. } => {
                if let Some(entry) = self.entries.get_mut(&id).filter(|entry| entry.result.is_none()) {
                    entry.withdrawn = true;
                }
            }
        }
        self.finish_if_ready()
    }

    fn finish_if_ready(&mut self) -> Vec<Notice> {
        if !matches!(self.phase, Phase::Running { .. })
            || self
                .entries
                .values()
                .any(|entry| entry.result.is_none() && !entry.withdrawn)
        {
            return Vec::new();
        }
        let mut standings: Vec<_> = self.entries.iter().collect();
        standings.sort_by_key(|(id, entry)| (entry.result.is_none(), entry.result, **id));
        self.results = standings
            .into_iter()
            .enumerate()
            .map(|(rank, (id, entry))| match entry.result {
                Some(time) => format!(
                    "{}. {} (#{id}) - {:.2}s",
                    rank + 1,
                    entry.name,
                    time.as_secs_f64()
                ),
                None => format!("{} (#{id}) - DNF", entry.name),
            })
            .collect();
        self.entries.clear();
        self.phase = Phase::Lobby;
        vec![Notice::all(
            "Race ended. Use /race results for the standings",
        )]
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::proto::VehicleState;

    fn driving(vehicle: u32, x: f32) -> State {
        let position = [x, 0.0, 0.0];
        State {
            seq: 0,
            position,
            heading: 0.0,
            model: None,
            weapon: 0,
            health: 100.0,
            combat_flags: 0,
            vehicle: Some(VehicleState {
                id: vehicle, model: 1, seat: 0, position,
                quat: [0.0, 0.0, 0.0, 1.0], velocity: [0.0; 3],
            }),
        }
    }

    fn staged() -> (Race, Instant) {
        let mut race = Race::new(Course::parse("Track\n0 0 0 3\n15 0 0 3").unwrap());
        let now = Instant::now();
        race.command(1, "One", "join", now);
        race.command(2, "Two", "join", now);
        race.movement(1, driving(10, 0.0), now);
        race.movement(2, driving(11, 1.0), now);
        assert!(race.command(1, "One", "start", now)[0].text.contains("starts in"));
        (race, now)
    }

    #[test]
    fn countdown_cancels_for_early_exit_vehicle_swap_stale_state_or_departure() {
        for (state, elapsed) in [
            (driving(10, 5.0), Duration::from_millis(100)),
            (driving(12, 0.0), Duration::from_millis(100)),
            (driving(10, 0.0), SNAPSHOT_AGE + Duration::from_millis(1)),
        ] {
            let (mut race, now) = staged();
            assert!(race.movement(1, state, now + elapsed)[0].text.contains("Countdown canceled"));
            assert!(matches!(race.phase, Phase::Lobby));
            assert_eq!(race.entries.len(), 2);
        }
        let (mut race, now) = staged();
        assert!(race.tick(now + SNAPSHOT_AGE + Duration::from_millis(1))[0].text.contains("Countdown canceled"));
        let (mut race, _) = staged();
        assert!(race.depart(2)[0].text.contains("Countdown canceled"));
        assert_eq!(race.entries.len(), 1);
        assert!(race.results.is_empty());
    }

    #[test]
    fn checkpoint_requires_a_contiguous_crossing_from_outside() {
        let (mut race, start) = staged();
        let green = start + COUNTDOWN;
        for seconds in 1..=10 {
            let at = start + Duration::from_millis(500 * seconds);
            race.movement(1, driving(10, 0.0), at);
            race.movement(2, driving(11, 1.0), at);
            race.tick(at);
        }
        assert!(matches!(race.phase, Phase::Running { .. }));

        let at = green + Duration::from_millis(30);
        assert!(race.movement(1, driving(10, 15.0), at).is_empty());
        assert!(race.movement(1, driving(10, 15.0), at + Duration::from_millis(30)).is_empty());
        assert!(race.movement(1, driving(10, 11.0), at + Duration::from_millis(60)).is_empty());
        assert!(race.movement(1, driving(12, 15.0), at + Duration::from_millis(90)).is_empty());
        assert!(race.movement(1, driving(12, 11.0), at + Duration::from_millis(120)).is_empty());
        let notices = race.movement(1, driving(12, 19.0), at + Duration::from_millis(150));
        assert!(notices[0].text.contains("finished in"));
    }
}
