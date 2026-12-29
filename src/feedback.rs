//! Brings what agents and the owner said in some boxes to the one box that learns from it. There
//! is one copy, and each `collect` replaces it.

use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, Permissions},
    io::{self, Read},
    os::unix::fs::PermissionsExt,
    path::{Component, Path, PathBuf},
};

use anyhow::{Context, bail, ensure};
use bytesize::ByteSize;
use rustix::fs::{CWD, RenameFlags, renameat_with};
use serde::Deserialize;

use crate::{
    agent::Agent, instructions::Layer, name::BoxName, podman::check_interrupt, private::Known, ui,
};

/// Where the receiving box sees its folder, read-only.
pub const IN_BOX: &str = "/run/agentbako/feedback";

/// In that folder. Replaced as a whole.
const COPY: &str = "conversations";

/// Also in that folder, because SELinux lets the box read only what was made there.
const MAKING: &str = "making";

/// Far more than a conversation needs. It has to fit into memory to be masked.
const MAX_FILE: ByteSize = ByteSize::mib(256);

/// The names of boxes on both sides. There is no copy without a box that receives it.
#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct FeedbackSettings {
    pub to: Option<BoxName>,
    pub from: BTreeSet<BoxName>,
}

/// What `collect` needs from the machine. Podman implements it; tests use plain folders.
pub trait Sharing {
    type Archive: Read;

    fn boxes(&self) -> anyhow::Result<Vec<BoxName>>;
    /// What `ARCHIVE` prints for the home of this box, running or not. Reading to the end fails if
    /// the archive is incomplete.
    fn archive(&self, name: &BoxName) -> anyhow::Result<Self::Archive>;
    /// On the host. The box sees it as `IN_BOX` if it receives feedback.
    fn folder(&self, name: &BoxName) -> PathBuf;
    /// How much a new copy may take up, next to the old one.
    fn space(&self) -> anyhow::Result<ByteSize>;
}

/// For `bash -c`, with the home as its argument. The box controls what is in there, so this runs
/// where nothing else can be reached. Logins are in other folders. `remote-control` holds
/// conversations a second time.
pub const ARCHIVE: &str = r#"
    set -e
    cd "$1"
    names=$(mktemp)
    trap 'rm -f "$names"' EXIT
    search() { [ ! -d "$1" ] || find "$@" -type f -print0 >> "$names"; }
    search .claude/projects ! -path '*/remote-control/*' \
        \( -name '*.jsonl' -o -path '*/tool-results/*.txt' \)
    search .codex/sessions -name '*.jsonl'
    search .codex/archived_sessions -name '*.jsonl'
    search .gemini/antigravity-cli/brain \
        \( -path '*/logs/transcript_full.jsonl' -o -path '*/steps/*/output.txt' \)
    # 1 means that an agent went on writing meanwhile.
    tar --create --file=- --null --files-from="$names" --hard-dereference || [ $? = 1 ]"#;

/// Even an empty file takes up some of the disk.
const MIN_ON_DISK: u64 = 4 << 10;

/// What one box contributed.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Shared {
    /// Including those of subagents.
    pub conversations: BTreeMap<Agent, u32>,
    pub size: ByteSize,
    pub masked: usize,
}

/// Replaces the one copy, or fails and leaves it as it was.
pub fn collect(
    settings: &FeedbackSettings,
    machine: &impl Sharing,
    known: &Known,
) -> anyhow::Result<BTreeMap<BoxName, Shared>> {
    let boxes = machine.boxes()?;
    let named = settings.to.iter().chain(&settings.from);
    for name in named {
        ensure!(boxes.contains(name), "there is no box {name}. Correct it with: agentbako config");
    }
    // A killed collect may have left one in a box that no longer receives.
    for name in &boxes {
        remove(&machine.folder(name).join(MAKING))?;
    }
    let mut shared = BTreeMap::new();
    if let Some(to) = &settings.to {
        let mut making = Making::begin(machine.folder(to), machine.space()?)?;
        for name in &settings.from {
            let it = machine.archive(name).and_then(|archive| making.add(name, archive, known));
            let it = it.with_context(|| format!("could not read the conversations of {name}"))?;
            shared.insert(name.clone(), it);
        }
        check_interrupt()?;
        making.publish()?;
    }
    // Last, so that a failure never costs the only copy.
    for other in boxes.iter().filter(|it| Some(*it) != settings.to.as_ref()) {
        remove(&machine.folder(other).join(COPY))?;
    }
    Ok(shared)
}

/// An unfinished copy in the folder of the box that receives it. Deleted unless it is published.
struct Making {
    folder: PathBuf,
    copy: PathBuf,
    space: u64,
}

impl Making {
    fn begin(folder: PathBuf, space: ByteSize) -> anyhow::Result<Self> {
        let copy = folder.join(COPY);
        let folder = folder.join(MAKING);
        create_folder(&folder)?;
        Ok(Self { folder, copy, space: space.as_u64() })
    }

    fn add(&mut self, name: &BoxName, archive: impl Read, known: &Known) -> anyhow::Result<Shared> {
        let mut shared = Shared::default();
        let mut archive = tar::Archive::new(archive);
        for entry in archive.entries()? {
            check_interrupt()?;
            let mut entry = entry?;
            let (agent, path) = place(&entry.path()?)?;
            ensure!(entry.size() <= MAX_FILE.as_u64(), "{} is too large", shown(&path));
            let mut text = Vec::new();
            entry.read_to_end(&mut text)?;
            let masked = known.without_secrets_in(&text);
            let size = masked.text.len() as u64;
            let left = self.space.checked_sub(size.max(MIN_ON_DISK));
            self.space = left.context("there is not enough disk space for a copy")?;

            let file = self.folder.join(name.to_string()).join(agent.id()).join(&path);
            create_folder(file.parent().context("a file needs a folder")?)?;
            fs::write(&file, &masked.text)?;
            fs::set_permissions(&file, Permissions::from_mode(0o644))?;

            if path.extension().is_some_and(|it| it == "jsonl") {
                *shared.conversations.entry(agent).or_default() += 1;
            }
            shared.size += size;
            shared.masked += masked.count;
        }
        // Only its end tells whether it is complete.
        io::copy(&mut archive.into_inner(), &mut io::sink())?;
        Ok(shared)
    }

    /// At once, so a box that reads it sees either the old or the new one.
    fn publish(self) -> anyhow::Result<()> {
        create_folder(&self.copy)?;
        Ok(renameat_with(CWD, &self.folder, CWD, &self.copy, RenameFlags::EXCHANGE)?)
    }
}

impl Drop for Making {
    fn drop(&mut self) {
        let _ = remove(&self.folder);
    }
}

/// Which agent wrote it, and where it belongs in that agent's part of the copy.
fn place(path: &Path) -> anyhow::Result<(Agent, PathBuf)> {
    let is_plain = path.components().all(|it| matches!(it, Component::Normal(_)));
    let found = Agent::ALL.into_iter().find_map(|agent| {
        let mut folders = agent.conversations().iter();
        Some((agent, folders.find_map(|it| path.strip_prefix(it).ok())?.to_owned()))
    });
    match found {
        Some(found) if is_plain => Ok(found),
        _ => bail!("{} is not a conversation", shown(path)),
    }
}

/// The box chose the name, so it could contain commands for the terminal.
fn shown(path: &Path) -> String {
    ui::plain(&path.to_string_lossy())
}

/// With those above it that are missing. Boxes run as other users, whatever the owner's umask says.
pub(crate) fn create_folder(path: &Path) -> anyhow::Result<()> {
    if path.is_dir() {
        return Ok(());
    }
    create_folder(path.parent().context("a folder needs a parent")?)?;
    fs::create_dir(path)?;
    Ok(fs::set_permissions(path, Permissions::from_mode(0o755))?)
}

fn remove(folder: &Path) -> anyhow::Result<()> {
    match fs::remove_dir_all(folder) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error.into()),
        _ => Ok(()),
    }
}

/// Only for the box that receives.
pub fn layer() -> Layer {
    let rules = include_str!("../instructions/feedback.md");
    Layer { source: "feedback", rules: rules.into(), skills: &[] }
}
