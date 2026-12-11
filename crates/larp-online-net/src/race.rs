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

pub(crate) struct Race {
    course: Course,
    entries: BTreeMap<u16, Entry>,
    green: Option<Instant>,
    go_announced: bool,
    results: Vec<String>,
}

impl Race {
    pub(crate) fn new(course: Course) -> Self {
        Self {
            course,
            entries: BTreeMap::new(),
            green: None,
            go_announced: false,
            results: Vec::new(),
        }
    }

    pub(crate) fn command(&mut self, id: u16, name: &str, args: &str, now: Instant) -> Vec<Notice> {
        let mut notices = self.tick(now);
        let response = match args.to_ascii_lowercase().as_str() {
            "" | "status" => {
                let state = match self.green {
                    Some(green) if now < green => {
                        format!("Starts in {:.1}s", green.duration_since(now).as_secs_f32())
                    }
                    Some(_) => "In progress".into(),
                    None => format!(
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
            "join" if self.green.is_some() => Notice::one(id, "A race is already underway"),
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
            "start" if self.green.is_some() => Notice::one(id, "A race is already underway"),
            "start" if !self.entries.contains_key(&id) || self.entries.len() < 2 => {
                Notice::one(id, "Join the race with at least one other driver first")
            }
            "start" => {
                let start = self.course.gates[0];
                let mut vehicles = std::collections::HashSet::new();
                let ready = self.entries.values().all(|entry| {
                    entry.previous.is_some_and(|last| {
                        now.duration_since(last.time) <= SNAPSHOT_AGE
                            && start.hit(last.position, None)
                            && vehicles.insert(last.vehicle)
                    })
                });
                if ready {
                    self.green = Some(now + COUNTDOWN);
                    self.go_announced = false;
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
        let (Some(green), Some(sample)) = (self.green, sample) else {
            return Vec::new();
        };
        if now < green || now.duration_since(green) >= RUN_LIMIT {
            return Vec::new();
        }
        let previous = previous.filter(|&last| last.time >= green && sample.contiguous_with(last));
        if !self.course.gates[entry.next].hit(sample.position, previous.map(|last| last.position)) {
            return Vec::new();
        }
        entry.next += 1;
        let next = entry.next;
        if next < self.course.gates.len() {
            return vec![self.target(id, next)];
        }
        let time = now.duration_since(green);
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
        let Some(green) = self.green else {
            return Vec::new();
        };
        if now < green {
            return Vec::new();
        }
        if now.duration_since(green) >= RUN_LIMIT {
            for entry in self
                .entries
                .values_mut()
                .filter(|entry| entry.result.is_none())
            {
                entry.withdrawn = true;
            }
            return self.finish_if_ready();
        }
        if self.go_announced {
            Vec::new()
        } else {
            self.go_announced = true;
            vec![Notice::all("Go!")]
        }
    }

    pub(crate) fn depart(&mut self, id: u16) -> Vec<Notice> {
        if self.green.is_none() {
            self.entries.remove(&id);
        } else if let Some(entry) = self
            .entries
            .get_mut(&id)
            .filter(|entry| entry.result.is_none())
        {
            entry.withdrawn = true;
        }
        self.finish_if_ready()
    }

    fn finish_if_ready(&mut self) -> Vec<Notice> {
        if self.green.is_none()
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
        self.green = None;
        vec![Notice::all(
            "Race ended. Use /race results for the standings",
        )]
    }
}
