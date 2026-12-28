//! Decides what keeps boxes from freezing the machine or filling its disk.

use bytesize::ByteSize;

use crate::{
    config::Settings,
    name::BoxName,
    resources::{Resources, Shortage},
};

/// Room for the few small processes that keep empty boxes running.
const MIN_LIMIT: ByteSize = ByteSize::mib(512);

/// About what an empty box holds. Killing that would not help.
const WORTH_KILLING: ByteSize = ByteSize::mib(64);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Process {
    pub id: u32,
    pub name: String,
    pub memory: ByteSize,
    /// The box's own first process. Killing it would stop the box.
    pub is_init: bool,
}

/// Shares the limit with all others.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Member {
    Box(BoxName),
    ImageBuild,
}

#[derive(Clone, Debug)]
pub struct Usage {
    pub of: Member,
    /// Counted by the kernel outside the box, so the box cannot hide any.
    pub memory: ByteSize,
    pub processes: Vec<Process>,
}

pub struct Seen {
    pub resources: Resources,
    /// What all boxes hold and the kernel cannot drop.
    pub boxes_memory: ByteSize,
    /// Only filled when memory is short.
    pub usage: Vec<Usage>,
    /// Something was just killed, here or by the kernel, and its memory is not free yet.
    pub kill_pending: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Decision {
    pub kill: Option<Kill>,
    /// Of memory, for all boxes together. The kernel enforces it at every allocation, so it holds
    /// between two looks.
    pub limit: ByteSize,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Kill {
    Process(Member, Process),
    /// A box starts again after this.
    Member(Member),
    /// At once, without time to finish. They stay stopped until the owner starts them.
    AllBoxes,
}

pub fn decide(seen: Seen, settings: &Settings) -> Decision {
    let Seen { resources, boxes_memory, usage, kill_pending } = seen;
    // Halfway between the setting and a full machine. The kernel charges boxes for the program
    // files they use, so close to its limit it would throw those out and read them again without
    // end. Killing earlier keeps the space in between for them.
    let spare = resources.memory_reserve(settings.max_memory_used).as_u64() / 2;
    // Never below what they hold, since that would make the kernel kill something at once.
    let growth = resources.memory_available.as_u64().saturating_sub(spare);
    let limit = ByteSize::b(boxes_memory.as_u64() + growth).max(MIN_LIMIT);
    let kill = match resources.shortage(settings) {
        Some(Shortage::Disk { .. }) => Some(Kill::AllBoxes),
        Some(Shortage::Memory { .. }) if !kill_pending => {
            usage.into_iter().max_by_key(|it| it.memory).and_then(largest_part)
        }
        _ => None,
    };
    Decision { kill, limit }
}

fn largest_part(usage: Usage) -> Option<Kill> {
    let Usage { of, memory, processes } = usage;
    if memory < WORTH_KILLING {
        return None;
    }
    let killable = || processes.iter().filter(|it| !it.is_init);
    let in_processes: u64 = killable().map(|it| it.memory.as_u64()).sum();
    // The rest is in files that are kept in memory, such as in /run. They only go with the box.
    if in_processes < memory.as_u64() / 2 {
        return Some(Kill::Member(of));
    }
    killable().max_by_key(|it| it.memory).cloned().map(|process| Kill::Process(of, process))
}
