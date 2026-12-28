//! The owner's side of GitHub. Everything here runs on the host with the owner's own Git login.
//! Boxes never see it.

use std::{fmt, process::Command, str::FromStr};

use anyhow::{Context, ensure};

/// Kept on the host, out of the box's reach: it decides where the owner's login pushes to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Repository {
    pub owner: String,
    pub name: String,
    login: Login,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Login {
    /// For `owner/name` and `git@github.com:…`
    Ssh,
    /// For `https://github.com/…`, with the owner's credential helper.
    Https,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Visibility {
    Public,
    Private,
    /// GitHub did not say. Treated like a public one.
    Unknown,
}

impl Repository {
    /// The owner's `insteadOf` rules apply on top.
    pub fn url(&self) -> String {
        match self.login {
            Login::Ssh => format!("git@github.com:{}/{}.git", self.owner, self.name),
            Login::Https => format!("{self}.git"),
        }
    }

    /// `owner/name` in lowercase, since GitHub ignores case.
    pub fn id(&self) -> String {
        format!("{}/{}", self.owner, self.name).to_ascii_lowercase()
    }

    /// Asked without a login, so GitHub only knows public ones.
    pub fn visibility(&self) -> Visibility {
        let mut curl = Command::new("curl");
        curl.args(["--disable", "--silent", "--location", "--proto", "=https", "--max-time", "15"]);
        curl.args(["--output", "/dev/null", "--write-out", "%{http_code}"]);
        curl.arg(format!("https://api.github.com/repos/{}/{}", self.owner, self.name));
        match curl.output().map(|it| it.stdout).as_deref() {
            Ok(b"200") => Visibility::Public,
            Ok(b"404") => Visibility::Private,
            _ => Visibility::Unknown,
        }
    }
}

/// The address of its page.
impl fmt::Display for Repository {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "https://github.com/{}/{}", self.owner, self.name)
    }
}

impl FromStr for Repository {
    type Err = anyhow::Error;
    /// Only on github.com, and only characters that GitHub allows in names.
    fn from_str(text: &str) -> anyhow::Result<Self> {
        let text = text.trim();
        let ssh = ["git@github.com:", "ssh://git@github.com/"];
        let (path, login) = match text.strip_prefix("https://github.com/") {
            Some(path) => (path, Login::Https),
            None => (ssh.iter().find_map(|it| text.strip_prefix(it)).unwrap_or(text), Login::Ssh),
        };
        let path = path.trim_end_matches('/');
        let path = path.strip_suffix(".git").unwrap_or(path);
        let (owner, name) =
            path.split_once('/').context("write it as owner/name or as its address on GitHub")?;
        let is_plain = |it: &str, more: &str| {
            it.chars().all(|c| c.is_ascii_alphanumeric() || more.contains(c))
        };
        ensure!(
            !owner.is_empty() && !owner.starts_with('-') && is_plain(owner, "-_"),
            "{owner:?} is not the name of a GitHub account"
        );
        ensure!(
            !["", ".", ".."].contains(&name) && is_plain(name, "-_."),
            "{name:?} is not the name of a GitHub repository"
        );
        Ok(Self { owner: owner.into(), name: name.into(), login })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_way_to_write_an_address_leads_to_the_same_repository() {
        for (text, url) in [
            ("ada/notes", "git@github.com:ada/notes.git"),
            ("git@github.com:ada/notes.git", "git@github.com:ada/notes.git"),
            ("https://github.com/ada/notes/", "https://github.com/ada/notes.git"),
        ] {
            let it: Repository = text.parse().unwrap();
            assert_eq!((it.url().as_str(), it.id().as_str()), (url, "ada/notes"));
            assert_eq!(it.url().parse::<Repository>().unwrap(), it);
        }
        for text in ["notes", "https://example.com/ada/notes", "ada/notes/issues", "-o/x", "a/.."] {
            assert!(text.parse::<Repository>().is_err(), "{text}");
        }
    }
}
