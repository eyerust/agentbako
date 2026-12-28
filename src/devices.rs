//! KVM and graphics cards for boxes. A box runs as other users than the owner, so only what a
//! device allows everybody counts here, not what the owner may do.

use std::{
    fs,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    sync::LazyLock,
};

use regex::Regex;

use crate::{
    choices::Choices,
    doctor::{Finding, Fix, Step, Verdict},
    instructions::Layer,
};

const KVM: &str = "/dev/kvm";
/// All cards that the toolkit describes.
const NVIDIA: &str = "nvidia.com/gpu=all";
const KFD: &str = "/dev/kfd";
/// SELinux lets boxes load the host's libraries, but not run its programs. So a box gets a copy.
pub const NVIDIA_SMI: &str = "/usr/bin/nvidia-smi";
/// Writes the description anew. Part of the toolkit since version 1.18.
const REFRESH: &str = "/usr/lib/systemd/system/nvidia-cdi-refresh.service";

/// Devices in a description, which is YAML or JSON.
static NODES: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"[\s"{,-]path"?:\s*"?(/dev/[^\s",}]+)"#).unwrap());

const NVIDIA_VENDOR: &str = "0x10de";
const AMD_VENDOR: &str = "0x1002";

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Device {
    Kvm,
    Gpu,
}

impl Device {
    pub const ALL: [Self; 2] = [Self::Kvm, Self::Gpu];

    pub fn title(self) -> &'static str {
        match self {
            Self::Kvm => "KVM",
            Self::Gpu => "GPU",
        }
    }
}

/// What this machine can give to boxes now. A driver update may change it.
#[derive(Clone, Debug)]
pub struct Devices {
    pub kvm: Access,
    pub gpu: Access,
}

/// Both empty if the machine has no such device. Then `create` does not ask.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Access {
    /// Values for Podman's `--device`, such as `/dev/kvm` or `nvidia.com/gpu=all`.
    pub ready: Vec<String>,
    /// There, but boxes could not use it. A laptop may have one card that works and one like this.
    pub broken: Vec<Problem>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Problem {
    /// What would be in `ready`.
    pub name: String,
    pub reason: String,
    pub fix: Option<Fix>,
}

impl Access {
    pub fn is_absent(&self) -> bool {
        self.ready.is_empty() && self.broken.is_empty()
    }

    fn add(&mut self, name: &str, state: Result<(), Trouble>) {
        match state {
            Ok(()) => self.ready.push(name.to_owned()),
            Err((reason, fix)) => self.broken.push(Problem { name: name.to_owned(), reason, fix }),
        }
    }

    /// A problem is only a warning if a box wants the device.
    pub fn findings(&self, device: Device, is_wanted: bool) -> Vec<Finding> {
        let title = device.title();
        let verdict = if is_wanted { Verdict::Warning } else { Verdict::Hint };
        let mut findings = Vec::new();
        if !self.ready.is_empty() {
            let text = format!("{title} for boxes: {}", self.ready.join(", "));
            findings.push(Finding { verdict: Verdict::Good, text, fix: None });
        }
        findings.extend(self.broken.iter().map(|it| Finding {
            verdict,
            text: format!("{title}: {}", it.reason),
            fix: it.fix.clone(),
        }));
        if self.is_absent() && is_wanted {
            let text = format!("{title}: {}", absent(device));
            findings.push(Finding { verdict, text, fix: None });
        }
        findings
    }
}

type Trouble = (String, Option<Fix>);

impl Devices {
    pub fn now() -> Self {
        Self::under(Path::new("/"))
    }

    /// NVIDIA's own driver: the toolkit's description of it, which has to fit the loaded driver.
    /// Every other card: its render node, not the node that controls the screen. AMD adds
    /// `/dev/kfd`. A machine with several cards gives all of them.
    pub fn under(root: &Path) -> Self {
        let machine = Machine(root);
        let mut kvm = Access::default();
        if machine.path(KVM).exists() {
            kvm.add(KVM, machine.lets_everybody_use(KVM));
        }
        let mut gpu = Access::default();
        let driver = machine.read("/sys/module/nvidia/version");
        if let Some(driver) = &driver {
            gpu.add(NVIDIA, machine.check_nvidia(driver));
        }
        let mut has_amd = false;
        for (node, vendor) in machine.render_nodes() {
            if driver.is_some() && vendor == NVIDIA_VENDOR {
                continue;
            }
            has_amd |= vendor == AMD_VENDOR;
            let is_allowed = machine.check_switch("container_use_dri_devices");
            gpu.add(&node, machine.lets_everybody_use(&node).and(is_allowed));
        }
        if has_amd && machine.path(KFD).exists() {
            let is_allowed = machine.check_switch("container_use_devices");
            gpu.add(KFD, machine.lets_everybody_use(KFD).and(is_allowed));
        }
        Self { kvm, gpu }
    }

    pub fn of(&self, device: Device) -> &Access {
        match device {
            Device::Kvm => &self.kvm,
            Device::Gpu => &self.gpu,
        }
    }

    /// What the box gets when the owner starts it. What cannot be given is left out, because the
    /// owner still has to reach the work inside.
    pub fn for_box(&self, choices: &Choices) -> Vec<String> {
        choices.devices().iter().flat_map(|it| self.of(*it).ready.clone()).collect()
    }

    /// Compares what the owner chose, what the box was given at its last start and what there is
    /// now. For `start`, `restart` and `list`.
    pub fn gaps(&self, choices: &Choices, given: &[String], is_running: bool) -> Vec<Gap> {
        let mut gaps = Vec::new();
        for device in choices.devices() {
            let access = self.of(device);
            let was_given = |name: &String| given.contains(name);
            // A running box goes on with what it has, whatever happened to the driver since.
            let broken = access.broken.iter().filter(|it| !(is_running && was_given(&it.name)));
            gaps.extend(broken.map(|it| Gap::Broken { device, reason: it.reason.clone() }));
            if access.is_absent() && !(is_running && has_any(given, device)) {
                gaps.push(Gap::Broken { device, reason: absent(device).into() });
            }
            // Such as one of two cards that was taken out. The box cannot start without it.
            let is_known = |name: &String| {
                access.ready.contains(name) || access.broken.iter().any(|it| it.name == *name)
            };
            if !is_running && !access.is_absent() {
                let own = given.iter().filter(|it| (*it == KVM) == (device == Device::Kvm));
                gaps.extend(
                    own.filter(|it| !is_known(it))
                        .map(|it| Gap::Broken { device, reason: format!("{it} is gone") }),
                );
            }
            if is_running && !access.ready.iter().all(was_given) {
                gaps.push(Gap::AfterRestart(device));
            }
        }
        gaps
    }
}

/// Why a box lacks a device that was chosen for it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Gap {
    Broken {
        device: Device,
        reason: String,
    },
    /// It works again. The box gets it with `agentbako restart`.
    AfterRestart(Device),
}

pub fn absent(device: Device) -> &'static str {
    match device {
        Device::Kvm => {
            "this machine has no /dev/kvm. Virtualization may be turned off in its firmware"
        }
        Device::Gpu => "this machine has no graphics card that boxes could use",
    }
}

pub fn has_nvidia(given: &[String]) -> bool {
    given.iter().any(|it| it == NVIDIA)
}

fn has_any(given: &[String], device: Device) -> bool {
    given.iter().any(|it| (it == KVM) == (device == Device::Kvm))
}

/// Tells agents what they have. Programs such as QEMU come from the project's setup script.
pub fn layer(given: &[String]) -> Option<Layer> {
    let cards: Vec<_> = given.iter().filter(|it| *it != KVM).map(|it| format!("`{it}`")).collect();
    let mut rules = Vec::new();
    if given.iter().any(|it| it == KVM) {
        rules.push(include_str!("../instructions/kvm.md").trim().to_owned());
    }
    if !cards.is_empty() {
        let text = include_str!("../instructions/gpu.md").replace("{names}", &cards.join(", "));
        rules.push(text.trim().to_owned());
    }
    let rules = rules.join("\n\n");
    (!rules.is_empty()).then(|| Layer { source: "devices", rules: rules.into(), skills: &[] })
}

/// Its files, under another folder in tests.
struct Machine<'a>(&'a Path);

impl Machine<'_> {
    fn path(&self, path: &str) -> PathBuf {
        self.0.join(path.trim_start_matches('/'))
    }

    fn read(&self, path: &str) -> Option<String> {
        fs::read_to_string(self.path(path)).ok().map(|it| it.trim().to_owned())
    }

    fn lets_everybody_use(&self, device: &str) -> Result<(), Trouble> {
        match fs::metadata(self.path(device)) {
            Ok(it) if it.permissions().mode() & 0o006 == 0o006 => Ok(()),
            Ok(_) => {
                Err((format!("{device} is only open to some users, and boxes run as others"), None))
            }
            Err(_) => Err((format!("{device} is missing"), None)),
        }
    }

    /// The switches exist only with SELinux and the policy for containers.
    fn check_switch(&self, name: &str) -> Result<(), Trouble> {
        match self.read(&format!("/sys/fs/selinux/booleans/{name}")) {
            Some(state) if state.starts_with('0') => {
                let reason = format!(
                    "SELinux keeps containers from using it. The fix lets every container use the \
                     devices it was given ({name})"
                );
                Err((reason, Some(as_root(&["setsebool", "-P", &format!("{name}=true")]))))
            }
            _ => Ok(()),
        }
    }

    /// With the maker of each card, such as `0x1002`.
    fn render_nodes(&self) -> Vec<(String, String)> {
        let entries = fs::read_dir(self.path("/sys/class/drm")).into_iter().flatten().flatten();
        let names = entries.filter_map(|it| it.file_name().into_string().ok());
        let mut names: Vec<_> = names.filter(|it| it.starts_with("renderD")).collect();
        names.sort();
        let with_vendor = |name: String| {
            let vendor = self.read(&format!("/sys/class/drm/{name}/device/vendor"));
            (format!("/dev/dri/{name}"), vendor.unwrap_or_default())
        };
        names.into_iter().map(with_vendor).collect()
    }

    fn check_nvidia(&self, driver: &str) -> Result<(), Trouble> {
        let Some(description) = self.nvidia_description() else {
            let has_toolkit = self.path(REFRESH).exists();
            let units = ["nvidia-cdi-refresh.path", "nvidia-cdi-refresh.service"];
            let fix = as_root(&[&["systemctl", "enable", "--now"], &units[..]].concat());
            return Err(match has_toolkit {
                true => ("NVIDIA's container toolkit has not described the card".into(), Some(fix)),
                false => (
                    "NVIDIA's container toolkit is missing. Install nvidia-container-toolkit, \
                     version 1.18 or newer"
                        .into(),
                    None,
                ),
            });
        };
        let refresh = || {
            let fix = as_root(&["systemctl", "restart", "nvidia-cdi-refresh.service"]);
            self.path(REFRESH).exists().then_some(fix)
        };
        // Every library in it carries the driver's version in its name.
        if !description.contains(&format!(".so.{driver}")) {
            let described = described_driver(&description).unwrap_or("another version");
            let reason = format!(
                "NVIDIA's container toolkit describes driver {described}, but {driver} is running"
            );
            return Err((reason, refresh()));
        }
        // Podman refuses to start a box if one of them is missing.
        for node in NODES.captures_iter(&description).map(|it| it[1].to_owned()) {
            if !self.path(&node).exists() {
                let reason = format!("NVIDIA's container toolkit names {node}, which is missing");
                return Err((reason, refresh()));
            }
        }
        self.lets_everybody_use("/dev/nvidiactl")?;
        self.check_switch("container_use_devices")
    }

    /// The one Podman uses: what is in /run hides what is in /etc.
    fn nvidia_description(&self) -> Option<String> {
        ["/var/run/cdi", "/etc/cdi"].iter().find_map(|folder| {
            let entries = fs::read_dir(self.path(folder)).ok()?;
            let texts = entries.flatten().filter_map(|it| fs::read_to_string(it.path()).ok());
            texts.into_iter().find(|text| text.contains("nvidia.com/gpu"))
        })
    }
}

fn described_driver(description: &str) -> Option<&str> {
    let (_, rest) = description.split_once("libnvidia-ml.so.")?;
    let end = rest.find(|c: char| !c.is_ascii_digit() && c != '.')?;
    rest[..end].contains('.').then_some(&rest[..end])
}

fn as_root(command: &[&str]) -> Fix {
    let words = [&["sudo"], command].concat();
    let step = Step::Run(words.into_iter().map(str::to_owned).collect());
    Fix { steps: vec![step], stops_other_containers: false }
}
