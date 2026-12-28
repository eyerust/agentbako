//! New versions of agentbako itself.

use std::{
    fmt,
    fs::{self, Permissions},
    os::unix::fs::PermissionsExt,
    path::Path,
    process::Command,
    str::FromStr,
    sync::LazyLock,
};

use anyhow::{Context, ensure};

use crate::{
    config::Places,
    podman::{read, run, write},
};

const RELEASES: &str = "https://github.com/eyerust/agentbako/releases";
const PROGRAM: &str = "agentbako";
const SUMS: &str = "SHA256SUMS";

/// Set by the release build on GitHub only.
const IS_RELEASE: bool = option_env!("AGENTBAKO_RELEASE").is_some();
/// Set by `just build`.
const COMMIT: Option<&str> = option_env!("AGENTBAKO_COMMIT");

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Version {
    pub major: u32,
    pub minor: u32,
    pub patch: u32,
}

/// The running program.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Build {
    pub version: Version,
    /// Built from commits that are not released, or not even signed.
    pub is_dev: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Offer {
    /// Nothing to do.
    None,
    /// `agentbako update` installs it, and `list` mentions it.
    Newer(Version),
    /// Back from a dev build, also to an older version. Only after asking.
    LeaveDev(Version),
}

pub fn offer(own: Build, latest: Version) -> Offer {
    match own {
        Build { is_dev: true, .. } => Offer::LeaveDev(latest),
        Build { version, .. } if version < latest => Offer::Newer(latest),
        _ => Offer::None,
    }
}

impl Build {
    pub fn own() -> anyhow::Result<Self> {
        Ok(Self { version: env!("CARGO_PKG_VERSION").parse()?, is_dev: !IS_RELEASE })
    }
}

/// `0.2.0`, or `0.2.0-dev (3f9c2ab71e)`
pub fn title() -> &'static str {
    static TITLE: LazyLock<String> = LazyLock::new(|| {
        let version = env!("CARGO_PKG_VERSION");
        match (IS_RELEASE, COMMIT) {
            (true, _) => version.to_owned(),
            (false, Some(commit)) => format!("{version}-dev ({commit})"),
            (false, None) => format!("{version}-dev"),
        }
    });
    &TITLE
}

/// None if there is no release yet.
pub fn latest() -> anyhow::Result<Option<Version>> {
    // An answer without a release also counts: the repository may not be public yet.
    let mut curl = curl("30");
    curl.args(["--head", "--output", "/dev/null", "--write-out", "%{http_code} %{url_effective}"]);
    let answer = run(curl.arg(format!("{RELEASES}/latest")))?;
    let (status, address) = answer.trim().split_once(' ').context("curl printed no address")?;
    ensure!(["200", "404"].contains(&status), "GitHub answered with error {status}");
    // It leads to the newest release, or to the empty list.
    let tag = address.rsplit_once("/tag/").map(|(_, tag)| tag);
    let Some(tag) = tag else { return Ok(None) };
    let version: Version = tag.parse()?;
    ensure!(tag == format!("v{version}"), "the newest release has an unusual name: {tag}");
    Ok(Some(version))
}

/// Looked up every week. `list` never asks the network.
pub fn last_seen(places: &Places) -> Option<Version> {
    read(&places.data.join("agentbako/latest-version")).ok()??.trim().parse().ok()
}

pub fn remember(places: &Places, version: Version) -> anyhow::Result<()> {
    write(&places.data.join("agentbako/latest-version"), &version.to_string())
}

/// Downloads next to `program`, checks the sum and that the file runs and reports this version.
/// Only then does it take the place of the old one, in one step. The sum finds a broken download.
/// It comes from the same place, so it proves nothing about who made the file.
pub fn install(version: Version, program: &Path) -> anyhow::Result<()> {
    let folder = program.parent().context("a program needs a folder")?;
    fs::create_dir_all(folder)?;
    let downloads = tempfile::Builder::new().prefix(".agentbako-").tempdir_in(folder)?;
    for file in [PROGRAM, SUMS] {
        let mut curl = curl("600");
        curl.arg("--fail").arg("--output").arg(downloads.path().join(file));
        run(curl.arg(format!("{RELEASES}/download/v{version}/{file}")))
            .context("could not download it")?;
    }
    run(Command::new("sha256sum")
        .args(["--check", "--strict", "--quiet", SUMS])
        .current_dir(downloads.path()))
    .context("the download is broken")?;
    let new = downloads.path().join(PROGRAM);
    fs::set_permissions(&new, Permissions::from_mode(0o755))?;
    let printed =
        run(Command::new(&new).arg("--version")).context("the new version does not run")?;
    ensure!(
        printed.trim() == format!("agentbako {version}"),
        "the download calls itself {}, not {version}",
        printed.trim()
    );
    fs::File::open(&new)?.sync_all()?;
    Ok(fs::rename(&new, program)?)
}

/// Without the owner's settings for it.
fn curl(seconds: &str) -> Command {
    let mut curl = Command::new("curl");
    curl.args(["--disable", "--silent", "--show-error", "--location"]);
    curl.args(["--proto", "=https", "--retry", "3", "--connect-timeout", "15"]);
    curl.args(["--max-time", seconds]);
    curl
}

impl fmt::Display for Version {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}.{}", self.major, self.minor, self.patch)
    }
}

impl FromStr for Version {
    type Err = anyhow::Error;
    /// With or without a `v`.
    fn from_str(text: &str) -> anyhow::Result<Self> {
        let numbers: Vec<_> = text.strip_prefix('v').unwrap_or(text).split('.').collect();
        let [major, minor, patch] = numbers[..] else {
            anyhow::bail!("{text:?} is not a version");
        };
        let number = |it: &str| it.parse().with_context(|| format!("{text:?} is not a version"));
        Ok(Self { major: number(major)?, minor: number(minor)?, patch: number(patch)? })
    }
}
