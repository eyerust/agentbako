use std::{
    collections::BTreeSet,
    env,
    fs::{self, File, Permissions},
    hash::{DefaultHasher, Hash, Hasher},
    os::unix::{fs::PermissionsExt, process::ExitStatusExt},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::Instant,
};

use anyhow::{Context, bail};
use clap::ValueEnum;

use crate::{
    agent::Agent,
    choices::Profile,
    config::Places,
    podman::{Undoable, check_interrupt, end_of, lock_file, run, write, write_readable},
    ui,
};

macro_rules! files {
    ($folder:literal: $($path:literal)*) => {
        &[$(($path, include_str!(concat!("../", $folder, "/", $path)))),*]
    };
}

const BASE: &[(&str, &str)] = files! {
    "image":
    "Containerfile"
    "agentbako-links"
    "agentbako-links.service"
    "agentbako-remote"
    "agentbako-remote@.service"
    "agentbako-services"
    "agentbako-services.service"
    "agentbako-services.target"
    "codex.toml"
    "systemd.conf"
    "tmpfiles.conf"
    "home/antigravity-onboarding.json"
    "home/antigravity-project.json"
    "home/antigravity-settings.json"
    "home/claude-settings.json"
    "home/claude.json"
    "tools/browser.json"
    "tools/npmrc"
    "tools/package-lock.json"
    "tools/package.json"
    "tools/playwright-cli"
};

const GTK: &[(&str, &str)] = files! {
    "profiles/gtk":
    "Containerfile"
    "bwrap"
    "gnome-defaults"
    "run-broadway"
    "with-display"
    "without-gpu"
};

/// What a profile adds to the base image.
fn added_files(profile: Profile) -> Option<&'static [(&'static str, &'static str)]> {
    match profile {
        Profile::Base => None,
        Profile::Gtk => Some(GTK),
    }
}

/// Stores the recipe in an image.
const LABEL: &str = "agentbako.recipe";

const UBUNTU: &str = "docker.io/library/ubuntu:26.04";
/// Containers and images with a dot in their name are ours and cannot belong to a box.
const BASE_OF_BASE: &str = "localhost/agentbako.ubuntu";
/// Holds the processes of a build.
const BUILD: &str = "agentbako.build.scope";
/// Holds the container of a build's current step. The runtime names it after the slice, so the next
/// build cannot start a container while this one exists.
const STEP: &str = "agentbako.slice.scope";
/// A container.
const VERSIONS: &str = "agentbako.versions";

/// Boxes name this one, so every start uses the newest image of their profile.
pub fn newest(profile: Profile) -> String {
    format!("localhost/agentbako-{profile}:newest")
}

/// What `<agent> --version` says in the newest image. Empty if there is no image yet.
pub fn agent_versions() -> anyhow::Result<Vec<(Agent, String)>> {
    if label(Profile::Base)?.is_none() {
        return Ok(Vec::new());
    }
    let _undoable = Undoable::begin();
    let commands =
        Agent::ALL.map(|agent| format!("{} --version | head -1", agent.login_command()[0]));
    let run_once =
        ["run", "--rm", "--replace", "--name", VERSIONS, "--network=none", &newest(Profile::Base)];
    let printed =
        run(Command::new("podman").args(run_once).args(["sh", "-c", &commands.join("; ")]))?;
    let version = |line: &str| {
        let mut words = line.split_whitespace();
        words.find(|it| it.starts_with(|c: char| c.is_numeric())).unwrap_or("unknown").to_owned()
    };
    Ok(Agent::ALL.into_iter().zip(printed.lines().map(version)).collect())
}

/// Deletes images that a newer one replaced and no box uses, those of profiles that no box has,
/// and what a killed build left.
pub fn delete_unused(profiles_in_use: &[Profile]) -> anyhow::Result<()> {
    let _lock = lock_builds()?;
    delete_leftovers()?;
    for profile in Profile::value_variants() {
        if !profiles_in_use.contains(profile) && exists(&newest(*profile))? {
            run(Command::new("podman").args(["image", "rm", &newest(*profile)]))?;
        }
    }
    let filter = format!("label={LABEL}");
    run(Command::new("podman").args(["image", "prune", "--force", "--filter", &filter])).map(drop)
}

/// What a build starts from has a name of its own, and Podman names containers after it. So this
/// finds everything of ours and nothing of anybody else's.
fn delete_leftovers() -> anyhow::Result<()> {
    // Podman goes on if only agentbako was killed. This fails harmlessly if it did not.
    let _ = run(Command::new("systemctl").args(["--user", "stop", BUILD]));
    // The step can outlive Podman. Its first process ignores the polite signal of `stop`.
    for action in [&["kill", "--signal=KILL"][..], &["stop"], &["reset-failed"]] {
        let _ = run(Command::new("systemctl").arg("--user").args(action).arg(STEP));
    }
    let list = ["ps", "--all", "--external", "--format", "{{.Names}}"];
    let containers = run(Command::new("podman").args(list))?;
    let is_ours = |it: &&str| it.starts_with("agentbako.") && it.contains("-working-container");
    let ours: Vec<_> = containers.lines().filter(is_ours).collect();
    if !ours.is_empty() {
        run(Command::new("podman").args(["rm", "--force"]).args(ours))?;
    }
    run(Command::new("podman").args(["rm", "--force", "--ignore", VERSIONS]))?;
    give_back_ubuntu()?;
    let finished = Profile::value_variants().iter().map(|it| finished(*it));
    for name in finished.chain([BASE_OF_BASE.to_owned()]) {
        if exists(&name)? {
            run(Command::new("podman").args(["image", "rm", &name]))?;
        }
    }
    Ok(())
}

/// Lets the name mean again what it did before a build. The downloaded image itself goes with its
/// last name.
fn give_back_ubuntu() -> anyhow::Result<()> {
    let file = owners_ubuntu()?;
    if !file.exists() {
        return Ok(());
    }
    let owners = fs::read_to_string(&file)?;
    if !owners.is_empty() {
        run(Command::new("podman").args(["tag", &owners, UBUNTU]))?;
    } else if exists(UBUNTU)? {
        run(Command::new("podman").args(["image", "rm", UBUNTU]))?;
    }
    Ok(fs::remove_file(file)?)
}

/// Exists while a build uses the name. It holds the owner's image, or nothing if there was none.
fn owners_ubuntu() -> anyhow::Result<PathBuf> {
    let folder = Places::find()?.data.join("agentbako");
    fs::create_dir_all(&folder)?;
    Ok(folder.join("owners-ubuntu"))
}

fn id_of(image: &str) -> anyhow::Result<String> {
    let id = ["image", "inspect", "--format", "{{.Id}}", image];
    Ok(run(Command::new("podman").args(id))?.trim().to_owned())
}

/// Leftovers can only be told from a build in progress if there is never more than one.
fn lock_builds() -> anyhow::Result<File> {
    let folder = env::var_os("XDG_RUNTIME_DIR").context("XDG_RUNTIME_DIR is not set")?;
    lock_file(&Path::new(&folder).join("agentbako-build.lock"), "Waiting for another image build")
}

fn exists(image: &str) -> anyhow::Result<bool> {
    match Command::new("podman").args(["image", "exists", image]).status()?.code() {
        Some(0) => Ok(true),
        Some(1) => Ok(false),
        _ => bail!("could not look for the image {image}"),
    }
}

/// The recipe of a profile's newest image.
fn label(profile: Profile) -> anyhow::Result<Option<String>> {
    let image = newest(profile);
    if !exists(&image)? {
        return Ok(None);
    }
    let format = format!("{{{{index .Labels \"{LABEL}\"}}}}");
    let label =
        run(Command::new("podman").args(["image", "inspect", "--format", &format, &image]))?;
    Ok(Some(label.trim().to_owned()))
}

/// Identifies the files an image was built from. It is stored in the image as a label.
pub fn recipe(profile: Profile) -> String {
    let mut hasher = DefaultHasher::new();
    BASE.hash(&mut hasher);
    if let Some(files) = added_files(profile) {
        files.hash(&mut hasher);
    }
    format!("{:016x}", hasher.finish())
}

/// What has to be built before a box with this profile can start: images from another version of
/// agentbako, and those that contain an older base than the current one.
pub fn outdated(profile: Profile) -> anyhow::Result<Vec<Profile>> {
    let mut outdated = Vec::new();
    for it in BTreeSet::from([Profile::Base, profile]) {
        if label(it)? != Some(recipe(it)) || !contains_newest_base(it)? {
            outdated.push(it);
        }
    }
    Ok(outdated)
}

pub fn contains_newest_base(profile: Profile) -> anyhow::Result<bool> {
    let layers = |profile| {
        let format = "{{range .RootFS.Layers}}{{.}} {{end}}";
        run(Command::new("podman").args(["image", "inspect", "--format", format, &newest(profile)]))
    };
    Ok(exists(&newest(Profile::Base))?
        && layers(profile)?.trim().starts_with(layers(Profile::Base)?.trim()))
}

/// Builds with the newest agents and system packages. If anything fails, boxes keep the previous
/// images of all profiles.
pub fn rebuild(profiles: &[Profile]) -> anyhow::Result<()> {
    let _undoable = Undoable::begin();
    let _lock = lock_builds()?;
    check_interrupt()?;
    let started = Instant::now();
    let spinner = ui::spinner("Building the image for boxes (takes a few minutes)");
    let built = delete_leftovers().and_then(|()| build(profiles));
    let cleaned = delete_leftovers();
    spinner.finish_and_clear();
    built.context("could not build the image for boxes")?;
    if let Err(error) = cleaned {
        ui::note(format!("The image is ready, but cleaning up failed: {error:#}"));
    }
    ui::done(format!("Built the image for boxes in {}", ui::duration(started.elapsed())));
    Ok(())
}

fn build(profiles: &[Profile]) -> anyhow::Result<()> {
    if profiles.contains(&Profile::Base) {
        build_from_newest_ubuntu()?;
    }
    for profile in profiles {
        if let Some(files) = added_files(*profile) {
            // The one just finished, or else the newest.
            let base = finished(Profile::Base);
            if !exists(&base)? {
                run(Command::new("podman").args(["tag", &newest(Profile::Base), &base]))?;
            }
            // One layer, which shares the rest with the base image.
            build_files(*profile, files, &base, "--squash")?;
        }
    }
    check_interrupt()?;
    for profile in profiles {
        run(Command::new("podman").args(["tag", &finished(*profile), &newest(*profile)]))?;
    }
    Ok(())
}

/// Boxes do not see an image until all of them are finished. `delete_leftovers` removes this name.
fn finished(profile: Profile) -> String {
    format!("localhost/agentbako.{profile}")
}

fn build_from_newest_ubuntu() -> anyhow::Result<()> {
    // Podman gives what it downloads a name that may already be the owner's.
    let owners = if exists(UBUNTU)? { id_of(UBUNTU)? } else { String::new() };
    write(&owners_ubuntu()?, &owners)?;
    among_boxes(&["pull", "--quiet", UBUNTU])?;
    run(Command::new("podman").args(["tag", UBUNTU, BASE_OF_BASE]))?;
    give_back_ubuntu()?;
    // One layer without Ubuntu in it, so nothing else has to stay.
    build_files(Profile::Base, BASE, BASE_OF_BASE, "--squash-all")
}

fn build_files(
    profile: Profile,
    files: &[(&str, &str)],
    from: &str,
    squash: &str,
) -> anyhow::Result<()> {
    let context = tempfile::tempdir()?;
    for (path, text) in files {
        // They keep their permissions in the image, whatever the owner's umask says.
        let path = context.path().join(path);
        let folder = path.parent().context("a file needs a folder")?;
        fs::create_dir_all(folder)?;
        fs::set_permissions(folder, Permissions::from_mode(0o755))?;
        write_readable(&path, text)?;
    }
    let label = format!("{LABEL}={}", recipe(profile));
    let folder = context.path().to_str().context("the folder's name is not valid text")?;
    let options = [squash, "--no-cache", "--pull=never", "--from", from];
    let tag = finished(profile);
    let names = ["--cgroup-parent=agentbako.slice", "--tag", &tag, "--label", &label, folder];
    among_boxes(&[&["build"], &options[..], &names[..]].concat())
}

/// Runs Podman where it has to share memory with the boxes, and is stopped with them.
fn among_boxes(arguments: &[&str]) -> anyhow::Result<()> {
    check_interrupt()?;
    let output = Command::new("systemd-run")
        .args(["--user", "--scope", "--quiet", "--collect", "--slice=agentbako.slice"])
        .arg(format!("--unit={BUILD}"))
        // Like the boxes, or the kernel would rather kill one of them.
        .args(["choom", "--adjust=500", "--", "podman"])
        .args(arguments)
        .stdin(Stdio::null())
        .output()?;
    if output.status.success() {
        return Ok(());
    }
    // Ctrl+C also reached Podman.
    check_interrupt()?;
    if output.status.signal() == Some(9) {
        bail!("it was stopped, because memory or disk space ran out");
    }
    bail!("{}", end_of(&output.stderr))
}
