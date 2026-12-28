mod provenance;
mod selection;
#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub use windows::{Command, Event, start};

use std::{
    fs,
    io::{self, Read, Write},
    path::Path,
    time::Duration,
};

const REPOSITORY: &str = "https://github.com/cofob/cfbrouter";
const DAY: u64 = 86_400;

#[derive(Default, Debug, PartialEq, Clone, Copy)]
struct Schedule {
    enabled: bool,
    last_check: u64,
}

impl Schedule {
    fn load(dir: &Path) -> Self {
        let path = dir.join("updates.json");
        let Some(value) = fs::read(path)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok())
        else {
            return Self::default();
        };
        Self {
            enabled: value["enabled"] == true,
            last_check: value["last_check"].as_u64().unwrap_or_default(),
        }
    }

    fn save(self, dir: &Path) -> io::Result<()> {
        fs::create_dir_all(dir)?;
        let mut file = tempfile::NamedTempFile::new_in(dir)?;
        let state = serde_json::json!({"enabled":self.enabled, "last_check":self.last_check});
        serde_json::to_writer(&mut file, &state)?;
        file.persist(dir.join("updates.json"))?;
        Ok(())
    }

    fn delay(self, now: u64) -> Option<Duration> {
        self.enabled.then(|| {
            let elapsed = now.checked_sub(self.last_check).unwrap_or(DAY);
            Duration::from_secs(DAY.saturating_sub(elapsed))
        })
    }
}

fn copy_limited(input: impl Read, output: &mut impl Write, limit: u64) -> io::Result<()> {
    let count = io::copy(&mut input.take(limit + 1), output)?;
    if count == 0 || count > limit {
        return Err(io::Error::other("Unexpected update response size"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn checks_require_opt_in_and_respect_restarts() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path();
        assert_eq!(Schedule::load(path).delay(DAY), None);
        let mut schedule = Schedule {
            enabled: true,
            last_check: DAY,
        };
        schedule.save(path).unwrap();
        let loaded = Schedule::load(path);
        assert_eq!(loaded.delay(DAY), Some(Duration::from_secs(DAY)));
        assert_eq!(loaded.delay(DAY + 1), Some(Duration::from_secs(DAY - 1)));
        assert_eq!(loaded.delay(2 * DAY), Some(Duration::ZERO));
        assert_eq!(loaded.delay(DAY - 1), Some(Duration::ZERO));
        schedule.enabled = false;
        schedule.save(path).unwrap();
        assert_eq!(Schedule::load(path).delay(2 * DAY), None);
        fs::write(path.join("updates.json"), "{").unwrap();
        assert_eq!(Schedule::load(path).delay(2 * DAY), None);
    }

    #[test]
    fn rejects_empty_or_oversized_downloads() {
        assert!(copy_limited(&b""[..], &mut io::sink(), 4).is_err());
        assert!(copy_limited(&b"1234"[..], &mut io::sink(), 4).is_ok());
        assert!(copy_limited(&b"12345"[..], &mut io::sink(), 4).is_err());
    }
}
