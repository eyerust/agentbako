//! Memory and disk space of the whole machine, and whether they suffice for boxes.

use std::{fmt, fs, path::Path};

use anyhow::Context;
use bytesize::ByteSize;

use crate::config::{Percent, Settings};

/// Boxes stop below the owner's minimum and start again only above it, or they would do both in turn.
const DISK_MARGIN: ByteSize = ByteSize::gb(2);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Resources {
    pub memory_total: ByteSize,
    /// What programs could still get, including file contents that the kernel can drop.
    pub memory_available: ByteSize,
    pub disk_free: ByteSize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Shortage {
    /// What is unused below the owner's limit.
    Memory {
        unused: ByteSize,
        needed: ByteSize,
    },
    Disk {
        free: ByteSize,
        needed: ByteSize,
    },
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

    /// Whether a box may start. It needs more than running boxes do to go on, or it would be stopped
    /// again right away.
    pub fn shortage(self, settings: &Settings) -> Option<Shortage> {
        let unused =
            saturating_sub(self.memory_limit(settings.max_memory_used), self.memory_used());
        let disk_needed = settings.min_disk_free + DISK_MARGIN;
        if self.disk_free < disk_needed {
            Some(Shortage::Disk { free: self.disk_free, needed: disk_needed })
        } else if unused < self.room_to_work() {
            Some(Shortage::Memory { unused, needed: self.room_to_work() })
        } else {
            None
        }
    }

    /// What agentbako itself may fill without stopping boxes or keeping them from starting.
    pub fn spare_disk(self, settings: &Settings) -> ByteSize {
        saturating_sub(self.disk_free, settings.min_disk_free + DISK_MARGIN)
    }

    /// Other programs come first. Boxes share the rest below the owner's limit.
    pub fn left_for_boxes(self, boxes: ByteSize, settings: &Settings) -> ByteSize {
        let others = saturating_sub(self.memory_used(), boxes);
        saturating_sub(self.memory_limit(settings.max_memory_used), others)
    }

    /// With less than this, boxes cannot do anything useful. One whose agents only wait for work
    /// holds about 300 MB.
    pub fn room_to_work(self) -> ByteSize {
        ByteSize::b(self.memory_total.as_u64() / 10).min(ByteSize::gb(2))
    }

    pub fn memory_used(self) -> ByteSize {
        saturating_sub(self.memory_total, self.memory_available)
    }

    pub fn memory_limit(self, max_used: Percent) -> ByteSize {
        ByteSize::b(self.memory_total.as_u64() / 100 * max_used.get())
    }

    pub fn memory_used_percent(self) -> u64 {
        100 - (100 * self.memory_available.as_u64()).div_ceil(self.memory_total.as_u64())
    }

    /// What boxes must leave free.
    pub fn memory_reserve(self, max_used: Percent) -> ByteSize {
        ByteSize::b(self.memory_total.as_u64() / 100 * (100 - max_used.get()))
    }
}

fn saturating_sub(from: ByteSize, what: ByteSize) -> ByteSize {
    ByteSize::b(from.as_u64().saturating_sub(what.as_u64()))
}

impl fmt::Display for Shortage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Memory { unused: ByteSize(0), needed } => write!(
                f,
                "memory use is above your limit, a box needs {} below it to start",
                needed.display().si()
            ),
            Self::Memory { unused, needed } => write!(
                f,
                "{} of memory is unused below your limit, a box needs {} to start",
                unused.display().si(),
                needed.display().si()
            ),
            Self::Disk { free, needed } => write!(
                f,
                "{} of disk space is free, a box needs {} to start",
                free.display().si(),
                needed.display().si()
            ),
        }
    }
}
