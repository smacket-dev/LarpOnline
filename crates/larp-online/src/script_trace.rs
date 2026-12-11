//! Read-only identification of game-authored mission threads.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use crate::log;

const TRACE_DURATION: Duration = Duration::from_secs(300);

type Identity = (u32, u32);

#[derive(Default)]
struct LiveThreads {
    observed: BTreeSet<Identity>,
    missing: BTreeSet<Identity>,
    phases: BTreeMap<Identity, u32>,
}

#[derive(Debug, PartialEq, Eq)]
enum Change {
    Seen(Identity, u8),
    Phase(Identity, u32),
    Gone(Identity),
}

impl LiveThreads {
    fn sample(&mut self, current: BTreeMap<Identity, (u8, Option<u32>)>) -> Vec<Change> {
        let mut changes = Vec::new();
        let missing: BTreeSet<_> = self.observed.iter().filter(|id| !current.contains_key(id)).copied().collect();
        for &id in self.missing.intersection(&missing) {
            self.observed.remove(&id);
            self.phases.remove(&id);
            changes.push(Change::Gone(id));
        }
        self.missing = missing;
        for (id, (state, phase)) in current {
            if self.observed.insert(id) {
                changes.push(Change::Seen(id, state));
            }
            if let Some(phase) = phase {
                if self.phases.insert(id, phase) != Some(phase) {
                    changes.push(Change::Phase(id, phase));
                }
            }
        }
        changes
    }
}

struct Trace {
    filter: Option<u32>,
    until: Instant,
    live: LiveThreads,
    initialized: bool,
    mission_flag: Option<bool>,
}

static TRACE: Mutex<Option<Trace>> = Mutex::new(None);

pub(crate) fn start(filter: &str) {
    let filter = filter.trim();
    let hash = if filter.is_empty() {
        None
    } else {
        match u32::from_str_radix(filter.trim_start_matches("0x"), 16) {
            Ok(hash) if hash != 0 => Some(hash),
            _ => {
                log::line("script trace: expected a nonzero hexadecimal program hash");
                return;
            }
        }
    };
    let now = Instant::now();
    *TRACE.lock().unwrap_or_else(|error| error.into_inner()) = Some(Trace {
        filter: hash,
        until: now + TRACE_DURATION,
        live: LiveThreads::default(),
        initialized: false,
        mission_flag: None,
    });
    log::line(&format!("script trace: sampling the game registry, filter={hash:08x?}"));
}

pub(crate) fn poll() {
    let mut guard = TRACE.lock().unwrap_or_else(|error| error.into_inner());
    let Some(trace) = guard.as_mut() else { return };
    let now = Instant::now();
    if now >= trace.until {
        *guard = None;
        log::line("script trace: finished");
        return;
    }
    let Some(sample) = crate::native::script_threads() else { return };
    if sample.unmatched != 0 {
        return;
    }
    let flag = crate::native::mission_flag();
    if !trace.initialized || flag != trace.mission_flag {
        trace.mission_flag = flag;
        let value = match flag {
            Some(true) => "set",
            Some(false) => "clear",
            None => "unavailable",
        };
        log::line(&format!("script trace: global mission flag {value}"));
    }
    if !trace.initialized {
        trace.initialized = true;
        log::line(&format!("script trace: first complete registry sample, {} entries", sample.threads.len()));
    }
    let current = sample.threads.iter()
        .filter(|thread| thread.state != 7 && trace.filter.is_none_or(|hash| thread.hash == hash))
        .map(|thread| ((thread.hash, thread.id), (thread.state, thread.prologue_phase)))
        .collect();
    for change in trace.live.sample(current) {
        match change {
            Change::Seen((hash, id), state) => {
                log::line(&format!("script trace: present program={hash:#010x} thread={id} state={state}"));
            }
            Change::Phase((hash, id), phase) => {
                log::line(&format!("script trace: program={hash:#010x} thread={id} phase={phase:#010x}"));
            }
            Change::Gone((hash, id)) => {
                log::line(&format!("script trace: no longer live program={hash:#010x} thread={id}"));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detection_requires_two_missing_samples_and_distinguishes_retries() {
        let mut threads = LiveThreads::default();
        let first = (0xb5dd_d565, 80);
        let second = (first.0, 81);
        let current = || BTreeMap::from([(first, (2, None))]);
        assert_eq!(threads.sample(current()), [Change::Seen(first, 2)]);
        assert!(threads.sample(BTreeMap::new()).is_empty());
        assert!(threads.sample(current()).is_empty());
        assert!(threads.sample(BTreeMap::new()).is_empty());
        assert_eq!(
            threads.sample(BTreeMap::from([(second, (2, None))])),
            [Change::Gone(first), Change::Seen(second, 2)],
        );
    }

    #[test]
    fn prologue_phase_changes_survive_an_unavailable_read() {
        let mut threads = LiveThreads::default();
        let id = (0xb5dd_d565, 44);
        let first = 0x2ed3_a984;
        let second = 0x88de_9033;
        let sample = |phase| BTreeMap::from([(id, (2, phase))]);
        assert_eq!(threads.sample(sample(Some(first))), [Change::Seen(id, 2), Change::Phase(id, first)]);
        assert!(threads.sample(sample(None)).is_empty());
        assert!(threads.sample(sample(Some(first))).is_empty());
        assert_eq!(threads.sample(sample(Some(second))), [Change::Phase(id, second)]);
    }
}
