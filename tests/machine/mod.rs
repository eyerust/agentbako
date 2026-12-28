//! A disposable Fedora machine under QEMU. Preparing it takes minutes once. Afterwards every test
//! resumes its own copy of a saved running machine.

use std::{
    env, fs,
    io::{Read, Write},
    net::TcpListener,
    os::unix::net::UnixStream,
    path::{Path, PathBuf},
    process::{self, Child, Command, Output, Stdio},
    sync::Mutex,
    thread::sleep,
    time::{Duration, Instant},
};

const MIRROR: &str = "https://dl.fedoraproject.org/pub/fedora/linux/releases";

pub struct Machine {
    qemu: Child,
    disk: PathBuf,
    port: u16,
    cache: PathBuf,
    is_test: bool,
}

/// KVM where this user may use it, otherwise emulation, which is many times slower.
fn accelerator() -> &'static str {
    let kvm = fs::OpenOptions::new().read(true).write(true).open("/dev/kvm");
    if kvm.is_ok() { "kvm" } else { "tcg" }
}

/// Boxes share the host's kernel, whose version names the host's Fedora release.
fn fedora() -> String {
    env::var("AGENTBAKO_FEDORA").unwrap_or_else(|_| {
        let kernel = shell("uname -r");
        let release = kernel.split(".fc").nth(1).map(|rest| rest.split('.').next().unwrap());
        release.expect("not a Fedora kernel, so set AGENTBAKO_FEDORA").trim().to_owned()
    })
}

fn shell(script: &str) -> String {
    let output = Command::new("bash").args(["-euo", "pipefail", "-c", script]).output().unwrap();
    assert!(output.status.success(), "{script}\n{}", String::from_utf8_lossy(&output.stderr));
    String::from_utf8(output.stdout).unwrap()
}

impl Machine {
    /// A running machine with the current agentbako installed and its image built.
    pub fn new() -> Self {
        let cache =
            Path::new(&env::var("HOME").unwrap()).join(".cache/agentbako-vm").join(fedora());
        fs::create_dir_all(&cache).unwrap();
        let image = agentbako::image::recipe(agentbako::choices::Profile::Base);
        // A saved machine only resumes under the accelerator that ran it.
        let ready = cache.join(format!("ready-{image}-{}.qcow2", accelerator()));
        let disk = {
            // The first test prepares the machine while the others wait. If that fails, all fail.
            static MACHINES: Mutex<u32> = Mutex::new(0);
            let mut machines = MACHINES.lock().unwrap();
            if *machines == 0 {
                delete_abandoned(&cache);
            }
            if !ready.exists() {
                Self::prepare(&cache, &ready);
            }
            *machines += 1;
            cache.join(format!("test-{}-{machines}.qcow2", process::id()))
        };
        copy(&ready, &disk);
        let machine = Self::run(&cache, disk, true, &["-loadvm", "ready"]);
        // Its clock goes on from when it was saved. Package lists that are newer count as invalid.
        machine.ok(&format!("sudo date --set @{} > /dev/null", jiff::Timestamp::now().as_second()));
        machine.install();
        machine
    }

    fn prepare(cache: &Path, ready: &Path) {
        let base = cache.join("base.qcow2");
        if !base.exists() {
            Self::prepare_base(cache, &base);
        }
        eprintln!("building the box image in the machine");
        // Built in the base itself, so the next change to the image reuses the unchanged steps.
        let machine = Self::run(cache, base.clone(), false, &[]);
        machine.ok("rpm -q git-core less || sudo dnf -qy install git-core less");
        machine.install();
        println!("{}", machine.ok("create seed"));
        machine.typed("seed\\n", "agentbako remove seed --delete-workspace");
        // Earlier versions of the image, which would count as leftovers.
        machine.ok("podman image prune --force > /dev/null; podman image exists localhost/agentbako-base:newest");
        machine.shut_down();

        let disk = cache.join("preparing.qcow2");
        copy(&base, &disk);
        let machine = Self::run(cache, disk.clone(), false, &[]);
        machine.monitor("savevm ready");
        drop(machine);
        // Only the saved machine with the current image is of use, and each takes gigabytes.
        shell(&format!("rm -f '{0}'/ready-*.qcow2 '{0}'/*.sock", cache.display()));
        fs::rename(disk, ready).unwrap();
    }

    fn prepare_base(cache: &Path, base: &Path) {
        eprintln!("downloading and preparing Fedora {}", fedora());
        let folder = cache.display();
        shell(&format!(
            r#"cd {folder}
            url={MIRROR}/{release}/Cloud/x86_64/images
            list=$(curl -fsSL --retry 8 $url/)
            image=$(grep -oE 'Fedora-Cloud-Base-Generic-[^"<>]+x86_64\.qcow2' <<< "$list" | head -1)
            sums=$(grep -oE 'Fedora-Cloud-[^"<>]+-CHECKSUM' <<< "$list" | head -1)
            curl -fsSL --retry 8 --retry-all-errors -C - -o "$image" "$url/$image"
            curl -fsSL --retry 8 "$url/$sums" | grep "($image)" | sha256sum -c -
            [ -e key ] || ssh-keygen -q -t ed25519 -N '' -C agentbako-test -f key
            printf 'instance-id: test\nlocal-hostname: test\n' > meta-data
            cat > user-data <<EOF
#cloud-config
users:
  - name: tester
    sudo: ALL=(ALL) NOPASSWD:ALL
    shell: /bin/bash
    ssh_authorized_keys: ["$(cat key.pub)"]
EOF
            genisoimage -quiet -output seed.iso -volid cidata -joliet -rock user-data meta-data
            qemu-img convert -O qcow2 "$image" preparing.qcow2
            qemu-img resize -q preparing.qcow2 30G"#,
            release = fedora(),
        ));
        let disk = cache.join("preparing.qcow2");
        let seed = format!("file={folder}/seed.iso,if=virtio,format=raw,readonly=on");
        let machine = Self::run(cache, disk.clone(), false, &["-drive", &seed]);
        machine.ok("sudo cloud-init status --wait || true");
        machine.ok("sudo dnf -qy install podman util-linux-script >/dev/null");
        machine
            .ok("sudo usermod --add-subuids 1000000-2048575 --add-subgids 1000000-2048575 tester
             sudo loginctl enable-linger tester; sudo touch /etc/cloud/cloud-init.disabled; sync");
        machine.shut_down();
        fs::rename(disk, base).unwrap();
    }

    fn shut_down(mut self) {
        self.sh("sudo poweroff");
        self.qemu.wait().unwrap();
    }

    fn run(cache: &Path, disk: PathBuf, is_test: bool, extra: &[&str]) -> Self {
        let port = free_port();
        let qemu = Command::new("qemu-system-x86_64")
            .args(["-machine", "q35", "-accel", accelerator(), "-cpu", "max"])
            .args(["-smp", "4", "-m", "3072", "-display", "none"])
            .args(["-drive", &format!("file={},if=virtio", disk.display())])
            .args(["-netdev", &format!("user,id=net,hostfwd=tcp:127.0.0.1:{port}-:22")])
            .args(["-device", "virtio-net-pci,netdev=net", "-device", "virtio-rng-pci"])
            .args(["-monitor", &format!("unix:{}.sock,server,nowait", disk.display())])
            .args(extra)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::inherit())
            .spawn()
            .expect("QEMU is missing: just setup");
        let mut machine = Self { qemu, disk, port, cache: cache.into(), is_test };
        machine.wait_until_up();
        machine
    }

    fn wait_until_up(&mut self) {
        let started = Instant::now();
        while !self.sh("systemctl --user is-active default.target").status.success() {
            assert!(started.elapsed() < Duration::from_secs(300), "the machine did not come up");
            assert!(self.qemu.try_wait().unwrap().is_none(), "QEMU ended early");
            sleep(Duration::from_millis(500));
        }
    }

    fn install(&self) {
        let binary = fs::File::open(env!("CARGO_BIN_EXE_agentbako")).unwrap();
        let install = "install -Dm 755 /dev/stdin ~/.local/bin/agentbako";
        assert!(self.ssh(install).stdin(binary).status().unwrap().success());
        // The machine's disk is smaller than the space that is normally kept free.
        self.settings("min_disk_free = \"2GB\"");
        self.typed("y\\n", "agentbako doctor");
        // Most tests do not care about the choices.
        self.ok("cat > ~/.local/bin/create <<'EOF'
#!/bin/sh
exec agentbako create \"$@\" --profile base --workflow software --git none --kvm=no --gpu=no
EOF
chmod 755 ~/.local/bin/create");
    }

    pub fn install_script(&self, folder: &str) {
        let script = fs::File::open("install.sh").unwrap();
        let copy = self.ssh(&format!("cat > {folder}/install.sh")).stdin(script).status();
        assert!(copy.unwrap().success());
    }

    pub fn settings(&self, text: &str) {
        self.ok(&format!(
            "mkdir -p ~/.config/agentbako; echo '{text}' > ~/.config/agentbako/config.toml"
        ));
    }

    /// Cuts the power without warning and boots again.
    pub fn cut_power(&mut self) {
        self.qemu.kill().unwrap();
        self.qemu.wait().unwrap();
        let mut booted = Self::run(&self.cache, self.disk.clone(), false, &[]);
        std::mem::swap(&mut self.qemu, &mut booted.qemu);
        self.port = booted.port;
    }

    fn ssh(&self, script: &str) -> Command {
        let mut command = Command::new("ssh");
        command
            .arg("-i")
            .arg(self.cache.join("key"))
            .args(["-p", &self.port.to_string(), "-o", "StrictHostKeyChecking=no"])
            .args(["-o", "UserKnownHostsFile=/dev/null", "-o", "LogLevel=ERROR"])
            .args(["-o", "ConnectTimeout=5", "tester@127.0.0.1", script]);
        command
    }

    pub fn sh(&self, script: &str) -> Output {
        self.ssh(script).stdin(Stdio::null()).output().unwrap()
    }

    /// Runs a script that must succeed and returns everything it printed.
    pub fn ok(&self, script: &str) -> String {
        let output = self.sh(script);
        assert!(output.status.success(), "{script}\n{}", text(&output));
        text(&output)
    }

    /// Runs a script that must fail and returns everything it printed.
    pub fn fails(&self, script: &str) -> String {
        let output = self.sh(script);
        assert!(!output.status.success(), "should have failed: {script}\n{}", text(&output));
        text(&output)
    }

    /// Runs a command in a terminal, typing `input`.
    pub fn typed(&self, input: &str, command: &str) -> String {
        self.ok(&format!("printf '{input}' | NO_COLOR=1 script -qec '{command}' /dev/null"))
    }

    pub fn wait_for(&self, script: &str) {
        let started = Instant::now();
        while !self.sh(script).status.success() {
            assert!(started.elapsed() < Duration::from_secs(90), "never succeeded: {script}");
            sleep(Duration::from_millis(500));
        }
    }

    fn monitor(&self, command: &str) {
        let mut socket = UnixStream::connect(format!("{}.sock", self.disk.display())).unwrap();
        socket.write_all(format!("{command}\n").as_bytes()).unwrap();
        // The prompt returns once before the command and once after it.
        let (mut seen, mut buffer) = (String::new(), [0; 4096]);
        while seen.matches("(qemu) ").count() < 2 {
            match socket.read(&mut buffer) {
                Ok(0) | Err(_) => break,
                Ok(count) => seen.push_str(&String::from_utf8_lossy(&buffer[..count])),
            }
        }
        assert!(!seen.contains("Error"), "{seen}");
    }
}

impl Drop for Machine {
    fn drop(&mut self) {
        let _ = self.qemu.kill();
        let _ = self.qemu.wait();
        if self.is_test {
            let _ = fs::remove_file(format!("{}.sock", self.disk.display()));
            let _ = fs::remove_file(&self.disk);
        }
    }
}

pub fn text(output: &Output) -> String {
    let both = [output.stdout.as_slice(), &output.stderr].concat();
    String::from_utf8_lossy(&both).into_owned()
}

fn free_port() -> u16 {
    TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port()
}

/// Copies of a test run that was killed. Their names say which process they belonged to.
fn delete_abandoned(cache: &Path) {
    for entry in fs::read_dir(cache).unwrap() {
        let path = entry.unwrap().path();
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        let owner = name.strip_prefix("test-").and_then(|rest| rest.split('-').next());
        if owner.is_some_and(|id| !Path::new("/proc").join(id).exists()) {
            fs::remove_file(path).unwrap();
        }
    }
}

fn copy(from: &Path, to: &Path) {
    shell(&format!("cp --reflink=auto {} {}", from.display(), to.display()));
}
