//! Host-defined areas for events and arena-only PvP.

use std::{fs::File, io::Read, path::Path};

pub const MAX_ARENAS: usize = 12;
const MAX_ARENA_BYTES: u64 = 4096;

#[derive(Clone, Debug, PartialEq)]
pub struct Arena {
    pub name: String,
    pub min: [f32; 3],
    pub max: [f32; 3],
}

impl Arena {
    pub fn is_valid(&self) -> bool {
        !self.name.trim().is_empty() && self.name.len() <= 48
            && !self.name.chars().any(char::is_control)
            && crate::profile::valid_position(self.min)
            && crate::profile::valid_position(self.max)
            && self.min.into_iter().zip(self.max).all(|(min, max)| min < max)
    }

    pub fn contains(&self, position: [f32; 3]) -> bool {
        (0..3).all(|axis| (self.min[axis]..=self.max[axis]).contains(&position[axis]))
    }
}

pub fn load(path: &Path) -> Result<Vec<Arena>, String> {
    let mut text = String::new();
    let size = File::open(path).and_then(|file| file.take(MAX_ARENA_BYTES + 1).read_to_string(&mut text))
        .map_err(|error| format!("{}: {error}", path.display()))?;
    if size as u64 > MAX_ARENA_BYTES { return Err("arena file exceeds 4 KiB".into()); }
    parse(&text)
}

pub fn parse(text: &str) -> Result<Vec<Arena>, String> {
    let mut arenas = Vec::new();
    for (index, line) in text.trim_start_matches('\u{feff}').lines().enumerate() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') { continue; }
        let error = || format!("line {}: expected name | min_x min_y min_z max_x max_y max_z", index + 1);
        let arena = Arena::parse_line(line).ok_or_else(error)?;
        if arenas.len() == MAX_ARENAS { return Err(format!("supports up to {MAX_ARENAS} arenas")); }
        arenas.push(arena);
    }
    if arenas.is_empty() { return Err("arena file is empty".into()); }
    Ok(arenas)
}

impl Arena {
    pub(crate) fn parse_line(line: &str) -> Option<Self> {
        let (name, bounds) = line.split_once('|')?;
        let bounds = bounds.split_whitespace().map(str::parse::<f32>)
            .collect::<Result<Vec<_>, _>>().ok()?;
        let [x1, y1, z1, x2, y2, z2] = bounds.as_slice() else { return None };
        let arena = Self { name: name.trim().into(), min: [*x1, *y1, *z1], max: [*x2, *y2, *z2] };
        arena.is_valid().then_some(arena)
    }
}
