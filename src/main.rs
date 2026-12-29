use std::{
    collections::BTreeMap,
    io::{IsTerminal, stdin},
    os::unix::process::CommandExt,
    process::{self, ExitCode},
    thread::sleep,
    time::{Duration, Instant},
};

use agentbako::{
    agent::{Agent, Remote},
    check::{self, Missing},
    choices::{Choices, Git, Profile, Workflow},
    config::{self, Edited, Places, Settings},
    devices::{self, Device, Devices, Gap},
    doctor::{self, Finding, Verdict},
    feedback::{self, Shared},
    git::{self, Identity, Owner},
    github::{Repository, Visibility},
    group::BoxGroup,
    host::Host,
    image,
    lifecycle::{BoxState, Boxes, Error, KeptWorkspace, Listed, Refusal, Removal, Trouble},
    links::Page,
    name::BoxName,
    notice::Notice,
    podman::{Podman, Undoable, check_interrupt, on_interrupt, was_interrupted},
    private::Known,
    publish::{Comparison, Entering, Standing},
    release::{self, Build, Offer},
    resources::Shortage,
    sign::{self, Commit, Exported, Report, Signed},
    ui::{self, paint},
};
use anyhow::Context;
use bytesize::ByteSize;
use clap::{CommandFactory, Parser, Subcommand, ValueHint, builder::BoolishValueParser};
use clap_complete::{Shell, generate};

/// Isolated boxes for coding agents
#[derive(Parser)]
#[command(version = release::title())]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Create a box and start it. Asks for every choice you leave out
    Create {
        name: BoxName,
        /// The programs in the box
        #[arg(long, value_enum)]
        profile: Option<Profile>,
        /// How agents should work
        #[arg(long, value_enum)]
        workflow: Option<Workflow>,
        /// The Git configuration file with your name for commits, or: none
        #[arg(long, value_name = "FILE", value_hint = ValueHint::FilePath)]
        git: Option<Git>,
        /// Let the box run virtual machines
        #[arg(long, value_name = "yes|no", num_args = 0..=1, require_equals = true,
              default_missing_value = "yes", value_parser = BoolishValueParser::new(), hide_possible_values = true)]
        kvm: Option<bool>,
        /// Let the box use this machine's graphics cards
        #[arg(long, value_name = "yes|no", num_args = 0..=1, require_equals = true,
              default_missing_value = "yes", value_parser = BoolishValueParser::new(), hide_possible_values = true)]
        gpu: Option<bool>,
    },
    /// Log in to agents and turn on their remote control
    Login { name: BoxName },
    /// Open a shell in a box
    Enter { name: BoxName },
    /// Start a box
    Start { name: BoxName },
    /// Stop a box, resetting everything except its workspace and home
    Stop { name: BoxName },
    /// Stop a box and start it again, for new settings or a new image. Interrupts its agents and
    /// resets everything except its workspace and home
    Restart { name: BoxName },
    /// Remove a box and its home, keeping its workspace
    Remove {
        name: BoxName,
        /// Also permanently delete the workspace
        #[arg(long)]
        delete_workspace: bool,
    },
    /// Sign the commits you accepted on the box's current branch
    Sign { name: BoxName },
    /// Push the signed commits of the box's current branch to GitHub
    Publish {
        name: BoxName,
        /// Also publish a new signed tag, such as v0.1.0. GitHub may build a release from it
        #[arg(long, value_name = "VERSION")]
        tag: Option<String>,
        /// Another repository from now on
        #[arg(long, value_name = "OWNER/NAME")]
        to: Option<Repository>,
    },
    /// Copy the conversations of agents to the box that learns from them. See: agentbako config
    Collect,
    /// Ask each agent whether it sees all rules and skills. Uses a little of your quota
    CheckInstructions { name: BoxName },
    /// Show boxes and kept workspaces
    List {
        /// Only the links to pages in boxes, with their full addresses
        #[arg(long)]
        links: bool,
    },
    /// Check this machine and offer to fix what is wrong
    Doctor,
    /// Change the settings in your editor
    Config,
    /// Install the newest agentbako, then build an image with the newest agents
    Update,
    /// What systemd runs. Not meant for people, so it does not appear in the help
    #[command(subcommand, hide = true)]
    Internal(Internal),
}

#[derive(Subcommand)]
enum Internal {
    /// The protection service
    Guard,
    /// The service behind links
    Links,
    /// Asked before every start of a box, also after a reboot
    CanStart,
    /// Writes what a box tells its agents. Runs before every start
    Deliver { name: BoxName },
    /// The weekly build. Does not ask and never restarts a box
    Update,
    /// Read by a shell when it starts
    Completion { shell: Shell },
}

fn main() -> ExitCode {
    let command = Cli::parse().command;
    let result = ctrlc::set_handler(on_interrupt)
        .map_err(anyhow::Error::from)
        .and_then(|()| App::open(&command))
        .map(|mut app| (app.run(&command), app));
    match result {
        Ok((Ok(code), _)) => ExitCode::from(code),
        Ok((Err(error), app)) => {
            if was_interrupted() {
                ui::cancelled();
                app.explain_leftovers(&command);
                return ExitCode::from(130);
            }
            app.explain(&command, &error);
            ExitCode::FAILURE
        }
        Err(error) => {
            ui::error(format!("{error:#}"));
            ExitCode::FAILURE
        }
    }
}

struct App {
    boxes: Boxes<Podman>,
    places: Places,
}

impl App {
    fn open(command: &Command) -> anyhow::Result<Self> {
        let places = Places::find()?;
        let settings = match command {
            // A mistake in the file must not keep anyone from stopping or listing boxes, nor
            // switch the protection off.
            Command::Stop { .. }
            | Command::Remove { .. }
            | Command::List { .. }
            | Command::Doctor
            | Command::Config
            | Command::Internal(_) => places.last_valid_settings(),
            _ => places.settings()?,
        };
        let host = Podman::open(&places, settings)?;
        Ok(Self { boxes: Boxes { host }, places })
    }

    fn run(&mut self, command: &Command) -> Result<u8, Error> {
        match command {
            Command::Create { name, profile, workflow, git, kvm, gpu } => {
                self.create(name, *profile, *workflow, git.clone(), *kvm, *gpu)?;
            }
            Command::Sign { name } => self.sign(name)?,
            Command::Publish { name, tag, to } => {
                self.publish(name, tag.as_deref(), to.as_ref(), None)?;
            }
            Command::Config => self.config()?,
            Command::Collect => self.collect()?,
            Command::Restart { name } => {
                self.locked(|boxes| boxes.restart(name))?;
                ui::done(format!("Restarted {}", ui::name(name)));
                self.warn_about_devices(name)?;
                warn_about_git(name, self.boxes.host.choices(name)?.as_ref());
            }
            Command::CheckInstructions { name } => {
                return Ok(u8::from(!self.check_instructions(name)?));
            }
            Command::Login { name } => self.login(name)?,
            Command::Enter { name } => {
                if self.offer_start(name)? {
                    return Ok(self.boxes.host.enter(name)?.try_into().unwrap_or(1));
                }
            }
            Command::Start { name } => self.start(name)?,
            Command::Stop { name } => {
                self.locked(|boxes| boxes.stop(name))?;
                ui::done(format!("Stopped {}", ui::name(name)));
            }
            Command::Remove { name, delete_workspace: false } => self.remove(name)?,
            Command::Remove { name, delete_workspace: true } => self.delete(name)?,
            Command::Doctor => return Ok(u8::from(!self.doctor()?)),
            Command::Update => self.update()?,
            Command::Internal(internal) => return self.internal(internal),
            Command::List { links: false } => self.list()?,
            Command::List { links: true } => self.list_links()?,
        }
        Ok(0)
    }

    fn locked<T>(
        &mut self,
        work: impl FnOnce(&mut Boxes<Podman>) -> Result<T, Error>,
    ) -> Result<T, Error> {
        let _lock = self.boxes.host.lock()?;
        work(&mut self.boxes)
    }

    /// True if boxes can work now.
    fn doctor(&self) -> Result<bool, Error> {
        let findings = doctor::examine(&self.places, true);
        findings.iter().for_each(print_finding);
        fix(findings)?;
        Ok(is_ready(doctor::that_block(doctor::examine(&self.places, true))))
    }

    /// False if something still keeps this box from working.
    fn prepare_machine(&self, name: &BoxName) -> Result<bool, Error> {
        // A folder that is already there holds on to its user IDs.
        // One that an interrupted creation holds is about to be free.
        let mut has_ids = self.boxes.state(name)? != BoxState::Absent;
        for other in self.boxes.host.names()? {
            has_ids |= self.boxes.state(&other)? == BoxState::CreationInterrupted;
        }
        let blocking = || doctor::that_block(doctor::examine(&self.places, !has_ids));
        let findings = blocking();
        if findings.is_empty() {
            return Ok(true);
        }
        findings.iter().for_each(print_finding);
        fix(findings)?;
        Ok(is_ready(blocking()))
    }

    fn internal(&mut self, command: &Internal) -> Result<u8, Error> {
        match command {
            Internal::Guard => BoxGroup::open(&mut self.boxes)?.protect(&self.places),
            Internal::Links => tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .map_err(anyhow::Error::from)?
                .block_on(agentbako::proxy::serve(&self.places))?,
            Internal::CanStart => {
                if let Some(shortage) = self.boxes.host.shortage()? {
                    ui::error(shortage);
                    return Ok(1);
                }
            }
            Internal::Deliver { name } => self.boxes.host.deliver(name)?,
            Internal::Update => {
                if self.boxes.host.settings().auto_update
                    && let Ok(Some(latest)) = release::latest()
                {
                    release::remember(&self.places, latest)?;
                }
                self.delete_unused_images()?;
                if self.boxes.host.settings().auto_update && self.boxes.host.shortage()?.is_none() {
                    self.locked(|boxes| Ok(boxes.host.renew_units()?))?;
                    image::rebuild(&self.profiles_in_use()?)?;
                    self.delete_unused_images()?;
                }
            }
            Internal::Completion { shell } => {
                generate(*shell, &mut Cli::command(), "agentbako", &mut std::io::stdout());
            }
        }
        Ok(0)
    }

    fn list(&mut self) -> Result<(), Error> {
        let listed = self.locked(|boxes| boxes.list())?;
        let spinner = ui::spinner("Measuring disk use");
        let names: Vec<_> = listed.iter().map(|it| it.name.clone()).collect();
        let sizes = if names.is_empty() { BTreeMap::new() } else { self.boxes.host.sizes(&names) };
        spinner.finish_and_clear();
        let host = &self.boxes.host;
        let identity = |it: &BoxName| Some((it.clone(), host.delivered_identity(it).ok()?));
        let links = self.links()?;
        let identities = names.iter().filter_map(identity).collect();
        let shortage = self.boxes.host.shortage()?;
        print_list(&listed, &sizes, &identities, links.as_ref(), shortage);
        listed.iter().for_each(|it| warn_about_git(&it.name, it.choices.as_ref()));
        self.print_gaps(&listed)?;
        if let Some(Offer::Newer(version)) = release::last_seen(&self.places)
            .and_then(|it| Some(release::offer(Build::own().ok()?, it)))
        {
            ui::done(format!("agentbako {version} is out. Install it with: agentbako update"));
        }
        let resources = self.boxes.host.resources()?;
        ui::done(paint(
            ui::FAINT,
            format!(
                "\nMachine: {}% of memory used · {} of disk space free",
                resources.memory_used_percent(),
                resources.disk_free.display().si()
            ),
        ));
        if let Some(shortage) = shortage {
            ui::done(format!("{} {shortage}", paint(ui::WARNING, "!")));
        }
        if let Err(error) = self.places.settings() {
            ui::error(format!("{error:#}").trim_end());
            ui::hint("the last valid settings still apply");
        }
        Ok(())
    }

    /// What the owner can click on, for each box. None while links are off.
    fn links(&self) -> anyhow::Result<Option<BTreeMap<BoxName, LinksOf>>> {
        let host = &self.boxes.host;
        let Some(address) = host.link_host() else { return Ok(None) };
        let mut found = BTreeMap::new();
        for name in host.names()? {
            if host.choices(&name)?.is_none() {
                continue;
            }
            let links = match host.links(&name)? {
                Some(it) if host.knows_links(&name, &it) => {
                    LinksOf::Ready(Page::ALL.map(|page| (page, it.url(address, page))))
                }
                Some(_) => LinksOf::NotYet("from its next start"),
                None => LinksOf::NotYet("from its next start, if ports are free"),
            };
            found.insert(name, links);
        }
        Ok(Some(found))
    }

    /// In full, for terminals without clickable text.
    fn list_links(&mut self) -> Result<(), Error> {
        let Some(links) = self.links()? else {
            ui::done("Links are off. To turn them on, see: agentbako doctor");
            return Ok(());
        };
        if links.is_empty() {
            ui::done("No boxes yet. Create one with: agentbako create NAME");
        }
        for (name, links) in links {
            ui::done(ui::name(&name));
            match links {
                LinksOf::Ready(pages) => {
                    for (page, url) in pages {
                        ui::done(format!("  {:7}  {url}", page.title()));
                    }
                }
                LinksOf::NotYet(when) => ui::done(format!("  {when}")),
            }
        }
        Ok(())
    }

    fn create(
        &mut self,
        name: &BoxName,
        profile: Option<Profile>,
        workflow: Option<Workflow>,
        git: Option<Git>,
        kvm: Option<bool>,
        gpu: Option<bool>,
    ) -> Result<(), Error> {
        if !self.prepare_machine(name)? {
            return Err(anyhow::anyhow!("this machine is not ready").into());
        }
        let kept = match self.locked(|boxes| boxes.prepare_creation(name, KeptWorkspace::Refuse)) {
            Err(Error::Refused(Refusal::WorkspaceKept)) => {
                if !ui::ask(&format!("Use the existing workspace of {}?", ui::name(name)), true)? {
                    return Ok(());
                }
                KeptWorkspace::Reuse
            }
            result => result.map(|_| KeptWorkspace::Refuse)?,
        };
        let choices = Choices {
            profile: profile.map_or_else(|| ui::choose("Profile"), Ok)?,
            workflow: workflow.map_or_else(|| ui::choose("Workflow"), Ok)?,
            git: git.map_or_else(|| self.choose_git(), check_git)?,
            kvm: choose_device(Device::Kvm, kvm)?,
            gpu: choose_device(Device::Gpu, gpu)?,
        };
        let took = self.locked(|boxes| {
            let _undoable = Undoable::begin();
            let started = Instant::now();
            boxes.create(name, kept, &choices).map(|()| started.elapsed())
        })?;
        ui::done(format!("Created {} in {}", ui::name(name), ui::duration(took)));
        self.warn_about_devices(name)?;
        ui::done(format!("Log in to agents with: agentbako login {name}"));
        Ok(())
    }

    fn choose_git(&self) -> anyhow::Result<Git> {
        let owners = git::find_owners(&self.places.home)?;
        let mut options: Vec<_> = owners
            .iter()
            .map(|it| {
                let signs = if it.key.is_some() { "" } else { ", without a signing key" };
                let Identity { name, email } = &it.identity;
                (it.file.display().to_string(), format!("{name} <{email}>{signs}"))
            })
            .collect();
        options.push(("another file".into(), "type its path".into()));
        options.push(("none".into(), "commits are made by “agent” and cannot be signed".into()));
        let chosen = ui::pick("Git identity", &options)?;
        if let Some(owner) = owners.get(chosen) {
            return Ok(Git::File(owner.file.clone()));
        }
        if chosen > owners.len() {
            return Ok(Git::None);
        }
        loop {
            let path = ui::prompt("Path of the Git configuration file: ")?;
            let path = path.context("no file was named")?;
            let path = match path.strip_prefix("~/") {
                Some(rest) => self.places.home.join(rest),
                None => path.into(),
            };
            match check_git(Git::File(path)) {
                Ok(git) => return Ok(git),
                Err(error) => ui::error(format!("{error:#}")),
            }
        }
    }

    /// Under the lock, because a box that is being created needs its image but has no unit yet.
    fn delete_unused_images(&mut self) -> Result<(), Error> {
        let _lock = self.boxes.host.lock()?;
        Ok(image::delete_unused(&self.profiles_in_use()?)?)
    }

    fn profiles_in_use(&self) -> anyhow::Result<Vec<Profile>> {
        let host = &self.boxes.host;
        let mut profiles = vec![Profile::Base];
        for name in host.names()? {
            profiles.extend(host.choices(&name)?.map(|it| it.profile));
        }
        profiles.sort();
        profiles.dedup();
        Ok(profiles)
    }

    fn sign(&mut self, name: &BoxName) -> Result<(), Error> {
        // Known before a stopped box is started for nothing.
        if let Some(choices) = self.boxes.host.choices(name)? {
            signer(&choices)?;
        }
        if !self.offer_start(name)? {
            return Ok(());
        }
        let folder = self.boxes.host.signing_folder()?;
        // Together, because another command could replace the box in between.
        let (choices, container) = self.locked(|boxes| {
            let choices = boxes.host.choices(name)?.unwrap_or_default();
            Ok((choices, boxes.host.container(name)?))
        })?;
        let owner = signer(&choices)?;
        let host = &self.boxes.host;
        let spinner = ui::spinner("Copying the commits out of the box");
        let exported = host.export(container, &folder.path, owner.clone());
        spinner.finish_and_clear();
        let exported = exported?;
        let commits =
            sign::to_sign(&exported.unpushed, &owner.identity).map_err(anyhow::Error::from)?;
        if commits.is_empty() {
            ui::done("Nothing to sign");
            return Ok(());
        }
        let changes = exported.changes(commits)?;
        print_commits(&exported, commits, &owner);
        if changes.without_text > 0 {
            let count = changes.without_text;
            ui::done(format!("{count} changed files cannot be shown as text, such as images\n"));
        }
        if ui::ask("Show the changes?", true)? {
            changes.show()?;
        }
        let known = known(&self.places, host, &owner, host.repository(name)?.as_ref())?;
        let report = exported.private(commits, &known)?;
        if report.count() > 0 && !ask_about(&report, "Sign these anyway?")? {
            ui::done("Nothing was signed. Ask the agent to remove them from the commits");
            return Ok(());
        }
        let question = match commits {
            [_] => "Sign this commit?".into(),
            _ => format!("Sign these {} commits?", commits.len()),
        };
        if ui::ask(&question, false)? {
            host.require_unmoved(&exported)?;
            let signed = exported.sign(commits)?;
            // First, because a signature that gets lost is made again, but a lost record is not.
            host.remember_signed(name, &signed)?;
            host.import(&exported, &signed)?;
            ui::done(format!("Signed. The branch is now at {}", sign::short(&signed.tip)));
            drop(folder);
            if let Some(to) = self.boxes.host.repository(name)?
                && ui::ask(&format!("Publish to {to} now?"), false)?
            {
                self.publish(name, None, None, Some((&signed, report.count())))?;
            }
        }
        Ok(())
    }

    /// `just_signed` comes from `sign`, with the number of matches that the owner accepted there.
    fn publish(
        &mut self,
        name: &BoxName,
        tag: Option<&str>,
        to: Option<&Repository>,
        just_signed: Option<(&Signed, usize)>,
    ) -> Result<(), Error> {
        if let Some(choices) = self.boxes.host.choices(name)? {
            signer(&choices)?;
        }
        // Most projects build releases only from tags with a v.
        let with_v = tag.filter(|it| it.starts_with(char::is_numeric)).map(|it| format!("v{it}"));
        let tag = match &with_v {
            Some(it) if ui::ask(&format!("Call the tag {it} instead?"), true)? => Some(it.as_str()),
            _ => tag,
        };
        if !self.offer_start(name)? {
            return Ok(());
        }
        let folder = self.boxes.host.signing_folder()?;
        // Together, because another box may get this name while the owner answers.
        let (choices, container, known_address) = self.locked(|boxes| {
            let choices = boxes.host.choices(name)?.unwrap_or_default();
            Ok((choices, boxes.host.container(name)?, boxes.host.repository(name)?))
        })?;
        let owner = signer(&choices)?;
        let repository = to.cloned().or(known_address).map_or_else(ask_repository, Ok)?;
        let exported = self.boxes.host.export(container, &folder.path, owner.clone())?;
        if just_signed
            .is_some_and(|(it, _)| (&it.tip, &it.branch) != (&exported.tip, &exported.branch))
        {
            return Err(anyhow::anyhow!("the branch changed after you signed it").into());
        }
        // Without a spinner, since the owner's login may ask for something.
        ui::note(format!("Asking {repository}"));
        let comparison = Comparison::fetch(&exported, &repository)?;

        // An address is remembered once a common commit or the owner's yes confirms it. Until then
        // nothing from there reaches the box either.
        match &comparison.standing {
            Standing::Unrelated => {
                return Err(anyhow::anyhow!(
                    "{repository} has a different history. Is the address right?"
                )
                .into());
            }
            Standing::Behind { missing } => {
                // Somebody may have gone on after an attempt that was cut off.
                let tag = tag.filter(|it| comparison.needs_tag(it).is_ok_and(|it| !it));
                let remote = self.catch_up(name, &comparison, tag)?;
                print_missing(name, &git::plain_name(exported.branch_title()), missing, &remote);
                return Ok(());
            }
            Standing::Same | Standing::Ahead { .. } => {}
        }
        comparison.check_signatures().map_err(anyhow::Error::from)?;
        let new_tag = match tag {
            Some(name) if comparison.needs_tag(name)? => Some(name),
            _ => None,
        };
        if comparison.standing == Standing::Same && new_tag.is_none() {
            self.catch_up(name, &comparison, tag)?;
            ui::done("Everything is published already");
            return Ok(());
        }
        let known = known(&self.places, &self.boxes.host, &owner, Some(&repository))?;
        let searched = just_signed.map_or(&[][..], |(signed, _)| &signed.ids);
        let report = comparison.private(&known, searched)?;
        if report.count() > 0 && !ask_about(&report, "Publish these anyway?")? {
            ui::done("Nothing was published. Ask the agent to remove them from the commits");
            return Ok(());
        }
        let accepted = report.count() + just_signed.map_or(0, |(_, accepted)| accepted);
        let visibility = repository.visibility();
        print_publication(&comparison, visibility, new_tag, accepted)?;
        let last = self.boxes.host.last_signed(name, &exported.branch)?;
        if !comparison.contains_signed(last.as_deref()) {
            print_warning("this is not the version that you signed last on this branch");
        }
        let has_workflows = comparison.has_workflows()?;
        if ui::ask(&question(comparison.entering(), visibility, new_tag, has_workflows), false)? {
            // First, so that the same command can be repeated if the connection breaks.
            self.remember_address(name, &comparison)?;
            comparison.push(new_tag)?;
            ui::done(format!("Published. {repository}"));
            if new_tag.is_some() && has_workflows {
                ui::done(format!("Follow the build: {repository}/actions"));
            }
            self.catch_up(name, &comparison, tag)?;
        }
        Ok(())
    }

    fn remember_address(&mut self, name: &BoxName, comparison: &Comparison) -> Result<(), Error> {
        let Comparison { exported, repository, .. } = comparison;
        self.locked(|boxes| Ok(boxes.host.set_repository(name, exported, repository)?))
    }

    /// Remembers the address and tells the box what GitHub has. Returns the name of the remote in
    /// the box. If this is cut off after a push, the next `publish` repeats it.
    fn catch_up(
        &mut self,
        name: &BoxName,
        comparison: &Comparison,
        tag: Option<&str>,
    ) -> Result<String, Error> {
        let Comparison { exported, repository, .. } = comparison;
        self.remember_address(name, comparison)?;
        Ok(self.boxes.host.deliver_news(exported, repository, &comparison.news(tag)?)?)
    }

    fn config(&mut self) -> Result<(), Error> {
        let try_again = |error: &anyhow::Error| {
            ui::error(format!("{error:#}"));
            ui::ask("Edit it again?", true).unwrap_or(false)
        };
        let file = self.places.settings_file();
        match config::edit(&self.places, &config::editor(), try_again)? {
            Edited::Discarded => ui::done("The settings are as they were"),
            Edited::Unchanged { is_new, unmentioned } => {
                ui::done(match is_new {
                    true => format!("Created {} with the defaults", file.display()),
                    false => "Nothing was changed".into(),
                });
                print_unmentioned(&unmentioned);
                ui::hint("an editor with a window of its own has to wait, as in: code --wait");
            }
            Edited::Saved { before, after, unmentioned } => {
                ui::done(format!("Saved {}", file.display()));
                print_unmentioned(&unmentioned);
                self.name_boxes_to_restart(&before, &after)?;
            }
        }
        Ok(())
    }

    fn collect(&mut self) -> Result<(), Error> {
        let host = &self.boxes.host;
        let settings = &host.settings().feedback;
        let links = host.all_links()?.into_iter().map(|(_, links)| links).collect();
        let known = Known::on_this_machine(&self.places, links, &[]);
        // Also keeps the boxes from being removed meanwhile.
        let _lock = host.lock()?;
        // Ctrl+C deletes the unfinished copy.
        let undoable = Undoable::begin();
        let spinner = ui::spinner("Copying conversations");
        let shared = feedback::collect(settings, host, &known);
        drop(undoable);
        spinner.finish_and_clear();
        let shared = shared?;
        let Some(to) = &settings.to else {
            ui::done("No box learns from others. To choose one, run: agentbako config");
            return Ok(());
        };
        shared.iter().for_each(|(name, it)| print_shared(name, it));
        if shared.is_empty() {
            ui::done(format!("No box shares, so {} has no copy any more", ui::name(to)));
            return Ok(());
        }
        ui::done(format!("{} now has this copy, and no older one", ui::name(to)));
        if !host.knows_feedback(to) {
            ui::hint(format!("it sees the copy after: agentbako restart {to}"));
        }
        Ok(())
    }

    fn name_boxes_to_restart(&mut self, before: &Settings, after: &Settings) -> Result<(), Error> {
        let names = self.boxes.host.names()?;
        if !names.iter().any(|name| before.needs_restart(after, name)) {
            return Ok(());
        }
        let mut listed = self.locked(|boxes| boxes.list())?;
        listed.retain(|it| it.state == BoxState::Running && before.needs_restart(after, &it.name));
        if !listed.is_empty() {
            ui::done(
                "These boxes use the new settings after a restart, which interrupts their agents:",
            );
        }
        for it in listed {
            ui::done(format!("  agentbako restart {}", it.name));
        }
        Ok(())
    }

    /// For boxes that lack a device chosen for them, also because they cannot start without it.
    fn print_gaps(&self, listed: &[Listed]) -> Result<(), Error> {
        let is_meant_to_run = |it: &&Listed| matches!(it.state, BoxState::Running | BoxState::Down);
        for it in listed.iter().filter(is_meant_to_run) {
            self.warn_about_devices(&it.name)?;
        }
        Ok(())
    }

    fn warn_about_devices(&self, name: &BoxName) -> Result<(), Error> {
        let host = &self.boxes.host;
        let choices = host.choices(name)?.unwrap_or_default();
        if choices.devices().is_empty() {
            return Ok(());
        }
        let is_running = self.boxes.state(name)? == BoxState::Running;
        let gaps = Devices::now().gaps(&choices, &host.given_devices(name)?, is_running);
        let has_reason = gaps.iter().any(|it| matches!(it, Gap::Broken { .. }));
        for gap in gaps {
            let text = match gap {
                Gap::Broken { device, reason } if is_running => {
                    format!(
                        "{} runs without all of its {}: {reason}",
                        ui::name(name),
                        device.title()
                    )
                }
                Gap::Broken { device, reason } => {
                    format!("{} waits for its {}: {reason}", ui::name(name), device.title())
                }
                Gap::AfterRestart(device) => format!(
                    "{} can have its {} again. Run: agentbako restart {name}",
                    ui::name(name),
                    device.title()
                ),
            };
            ui::done(format!("{} {text}", paint(ui::WARNING, "!")));
        }
        if has_reason {
            ui::hint(match is_running {
                true => "agentbako doctor may offer a fix".into(),
                false => format!(
                    "agentbako doctor may offer a fix. To start without it: agentbako restart {name}"
                ),
            });
        }
        Ok(())
    }

    /// True if a new program took the place of this one. It then goes on with the update.
    fn update_program(&self) -> anyhow::Result<bool> {
        let Some(latest) = release::latest()? else { return Ok(false) };
        let wanted = match release::offer(Build::own()?, latest) {
            Offer::None => return Ok(false),
            Offer::Newer(version) => version,
            Offer::LeaveDev(_) if !stdin().is_terminal() => return Ok(false),
            Offer::LeaveDev(version) => {
                let question = format!("You run a dev build. Replace it with release {version}?");
                if !ui::ask(&question, false)? {
                    return Ok(false);
                }
                version
            }
        };
        release::install(wanted, &self.places.program())?;
        ui::done(format!("agentbako: {} → {wanted}", release::title()));
        Ok(true)
    }

    /// True if every agent that is logged in sees everything.
    fn check_instructions(&mut self, name: &BoxName) -> Result<bool, Error> {
        if !self.offer_start(name)? {
            return Ok(false);
        }
        let host = &self.boxes.host;
        let layers = host.layers(name, &host.choices(name)?.unwrap_or_default())?;
        let project = host.project(name)?;
        let mut sees_all = true;
        let mut asked = 0;
        for agent in Agent::ALL {
            match host.is_logged_in(name, agent) {
                Ok(true) => asked += 1,
                Ok(false) => {
                    ui::done(format!("{} {}: not logged in", paint(ui::FAINT, "○"), agent.title()));
                    continue;
                }
                Err(error) => {
                    sees_all = false;
                    ui::error(format!("{error:#}"));
                    continue;
                }
            }
            let spinner = ui::spinner(format!("Asking {}", agent.title()));
            let answer = host.ask(name, agent);
            spinner.finish_and_clear();
            match answer {
                Ok(answer) => {
                    let missing = check::missing(&layers, &project, &answer);
                    sees_all &= missing.is_empty();
                    print_check(agent, &missing);
                }
                // One agent that cannot answer must not hide what the others see.
                Err(error) => {
                    sees_all = false;
                    ui::error(format!("could not ask {}: {error:#}", agent.title()));
                }
            }
        }
        Ok(sees_all && asked > 0)
    }

    fn update(&mut self) -> Result<(), Error> {
        match self.update_program() {
            // The new version knows its own services and images, so it does the rest.
            Ok(true) => {
                let error = process::Command::new(self.places.program()).arg("update").exec();
                return Err(anyhow::Error::from(error).into());
            }
            Ok(false) => {}
            Err(error) => ui::error(format!("could not update agentbako itself: {error:#}")),
        }
        // A new version of agentbako brings new services, and they are its own.
        if let Some(fix) = doctor::guard(&self.places).fix {
            doctor::apply(&fix)?;
            ui::done("Restarted the protection service");
        }
        self.delete_unused_images()?;
        if let Some(shortage) = self.boxes.host.shortage()? {
            return Err(Refusal::Shortage(shortage).into());
        }
        self.locked(|boxes| Ok(boxes.host.renew_units()?))?;
        let profiles = self.profiles_in_use()?;
        let undoable = Undoable::begin();
        let built = image::agent_versions().and_then(|before| {
            image::rebuild(&profiles)?;
            Ok(before)
        });
        let is_built = built.is_ok();
        let versions = built.and_then(|before| Ok((before, image::agent_versions()?)));
        if check_interrupt().is_err() {
            self.delete_unused_images()?;
            if !is_built {
                return Ok(check_interrupt()?);
            }
            ui::done("The new image was already finished. Boxes use it from their next start");
            return Ok(());
        }
        drop(undoable);
        let (before, after) = versions?;
        for (agent, version) in after {
            let old = before.iter().find(|(it, _)| *it == agent).map(|(_, version)| version);
            ui::done(match old {
                Some(old) if *old == version => format!("{}: {version}, unchanged", agent.title()),
                Some(old) => format!("{}: {old} → {version}", agent.title()),
                None => format!("{}: {version}", agent.title()),
            });
        }
        let mut waiting = self.locked(|boxes| boxes.list())?;
        waiting.retain(|it| it.update_waiting);
        if !waiting.is_empty() {
            let names: Vec<_> = waiting.iter().map(|it| ui::name(&it.name)).collect();
            let question = format!(
                "Restart {} to use it? Agents working there will be interrupted.",
                names.join(", ")
            );
            if stdin().is_terminal() && ui::ask(&question, false)? {
                for it in &waiting {
                    if self.locked(|boxes| boxes.restart_for_update(&it.name))? {
                        ui::done(format!("Restarted {}", ui::name(&it.name)));
                        self.warn_about_devices(&it.name)?;
                    }
                }
            } else {
                ui::done("They will use it when they next start");
            }
        }
        self.delete_unused_images()
    }

    fn start(&mut self, name: &BoxName) -> Result<(), Error> {
        self.locked(|boxes| boxes.start(name))?;
        ui::done(format!("Started {}", ui::name(name)));
        self.warn_about_devices(name)?;
        warn_about_git(name, self.boxes.host.choices(name)?.as_ref());
        Ok(())
    }

    /// Shared by `login` and `enter`. False if the owner declined.
    fn offer_start(&mut self, name: &BoxName) -> Result<bool, Error> {
        match self.locked(|boxes| boxes.require_running(name)) {
            Err(Error::Refused(Refusal::Stopped)) => {
                if !ui::ask(&format!("{} is stopped. Start it?", ui::name(name)), true)? {
                    return Ok(false);
                }
                self.start(name)?;
                Ok(true)
            }
            result => result.map(|()| true),
        }
    }

    fn login(&mut self, name: &BoxName) -> Result<(), Error> {
        if !self.offer_start(name)? {
            return Ok(());
        }
        let mut enabled = Vec::new();
        let mut logged_in_now = false;
        for agent in Agent::ALL {
            let title = agent.title();
            let was_logged_in = self.boxes.host.is_logged_in(name, agent)?;
            if !was_logged_in {
                if !ui::ask(&format!("{title}: log in?"), true)? {
                    ui::done(format!("{title}: skipped"));
                    continue;
                }
                self.boxes.host.log_in(name, agent)?;
                if !self.boxes.host.is_logged_in(name, agent)? {
                    ui::done(format!("{title}: {}", paint(ui::BAD, "not logged in")));
                    continue;
                }
            }
            ui::done(format!("{title}: {}", paint(ui::GOOD, "logged in")));
            logged_in_now |= !was_logged_in;
            // A healthy connection may be in use, so leave it alone.
            if !was_logged_in || self.boxes.host.remote(name, agent)? != Remote::Up {
                self.locked(|boxes| boxes.enable_remote(name, agent))?;
            }
            enabled.push(agent);
        }
        if enabled.is_empty() {
            return Ok(());
        }
        if logged_in_now {
            ui::hint(
                "boxes skip the agents' first-start questions, so data collection follows your \
                 settings with each provider. In Antigravity: /config",
            );
        }
        // Long enough to notice one that dies straight away.
        sleep(Duration::from_secs(3));
        let mut up = Vec::new();
        for agent in enabled {
            match self.boxes.host.remote(name, agent)? {
                Remote::Up => up.push(agent),
                _ => self.explain_remote(name, agent),
            }
        }
        if !up.is_empty() {
            ui::done(format!("\nRemote control is on for {}", titles(&up)));
            ui::done(format!("Connect to {} in the agent's app", ui::name(name)));
        }
        Ok(())
    }

    fn explain_remote(&self, name: &BoxName, agent: Agent) {
        let title = agent.title();
        match self.boxes.host.remote_complaint(name, agent) {
            Ok(Some(reason)) => {
                ui::error(format!("remote control for {title} is down: {reason}"));
                if agent == Agent::Codex && reason.contains("Multi-factor authentication") {
                    ui::hint(format!(
                        "turn on multi-factor authentication for your ChatGPT account, then run: \
                         agentbako login {name}"
                    ));
                }
            }
            _ => ui::error(format!("remote control for {title} is down")),
        }
    }

    fn remove(&mut self, name: &BoxName) -> Result<(), Error> {
        let removal = Removal::KeepWorkspace;
        let asked_about = self.locked(|boxes| boxes.prepare_removal(name, removal))?;
        ui::done("This deletes the box and its home. The workspace is kept.");
        if ui::ask("Continue?", false)? {
            self.locked(|boxes| boxes.remove_confirmed(name, removal, asked_about))?;
            ui::done(format!("Removed {}", ui::name(name)));
        }
        Ok(())
    }

    fn delete(&mut self, name: &BoxName) -> Result<(), Error> {
        let removal = Removal::DeleteWorkspace;
        let asked_about = self.locked(|boxes| boxes.prepare_removal(name, removal))?;
        ui::done("This permanently deletes the box, its home and its workspace.");
        let typed = ui::prompt(&format!("Type {} to confirm: ", ui::name(name)))?;
        if typed.as_deref() == Some(name.to_string().as_str()) {
            self.locked(|boxes| boxes.remove_confirmed(name, removal, asked_about))?;
            ui::done(format!("Deleted {}", ui::name(name)));
        } else {
            ui::done("The name does not match. Nothing was deleted");
        }
        Ok(())
    }

    /// Normally there are none.
    fn explain_leftovers(&self, command: &Command) {
        if let Command::Create { name, .. } = command
            && let Ok(BoxState::CreationInterrupted) = self.boxes.state(name)
        {
            ui::hint("the next command that changes a box cleans up what is left");
        }
    }

    /// Says what failed, what state that leaves behind and what may help.
    fn explain(&self, command: &Command, error: &Error) {
        let (verb, name) = match command {
            Command::Create { name, .. } => ("create", name),
            Command::Sign { name } => ("sign the commits of", name),
            Command::Publish { name, .. } => ("publish", name),
            Command::Restart { name } => ("restart", name),
            Command::CheckInstructions { name } => ("check the instructions of", name),
            Command::Login { name } => ("log in to", name),
            Command::Enter { name } => ("enter", name),
            Command::Start { name } => ("start", name),
            Command::Stop { name } => ("stop", name),
            Command::Remove { name, .. } => ("remove", name),
            Command::List { .. } => {
                return ui::error(format!("could not list boxes: {}", text(error)));
            }
            _ => return ui::error(text(error)),
        };
        ui::error(format!("could not {verb} {}: {}", ui::name(name), text(error)));
        let Ok(state) = self.boxes.state(name) else { return };
        match (command, error, state) {
            (Command::Create { .. }, Error::Host(_), BoxState::CreationInterrupted) => {
                ui::hint("the next command that changes a box cleans up what is left");
            }
            (Command::Stop { .. }, Error::Host(_), BoxState::Down) => {
                ui::note(format!(
                    "{} is stopped, but will start again by itself. Try again to stop it for good",
                    ui::name(name)
                ));
            }
            (Command::Create { .. }, Error::Host(_), _) => ui::note("Nothing was created"),
            (_, _, BoxState::RemovalInterrupted) => {
                ui::hint(format!("finish removing it with: agentbako remove {name}"));
            }
            (Command::Remove { .. }, Error::Host(_), state) if has_everything(state) => {
                ui::note("Nothing was deleted");
            }
            (Command::Remove { .. }, Error::Refused(_), BoxState::Kept { .. }) => {
                ui::hint(format!(
                    "delete its workspace with: agentbako remove {name} --delete-workspace"
                ));
            }
            (_, Error::Refused(Refusal::NoSuchBox), _) => ui::hint("see: agentbako list"),
            _ => {}
        }
    }
}

/// Not asked if the machine has none. One that does not work can still be chosen, because the box
/// gets it once it is repaired, and there is no other time to choose.
fn choose_device(device: Device, named: Option<bool>) -> anyhow::Result<bool> {
    let devices = Devices::now();
    let access = devices.of(device);
    let is_wanted = match named {
        Some(is_wanted) => is_wanted,
        None if access.is_absent() => false,
        None => ui::ask(with_risk(device), false).with_context(|| {
            format!("name it with --{0} or --{0}=no", device.title().to_lowercase())
        })?,
    };
    if !is_wanted {
        return Ok(false);
    }
    anyhow::ensure!(!access.is_absent(), "{}", devices::absent(device));
    let mut findings = access.findings(device, true);
    findings.retain(|it| it.verdict == Verdict::Warning);
    findings.iter().for_each(print_finding);
    if stdin().is_terminal() {
        fix(findings).map_err(anyhow::Error::from)?;
    }
    Ok(true)
}

fn with_risk(device: Device) -> &'static str {
    match device {
        Device::Kvm => {
            "A box with KVM can run virtual machines, but also reaches more of this machine's \
             kernel. Give it KVM?"
        }
        Device::Gpu => {
            "A box with the graphics cards also reaches their drivers and can disturb your screen. \
             Give it the cards?"
        }
    }
}

fn ask_repository() -> anyhow::Result<Repository> {
    ui::done(
        "Where on GitHub? Create an empty repository there first, without a README.\n  \
         owner/name                      if you log in to GitHub with an SSH key\n  \
         https://github.com/owner/name   if you log in another way",
    );
    loop {
        let address = ui::prompt("Address: ")?.context("no address was named")?;
        match address.parse() {
            Ok(repository) => return Ok(repository),
            Err(error) => ui::error(format!("{error:#}")),
        }
    }
}

fn known(
    places: &Places,
    host: &Podman,
    owner: &Owner,
    repository: Option<&Repository>,
) -> anyhow::Result<Known> {
    let links = host.all_links()?.into_iter().map(|(_, links)| links).collect();
    let mut public = vec![owner.identity.name.as_str(), owner.identity.email.as_str()];
    public.extend(repository.map(|it| it.owner.as_str()));
    Ok(Known::on_this_machine(places, links, &public))
}

/// Shows every match, then asks once. The default is no.
fn ask_about(report: &Report, question: &str) -> anyhow::Result<bool> {
    ui::done(paint(ui::WARNING, "\nThis may be private:\n"));
    // Those that matter most come first.
    let (secrets, others): (Vec<_>, Vec<_>) =
        report.matches.iter().partition(|it| it.kind.is_secret());
    for it in secrets.into_iter().chain(others) {
        let commit = sign::short(&it.commit);
        ui::done(format!("  {}  {}", paint(ui::WARNING, format!("{commit:10}")), it.place));
        ui::done(format!("      {}: {}", it.kind, it.excerpt));
    }
    for (kind, count) in &report.left_out {
        ui::done(format!("  and {count} more of: {kind}"));
    }
    ui::done("");
    ui::ask(question, false)
}

fn print_unmentioned(settings: &[&str]) {
    if !settings.is_empty() {
        ui::done(format!("Your file does not mention: {}", settings.join(", ")));
    }
}

/// Agents without conversations are named too, because a new version of one may store them elsewhere.
fn print_shared(name: &BoxName, shared: &Shared) {
    let count = |agent: Agent| shared.conversations.get(&agent).copied().unwrap_or(0);
    let counts = Agent::ALL.map(|it| format!("{} {}", it.title(), count(it))).join(" · ");
    let size = shared.size.display().si();
    ui::done(format!("{}  {counts} · {size} · {} keys masked", ui::name(name), shared.masked));
}

fn print_warning(text: &str) {
    ui::done(format!("{} {text}", paint(ui::WARNING, "Warning  ")));
}

fn describe_commit(commit: &Commit) -> String {
    let id = paint(ui::WARNING, sign::short(&commit.id));
    format!("{id} {}", ui::plain(&commit.subject))
}

fn person(it: &Identity) -> String {
    format!("{} <{}>", ui::plain(&it.name), ui::plain(&it.email))
}

fn print_missing(name: &BoxName, branch: &str, missing: &[Commit], remote: &str) {
    let commits = ui::count(missing.len(), "commit");
    ui::done(format!("GitHub has {commits} on {branch} that the box lacks:\n"));
    for it in missing {
        ui::done(format!("{} (by {})", describe_commit(it), person(&it.author)));
    }
    ui::done(format!(
        "\n{} now has them as {remote}/{branch}. Nothing was published.",
        ui::name(name)
    ));
    ui::done(format!("Ask the agent to rebase onto {remote}/{branch}, then sign again."));
}

/// Address, branch, tag, what GitHub will run, and the commits. Marks those that others published
/// and the owner did not sign.
fn print_publication(
    comparison: &Comparison,
    visibility: Visibility,
    tag: Option<&str>,
    accepted: usize,
) -> anyhow::Result<()> {
    let Comparison { exported, repository, .. } = comparison;
    let visible = match visibility {
        Visibility::Public => "public",
        Visibility::Private => "private",
        Visibility::Unknown => "GitHub did not say whether it is public",
    };
    let state = match &comparison.standing {
        Standing::Ahead { new_branch: true, .. } => ", new on GitHub",
        Standing::Same => ", already published",
        _ => "",
    };
    ui::done(format!("To        {repository} ({visible})"));
    ui::done(format!("Branch    {}{state}", git::plain_name(exported.branch_title())));
    if let Some(tag) = tag {
        let tip = sign::short(&exported.tip);
        ui::done(format!("Tag       {tag} on {tip}, signed with your key"));
    }
    let (own, others): (Vec<_>, Vec<_>) =
        comparison.entering().iter().partition(|it| it.commit.is_signed);
    let mut private = match accepted {
        0 => "nothing found, which is no guarantee".into(),
        count => format!("{}, which you accepted", ui::count(count, "match")),
    };
    let known_there = comparison.entering().iter().filter(|it| it.is_on_github).count();
    if known_there > 0 {
        let commits = ui::count(known_there, "commit");
        private += &format!(". Not searched: {commits} that GitHub has already");
    }
    ui::done(format!("Private   {private}\n"));
    for it in &own {
        let is_other = it.commit.author != it.commit.committer;
        let author =
            if is_other { format!(" (by {})", person(&it.commit.author)) } else { String::new() };
        ui::done(format!("{}{author}", describe_commit(&it.commit)));
    }
    ui::done("");
    if !others.is_empty() {
        print_warning("you did not sign these commits. They come from another branch on GitHub:");
        for it in &others {
            ui::done(format!("{} (by {})", describe_commit(&it.commit), person(&it.commit.author)));
            ui::done(format!("           {repository}/commit/{}", it.commit.id));
        }
        ui::done("");
    }
    match &comparison.main {
        None => print_warning("the first branch becomes the repository's main branch"),
        Some(main) if tag.is_some() && main != exported.branch_title() => {
            print_warning(&format!("the tag is on another branch than {}", git::plain_name(main)));
        }
        Some(_) => {}
    }
    for file in comparison.runs_on_github()? {
        let file = git::plain_name(&file);
        print_warning(&format!("{file} changed. GitHub runs it with access to this repository"));
    }
    Ok(())
}

fn question(
    entering: &[Entering],
    visibility: Visibility,
    tag: Option<&str>,
    has_workflows: bool,
) -> String {
    let what = match (entering.len(), tag) {
        (0, Some(_)) => "this tag".into(),
        (0, None) => "this branch".into(),
        (1, None) => "this commit".into(),
        (1, Some(_)) => "this commit and the tag".into(),
        (count, None) => format!("these {count} commits"),
        (count, Some(_)) => format!("these {count} commits and the tag"),
    };
    let everyone = match visibility {
        Visibility::Private => "",
        Visibility::Public | Visibility::Unknown => " Everyone can see it.",
    };
    let release = match tag {
        Some(_) if has_workflows => " GitHub may then build a release.",
        _ => "",
    };
    format!("Publish {what}?{everyone}{release}")
}

/// Also makes the path independent of the current folder.
fn check_git(git: Git) -> anyhow::Result<Git> {
    match git {
        Git::None => Ok(Git::None),
        Git::File(path) => {
            let path = std::path::absolute(path)?;
            git::read(&path)?;
            Ok(Git::File(path))
        }
    }
}

/// Fails if the box's commits cannot be signed.
fn signer(choices: &Choices) -> anyhow::Result<Owner> {
    let Git::File(file) = &choices.git else {
        anyhow::bail!("the box has no Git identity, so its commits cannot be signed");
    };
    let owner = git::read(file)?;
    anyhow::ensure!(owner.key.is_some(), "{} does not lead to a user.signingkey", file.display());
    Ok(owner)
}

/// Says so if a box keeps its previous Git identity.
fn warn_about_git(name: &BoxName, choices: Option<&Choices>) {
    if let Some(Choices { git: Git::File(file), .. }) = choices
        && let Err(error) = git::read(file)
    {
        ui::error(format!("{} keeps its previous Git identity: {error:#}", ui::name(name)));
    }
}

fn print_commits(exported: &Exported, commits: &[Commit], owner: &Owner) {
    ui::done(format!("Identity  {}", person(&owner.identity)));
    if let Some(key) = &owner.key {
        ui::done(format!("Key       {} ({})", key.key, key.format));
    }
    ui::done(format!("Branch    {}", git::plain_name(exported.branch_title())));
    let base = commits.first().and_then(|it| it.parents.first());
    ui::done(match base {
        Some(base) => format!("Starts    after {}, which is not checked\n", sign::short(base)),
        None => "Starts    at the project's first commit\n".into(),
    });
    for it in commits {
        let id = paint(ui::WARNING, sign::short(&it.id));
        let is_other = it.author != owner.identity;
        let author = if is_other { format!(" (by {})", person(&it.author)) } else { String::new() };
        ui::done(format!("{id} {}{author}", ui::plain(&it.subject)));
    }
    ui::done("");
}

fn print_check(agent: Agent, missing: &[Missing]) {
    let title = agent.title();
    if missing.is_empty() {
        return ui::done(format!("{} {title} sees everything", paint(ui::GOOD, "✓")));
    }
    ui::done(format!("{} {title} misses:", paint(ui::BAD, "✗")));
    for it in missing {
        ui::done(match it {
            Missing::Rules { source, heading } => {
                format!("    {source} rules: {}", ui::plain(heading))
            }
            Missing::Skill(name) => format!("    skill: {}", ui::plain(name)),
            Missing::End { source } => format!("    {source} rules: the end of the file"),
        });
    }
}

fn fix(findings: Vec<Finding>) -> Result<(), Error> {
    for fix in doctor::questions(findings) {
        ui::done("");
        for step in &fix.steps {
            ui::done(format!("  {step}"));
        }
        let question = match fix.stops_other_containers {
            true => "Do this? It stops all your running containers for a moment.",
            false => "Do this?",
        };
        if ui::ask(question, true)? {
            doctor::apply(&fix)?;
            // Long enough for a service to end again if something is wrong with it.
            sleep(Duration::from_secs(2));
            ui::done("Done\n");
        }
    }
    Ok(())
}

/// Shows what is still wrong.
fn is_ready(blocking: Vec<Finding>) -> bool {
    blocking.iter().for_each(print_finding);
    if blocking.is_empty() {
        ui::done(format!("{} Boxes can work", paint(ui::GOOD, "✓")));
    }
    blocking.is_empty()
}

fn print_finding(finding: &Finding) {
    let mark = match finding.verdict {
        Verdict::Good => paint(ui::GOOD, "✓"),
        Verdict::Hint => paint(ui::NOTE, "·"),
        Verdict::Warning | Verdict::Outdated => paint(ui::WARNING, "!"),
        Verdict::Blocks => paint(ui::BAD, "✗"),
    };
    ui::done(format!("{mark} {}", finding.text));
}

fn text(error: &Error) -> String {
    match error {
        Error::Refused(refusal) => refusal.to_string(),
        Error::Host(error) => format!("{error:#}"),
    }
}

fn has_everything(state: BoxState) -> bool {
    use BoxState::{Down, Running, StillRunning, Stopped};
    matches!(state, Running | Stopped | Down | StillRunning)
}

enum LinksOf {
    Ready([(Page, String); 2]),
    NotYet(&'static str),
}

/// Words that a terminal opens in the browser, since the addresses are too long for a table.
fn clickable(links: &LinksOf) -> String {
    match links {
        LinksOf::Ready(pages) => {
            let word = |(page, url): &(Page, String)| {
                format!("\x1b]8;;{url}\x1b\\{}\x1b]8;;\x1b\\", page.title())
            };
            pages.iter().map(word).collect::<Vec<_>>().join(" · ")
        }
        LinksOf::NotYet(when) => (*when).into(),
    }
}

/// `identities` are those that commits carry now. Without `links`, they have no column.
fn print_list(
    listed: &[Listed],
    sizes: &BTreeMap<BoxName, ByteSize>,
    identities: &BTreeMap<BoxName, Identity>,
    links: Option<&BTreeMap<BoxName, LinksOf>>,
    shortage: Option<Shortage>,
) {
    let (kept, boxes): (Vec<_>, Vec<_>) =
        listed.iter().partition(|it| matches!(it.state, BoxState::Kept { .. }));
    if listed.is_empty() {
        return ui::done("No boxes yet. Create one with: agentbako create NAME");
    }
    let name_width = listed.iter().map(|it| it.name.to_string().len()).max().unwrap_or(0).max(4);
    let states: Vec<_> = boxes.iter().map(|it| describe(it, shortage)).collect();
    let state_width = states.iter().map(|it| visible_width(it)).max().unwrap_or(0).max(5);
    let size = |name| sizes.get(name).map_or("–".into(), |it| it.display().si().to_string());
    let gits: Vec<_> = boxes.iter().map(|it| describe_git(it, identities)).collect();
    let git_width = gits.iter().map(|it| it.chars().count()).max().unwrap_or(0).max(3);
    let row = |cells: String, git: &str, links: Option<String>| match links {
        Some(links) => format!("{cells}  {git:git_width$}  {links}"),
        None => format!("{cells}  {git}"),
    };
    if !boxes.is_empty() {
        let head = format!(
            "{:name_width$}  {:state_width$}  {:>8}  {:7}  {:8}  {:8}",
            "NAME", "STATE", "DISK", "PROFILE", "WORKFLOW", "DEVICES"
        );
        ui::done(paint(ui::FAINT, row(head, "GIT", links.map(|_| "LINKS".into()))));
    }
    for ((it, state), git) in boxes.iter().zip(&states).zip(&gits) {
        let gap = " ".repeat(state_width - visible_width(state));
        let name = format!("{:name_width$}", it.name.to_string());
        let choices = it.choices.clone().unwrap_or_default();
        let devices: Vec<_> = choices.devices().into_iter().map(Device::title).collect();
        let Choices { profile, workflow, .. } = choices;
        let cells = format!(
            "{}  {state}{gap}  {:>8}  {:7}  {:8}  {:8}",
            paint(ui::NAME, name),
            size(&it.name),
            profile.to_string(),
            workflow.to_string(),
            if devices.is_empty() { "–".into() } else { devices.join(", ") }
        );
        let links = links.map(|all| all.get(&it.name).map(clickable).unwrap_or_default());
        ui::done(row(cells, git, links));
        let is_recent = |notice: &&Notice| {
            notice.at.elapsed().is_ok_and(|age| age < Duration::from_secs(24 * 60 * 60))
        };
        if let Some(notice) = it.notice.as_ref().filter(is_recent) {
            let text = format!("{} ({})", notice.text, ui::ago(notice.at));
            ui::done(format!("{:name_width$}  {} {text}", "", paint(ui::WARNING, "!")));
        }
    }
    if !kept.is_empty() {
        ui::done(paint(ui::FAINT, "\nKept workspaces"));
    }
    for it in kept {
        if let BoxState::Kept { since } = it.state {
            let name = format!("{:name_width$}", it.name.to_string());
            let removed = format!("removed {}", ui::ago(since));
            ui::done(format!(
                "{}  {removed:state_width$}  {:>8}",
                paint(ui::NAME, name),
                size(&it.name)
            ));
        }
    }
}

fn describe_git(it: &Listed, identities: &BTreeMap<BoxName, Identity>) -> String {
    let Choices { git, .. } = it.choices.clone().unwrap_or_default();
    match (&git, identities.get(&it.name)) {
        (Git::None, _) => "none".into(),
        (Git::File(file), now) => match (now, git::read(file).ok().map(|it| it.identity)) {
            (Some(now), Some(next)) if now.email != next.email => {
                format!("{}, from the next start {}", now.email, next.email)
            }
            (Some(now), Some(next)) if now.name != next.name => {
                format!("{} as {}, from the next start {}", now.email, now.name, next.name)
            }
            (Some(it), _) => it.email.clone(),
            (None, Some(it)) => it.email,
            (None, None) => file.display().to_string(),
        },
    }
}

fn visible_width(text: &str) -> usize {
    anstream::adapter::strip_str(text).to_string().chars().count()
}

fn describe(it: &Listed, shortage: Option<Shortage>) -> String {
    let bad = |text: String| format!("{} {text}", paint(ui::BAD, "✗"));
    let waiting = |what| format!("{} waiting for {what}", paint(ui::WARNING, "○"));
    match it.state {
        BoxState::Running => match &it.unreachable {
            Err(Trouble::TooManyProcesses) => bad("running, too many processes".into()),
            Err(Trouble::NotResponding) => bad("running, not responding".into()),
            Ok(agents) if agents.is_empty() => {
                let update = if it.update_waiting { ", update waiting" } else { "" };
                format!("{} running{update}", paint(ui::GOOD, "●"))
            }
            Ok(agents) => bad(format!("running, no remote control: {}", titles(agents))),
        },
        BoxState::Stopped => format!("{} stopped", paint(ui::FAINT, "○")),
        BoxState::Down => match shortage {
            Some(Shortage::Memory { .. }) => waiting("memory"),
            Some(Shortage::Disk { .. }) => waiting("disk space"),
            None => bad("down, should be running".into()),
        },
        BoxState::StillRunning => bad("still running, should be stopped".into()),
        BoxState::CreationInterrupted => bad("creation interrupted".into()),
        BoxState::RemovalInterrupted => bad("removal interrupted".into()),
        BoxState::Missing(folder) => bad(format!("{folder} missing")),
        BoxState::Kept { .. } | BoxState::Absent => String::new(),
    }
}

fn titles(agents: &[Agent]) -> String {
    agents.iter().map(|agent| agent.title()).collect::<Vec<_>>().join(", ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links_in_the_table_are_short_words_that_lead_to_the_full_address() {
        let url = |port| format!("http://home.example:{port}/?key=0123");
        let pages = [(Page::Review, url(28100)), (Page::Preview, url(28101))];

        let cell = clickable(&LinksOf::Ready(pages));

        assert!(cell.contains(&url(28100)) && cell.contains(&url(28101)));
        assert_eq!(anstream::adapter::strip_str(&cell).to_string(), "Review · Preview");
    }
}
