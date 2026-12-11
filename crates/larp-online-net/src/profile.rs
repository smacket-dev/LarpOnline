//! Credentials and disk storage for online-only checkpoints.

use std::fmt;
use std::fs::File;
use std::io::{self, Read, Write};
use std::path::Path;

const MAGIC: &[u8; 4] = b"LOP1";

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Key(pub(crate) [u8; 32]);

impl Key {
    pub fn parse(hex: &str) -> Option<Self> {
        if hex.len() != 64 || !hex.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return None;
        }
        let mut key = [0; 32];
        for (byte, index) in key.iter_mut().zip((0..64).step_by(2)) {
            *byte = u8::from_str_radix(&hex[index..index + 2], 16).ok()?;
        }
        Some(Self(key))
    }

    pub(crate) fn id(self) -> String {
        super::tls::fingerprint(&self.0)
    }
}

impl fmt::Debug for Key {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("ProfileKey(REDACTED)")
    }
}

pub(crate) fn valid_position(position: [f32; 3]) -> bool {
    // The title packs x/y into signed 16-bit cells of 32 world units.
    position.into_iter().all(|axis| axis.is_finite() && axis.abs() < 1_048_000.0)
}

pub(crate) fn load(dir: &Path, id: &str) -> io::Result<Option<[f32; 3]>> {
    let mut file = match File::open(dir.join(id)) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    let mut record = [0; 16];
    file.read_exact(&mut record)?;
    if &record[..4] != MAGIC || file.read(&mut [0])? != 0 {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "unknown profile record format"));
    }
    let position = std::array::from_fn(|axis| {
        let start = 4 + axis * 4;
        f32::from_le_bytes(record[start..start + 4].try_into().unwrap())
    });
    if !valid_position(position) {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "invalid checkpoint position"));
    }
    Ok(Some(position))
}

pub(crate) fn save(dir: &Path, id: &str, position: [f32; 3]) -> io::Result<()> {
    let temporary = dir.join(format!("{id}.{}.tmp", std::process::id()));
    let result = (|| {
        let mut file = File::create(&temporary)?;
        file.write_all(MAGIC)?;
        for axis in position {
            file.write_all(&axis.to_le_bytes())?;
        }
        file.sync_all()?;
        drop(file);
        std::fs::rename(&temporary, dir.join(id))
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(temporary);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn checkpoint_replaces_the_previous_record_and_rejects_corruption() {
        let dir = std::env::temp_dir().join(format!("larp-profile-storage-{}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        let id = Key::parse(&"a3".repeat(32)).unwrap().id();
        assert_eq!(load(&dir, &id).unwrap(), None);
        save(&dir, &id, [1.0, 2.0, 3.0]).unwrap();
        save(&dir, &id, [-1.0, 90.0, 12.5]).unwrap();
        assert_eq!(load(&dir, &id).unwrap(), Some([-1.0, 90.0, 12.5]));
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
        std::fs::write(dir.join(&id), b"LOP1").unwrap();
        assert!(load(&dir, &id).is_err());
        std::fs::remove_dir_all(dir).unwrap();
    }
}
