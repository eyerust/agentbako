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
    guard::{Action, Decision, Member, Pressure, Process, Seen, Usage, decide, pressure},
    host::{Host, Wanted},
    lifecycle::{BoxState, Boxes},
    name::BoxName,
    notice::Event,
    podman::Podman,
    resources::Resources,
};

/// Between two looks, the kernel enforces the last memory limit. The shorter the time, the more
/// often the guard is first and can choose what to kill.
const INTERVAL: Duration = Duration::from_millis(200);

/// What the kernel can drop to make room.
const DROPPABLE: &[&str] = &["active_file", "inactive_file", "slab_reclaimable"];

/// A dying process can hang on a slow disk. Others must not be spared forever because of it.
const TIME_TO_DIE: Duration = Duration::from_secs(5);
/// More than the 30 seconds after which Podman kills a box that does not stop.
const TIME_TO_STOP: Duration = Duration::from_secs(45);
/// One that hangs must not keep the others from starting.
const TIME_TO_START: Duration = Duration::from_secs(60);

/// Agents need a moment to take their memory, so the next box waits for that.
const BETWEEN_STARTS: Duration = Duration::from_secs(5);

/// On its way out, but its memory may not be free yet.
enum Leaving {
    Process(u32),
    Member(PathBuf),
    Everything,
}

/// Of memory, for all boxes together.
#[derive(Clone, Copy)]
struct Share {
    used: ByteSize,
    left: ByteSize,
}

pub struct BoxGroup<'a> {
    boxes: &'a mut Boxes<Podman>,
    disk: Disk,
    group: PathBuf,
    leaving: Option<(Leaving, Instant)>,
    last_started: Option<(BoxName, Instant)>,
    looked_for_waiting: Option<Instant>,
    /// How many processes the kernel had killed in each running box at the last look.
    kernel_kills: BTreeMap<BoxName, u64>,
    /// How often boxes had reached the limit at the last look, and when that last happened.
    limit_hits: Option<u64>,
    last_hit: Option<Instant>,
    last_notification: Option<Instant>,
    /// Since when it has been the same.
    pressure: Option<(Pressure, Instant)>,
    /// Since the disk is full. What Podman cleans up after a box runs in the same group, so a second
    /// kill would only hit that.
    killed_for_disk: BTreeSet<PathBuf>,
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
            leaving: None,
            last_started: None,
            looked_for_waiting: None,
            kernel_kills: BTreeMap::new(),
            limit_hits: None,
            last_hit: None,
            last_notification: None,
            pressure: None,
            killed_for_disk: BTreeSet::new(),
        })
    }

    /// Settings are read anew each time, so changes apply at once.
    pub fn protect(mut self, places: &Places) -> ! {
        loop {
            let settings = places.last_valid_settings();
            match self.look(&settings) {
                Ok(seen) => {
                    let share = Share {
                        used: seen.boxes_memory,
                        left: seen.resources.left_for_boxes(seen.boxes_memory, &settings),
                    };
                    self.carry_out(decide(seen, &settings), share);
                }
                Err(error) => eprintln!("{error:#}"),
            }
            sleep(INTERVAL);
        }
    }

    fn is_anything_leaving(&mut self) -> anyhow::Result<bool> {
        let Some((leaving, since)) = &self.leaving else { return Ok(false) };
        let (is_gone, patience) = match leaving {
            Leaving::Process(id) => (memory_of(&status(*id)) == ByteSize::b(0), TIME_TO_DIE),
            Leaving::Member(folder) => (held(folder)? == ByteSize::b(0), TIME_TO_DIE),
            Leaving::Everything => (self.members()?.is_empty(), TIME_TO_STOP),
        };
        if is_gone || since.elapsed() > patience {
            self.leaving = None;
        }
        Ok(self.leaving.is_some())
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
            let memory = held(&folder)?;
            usage.push((folder, Usage { of, memory, processes: Vec::new() }));
        }
        if usage.is_empty() {
            return Ok(Vec::new());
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
        if *event == Event::DiskFull || !is_repeated {
            self.last_notification = Some(Instant::now());
            notify(format!("Box {name}"), event.for_owner());
        }
    }

    fn kill_all(&mut self) -> anyhow::Result<()> {
        for (member, folder) in self.members()? {
            if self.killed_for_disk.contains(&folder) {
                continue;
            }
            match write(&folder.join("cgroup.kill"), "1") {
                Ok(()) => {
                    self.killed_for_disk.insert(folder);
                    // Or systemd would start all of them again at the same time.
                    if let Member::Box(name) = &member
                        && let Err(error) = self.boxes.host.begin_stop(name)
                    {
                        eprintln!("{error:#}");
                    }
                    self.tell_member(&member, &Event::DiskFull);
                }
                Err(error) => eprintln!("{error:#}"),
            }
        }
        Ok(())
    }

    /// Does not wait for them, since memory and disk space need watching meanwhile.
    fn begin_stop_all(&mut self) -> anyhow::Result<()> {
        self.leaving = Some((Leaving::Everything, Instant::now()));
        for (member, folder) in self.members()? {
            let stopped = match &member {
                Member::Box(name) => self.boxes.host.begin_stop(name),
                Member::ImageBuild => write(&folder.join("cgroup.kill"), "1"),
            };
            // One that fails must not keep the others running.
            match stopped {
                Ok(()) => self.tell_member(&member, &Event::NoRoom),
                Err(error) => eprintln!("{error:#}"),
            }
        }
        Ok(())
    }

    /// Asks systemd each time, so nothing has to be remembered and boxes also come back after a
    /// restart of the guard or the machine. Empty while one is still starting.
    fn waiting(&mut self) -> anyhow::Result<Vec<BoxName>> {
        if self.looked_for_waiting.is_some_and(|it| it.elapsed() < BETWEEN_STARTS) {
            return Ok(Vec::new());
        }
        self.looked_for_waiting = Some(Instant::now());
        if let Some((name, since)) = &self.last_started
            && since.elapsed() < TIME_TO_START
            && self.boxes.host.is_starting(name)?
        {
            return Ok(Vec::new());
        }
        // Normally all of them run, and then systemd need not be asked at all.
        let running = self.members()?;
        let mut waiting = self.boxes.host.names()?;
        waiting.retain(|name| !running.iter().any(|(it, _)| *it == Member::Box(name.clone())));
        // One that cannot be read must not keep the others from starting.
        waiting.retain(|name| {
            self.is_waiting(name).unwrap_or_else(|error| {
                eprintln!("{name}: {error:#}");
                false
            })
        });
        // In turn, or one that always ends right away would keep the others from starting.
        if let Some((last, _)) = &self.last_started {
            waiting.sort_by_key(|name| name <= last);
        }
        Ok(waiting)
    }

    fn is_waiting(&self, name: &BoxName) -> anyhow::Result<bool> {
        let host = &self.boxes.host;
        Ok(host.wanted(name)? == Some(Wanted::Running)
            && BoxState::from(host.observe(name)?) == BoxState::Down
            && host.can_be_started(name)?)
    }

    /// Does not wait for the box. Another command may be about to stop or change it, so this needs
    /// the lock and has to look again. Without it, the next look tries again.
    fn begin_start(&mut self, name: &BoxName) -> anyhow::Result<()> {
        let Some(_lock) = self.boxes.host.try_lock()? else { return Ok(()) };
        if self.is_waiting(name)? {
            self.boxes.host.begin_start(name)?;
            println!("{name}: starts again");
            self.last_started = Some((name.clone(), Instant::now()));
        }
        Ok(())
    }

    fn lasted(&self) -> Duration {
        self.pressure.map(|(_, since)| since.elapsed()).unwrap_or_default()
    }

    fn look(&mut self, settings: &Settings) -> anyhow::Result<Seen> {
        let resources = Resources::now(self.boxes.host.boxes_folder())?;
        if let Err(error) = self.disk.watch(settings.min_disk_free) {
            eprintln!("{error:#}");
        }
        let kernel_killed = self.note_kernel_kills()?;
        let boxes_memory = held(&self.group)?;
        let pressure = pressure(resources, boxes_memory, settings);
        if self.pressure.map(|(before, _)| before) != pressure {
            self.pressure = pressure.map(|it| (it, Instant::now()));
        }
        if pressure != Some(Pressure::DiskFull) {
            self.killed_for_disk.clear();
        }
        Ok(Seen {
            resources,
            boxes_memory,
            lasted: self.lasted(),
            usage: if pressure.is_some() { self.usage()? } else { Vec::new() },
            waiting: match resources.shortage(settings) {
                None => self.waiting()?,
                Some(_) => Vec::new(),
            },
            is_freeing_memory: self.is_anything_leaving()? || kernel_killed,
        })
    }

    fn carry_out(&mut self, Decision { action, limit }: Decision, share: Share) {
        let done = match action {
            Some(Action::KillProcess(of, process)) => self.kill(of, process, share),
            Some(Action::KillBox(of)) => self.kill_member(of),
            Some(Action::StopAll) => self.begin_stop_all(),
            Some(Action::KillAll) => self.kill_all(),
            Some(Action::Start(name)) => self.begin_start(&name),
            None => Ok(()),
        };
        let limited = write(&self.group.join("memory.max"), &limit.as_u64().to_string());
        for error in [done, limited].into_iter().filter_map(Result::err) {
            eprintln!("{error:#}");
        }
    }

    fn kill(&mut self, of: Member, process: Process, share: Share) -> anyhow::Result<()> {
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
        self.leaving = Some((Leaving::Process(process.id), Instant::now()));
        let event = Event::Killed {
            process: process.name,
            memory: process.memory,
            by_all_boxes: share.used,
            left_for_boxes: share.left,
        };
        self.tell_member(&of, &event);
        Ok(())
    }

    /// systemd starts a box again after a few seconds. Without room it then waits for the guard.
    fn kill_member(&mut self, of: Member) -> anyhow::Result<()> {
        for (member, folder) in self.members()? {
            if member == of {
                write(&folder.join("cgroup.kill"), "1")?;
                self.leaving = Some((Leaving::Member(folder), Instant::now()));
            }
        }
        self.tell_member(&of, &Event::BoxKilled);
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

/// What a group and everything in it holds and the kernel cannot drop. Counted from the total, or a
/// box could hide memory in a kind that is missing here, and other programs would get the blame.
fn held(group: &Path) -> anyhow::Result<ByteSize> {
    let total = read(&group.join("memory.current"))?;
    Ok(held_of(&total, &read(&group.join("memory.stat"))?))
}

fn held_of(total: &str, kinds: &str) -> ByteSize {
    let droppable = DROPPABLE.iter().map(|key| value(kinds, key)).sum();
    ByteSize::b(total.trim().parse::<u64>().unwrap_or(0).saturating_sub(droppable))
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
    fn a_box_cannot_hide_memory_in_a_kind_that_nobody_thought_of() {
        let kinds = "anon 100\nsock 5000\nactive_file 30\ninactive_file 20\nslab_reclaimable 10\n";
        assert_eq!(held_of("6000\n", kinds), ByteSize::b(5940));
        assert_eq!(held_of("", ""), ByteSize::b(0));
    }

    #[test]
    fn shared_memory_counts_as_memory_of_a_process() {
        let status = "RssAnon:\t  1000 kB\nRssFile:\t 500 kB\nRssShmem:\t  7000 kB\n";
        assert_eq!(memory_of(status), ByteSize::kib(8000));
        assert_eq!(memory_of(""), ByteSize::b(0));
    }
}
