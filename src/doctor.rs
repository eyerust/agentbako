//! Checks the machine. Also runs at the start of every `create`.

use std::{
    env, fmt, fs,
    io::{Read, Write},
    net::{IpAddr, SocketAddr, TcpListener, TcpStream},
    path::{Path, PathBuf},
    process::Command,
    time::Duration,
};

use anyhow::{Context, ensure};

use crate::{
    config::Places,
    devices::{Device, Devices},
    host::Host,
    links::{Page, Ports},
    podman::{Podman, command_for_more_ids, property, run},
    proxy,
};

/// Box names contain no dots, so no box can take the name of one of these.
const UNITS: &[(&str, &str)] = &[
    ("agentbako.slice", include_str!("../host/agentbako.slice")),
    ("agentbako.guard.service", include_str!("../host/agentbako.guard.service")),
    ("agentbako.links.service", include_str!("../host/agentbako.links.service")),
    ("agentbako.update.service", include_str!("../host/agentbako.update.service")),
    ("agentbako.update.timer", include_str!("../host/agentbako.update.timer")),
];

const DELEGATION: &str = "mkdir -p /etc/systemd/system/user@.service.d && printf \
    '[Service]\\nDelegate=cpu cpuset io memory pids\\n' \
    > /etc/systemd/system/user@.service.d/agentbako.conf && systemctl daemon-reload";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    Good,
    Hint,
    Warning,
    /// Boxes work, but the services still run the program from before an update. Normal at that
    /// moment, so it looks like a warning. `create` asks for it all the same.
    Outdated,
    /// Boxes would not work, so `create` refuses.
    Blocks,
}

#[derive(Clone, Debug)]
pub struct Finding {
    pub verdict: Verdict,
    pub text: String,
    pub fix: Option<Fix>,
}

/// Shown in full before the owner agrees to it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Fix {
    pub steps: Vec<Step>,
    /// Asked about on its own.
    pub stops_other_containers: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Step {
    Run(Vec<String>),
    AddLine { file: PathBuf, line: String },
    Write { file: PathBuf, text: String },
}

/// Every check, in the order shown. A box that has user IDs already needs no others.
pub fn examine(places: &Places, needs_ids: bool) -> Vec<Finding> {
    let settings = places.settings();
    let host = Podman::open(places, settings.as_ref().cloned().unwrap_or_default());
    let mut findings = vec![podman(), cgroups(), user_services()];
    let mut services_are_due = false;
    // The remaining checks of boxes need these three.
    if findings.iter().all(|it| it.verdict == Verdict::Good) {
        match &host {
            Ok(host) => {
                if needs_ids {
                    findings.push(user_ids(host));
                }
                let services = guard(places);
                services_are_due = services.fix.is_some();
                findings.extend([services, resources(host)]);
            }
            Err(error) => findings.push(blocks(format!("{error:#}"))),
        }
    }
    findings.push(match settings {
        Ok(_) => good("Settings"),
        Err(error) => blocks(format!("Settings: {error:#}")),
    });
    findings.extend(links(places, services_are_due));
    findings.extend(host.iter().flat_map(devices));
    findings.push(selinux());
    let shell = env::var("SHELL").unwrap_or_default();
    let shell = Path::new(&shell).file_name().and_then(|name| name.to_str()).unwrap_or_default();
    findings.push(path(places, shell));
    findings.push(completion(places, shell));
    findings.push(start_at_boot());
    findings
}

/// What `create` shows: nothing on a machine that works.
pub fn that_block(mut findings: Vec<Finding>) -> Vec<Finding> {
    findings.retain(|it| matches!(it.verdict, Verdict::Blocks | Verdict::Outdated));
    findings
}

/// One for each question. Hints are never fixed, only shown.
pub fn questions(findings: Vec<Finding>) -> Vec<Fix> {
    let fixes = findings.into_iter().filter(|it| it.verdict != Verdict::Hint);
    let (alone, together): (Vec<Fix>, Vec<Fix>) =
        fixes.filter_map(|it| it.fix).partition(|fix| fix.stops_other_containers);
    let steps: Vec<_> = together.into_iter().flat_map(|fix| fix.steps).collect();
    let together = (!steps.is_empty()).then_some(Fix { steps, stops_other_containers: false });
    together.into_iter().chain(alone).collect()
}

pub fn apply(fix: &Fix) -> anyhow::Result<()> {
    for step in &fix.steps {
        match step {
            Step::Run(command) => {
                let status = Command::new(&command[0]).args(&command[1..]).status();
                let status = status.with_context(|| format!("could not run {}", command[0]))?;
                ensure!(status.success(), "failed: {step}");
            }
            Step::AddLine { file, line } => {
                let before = fs::read_to_string(file).unwrap_or_default();
                let gap = if before.is_empty() || before.ends_with('\n') { "" } else { "\n" };
                let mut open = fs::OpenOptions::new().create(true).append(true).open(file)?;
                open.write_all(format!("{gap}{line}\n").as_bytes())?;
            }
            Step::Write { file, text } => {
                fs::create_dir_all(file.parent().context("a file needs a folder")?)?;
                fs::write(file, text)?;
            }
        }
    }
    Ok(())
}

/// Installs, updates or restarts the services as needed.
pub fn guard(places: &Places) -> Finding {
    let program = places.program();
    let units = places.config.join("systemd/user");
    let mut steps = Vec::new();
    if !program.exists() {
        let Ok(own) = env::current_exe() else {
            return blocks(format!("{} is missing", program.display()));
        };
        let (own, program) = (own.display().to_string(), program.display().to_string());
        let unfinished = format!("{program}.new");
        steps.push(command(&["install", "-D", "--mode=755", &own, &unfinished]));
        steps.push(command(&["mv", &unfinished, &program]));
    }
    for (name, text) in UNITS {
        let file = units.join(name);
        if fs::read_to_string(&file).ok().as_deref() != Some(text) {
            steps.push(Step::Write { file, text: (*text).into() });
        }
    }
    let id = property("agentbako.guard.service", "MainPID").unwrap_or_default();
    let runs = fs::read_link(format!("/proc/{id}/exe"));
    let is_current = fs::canonicalize(&program).is_ok_and(|it| runs.is_ok_and(|runs| runs == it));
    let services =
        ["agentbako.guard.service", "agentbako.links.service", "agentbako.update.service"];
    let is_outdated = services.into_iter().any(runs_replaced_program);
    let has_timer =
        property("agentbako.update.timer", "ActiveState").unwrap_or_default() == "active";
    if steps.is_empty() && is_current && !is_outdated && has_timer {
        return good("Protection service");
    }
    let user = |arguments: &[&str]| command(&[&["systemctl", "--user"], arguments].concat());
    steps.push(user(&["daemon-reload"]));
    // One that began before an update would bring back the units and images of its own version.
    if runs_replaced_program("agentbako.update.service") {
        steps.push(user(&["stop", "agentbako.update.service"]));
    }
    steps.push(user(&["enable", "--quiet", "agentbako.links.service"]));
    steps.push(user(&["restart", "agentbako.links.service"]));
    steps.push(user(&["enable", "--quiet", "--now", "agentbako.update.timer"]));
    // The last one, because it is what the check above looks at. If this is cut off, the next
    // attempt does everything again.
    steps.push(user(&["enable", "--quiet", "agentbako.guard.service"]));
    steps.push(user(&["restart", "agentbako.guard.service"]));
    let fix = Fix { steps, stops_other_containers: false };
    let (verdict, text) = match why_it_ended(&id) {
        Some(reason) => {
            (Verdict::Blocks, format!("The protection service does not start: {reason}"))
        }
        None if id != "0" && is_outdated => (
            Verdict::Outdated,
            "A new version of agentbako is installed. Its services still run the old one".into(),
        ),
        None => (
            Verdict::Blocks,
            "The protection service is not running, or its setup is not complete".into(),
        ),
    };
    Finding { verdict, text, fix: Some(fix) }
}

/// The kernel marks the file of such a process as deleted.
fn runs_replaced_program(service: &str) -> bool {
    let group = property(service, "ControlGroup").unwrap_or_default();
    if group.is_empty() {
        return false;
    }
    let list = format!("/sys/fs/cgroup{group}/cgroup.procs");
    let processes = fs::read_to_string(list).unwrap_or_default();
    processes.lines().any(|id| {
        let program = fs::read_link(format!("/proc/{id}/exe")).unwrap_or_default();
        program.to_string_lossy().ends_with("/agentbako (deleted)")
    })
}

/// None if it runs, was never started or left no message.
fn why_it_ended(process: &str) -> Option<String> {
    let state = property("agentbako.guard.service", "ActiveState").ok()?;
    if process != "0" || state == "inactive" {
        return None;
    }
    let mut log = Command::new("journalctl");
    log.args(["--user", "--unit=agentbako.guard.service", "--identifier=agentbako"]);
    let lines = run(log.args(["--lines=1", "--output=cat", "--no-pager"])).ok()?;
    let reason = lines.trim().trim_start_matches("error: ").to_owned();
    (!reason.is_empty()).then_some(reason)
}

fn podman() -> Finding {
    let version = run(Command::new("podman").arg("--version")).unwrap_or_default();
    let version = version.trim().trim_start_matches("podman version ");
    let major = version.split('.').next().and_then(|number| number.parse::<u32>().ok());
    match major {
        Some(5..) => good(format!("Podman {version}")),
        Some(_) => blocks(format!("Podman {version} is too old, 5 is needed")),
        None => blocks("Podman is missing. Install it with your system's packages"),
    }
}

fn cgroups() -> Finding {
    let user = rustix::process::getuid().as_raw();
    let folder = format!("/sys/fs/cgroup/user.slice/user-{user}.slice/user@{user}.service");
    if !Path::new("/sys/fs/cgroup/cgroup.controllers").exists() {
        return blocks("cgroup v2 is missing");
    }
    let allowed = fs::read_to_string(folder + "/cgroup.controllers").unwrap_or_default();
    let missing: Vec<_> = ["cpu", "memory", "pids"]
        .into_iter()
        .filter(|name| !allowed.split_whitespace().any(|it| it == *name))
        .collect();
    if missing.is_empty() {
        return good("cgroups");
    }
    let text = format!(
        "cgroups: you may not limit {}. After the fix, restart the machine",
        missing.join(", ")
    );
    let steps = vec![command(&["sudo", "sh", "-c", DELEGATION])];
    let fix = Fix { steps, stops_other_containers: false };
    Finding { verdict: Verdict::Blocks, text, fix: Some(fix) }
}

fn user_services() -> Finding {
    match run(Command::new("systemctl").args(["--user", "show", "--property=Version"])) {
        Ok(_) => good("systemd user services"),
        Err(error) => blocks(format!("systemd user services: {error:#}")),
    }
}

fn user_ids(host: &Podman) -> Finding {
    match host.has_free_ids() {
        Ok(true) => good("User IDs for another box"),
        Ok(false) => {
            let steps = vec![
                Step::Run(command_for_more_ids()),
                command(&["podman", "system", "migrate"]),
                // It still has the old user IDs.
                command(&["systemctl", "--user", "try-restart", "agentbako.links.service"]),
            ];
            let fix = Fix { steps, stops_other_containers: true };
            let text = "No user IDs are left for another box".into();
            Finding { verdict: Verdict::Blocks, text, fix: Some(fix) }
        }
        Err(error) => blocks(format!("User IDs: {error:#}")),
    }
}

fn resources(host: &Podman) -> Finding {
    match host.shortage() {
        Ok(None) => good("Memory and disk space"),
        Ok(Some(shortage)) => blocks(format!("Not enough: {shortage}")),
        Err(error) => blocks(format!("Memory and disk space: {error:#}")),
    }
}

fn devices(host: &Podman) -> Vec<Finding> {
    let names = host.names().unwrap_or_default();
    let choices = names.iter().filter_map(|it| host.choices(it).ok()?);
    let wanted: Vec<_> = choices.flat_map(|it| it.devices()).collect();
    let now = Devices::now();
    Device::ALL.iter().flat_map(|it| now.of(*it).findings(*it, wanted.contains(it))).collect()
}

/// Never blocks, because boxes work without links. A firewall cannot be judged from here. None if
/// the service is about to be restarted anyway, so that nothing is reported and repaired twice.
fn links(places: &Places, services_are_due: bool) -> Option<Finding> {
    match address_of_links(places) {
        Ok(_) if services_are_due => None,
        Ok(addresses) => Some(service_for_links(places, &addresses)),
        Err(finding) => Some(finding),
    }
}

fn address_of_links(places: &Places) -> Result<Vec<IpAddr>, Finding> {
    let Some(host) = places.last_valid_settings().links.host else {
        let text =
            "Links are off. To open pages from boxes in your browser, run: agentbako config\n  \
             Set this machine's name in your private network, then restart your boxes:\n    \
             [links]\n    host = \"…\""
                .into();
        return Err(Finding { verdict: Verdict::Hint, text, fix: None });
    };
    let warning = |text| Finding { verdict: Verdict::Warning, text, fix: None };
    let addresses =
        proxy::addresses(&host).map_err(|error| warning(format!("Links: {error:#}")))?;
    for address in &addresses {
        if TcpListener::bind((*address, 0)).is_err() {
            let text = format!("Links: {host} leads to {address}, which is not this machine");
            return Err(warning(text));
        }
    }
    Ok(addresses)
}

fn service_for_links(places: &Places, addresses: &[IpAddr]) -> Finding {
    let warning = |text: String, fix| Finding { verdict: Verdict::Warning, text, fix };
    let state = |name| property("agentbako.links.service", name).unwrap_or_default();
    if state("ActiveState") != "active" || state("UnitFileState") != "enabled" {
        let user = |verb| command(&["systemctl", "--user", verb, "agentbako.links.service"]);
        let steps = vec![user("enable"), user("restart")];
        let fix = Fix { steps, stops_other_containers: false };
        return warning("The service for links is not running or not enabled".into(), Some(fix));
    }
    let boxes = Podman::open(places, places.last_valid_settings()).and_then(|it| it.all_links());
    for (name, links) in boxes.unwrap_or_default() {
        for port in Page::ALL.map(|page| links.ports.of(page)) {
            if !addresses.iter().all(|it| is_ours((*it, port).into())) {
                return warning(
                    format!(
                        "Links: agentbako does not answer at port {port} for {name}. Another \
                         program may use it"
                    ),
                    None,
                );
            }
        }
    }
    let host = places.last_valid_settings().links.host.map(|it| it.to_string());
    let host = host.unwrap_or_default();
    let addresses: Vec<_> = addresses.iter().map(ToString::to_string).collect();
    good(format!(
        "Links use {host} ({}), TCP ports {}-{}. If a link opens here but not on your other \
         devices, allow these ports in your firewall, only for your private network",
        addresses.join(", "),
        Ports::ALL.start,
        Ports::ALL.end - 1
    ))
}

/// Whether the service for links answers there. It says who it is even without a key.
fn is_ours(at: SocketAddr) -> bool {
    let ask = || -> std::io::Result<String> {
        let mut socket = TcpStream::connect_timeout(&at, Duration::from_secs(2))?;
        socket.set_read_timeout(Some(Duration::from_secs(2)))?;
        socket.write_all(b"HEAD / HTTP/1.1\r\nHost: doctor\r\nConnection: close\r\n\r\n")?;
        let mut answer = Vec::new();
        socket.take(4096).read_to_end(&mut answer)?;
        Ok(String::from_utf8_lossy(&answer).to_ascii_lowercase())
    };
    ask().is_ok_and(|it| it.contains(&format!("\r\nserver: {}\r\n", proxy::SERVER)))
}

fn selinux() -> Finding {
    if fs::read_to_string("/sys/fs/selinux/enforce").is_ok_and(|text| text.trim() == "1") {
        return good("SELinux");
    }
    let text = "SELinux is off. Only user IDs and namespaces separate your boxes".into();
    Finding { verdict: Verdict::Warning, text, fix: None }
}

fn path(places: &Places, shell: &str) -> Finding {
    let folder = places.home.join(".local/bin");
    let line = "export PATH=\"$HOME/.local/bin:$PATH\"";
    let file = startup_file(places, shell);
    let is_set = env::split_paths(&env::var_os("PATH").unwrap_or_default()).any(|it| it == folder);
    // It only takes effect in the next terminal.
    if is_set || file.as_ref().is_some_and(|file| has_line(file, line)) {
        return good("~/.local/bin is in PATH");
    }
    let text = "~/.local/bin is not in PATH. After the fix, open a new terminal".into();
    let step = |file| Step::AddLine { file, line: line.into() };
    let fix = file.map(|file| Fix { steps: vec![step(file)], stops_other_containers: false });
    Finding { verdict: Verdict::Warning, text, fix }
}

fn completion(places: &Places, shell: &str) -> Finding {
    let line = format!("source <(agentbako internal completion {shell})");
    let step = match shell {
        // Loaded when it is first needed.
        "bash" => Step::Write {
            file: places.data.join("bash-completion/completions/agentbako"),
            text: line + "\n",
        },
        "zsh" => Step::AddLine { file: places.home.join(".zshrc"), line },
        _ => {
            let text = "Tab completion is available for bash and zsh".into();
            return Finding { verdict: Verdict::Hint, text, fix: None };
        }
    };
    let is_done = match &step {
        Step::Write { file, text } => fs::read_to_string(file).is_ok_and(|it| it == *text),
        Step::AddLine { file, line } => has_line(file, line),
        Step::Run(_) => false,
    };
    if is_done {
        return good("Tab completion");
    }
    let text = format!("Tab completion is not set up for {shell}");
    let fix = Fix { steps: vec![step], stops_other_containers: false };
    Finding { verdict: Verdict::Warning, text, fix: Some(fix) }
}

/// Without lingering, systemd starts the owner's services at login and stops them at logout.
fn start_at_boot() -> Finding {
    let user = env::var("USER").unwrap_or_default();
    let linger = ["show-user", "--value", "--property=Linger", &user];
    if run(Command::new("loginctl").args(linger)).is_ok_and(|text| text.trim() == "yes") {
        return good("Boxes start at boot");
    }
    let text = "Boxes start when you log in. To start them at boot: loginctl enable-linger".into();
    Finding { verdict: Verdict::Hint, text, fix: None }
}

fn good(text: impl Into<String>) -> Finding {
    Finding { verdict: Verdict::Good, text: text.into(), fix: None }
}

fn blocks(text: impl Into<String>) -> Finding {
    Finding { verdict: Verdict::Blocks, text: text.into(), fix: None }
}

fn command(words: &[&str]) -> Step {
    Step::Run(words.iter().map(|&word| word.to_owned()).collect())
}

fn startup_file(places: &Places, shell: &str) -> Option<PathBuf> {
    match shell {
        "bash" | "zsh" => Some(places.home.join(format!(".{shell}rc"))),
        _ => None,
    }
}

fn has_line(file: &Path, line: &str) -> bool {
    fs::read_to_string(file).is_ok_and(|text| text.lines().any(|it| it.trim() == line))
}

impl fmt::Display for Step {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Run(command) => {
                let is_plain = |c: char| c.is_ascii_alphanumeric() || "-_=./:@".contains(c);
                let quote = |word: &String| match word.chars().all(is_plain) {
                    true => word.clone(),
                    false => format!("'{}'", word.replace('\'', r"'\''")),
                };
                f.write_str(&command.iter().map(quote).collect::<Vec<_>>().join(" "))
            }
            Self::AddLine { file, line } => write!(f, "add to {}\n    {line}", file.display()),
            Self::Write { file, .. } => {
                write!(f, "write {}", file.display())
            }
        }
    }
}
