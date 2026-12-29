//! Tells agents and the owner what the guard did. Each box has one file of notices next to its
//! folders. The box sees it read-only as /run/agentbako/notices, and `list` shows the last one.

use std::{
    fs::{self, File, Permissions},
    io::{ErrorKind, Write},
    os::unix::fs::PermissionsExt,
    path::Path,
    time::SystemTime,
};

use bytesize::ByteSize;

/// Keeps a box that runs out of memory all day from filling the disk with notices.
const MAX_SIZE: u64 = 64 << 10;
/// In UTC, like the clock in a box.
const TIME: &str = "%Y-%m-%d %H:%MZ";

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
    Killed {
        /// The name comes from inside a box, so it may contain anything.
        process: String,
        memory: ByteSize,
        by_all_boxes: ByteSize,
        left_for_boxes: ByteSize,
    },
    /// It was faster than the guard. The kernel does not say what it killed.
    KilledByKernel,
    /// Its memory was in files, which no process could free.
    BoxKilled,
    NoRoom,
    DiskFull,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Notice {
    pub at: SystemTime,
    pub text: String,
}

impl Event {
    /// One line for the agent: what happened and what to do about it.
    pub fn for_agents(&self) -> String {
        match self {
            Self::Killed { process, memory, by_all_boxes, left_for_boxes } => format!(
                "Out of memory: killed {} ({}). All boxes together used {}, but only {} was left \
                 for them. Use fewer parallel jobs before retrying.",
                process.replace(char::is_control, "?"),
                memory.display().si(),
                by_all_boxes.display().si(),
                left_for_boxes.display().si()
            ),
            Self::KilledByKernel => "Out of memory: the kernel killed a process, because boxes \
                                     grew very fast. Use fewer parallel jobs before retrying."
                .into(),
            Self::BoxKilled => "Out of memory: files that are kept in memory took most of it, so \
                                this box was killed and starts again. Store large files in /tmp or /workspace, \
                                not in /run or /dev/shm."
                .into(),
            Self::NoRoom => "Other programs needed the memory, so this box was stopped. It starts \
                             again once there is room. Nothing in the box caused this. Work in \
                             progress was interrupted. Check it before you continue."
                .into(),
            Self::DiskFull => "The disk was nearly full, so this box was stopped. It starts again \
                               once there is space. Work in progress was interrupted. Check it \
                               before you continue."
                .into(),
        }
    }

    /// Only what happened.
    pub fn for_owner(&self) -> String {
        first_sentence(&self.for_agents())
    }
}

/// The box holds on to this very file, so it is never replaced.
pub fn create(file: &Path) -> anyhow::Result<()> {
    match File::create_new(file) {
        Err(error) if error.kind() == ErrorKind::AlreadyExists => Ok(()),
        // Agents are other users, whatever the owner's umask says.
        created => Ok(created?.set_permissions(Permissions::from_mode(0o644))?),
    }
}

pub fn add(file: &Path, event: &Event) -> anyhow::Result<()> {
    let mut open = fs::OpenOptions::new().append(true).open(file)?;
    if open.metadata()?.len() > MAX_SIZE {
        open.set_len(0)?;
    }
    let now = jiff::Timestamp::now().strftime(TIME);
    Ok(open.write_all(format!("{now} {}\n", event.for_agents()).as_bytes())?)
}

pub fn last(file: &Path) -> anyhow::Result<Option<Notice>> {
    let text = match fs::read_to_string(file) {
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        text => text?,
    };
    let Some(line) = text.lines().last() else { return Ok(None) };
    let text = line.splitn(3, ' ').nth(2).unwrap_or(line);
    Ok(Some(Notice { at: fs::metadata(file)?.modified()?, text: first_sentence(text) }))
}

fn first_sentence(text: &str) -> String {
    text.split(". ").next().unwrap_or(text).to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_owner_sees_what_happened_last() {
        let file = tempfile::NamedTempFile::new().unwrap();
        assert_eq!(last(file.path()).unwrap(), None);
        add(file.path(), &Event::NoRoom).unwrap();
        add(file.path(), &Event::DiskFull).unwrap();
        let text = last(file.path()).unwrap().unwrap().text;
        assert_eq!(text, "The disk was nearly full, so this box was stopped");
    }
}
