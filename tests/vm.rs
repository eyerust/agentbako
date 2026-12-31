//! Real boxes in a disposable Fedora machine. Stand-ins replace the agents, which would need
//! logins.

mod machine;

use machine::{Machine, text};

const FILES: &str = "~/.local/share/agentbako/boxes";

/// VPN software adds such a hierarchy, which then comes first in the list of every process.
const OLD_GROUPS: &str = "sudo mkdir -p /run/net_cls
    sudo mount -t cgroup -o net_cls none /run/net_cls
    grep -q net_cls /proc/self/cgroup && systemctl --user restart agentbako.guard";

/// Replaces the agents in a running box until it stops. They count as logged in.
fn replace_agents(machine: &Machine, name: &str, then: &str) {
    machine.ok(&format!(
        r#"podman exec -i --user root agentbako-{name} sh -c '
            cat > /usr/local/bin/stand-in; chmod 755 /usr/local/bin/stand-in
            for agent in claude codex agy; do ln -sf stand-in /usr/local/bin/$agent; done' <<'EOF'
#!/bin/sh
case "$*" in *remote-control*) {then} ;; esac
EOF"#
    ));
}

fn inside(name: &str, script: &str) -> String {
    format!("podman exec --user agent --workdir /workspace agentbako-{name} sh -c '{script}'")
}

#[test]
#[ignore = "needs the VM"]
fn the_command_line_walks_through_a_whole_box_lifetime() {
    let machine = Machine::new();
    assert!(machine.ok("agentbako list").contains("No boxes yet"));
    assert!(machine.ok("create demo").contains("Created demo"));
    assert!(machine.fails("create demo").contains("already exists"));
    machine
        .typed("echo mine > project; sudo touch /opt/package; exit 0\\n", "agentbako enter demo");
    machine.ok(&inside("demo", "test -s ~/.bashrc && touch ~/login"));

    assert!(machine.ok("agentbako stop demo").contains("Stopped demo"));
    assert!(machine.ok("agentbako list").contains("○ stopped"));
    assert!(machine.fails("agentbako enter demo").contains("must run in a terminal"));
    let entered = machine
        .typed("y\\ncat project; ls ~/login /opt/package; exit 0\\n", "agentbako enter demo");
    assert!(entered.contains("Started demo") && entered.contains("mine"), "{entered}");
    assert!(entered.contains("cannot access '/opt/package'"), "{entered}");
    machine.ok(&inside("demo", "test -e ~/login"));

    machine.typed("n\\n", "agentbako remove demo");
    machine.ok(&inside("demo", "test -e ~/login"));
    machine.typed("y\\n", "agentbako remove demo");
    assert!(machine.ok("agentbako list").contains("removed just now"));
    machine.typed("y\\n", "create demo");
    machine.ok(&inside("demo", "grep mine project && ! test -e ~/login"));

    machine.typed("dmeo\\n", "agentbako remove demo --delete-workspace");
    machine.ok(&inside("demo", "grep mine project"));
    machine.typed("demo\\n", "agentbako remove demo --delete-workspace");
    assert!(machine.ok("agentbako list").contains("No boxes yet"));
    machine.fails(&format!("ls -d {FILES}/demo"));
}

#[test]
#[ignore = "needs the VM"]
fn a_running_box_returns_after_a_power_cut_and_a_stopped_one_does_not() {
    let mut machine = Machine::new();
    machine.ok("create on && create off && agentbako stop off");
    machine.ok(&inside("on", "echo mine > project && sync"));

    machine.cut_power();

    machine.wait_for("systemctl --user is-active agentbako-on");
    machine.ok(&inside("on", "grep mine project"));
    let list = machine.ok("agentbako list");
    assert!(list.contains("on    ● running") && list.contains("off   ○ stopped"), "{list}");
}

/// Setup never ends in one box and fails in the other, so both also show that neither keeps a box
/// from starting.
#[test]
#[ignore = "needs the VM"]
fn services_of_a_project_come_back_after_a_power_cut() {
    let mut machine = Machine::new();
    machine.ok("create demo && create slow");
    let add = |name: &str, file: &str, text: &str| {
        let folder = "/workspace/.agentbako/services";
        machine.ok(&format!(
            "podman exec -i --user agent agentbako-{name} \
                 sh -c 'mkdir -p {folder} && cat > {folder}/{file} && sync' <<'EOF'\n{text}\nEOF"
        ));
    };
    let once = "[Service]\nType=oneshot\nRemainAfterExit=yes\nUser=agent\nExecStart=";
    let server = |needs| {
        format!(
            "[Unit]\nRequires={needs}\nAfter={needs}\n[Service]\nUser=agent\nRestart=always
ExecStart=/usr/bin/sleep infinity"
        )
    };
    add("demo", "setup.service", &format!("{once}/bin/sh -c 'echo setup >> /workspace/log'"));
    add("demo", "failing.service", &format!("{once}/usr/bin/false"));
    add("demo", "broken.service", "garbage\n[Service");
    add("demo", "server.service", &server("setup.service"));
    add("demo", "stranded.service", &server("failing.service"));
    add(
        "demo",
        "job.service",
        "[Service]\nType=oneshot\nExecStart=/bin/sh -c 'echo job >> /workspace/log'",
    );
    add("demo", "job.timer", "[Timer]\nOnCalendar=2026-06-15\nPersistent=true");
    add("slow", "display-manager.service", &format!("{once}/usr/bin/sleep infinity"));
    add("slow", "setup.service", &format!("{once}/usr/bin/sleep infinity"));
    let state = |name: &str, unit: &str, state: &str| {
        format!(
            "podman exec --user root agentbako-{name} systemctl is-active {unit} | grep -x {state}"
        )
    };

    machine.cut_power();

    machine.wait_for(&state("demo", "server", "active"));
    machine.wait_for(&state("demo", "failing", "failed"));
    machine.ok(&state("demo", "stranded", "inactive"));
    machine.ok(&state("demo", "job.timer", "active"));
    machine.ok(&inside("demo", "test \"$(cat log)\" = setup"));
    // Not `activating`, which would end in a restart after 5 minutes
    machine.wait_for("systemctl --user is-active agentbako-slow");
    machine.wait_for(&state("slow", "setup", "activating"));
    machine.ok("systemctl --user is-active agentbako-slow");

    // The time for the job passes while the box is down.
    let stamp = "/home/agent/.config/agentbako/timers/stamp-job.timer";
    machine.ok(&format!(
        "podman exec --user root agentbako-demo touch --no-create -d 2026-01-01 {stamp}
         podman exec agentbako-demo test -e {stamp}"
    ));
    machine.ok("agentbako restart demo");
    machine.wait_for(&inside("demo", "grep job log"));
    machine.ok("agentbako restart demo");
    machine.wait_for(&state("demo", "server", "active"));
    // It has nothing left to do. Before that, it could still be about to run the job again.
    machine.wait_for(
        "podman exec --user root agentbako-demo systemctl show -P SubState job.timer | grep -x elapsed",
    );
    machine.ok(&inside("demo", "test $(grep -c job log) = 1"));
}

#[test]
#[ignore = "needs the VM"]
fn a_create_killed_halfway_is_undone_by_the_next_command() {
    let machine = Machine::new();
    machine.ok(&format!(
        "create cut >/dev/null 2>&1 & until [ -e {FILES}/cut/home ]; do sleep 0.02; done
         kill -9 $!"
    ));
    assert!(machine.ok("agentbako list").contains("creation interrupted"));

    machine.ok("create other");

    let list = machine.ok("agentbako list");
    assert!(!list.contains("cut") && list.contains("other"), "{list}");
    machine.fails(&format!("ls -d {FILES}/cut || systemctl --user cat agentbako-cut"));
}

#[test]
#[ignore = "needs the VM"]
fn ctrl_c_during_create_undoes_it_at_once() {
    let machine = Machine::new();
    let printed = machine.ok(&format!(
        "set -m; create cut > out 2>&1 &
         until [ -e {FILES}/cut/home ]; do sleep 0.02; done
         kill -INT -- -$!; wait $!; echo code $?; cat out"
    ));
    assert!(printed.contains("code 130") && printed.contains("Cancelled"), "{printed}");
    assert!(machine.ok("agentbako list").contains("No boxes yet"));
    machine.fails(&format!("ls -d {FILES}/cut"));
}

#[test]
#[ignore = "needs the VM"]
fn remote_control_comes_back_after_its_process_is_killed() {
    let machine = Machine::new();
    machine.ok("create demo");
    replace_agents(&machine, "demo", "exec sleep infinity");
    let login = machine.ok("agentbako login demo");
    assert!(login.contains("on for Claude Code, Codex, Antigravity"), "{login}");
    machine.ok(&inside("demo", "grep Hostname ~/.gemini/config/config.json | grep demo"));

    machine.ok("podman exec agentbako-demo pkill -9 sleep");

    machine.wait_for("test $(podman exec agentbako-demo pgrep -xc sleep) = 3");
    machine.wait_for("agentbako list | grep '● running'");
}

#[test]
#[ignore = "needs the VM"]
fn remote_control_that_keeps_dying_is_reported_by_list() {
    let machine = Machine::new();
    machine.ok("create demo");
    replace_agents(
        &machine,
        "demo",
        "case \"$0\" in *codex) sleep 1; echo no route; exit 1 ;; esac; exec sleep infinity",
    );
    let login = text(&machine.sh("agentbako login demo"));
    assert!(login.contains("Codex is down: no route"), "{login}");

    machine.wait_for("agentbako list | grep 'no remote control: Codex '");

    replace_agents(&machine, "demo", "exec sleep infinity");
    let login = machine.ok("agentbako login demo");
    assert!(login.contains("on for Claude Code, Codex, Antigravity"), "{login}");
}

#[test]
#[ignore = "needs the VM"]
fn a_box_cannot_exceed_its_limits() {
    let machine = Machine::new();
    machine.settings("min_disk_free = \"2GB\"\n[box]\nprocesses = 150");
    machine.ok("create demo");
    machine.sh(&inside("demo", "for i in $(seq 300); do sleep 600 & done"));
    let count = machine.ok("pgrep -xc sleep");
    assert!((50..150).contains(&count.trim().parse::<u32>().unwrap()), "{count}");
    machine.ok("agentbako stop demo && agentbako start demo");

    machine.ok("echo 'memmory = 1' > ~/.config/agentbako/config.toml");
    assert!(machine.fails("agentbako start demo").contains("memmory"));
    machine.ok("agentbako stop demo");
}

#[test]
#[ignore = "needs the VM"]
fn one_box_cannot_read_the_files_of_another() {
    let machine = Machine::new();
    machine.ok("create one && create two");
    machine.ok(&inside("two", "echo secret > project; chmod 644 project"));
    let setting = |name: &str, key: &str| {
        let unit = format!("~/.config/containers/systemd/agentbako-{name}.container");
        machine.ok(&format!("sed -n s/^{key}=//p {unit}")).trim().to_owned()
    };
    let read_as = |ids: &str, level: &str| {
        format!(
            "podman run --rm --uidmap {} --gidmap {} --security-opt label=level:{} \
             -v {FILES}/two/workspace:/other --user agent {} cat /other/project",
            setting(ids, "UIDMap"),
            setting(ids, "GIDMap"),
            setting(level, "SecurityLabelLevel"),
            setting("one", "Image"),
        )
    };
    machine.ok(&inside("two", "chmod 700 /workspace"));

    assert!(machine.ok(&read_as("two", "two")).contains("secret"));
    machine.fails(&read_as("two", "one"));
    machine.ok("sudo setenforce 0");
    machine.fails(&read_as("one", "two"));
}

#[test]
#[ignore = "needs the VM"]
fn a_full_disk_during_create_leaves_nothing_behind() {
    let machine = Machine::new();
    machine.settings("min_disk_free = \"0B\"");
    // It fills up only when the first look at the disk is over, which is when the image is needed.
    machine.ok(&format!(
        r#"truncate -s 4G small && mkfs.ext4 -q small && mkdir -p {FILES}
         sudo mount small {FILES} && sudo chown tester {FILES} && sudo rmdir {FILES}/lost+found
         cat > ~/.local/bin/podman <<'EOF'
#!/bin/sh
if [ "$1 $2" = "image exists" ] && ! [ -e {FILES}/filler ]; then
    fallocate -l $(($(df --output=avail -B1M {FILES} | tail -1) - 10))M {FILES}/filler
    for size in 64K 4K 1K; do dd if=/dev/zero bs=$size 2>/dev/null >> {FILES}/filler; sync; done
fi
exec /usr/bin/podman "$@"
EOF
         chmod 755 ~/.local/bin/podman"#
    ));
    let failure = machine.fails("create demo");
    assert!(failure.contains("No space left"), "{failure}");
    machine.ok(&format!("df --output=avail {FILES} | grep -x ' *0'"));
    assert!(machine.ok("agentbako list").contains("No boxes yet"));
}

#[test]
#[ignore = "needs the VM"]
fn a_workspace_given_to_another_user_still_holds_its_id_range() {
    let machine = Machine::new();
    machine.ok("create one");
    machine.ok("podman exec --user root agentbako-one chown root:root /workspace");
    machine.ok("agentbako stop one && agentbako start one");
    machine.typed("y\\n", "agentbako remove one");
    machine.ok("create two");
    machine.typed("y\\n", "create one");
    let ranges = "cat ~/.config/containers/systemd/agentbako-*.container | grep UIDMap | sort -u";
    assert_eq!(machine.ok(ranges).lines().count(), 2);
}

#[test]
#[ignore = "needs the VM"]
fn a_full_disk_does_not_prevent_a_stop() {
    let machine = Machine::new();
    machine.ok("create demo");
    machine.ok("units=~/.config/containers/systemd
         truncate -s 20M small && mkfs.ext4 -q small && cp -r $units saved
         sudo mount small $units && sudo chown tester $units && cp saved/* $units/
         for size in 64K 4K 1K; do
             dd if=/dev/zero bs=$size 2>/dev/null >> $units/filler; sync
         done");
    let printed = machine.fails("agentbako stop demo");
    assert!(printed.contains("No space left") && printed.contains("is stopped"), "{printed}");
    assert_eq!(machine.ok("podman ps --all --quiet"), "");
}

#[test]
#[ignore = "needs the VM"]
fn undoing_a_create_leaves_a_folder_from_a_backup_alone() {
    let machine = Machine::new();
    // Frozen after it marked the creation, so that a workspace can appear before it makes one.
    machine.ok(&format!(
        "create demo > out 2>&1 & until [ -e {FILES}/demo/creating ]; do sleep 0.01; done
         kill -STOP $!; test ! -e {FILES}/demo/workspace
         mkdir {FILES}/demo/workspace; echo mine > {FILES}/demo/workspace/project
         kill -CONT $!; ! wait $!"
    ));
    machine.ok(&format!("grep mine {FILES}/demo/workspace/project"));
    machine.ok(&format!("test ! -e {FILES}/demo/creating && test ! -e {FILES}/demo/home"));
}

#[test]
#[ignore = "needs the VM"]
fn a_box_that_lost_its_workspace_can_be_stopped_for_good() {
    let machine = Machine::new();
    machine.ok("create demo");
    machine.ok(&format!("mv {FILES}/demo/workspace {FILES}/demo/moved && agentbako stop demo"));
    assert!(machine.ok("agentbako list").contains("workspace missing"));
    machine.ok(&format!("mv {FILES}/demo/moved {FILES}/demo/workspace"));
    assert!(machine.ok("agentbako list").contains("○ stopped"));
    machine.ok("agentbako start demo");
}

/// Runs Python in the box and records how long the machine ever took to react meanwhile.
fn longest_pause_during(machine: &Machine, python: &str) -> f64 {
    let watch = "import time
longest, last, end = 0, time.time(), time.time() + 25
while last < end:
    time.sleep(0.02); now = time.time(); longest = max(longest, now - last); last = now
print(longest)";
    let box_command = inside("demo", &format!("exec python3 -c \"{python}\""));
    let printed = machine.ok(&format!(
        "python3 -c '{watch}' > pause & sleep 1; {box_command} > /dev/null 2>&1; echo $? > code
         wait; cat pause"
    ));
    assert_eq!(machine.ok("cat code").trim(), "137", "it was not killed");
    printed.trim().parse().unwrap()
}

#[test]
#[ignore = "needs the VM"]
fn a_program_that_eats_memory_is_killed_while_box_and_machine_go_on() {
    let machine = Machine::new();
    machine.ok(OLD_GROUPS);
    machine.ok("create demo");
    machine.ok(&inside("demo", "test $(stat -fc %T /tmp) != tmpfs"));

    // A bystander that uses some memory too.
    let bystander = "import time\nkept = bytearray(2 * 10**8)\ntime.sleep(9999)";
    let bystander = inside("demo", &format!("exec python3 -c \"{bystander}\""));
    machine.ok(&format!("{bystander} > /dev/null 2>&1 & sleep 2; pgrep -f 'time.sleep.9999'"));

    let slow =
        "import time\nkept = []\nwhile True: kept.append(bytearray(10**7)); time.sleep(0.05)";
    let pause = longest_pause_during(&machine, slow);
    assert!(pause < 1.0, "the machine froze for {pause} s");
    let notices = machine.ok(&inside("demo", "cat /run/agentbako/notices"));
    assert!(notices.contains("Out of memory: killed python3"), "{notices}");
    let list = machine.ok("agentbako list");
    assert!(list.contains("● running") && list.contains("killed python3"), "{list}");

    let pause = longest_pause_during(&machine, "b = [bytearray(10**8) for _ in range(999)]");
    assert!(pause < 1.0, "the machine froze for {pause} s");
    machine.wait_for("agentbako list | grep '● running'");
    machine.ok(&inside("demo", "pgrep -f time.sleep.9999"));
    machine.fails(&inside("demo", "echo x >> /run/agentbako/notices"));
}

/// Such as a backup at night. It takes all but a few percent of the memory until the file is gone.
const OTHER_PROGRAM: &str = "cat > other.py <<'EOF'
import os, re, time
def memory(key): return int(re.search(key + r':\\s+(\\d+)', open('/proc/meminfo').read())[1]) * 1024
kept = []
open('running', 'w')
while os.path.exists('running'):
    if memory('MemAvailable') > memory('MemTotal') * 0.08: kept.append(os.urandom(5 * 10**6))
    else: time.sleep(0.1)
EOF
rm -f running; systemd-run --user --quiet --collect --unit=other --working-directory=$HOME python3 other.py
timeout 30 sh -c 'until [ -e running ]; do sleep 0.1; done'";

#[test]
#[ignore = "needs the VM"]
fn boxes_make_way_for_other_programs_and_come_back_by_themselves() {
    let machine = Machine::new();
    machine.ok("create demo && create other && create unwanted && agentbako stop unwanted");
    // Stands for an image build.
    machine.ok("systemd-run --user --quiet --scope --collect --slice=agentbako.slice \
         --unit=agentbako.build.scope sleep 9999 > /dev/null 2>&1 &");
    machine.wait_for("systemctl --user is-active agentbako.build.scope");
    let is_waiting = |name| format!("agentbako list | grep '^{name} .*○ waiting for memory'");

    machine.ok(OTHER_PROGRAM);
    machine.wait_for(&format!("{} && {}", is_waiting("demo"), is_waiting("other")));
    machine.wait_for("test -z \"$(podman ps --quiet)\"");
    machine.fails("systemctl --user is-active agentbako.build.scope");
    let notices = machine.ok(&format!("cat {FILES}/demo/notices"));
    assert_eq!(notices.lines().count(), 1, "{notices}");
    assert!(notices.contains("Other programs needed the memory"), "{notices}");
    assert!(machine.fails("agentbako start demo").contains("a box needs"));

    // What the owner says while boxes wait counts, and nothing depends on what the guard remembers.
    machine.ok("agentbako stop other && systemctl --user restart agentbako.guard && sleep 12");
    assert_eq!(machine.ok("podman ps --quiet"), "");
    machine.ok("rm running");
    machine.wait_for("agentbako list | grep '^demo .*● running'");
    machine.ok("sleep 12");
    assert_eq!(machine.ok("agentbako list | grep -c '○ stopped'").trim(), "2");
    machine.ok(&inside("demo", "grep Other /run/agentbako/notices"));
}

/// The guard starts one at a time, and always in the same order it would never get past this one.
#[test]
#[ignore = "needs the VM"]
fn a_box_that_always_ends_right_away_does_not_keep_others_from_starting() {
    let machine = Machine::new();
    machine.ok("create a && create b");
    machine.ok(
        "podman exec --user root agentbako-a sh -c 'mkdir -p /home/agent/.config/agentbako/remote \
             /home/agent/.local/bin; touch /home/agent/.config/agentbako/remote/codex; \
             printf \"#!/bin/sh\\nsudo poweroff\\n\" > /home/agent/.local/bin/codex; \
             chmod -R 755 /home/agent/.local /home/agent/.config; chown -R agent /home/agent/.local /home/agent/.config'",
    );
    machine.settings("min_disk_free = \"1 TB\"");
    machine.wait_for("test $(agentbako list | grep -c '○ waiting for disk space') = 2");
    machine.wait_for("test -z \"$(podman ps --quiet)\"");
    machine.settings("min_disk_free = \"2GB\"");
    machine.wait_for("agentbako list | grep '^b .*● running'");
    let log = "journalctl --user --unit=agentbako.guard --output=cat";
    machine.wait_for(&format!("test $({log} | grep -c 'a: starts again') -ge 2"));
}

/// systemd counts it as failed, because Podman has to kill it after 30 seconds.
#[test]
#[ignore = "needs the VM"]
fn a_box_that_does_not_stop_in_time_comes_back_too() {
    let machine = Machine::new();
    machine.ok("create demo");
    machine.ok("podman exec --user root agentbako-demo sh -c 'printf \"[Service]\\nExecStart=/bin/sleep 9999\\nExecStop=/bin/sleep 9999\\nTimeoutStopSec=9999\\n\" \
             > /run/systemd/system/stubborn.service; systemctl start stubborn'");
    machine.ok(OTHER_PROGRAM);
    machine.wait_for("agentbako list | grep '○ waiting for memory'");
    machine.wait_for("test -z \"$(podman ps --quiet)\"");
    machine.ok("rm running");
    machine.wait_for("agentbako list | grep '● running'");
}

#[test]
#[ignore = "needs the VM"]
fn boxes_stop_before_the_disk_is_full_and_come_back_once_there_is_space() {
    let mut machine = Machine::new();
    machine.ok("create demo && create other");
    let free = machine.ok("df --output=avail -B1G ~ | tail -1").trim().parse::<u32>().unwrap();
    machine.settings(&format!("min_disk_free = \"{} GiB\"", free - 6));
    let fill = "dd if=/dev/urandom of=big bs=1M count=20000";
    assert!(!machine.sh(&inside("demo", fill)).status.success());

    let both_wait = "test $(agentbako list | grep -c '○ waiting for disk space') = 2";
    let both_run = "test $(agentbako list | grep -c '● running') = 2";
    machine.wait_for(both_wait);
    machine.wait_for("test -z \"$(podman ps --quiet)\"");
    machine.ok("sync");
    let left = machine.ok("df --output=avail -B1G ~ | tail -1").trim().parse::<u32>().unwrap();
    assert!(left + 2 >= free - 6, "the box went on until {left} of {free} GB were left");
    assert!(machine.fails("agentbako start demo").contains("disk space is free"));
    assert!(machine.ok("agentbako list").contains("disk was nearly full"));
    assert_eq!(machine.ok(&format!("grep -c nearly {FILES}/demo/notices")).trim(), "1");

    machine.ok(&format!("podman unshare rm {FILES}/demo/workspace/big && sync"));
    machine.wait_for(both_run);
    machine.ok(&inside("demo", "grep nearly /run/agentbako/notices"));

    machine.settings("min_disk_free = \"1 TB\"");
    machine.wait_for(both_wait);
    machine.ok("sync");
    machine.cut_power();
    machine.wait_for("systemctl --user is-active agentbako.guard");
    machine.ok("sleep 12");
    assert_eq!(machine.ok("podman ps --quiet"), "");
    machine.ok(both_wait);
    machine.settings("min_disk_free = \"2GB\"");
    machine.wait_for(both_run);
}

#[test]
#[ignore = "needs the VM"]
fn a_newer_image_waits_for_the_next_start_and_a_reboot_is_one() {
    let mut machine = Machine::new();
    machine.ok("create demo");
    assert!(!machine.ok("agentbako list").contains("update waiting"));
    machine
        .ok("printf 'FROM localhost/agentbako-base:newest\\nRUN touch /newer\\n' > Containerfile
         podman build --quiet --tag localhost/agentbako-base:newest . && sync");
    assert!(machine.ok("agentbako list").contains("running, update waiting"));

    machine.cut_power();

    machine.wait_for("agentbako list | grep '● running'");
    assert!(!machine.ok("agentbako list").contains("update waiting"));
    machine.ok(&inside("demo", "test -e /newer"));
}

/// Downloads everything again, so this is the slowest test.
#[test]
#[ignore = "needs the VM"]
fn an_update_builds_a_new_image_and_restarts_boxes_if_asked() {
    let machine = Machine::new();
    machine.ok("create demo");
    machine.ok(&inside("demo", "echo mine > project"));
    let old = machine.ok("podman image inspect --format '{{.Id}}' localhost/agentbako-base:newest");

    let copies = "podman unshare grep -o '\"uidmap\"' \
                  ~/.local/share/containers/storage/overlay-layers/layers.json | wc -l";
    let before = machine.ok(copies);

    // It first offers to replace this build with the newest release.
    let printed = machine.typed("n\\ny\\n", "agentbako update");

    assert!(printed.contains("Claude Code: ") && printed.contains("Restarted demo"), "{printed}");
    assert!(!machine.ok("agentbako list").contains("update waiting"));
    machine.ok(&inside("demo", "grep mine project"));
    machine.fails(&format!("podman image exists {old}"));
    assert_eq!(machine.ok(copies), before, "copies of the old image stayed");

    let started = "podman inspect --format '{{.State.StartedAt}}' agentbako-demo";
    let before = machine.ok(started);
    machine.ok("systemctl --user start agentbako.update.service");
    assert!(machine.ok("agentbako list").contains("update waiting"));
    assert_eq!(machine.ok(started), before, "the weekly build restarted a box");
}

#[test]
#[ignore = "needs the VM"]
fn doctor_sets_up_a_machine_and_then_has_nothing_left_to_do() {
    let machine = Machine::new();
    machine.ok(OLD_GROUPS);
    machine.ok("systemctl --user disable --now agentbako.guard.service agentbako.update.timer
         rm ~/.config/systemd/user/agentbako* ~/.local/share/bash-completion/completions/agentbako
         systemctl --user daemon-reload");
    assert!(machine.fails("create demo").contains("must run in a terminal"));
    machine.typed("n\\n", "agentbako doctor || true");
    machine.fails("systemctl --user is-active agentbako.guard");

    let printed = machine.typed("y\\n", "create demo");
    assert!(printed.contains("agentbako.guard.service") && printed.contains("Created demo"));
    machine.typed("y\\n", "SHELL=/bin/zsh PATH=/usr/bin ~/.local/bin/agentbako doctor");
    let again = machine.ok("SHELL=/bin/zsh PATH=/usr/bin ~/.local/bin/agentbako doctor");
    assert!(!again.contains("✗") && !again.contains("!"), "{again}");
    assert_eq!(machine.ok("grep -c . ~/.zshrc").trim(), "2");
    // A service that ends at once is not reported as fixed.
    machine.ok("mkdir -p ~/.config/systemd/user/agentbako.guard.service.d
         printf '[Service]\\nExecStart=\\nExecStart=%%h/.local/bin/agentbako nonsense\\n' \\
             > ~/.config/systemd/user/agentbako.guard.service.d/broken.conf
         systemctl --user daemon-reload; systemctl --user restart agentbako.guard; sleep 1");
    let broken = machine.ok("printf 'y\\n' | script -qec 'agentbako doctor' /dev/null || true");
    assert_eq!(broken.matches("does not start: ").count(), 2, "{broken}");
    assert!(!broken.contains("Boxes can work"), "{broken}");
    machine.ok("rm ~/.config/systemd/user/agentbako.guard.service.d/broken.conf
         systemctl --user daemon-reload; systemctl --user restart agentbako.guard");
    machine.ok("bash -c 'source <(agentbako internal completion bash)'");
    for file in ["/etc/claude-code/CLAUDE.md", "~/.codex/AGENTS.md", "~/.gemini/AGENTS.md"] {
        machine.ok(&inside("demo", &format!("grep notices {file}")));
    }
}

#[test]
#[ignore = "needs the VM"]
fn a_fork_bomb_only_blocks_its_own_box_which_can_still_be_stopped() {
    let machine = Machine::new();
    machine.ok("create demo && create other");
    let bomb = "bash -c \"bomb() { bomb | bomb & }; bomb; sleep 9999\"";
    machine.ok(&format!("{} > /dev/null 2>&1 & sleep 1", inside("demo", bomb)));

    machine.wait_for("agentbako list | grep 'demo .*too many processes'");
    assert!(machine.ok("agentbako list").contains("other  ● running"));
    machine.ok("create third && agentbako stop demo");
    // Its processes are gone with it.
    machine.ok("test -z \"$(find /sys/fs/cgroup/user.slice -name agentbako-demo.service)\"");
    machine.ok("agentbako start demo");
    machine.wait_for("agentbako list | grep 'demo   ● running'");
}

/// Everything agentbako could leave on the machine, in Podman's storage too.
fn traces(machine: &Machine) -> String {
    machine.ok(&format!(
        "echo images; podman images --all --quiet --no-trunc | sort
         echo containers; podman ps --all --external --format '{{{{.Names}}}}' | sort
         echo volumes; podman volume ls --quiet
         echo storage; podman unshare ls ~/.local/share/containers/storage/overlay | grep -vx l
         echo files; ls -A {FILES} ~/.local/share/agentbako ~/.config/containers/systemd
         echo services; systemctl --user list-units --all --plain --no-legend 'agentbako-*' 'agentbako.*.scope'"
    ))
}

fn assert_same(before: &str, after: &str) {
    let missing_in = |text: &str, other: &str| {
        let lines = text.lines().filter(|line| !other.lines().any(|it| it == *line));
        lines.map(str::to_owned).collect::<Vec<_>>()
    };
    let (new, gone) = (missing_in(after, before), missing_in(before, after));
    assert!(new.is_empty() && gone.is_empty(), "new: {new:#?}\ngone: {gone:#?}");
}

#[test]
#[ignore = "needs the VM"]
fn a_removed_box_leaves_nothing_on_the_machine() {
    let machine = Machine::new();
    let both = "create demo && create other";
    // Podman keeps one copy of the image per range of user IDs, for the next box that gets it.
    machine.ok(both);
    machine.typed("demo\\n", "agentbako remove demo --delete-workspace");
    machine.typed("other\\n", "agentbako remove other --delete-workspace");
    let before = traces(&machine);

    machine.ok(both);
    machine.typed("other\\n", "agentbako remove other --delete-workspace");
    machine.ok(&inside("demo", "head -c 9M /dev/urandom > /tmp/file; sudo touch /opt/package"));
    machine.ok("agentbako stop demo && agentbako start demo");
    machine.ok("podman kill --signal KILL agentbako-demo");
    machine.wait_for("agentbako list | grep '● running'");
    machine.typed("demo\\n", "agentbako remove demo --delete-workspace");
    assert_same(&before, &traces(&machine));

    machine.ok(&format!(
        "create cut >/dev/null 2>&1 & until [ -e {FILES}/cut/home ]; do sleep 0.02; done
         kill -9 $!; sleep 1; create demo"
    ));
    machine.typed("demo\\n", "agentbako remove demo --delete-workspace");
    assert_same(&before, &traces(&machine));
}

/// SELinux is on, and the boxes hold what they had at their last start.
#[test]
#[ignore = "needs the VM"]
fn one_box_reads_the_conversations_of_others_and_only_those() {
    let machine = Machine::new();
    // Podman keeps one copy of the image per range of user IDs, so lab was there before.
    machine.ok("create app && create collect-app && create lab && agentbako stop app");
    machine.typed("lab\\n", "agentbako remove lab --delete-workspace");
    let before = traces(&machine);
    machine.ok("agentbako start app && create lab");
    let file = |name: &str| format!("/home/agent/.claude/projects/-workspace/{name}.jsonl");
    let folder = "/run/agentbako/feedback";
    let copy = format!("{folder}/conversations/app/claude/-workspace");
    machine.ok(&inside("app", "mkdir -p ~/.claude/projects/-workspace; umask 077"));
    let key = "0123456789abcdef0123456789abcdef";
    write_in_box(&machine, "app", &file("one"), &format!("first ?key={key}"));
    write_in_box(&machine, "app", "/home/agent/.claude/.credentials.json", "login");
    machine.ok(&inside("app", "ln -s /etc/passwd ~/.claude/projects/-workspace/link.jsonl"));

    assert!(machine.ok("agentbako collect").contains("No box learns"));
    machine.settings("min_disk_free = \"1GB\"\n[feedback]\nto = \"lab\"\nfrom = [\"app\"]");
    assert!(machine.ok("umask 077; agentbako collect").contains("agentbako restart lab"));
    machine.fails(&inside("lab", &format!("ls {folder}")));
    machine.ok("umask 077; agentbako restart lab");
    assert!(machine.ok(&inside("lab", &format!("ls -A {copy}"))).trim() == "one.jsonl");
    let text = machine.ok(&inside("lab", &format!("cat {copy}/one.jsonl")));
    assert!(text.contains("first") && !text.contains(key), "{text}");
    machine.ok(&inside("lab", "grep -q evidence /etc/agentbako/AGENTS.md"));

    // The box that receives goes on running, and the one that shares is stopped.
    write_in_box(&machine, "app", &file("two"), "second");
    machine.ok("agentbako stop app");
    let printed = machine.ok("umask 077; agentbako collect");
    assert!(printed.contains("Claude Code 2") && !printed.contains("restart"), "{printed}");
    assert!(machine.ok(&inside("lab", &format!("cat {copy}/two.jsonl"))).contains("second"));
    machine.ok(&inside("collect-app", "true"));

    machine.fails(&inside("lab", &format!("touch {folder}/x || sudo touch {folder}/x")));
    machine.fails(&inside("lab", &format!("sudo rm {copy}/one.jsonl")));
    machine.fails(&inside("collect-app", &format!("ls {folder}")));

    machine.ok("getenforce | grep Enforcing");
    machine.settings("min_disk_free = \"1GB\"");
    machine.ok("agentbako collect");
    machine.fails(&inside("lab", &format!("ls {copy}")));
    machine.typed("lab\\n", "agentbako remove lab --delete-workspace");
    assert_same(&before, &traces(&machine));
}

#[test]
#[ignore = "needs the VM"]
fn a_collect_that_was_cancelled_or_killed_leaves_the_old_copy_and_nothing_else() {
    let machine = Machine::new();
    machine.settings("min_disk_free = \"1GB\"\n[feedback]\nto = \"lab\"\nfrom = [\"app\"]");
    machine.ok("create app && create lab");
    let sessions = "~/.codex/sessions";
    machine.ok(&inside("app", &format!("mkdir -p {sessions}; echo old > {sessions}/old.jsonl")));
    machine.ok("agentbako collect");
    let fill = "for i in $(seq 400); do head -c 1M /dev/zero | tr \"\\0\" a > $i.jsonl; done";
    machine.ok(&inside("app", &format!("cd {sessions}; rm old.jsonl; {fill}")));

    let folder = format!("{FILES}/lab/feedback");
    let stopped_by = |signal: &str| {
        machine.ok(&format!(
            "set -m; agentbako collect > out 2>&1 &
             until [ -e {folder}/making/app/codex ]; do sleep 0.02; done
             kill -{signal} -- -$!; wait $!; echo code $?; cat out"
        ))
    };
    let printed = stopped_by("INT");
    assert!(printed.contains("code 130") && printed.contains("Cancelled"), "{printed}");
    assert_eq!(machine.ok(&format!("ls {folder}")).trim(), "conversations");
    stopped_by("KILL");
    assert_eq!(machine.ok(&format!("ls {folder}/conversations/app/codex")).trim(), "old.jsonl");
    machine.wait_for("test $(podman ps --all --quiet | wc -l) = 2");

    machine.ok("agentbako collect");
    assert_eq!(machine.ok(&format!("ls {folder}")).trim(), "conversations");
    assert_eq!(machine.ok(&format!("ls {folder}/conversations/app/codex | wc -l")).trim(), "400");
}

#[test]
#[ignore = "needs the VM"]
fn a_build_that_was_cancelled_or_killed_leaves_nothing_on_the_machine() {
    let machine = Machine::new();
    let before = traces(&machine);
    let start = "set -m; agentbako update > out 2>&1 & sleep 40";

    let cancelled = machine.ok(&format!("{start}; kill -INT -- -$!; wait $!; echo $?; cat out"));
    assert!(cancelled.contains("Cancelled"), "{cancelled}");
    assert_same(&before, &traces(&machine));

    // Podman can end before it has killed the container of the current step, which then goes on.
    let left_alone = machine.ok(
        "agentbako update > out 2>&1 & timeout 90 sh -c 'until pkill -STOP -x apt-get; do sleep 0.1; done' || exit 1
         systemctl --user kill --signal=KILL agentbako.build.scope
         systemctl --user is-active agentbako.slice.scope; wait $! || true",
    );
    assert_eq!(left_alone.trim(), "active");
    assert_same(&before, &traces(&machine));

    // Also while it still downloads, in every phase of that.
    for wait in ["1", "2", "3", "4", "6"] {
        machine.ok(&format!(
            "set -m; agentbako update > out 2>&1 & sleep {wait}; kill -INT -- -$!; wait $! || true"
        ));
        assert_same(&before, &traces(&machine));
    }

    let group = "/sys/fs/cgroup/user.slice/user-1000.slice/user@1000.service/agentbako.slice";
    let killed = machine.ok(&format!("{start}; echo 1 > {group}/cgroup.kill; wait $!; cat out"));
    assert!(killed.contains("memory or disk space ran out"), "{killed}");
    assert_same(&before, &traces(&machine));

    // Even if agentbako itself had no chance to clean up. The weekly service does it then.
    machine.settings("min_disk_free = \"2GB\"\nauto_update = false");
    for start in [start, "set -m; agentbako update > out 2>&1 & sleep 3"] {
        machine.ok(&format!("{start}; kill -9 -- -$!; echo 1 > {group}/cgroup.kill; sleep 1"));
        machine.ok("agentbako internal update");
        assert_same(&before, &traces(&machine));
    }
}

/// As root in one box. Another box has to come through all of it.
#[test]
#[ignore = "needs the VM"]
fn a_hostile_box_can_neither_blind_the_guard_nor_harm_another_box() {
    let machine = Machine::new();
    machine.ok("create evil && create innocent");
    let bystander = "import time\nkept = bytearray(2 * 10**8)\ntime.sleep(9999)";
    let bystander = inside("innocent", &format!("exec python3 -c \"{bystander}\""));
    machine.ok(&format!("{bystander} > /dev/null 2>&1 & sleep 2"));
    let is_unharmed = inside("innocent", "pgrep -f time.sleep.9999");
    let evil = |script: &str| format!("podman exec --user root agentbako-evil sh -c '{script}'");

    // Groups that the guard cannot read, a name that it skips elsewhere, and memory in a file.
    machine.ok(&evil(
        "cd /sys/fs/cgroup; mkdir locked runtime; chmod 700 locked; chmod 000 locked/cgroup.procs",
    ));
    let hog = "import time\nk=[]\nwhile 1: k.append(bytearray(10**7)); time.sleep(0.05)";
    let hidden =
        format!("echo \\$\\$ > /sys/fs/cgroup/runtime/cgroup.procs; exec python3 -c \"{hog}\"");
    machine.sh(&evil(&hidden.replace("\\$", "$")));
    machine.ok(&is_unharmed);
    machine.wait_for("agentbako list | grep 'evil .*● running'");
    assert!(machine.ok("cat ~/.local/share/agentbako/boxes/evil/notices").contains("python3"));

    let file = "import os, time\nfile = os.memfd_create(str())\nwhile 1: os.write(file, bytes(10**7)); time.sleep(0.03)";
    machine.sh(&evil(&format!("exec python3 -c \"{file}\"")));
    machine.wait_for("grep 'this box was killed' ~/.local/share/agentbako/boxes/evil/notices");
    assert_eq!(
        machine
            .ok("grep -c 'this box was killed' ~/.local/share/agentbako/boxes/evil/notices")
            .trim(),
        "1"
    );
    machine.ok(&is_unharmed);
    machine.wait_for("agentbako list | grep 'evil .*● running'");

    // An endless answer.
    machine.ok(&evil(
        "mkdir -p /home/agent/.config/agentbako/remote; touch /home/agent/.config/agentbako/remote/claude
         printf \"#!/bin/bash\\nexec cat /dev/zero\\n\" > /usr/bin/systemctl",
    ));
    let list = machine.ok("python3 -c 'import resource, subprocess
print(subprocess.run([\"agentbako\", \"list\"], capture_output=True, text=True).stdout)
print(resource.getrusage(resource.RUSAGE_CHILDREN).ru_maxrss)'");
    assert!(list.contains("not responding"), "{list}");
    let size = list.lines().last().unwrap().parse::<u32>().unwrap();
    assert!(size < 300_000, "list needed {size} kB");

    machine.ok(&evil("cd /sys/fs/cgroup; mkdir -p again; chmod 700 again"));
    machine.settings("min_disk_free = \"1 TB\"");
    machine.wait_for("test $(agentbako list | grep -c '○ waiting for disk space') = 2");
}

#[test]
#[ignore = "needs the VM"]
fn doctor_installs_agentbako_and_adds_user_ids() {
    let machine = Machine::new();
    machine.ok("systemctl --user stop agentbako.guard; mv ~/.local/bin/agentbako downloaded
         printf '[Container]\\nImage=none\\nUIDMap=0:1:1114112\\n' \
             > ~/.config/containers/systemd/greedy.container");
    let printed = machine.typed("y\\ny\\n", "./downloaded doctor");
    assert!(
        printed.contains("sudo usermod") && printed.contains("running containers"),
        "{printed}"
    );
    machine.ok("create demo && agentbako list | grep '● running'");
}

#[test]
#[ignore = "needs the VM"]
fn a_box_whose_files_are_gone_can_still_be_removed() {
    let machine = Machine::new();
    machine.ok("create demo && agentbako stop demo");
    machine.ok(&format!("podman unshare rm -r {FILES}/demo"));
    machine.typed("y\\n", "agentbako remove demo");
    assert!(machine.ok("agentbako list").contains("No boxes yet"));

    // A power cut while a creation was being marked.
    machine.ok(&format!("mkdir {FILES}/cut; touch {FILES}/cut/creating.new"));
    machine.ok("create other");
    machine.fails(&format!("ls -d {FILES}/cut"));
}

#[test]
#[ignore = "needs the VM"]
fn create_asks_for_the_choices_that_are_missing() {
    let machine = Machine::new();
    assert!(machine.fails("agentbako create demo --profile base").contains("choices are missing"));
    machine.ok(IDENTITIES);

    // Ctrl+C in a menu, Escape, and Ctrl+C at a question.
    for keys in ["\\003", "\\033"] {
        let printed = in_menus(&machine, &[keys], "agentbako create demo");
        assert!(printed.contains("Cancelled") && printed.contains("code 130"), "{printed}");
    }
    assert!(machine.ok("agentbako list").contains("No boxes yet"));

    // Base, down to software, down to another file that is wrong at first, and no KVM.
    let keys = ["\\r", "\\033[B\\r", "\\033[B\\r", "~/missing\\r", "~/private/gitconfig\\r", "\\r"];
    let printed = in_menus(&machine, &keys, "agentbako create demo");

    assert!(printed.contains("Me <me@private.example>"), "{printed}");
    assert!(printed.contains("could not read") && printed.contains("Created"), "{printed}");
    let listed = machine.ok("agentbako list");
    assert!(listed.contains("base") && listed.contains("software"), "{listed}");
    assert_eq!(machine.ok(&inside("demo", "git config user.email")).trim(), "me@private.example");
}

/// Presses keys one after the other, since a menu may drop those that come before it is drawn.
fn in_menus(machine: &Machine, keys: &[&str], command: &str) -> String {
    let presses: String = keys.iter().map(|it| format!("sleep 2; printf '{it}'; ")).collect();
    machine.ok(&format!(
        "({presses} sleep 1) | TERM=xterm script -qec '{command}' /dev/null; echo code $?"
    ))
}

/// A global file that includes one with an identity and a key.
const IDENTITIES: &str = "mkdir -p ~/private && ssh-keygen -q -t ed25519 -N '' -f ~/private/key
    printf '[gpg]\\nformat = ssh\\n[includeIf \"gitdir:~/private/\"]\\npath = ~/private/gitconfig\\n' > ~/.gitconfig
    printf '[user]\\nname = Me\\nemail = me@private.example\\nsigningkey = ~/private/key.pub\\n' \
        > ~/private/gitconfig";

const WITH_IDENTITY: &str = "agentbako create demo --profile base --workflow software --git ~/private/gitconfig \
     --kvm=no --gpu=no";

/// Everything through which an agent finds rules and skills.
const PLACES: [&str; 6] = [
    "/etc/claude-code/CLAUDE.md",
    "/etc/claude-code/.claude/skills/review-change/SKILL.md",
    "/home/agent/.codex/AGENTS.md",
    "/etc/codex/skills/review-change/SKILL.md",
    "/home/agent/.gemini/AGENTS.md",
    "/home/agent/.gemini/config/skills/review-change/SKILL.md",
];

fn assert_agents_see_everything(machine: &Machine) {
    for place in PLACES {
        let text = machine.ok(&inside("demo", &format!("cat {place}")));
        let expected = if place.ends_with("SKILL.md") {
            include_str!("../workflows/software/skills/review-change/SKILL.md")
        } else {
            include_str!("../workflows/software/AGENTS.md")
        };
        assert!(text.contains(expected.trim()), "{place} is incomplete:\n{text}");
    }
}

#[test]
#[ignore = "needs the VM"]
fn every_agent_finds_its_rules_and_skills_at_every_start() {
    let mut machine = Machine::new();
    machine.ok("create demo");
    assert_agents_see_everything(&machine);
    machine.ok("umask 077; agentbako internal deliver demo");
    assert_agents_see_everything(&machine);
    for change in ["echo x >> /etc/agentbako/AGENTS.md", "rm -r /etc/agentbako/skills"] {
        machine.fails(&format!("podman exec --user root agentbako-demo sh -c '{change}'"));
    }
    // The real Codex says what it would give to its model.
    machine.ok(&inside("demo", "printf \"# Llamas\\n\" > AGENTS.md; mkdir -p .agents/skills/feed
        printf -- \"---\\nname: feed\\ndescription: Feed the llamas twice a day.\\n---\\n\" > .agents/skills/feed/SKILL.md"));
    let given = machine.ok(&inside("demo", "codex debug prompt-input 2>/dev/null"));
    for text in ["# The box", "# Software development", "# Llamas", "Feed the llamas twice"] {
        assert!(given.contains(text), "Codex misses {text}:\n{given}");
    }
    assert!(given.contains("review-change: Independently review"), "{given}");

    // The command itself, with Codex as the only agent that is logged in.
    machine.ok(
        "podman exec -i --user root agentbako-demo sh -c '
             rm /usr/local/bin/codex; cat > /usr/local/bin/codex; chmod 755 /usr/local/bin/codex' <<'EOF'
#!/bin/sh
[ \"$1\" = login ] || exec /opt/codex/bin/codex \"$@\"
EOF",
    );
    let printed = machine.ok("agentbako check-instructions demo");
    assert!(printed.contains("✓ Codex sees everything"), "{printed}");
    assert!(printed.contains("Claude Code: not logged in"), "{printed}");
    machine.ok(&inside("demo", "mv ~/.codex/AGENTS.md ~/.codex/away"));
    let printed = machine.fails("agentbako check-instructions demo");
    assert!(printed.contains("workflow rules: # Software development"), "{printed}");
    machine.ok(&inside("demo", "mv ~/.codex/away ~/.codex/AGENTS.md"));

    // An agent replaces what is in its home, and the power is cut while the files are stale.
    machine.ok(&inside(
        "demo",
        "rm ~/.codex/AGENTS.md ~/.gemini/config/skills; echo mine > ~/.codex/AGENTS.md
         mkdir -p ~/.gemini/config/skills/mine; sync",
    ));
    machine.ok(&format!("echo old > {FILES}/demo/instructions/AGENTS.md; sync"));
    machine.cut_power();
    machine.wait_for("agentbako list | grep '● running'");

    machine.wait_for(&inside("demo", "test -L ~/.gemini/config/skills"));
    assert_agents_see_everything(&machine);
    machine.ok(&inside(
        "demo",
        "grep mine ~/.codex/AGENTS.md.replaced-* && ls -d ~/.gemini/config/skills.replaced-*/mine",
    ));
}

#[test]
#[ignore = "needs the VM"]
fn a_box_from_before_the_choices_gets_everything_after_an_update() {
    let mut machine = Machine::new();
    machine.ok("create demo");
    let unit = "~/.config/containers/systemd/agentbako-demo.container";
    machine.ok(&format!(
        "sed -i '/X-Agentbako/,/^$/d; /instructions/d; /internal deliver/d' {unit}
         systemctl --user daemon-reload; systemctl --user restart agentbako-demo"
    ));
    machine.fails(&inside("demo", "cat /etc/agentbako/AGENTS.md"));

    machine.ok("systemctl --user start agentbako.update.service; sync");
    machine.cut_power();

    machine.wait_for("agentbako list | grep '● running'");
    let rules = machine.ok(&inside("demo", "cat /etc/claude-code/CLAUDE.md"));
    assert!(rules.contains("# The box") && !rules.contains("# Software development"), "{rules}");
}

#[test]
#[ignore = "needs the VM"]
fn a_box_keeps_its_git_identity_while_the_owners_file_is_broken() {
    let machine = Machine::new();
    machine.ok(IDENTITIES);
    machine.fails("agentbako create demo --profile base --workflow none --git ~/missing");
    machine.ok(WITH_IDENTITY);
    let email = || machine.ok(&inside("demo", "git config user.email")).trim().to_owned();

    machine.ok("sed -i s/private.example/new.example/ ~/private/gitconfig");
    // The box still has the old one.
    let listed = machine.ok("agentbako list");
    assert!(listed.contains("me@private.example, from the next start me@new.example"), "{listed}");
    machine.ok("agentbako stop demo; agentbako start demo");
    assert_eq!(email(), "me@new.example");

    machine.ok("sed -i 's/name = Me/name = Myself/' ~/private/gitconfig");
    let listed = machine.ok("agentbako list");
    assert!(listed.contains("me@new.example as Me, from the next start Myself"), "{listed}");
    machine.ok("mv ~/private/gitconfig ~/private/away; agentbako stop demo");
    let printed = machine.ok("agentbako start demo; agentbako list");
    assert_eq!(printed.matches("keeps its previous Git identity").count(), 2, "{printed}");
    assert_eq!(email(), "me@new.example");
    machine.fails(&inside("demo", "git config --get user.signingkey"));
}

#[test]
#[ignore = "needs the VM"]
fn accepted_commits_are_signed_on_the_host() {
    let machine = Machine::new();
    machine.ok(IDENTITIES);
    machine.ok(WITH_IDENTITY);
    machine.ok(&inside(
        "demo",
        "git init -q; echo 1 > one; git add .; git commit -qm First
         echo 2 > two; git add .; git commit -qm Second",
    ));

    machine.typed("n\\nn\\n", "agentbako sign demo");
    machine.fails(&inside("demo", "git cat-file commit HEAD | grep gpgsig"));
    // The first answer opens the pager, which q closes again.
    let printed = machine.ok(
        "(echo y; sleep 8; printf q; sleep 4; echo y) | TERM=xterm script -qec 'agentbako sign demo' /dev/null",
    );

    assert!(printed.contains("Second") && printed.contains("Signed."), "{printed}");
    machine.ok(&inside("demo", "test -z \"$(git status --porcelain)\""));
    let signed =
        "git log --format=%H | while read id; do git cat-file commit $id; done | grep -c ^gpgsig";
    assert_eq!(machine.ok(&inside("demo", signed)).trim(), "2");
    // Git in the box recognises the owner, and nobody else.
    assert_eq!(machine.ok(&inside("demo", "git log --format=%G?")).trim(), "G\nG");
    machine.ok(&inside(
        "demo",
        "ssh-keygen -q -t ed25519 -N \"\" -f /tmp/other; git worktree add -q /tmp/copy; cd /tmp/copy
         git -c gpg.format=ssh -c user.signingkey=/tmp/other.pub commit -q -S --allow-empty -m Fake
         test $(git log -1 --format=%G?) = U; cd /workspace; git worktree remove --force /tmp/copy",
    ));
    machine.fails(&inside("demo", "grep -r PRIVATE /etc/agentbako"));
    machine.ok("test ! -e ~/.local/share/agentbako/signing");
    assert!(machine.typed("", "agentbako sign demo").contains("Nothing to sign"));

    // The branch moves while the question is open.
    machine.ok(&inside("demo", "git commit -q --allow-empty -m Third"));
    let printed = machine.ok(
        "mkfifo typed; script -qec 'agentbako sign demo' /dev/null < typed > out & exec 3> typed
         echo n >&3; for i in $(seq 300); do grep -q 'Sign this commit' out && break; sleep 0.2; done
         podman exec --user agent --workdir /workspace agentbako-demo git commit -q --allow-empty -m Sneaky
         echo y >&3; exec 3>&-; wait; cat out",
    );
    assert!(printed.contains("changed in the meantime"), "{printed}");

    machine.ok(&inside(
        "demo",
        "git config user.email other@example; git commit -q --allow-empty -m Other",
    ));
    let printed = machine.ok("script -qc 'agentbako sign demo' /dev/null < /dev/null; true");
    assert!(printed.contains("which is not the box's identity"), "{printed}");
}

#[test]
#[ignore = "needs the VM"]
fn the_base_profile_has_a_working_browser_and_a_careful_npm() {
    let machine = Machine::new();
    machine.ok("create demo");
    machine.ok(&inside(
        "demo",
        "echo \"<title>Llamas</title>\" > index.html
        (python3 -m http.server 8000 --bind 127.0.0.1 >/dev/null 2>&1 &) ; sleep 1",
    ));
    let opened = machine.ok(&inside("demo", "playwright-cli open http://127.0.0.1:8000/"));
    assert!(opened.contains("Page Title: Llamas"), "{opened}");
    machine.ok(&inside(
        "demo",
        "playwright-cli screenshot && ls /tmp/browser/*.png && ! ls -d .playwright*",
    ));
    let settings =
        "npm config get ignore-scripts; npm config get min-release-age; npm config get prefix";
    assert_eq!(machine.ok(&inside("demo", settings)), "true\n7\n/home/agent/.local\n");
    machine.ok(&inside(
        "demo",
        "npm install --help | grep min-release-age; mkdir -p evil app; cd evil; npm init -y > /dev/null
         npm pkg set name=evil scripts.postinstall=\"touch /tmp/ran\"; cd ../app; npm init -y > /dev/null
         npm install --install-links ../evil && test -d node_modules/evil && ! test -e /tmp/ran",
    ));
    machine.ok(&inside("demo", "just --version && difit --version"));
}

/// Builds the GTK image, which takes minutes.
#[test]
#[ignore = "needs the VM"]
fn the_gtk_profile_runs_an_app_that_the_browser_can_control() {
    let machine = with_links();
    machine.ok("agentbako create demo --profile gtk --workflow none --git none --kvm=no --gpu=no");
    let rules = machine.ok(&inside("demo", "cat /etc/claude-code/CLAUDE.md"));
    assert!(rules.contains("# GTK development"), "{rules}");
    machine.ok(&inside("demo", "test -e /etc/claude-code/.claude/skills/check-gtk-app/SKILL.md"));
    machine.ok(&format!("podman exec -i --user agent -w /workspace agentbako-demo sh -c '
         cat > app.c && cc app.c -o app $(pkg-config --cflags --libs libadwaita-1)' <<'EOF'\n{APP}\nEOF"));
    machine.ok(&inside("demo", "HEADLESS=1 with-display ./app | grep \"Adwaita Sans 11\""));
    // A click in the middle of the page presses the button that fills the window.
    machine.ok(&inside(
        "demo",
        "(run-broadway ./app > app.log 2>&1 &)
         for i in $(seq 100); do grep -q 8080 app.log && break; sleep 0.2; done; cat app.log
         playwright-cli open http://127.0.0.1:8080/; sleep 3; playwright-cli screenshot
         playwright-cli mousemove 200 200; playwright-cli mousedown; playwright-cli mouseup
         sleep 1; grep pressed app.log",
    ));
    // The same again as the owner, through the link.
    let preview = link(&machine, "demo", "Preview");
    machine.ok(&inside(
        "demo",
        &format!(
            "playwright-cli goto \"{preview}\"; sleep 4; playwright-cli screenshot
             playwright-cli mousemove 200 200; playwright-cli mousedown; playwright-cli mouseup
             sleep 1; cat app.log; test $(grep -c pressed app.log) = 2"
        ),
    ));
}

/// Prints its font, and when its button is pressed. Quits at once if HEADLESS is set.
const APP: &str = r#"#include <adwaita.h>
static void pressed(GtkButton *button, gpointer data) { g_print("pressed\n"); }
static void activate(GtkApplication *app, gpointer data) {
    char *font;
    g_object_get(gtk_settings_get_default(), "gtk-font-name", &font, NULL);
    g_print("%s\n", font);
    GtkWidget *window = adw_application_window_new(app);
    GtkWidget *button = gtk_button_new_with_label("Press");
    g_signal_connect(button, "clicked", G_CALLBACK(pressed), NULL);
    adw_application_window_set_content(ADW_APPLICATION_WINDOW(window), button);
    gtk_window_maximize(GTK_WINDOW(window));
    gtk_window_present(GTK_WINDOW(window));
    if (g_getenv("HEADLESS")) g_application_quit(G_APPLICATION(app));
}
int main(int argc, char **argv) {
    AdwApplication *app = adw_application_new("org.example.App", G_APPLICATION_NON_UNIQUE);
    g_signal_connect(app, "activate", G_CALLBACK(activate), NULL);
    return g_application_run(G_APPLICATION(app), argc, argv);
}"#;

/// Downloads a gigabyte.
#[test]
#[ignore = "needs the VM"]
fn the_gtk_profile_builds_and_runs_a_flatpak() {
    let machine = Machine::new();
    machine.ok("agentbako create demo --profile gtk --workflow none --git none --kvm=no --gpu=no");
    machine.ok(&format!(
        "podman exec -i --user agent -w /workspace agentbako-demo tee app.json <<'EOF'\n{FLATPAK}\nEOF"
    ));
    machine.ok(&inside(
        "demo",
        "flatpak remote-add --user flathub https://dl.flathub.org/repo/flathub.flatpakrepo
         flatpak install --user -y --noninteractive flathub org.freedesktop.Sdk//25.08 org.freedesktop.Platform//25.08",
    ));
    machine.ok(&inside(
        "demo",
        "flatpak-builder --user --install --disable-rofiles-fuse out app.json",
    ));
    let printed = machine.ok(&inside("demo", "flatpak run --user org.example.App"));
    assert!(
        printed.contains("hello from inside") && printed.contains("runtime is safe"),
        "{printed}"
    );
}

/// With an icon, because Flatpak checks icons in another sandbox.
const FLATPAK: &str = r#"{
  "id": "org.example.App", "runtime": "org.freedesktop.Platform", "runtime-version": "25.08",
  "sdk": "org.freedesktop.Sdk", "command": "hello",
  "modules": [{ "name": "hello", "buildsystem": "simple", "build-commands": [
    "printf '#!/bin/sh\necho hello from inside; touch /usr/x 2>/dev/null || echo runtime is safe\n' > hello",
    "install -Dm755 hello /app/bin/hello",
    "echo '<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"64\" height=\"64\"><rect width=\"9\" height=\"9\"/></svg>' > icon",
    "install -Dm644 icon /app/share/icons/hicolor/scalable/apps/org.example.App.svg"
  ] }]
}"#;

/// Stands in for Tailscale: an address that other devices could reach, and its name.
const PRIVATE_NETWORK: &str = "sudo ip link add private type dummy
    sudo ip address add 100.64.1.1/32 dev private && sudo ip link set private up
    echo '100.64.1.1 home.example' | sudo tee -a /etc/hosts > /dev/null";

fn with_links() -> Machine {
    let machine = Machine::new();
    machine.ok(PRIVATE_NETWORK);
    machine.settings("min_disk_free = \"2GB\"\n[links]\nhost = \"home.example\"");
    machine.ok("sync");
    machine
}

/// As the agent wrote it into the chat.
fn link(machine: &Machine, name: &str, page: &str) -> String {
    let rules = machine.ok(&inside(name, "cat /etc/agentbako/AGENTS.md"));
    let (_, rest) = rules.split_once(&format!("[{page} {name}](")).unwrap();
    rest.split_once(')').unwrap().0.to_owned()
}

/// Follows a link like a browser, which keeps the key, and prints the page at `path`.
fn open(link: &str, path: &str) -> String {
    let (address, _) = link.split_once("/?key=").unwrap();
    let curl = "curl -sS --max-time 5 --cookie-jar jar --cookie jar";
    format!("{curl} -o /dev/null '{link}' && {curl} --referer '{address}/' '{address}{path}'")
}

#[test]
#[ignore = "needs the VM"]
fn the_owner_reviews_in_difit_through_the_link_that_the_agent_was_given() {
    let machine = with_links();
    machine.ok("create demo");
    let review = link(&machine, "demo", "Review");
    assert!(machine.ok("agentbako list --links").contains(&review));
    machine.wait_for(&format!("{} | grep 'Nothing is running here'", open(&review, "/")));
    assert!(machine.ok("agentbako doctor").contains("Links use home.example (100.64.1.1)"));

    machine.ok(&inside(
        "demo",
        "git init -q . && git config user.name a && git config user.email a@a
         git commit -q --allow-empty -m zero && echo one > file && git add . && git commit -qm one
         difit HEAD --background --host 127.0.0.1 --port 4966",
    ));

    assert!(machine.ok(&open(&review, "/api/diff")).contains("\"file\""));
    // Live updates arrive while the answer goes on, which only curl's time limit ends.
    assert!(machine.fails(&open(&review, "/api/watch")).contains("connected"));
}

#[test]
#[ignore = "needs the VM"]
fn a_box_cannot_open_the_links_of_another() {
    let machine = with_links();
    machine.ok("create victim && create evil");
    machine.ok("podman exec -d --user agent agentbako-victim python3 -m http.server --bind 127.0.0.1 8080 --directory /workspace");
    let preview = link(&machine, "victim", "Preview");
    machine.wait_for(&format!("{} | grep Directory", open(&preview, "/")));
    let (address, _) = preview.split_once("/?key=").unwrap();
    let port = address.rsplit_once(':').unwrap().1;
    let own_key = link(&machine, "evil", "Preview").split_once("key=").unwrap().1.to_owned();

    for attempt in ["/".to_owned(), format!("/?key={own_key}")] {
        let ask =
            format!("curl -s -o /dev/null -w %{{http_code}} http://100.64.1.1:{port}{attempt}");
        assert_eq!(machine.ok(&inside("evil", &ask)).trim(), "403");
    }
}

#[test]
#[ignore = "needs the VM"]
fn links_work_again_after_a_reboot_and_end_with_the_box() {
    let mut machine = with_links();
    machine.ok("create demo");
    let before = link(&machine, "demo", "Review");

    machine.ok("agentbako stop demo && agentbako start demo");
    assert_eq!(link(&machine, "demo", "Review"), before);
    machine.cut_power();
    machine.wait_for("systemctl --user is-active agentbako-demo");
    // The private network comes up long after the service.
    machine.fails(&open(&before, "/"));
    machine.ok(PRIVATE_NETWORK);
    machine.wait_for(&format!("{} | grep 'Nothing is running here'", open(&before, "/")));
    // Podman's process for all boxes must outlive the service.
    machine.fails("systemctl --user status --no-pager agentbako.links | grep catatonit");

    machine.typed("y\\n", "agentbako remove demo");
    machine.typed("y\\n", "create demo");
    let after = link(&machine, "demo", "Review");
    assert!(parts(&after).0 != parts(&before).0 && parts(&after).1 != parts(&before).1);
    let unit = "stat -c %a ~/.config/containers/systemd/agentbako-demo.container";
    assert_eq!(machine.ok(unit).trim(), "600");
    machine.wait_for(&format!("! ({})", open(&before, "/")));
}

#[test]
#[ignore = "needs the VM"]
fn a_box_from_before_links_were_turned_on_gets_them_at_its_next_start() {
    let machine = Machine::new();
    machine.ok(PRIVATE_NETWORK);
    machine.ok("create demo");
    machine.settings("min_disk_free = \"2GB\"\n[links]\nhost = \"home.example\"");
    assert!(machine.ok("agentbako list").contains("from its next start"));

    machine.ok("agentbako stop demo && agentbako start demo");

    let review = link(&machine, "demo", "Review");
    assert!(machine.ok("agentbako list --links").contains(&review));

    // The machine gets another name.
    machine.wait_for(&format!("{} | grep 'Nothing is running here'", open(&review, "/")));
    machine.ok("echo '100.64.1.1 new.example' | sudo tee -a /etc/hosts > /dev/null");
    machine.settings("min_disk_free = \"2GB\"\n[links]\nhost = \"new.example\"");
    machine.ok("agentbako stop demo && agentbako start demo");
    let renamed = link(&machine, "demo", "Review");
    assert!(renamed.contains("//new.example:"), "{renamed}");
    machine.wait_for(&format!("{} | grep 'Nothing is running here'", open(&renamed, "/")));
}

/// Answers like a WebSocket, but only to names of headers as browsers write them, like Broadway.
/// Then it sends back what it gets.
const ECHO: &str = r#"
import socket
server = socket.create_server(("127.0.0.1", 8080))
while True:
    c, _ = server.accept()
    asked = c.recv(65536)
    if b"Sec-WebSocket-Key: abc" not in asked: c.close(); continue
    c.sendall(b"HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n\r\n")
    while data := c.recv(100): c.sendall(data)
"#;

/// Keeps a WebSocket open through a link: python3 socket.py PORT KEY-COOKIE
const TALK: &str = r#"
import socket, sys, time
c = socket.create_connection(("100.64.1.1", int(sys.argv[1])))
c.sendall(f"GET /socket HTTP/1.1\r\nHost: home.example:{sys.argv[1]}\r\nOrigin: http://home.example:{sys.argv[1]}\r\nCookie: {sys.argv[2]}\r\nConnection: Upgrade\r\nUpgrade: websocket\r\nSec-WebSocket-Key: abc\r\n\r\n".encode())
print(c.recv(65536).split(b"\r\n")[0].decode(), flush=True)
while True:
    try: c.sendall(b"hello"); answer = c.recv(100)
    except OSError: answer = b""
    print(answer.decode() or "closed", flush=True)
    if not answer: break
    time.sleep(0.2)
"#;

fn write_in_box(machine: &Machine, name: &str, file: &str, text: &str) {
    machine.ok(&format!(
        "podman exec -i --user agent agentbako-{name} tee {file} > /dev/null <<'EOF'\n{text}\nEOF"
    ));
}

fn run_in_box(machine: &Machine, name: &str, command: &str) {
    machine.ok(&format!("podman exec -d --user agent -w /workspace agentbako-{name} {command}"));
}

/// A second box sends and receives as much as it can through its own links, without reading.
#[test]
#[ignore = "needs the VM"]
fn a_box_cannot_use_up_the_memory_of_the_service() {
    let machine = with_links();
    machine.ok("create good && create greedy");
    run_in_box(&machine, "good", "python3 -m http.server --bind 127.0.0.1 8080");
    let good = link(&machine, "good", "Preview");
    machine.wait_for(&format!("{} | grep Directory", open(&good, "/")));

    let endless = "import socket, threading\ndef serve(c):\n  c.recv(1000)\n  c.sendall(b\"HTTP/1.1 200 OK\\r\\n\\r\\n\")\n  while 1: c.sendall(bytes(10**6))\ns = socket.create_server((\"127.0.0.1\", 8080), backlog=500)\nwhile 1: threading.Thread(target=serve, args=(s.accept()[0],)).start()";
    write_in_box(&machine, "greedy", "/workspace/endless.py", endless);
    run_in_box(&machine, "greedy", "python3 endless.py");
    let own = link(&machine, "greedy", "Preview");
    let (port, key) = parts(&own);
    let greedy = format!(
        "import socket, threading\ndef ask():\n  while 1:\n    try:\n      c = socket.create_connection((\"100.64.1.1\", {port}))\n      c.sendall(b\"GET / HTTP/1.1\\r\\nHost: home.example:{port}\\r\\nCookie: agentbako-greedy={key}\\r\\nTransfer-Encoding: chunked\\r\\n\\r\\n\")\n      for _ in range(300): c.recv(10**5)\n      c.settimeout(60)\n      while 1: c.sendall(b\"10000\\r\\n\" + bytes(65536) + b\"\\r\\n\")\n    except OSError: pass\nfor _ in range(300): threading.Thread(target=ask).start()"
    );
    write_in_box(&machine, "greedy", "/workspace/greedy.py", &greedy);
    run_in_box(&machine, "greedy", "python3 greedy.py");
    machine.ok("sleep 30");

    let show = "systemctl --user show -p NRestarts -p MemoryPeak -p MemoryCurrent agentbako.links";
    let state = machine.ok(show);
    println!("{state}");
    assert!(state.contains("NRestarts=0"), "{state}");
    let peak = state.lines().find_map(|it| it.strip_prefix("MemoryPeak=")).unwrap();
    assert!(peak.parse::<u64>().unwrap() < 500 << 20, "{state}");
    assert!(machine.ok(&open(&good, "/")).contains("Directory"));
}

#[test]
#[ignore = "needs the VM"]
fn a_new_version_replaces_the_running_service() {
    let machine = with_links();
    machine.ok("create demo");
    let review = link(&machine, "demo", "Review");
    machine.wait_for(&format!("{} | grep 'Nothing is running here'", open(&review, "/")));
    let program = "readlink /proc/$(pgrep -f '^[^ ]*agentbako internal links')/exe";
    machine.ok(&format!("{program} | grep -v deleted"));

    machine.ok("cd ~/.local/bin && cp agentbako new && mv new agentbako && sleep 5");

    machine.wait_for(&format!("{program} | grep -v deleted"));
    machine.wait_for(&format!("{} | grep 'Nothing is running here'", open(&review, "/")));

    // The owner copies a new version into place and runs doctor, as the instructions say.
    let replace = "cd ~/.local/bin && cp agentbako new && mv new agentbako";
    machine.ok(replace);
    let printed = machine.typed("y\\n", "agentbako doctor");
    assert!(printed.contains("! A new version of agentbako is installed"), "{printed}");
    assert!(!printed.contains("✗") && !printed.contains("triggering units"), "{printed}");
    assert_eq!(printed.matches("restart agentbako.links.service").count(), 1, "{printed}");
    assert!(printed.contains("Boxes can work"), "{printed}");
    assert!(!machine.ok("agentbako doctor").contains("new version"));

    // A service that is down is still an error.
    machine.ok("systemctl --user stop agentbako.guard");
    assert!(machine.typed("y\\n", "agentbako doctor").contains("✗ The protection service"));
}

/// Its server answers at once, but never reads and never closes. The requests are large.
const LEAK: &str = r#"
import socket, sys, threading
kept = []
def answer(c):
    try:
        large = b"/large" in c.recv(20)
        c.sendall(b"HTTP/1.1 200 OK\r\nContent-Length: %d\r\n\r\n" % (10**6 * large) + bytes(10**6 * large))
    except OSError: pass
def serve():
    s = socket.socket(); s.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
    s.setsockopt(socket.SOL_SOCKET, socket.SO_RCVBUF, 2048)
    s.bind(("127.0.0.1", 8080)); s.listen(500)
    while True:
        c, _ = s.accept(); kept.append(c)
        threading.Thread(target=answer, args=(c,), daemon=True).start()
threading.Thread(target=serve, daemon=True).start()
port, key = int(sys.argv[1]), sys.argv[2]
large = b"".join(b"X-%d: %s\r\n" % (i, b"a" * 60000) for i in range(14))
asked = 0
while asked < 1500:
    try:
        c = socket.create_connection(("100.64.1.1", port), 5)
        while asked < 1500:
            c.sendall(b"GET / HTTP/1.1\r\nHost: home.example:%d\r\nCookie: agentbako-leak=%s\r\n%s\r\n" % (port, key.encode(), large))
            if b" 200 " not in c.recv(65536): print("refused"); break
            asked += 1
    except OSError as error: print(error)
print("asked", asked)
# Now the other way round: asks for much, never takes it and hangs up halfway.
served = 0
for i in range(1500):
    try:
        c = socket.socket(); c.setsockopt(socket.SOL_SOCKET, socket.SO_RCVBUF, 2048); c.settimeout(5)
        c.connect(("100.64.1.1", port)); kept.append(c)
        c.sendall(b"GET /large HTTP/1.1\r\nHost: home.example:%d\r\nReferer: http://home.example:%d/\r\nCookie: agentbako-leak=%s\r\n\r\n" % (port, port, key.encode()))
        served += c.recv(12) == b"HTTP/1.1 200"; c.shutdown(socket.SHUT_WR)
    except OSError as error: print(error)
print("hung up", served)
"#;

/// Never comes to a final answer.
const BABBLE: &str = r#"
import socket, threading
def serve(c):
    try:
        c.recv(65536)
        while True: c.sendall(b"HTTP/1.1 100 Continue\r\n\r\n" * 4000)
    except OSError: pass
s = socket.create_server(("127.0.0.1", 8080), backlog=500)
while True: threading.Thread(target=serve, args=(s.accept()[0],)).start()
"#;

#[test]
#[ignore = "needs the VM"]
fn a_box_whose_server_misbehaves_leaves_nothing_behind_and_holds_nobody_up() {
    let machine = with_links();
    machine.ok("create good && create leak && create babble");
    run_in_box(&machine, "good", "python3 -m http.server --bind 127.0.0.1 8080");
    let good = link(&machine, "good", "Preview");
    machine.wait_for(&format!("{} | grep Directory", open(&good, "/")));
    let show = "systemctl --user show -p NRestarts -p MemoryPeak agentbako.links";

    write_in_box(&machine, "leak", "/workspace/leak.py", LEAK);
    let own = link(&machine, "leak", "Preview");
    let (port, key) = parts(&own);
    let asked = machine.ok(&inside("leak", &format!("timeout 100 python3 leak.py {port} {key}")));
    let state = machine.ok(show);
    println!("{asked}{state}");
    assert!(asked.contains("asked 1500") && asked.contains("hung up"), "{asked}");
    assert!(state.contains("NRestarts=0"), "{state}");
    let peak = state.lines().find_map(|it| it.strip_prefix("MemoryPeak=")).unwrap();
    assert!(peak.parse::<u64>().unwrap() < 300 << 20, "{state}");

    write_in_box(&machine, "babble", "/workspace/babble.py", BABBLE);
    run_in_box(&machine, "babble", "python3 babble.py");
    let own = link(&machine, "babble", "Preview");
    let (port, key) = parts(&own);
    let ask = format!(
        "#!/bin/bash\nfor i in $(seq 60); do while :; do curl -s -m 60 -o /dev/null -H 'Cookie: agentbako-babble={key}' http://home.example:{port}/; done & done; wait"
    );
    write_in_box(&machine, "babble", "/workspace/ask.sh", &ask);
    run_in_box(&machine, "babble", "bash ask.sh");
    let times = machine.ok(&format!(
        "sleep 5; for i in $(seq 10); do s=$(date +%s%N); {} | grep -q Directory && echo fine $(( ($(date +%s%N) - s) / 1000000 )) ms; done",
        open(&good, "/")
    ));
    println!("{times}");
    let quick = times.lines().filter(|it| {
        it.split(' ').nth(1).is_some_and(|ms| ms.parse::<u32>().is_ok_and(|ms| ms < 1000))
    });
    assert!(quick.count() >= 9, "{times}");
}

/// The port on the machine and the key.
fn parts(link: &str) -> (&str, &str) {
    let (address, key) = link.split_once("/?key=").unwrap();
    (address.rsplit_once(':').unwrap().1, key)
}

#[test]
#[ignore = "needs the VM"]
fn an_open_page_ends_when_links_are_turned_off_or_its_box_is_removed() {
    let machine = with_links();
    machine.ok("create demo");
    let preview = link(&machine, "demo", "Preview");
    let (port, key) = parts(&preview);
    write_in_box(&machine, "demo", "/workspace/echo.py", ECHO);
    machine.ok(&format!("cat > talk.py <<'EOF'\n{TALK}\nEOF"));
    machine.wait_for(&format!("{} > /dev/null", open(&preview, "/")));
    let talk = format!("(python3 talk.py {port} agentbako-demo={key} > talk.log 2>&1 &)");

    run_in_box(&machine, "demo", "python3 echo.py");
    machine.ok(&format!("sleep 1; {talk}; sleep 5; tail -1 talk.log | grep hello"));
    machine.settings("min_disk_free = \"2GB\"");
    machine.wait_for("tail -1 talk.log | grep closed");

    machine.settings("min_disk_free = \"2GB\"\n[links]\nhost = \"home.example\"");
    machine.ok(&format!("sleep 4; {talk}; sleep 2; tail -1 talk.log | grep hello"));
    machine.typed("y\\n", "agentbako remove demo");
    machine.wait_for("tail -1 talk.log | grep closed");
}

#[test]
#[ignore = "needs the VM"]
fn a_silent_or_flooding_box_does_not_disturb_the_links_of_others() {
    let machine = with_links();
    machine.ok("create good && create silent && create flood");
    run_in_box(&machine, "good", "python3 -m http.server --bind 127.0.0.1 8080");
    let good = link(&machine, "good", "Preview");
    machine.wait_for(&format!("{} | grep Directory", open(&good, "/")));

    // Takes every connection and never says a word. Asks itself through its own link.
    let silent = "import socket\ns = socket.create_server((\"127.0.0.1\", 8080), backlog=500)\nk = []\nwhile 1: k.append(s.accept())";
    write_in_box(&machine, "silent", "/workspace/silent.py", silent);
    run_in_box(&machine, "silent", "python3 silent.py");
    // Holds connections to the good box without its key, as many as it can get.
    let hold = format!(
        "import socket\nk = []\nwhile 1:\n  try: k.append(socket.create_connection((\"100.64.1.1\", {}))); k = k[-900:]\n  except OSError: k = []",
        parts(&good).0
    );
    write_in_box(&machine, "flood", "/workspace/hold.py", &hold);
    for _ in 0..4 {
        run_in_box(&machine, "flood", "python3 hold.py");
    }
    for name in ["silent", "flood"] {
        let own = link(&machine, name, "Preview");
        let (port, key) = parts(&own);
        let ask = format!(
            "#!/bin/bash\nwhile :; do for i in $(seq 100); do curl -s -m 20 -o /dev/null -H 'Cookie: agentbako-{name}={key}' http://home.example:{port}/ & done; wait; done"
        );
        write_in_box(&machine, name, "/workspace/ask.sh", &ask);
        run_in_box(&machine, name, "bash ask.sh");
    }
    machine.ok("sleep 10");

    let restarts = "systemctl --user show -P NRestarts agentbako.links";
    let before = machine.ok(restarts);
    let times = machine.ok(&format!(
        "for i in $(seq 20); do {} | grep -q Directory && echo fine; done",
        open(&good, "/")
    ));
    println!("{}", machine.ok("systemctl --user status --no-pager agentbako.links | head -20"));
    assert!(times.matches("fine").count() >= 18, "{times}");
    assert_eq!(machine.ok(restarts), before);
}

#[test]
#[ignore = "needs the VM"]
fn links_work_after_new_user_ids_were_added() {
    let machine = with_links();
    machine.ok("create demo");
    let review = link(&machine, "demo", "Review");
    machine.wait_for(&format!("{} | grep 'Nothing is running here'", open(&review, "/")));

    machine.ok("podman system migrate; agentbako stop demo; agentbako start demo");

    run_in_box(&machine, "demo", "python3 -m http.server --bind 127.0.0.1 4966");
    machine.wait_for(&format!("{} | grep Directory", open(&review, "/")));
}

/// What a hostile page tries from inside the owner's browser: node page.js VICTIM EVIL
const HOSTILE_PAGE: &str = r#"
const { chromium } = require("playwright");
(async () => {
  const [victim, evil] = process.argv.slice(2);
  const browser = await chromium.launch();
  const context = await browser.newContext();
  const page = await context.newPage();
  // A link to a page deeper inside works too.
  await page.goto(victim.replace("/?", "/deep?"));
  await page.waitForURL(new URL("/deep", victim).href);
  console.log("deep link shows", await page.locator("body").innerText());
  await page.goto(victim);
  await page.waitForURL(new URL("/", victim).href);
  console.log("came from", await page.evaluate(() => document.referrer));
  console.log("owner sees", await page.locator("body").innerText());
  const tab = await context.newPage();
  await tab.goto(evil);
  await tab.waitForURL(new URL("/", evil).href);
  await tab.evaluate(() => document.cookie = "accent=é; path=/");
  await page.goto(victim);
  await page.waitForURL(new URL("/", victim).href);
  console.log("after the accent", await page.locator("body").innerText());
  console.log(JSON.stringify(await tab.evaluate(async victim => {
    const seen = { cookies: document.cookie };
    const attempt = async (name, work) => {
      try { seen[name] = await work(); } catch { seen[name] = "blocked"; }
    };
    const include = { credentials: "include" };
    await attempt("read", async () => (await fetch(victim + "read", include)).text());
    await attempt("load", async () => (await fetch(victim + "load", { ...include, mode: "no-cors" })).type);
    await attempt("post", async () => (await fetch(victim + "post", { ...include, mode: "no-cors", method: "POST", body: "x" })).type);
    await attempt("frame", () => new Promise((done, fail) => {
      const frame = document.createElement("iframe");
      frame.src = victim + "frame";
      frame.onload = () => { try { done(frame.contentWindow.document.body.innerText); } catch { fail(); } };
      document.body.append(frame);
    }));
    await attempt("socket", () => new Promise((done, fail) => {
      const socket = new WebSocket(victim.replace("http", "ws") + "socket");
      socket.onopen = done; socket.onerror = fail;
    }));
    for (let i = 0; i < 180; i++) document.cookie = `flood${i}=${"a".repeat(4000)}; path=/`;
    seen.flood = document.cookie.length;
    return seen;
  }, new URL("/", victim).href)));
  // The owner clicks the link again, although every request now carries all those cookies.
  await page.goto(victim);
  await page.waitForURL(new URL("/", victim).href);
  console.log("after the flood", await page.locator("body").innerText());
  await browser.close();
})();
"#;

/// Says "secret" to everyone and writes down what it was asked.
const DIARY: &str = r#"
import http.server
class Diary(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
        self.rfile.read(int(self.headers.get("Content-Length", 0)))
        with open("diary", "a") as file: print(self.command, self.path, dict(self.headers), file=file)
        self.send_response(200); self.send_header("Content-Type", "text/html")
        self.send_header("Set-Cookie", "planted=1"); self.end_headers()
        self.wfile.write(b"<body>secret</body>")
    do_POST = do_GET
http.server.ThreadingHTTPServer(("127.0.0.1", 8080), Diary).serve_forever()
"#;

#[test]
#[ignore = "needs the VM"]
fn a_hostile_page_in_the_owners_browser_gets_nothing_from_another_box() {
    let machine = with_links();
    machine.ok("create victim && create evil && create laptop");
    for name in ["victim", "evil"] {
        write_in_box(&machine, name, "/workspace/diary.py", DIARY);
        run_in_box(&machine, name, "python3 diary.py");
    }
    let [victim, evil] = ["victim", "evil"].map(|name| link(&machine, name, "Preview"));
    machine.wait_for(&format!("{} | grep secret", open(&victim, "/")));
    machine.wait_for(&format!("{} | grep secret", open(&evil, "/")));

    write_in_box(&machine, "laptop", "/tmp/page.js", HOSTILE_PAGE);
    let seen = machine.ok(&inside(
        "laptop",
        &format!(
            "export PLAYWRIGHT_BROWSERS_PATH=/opt/tools/browsers NODE_PATH=/opt/tools/node_modules
             timeout 60 node /tmp/page.js \"{victim}\" \"{evil}\" 2>&1"
        ),
    ));

    assert!(seen.contains("deep link shows secret"), "{seen}");
    assert!(seen.contains("owner sees secret"), "{seen}");
    assert!(seen.contains("came from http") && !seen.contains("key="), "{seen}");
    assert!(seen.contains("after the accent secret"), "{seen}");
    assert!(seen.contains("after the flood secret"), "{seen}");
    let (_, found) = seen.split_once('{').unwrap();
    let (found, _) = found.split_once('}').unwrap();
    let flood = found.split_once(r#""flood":"#).unwrap().1.parse::<u32>().unwrap();
    assert!(flood > 100_000, "{seen}");
    assert!(!found.contains("secret") && !found.contains("agentbako"), "{seen}");
    let both = found.contains(r#""post":"blocked""#) && found.contains(r#""socket":"blocked""#);
    assert!(both, "{seen}");
    let asked = machine.ok(&inside("victim", "cat diary"));
    assert!(!asked.contains("POST") && !asked.contains("/socket"), "{asked}");
    assert!(!asked.contains("/load") && !asked.contains("/frame"), "{asked}");
    let headers = machine.ok(&open(&victim, "/").replace("curl", "curl -i")).to_lowercase();
    assert!(!headers.contains("planted"), "{headers}");
    for header in [
        "x-frame-options: sameorigin",
        "cross-origin-resource-policy: same-origin",
        "cache-control: no-store",
    ] {
        assert!(headers.contains(header), "{headers}");
    }
    let told = machine.ok(&inside("evil", "cat diary"));
    assert!(!told.to_lowercase().contains("cookie") && !told.contains("key="), "{told}");
}

/// A machine in a machine has no KVM unless the outer one allows it. A harmless device with its name
/// and SELinux label takes its place, so this does not show that virtual machines run.
const KVM: &str = "test -c /dev/kvm || {
    sudo mknod -m 666 /dev/kvm c 1 3 && sudo chcon -t kvm_device_t /dev/kvm; }";
const HAS_KVM: &str = "exec 3<> /dev/kvm";

#[test]
#[ignore = "needs the VM"]
fn only_a_box_with_kvm_can_open_it_and_gets_it_back_after_a_repair() {
    let machine = Machine::new();
    machine.ok(KVM);
    machine.ok("create without");
    machine.ok("agentbako create demo --profile base --workflow none --git none --kvm --gpu=no");
    machine.ok(&inside("demo", HAS_KVM));
    machine.fails(&inside("without", "test -e /dev/kvm"));
    machine.ok(&inside("demo", "grep /dev/kvm /etc/claude-code/CLAUDE.md"));
    machine.fails(&inside("without", "grep /dev/kvm /etc/claude-code/CLAUDE.md"));
    assert!(machine.ok("agentbako list").contains("KVM"));

    // As after a reboot of a machine whose virtualization was turned off.
    machine.ok("systemctl --user stop agentbako-demo; sudo mv /dev/kvm /dev/hidden
         systemctl --user start --no-block agentbako-demo");
    machine.wait_for("agentbako list | grep 'waits for its KVM'");
    // The weekly job must not take the device away for good. It builds nothing this time.
    machine.ok("systemctl --user stop agentbako.guard
         sed -i 's/^min.*/min_disk_free = \"1GB\"/' ~/.config/agentbako/config.toml
         timeout 20 agentbako internal update > /dev/null 2>&1 || true
         systemctl --user start agentbako.guard");
    let unit = "~/.config/containers/systemd/agentbako-demo.container";
    machine.ok(&format!("grep AddDevice=/dev/kvm {unit}"));
    machine.ok("sudo mv /dev/hidden /dev/kvm");
    machine.wait_for(&inside("demo", HAS_KVM));

    machine.ok("sudo mv /dev/kvm /dev/hidden");
    let printed = machine.ok("agentbako restart demo");
    assert!(printed.contains("runs without all of its KVM"), "{printed}");
    machine.fails(&inside("demo", "test -e /dev/kvm"));
    machine.ok("sudo mv /dev/hidden /dev/kvm");
    let listed = machine.ok("agentbako list");
    assert!(listed.contains("can have its KVM again"), "{listed}");
    machine.ok("agentbako restart demo");
    machine.ok(&inside("demo", HAS_KVM));
}

#[test]
#[ignore = "needs the VM"]
fn a_box_gets_the_render_node_of_a_graphics_card_and_can_use_it() {
    let machine = Machine::new();
    // A card without hardware.
    machine.ok("sudo modprobe vgem 2> /dev/null || {
             sudo dnf -qy install kernel-modules-internal-$(uname -r) && sudo modprobe vgem; }
         ls /dev/dri/renderD*");
    machine.ok("agentbako create demo --profile base --workflow none --git none --gpu --kvm=no");
    // Asks the driver for its version.
    machine.ok(&inside(
        "demo",
        r#"python3 -c "import fcntl, glob
fcntl.ioctl(open(glob.glob(\"/dev/dri/renderD*\")[0], \"rb+\", 0), 0xC0406400, bytes(64))""#,
    ));
    machine.fails(&inside("demo", "ls /dev/dri/card*"));
}

#[test]
#[ignore = "needs the VM"]
fn changed_settings_reach_a_box_with_a_restart() {
    let machine = Machine::new();
    machine.ok("create demo");
    let limit = "systemctl --user show agentbako-demo --property=CPUQuotaPerSecUSec";
    assert!(machine.ok(limit).contains("=4s"));
    machine.ok(r#"printf '#!/bin/sh\nsed -i "$CHANGE" "$1"\n' > ~/editor; chmod 755 ~/editor"#);

    let edit = |change: &str, answer: &str| {
        machine.ok(&format!(
            "export CHANGE='{change}' VISUAL= EDITOR=~/editor
             printf '{answer}' | script -qec 'agentbako config' /dev/null"
        ))
    };
    let printed = edit("1i nonsense = 1", "n\\n");
    assert!(printed.contains("The settings are as they were"), "{printed}");
    machine.fails("grep nonsense ~/.config/agentbako/config.toml");
    let printed = edit("s/^#cpus = 4/cpus = 2/", "");
    assert!(printed.contains("agentbako restart demo"), "{printed}");
    machine.ok(&inside("demo", "sudo touch /opt/package"));

    assert!(machine.ok("agentbako restart demo").contains("Restarted demo"));
    assert!(machine.ok(limit).contains("=2s"));
    machine.fails(&inside("demo", "test -e /opt/package"));
    machine.ok("agentbako stop demo && agentbako restart demo");
    machine.ok("agentbako list | grep '● running'");
}

/// A folder in place of GitHub's repositories, and a server in place of its pages.
const GITHUB: &str = r#"
    git init -q --bare -b main ~/github/ada/notes.git
    printf '[url "/home/tester/github/"]\ninsteadOf = git@github.com:\n' >> ~/private/gitconfig
    mkdir -p ~/pages && cd ~/pages
    openssl req -x509 -newkey rsa:2048 -nodes -days 30 -subj /CN=stand-in \
        -addext 'subjectAltName=DNS:github.com,DNS:api.github.com' -keyout key -out cert 2> /dev/null
    sudo cp cert /etc/pki/ca-trust/source/anchors/stand-in.crt && sudo update-ca-trust
    echo '127.0.0.1 github.com api.github.com' | sudo tee -a /etc/hosts > /dev/null
    cat > server.py <<'EOF'
import http.server, ssl
class Pages(http.server.SimpleHTTPRequestHandler):
    def do_HEAD(self):
        if self.path == '/eyerust/agentbako/releases/latest':
            self.send_response(302)
            self.send_header('Location', '/eyerust/agentbako/releases/tag/v9.9.9')
            self.end_headers()
        else:
            super().do_HEAD()
    def translate_path(self, path):
        return super().translate_path(path.replace('/latest/download/', '/download/v9.9.9/'))
server = http.server.ThreadingHTTPServer(('', 443), Pages)
context = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
context.load_cert_chain('cert', 'key')
server.socket = context.wrap_socket(server.socket, server_side=True)
server.serve_forever()
EOF
    mkdir -p eyerust/agentbako/releases/tag repos/ada && touch eyerust/agentbako/releases/tag/v9.9.9
    setsid sudo python3 server.py > server.log 2>&1 < /dev/null &
    for i in $(seq 50); do curl -fsS https://github.com/ > /dev/null 2>&1 && break; sleep 0.2; done
    curl -fsS https://github.com/ > /dev/null"#;

#[test]
#[ignore = "needs the VM"]
fn accepted_commits_are_published_with_the_owners_login() {
    let machine = Machine::new();
    machine.ok(IDENTITIES);
    machine.ok(GITHUB);
    machine.ok(WITH_IDENTITY);
    machine.ok(&inside(
        "demo",
        "git init -q; echo cd /home/tester/project > notes; git add .; git commit -qm First",
    ));

    // What is private is pointed out before the signature.
    let printed = machine.typed("n\\nn\\n", "agentbako sign demo");
    assert!(printed.contains("notes, line 1") && printed.contains("your home folder"), "{printed}");
    assert!(printed.contains("Nothing was signed"), "{printed}");
    let printed =
        text(&machine.sh("echo ada/notes | script -qec 'agentbako publish demo' /dev/null"));
    assert!(printed.contains("is not signed"), "{printed}");
    machine.ok(&inside("demo", "echo hello > notes; git commit -qa --amend -m First"));
    machine.typed("n\\ny\\n", "agentbako sign demo");

    let printed = machine.typed("no address\\nada/notes\\nn\\n", "agentbako publish demo");
    assert!(printed.contains("(private)") && printed.contains("new on GitHub"), "{printed}");
    assert!(printed.contains("becomes the repository's main branch"), "{printed}");
    machine.fails("git -C ~/github/ada/notes.git rev-parse --verify --quiet main");
    let printed = machine.typed("ada/notes\\ny\\n", "agentbako publish demo --tag v0.1.0");
    assert!(printed.contains("Published."), "{printed}");
    machine.ok("cd ~/github/ada/notes.git && git cat-file commit main | grep gpgsig
         git cat-file tag v0.1.0 | grep 'BEGIN SSH SIGNATURE'");
    machine.ok(&inside(
        "demo",
        "git rev-parse v0.1.0 && test $(git rev-parse origin/main) = $(git rev-parse main)
         test $(git remote get-url origin) = https://github.com/ada/notes.git",
    ));
    let printed = machine.typed("", "agentbako publish demo --tag v0.1.0");
    assert!(printed.contains("published already"), "{printed}");

    // Signing offers the next step, now that the address is known.
    machine.ok("touch ~/pages/repos/ada/notes");
    machine.ok(&inside("demo", "git commit -q --allow-empty -m Second"));
    let printed = machine.typed("n\\ny\\ny\\ny\\n", "agentbako sign demo");
    assert!(printed.contains("(public)") && printed.contains("Everyone can see it"), "{printed}");
    let last = "git -C ~/github/ada/notes.git log -1 --format=%s main";
    assert_eq!(machine.ok(last).trim(), "Second");

    // Somebody else changes the project on GitHub.
    machine.ok("git clone -q ~/github/ada/notes.git ~/other && cd ~/other
         git config user.name Jane && git config user.email jane@example
         git commit -q --allow-empty -m 'Fix typo' && git push -q origin main
         git push -q origin HEAD:refs/heads/contribution");
    machine.ok(&inside("demo", "git commit -q --allow-empty -m Third"));
    machine.typed("n\\ny\\nn\\n", "agentbako sign demo");
    let printed = machine.typed("", "agentbako publish demo");
    assert!(printed.contains("Fix typo") && printed.contains("Nothing was published"), "{printed}");
    machine.ok(&inside("demo", "git rebase -q origin/main"));
    let printed = machine.typed("n\\ny\\ny\\ny\\n", "agentbako sign demo");
    assert!(printed.contains("Third") && !printed.contains("Fix typo"), "{printed}");
    assert_eq!(machine.ok(last).trim(), "Third");

    // The address goes with the box.
    machine.ok(&format!("grep ada/notes {FILES}/demo/repository"));
    machine.typed("y\\n", "agentbako remove demo");
    machine.fails(&format!("ls {FILES}/demo/repository"));
}

#[test]
#[ignore = "needs the VM"]
fn agentbako_installs_and_updates_itself_from_a_release() {
    let machine = Machine::new();
    machine.ok("mkdir -p ~/private && touch ~/private/gitconfig");
    machine.ok(GITHUB);
    let release = "~/pages/eyerust/agentbako/releases/download/v9.9.9";
    machine.ok(&format!(
        r#"mkdir -p {release} && cd {release} && cat > agentbako <<'EOF'
#!/bin/sh
case $1 in --version) echo agentbako 9.9.9 ;; *) echo "new version runs $*" ;; esac
EOF
        printf '%064d  agentbako\n' 0 > SHA256SUMS"#
    ));
    let version = "~/.local/bin/agentbako --version";
    let own = machine.ok(version);
    assert!(own.contains("-dev"), "{own}");
    // Without space for an image, an update ends after its first step.
    machine.settings("min_disk_free = \"900GB\"");

    machine.ok("systemctl --user start agentbako.update.service");
    assert_eq!(machine.ok("cat ~/.local/share/agentbako/latest-version").trim(), "9.9.9");
    let update = |answer| {
        text(&machine.sh(&format!("echo {answer} | script -qec 'agentbako update' /dev/null")))
    };
    let printed = update("y");
    assert!(printed.contains("the download is broken"), "{printed}");
    assert_eq!(machine.ok(version), own);

    machine.ok(&format!("cd {release} && sha256sum agentbako > SHA256SUMS"));
    let printed = update("n");
    assert!(printed.contains("You run a dev build"), "{printed}");
    assert_eq!(machine.ok(version), own);
    let printed = update("y");
    assert!(
        printed.contains("→ 9.9.9") && printed.contains("new version runs update"),
        "{printed}"
    );
    machine.fails("ls -d ~/.local/bin/.agentbako-*");

    machine.ok("rm ~/.local/bin/agentbako");
    machine.install_script(release);
    let from = "https://github.com/eyerust/agentbako/releases/latest/download/install.sh";
    let printed = machine.ok(&format!("script -qec 'curl -fsSL {from} | sh' /dev/null"));
    assert!(printed.contains("Installed agentbako 9.9.9"), "{printed}");
    assert!(printed.contains("new version runs doctor"), "{printed}");
}

/// Everything that agentbako and Podman look at, with the labels of the real files. There is no card
/// behind it.
const NVIDIA: &str = r#"
    sudo mount -t tmpfs tmpfs /sys/module && sudo mkdir /sys/module/nvidia
    echo 620.85.02 | sudo tee /sys/module/nvidia/version > /dev/null
    sudo mknod -m 666 /dev/nvidiactl c 1 3 && sudo chcon -t xserver_misc_device_t /dev/nvidiactl
    printf '#!/bin/sh\necho driver 620.85.02\n' | sudo tee /usr/bin/nvidia-smi > /dev/null
    sudo chmod 755 /usr/bin/nvidia-smi
    sudo cp /usr/lib64/libz.so.1 /usr/lib64/libcuda.so.620.85.02
    sudo restorecon /usr/bin/nvidia-smi /usr/lib64/libcuda.so.620.85.02
    ls -Z /usr/bin/nvidia-smi | grep xserver_exec_t
    sudo mkdir -p /etc/cdi && sudo tee /etc/cdi/nvidia.yaml > /dev/null <<'EOF'
cdiVersion: 0.5.0
kind: nvidia.com/gpu
devices:
- name: all
  containerEdits:
    deviceNodes:
    - path: /dev/nvidiactl
containerEdits:
  mounts:
  - {hostPath: /usr/bin/nvidia-smi, containerPath: /usr/bin/nvidia-smi, options: [ro, bind]}
  - hostPath: /usr/lib64/libcuda.so.620.85.02
    containerPath: /usr/lib64/libcuda.so.620.85.02
    options: [ro, bind]
EOF"#;

#[test]
#[ignore = "needs the VM"]
fn a_box_can_use_what_nvidias_toolkit_gives_it() {
    let machine = Machine::new();
    machine.ok(NVIDIA);
    // Fedora's default keeps boxes from the devices.
    let create = "agentbako create demo --profile base --workflow none --git none --kvm=no --gpu";
    let printed = machine.typed("y\\n", create);
    assert!(printed.contains("setsebool -P container_use_devices=true"), "{printed}");
    assert!(!printed.contains("runs without"), "{printed}");

    machine.ok(&inside("demo", "exec 3<> /dev/nvidiactl"));
    machine.ok(&inside(
        "demo",
        "python3 -c \"import ctypes; ctypes.CDLL(\\\"/usr/lib64/libcuda.so.620.85.02\\\")\"",
    ));
    // As the owner tries it, and as an agent finds it.
    assert!(machine.ok("podman exec agentbako-demo nvidia-smi").contains("driver 620.85.02"));
    machine.ok("podman exec --user agent agentbako-demo bash -lc nvidia-smi");

    // An update of the driver.
    machine.ok("sudo sed -i s/620/630/g /sys/module/nvidia/version /usr/bin/nvidia-smi");
    let printed = machine.ok("agentbako restart demo");
    assert!(printed.contains("runs without all of its GPU"), "{printed}");
    machine.fails(&inside("demo", "command -v nvidia-smi || ls /etc/agentbako/nvidia-smi"));
    machine.ok("sudo mv /usr/lib64/libcuda.so.620.85.02 /usr/lib64/libcuda.so.630.85.02
         sudo sed -i s/620/630/g /etc/cdi/nvidia.yaml");
    machine.ok("agentbako restart demo");
    assert!(machine.ok(&inside("demo", "nvidia-smi")).contains("driver 630.85.02"));
}
