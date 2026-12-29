//! Decides what keeps boxes from freezing the machine or filling its disk.

use std::time::Duration;

use bytesize::ByteSize;

use crate::{config::Settings, name::BoxName, resources::Resources};

/// Room for the few small processes that keep empty boxes running.
const MIN_LIMIT: ByteSize = ByteSize::mib(512);

/// Other programs often need a lot of memory for a moment only.
const PATIENCE: Duration = Duration::from_secs(10);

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

/// Why running boxes cannot go on as they are.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pressure {
    /// There is room to work, but boxes hold more than is left for them.
    BoxesTooLarge,
    /// Other programs need nearly everything below the limit.
    NoRoom,
    DiskFull,
}

pub struct Seen {
    pub resources: Resources,
    /// What all boxes hold and the kernel cannot drop.
    pub boxes_memory: ByteSize,
    /// How long the pressure has been the same.
    pub lasted: Duration,
    /// Only filled under pressure.
    pub usage: Vec<Usage>,
    /// Boxes that should run but do not. Only filled while there is room and none is starting.
    pub waiting: Vec<BoxName>,
    /// Something was just killed or stopped, here or by the kernel, and its memory is not free yet.
    pub is_freeing_memory: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Decision {
    pub action: Option<Action>,
    /// Of memory, for all boxes together. The kernel enforces it at every allocation, so it holds
    /// between two looks.
    pub limit: ByteSize,
}

/// Whatever stops here should still run, so it starts again once there is room.
#[derive(Debug, PartialEq, Eq)]
pub enum Action {
    KillProcess(Member, Process),
    /// Its memory is in files, which only go with the box.
    KillBox(Member),
    /// With time to finish.
    StopAll,
    /// At once: programs could fill the rest of the disk while they finish.
    KillAll,
    Start(BoxName),
}

pub fn pressure(
    resources: Resources,
    boxes_memory: ByteSize,
    settings: &Settings,
) -> Option<Pressure> {
    if resources.disk_free < settings.min_disk_free {
        Some(Pressure::DiskFull)
    } else if resources.memory_used() < resources.memory_limit(settings.max_memory_used) {
        None
    } else if resources.left_for_boxes(boxes_memory, settings) < resources.room_to_work() {
        Some(Pressure::NoRoom)
    } else {
        Some(Pressure::BoxesTooLarge)
    }
}

pub fn decide(seen: Seen, settings: &Settings) -> Decision {
    let limit = kernel_limit(&seen, settings);
    let Seen { resources, boxes_memory, lasted, usage, waiting, is_freeing_memory } = seen;
    let is_any_running = !usage.is_empty();
    let action = match pressure(resources, boxes_memory, settings) {
        Some(Pressure::DiskFull) => is_any_running.then_some(Action::KillAll),
        _ if is_freeing_memory => None,
        Some(Pressure::BoxesTooLarge) => {
            usage.into_iter().max_by_key(|it| it.memory).map(largest_part)
        }
        Some(Pressure::NoRoom) => (is_any_running && lasted >= PATIENCE).then_some(Action::StopAll),
        None if resources.shortage(settings).is_some() => None,
        // One at a time, since each takes some of the room.
        None => waiting.into_iter().next().map(Action::Start),
    };
    Decision { action, limit }
}

/// Halfway between the setting and a full machine. The kernel charges boxes for the program files
/// they use, so close to its limit it would throw those out and read them again without end. Killing
/// earlier keeps the space in between for them.
fn kernel_limit(seen: &Seen, settings: &Settings) -> ByteSize {
    let spare = seen.resources.memory_reserve(settings.max_memory_used).as_u64() / 2;
    // Never below what they hold, since that would make the kernel kill something at once.
    let growth = seen.resources.memory_available.as_u64().saturating_sub(spare);
    ByteSize::b(seen.boxes_memory.as_u64() + growth).max(MIN_LIMIT)
}

fn largest_part(usage: Usage) -> Action {
    let Usage { of, memory, processes } = usage;
    let killable = || processes.iter().filter(|it| !it.is_init);
    let in_processes: u64 = killable().map(|it| it.memory.as_u64()).sum();
    match killable().max_by_key(|it| it.memory) {
        Some(process) if in_processes >= memory.as_u64() / 2 => {
            Action::KillProcess(of, process.clone())
        }
        _ => Action::KillBox(of),
    }
}
