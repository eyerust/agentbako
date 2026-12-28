//! Memory and disk space of the whole machine, and whether they suffice for boxes.

use std::{fmt, fs, path::Path};

use anyhow::Context;
use bytesize::ByteSize;

use crate::config::{Percent, Settings};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Resources {
    pub memory_total: ByteSize,
    /// What programs could still get, including file contents that the kernel can drop.
    pub memory_available: ByteSize,
    pub disk_free: ByteSize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Shortage {
    Memory { used_percent: u64, max: u64 },
    Disk { free: ByteSize, min: ByteSize },
}

impl Resources {
    /// `folder` is on the disk that boxes use.
    pub fn now(folder: &Path) -> anyhow::Result<Self> {
        let report = fs::read_to_string("/proc/meminfo")?;
        let memory = |key: &str| {
            let line = report.lines().find_map(|line| line.strip_prefix(key)?.strip_prefix(':'));
            let count = line.and_then(|line| line.trim().strip_suffix(" kB")?.parse().ok());
            count.map(ByteSize::kib).with_context(|| format!("/proc/meminfo lacks {key}"))
        };
        let disk = rustix::fs::statvfs(folder)?;
        Ok(Self {
            memory_total: memory("MemTotal")?,
            memory_available: memory("MemAvailable")?,
            disk_free: ByteSize::b(disk.f_bavail * disk.f_frsize),
        })
    }

    pub fn shortage(self, settings: &Settings) -> Option<Shortage> {
        let max = settings.max_memory_used.get();
        if self.disk_free < settings.min_disk_free {
            Some(Shortage::Disk { free: self.disk_free, min: settings.min_disk_free })
        } else if self.memory_available <= self.memory_reserve(settings.max_memory_used) {
            Some(Shortage::Memory { used_percent: self.memory_used_percent(), max })
        } else {
            None
        }
    }

    pub fn memory_used_percent(self) -> u64 {
        100 - (100 * self.memory_available.as_u64()).div_ceil(self.memory_total.as_u64())
    }

    /// What boxes must leave free.
    pub fn memory_reserve(self, max_used: Percent) -> ByteSize {
        ByteSize::b(self.memory_total.as_u64() / 100 * (100 - max_used.get()))
    }
}

impl fmt::Display for Shortage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Memory { used_percent, max } => write!(
                f,
                "the machine's memory is {used_percent}% used, boxes can start below {max}%"
            ),
            Self::Disk { free, min } => write!(
                f,
                "{} of disk space is free, boxes can start above {}",
                free.display().si(),
                min.display().si()
            ),
        }
    }
}
