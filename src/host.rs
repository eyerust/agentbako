use std::{fmt, time::SystemTime};

use crate::{
    agent::{Agent, Remote},
    choices::{Choices, Profile},
    name::BoxName,
    notice::Notice,
    resources::Shortage,
};

/// Everything agentbako asks of the machine. Podman implements it; tests use a fake.
pub trait Host {
    /// Every name with a definition or files on disk, so nothing left behind can be overlooked.
    fn names(&self) -> anyhow::Result<Vec<BoxName>>;
    fn observe(&self, name: &BoxName) -> anyhow::Result<Observed>;

    fn shortage(&self) -> anyhow::Result<Option<Shortage>>;

    /// Builds one only if there is none for this version of agentbako.
    fn ensure_image(&mut self, profile: Profile) -> anyhow::Result<()>;

    /// Brackets a creation. The mark is durable before anything else is written.
    fn mark_creating(&mut self, name: &BoxName) -> anyhow::Result<()>;
    fn clear_creating(&mut self, name: &BoxName) -> anyhow::Result<()>;

    /// Makes a box that should run. Its choices last until `undefine`.
    fn define(&mut self, name: &BoxName, choices: &Choices) -> anyhow::Result<()>;
    /// Keeps the choices and applies the current settings.
    fn want(&mut self, name: &BoxName, wanted: Wanted) -> anyhow::Result<()>;
    /// None without a definition.
    fn choices(&self, name: &BoxName) -> anyhow::Result<Option<Choices>>;
    fn undefine(&mut self, name: &BoxName) -> anyhow::Result<()>;
    /// Fails if the folder exists. The mark records it as made by this creation, even if the
    /// power is cut at any point.
    fn create_folder(&mut self, name: &BoxName, folder: Folder) -> anyhow::Result<()>;
    fn delete_folder(&mut self, name: &BoxName, folder: Folder) -> anyhow::Result<()>;

    /// Returns once the box is up, with instructions and Git identity as they are now.
    fn start(&mut self, name: &BoxName) -> anyhow::Result<()>;
    /// Returns once the container is gone. Succeeds if there was none.
    fn stop(&mut self, name: &BoxName) -> anyhow::Result<()>;

    /// Every start uses the newest image, so this only concerns a box that is running.
    fn runs_old_image(&self, name: &BoxName) -> anyhow::Result<bool>;
    /// At its limit, so nothing new can start in it.
    fn has_too_many_processes(&self, name: &BoxName) -> anyhow::Result<bool>;
    fn last_notice(&self, name: &BoxName) -> anyhow::Result<Option<Notice>>;

    /// Opens a shell in the workspace and returns its exit code.
    fn enter(&self, name: &BoxName) -> anyhow::Result<i32>;
    fn is_logged_in(&self, name: &BoxName, agent: Agent) -> anyhow::Result<bool>;
    /// Hands the terminal to the agent's own login.
    fn log_in(&self, name: &BoxName, agent: Agent) -> anyhow::Result<()>;
    /// Restarts it if it is up. Also on every later start of the box, until its home is deleted.
    fn enable_remote(&mut self, name: &BoxName, agent: Agent) -> anyhow::Result<()>;
    /// Fails if the box does not answer within a few seconds.
    fn remote(&self, name: &BoxName, agent: Agent) -> anyhow::Result<Remote>;
}

/// The two folders that outlive a stop. Everything else in a box is reset.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Folder {
    Workspace,
    Home,
}

impl fmt::Display for Folder {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Workspace => "workspace",
            Self::Home => "home",
        })
    }
}

/// What the owner last asked for. Stored in the unit file, so it survives a reboot.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Wanted {
    Running,
    Stopped,
}

/// The folders that an unfinished creation made itself. Undoing it may delete these only.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Made {
    pub workspace: bool,
    pub home: bool,
}

#[derive(Clone, Copy, Debug)]
pub struct Observed {
    pub creating: Option<Made>,
    pub definition: Option<Wanted>,
    pub has_workspace: bool,
    pub has_home: bool,
    pub is_running: bool,
    /// When a folder was last added or deleted: the removal date of a kept workspace.
    pub changed: SystemTime,
}
