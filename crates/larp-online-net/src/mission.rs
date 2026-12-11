//! Host-authored cooperative rally objectives.

use std::collections::BTreeSet;
use std::fs::File;
use std::io::Read;
use std::path::Path;
use std::time::{Duration, Instant};

use crate::{arena::Arena, proto::State, race::Notice};

const MAX_BYTES: u64 = 8 * 1024;
const MAX_OBJECTIVES: usize = 24;
const HOLD: Duration = Duration::from_secs(3);
const TIME_LIMIT: Duration = Duration::from_secs(15 * 60);
const SNAPSHOT_AGE: Duration = Duration::from_millis(500);

#[derive(Clone, Debug)]
pub struct MissionPlan {
    name: String,
    objectives: Vec<Arena>,
}

impl MissionPlan {
    pub fn load(path: &Path) -> Result<Self, String> {
        let mut text = String::new();
        let size = File::open(path)
            .and_then(|file| file.take(MAX_BYTES + 1).read_to_string(&mut text))
            .map_err(|error| format!("{}: {error}", path.display()))?;
        if size as u64 > MAX_BYTES {
            return Err("mission file exceeds 8 KiB".into());
        }
        Self::parse(&text)
    }

    pub fn parse(text: &str) -> Result<Self, String> {
        let mut lines = text.trim_start_matches('\u{feff}').lines().enumerate()
            .map(|(index, line)| (index + 1, line.trim()))
            .filter(|(_, line)| !line.is_empty() && !line.starts_with('#'));
        let (_, name) = lines.next().ok_or("mission file needs a name")?;
        if name.len() > 48 || name.chars().any(char::is_control) {
            return Err("mission name must be printable and at most 48 bytes".into());
        }
        let mut objectives = Vec::new();
        for (line_no, line) in lines {
            if objectives.len() == MAX_OBJECTIVES {
                return Err(format!("a mission supports up to {MAX_OBJECTIVES} objectives"));
            }
            let objective = Arena::parse_line(line).ok_or_else(|| {
                format!("line {line_no}: expected objective | min_x min_y min_z max_x max_y max_z")
            })?;
            objectives.push(objective);
        }
        if objectives.len() < 2 {
            return Err("a mission needs at least two objectives".into());
        }
        Ok(Self { name: name.into(), objectives })
    }
}

struct Run {
    started: Instant,
    objective: usize,
    assembled_at: Option<Instant>,
}

pub(crate) struct Mission {
    plan: MissionPlan,
    party: BTreeSet<u16>,
    run: Option<Run>,
    result: Option<String>,
}

impl Mission {
    pub(crate) fn new(plan: MissionPlan) -> Self {
        Self { plan, party: BTreeSet::new(), run: None, result: None }
    }

    pub(crate) fn command(&mut self, id: u16, args: &str, now: Instant) -> Vec<Notice> {
        match args.to_ascii_lowercase().as_str() {
            "" | "status" => vec![Notice::one(id, self.run.as_ref().map_or_else(
                || format!("{}. {} players in the lobby. Use /mission join", self.plan.name, self.party.len()),
                |run| self.target(run.objective),
            ))],
            "result" => vec![Notice::one(id, self.result.as_deref().unwrap_or("No mission result yet"))],
            "join" if self.run.is_none() => {
                self.party.insert(id);
                vec![Notice::one(id, "Joined. Use /mission start when at least two players have joined")]
            }
            "leave" => {
                let mut notices = self.depart(id);
                notices.push(Notice::one(id, "Left the mission lobby or party"));
                notices
            }
            "join" | "start" if self.run.is_some() => vec![Notice::one(id, "A mission is already underway")],
            "start" if !self.party.contains(&id) || self.party.len() < 2 => {
                vec![Notice::one(id, "Join the mission with at least one other player first")]
            }
            "start" => {
                self.run = Some(Run { started: now, objective: 0, assembled_at: None });
                self.party_notice(format!("{} started. Reach every objective together within 15 minutes", self.plan.name))
                    .into_iter().chain(self.party_notice(self.target(0))).collect()
            }
            _ => vec![Notice::one(id, "Use /mission status, join, start, leave, or result")],
        }
    }

    fn party_notice(&self, text: String) -> Vec<Notice> {
        self.party.iter().map(|&id| Notice::one(id, text.clone())).collect()
    }

    fn target(&self, index: usize) -> String {
        let objective = &self.plan.objectives[index];
        let [x, y, z] = std::array::from_fn(|axis| f32::midpoint(objective.min[axis], objective.max[axis]));
        format!("Objective {}/{}: {} ({x:.1}, {y:.1}, {z:.1}). Gather inside for 3s",
            index + 1, self.plan.objectives.len(), objective.name)
    }

    fn finish(&mut self, result: String) -> Vec<Notice> {
        let notices = self.party_notice(result.clone());
        self.result = Some(result);
        self.run = None;
        self.party.clear();
        notices
    }

    pub(crate) fn depart(&mut self, id: u16) -> Vec<Notice> {
        if self.party.remove(&id) && self.run.is_some() {
            return self.finish(format!("{} failed. A party member left", self.plan.name));
        }
        Vec::new()
    }

    fn inside(zone: &Arena, state: State) -> bool {
        state.health > 0.0 && zone.contains(state.vehicle.map_or(state.position, |vehicle| vehicle.position))
    }

    pub(crate) fn observe(&mut self, id: u16, state: State, now: Instant, previous: Option<Instant>) {
        if let Some(run) = &mut self.run
            && self.party.contains(&id)
            && (!Self::inside(&self.plan.objectives[run.objective], state)
                || previous.is_none_or(|received| now.duration_since(received) > SNAPSHOT_AGE))
        {
            run.assembled_at = None;
        }
    }

    pub(crate) fn tick(
        &mut self,
        now: Instant,
        latest: impl Fn(u16) -> Option<(State, Instant)>,
    ) -> Vec<Notice> {
        let Some(run) = &mut self.run else { return Vec::new() };
        if now.duration_since(run.started) >= TIME_LIMIT {
            return self.finish(format!("{} failed. Time expired", self.plan.name));
        }
        let zone = &self.plan.objectives[run.objective];
        let assembled = self.party.iter().all(|&id| {
            latest(id).is_some_and(|(state, received)| {
                now.duration_since(received) <= SNAPSHOT_AGE
                    && Self::inside(zone, state)
            })
        });
        if !assembled {
            run.assembled_at = None;
            return Vec::new();
        }
        let assembled_at = run.assembled_at.get_or_insert(now);
        if now.duration_since(*assembled_at) < HOLD {
            return Vec::new();
        }
        run.objective += 1;
        run.assembled_at = None;
        let next = run.objective;
        if next < self.plan.objectives.len() {
            return self.party_notice(self.target(next));
        }
        let elapsed = now.duration_since(run.started).as_secs_f64();
        self.finish(format!("{} completed in {elapsed:.1}s", self.plan.name))
    }
}
