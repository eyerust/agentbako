//! Btrfs updates its number for free space only every 30 seconds or so. A fast program can write
//! more than the space that is kept free in that time, so the guard has to ask for a new number.

use std::{
    fs::{self, File},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, TryLockError},
    thread,
};

use anyhow::Context;
use bytesize::ByteSize;

/// Asking makes the disk write everything down, so it has to be worth it.
const WORTH_ASKING: ByteSize = ByteSize::mb(250);

/// When the number for free space was last known to be right.
#[derive(Clone, Copy, Debug)]
struct Checked {
    free: ByteSize,
    /// Everything written since the machine started, on any disk.
    written: ByteSize,
}

pub struct Disk {
    folder: PathBuf,
    /// Locked while a new number is on its way.
    checked: Arc<Mutex<Option<Checked>>>,
}

impl Disk {
    pub fn new(folder: &Path) -> Self {
        Self { folder: folder.into(), checked: Arc::default() }
    }

    /// Asks for a new number if the true one may already be below `min`.
    pub fn watch(&self, min: ByteSize) -> anyhow::Result<()> {
        let checked = match self.checked.try_lock() {
            Ok(checked) => *checked,
            Err(TryLockError::WouldBlock) => return Ok(()),
            Err(error) => anyhow::bail!("{error}"),
        };
        let waiting =
            kilobytes("/proc/meminfo", "Dirty:")? + kilobytes("/proc/meminfo", "Writeback:")?;
        if !may_be_below(min, checked, written()?, waiting) {
            return Ok(());
        }
        // It can take seconds, and the guard has to watch memory meanwhile.
        let (folder, checked) = (self.folder.clone(), self.checked.clone());
        thread::spawn(move || {
            let Ok(mut checked) = checked.lock() else { return };
            match check(&folder) {
                Ok(new) => *checked = Some(new),
                Err(error) => eprintln!("could not check the free disk space: {error:#}"),
            }
        });
        Ok(())
    }
}

/// What is written while this runs counts as written after it.
fn check(folder: &Path) -> anyhow::Result<Checked> {
    let written = written()?;
    rustix::fs::syncfs(File::open(folder)?)?;
    let disk = rustix::fs::statvfs(folder)?;
    Ok(Checked { free: ByteSize::b(disk.f_bavail * disk.f_frsize), written })
}

/// Assumes that everything written since took up new space on this disk.
fn may_be_below(
    min: ByteSize,
    checked: Option<Checked>,
    written: ByteSize,
    waiting: ByteSize,
) -> bool {
    let Some(checked) = checked else { return true };
    let since = (written + waiting).as_u64().saturating_sub(checked.written.as_u64());
    since >= WORTH_ASKING.as_u64() && checked.free.as_u64().saturating_sub(since) < min.as_u64()
}

fn written() -> anyhow::Result<ByteSize> {
    kilobytes("/proc/vmstat", "pgpgout ")
}

fn kilobytes(file: &str, key: &str) -> anyhow::Result<ByteSize> {
    let text = fs::read_to_string(file)?;
    let line = text.lines().find_map(|line| line.strip_prefix(key));
    let number = line.and_then(|line| line.split_whitespace().next()?.parse().ok());
    number.map(ByteSize::kib).with_context(|| format!("{file} lacks {key}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 80 GB were free when 1000 GB had been written.
    fn asks(written: u64, waiting: u64) -> bool {
        let checked = Checked { free: ByteSize::gb(80), written: ByteSize::gb(1000) };
        let (written, waiting) = (ByteSize::gb(written), ByteSize::gb(waiting));
        may_be_below(ByteSize::gb(50), Some(checked), written, waiting)
    }

    #[test]
    fn a_new_number_is_needed_once_enough_was_written_to_reach_the_limit() {
        assert!(!asks(1030, 0));
        assert!(asks(1031, 0));
    }

    #[test]
    fn data_that_still_waits_in_memory_counts_too() {
        assert!(!asks(1010, 20));
        assert!(asks(1010, 21));
    }

    #[test]
    fn nothing_is_known_after_a_start() {
        assert!(may_be_below(ByteSize::gb(50), None, ByteSize::b(0), ByteSize::b(0)));
    }
}
