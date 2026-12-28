//! The protection service: looks at the control group that holds all boxes, and acts on what
//! `guard` decides.

use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::OsStr,
    fs,
    io::ErrorKind,
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    str::FromStr,
    thread::{self, sleep},
    time::{Duration, Instant},
};

use anyhow::Context;
use bytesize::ByteSize;
use rustix::{
    io::Errno,
    process::{Pid, PidfdFlags, Signal, pidfd_open, pidfd_send_signal},
};

use crate::{
    config::{Places, Settings},
    disk::Disk,
    guard::{Decision, Kill, Member, Process, Seen, Usage, decide},
    host::{Host, Wanted},
    lifecycle::{Boxes, Error},
    name::BoxName,
    notice::Event,
    podman::Podman,
    resources::{Resources, Shortage},
};

/// Between two looks, the kernel enforces the last memory limit. The shorter the time, the more
/// often the guard is first and can choose what to kill.
const INTERVAL: Duration = Duration::from_millis(200);

/// What the kernel cannot drop to make room.
const HELD: &[&str] = &["anon", "shmem", "slab_unreclaimable", "kernel_stack", "pagetables"];

/// A dying process can hang on a slow disk. Others must not be spared forever because of it.
const PATIENCE: Duration = Duration::from_secs(5);

/// Killed, but its memory may not be free yet.
enum Victim {
    Process(u32),
    Member(PathBuf),
}

pub struct BoxGroup<'a> {
    boxes: &'a mut Boxes<Podman>,
    disk: Disk,
    group: PathBuf,
    victim: Option<(Victim, Instant)>,
    /// How many processes the kernel had killed in each running box at the last look.
    kernel_kills: BTreeMap<BoxName, u64>,
    /// How often boxes had reached the limit at the last look, and when that last happened.
    limit_hits: Option<u64>,
    last_hit: Option<Instant>,
    last_notification: Option<Instant>,
    /// Killed for lack of disk space, but not yet marked as stopped.
    unsettled: BTreeSet<BoxName>,
}

impl<'a> BoxGroup<'a> {
    /// Only for a process that the owner's systemd runs.
    pub fn open(boxes: &'a mut Boxes<Podman>) -> anyhow::Result<Self> {
        let list = fs::read("/proc/self/cgroup")?;
        let own = str::from_utf8(group_in(&list).context("this needs cgroup v2")?)?;
        let end = own.find("/user@").and_then(|at| Some(at + own[at..].find(".service")? + 8));
        let manager = &own[..end.context("not started by the owner's systemd")?];
        Ok(Self {
            disk: Disk::new(boxes.host.boxes_folder()),
            boxes,
            group: Path::new("/sys/fs/cgroup").join(manager).join("agentbako.slice"),
            victim: None,
            kernel_kills: BTreeMap::new(),
            limit_hits: None,
            last_hit: None,
            last_notification: None,
            unsettled: BTreeSet::new(),
        })
    }

    /// Settings are read anew each time, so changes apply at once.
    pub fn protect(mut self, places: &Places) -> ! {
        loop {
            let settings = places.last_valid_settings();
            match self.look(&settings) {
                Ok(seen) => self.carry_out(decide(seen, &settings)),
                Err(error) => eprintln!("{error:#}"),
            }
            sleep(INTERVAL);
        }
    }

    fn is_dying(&mut self) -> bool {
        self.victim.take_if(|(victim, since)| {
            let memory = match victim {
                Victim::Process(id) => memory_of(&status(*id)),
                Victim::Member(folder) => {
                    held(&read(&folder.join("memory.stat")).unwrap_or_default())
                }
            };
            since.elapsed() > PATIENCE || memory == ByteSize::b(0)
        });
        self.victim.is_some()
    }

    /// Tells every box in which the kernel killed something because of our limit. A box can have
    /// limits of its own inside, which are its own business.
    fn note_kernel_kills(&mut self) -> anyhow::Result<bool> {
        let events = read(&self.group.join("memory.events.local"))?;
        let hits = value(&events, "oom");
        if self.limit_hits.replace(hits).is_some_and(|before| hits > before) {
            self.last_hit = Some(Instant::now());
        }
        let mut counts = BTreeMap::new();
        for (member, folder) in self.members()? {
            if let Member::Box(name) = member {
                counts.insert(name, value(&read(&folder.join("memory.events"))?, "oom_kill"));
            }
        }
        let before = std::mem::replace(&mut self.kernel_kills, counts);
        // The kill can be counted a moment after the hit.
        if self.last_hit.is_none_or(|it| it.elapsed() > Duration::from_secs(1)) {
            return Ok(false);
        }
        let killed_more = |(name, count): (&BoxName, &u64)| {
            (count > before.get(name).unwrap_or(&0)).then(|| name.clone())
        };
        let hit: Vec<_> = self.kernel_kills.iter().filter_map(killed_more).collect();
        for name in &hit {
            self.tell(name, &Event::KilledByKernel);
        }
        Ok(!hit.is_empty())
    }

    /// The groups right below ours. Everything deeper belongs to the boxes, which may do with it
    /// what they like.
    fn members(&self) -> anyhow::Result<Vec<(Member, PathBuf)>> {
        let folders = match fs::read_dir(&self.group) {
            Err(error) if is_gone(&error) => return Ok(Vec::new()),
            entries => entries?.flatten().map(|it| it.path()).filter(|path| path.is_dir()),
        };
        Ok(folders.map(|path| (member(&path), path)).collect())
    }

    /// From the machine's own list of processes, which a box cannot make unreadable.
    fn usage(&self) -> anyhow::Result<Vec<Usage>> {
        let mut usage = Vec::new();
        for (of, folder) in self.members()? {
            let memory = held(&read(&folder.join("memory.stat"))?);
            usage.push((folder, Usage { of, memory, processes: Vec::new() }));
        }
        for entry in fs::read_dir("/proc")?.flatten() {
            let Some(id) = entry.file_name().to_str().and_then(|name| name.parse().ok()) else {
                continue;
            };
            let Some(group) = group_of(id) else { continue };
            let Some((folder, usage)) =
                usage.iter_mut().find(|(folder, _)| group.starts_with(folder))
            else {
                continue;
            };
            // Podman's own helpers sit next to the box. Without them the box would stop.
            if group == folder.join("runtime") {
                continue;
            }
            let status = status(id);
            let name = status.lines().find_map(|line| line.strip_prefix("Name:"));
            usage.processes.push(Process {
                id,
                name: name.unwrap_or_default().trim().to_owned(),
                memory: memory_of(&status),
                is_init: usage.of != Member::ImageBuild && is_first_in_box(&status),
            });
        }
        Ok(usage.into_iter().map(|(_, usage)| usage).collect())
    }

    fn tell(&mut self, name: &BoxName, event: &Event) {
        println!("{name}: {}", event.for_agents());
        if let Err(error) = self.boxes.host.add_notice(name, event) {
            eprintln!("could not leave a notice in {name}: {error:#}");
        }
        // Several in a row are one event to the owner.
        let is_repeated = self.last_notification.is_some_and(|it| it.elapsed().as_secs() < 60);
        if *event == Event::DiskLow || !is_repeated {
            self.last_notification = Some(Instant::now());
            notify(format!("Box {name}"), event.for_owner());
        }
    }

    fn kill_boxes(&mut self) -> anyhow::Result<()> {
        write(&self.group.join("cgroup.kill"), "1")?;
        for name in self.boxes.host.names()? {
            if self.boxes.host.wanted(&name)? == Some(Wanted::Running)
                && self.unsettled.insert(name.clone())
            {
                self.tell(&name, &Event::DiskLow);
                // Or systemd would start it again after a few seconds.
                self.boxes.host.begin_stop(&name)?;
            }
        }
        self.settle()
    }

    /// Keeps killed boxes from starting again. Tried until it works, even if there is space again:
    /// another command may hold the lock, or the disk may be too full to write that down.
    fn settle(&mut self) -> anyhow::Result<()> {
        if self.unsettled.is_empty() {
            return Ok(());
        }
        let Some(_lock) = self.boxes.host.try_lock()? else { return Ok(()) };
        self.unsettled.retain(|name| match self.boxes.stop(name) {
            Err(Error::Host(error)) => {
                eprintln!("could not stop {name}: {error:#}");
                true
            }
            // A refusal means that it is gone.
            _ => false,
        });
        Ok(())
    }

    fn look(&mut self, settings: &Settings) -> anyhow::Result<Seen> {
        let resources = Resources::now(self.boxes.host.boxes_folder())?;
        if let Err(error) = self.disk.watch(settings.min_disk_free) {
            eprintln!("{error:#}");
        }
        if let Err(error) = self.settle() {
            eprintln!("{error:#}");
        }
        let kernel_killed = self.note_kernel_kills()?;
        let is_short = matches!(resources.shortage(settings), Some(Shortage::Memory { .. }));
        Ok(Seen {
            resources,
            boxes_memory: held(&read(&self.group.join("memory.stat"))?),
            usage: if is_short { self.usage()? } else { Vec::new() },
            kill_pending: self.is_dying() || kernel_killed,
        })
    }

    fn carry_out(&mut self, Decision { kill, limit }: Decision) {
        let killed = match kill {
            Some(Kill::Process(of, process)) => self.kill(of, process),
            Some(Kill::Member(of)) => self.kill_member(of),
            Some(Kill::AllBoxes) => self.kill_boxes(),
            None => Ok(()),
        };
        let limited = write(&self.group.join("memory.max"), &limit.as_u64().to_string());
        for error in [killed, limited].into_iter().filter_map(Result::err) {
            eprintln!("{error:#}");
        }
    }

    fn kill(&mut self, of: Member, process: Process) -> anyhow::Result<()> {
        let id = Pid::from_raw(process.id.cast_signed()).context("not a process")?;
        let killed = pidfd_open(id, PidfdFlags::empty()).and_then(|it| {
            // Its number may belong to another program by now. From here on it cannot change.
            match group_of(process.id).is_some_and(|group| group.starts_with(&self.group)) {
                true => pidfd_send_signal(it, Signal::KILL),
                false => Err(Errno::SRCH),
            }
        });
        match killed {
            // It ended by itself.
            Err(Errno::SRCH) => return Ok(()),
            result => result.with_context(|| format!("could not kill {}", process.name))?,
        }
        self.victim = Some((Victim::Process(process.id), Instant::now()));
        let event = Event::Killed { process: process.name, memory: process.memory };
        self.tell_member(&of, &event);
        Ok(())
    }

    /// systemd starts a box again after a few seconds, if there is memory.
    fn kill_member(&mut self, of: Member) -> anyhow::Result<()> {
        for (member, folder) in self.members()? {
            if member == of {
                write(&folder.join("cgroup.kill"), "1")?;
                self.victim = Some((Victim::Member(folder), Instant::now()));
            }
        }
        self.tell_member(&of, &Event::BoxRestarted);
        Ok(())
    }

    fn tell_member(&mut self, of: &Member, event: &Event) {
        match of {
            Member::Box(name) => self.tell(name, event),
            Member::ImageBuild => println!("image build: {}", event.for_owner()),
        }
    }
}

fn member(group: &Path) -> Member {
    let name = group.file_name().and_then(|unit| {
        let name = unit.to_str()?.strip_prefix("agentbako-")?.strip_suffix(".service")?;
        BoxName::from_str(name).ok()
    });
    name.map_or(Member::ImageBuild, Member::Box)
}

/// None once the process is gone.
fn group_of(id: u32) -> Option<PathBuf> {
    let path = group_in(&fs::read(format!("/proc/{id}/cgroup")).ok()?)?.to_owned();
    Some(Path::new("/sys/fs/cgroup").join(OsStr::from_bytes(&path)))
}

/// The machine may also have hierarchies of cgroup v1, for example from VPN software. They get
/// lines of their own, usually before this one.
fn group_in(list: &[u8]) -> Option<&[u8]> {
    list.split(|byte| *byte == b'\n').find_map(|line| line.strip_prefix(b"0::/"))
}

fn held(memory: &str) -> ByteSize {
    ByteSize::b(HELD.iter().map(|key| value(memory, key)).sum())
}

/// Empty once the process is gone.
fn status(id: u32) -> String {
    fs::read(format!("/proc/{id}/status"))
        .map(|text| String::from_utf8_lossy(&text).into_owned())
        .unwrap_or_default()
}

/// What killing the process can free.
fn memory_of(status: &str) -> ByteSize {
    let count = |key: &str| {
        let line = status.lines().find_map(|line| line.strip_prefix(key));
        line.and_then(|line| line.trim().strip_suffix(" kB")?.parse::<u64>().ok()).unwrap_or(0)
    };
    ByteSize::kib(count("RssAnon:") + count("RssShmem:"))
}

/// Its numbers are the one on the machine and 1 in the box. A program that a box isolates further
/// has more of them.
fn is_first_in_box(status: &str) -> bool {
    let line = status.lines().find_map(|line| line.strip_prefix("NSpid:"));
    line.is_some_and(|line| matches!(line.split_whitespace().collect::<Vec<_>>()[..], [_, "1"]))
}

/// Groups come and go with their boxes, so a missing one is simply empty.
fn read(file: &Path) -> anyhow::Result<String> {
    match fs::read_to_string(file) {
        Err(error) if is_gone(&error) => Ok(String::new()),
        text => text.with_context(|| format!("could not read {}", file.display())),
    }
}

fn write(file: &Path, text: &str) -> anyhow::Result<()> {
    match fs::write(file, text) {
        Err(error) if is_gone(&error) => Ok(()),
        result => result.with_context(|| format!("could not write {}", file.display())),
    }
}

fn is_gone(error: &std::io::Error) -> bool {
    let gone = Errno::NODEV.raw_os_error();
    error.kind() == ErrorKind::NotFound || error.raw_os_error() == Some(gone)
}

fn value(report: &str, key: &str) -> u64 {
    let number = report.lines().find_map(|line| line.strip_prefix(key)?.strip_prefix(' '));
    number.and_then(|number| number.parse().ok()).unwrap_or(0)
}

/// Not everybody has a desktop, and one that hangs must not hold up the guard.
fn notify(title: String, text: String) {
    thread::spawn(move || {
        let _ = Command::new("notify-send")
            .args(["--app-name=agentbako", "--icon=dialog-warning", &title, &text])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hierarchies_of_cgroup_v1_do_not_hide_the_group() {
        let list = b"2:name=other:/x\n1:net_cls:/\n0::/user.slice/user@1000.service\n";
        assert_eq!(group_in(list), Some(&b"user.slice/user@1000.service"[..]));
        assert_eq!(group_in(b"0::/a\n"), Some(&b"a"[..]));
        assert_eq!(group_in(b"1:net_cls:/\n"), None);
    }

    #[test]
    fn only_the_first_process_of_a_box_is_spared() {
        assert!(is_first_in_box("Name:\tsystemd\nNSpid:\t956\t1\n"));
        assert!(!is_first_in_box("Name:\tclaude\nNSpid:\t990\t37\n"));
        assert!(!is_first_in_box("Name:\tin a sandbox\nNSpid:\t991\t38\t1\n"));
    }

    #[test]
    fn shared_memory_counts_as_memory_of_a_process() {
        let status = "RssAnon:\t  1000 kB\nRssFile:\t 500 kB\nRssShmem:\t  7000 kB\n";
        assert_eq!(memory_of(status), ByteSize::kib(8000));
        assert_eq!(memory_of(""), ByteSize::b(0));
    }
}
