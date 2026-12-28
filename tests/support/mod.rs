use std::{
    collections::{BTreeMap, BTreeSet},
    time::{Duration, SystemTime},
};

use agentbako::{
    agent::{Agent, Remote},
    choices::{Choices, Profile},
    host::{Folder, Host, Made, Observed, Wanted},
    lifecycle::Boxes,
    name::BoxName,
    notice::Notice,
    resources::Shortage,
};
use anyhow::{bail, ensure};

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Step {
    Define,
    CreateWorkspace,
    CreateHome,
    DeleteHome,
    Start,
    Stop,
}

type Files = BTreeSet<&'static str>;

#[derive(Default)]
struct FakeBox {
    creating: Option<Made>,
    definition: Option<Wanted>,
    choices: Option<Choices>,
    workspace: Option<Files>,
    home: Option<Files>,
    /// Exists only while the box runs.
    system: Option<Files>,
    dead_agents: BTreeSet<Agent>,
    is_full: bool,
    is_silent: bool,
    /// The image it was last started with.
    image: u32,
}

/// An in-memory machine.
#[derive(Default)]
pub struct FakeHost {
    boxes: BTreeMap<BoxName, FakeBox>,
    fails_at: Option<Step>,
    appears_meanwhile: Option<(Folder, &'static str)>,
    loses_power_at: Option<Step>,
    has_no_power: bool,
    shortage: Option<Shortage>,
    shortage_after_build: Option<Shortage>,
    newest_images: BTreeMap<Profile, u32>,
    pub ensured: Vec<Profile>,
    /// Counts changes to folders, in place of a clock.
    changes: u64,
}

pub fn named(name: &str) -> BoxName {
    name.parse().unwrap()
}

pub fn demo() -> BoxName {
    named("demo")
}

pub type Machine = Boxes<FakeHost>;

pub fn machine() -> Machine {
    Boxes { host: FakeHost::default() }
}

impl FakeHost {
    pub fn save(&mut self, folder: Folder, file: &'static str) {
        self.at(&demo()).folder(folder).as_mut().unwrap().insert(file);
    }
    pub fn install_package(&mut self, package: &'static str) {
        self.at(&demo()).system.as_mut().unwrap().insert(package);
    }
    pub fn has(&mut self, folder: Folder, file: &str) -> bool {
        self.at(&demo()).folder(folder).as_ref().is_some_and(|files| files.contains(file))
    }
    pub fn has_package(&mut self, package: &str) -> bool {
        self.at(&demo()).system.as_ref().is_some_and(|files| files.contains(package))
    }
    pub fn lose(&mut self, folder: Folder) {
        *self.at(&demo()).folder(folder) = None;
    }
    pub fn put_back(&mut self, folder: Folder) {
        *self.at(&demo()).folder(folder) = Some(Files::new());
    }
    pub fn fill_with_processes(&mut self) {
        self.at(&demo()).is_full = true;
    }
    pub fn stop_answering(&mut self) {
        self.at(&demo()).is_silent = true;
    }
    pub fn kill_remote(&mut self, agent: Agent) {
        self.at(&demo()).dead_agents.insert(agent);
    }

    /// Somebody restores a folder from a backup while the image is being built.
    pub fn restore_meanwhile(&mut self, folder: Folder, file: &'static str) {
        self.appears_meanwhile = Some((folder, file));
    }
    pub fn run_short_of(&mut self, shortage: Option<Shortage>) {
        self.shortage = shortage;
    }
    pub fn run_short_during_the_build(&mut self, shortage: Shortage) {
        self.shortage_after_build = Some(shortage);
    }
    pub fn update_image(&mut self, profile: Profile) {
        *self.newest_images.entry(profile).or_default() += 1;
    }
    fn newest_image(&self, name: &BoxName) -> u32 {
        let choices = self.boxes[name].choices.clone().unwrap_or_default();
        self.newest_images.get(&choices.profile).copied().unwrap_or(0)
    }
    pub fn fail_at(&mut self, step: Step) {
        self.fails_at = Some(step);
    }
    /// From this step on nothing works, undoing included, until `reboot`.
    pub fn lose_power_at(&mut self, step: Step) {
        self.loses_power_at = Some(step);
    }
    pub fn reboot(&mut self) {
        self.loses_power_at = None;
        self.has_no_power = false;
        let names: Vec<_> = self.boxes.keys().cloned().collect();
        for name in names {
            let newest = self.newest_image(&name);
            let it = self.at(&name);
            let comes_up = it.definition == Some(Wanted::Running)
                && it.workspace.is_some()
                && it.home.is_some();
            it.system = comes_up.then(Files::new);
            it.image = newest;
        }
    }

    fn at(&mut self, name: &BoxName) -> &mut FakeBox {
        self.boxes.entry(name.clone()).or_default()
    }
    fn change(&mut self, name: &BoxName, step: Option<Step>) -> anyhow::Result<&mut FakeBox> {
        self.has_no_power |= step.is_some() && step == self.loses_power_at;
        ensure!(!self.has_no_power, "no power");
        ensure!(step.is_none() || step != self.fails_at, "simulated failure");
        Ok(self.at(name))
    }
}

impl FakeBox {
    fn folder(&mut self, folder: Folder) -> &mut Option<Files> {
        match folder {
            Folder::Workspace => &mut self.workspace,
            Folder::Home => &mut self.home,
        }
    }
}

impl Host for FakeHost {
    fn names(&self) -> anyhow::Result<Vec<BoxName>> {
        let known = |it: &FakeBox| {
            it.creating.is_some()
                || it.definition.is_some()
                || it.workspace.is_some()
                || it.home.is_some()
        };
        Ok(self.boxes.iter().filter(|(_, it)| known(it)).map(|(name, _)| name.clone()).collect())
    }
    fn observe(&self, name: &BoxName) -> anyhow::Result<Observed> {
        let absent = FakeBox::default();
        let it = self.boxes.get(name).unwrap_or(&absent);
        Ok(Observed {
            creating: it.creating,
            definition: it.definition,
            has_workspace: it.workspace.is_some(),
            has_home: it.home.is_some(),
            is_running: it.system.is_some(),
            changed: SystemTime::UNIX_EPOCH + Duration::from_secs(self.changes),
        })
    }
    fn shortage(&self) -> anyhow::Result<Option<Shortage>> {
        Ok(self.shortage)
    }
    fn ensure_image(&mut self, profile: Profile) -> anyhow::Result<()> {
        self.ensured.push(profile);
        self.shortage = self.shortage_after_build.take().or(self.shortage);
        if let Some((folder, file)) = self.appears_meanwhile.take() {
            *self.at(&demo()).folder(folder) = Some(Files::from([file]));
        }
        Ok(())
    }
    fn mark_creating(&mut self, name: &BoxName) -> anyhow::Result<()> {
        self.change(name, None)?.creating = Some(Made::default());
        Ok(())
    }
    fn clear_creating(&mut self, name: &BoxName) -> anyhow::Result<()> {
        self.change(name, None)?.creating = None;
        Ok(())
    }
    fn define(&mut self, name: &BoxName, choices: &Choices) -> anyhow::Result<()> {
        let it = self.change(name, Some(Step::Define))?;
        it.definition = Some(Wanted::Running);
        it.choices = Some(choices.clone());
        Ok(())
    }
    fn want(&mut self, name: &BoxName, wanted: Wanted) -> anyhow::Result<()> {
        self.change(name, Some(Step::Define))?.definition = Some(wanted);
        Ok(())
    }
    fn choices(&self, name: &BoxName) -> anyhow::Result<Option<Choices>> {
        Ok(self.boxes.get(name).and_then(|it| it.choices.clone()))
    }
    fn undefine(&mut self, name: &BoxName) -> anyhow::Result<()> {
        let it = self.change(name, None)?;
        it.definition = None;
        it.choices = None;
        Ok(())
    }
    fn create_folder(&mut self, name: &BoxName, folder: Folder) -> anyhow::Result<()> {
        let step = match folder {
            Folder::Workspace => Step::CreateWorkspace,
            Folder::Home => Step::CreateHome,
        };
        self.changes += 1;
        let it = self.change(name, Some(step))?;
        ensure!(it.folder(folder).is_none(), "already there");
        *it.folder(folder) = Some(Files::new());
        let made = it.creating.as_mut().expect("only a creation makes folders");
        match folder {
            Folder::Workspace => made.workspace = true,
            Folder::Home => made.home = true,
        }
        Ok(())
    }
    fn delete_folder(&mut self, name: &BoxName, folder: Folder) -> anyhow::Result<()> {
        let step = (folder == Folder::Home).then_some(Step::DeleteHome);
        *self.change(name, step)?.folder(folder) = None;
        Ok(())
    }
    fn start(&mut self, name: &BoxName) -> anyhow::Result<()> {
        let newest = self.newest_image(name);
        let it = self.change(name, Some(Step::Start))?;
        if it.workspace.is_none() || it.home.is_none() {
            bail!("nothing to mount");
        }
        it.system.get_or_insert_default();
        it.image = newest;
        Ok(())
    }
    fn stop(&mut self, name: &BoxName) -> anyhow::Result<()> {
        self.change(name, Some(Step::Stop))?.system = None;
        Ok(())
    }
    fn runs_old_image(&self, name: &BoxName) -> anyhow::Result<bool> {
        Ok(self.boxes[name].image < self.newest_image(name))
    }
    fn has_too_many_processes(&self, name: &BoxName) -> anyhow::Result<bool> {
        Ok(self.boxes[name].is_full)
    }
    fn last_notice(&self, _name: &BoxName) -> anyhow::Result<Option<Notice>> {
        Ok(None)
    }
    fn enter(&self, _name: &BoxName) -> anyhow::Result<i32> {
        Ok(0)
    }
    fn is_logged_in(&self, _name: &BoxName, _agent: Agent) -> anyhow::Result<bool> {
        Ok(true)
    }
    fn log_in(&self, _name: &BoxName, _agent: Agent) -> anyhow::Result<()> {
        Ok(())
    }
    fn enable_remote(&mut self, _name: &BoxName, _agent: Agent) -> anyhow::Result<()> {
        Ok(())
    }
    fn remote(&self, name: &BoxName, agent: Agent) -> anyhow::Result<Remote> {
        ensure!(!self.boxes[name].is_silent, "no answer");
        let is_dead = self.boxes.get(name).is_some_and(|it| it.dead_agents.contains(&agent));
        Ok(if is_dead { Remote::Down } else { Remote::Up })
    }
}
