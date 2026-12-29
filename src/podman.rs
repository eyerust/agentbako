use std::{
    collections::BTreeMap,
    ffi::OsStr,
    fs::{self, File, Permissions},
    io::{ErrorKind, IsTerminal, Read, Seek, Write},
    net::TcpListener,
    ops::Range,
    os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt},
    path::{Path, PathBuf},
    process::{Child, ChildStdout, Command, Stdio},
    str::FromStr,
    sync::{
        Mutex, PoisonError,
        atomic::{AtomicBool, Ordering},
    },
    thread::{self, JoinHandle},
    time::SystemTime,
};

use anyhow::{Context, bail, ensure};
use bytesize::ByteSize;
use clap::ValueEnum;

use crate::{
    agent::{Agent, Remote},
    check::{self, Answer, Project},
    choices::{Choices, Git, Profile, Workflow},
    config::{PerBox, Places, Settings},
    devices::{self, Devices},
    feedback::{self, Sharing},
    git::{self, ForBox, Identity, Owner},
    github::Repository,
    host::{Folder, Host, Made, Observed, Wanted},
    ids::IdRange,
    image,
    instructions::{self, Layer},
    links::{Key, LinkHost, Links, Page, Ports},
    name::BoxName,
    notice::{self, Event, Notice},
    publish::News,
    resources::{Resources, Shortage},
    sign::{Exported, Signed},
    ui,
};

/// Set by Ctrl+C. The steps of a creation check it, the steps that undo one do not.
static INTERRUPTED: AtomicBool = AtomicBool::new(false);

/// While true, Ctrl+C lets the running command undo its work instead of ending it.
static CAN_UNDO: AtomicBool = AtomicBool::new(false);

/// Found before the one that the toolkit mounts, which SELinux blocks.
const NVIDIA_SMI_IN_BOX: &str = "/usr/local/bin/nvidia-smi";

/// No box can have this name. One that a power cut left is replaced by the next.
const COLLECTING: &str = "agentbako.collect";

const MOVED: &str = "the branch or the box changed in the meantime, so nothing was signed";

/// Lasts until it is dropped.
pub struct Undoable(bool);

impl Undoable {
    pub fn begin() -> Self {
        Self(CAN_UNDO.swap(true, Ordering::Relaxed))
    }
}

impl Drop for Undoable {
    fn drop(&mut self) {
        CAN_UNDO.store(self.0, Ordering::Relaxed);
    }
}

pub fn on_interrupt() {
    match CAN_UNDO.load(Ordering::Relaxed) {
        true => INTERRUPTED.store(true, Ordering::Relaxed),
        false => {
            delete_signing_folder();
            ui::cancelled();
            std::process::exit(130)
        }
    }
}

pub fn was_interrupted() -> bool {
    INTERRUPTED.load(Ordering::Relaxed)
}

/// For Ctrl+C that was meant for another program, such as a pager.
pub fn forget_interrupt() {
    INTERRUPTED.store(false, Ordering::Relaxed);
}

/// Ctrl+C ends the process at once, so it has to know what to delete.
static SIGNING_FOLDER: Mutex<Option<PathBuf>> = Mutex::new(None);

fn delete_signing_folder() {
    if let Some(folder) = SIGNING_FOLDER.lock().unwrap_or_else(PoisonError::into_inner).take() {
        let _ = fs::remove_dir_all(folder);
    }
}

/// An empty folder for one signing at a time. It is deleted when this is dropped.
pub struct SigningFolder {
    pub path: PathBuf,
    _lock: File,
}

impl Drop for SigningFolder {
    fn drop(&mut self) {
        delete_signing_folder();
    }
}

/// Rootless Podman run by the owner's systemd, through one Quadlet file per box.
pub struct Podman {
    /// Holds `<name>/workspace` and `<name>/home`.
    boxes: PathBuf,
    units: PathBuf,
    settings: Settings,
}

impl Podman {
    pub fn open(places: &Places, settings: Settings) -> anyhow::Result<Self> {
        let boxes = places.data.join("agentbako/boxes");
        let units = places.config.join("containers/systemd");
        let text = boxes.to_str().context("the data folder's path is not valid text")?;
        ensure!(
            !text.contains([' ', '%', ':', '"', '\\']),
            "the path {text} contains characters that systemd or Podman would misread"
        );
        fs::create_dir_all(&boxes)?;
        fs::create_dir_all(&units)?;
        let it = Self { boxes, units, settings };
        it.delete_abandoned_signing()?;
        Ok(it)
    }

    /// Held while a command works on boxes, but never while it waits for the owner.
    pub fn lock(&self) -> anyhow::Result<File> {
        lock_file(&self.boxes.with_file_name("lock"), "Waiting for another agentbako command")
    }

    /// None while another command holds the lock.
    pub fn try_lock(&self) -> anyhow::Result<Option<File>> {
        let file = File::create(self.boxes.with_file_name("lock"))?;
        Ok(file.try_lock().is_ok().then_some(file))
    }

    pub fn settings(&self) -> &Settings {
        &self.settings
    }

    /// systemd calls this before every start, also after a reboot.
    pub fn deliver(&self, name: &BoxName) -> anyhow::Result<()> {
        let choices = self.choices(name)?.context("no such box")?;
        let folder = self.instructions(name);
        instructions::write(&folder, &self.layers(name, &choices)?)?;
        let program = folder.join("nvidia-smi");
        if read(&self.unit_file(name))?.is_some_and(|it| it.contains(NVIDIA_SMI_IN_BOX)) {
            // Anew each time, because it has to fit the driver. An old one is better than no box.
            let unfinished = program.with_extension("new");
            let copied = fs::copy(devices::NVIDIA_SMI, &unfinished)
                .and_then(|_| fs::set_permissions(&unfinished, Permissions::from_mode(0o755)))
                .and_then(|()| fs::rename(&unfinished, &program));
            if !program.exists() {
                copied.with_context(|| format!("could not copy {}", devices::NVIDIA_SMI))?;
            }
        } else {
            remove_file(&program)?;
        }
        let config = folder.join("gitconfig");
        let owner = match &choices.git {
            Git::None => None,
            Git::File(file) => match git::read(file) {
                Ok(owner) => Some(owner),
                // A mistake in the owner's file must neither stop a box after a reboot nor change
                // whose name is on its commits. `start` and `list` tell the owner.
                Err(_) if config.exists() => return Ok(()),
                Err(error) => return Err(error),
            },
        };
        let ForBox { config: text, signers } = git::for_box(owner.as_ref(), name);
        write_readable(&folder.join("signers"), &signers)?;
        write_readable(&config, &text)
    }

    /// Everything that agents in this box are told.
    pub fn layers(&self, name: &BoxName, choices: &Choices) -> anyhow::Result<Vec<Layer>> {
        let mut layers = instructions::layers(name, choices);
        if let (Some(host), Some(links)) = (self.link_host(), self.links(name)?) {
            layers.push(links.layer(name, host));
        }
        layers.extend(devices::layer(&self.given_devices(name)?));
        if self.receives_feedback(name)? {
            layers.push(feedback::layer());
        }
        Ok(layers)
    }

    /// Since its last start, or from the next one if the settings changed.
    fn receives_feedback(&self, name: &BoxName) -> anyhow::Result<bool> {
        Ok(read(&self.unit_file(name))?.is_some_and(|it| it.contains(feedback::IN_BOX)))
    }

    /// Whether the agents in this box were told about it when it last started.
    pub fn knows_feedback(&self, name: &BoxName) -> bool {
        let told = fs::read_to_string(self.instructions(name).join("AGENTS.md"));
        told.is_ok_and(|it| it.contains(feedback::IN_BOX))
    }

    pub fn link_host(&self) -> Option<&LinkHost> {
        self.settings.links.host.as_ref()
    }

    /// None for a box that was last started before there were links, or while all ports are taken.
    pub fn links(&self, name: &BoxName) -> anyhow::Result<Option<Links>> {
        let unit = read(&self.unit_file(name))?.unwrap_or_default();
        unit.lines().find_map(|line| line.strip_prefix("Links=")).map(str::parse).transpose()
    }

    /// Whether the agents in this box were given these links when it last started.
    pub fn knows_links(&self, name: &BoxName, links: &Links) -> bool {
        let told =
            fs::read_to_string(self.instructions(name).join("AGENTS.md")).unwrap_or_default();
        self.link_host()
            .is_some_and(|host| Page::ALL.iter().all(|page| told.contains(&links.url(host, *page))))
    }

    /// What the box got at its last start, as in its unit file.
    pub fn given_devices(&self, name: &BoxName) -> anyhow::Result<Vec<String>> {
        let unit = read(&self.unit_file(name))?.unwrap_or_default();
        let given = unit.lines().filter_map(|line| line.strip_prefix("AddDevice="));
        Ok(given.map(str::to_owned).collect())
    }

    /// Where `publish` pushes to. None until the owner named it. The file is out of the box's
    /// reach and goes with the box.
    pub fn repository(&self, name: &BoxName) -> anyhow::Result<Option<Repository>> {
        read(&self.files(name).join("repository"))?.map(|it| it.trim().parse()).transpose()
    }

    /// The caller holds the lock. Fails if another box has this name by now.
    pub fn set_repository(
        &self,
        name: &BoxName,
        exported: &Exported,
        to: &Repository,
    ) -> anyhow::Result<()> {
        ensure!(
            self.container(name)? == exported.container,
            "the box was restarted meanwhile, so it does not know yet what GitHub has. Publish again"
        );
        write(&self.files(name).join("repository"), &to.url())
    }

    /// The remote in the box that leads to this repository, or a new one. Others stay as they are.
    fn remote_for(&self, exported: &Exported, repository: &Repository) -> anyhow::Result<String> {
        let git = |arguments: &[&str]| {
            run(in_container(&exported.container, "60").arg("git").args(arguments))
        };
        let names = git(&["remote"])?;
        // Fails if there is none.
        let addresses = git(&["config", "--get-regexp", r"^remote\..*\.url$"]).unwrap_or_default();
        let existing = addresses.lines().find_map(|line| {
            let (key, address) = line.split_once(' ')?;
            let is_it = address.parse::<Repository>().is_ok_and(|it| it.id() == repository.id());
            is_it.then(|| key.strip_prefix("remote.")?.strip_suffix(".url"))?
        });
        if let Some(name) = existing {
            git::check_branch(&format!("refs/remotes/{name}/main"))?;
            return Ok(name.to_owned());
        }
        let numbered = (2..).map(|number| format!("github-{number}"));
        let mut free = ["origin".to_owned(), "github".to_owned()].into_iter().chain(numbered);
        let name = free.find(|it| !names.lines().any(|name| name == it)).context("no free name")?;
        git(&["remote", "add", &name, &format!("{repository}.git")])?;
        Ok(name)
    }

    /// What the owner signed last on this branch of the box.
    pub fn last_signed(&self, name: &BoxName, branch: &str) -> anyhow::Result<Option<String>> {
        let text = read(&self.files(name).join("signed"))?.unwrap_or_default();
        let mut entries = text.lines().filter_map(|line| line.split_once(' '));
        Ok(entries.find(|(it, _)| *it == branch).map(|(_, id)| id.to_owned()))
    }

    /// Out of the box's reach. Goes with the box.
    pub fn remember_signed(&self, name: &BoxName, signed: &Signed) -> anyhow::Result<()> {
        let file = self.files(name).join("signed");
        let text = read(&file)?.unwrap_or_default();
        let others = text
            .lines()
            .filter(|line| line.split_once(' ').is_some_and(|(branch, _)| branch != signed.branch));
        let own = format!("{} {}", signed.branch, signed.tip);
        write(&file, &others.chain([own.as_str()]).collect::<Vec<_>>().join("\n"))
    }

    /// Updates what the box knows about GitHub. Its branches, files and existing tags do not
    /// change. Returns the name of the remote in the box.
    pub fn deliver_news(
        &self,
        exported: &Exported,
        repository: &Repository,
        news: &News,
    ) -> anyhow::Result<String> {
        let inside = |script: &str, arguments: &[&str], input: Stdio| {
            let mut command = in_container(&exported.container, "900");
            run_with(command.args(["sh", "-c", script, "sh"]).args(arguments), input)
                .context("the box did not take what is new on GitHub")
        };
        let remote = self.remote_for(exported, repository)?;
        let folder = format!("refs/remotes/{remote}/");

        if let Some(bundle) = &news.bundle {
            let script = r#"set -e
                bundle=$(mktemp); trap 'rm -f "$bundle"' EXIT; cat > "$bundle"
                git bundle unbundle "$bundle" > /dev/null"#;
            inside(script, &[], File::open(bundle)?.into())?;
        }
        let list = "git for-each-ref --format='%(refname) %(symref)' \"$1\"";
        let old = inside(list, &[&folder], Stdio::null())?;
        let is_current = |name: &str| {
            let short = name.strip_prefix(&folder);
            short.is_some_and(|short| news.branches.iter().any(|(it, _)| it == short))
        };
        // Those that lead to another one, such as HEAD, stay.
        let gone = old.lines().filter_map(|line| line.split_once(' '));
        let gone = gone.filter(|(name, leads_to)| leads_to.is_empty() && !is_current(name));
        // First and on their own, because `a` has to go before `a/b` can come.
        let deletions: String = gone.map(|(name, _)| format!("delete {name}\n")).collect();
        let mut updates: String = news
            .branches
            .iter()
            .map(|(name, id)| format!("update {folder}{name} {id}\n"))
            .collect();
        if let Some((name, id)) = &news.tag {
            let tag = format!("refs/tags/{name}");
            if inside("git for-each-ref \"$1\"", &[&tag], Stdio::null())?.is_empty() {
                updates += &format!("create {tag} {id}\n");
            }
        }
        for changes in [deletions, updates] {
            let mut input = tempfile::tempfile()?;
            input.write_all(changes.as_bytes())?;
            input.rewind()?;
            inside("git update-ref --stdin", &[], input.into())?;
        }
        Ok(remote)
    }

    pub fn all_links(&self) -> anyhow::Result<Vec<(BoxName, Links)>> {
        let links = |name: BoxName| Some((self.links(&name).ok()??, name));
        Ok(self.names()?.into_iter().filter_map(links).map(|(links, name)| (name, links)).collect())
    }

    /// Those that a box has, or new ones. The caller holds the lock, so no other box gets the same.
    fn links_for_unit(&self, name: &BoxName) -> anyhow::Result<Option<Links>> {
        if let Some(links) = self.links(name)? {
            return Ok(Some(links));
        }
        let used: Vec<_> = self.all_links()?.iter().map(|(_, it)| it.ports).collect();
        // The second fails for other reasons on a machine without IPv6.
        let is_free = |port| {
            let is_used = |at| {
                TcpListener::bind((at, port)).is_err_and(|it| it.kind() == ErrorKind::AddrInUse)
            };
            !is_used("0.0.0.0") && !is_used("::")
        };
        let Some(ports) = Ports::next(self.last_ports()?, &used, is_free) else { return Ok(None) };
        self.remember_ports(ports)?;
        Ok(Some(Links { ports, key: Key::new()? }))
    }

    /// The ones handed out last, also if their box is gone.
    fn last_ports(&self) -> anyhow::Result<Option<Ports>> {
        let text = read(&self.boxes.with_file_name("last-ports"))?;
        Ok(text.and_then(|it| Ports::starting_at(it.trim().parse().ok()?)))
    }

    /// Durable before a box uses them.
    fn remember_ports(&self, ports: Ports) -> anyhow::Result<()> {
        write(&self.boxes.with_file_name("last-ports"), &ports.first().to_string())
    }

    /// The network of a running box. Podman gives every start a new one with a name of its own.
    pub fn network(&self, name: &BoxName) -> anyhow::Result<PathBuf> {
        let inspect = ["container", "inspect", "--format", "{{.NetworkSettings.SandboxKey}}"];
        let mut podman = Command::new("timeout");
        podman.args(["--kill-after=5", "10", "podman"]).args(inspect);
        let path = run(podman.arg(format!("agentbako-{name}")))?;
        ensure!(!path.trim().is_empty(), "the box is not running");
        Ok(path.trim().into())
    }

    /// On commits in this box since it last started.
    pub fn delivered_identity(&self, name: &BoxName) -> anyhow::Result<Identity> {
        git::identity_in(&self.instructions(name).join("gitconfig"))
    }

    /// Brings the unit files of all boxes up to this version. A new image needs what they mount,
    /// while an old image works with both, so this comes before every build.
    pub fn renew_units(&self) -> anyhow::Result<()> {
        for name in self.names()? {
            let Some(wanted) = self.wanted(&name)? else { continue };
            // Without a range, not even a new unit could run.
            if self.ids(&name).is_ok() {
                let choices = self.choices(&name)?.unwrap_or_default();
                // Left as they are, or a box that waits for its GPU after a reboot would lose it.
                self.write_unit(&name, &choices, wanted, &self.given_devices(&name)?)?;
            }
        }
        systemctl(&["daemon-reload"])
    }

    /// What an agent was given in a new session, as far as it can tell.
    pub fn ask(&self, name: &BoxName, agent: Agent) -> anyhow::Result<Answer> {
        let mut command = in_container(&format!("agentbako-{name}"), "300");
        check::answer(agent, &run(command.args(check::command(agent)))?)
    }

    /// Read inside the box, because a link in the workspace may lead anywhere.
    pub fn project(&self, name: &BoxName) -> anyhow::Result<Project> {
        let script = r#"set -e
            for file in AGENTS.md .agents/skills/*/SKILL.md; do
                if [ -e "$file" ]; then jq -Rs . "$file"; else echo '""'; fi
            done"#;
        let printed = run(as_agent(name).args(["sh", "-c", script]))
            .context("could not read the project's rules and skills")?;
        let mut texts = printed.lines().map(serde_json::from_str);
        let rules = texts.next().context("the box did not answer")??;
        let mut skills: Vec<String> = texts.collect::<Result<_, _>>()?;
        skills.retain(|it| !it.is_empty());
        Ok(Project { rules, skills })
    }

    /// Unlike a name, this never means another container later.
    pub fn container(&self, name: &BoxName) -> anyhow::Result<String> {
        let inspect = ["container", "inspect", "--format", "{{.Id}}"];
        let id = run(Command::new("podman").args(inspect).arg(format!("agentbako-{name}")))?;
        Ok(id.trim().to_owned())
    }

    /// Copies the branch that is checked out in the workspace into an empty folder.
    pub fn export(
        &self,
        container: String,
        folder: &Path,
        owner: Owner,
    ) -> anyhow::Result<Exported> {
        let ask = |arguments: &[&str]| {
            run(in_container(&container, "60").arg("git").args(arguments))
                .map(|it| it.trim().to_owned())
        };
        let branch =
            ask(&["symbolic-ref", "HEAD"]).context("no branch is checked out in /workspace")?;
        ensure!(branch.starts_with("refs/heads/"), "no branch is checked out in /workspace");
        git::check_branch(&branch)?;
        ensure!(
            ask(&["rev-parse", "--verify", "--quiet", "HEAD"]).is_ok(),
            "the branch has no commits yet"
        );
        ensure!(
            ask(&["rev-parse", "--is-shallow-repository"])? == "false",
            "the project's history is incomplete. In the box, run: git fetch --unshallow"
        );
        let mut git = in_container(&container, "900")
            .args(["git", "bundle", "create", "--quiet", "-", &branch, "--remotes"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()?;
        let bundle = git.stdout.take().context("it has no output")?;
        // The bundle, what Git makes of it and the signed commits, without touching the reserve.
        let free = self.resources()?.disk_free.as_u64();
        let max_size = free.saturating_sub(self.settings.min_disk_free.as_u64()) / 3;
        let exported = Exported::receive(container, branch, bundle, max_size, folder, owner);
        let is_complete = git.wait()?.success();
        let exported = exported?;
        ensure!(is_complete, "Git could not copy the commits out of the box");
        Ok(exported)
    }

    /// Fails unless the same container still has the branch where it was.
    pub fn require_unmoved(&self, exported: &Exported) -> anyhow::Result<()> {
        let mut git = in_container(&exported.container, "60");
        let tip = run(git.args(["git", "rev-parse", "--verify", &exported.branch]));
        ensure!(tip.is_ok_and(|it| it.trim() == exported.tip), MOVED);
        Ok(())
    }

    /// Fails if the branch is no longer where it was. Files in the workspace do not change.
    pub fn import(&self, exported: &Exported, signed: &Signed) -> anyhow::Result<()> {
        let script = r#"set -e
            bundle=$(mktemp); trap 'rm -f "$bundle"' EXIT; cat > "$bundle"
            git fetch --quiet --no-tags --no-write-fetch-head "$bundle" refs/heads/signed
            if [ "$(git rev-parse --verify "$1")" != "$3" ]; then echo moved; exit; fi
            git update-ref -m 'agentbako sign' "$1" "$2" "$3""#;
        let mut command = in_container(&exported.container, "900");
        command.args(["sh", "-c", script, "sh", &exported.branch, &signed.tip, &exported.tip]);
        let printed = run_with(&mut command, File::open(&signed.bundle)?.into())
            .context("the box did not take the signed commits")?;
        ensure!(printed.trim() != "moved", MOVED);
        Ok(())
    }

    /// Next to the boxes, because /tmp may be in memory.
    pub fn signing_folder(&self) -> anyhow::Result<SigningFolder> {
        let path = self.boxes.with_file_name("signing");
        let lock = lock_file(&path.with_extension("lock"), "Waiting for another signing")?;
        remove_folder(&path)?;
        fs::DirBuilder::new().mode(0o700).create(&path)?;
        *SIGNING_FOLDER.lock().unwrap_or_else(PoisonError::into_inner) = Some(path.clone());
        Ok(SigningFolder { path, _lock: lock })
    }

    /// What a signing left that was killed. It can be large enough to keep boxes from starting.
    fn delete_abandoned_signing(&self) -> anyhow::Result<()> {
        let folder = self.boxes.with_file_name("signing");
        if folder.exists() {
            let lock = File::create(folder.with_extension("lock"))?;
            if lock.try_lock().is_ok() {
                remove_folder(&folder)?;
            }
        }
        Ok(())
    }

    /// Does not wait, and needs no lock.
    pub fn begin_stop(&self, name: &BoxName) -> anyhow::Result<()> {
        systemctl(&["stop", "--no-block", &service(name)])
    }

    /// Does not wait. The caller holds the lock.
    pub fn begin_start(&self, name: &BoxName) -> anyhow::Result<()> {
        systemctl(&["start", "--no-block", &service(name)])
    }

    /// Also while systemd is about to try again after a failure.
    pub fn is_starting(&self, name: &BoxName) -> anyhow::Result<bool> {
        Ok(property(&service(name), "ActiveState")? == "activating")
    }

    /// Nothing happens to it at the moment, and systemd knows it. A box that had to be killed when
    /// it was stopped counts as failed.
    pub fn can_be_started(&self, name: &BoxName) -> anyhow::Result<bool> {
        Ok(has_ended(&property(&service(name), "ActiveState")?)
            && property(&service(name), "LoadState")? == "loaded")
    }

    pub fn boxes_folder(&self) -> &Path {
        &self.boxes
    }

    pub fn resources(&self) -> anyhow::Result<Resources> {
        Resources::now(&self.boxes)
    }

    pub fn has_free_ids(&self) -> anyhow::Result<bool> {
        Ok(self.find_free_ids()?.is_some())
    }

    pub fn wanted(&self, name: &BoxName) -> anyhow::Result<Option<Wanted>> {
        Ok(read(&self.unit_file(name))?.map(|text| {
            if text.contains("\n[Install]\n") { Wanted::Running } else { Wanted::Stopped }
        }))
    }

    pub fn add_notice(&self, name: &BoxName, event: &Event) -> anyhow::Result<()> {
        notice::add(&self.notices(name), event)
    }

    /// Bytes on disk. Counting takes long in large folders, so those that take more than a few
    /// seconds are left out.
    pub fn sizes(&self, names: &[BoxName]) -> BTreeMap<BoxName, ByteSize> {
        let output = Command::new("podman")
            .args(["unshare", "sh", "-c"])
            .arg("for box; do timeout 5 du --summarize --block-size=1 -- \"$box\" & done; wait")
            .arg("sh")
            .args(names.iter().map(|name| self.files(name)))
            .output();
        let text = output.map(|it| String::from_utf8_lossy(&it.stdout).into_owned());
        let size = |line: &str| {
            let (bytes, path) = line.split_once('\t')?;
            let name = BoxName::from_str(Path::new(path).file_name()?.to_str()?).ok()?;
            Some((name, ByteSize::b(bytes.parse().ok()?)))
        };
        text.unwrap_or_default().lines().filter_map(size).collect()
    }

    /// What an agent's remote control last printed.
    pub fn remote_complaint(&self, name: &BoxName, agent: Agent) -> anyhow::Result<Option<String>> {
        let unit = remote_service(agent);
        let log = run(as_root(name, "30").args([
            "journalctl",
            "--no-pager",
            "--output=cat",
            "--lines=20",
            "--identifier=agentbako-remote",
            "--unit",
            &unit,
        ]))?;
        Ok(last_complaint(&log))
    }

    fn unit_file(&self, name: &BoxName) -> PathBuf {
        self.units.join(format!("agentbako-{name}.container"))
    }

    fn files(&self, name: &BoxName) -> PathBuf {
        self.boxes.join(name.to_string())
    }

    fn folder(&self, name: &BoxName, folder: Folder) -> PathBuf {
        self.files(name).join(folder.to_string())
    }

    /// Folders whose creation or deletion was cut off.
    fn trash(&self, name: &BoxName) -> anyhow::Result<Vec<PathBuf>> {
        let mut paths = entries(&self.files(name))?;
        paths.retain(|path| {
            path.extension().is_some_and(|end| end == "making" || end == "deleting")
        });
        Ok(paths)
    }

    fn empty_trash(&self, name: &BoxName) -> anyhow::Result<()> {
        self.trash(name)?.iter().try_for_each(|path| delete_tree(path))
    }

    fn notices(&self, name: &BoxName) -> PathBuf {
        self.files(name).join("notices")
    }

    fn instructions(&self, name: &BoxName) -> PathBuf {
        self.files(name).join("instructions")
    }

    fn write_unit(
        &self,
        name: &BoxName,
        choices: &Choices,
        wanted: Wanted,
        devices: &[String],
    ) -> anyhow::Result<()> {
        let limits = &self.settings.per_box;
        let links = self.links_for_unit(name)?;
        let feedback = self.settings.feedback.to.as_ref() == Some(name);
        if feedback {
            feedback::create_folder(&Sharing::folder(self, name))?;
        }
        let text = quadlet(
            name,
            &self.files(name),
            self.ids(name)?,
            limits,
            choices,
            &Given { devices, links, feedback },
            wanted,
        );
        if wanted == Wanted::Running {
            notice::create(&self.notices(name))?;
        }
        // It holds the key of the links.
        write_with(&self.unit_file(name), &text, Some(0o600))
    }

    fn mark(&self, name: &BoxName) -> PathBuf {
        self.files(name).join("creating")
    }

    fn ids(&self, name: &BoxName) -> anyhow::Result<IdRange> {
        let workspace = self.folder(name, Folder::Workspace);
        if !workspace.try_exists()? {
            let unit = read(&self.unit_file(name))?.unwrap_or_default();
            let ranges = claimed_ranges(&unit);
            let range = ranges.first().context("the workspace is missing")?;
            return Ok(IdRange { start: range.start });
        }
        let owner = owners(&[workspace])?[0];
        IdRange::of_folder_owner(owner).context("the workspace belongs to an unexpected user")
    }

    fn free_ids(&self) -> anyhow::Result<IdRange> {
        self.find_free_ids()?.context("no user IDs are left for another box. See: agentbako doctor")
    }

    fn find_free_ids(&self) -> anyhow::Result<Option<IdRange>> {
        let mut used = self.ranges_in_units()?;
        let mut workspaces: Vec<_> = entries(&self.boxes)?;
        workspaces.iter_mut().for_each(|path| path.push("workspace"));
        workspaces.retain(|path| path.exists());
        let owners = owners(&workspaces)?;
        used.extend(owners.into_iter().filter_map(IdRange::of_folder_owner).map(IdRange::as_range));

        let maps = run(Command::new("podman").args([
            "unshare",
            "sh",
            "-c",
            "cat /proc/self/uid_map; echo; cat /proc/self/gid_map",
        ]))?;
        let end = maps.split("\n\n").map(end_of_id_map).min().unwrap_or(0);
        Ok(IdRange::free(end, &used))
    }

    /// Ranges claimed by any Quadlet file, including those of other tools.
    fn ranges_in_units(&self) -> anyhow::Result<Vec<Range<u32>>> {
        let mut ranges = Vec::new();
        for path in entries(&self.units)? {
            if path.extension() != Some(OsStr::new("container")) {
                continue;
            }
            ranges.extend(claimed_ranges(&fs::read_to_string(&path)?));
        }
        Ok(ranges)
    }
}

/// What a box has from this machine, beyond the owner's choices.
struct Given<'a> {
    devices: &'a [String],
    links: Option<Links>,
    feedback: bool,
}

/// Podman deletes the container on every stop, which resets everything outside the two folders.
/// Without the `/tmp` volume, which goes with it, files there would take up memory.
fn quadlet(
    name: &BoxName,
    files: &Path,
    ids: IdRange,
    limits: &PerBox,
    choices: &Choices,
    given: &Given,
    wanted: Wanted,
) -> String {
    let install = match wanted {
        Wanted::Running => "\n[Install]\nWantedBy=default.target\n",
        Wanted::Stopped => "",
    };
    let links = given.links.as_ref().map(|it| format!("Links={it}\n")).unwrap_or_default();
    let mut devices: String = given.devices.iter().map(|it| format!("AddDevice={it}\n")).collect();
    if devices::has_nvidia(given.devices) && Path::new(devices::NVIDIA_SMI).exists() {
        let program = files.join("instructions/nvidia-smi");
        devices += &format!("Volume={}:{NVIDIA_SMI_IN_BOX}:ro,Z\n", program.display());
    }
    let feedback = match given.feedback {
        true => format!("Volume={}/feedback:{}:ro,Z\n", files.display(), feedback::IN_BOX),
        false => String::new(),
    };
    format!(
        "[Unit]
Description=agentbako box {name}
Wants=agentbako.guard.service
After=agentbako.guard.service

[X-Agentbako]
Profile={profile}
Workflow={workflow}
Git={git}
Kvm={kvm}
Gpu={gpu}
{links}
[Container]
ContainerName=agentbako-{name}
HostName={name}
Image={image}
Pull=never
Notify=true
PidsLimit={processes}
StopTimeout=30
Volume={files}/workspace:/workspace:Z
Volume={files}/home:/home/agent:Z
Volume=/tmp
Volume={files}/notices:/run/agentbako/notices:ro,Z
Volume={files}/instructions:/etc/agentbako:ro,Z
{feedback}SecurityLabelLevel={level}
UIDMap=0:{start}:{size}
GIDMap=0:{start}:{size}
{devices}
[Service]
Restart=on-failure
RestartSec=10
TimeoutStartSec=300
Slice=agentbako.slice
OOMScoreAdjust=500
ExecCondition=%h/.local/bin/agentbako internal can-start
ExecStartPre=%h/.local/bin/agentbako internal deliver {name}
TasksMax=infinity
CPUQuota={cpus}%
{install}",
        image = image::newest(choices.profile),
        profile = choices.profile,
        workflow = choices.workflow,
        git = choices.git,
        kvm = choices.kvm,
        gpu = choices.gpu,
        files = files.display(),
        level = ids.selinux_level(),
        start = ids.start,
        size = IdRange::SIZE,
        cpus = u64::from(limits.cpus.get()) * 100,
        processes = limits.processes,
    )
}

impl Sharing for Podman {
    type Archive = Printed;

    /// Without kept workspaces, which have no conversations any more.
    fn boxes(&self) -> anyhow::Result<Vec<BoxName>> {
        let mut boxes = Vec::new();
        for name in self.names()? {
            if self.choices(&name)?.is_some() {
                boxes.push(name);
            }
        }
        Ok(boxes)
    }

    /// In a container of its own that has the user IDs and the SELinux level of the box, but only
    /// its home, read-only. So it works while the box is stopped, and a link that the box planted
    /// leads nowhere.
    fn archive(&self, name: &BoxName) -> anyhow::Result<Printed> {
        let choices = self.choices(name)?.context("no such box")?;
        let ids = self.ids(name)?;
        let range = format!("0:{}:{}", ids.start, IdRange::SIZE);
        let mut podman = Command::new("podman");
        podman.args(["run", "--rm", "--replace", "--name", COLLECTING]);
        podman.args(["--network=none", "--read-only", "--pull=never"]);
        podman.args(["--timeout=900", "--memory=512m", "--pids-limit=64"]);
        podman.args(["--uidmap", &range, "--gidmap", &range, "--user", "agent"]);
        podman.args(["--security-opt", &format!("label=level:{}", ids.selinux_level())]);
        let home = self.folder(name, Folder::Home);
        podman.args(["--volume", &format!("{}:/home/agent:ro", home.display())]);
        podman.arg(image::newest(choices.profile));
        podman.args(["bash", "-c", feedback::ARCHIVE, "bash", "/home/agent"]);
        Printed::of(&mut podman)
    }

    fn folder(&self, name: &BoxName) -> PathBuf {
        self.files(name).join("feedback")
    }

    fn space(&self) -> anyhow::Result<ByteSize> {
        Ok(self.resources()?.spare_disk(&self.settings))
    }
}

/// What a command prints. The end is an error if the command failed.
pub struct Printed {
    child: Child,
    output: ChildStdout,
    errors: Option<JoinHandle<Vec<u8>>>,
}

impl Printed {
    fn of(command: &mut Command) -> anyhow::Result<Self> {
        command.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
        let mut child = command.spawn()?;
        let output = child.stdout.take().context("it has no output")?;
        let errors = child.stderr.take().context("it has no output")?;
        // A box could cause errors without end.
        let errors = thread::spawn(move || {
            let mut text = Vec::new();
            let _ = errors.take(64 << 10).read_to_end(&mut text);
            text
        });
        Ok(Self { child, output, errors: Some(errors) })
    }
}

impl Read for Printed {
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        let count = self.output.read(buffer)?;
        if count == 0 && !buffer.is_empty() && !self.child.wait()?.success() {
            let errors = self.errors.take().and_then(|it| it.join().ok()).unwrap_or_default();
            return Err(std::io::Error::other(end_of(&errors)));
        }
        Ok(count)
    }
}

impl Host for Podman {
    fn names(&self) -> anyhow::Result<Vec<BoxName>> {
        let units = entries(&self.units)?.into_iter().filter_map(|path| {
            let file = path.file_name()?.to_str()?;
            BoxName::from_str(file.strip_prefix("agentbako-")?.strip_suffix(".container")?).ok()
        });
        let files = entries(&self.boxes)?
            .into_iter()
            .filter(|path| path.is_dir())
            .filter_map(|path| BoxName::from_str(path.file_name()?.to_str()?).ok());
        let mut names: Vec<_> = units.chain(files).collect();
        names.sort();
        names.dedup();
        Ok(names)
    }

    fn observe(&self, name: &BoxName) -> anyhow::Result<Observed> {
        let files = self.files(name);
        let creating = match read(&self.mark(name))? {
            // Cut off while it was being marked, so nothing was made yet.
            None if self.mark(name).with_extension("new").try_exists()? => Some(Made::default()),
            None => None,
            Some(mark) => {
                let made = |folder: Folder| -> anyhow::Result<bool> {
                    let Some(id) = identity(&self.folder(name, folder))? else { return Ok(false) };
                    Ok(mark.lines().any(|line| line == format!("{folder} {id}")))
                };
                Some(Made { workspace: made(Folder::Workspace)?, home: made(Folder::Home)? })
            }
        };
        let definition = self.wanted(name)?;
        Ok(Observed {
            creating,
            definition,
            has_workspace: self.folder(name, Folder::Workspace).try_exists()?,
            has_home: self.folder(name, Folder::Home).try_exists()?
                || !self.trash(name)?.is_empty(),
            // While it comes up or goes down, it is not yet what was wanted.
            is_running: match definition {
                Some(Wanted::Running) => property(&service(name), "ActiveState")? == "active",
                Some(Wanted::Stopped) => !has_ended(&property(&service(name), "ActiveState")?),
                None => false,
            },
            changed: fs::metadata(files)
                .and_then(|it| it.modified())
                .unwrap_or(SystemTime::UNIX_EPOCH),
        })
    }

    fn shortage(&self) -> anyhow::Result<Option<Shortage>> {
        Ok(self.resources()?.shortage(&self.settings))
    }

    fn ensure_image(&mut self, profile: Profile) -> anyhow::Result<()> {
        check_interrupt()?;
        let outdated = image::outdated(profile)?;
        if outdated.is_empty() {
            return Ok(());
        }
        self.renew_units()?;
        image::rebuild(&outdated)
    }

    fn mark_creating(&mut self, name: &BoxName) -> anyhow::Result<()> {
        fs::create_dir_all(self.files(name))?;
        write(&self.mark(name), "")?;
        sync(&self.boxes)
    }

    fn clear_creating(&mut self, name: &BoxName) -> anyhow::Result<()> {
        self.empty_trash(name)?;
        remove_file(&self.mark(name))?;
        remove_if_empty(&self.files(name))
    }

    fn define(&mut self, name: &BoxName, choices: &Choices) -> anyhow::Result<()> {
        check_interrupt()?;
        self.write_unit(name, choices, Wanted::Running, &Devices::now().for_box(choices))?;
        systemctl(&["daemon-reload"])
    }

    fn want(&mut self, name: &BoxName, wanted: Wanted) -> anyhow::Result<()> {
        check_interrupt()?;
        let choices = self.choices(name)?.context("no such box")?;
        let devices = match wanted {
            Wanted::Running => Devices::now().for_box(&choices),
            Wanted::Stopped => self.given_devices(name)?,
        };
        self.write_unit(name, &choices, wanted, &devices)?;
        systemctl(&["daemon-reload"])
    }

    fn choices(&self, name: &BoxName) -> anyhow::Result<Option<Choices>> {
        read(&self.unit_file(name))?.map(|unit| choices_in(&unit)).transpose()
    }

    fn undefine(&mut self, name: &BoxName) -> anyhow::Result<()> {
        remove_file(&self.unit_file(name))?;
        remove_file(&self.notices(name))?;
        remove_file(&self.files(name).join("repository"))?;
        remove_file(&self.files(name).join("signed"))?;
        remove_folder(&self.instructions(name))?;
        remove_folder(&Sharing::folder(self, name))?;
        systemctl(&["daemon-reload"])
    }

    /// Appears under its real name only once the mark can tell it from any other folder.
    fn create_folder(&mut self, name: &BoxName, folder: Folder) -> anyhow::Result<()> {
        check_interrupt()?;
        let ids = match folder {
            Folder::Workspace => self.free_ids()?,
            Folder::Home => self.ids(name)?,
        };
        let path = self.folder(name, folder);
        ensure!(!path.try_exists()?, "{} already exists", path.display());
        let making = path.with_extension("making");
        fs::create_dir(&making)?;
        let owner = format!("{0}:{0}", ids.agent());
        run(Command::new("podman").args(["unshare", "chown", &owner]).arg(&making))?;
        let id = identity(&making)?.context("the new folder is gone")?;
        let mark = read(&self.mark(name))?.context("nothing is being created")?;
        write(&self.mark(name), &format!("{mark}{folder} {id}\n"))?;
        fs::rename(&making, &path)?;
        sync(&self.files(name))
    }

    /// Renamed first, so a half-deleted folder can never be taken for a whole one.
    fn delete_folder(&mut self, name: &BoxName, folder: Folder) -> anyhow::Result<()> {
        let path = self.folder(name, folder);
        self.empty_trash(name)?;
        if path.try_exists()? {
            let trash = path.with_extension("deleting");
            fs::rename(&path, &trash)?;
            sync(&self.files(name))?;
            delete_tree(&trash)?;
        }
        remove_if_empty(&self.files(name))
    }

    fn start(&mut self, name: &BoxName) -> anyhow::Result<()> {
        check_interrupt()?;
        systemctl(&["start", &service(name)])
            .with_context(|| format!("see: journalctl --user -u {}", service(name)))?;
        // systemd counts a start that was refused for lack of memory or disk space as a success.
        let state = property(&service(name), "ActiveState")?;
        ensure!(state == "active", "it is {state}. See: journalctl --user -u {}", service(name));
        check_interrupt()
    }

    fn stop(&mut self, name: &BoxName) -> anyhow::Result<()> {
        if property(&service(name), "LoadState")? != "not-found" {
            systemctl(&["stop", &service(name)])?;
            let state = property(&service(name), "ActiveState")?;
            ensure!(has_ended(&state), "it is still {state}");
            // Forgets an earlier crash. Fails harmlessly when there was none.
            let _ = systemctl(&["reset-failed", &service(name)]);
        }
        // Normally gone by now. Folders may be deleted next, so nothing may still use them.
        let container = format!("agentbako-{name}");
        run(Command::new("podman").args(["rm", "--force", "--ignore", "--volumes", &container]))
            .map(drop)
    }

    fn runs_old_image(&self, name: &BoxName) -> anyhow::Result<bool> {
        let id = |arguments: &[&str]| run(Command::new("podman").args(arguments));
        let profile = self.choices(name)?.unwrap_or_default().profile;
        let newest = image::newest(profile);
        let container = format!("agentbako-{name}");
        let used = id(&["container", "inspect", "--format", "{{.Image}}", &container])?;
        let is_newest = used == id(&["image", "inspect", "--format", "{{.Id}}", &newest])?;
        Ok(!is_newest || !image::contains_newest_base(profile)?)
    }

    fn has_too_many_processes(&self, name: &BoxName) -> anyhow::Result<bool> {
        let count = property(&service(name), "TasksCurrent")?.parse::<u64>().unwrap_or(0);
        // The count moves while processes die and new ones take their place.
        Ok(count >= u64::from(self.settings.per_box.processes.get()) * 9 / 10)
    }

    fn last_notice(&self, name: &BoxName) -> anyhow::Result<Option<Notice>> {
        notice::last(&self.notices(name))
    }

    fn enter(&self, name: &BoxName) -> anyhow::Result<i32> {
        let status = interactive(name, &["bash", "-l"]).status()?;
        Ok(status.code().unwrap_or(1))
    }

    fn is_logged_in(&self, name: &BoxName, agent: Agent) -> anyhow::Result<bool> {
        let status = as_agent(name)
            .args(agent.login_check())
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()?;
        match status.code() {
            Some(0) => Ok(true),
            Some(1) => Ok(false),
            _ => bail!("could not find out whether {} is logged in", agent.title()),
        }
    }

    fn log_in(&self, name: &BoxName, agent: Agent) -> anyhow::Result<()> {
        interactive(name, agent.login_command()).status()?;
        Ok(())
    }

    fn enable_remote(&mut self, name: &BoxName, agent: Agent) -> anyhow::Result<()> {
        let mark = format!("/home/agent/.config/agentbako/remote/{}", agent.id());
        run(as_agent(name).args(["install", "-D", "/dev/null", &mark]))?;
        run(as_root(name, "30").args(["systemctl", "restart", &remote_service(agent)]))?;
        Ok(())
    }

    fn remote(&self, name: &BoxName, agent: Agent) -> anyhow::Result<Remote> {
        let script = "test -e /home/agent/.config/agentbako/remote/$1 || { echo off; exit; }
            systemctl show --timestamp=unix -p ActiveState -p NRestarts -p ActiveEnterTimestamp $2
            date +now=%s";
        let report = run(as_root(name, "10").args([
            "sh",
            "-c",
            script,
            "sh",
            agent.id(),
            &remote_service(agent),
        ]))?;
        Ok(remote_from(&report))
    }
}

/// Codex hides the reason in a log line. The others print it last.
fn last_complaint(log: &str) -> Option<String> {
    let lines: Vec<_> = log.lines().map(ui::plain).filter(|line| !line.trim().is_empty()).collect();
    let logged = lines.iter().rev().find_map(|line| {
        let (_, error) = line.split_once("error=")?;
        Some(error.split(" error_kind=").next()?.to_owned())
    });
    logged.or_else(|| lines.last().cloned())
}

/// A process that keeps dying is up for a moment after each restart, so a restarted one counts
/// only once it has lasted.
fn remote_from(report: &str) -> Remote {
    if report.trim() == "off" {
        return Remote::Off;
    }
    let value = |key: &str| {
        report.lines().find_map(|line| line.strip_prefix(key)?.strip_prefix('=')).unwrap_or("")
    };
    let number = |key| value(key).trim_start_matches('@').parse::<u64>().unwrap_or(0);
    let has_lasted = number("now").saturating_sub(number("ActiveEnterTimestamp")) >= 30;
    if value("ActiveState") == "active" && (number("NRestarts") == 0 || has_lasted) {
        Remote::Up
    } else {
        Remote::Down
    }
}

/// systemd ignores the section, because its name starts with X-.
fn choices_in(unit: &str) -> anyhow::Result<Choices> {
    let Some((_, section)) = unit.split_once("\n[X-Agentbako]\n") else {
        return Ok(Choices::default());
    };
    let value = |key: &str| {
        let mut lines = section.lines().take_while(|line| !line.starts_with('['));
        let value = lines.find_map(|line| line.strip_prefix(key)?.strip_prefix('='));
        value.with_context(|| format!("the unit file lacks {key}"))
    };
    // Boxes from before there was this choice have neither.
    let is_chosen = |key: &str| value(key).is_ok_and(|it| it == "true");
    let unknown = |error| anyhow::anyhow!("this version of agentbako does not know it: {error}");
    Ok(Choices {
        profile: Profile::from_str(value("Profile")?, false).map_err(unknown)?,
        workflow: Workflow::from_str(value("Workflow")?, false).map_err(unknown)?,
        git: value("Git")?.parse()?,
        kvm: is_chosen("Kvm"),
        gpu: is_chosen("Gpu"),
    })
}

/// The user IDs that a Quadlet file maps into its container.
fn claimed_ranges(unit: &str) -> Vec<Range<u32>> {
    let maps = unit.lines().filter_map(|line| line.strip_prefix("UIDMap="));
    maps.filter_map(|map| {
        let mut numbers = map.split(':').skip(1).map(|part| part.trim_start_matches('@').parse());
        let (start, size): (u32, u32) = (numbers.next()?.ok()?, numbers.next()?.ok()?);
        Some(start..start.saturating_add(size))
    })
    .collect()
}

/// Identifies a folder even after it was renamed or another one took its place.
fn identity(folder: &Path) -> anyhow::Result<Option<u64>> {
    match fs::metadata(folder) {
        Ok(it) => Ok(Some(it.ino())),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.into()),
    }
}

fn has_ended(state: &str) -> bool {
    matches!(state, "inactive" | "failed")
}

fn service(name: &BoxName) -> String {
    format!("agentbako-{name}.service")
}

fn remote_service(agent: Agent) -> String {
    format!("agentbako-remote@{}.service", agent.id())
}

/// A box may be broken or worse, so its answers have to come in time.
fn as_root(name: &BoxName, seconds: &str) -> Command {
    let mut command = Command::new("timeout");
    command.args(["--kill-after=5", seconds, "podman", "exec", "--user", "root"]);
    command.arg(format!("agentbako-{name}"));
    command
}

fn as_agent(name: &BoxName) -> Command {
    in_container(&format!("agentbako-{name}"), "60")
}

/// As the agent, in the workspace.
fn in_container(container: &str, seconds: &str) -> Command {
    let mut command = Command::new("timeout");
    command.args(["--kill-after=5", seconds, "podman", "exec", "--interactive"]);
    command.args(["--user", "agent", "--workdir", "/workspace", container]);
    command
}

fn interactive(name: &BoxName, inside: &[&str]) -> Command {
    let mut command = Command::new("podman");
    command.args(["exec", "--interactive", "--user", "agent", "--workdir", "/workspace"]);
    if std::io::stdin().is_terminal() {
        command.args(["--tty", "--env", "TERM", "--detach-keys="]);
    }
    command.arg(format!("agentbako-{name}")).args(inside);
    command
}

fn systemctl(arguments: &[&str]) -> anyhow::Result<()> {
    run(Command::new("systemctl").arg("--user").args(arguments)).map(drop)
}

pub(crate) fn property(unit: &str, property: &str) -> anyhow::Result<String> {
    let arguments = ["--user", "show", "--value", "--property", property, unit];
    Ok(run(Command::new("systemctl").args(arguments))?.trim().to_owned())
}

/// Returns the output. Failures carry the end of what the command printed. A box could print
/// without end, so only so much is read, and then the command cannot write any more.
pub(crate) fn run(command: &mut Command) -> anyhow::Result<String> {
    run_with(command, Stdio::null())
}

fn run_with(command: &mut Command, input: Stdio) -> anyhow::Result<String> {
    const MAX: u64 = 4 << 20;
    let program = command.get_program().to_string_lossy().into_owned();
    let mut child = command
        .stdin(input)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .with_context(|| format!("could not run {program}"))?;
    let errors = child.stderr.take().context("it has no output")?;
    let errors = thread::spawn(move || {
        let mut text = Vec::new();
        errors.take(MAX).read_to_end(&mut text).map(|_| text)
    });
    let mut text = Vec::new();
    child.stdout.take().context("it has no output")?.take(MAX).read_to_end(&mut text)?;
    let status = child.wait()?;
    let errors = errors.join().unwrap_or_else(|_| Ok(Vec::new()))?;
    if status.success() {
        return Ok(String::from_utf8(text)?);
    }
    let end = end_of(&errors);
    bail!("{program} failed: {}", if end.is_empty() { status.to_string() } else { end })
}

pub(crate) fn end_of(errors: &[u8]) -> String {
    let errors = String::from_utf8_lossy(errors);
    let lines: Vec<_> = errors.trim().lines().map(ui::plain).collect();
    lines[lines.len().saturating_sub(5)..].join("\n")
}

/// Lasts until the file is dropped, or the process ends in any way.
pub(crate) fn lock_file(path: &Path, waiting: &str) -> anyhow::Result<File> {
    let file = File::create(path)?;
    if file.try_lock().is_err() {
        let spinner = ui::spinner(waiting);
        file.lock()?;
        spinner.finish_and_clear();
    }
    Ok(file)
}

pub fn check_interrupt() -> anyhow::Result<()> {
    ensure!(!was_interrupted(), "interrupted");
    Ok(())
}

/// Owners as rootless Podman numbers them.
fn owners(paths: &[PathBuf]) -> anyhow::Result<Vec<u32>> {
    if paths.is_empty() {
        return Ok(Vec::new());
    }
    let output = run(Command::new("podman").args(["unshare", "stat", "-c", "%u"]).args(paths))?;
    output.lines().map(|line| Ok(line.parse()?)).collect()
}

/// A command that adds IDs beyond every range that any user already has.
pub fn command_for_more_ids() -> Vec<String> {
    const COUNT: u64 = 16 * IdRange::SIZE as u64;
    let taken =
        ["/etc/subuid", "/etc/subgid"].map(|path| fs::read_to_string(path).unwrap_or_default());
    let end_of = |line: &str| {
        let mut numbers = line.split(':').skip(1).map(|part| part.parse::<u64>().unwrap_or(0));
        Some(numbers.next()? + numbers.next()?)
    };
    let start = taken.iter().flat_map(|text| text.lines()).filter_map(end_of).max().unwrap_or(0);
    let start = start.max(100_000).next_multiple_of(COUNT);
    let range = format!("{start}-{}", start + COUNT - 1);
    let user = std::env::var("USER").unwrap_or_default();
    let command = ["sudo", "usermod", "--add-subuids", &range, "--add-subgids", &range, &user];
    command.map(str::to_owned).to_vec()
}

fn end_of_id_map(map: &str) -> u32 {
    map.lines()
        .filter_map(|line| {
            let numbers: Vec<u32> =
                line.split_whitespace().filter_map(|part| part.parse().ok()).collect();
            let [inside, _, count] = numbers[..] else { return None };
            Some(inside.saturating_add(count))
        })
        .max()
        .unwrap_or(0)
}

fn delete_tree(path: &Path) -> anyhow::Result<()> {
    run(Command::new("podman").args(["unshare", "rm", "-rf", "--"]).arg(path)).map(drop)
}

fn entries(folder: &Path) -> anyhow::Result<Vec<PathBuf>> {
    match fs::read_dir(folder) {
        Ok(entries) => {
            Ok(entries.map(|entry| Ok(entry?.path())).collect::<std::io::Result<_>>()?)
        }
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(Vec::new()),
        Err(error) => Err(error).with_context(|| format!("could not read {}", folder.display())),
    }
}

pub(crate) fn read(path: &Path) -> anyhow::Result<Option<String>> {
    match fs::read_to_string(path) {
        Ok(text) => Ok(Some(text)),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error).with_context(|| format!("could not read {}", path.display())),
    }
}

/// Appears complete or not at all, and survives a power cut once this returns. A half-written one
/// has a fixed name, so the next attempt replaces it and `remove_file` finds it.
pub(crate) fn write(path: &Path, text: &str) -> anyhow::Result<()> {
    write_with(path, text, None)
}

/// For files that a box reads, whose agents are other users, whatever the owner's umask says.
pub(crate) fn write_readable(path: &Path, text: &str) -> anyhow::Result<()> {
    write_with(path, text, Some(0o644))
}

/// For a file of the owner's, which keeps its permissions.
pub(crate) fn replace(path: &Path, text: &str) -> anyhow::Result<()> {
    let mode = fs::metadata(path).ok().map(|it| it.permissions().mode() & 0o777);
    write_with(path, text, mode)
}

fn write_with(path: &Path, text: &str, mode: Option<u32>) -> anyhow::Result<()> {
    let unfinished = path.with_extension("new");
    let mut file = File::create(&unfinished)?;
    if let Some(mode) = mode {
        file.set_permissions(Permissions::from_mode(mode))?;
    }
    file.write_all(text.as_bytes())?;
    file.sync_all()?;
    fs::rename(&unfinished, path)?;
    sync(path.parent().context("a file needs a folder")?)
}

fn sync(folder: &Path) -> anyhow::Result<()> {
    Ok(File::open(folder)?.sync_all()?)
}

fn remove_file(path: &Path) -> anyhow::Result<()> {
    for path in [path, &path.with_extension("new")] {
        match fs::remove_file(path) {
            Ok(()) => sync(path.parent().context("a file needs a folder")?)?,
            Err(error) if error.kind() == ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
    }
    Ok(())
}

fn remove_folder(path: &Path) -> anyhow::Result<()> {
    match fs::remove_dir_all(path) {
        Err(error) if error.kind() != ErrorKind::NotFound => Err(error.into()),
        _ => Ok(()),
    }
}

fn remove_if_empty(folder: &Path) -> anyhow::Result<()> {
    match fs::remove_dir(folder) {
        Err(error)
            if !matches!(error.kind(), ErrorKind::NotFound | ErrorKind::DirectoryNotEmpty) =>
        {
            Err(error.into())
        }
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn report(state: &str, restarts: u32, lasted: u32) -> String {
        format!(
            "ActiveState={state}\nNRestarts={restarts}\nActiveEnterTimestamp=@1000\nnow={}\n",
            1000 + lasted
        )
    }

    #[test]
    fn a_process_that_keeps_dying_counts_as_down_between_two_deaths() {
        assert_eq!(remote_from(&report("active", 0, 1)), Remote::Up);
        assert_eq!(remote_from(&report("active", 9, 2)), Remote::Down);
        assert_eq!(remote_from(&report("active", 1, 60)), Remote::Up);
        assert_eq!(remote_from(&report("activating", 3, 60)), Remote::Down);
        assert_eq!(remote_from("off\n"), Remote::Off);
    }

    #[test]
    fn the_reason_for_a_failed_connection_is_found_and_made_harmless() {
        let codex = "Starting app-server\n\u{1b}[33mWARN\u{1b}[0m failed \u{1b}[3merror\u{1b}[0m=HTTP 403: \
                     Multi-factor authentication required error_kind=Other attempt=1\nError: errored.\n";
        assert_eq!(
            last_complaint(codex).unwrap(),
            "HTTP 403: Multi-factor authentication required"
        );
        assert_eq!(
            last_complaint("one\nYou must be logged in\n\n").unwrap(),
            "You must be logged in"
        );
        assert_eq!(last_complaint(""), None);
    }

    #[test]
    fn every_id_range_of_another_tool_counts_as_taken() {
        let unit = "UIDMap=+1000:@1000:1\nUIDMap=0:1:65536\nUIDMap=65536:131073:65536\n";
        assert_eq!(claimed_ranges(unit), [1000..1001, 1..65_537, 131_073..196_609]);
    }

    #[test]
    fn the_id_map_ends_after_its_last_range() {
        assert_eq!(end_of_id_map("0 1000 1\n1 524288 65536\n65537 1000000 131072\n"), 196_609);
    }
}
