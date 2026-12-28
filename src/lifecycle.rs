use std::time::SystemTime;

use crate::{
    agent::{Agent, Remote},
    choices::Choices,
    host::{Folder, Host, Observed, Wanted},
    name::BoxName,
    notice::Notice,
    resources::Shortage,
};

/// Derived from the host on every command. agentbako keeps no database.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BoxState {
    Absent,
    Running,
    Stopped,
    /// Should be running, but is not.
    Down,
    /// Should be stopped, but is not.
    StillRunning,
    /// Removed, with its workspace kept.
    Kept {
        since: SystemTime,
    },
    /// Cut off before it finished or undid itself.
    CreationInterrupted,
    /// The box is gone, but its home is not.
    RemovalInterrupted,
    /// Deleted outside agentbako.
    Missing(Folder),
}

impl From<Observed> for BoxState {
    fn from(seen: Observed) -> Self {
        if seen.creating.is_some() {
            return Self::CreationInterrupted;
        }
        match (seen.definition, seen.has_workspace, seen.has_home) {
            (None, false, false) => Self::Absent,
            (None, true, false) => Self::Kept { since: seen.changed },
            (None, _, true) => Self::RemovalInterrupted,
            (Some(_), false, _) => Self::Missing(Folder::Workspace),
            (Some(_), true, false) => Self::Missing(Folder::Home),
            (Some(wanted), true, true) => match (wanted, seen.is_running) {
                (Wanted::Running, true) => Self::Running,
                (Wanted::Stopped, false) => Self::Stopped,
                (Wanted::Running, false) => Self::Down,
                (Wanted::Stopped, true) => Self::StillRunning,
            },
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error(transparent)]
    Refused(#[from] Refusal),
    #[error(transparent)]
    Host(#[from] anyhow::Error),
}

/// Nothing was changed. The command line turns some of these into questions.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum Refusal {
    #[error("no such box")]
    NoSuchBox,
    #[error("the box already exists")]
    AlreadyExists,
    #[error("a workspace from a removed box exists")]
    WorkspaceKept,
    #[error("the box is stopped")]
    Stopped,
    #[error("the {0} is missing")]
    Missing(Folder),
    #[error("removal was interrupted")]
    RemovalInterrupted,
    #[error("{0}")]
    Shortage(Shortage),
    #[error("the box was changed in the meantime")]
    Changed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeptWorkspace {
    Refuse,
    Reuse,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Removal {
    KeepWorkspace,
    DeleteWorkspace,
}

/// Why a running box could not be asked about its agents.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Trouble {
    TooManyProcesses,
    NotResponding,
}

#[derive(Debug)]
pub struct Listed {
    pub name: BoxName,
    pub state: BoxState,
    /// None for a kept workspace.
    pub choices: Option<Choices>,
    /// Agents whose remote control should be up but is not.
    pub unreachable: Result<Vec<Agent>, Trouble>,
    pub update_waiting: bool,
    pub notice: Option<Notice>,
}

/// Callers hold the host-wide lock, so an unfinished creation is always a dead one.
pub struct Boxes<H> {
    pub host: H,
}

impl<H: Host> Boxes<H> {
    pub fn state(&self, name: &BoxName) -> Result<BoxState, Error> {
        Ok(self.host.observe(name)?.into())
    }

    pub fn list(&self) -> Result<Vec<Listed>, Error> {
        let mut listed = Vec::new();
        for name in self.host.names()? {
            let state = self.state(&name)?;
            if state == BoxState::Absent {
                continue;
            }
            // One bad box must not hide the others.
            let is_running = state == BoxState::Running;
            let unreachable = if is_running { self.unreachable(&name) } else { Ok(Vec::new()) };
            let update_waiting = is_running && self.host.runs_old_image(&name).unwrap_or(false);
            let notice = self.host.last_notice(&name)?;
            let choices = self.host.choices(&name)?;
            listed.push(Listed { name, state, choices, unreachable, update_waiting, notice });
        }
        Ok(listed)
    }

    fn unreachable(&self, name: &BoxName) -> Result<Vec<Agent>, Trouble> {
        if self.host.has_too_many_processes(name).unwrap_or(false) {
            return Err(Trouble::TooManyProcesses);
        }
        let mut unreachable = Vec::new();
        for agent in Agent::ALL {
            match self.host.remote(name, agent) {
                Ok(Remote::Down) => unreachable.push(agent),
                Ok(_) => {}
                Err(_) => return Err(Trouble::NotResponding),
            }
        }
        Ok(unreachable)
    }

    /// Lets the command line ask for choices only when there is something to create. Returns
    /// whether a new workspace is needed.
    pub fn prepare_creation(&mut self, name: &BoxName, kept: KeptWorkspace) -> Result<bool, Error> {
        self.undo_interrupted_creations(name)?;
        match (self.state(name)?, kept) {
            (BoxState::Absent, _) => Ok(true),
            (BoxState::Kept { .. }, KeptWorkspace::Reuse) => Ok(false),
            (BoxState::Kept { .. }, KeptWorkspace::Refuse) => Err(Refusal::WorkspaceKept.into()),
            (BoxState::RemovalInterrupted, _) => Err(Refusal::RemovalInterrupted.into()),
            _ => Err(Refusal::AlreadyExists.into()),
        }
    }

    pub fn create(
        &mut self,
        name: &BoxName,
        kept: KeptWorkspace,
        choices: &Choices,
    ) -> Result<(), Error> {
        let needs_workspace = self.prepare_creation(name, kept)?;
        self.require_resources()?;
        self.host.ensure_image(choices.profile)?;
        self.host.mark_creating(name)?;
        if let Err(error) = self.build(name, needs_workspace, choices) {
            // If undoing fails too, the mark remains and the next change tries again.
            let _ = self.undo_if_interrupted(name);
            return Err(error);
        }
        Ok(())
    }

    fn build(
        &mut self,
        name: &BoxName,
        needs_workspace: bool,
        choices: &Choices,
    ) -> Result<(), Error> {
        if needs_workspace {
            self.host.create_folder(name, Folder::Workspace)?;
        }
        self.host.create_folder(name, Folder::Home)?;
        self.host.define(name, choices)?;
        self.host.start(name)?;
        Ok(self.host.clear_creating(name)?)
    }

    /// Runs before every change to a box. Leftovers of another box must not get in its way.
    fn undo_interrupted_creations(&mut self, changing: &BoxName) -> Result<(), Error> {
        for name in self.host.names()? {
            if name != *changing {
                let _ = self.undo_if_interrupted(&name);
            }
        }
        self.undo_if_interrupted(changing)
    }

    fn undo_if_interrupted(&mut self, name: &BoxName) -> Result<(), Error> {
        let seen = self.host.observe(name)?;
        let Some(made) = seen.creating else { return Ok(()) };
        // A box only starts after its home was made, so before that no container can be ours.
        if seen.definition.is_some() || made.home {
            self.host.stop(name)?;
            self.host.undefine(name)?;
        }
        if made.home {
            self.host.delete_folder(name, Folder::Home)?;
        }
        if made.workspace {
            self.host.delete_folder(name, Folder::Workspace)?;
        }
        Ok(self.host.clear_creating(name)?)
    }

    pub fn start(&mut self, name: &BoxName) -> Result<(), Error> {
        self.undo_interrupted_creations(name)?;
        match self.state(name)? {
            BoxState::Running => Ok(()),
            BoxState::Stopped | BoxState::Down | BoxState::StillRunning => {
                self.require_resources()?;
                let choices = self.host.choices(name)?.unwrap_or_default();
                self.host.ensure_image(choices.profile)?;
                self.host.want(name, Wanted::Running)?;
                Ok(self.host.start(name)?)
            }
            state => Err(refusal(state).into()),
        }
    }

    pub fn stop(&mut self, name: &BoxName) -> Result<(), Error> {
        self.undo_interrupted_creations(name)?;
        match self.state(name)? {
            BoxState::Stopped => Ok(()),
            BoxState::Running | BoxState::Down | BoxState::StillRunning | BoxState::Missing(_) => {
                // A full disk prevents the first step, which is no time to leave a box running.
                let defined = self.host.want(name, Wanted::Stopped);
                self.host.stop(name)?;
                Ok(defined?)
            }
            state => Err(refusal(state).into()),
        }
    }

    /// The home goes, the workspace stays unless asked otherwise.
    pub fn remove(&mut self, name: &BoxName, removal: Removal) -> Result<(), Error> {
        self.undo_interrupted_creations(name)?;
        self.prepare_removal(name, removal)?;
        self.host.stop(name)?;
        self.host.undefine(name)?;
        self.host.delete_folder(name, Folder::Home)?;
        if removal == Removal::DeleteWorkspace {
            self.host.delete_folder(name, Folder::Workspace)?;
        }
        Ok(())
    }

    /// Removes only what the owner was asked about.
    pub fn remove_confirmed(
        &mut self,
        name: &BoxName,
        removal: Removal,
        asked_about: SystemTime,
    ) -> Result<(), Error> {
        if self.host.observe(name)?.changed != asked_about {
            return Err(Refusal::Changed.into());
        }
        self.remove(name, removal)
    }

    /// Lets the command line ask for confirmation only when there is something to remove. The
    /// answer may be no, so other boxes are left alone. Returns when its folders last changed.
    pub fn prepare_removal(
        &mut self,
        name: &BoxName,
        removal: Removal,
    ) -> Result<SystemTime, Error> {
        self.undo_if_interrupted(name)?;
        match (self.state(name)?, removal) {
            (BoxState::Absent, _) | (BoxState::Kept { .. }, Removal::KeepWorkspace) => {
                Err(Refusal::NoSuchBox.into())
            }
            _ => Ok(self.host.observe(name)?.changed),
        }
    }

    /// Also starts a stopped box. Everything that can fail for a known reason comes first, while
    /// the box still runs. It is never marked as stopped, so after a power cut it comes back.
    pub fn restart(&mut self, name: &BoxName) -> Result<(), Error> {
        self.undo_interrupted_creations(name)?;
        if !matches!(self.state(name)?, BoxState::Running | BoxState::Down | BoxState::StillRunning)
        {
            return self.start(name);
        }
        self.require_resources()?;
        let choices = self.host.choices(name)?.unwrap_or_default();
        self.host.ensure_image(choices.profile)?;
        // Building an image may have used up the space.
        self.require_resources()?;
        self.host.stop(name)?;
        // Only now, because this records which devices the box gets.
        self.host.want(name, Wanted::Running)?;
        Ok(self.host.start(name)?)
    }

    /// False if it no longer needs to: the owner may have stopped or restarted it meanwhile.
    pub fn restart_for_update(&mut self, name: &BoxName) -> Result<bool, Error> {
        if self.state(name)? != BoxState::Running || !self.host.runs_old_image(name)? {
            return Ok(false);
        }
        self.restart(name)?;
        Ok(true)
    }

    pub fn enable_remote(&mut self, name: &BoxName, agent: Agent) -> Result<(), Error> {
        self.undo_interrupted_creations(name)?;
        Ok(self.host.enable_remote(name, agent)?)
    }

    fn require_resources(&self) -> Result<(), Error> {
        match self.host.shortage()? {
            Some(shortage) => Err(Refusal::Shortage(shortage).into()),
            None => Ok(()),
        }
    }

    /// Shared first step of `enter` and `login`.
    pub fn require_running(&self, name: &BoxName) -> Result<(), Error> {
        match self.state(name)? {
            BoxState::Running => Ok(()),
            // One that is still running may be about to go away.
            BoxState::Stopped | BoxState::Down | BoxState::StillRunning => {
                Err(Refusal::Stopped.into())
            }
            state => Err(refusal(state).into()),
        }
    }
}

/// Why a box in this state cannot be started, stopped or used.
fn refusal(state: BoxState) -> Refusal {
    match state {
        BoxState::Missing(folder) => Refusal::Missing(folder),
        BoxState::RemovalInterrupted => Refusal::RemovalInterrupted,
        _ => Refusal::NoSuchBox,
    }
}
