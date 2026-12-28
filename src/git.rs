//! Git identities from the owner's own configuration files. Only this module reads them.

use std::{
    env,
    fs::{self, File},
    path::{Path, PathBuf},
    process::Command,
};

use anyhow::{Context, bail, ensure};

use crate::{name::BoxName, sign::visible};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Identity {
    pub name: String,
    pub email: String,
}

/// What one of the owner's files leads to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Owner {
    pub file: PathBuf,
    pub identity: Identity,
    /// Stays on the host.
    pub key: Option<Key>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Key {
    /// As in `gpg.format`: `openpgp`, `ssh` or `x509`.
    pub format: String,
    /// As in `user.signingkey`.
    pub key: String,
    /// What signs in place of Git's default, as in `gpg.ssh.program`.
    pub program: Option<String>,
}

impl Key {
    /// `key` is the public key itself, or a file that holds either half. Without the comment, which
    /// often names the owner's computer. None if it is no SSH key or cannot be read.
    pub fn public_ssh(&self) -> Option<String> {
        if self.format != "ssh" {
            return None;
        }
        let key_in = |text: &str| {
            let mut words = text.split_whitespace();
            let (kind, data) = (words.next()?, words.next()?);
            let is_key = ["ssh-", "ecdsa-", "sk-"].iter().any(|it| kind.starts_with(it));
            is_key.then(|| format!("{kind} {data}"))
        };
        let literal = self.key.strip_prefix("key::").unwrap_or(&self.key);
        if let Some(key) = key_in(literal) {
            return Some(key);
        }
        let path = match self.key.strip_prefix("~/") {
            Some(rest) => PathBuf::from(env::var_os("HOME")?).join(rest),
            None => self.key.clone().into(),
        };
        let public = if path.extension().is_some_and(|it| it == "pub") {
            path
        } else {
            let mut name = path.into_os_string();
            name.push(".pub");
            name.into()
        };
        // Never the private half, even if it was named by mistake.
        key_in(fs::read_to_string(public).ok()?.lines().next()?)
    }
}

/// Runs outside any repository and without what a surrounding Git command may have set, so that
/// the folder agentbako is called from never decides which `includeIf` applies.
pub fn command() -> Command {
    let mut git = Command::new("git");
    for (variable, _) in env::vars_os() {
        let is_git = variable.to_str().is_some_and(|it| it.starts_with("GIT_"));
        // These two choose the owner's configuration, not a repository.
        let is_kept = variable == "GIT_CONFIG_GLOBAL" || variable == "GIT_CONFIG_NOSYSTEM";
        if is_git && !is_kept {
            git.env_remove(variable);
        }
    }
    git.current_dir("/");
    git
}

/// The global configuration and every file it includes, each once, if it leads to an identity.
pub fn find_owners(home: &Path) -> anyhow::Result<Vec<Owner>> {
    let mut files: Vec<_> =
        [".gitconfig", ".config/git/config"].map(|it| home.join(it)).into_iter().collect();
    files.retain(|it| it.is_file());
    let mut next = 0;
    // A file may include others. Each is looked at once, so two that include each other are fine.
    while let Some(file) = files.get(next).cloned() {
        // A mistake in one file must not hide the others.
        for included in includes(&file, home).unwrap_or_default() {
            if included.is_file() && !files.contains(&included) {
                files.push(included);
            }
        }
        next += 1;
    }
    Ok(files.iter().filter_map(|it| read(it).ok()).collect())
}

fn includes(file: &Path, home: &Path) -> anyhow::Result<Vec<PathBuf>> {
    let mut git = command();
    git.args(["config", "--file"]).arg(file);
    git.args(["--null", "--get-regexp", r"^include(if\..*)?\.path$"]);
    let folder = file.parent().context("a file needs a folder")?;
    let found = get(&mut git)?.unwrap_or_default();
    let paths = found.split('\0').filter_map(|entry| Some(entry.split_once('\n')?.1));
    Ok(paths
        .map(|path| match path.strip_prefix("~/") {
            Some(rest) => home.join(rest),
            None => folder.join(path),
        })
        .collect())
}

/// Values that the file lacks come from the global configuration, as in Git itself. It has to say
/// something about the identity, though: one that was emptied by accident must not turn into the
/// global identity.
pub fn read(file: &Path) -> anyhow::Result<Owner> {
    // Git treats a missing file like an empty one.
    File::open(file).with_context(|| format!("could not read {}", file.display()))?;
    let own = |key: &str| {
        get(command().args(["config", "--includes", "--file"]).arg(file).args(["--get", key]))
    };
    let value = |key: &str| -> anyhow::Result<Option<String>> {
        let value = match own(key)? {
            Some(value) => Some(value),
            None => get(command().args(["config", "--includes", "--get", key]))?,
        };
        Ok(value.map(|it| it.trim().to_owned()).filter(|it| !it.is_empty()))
    };
    let mut says_something = false;
    for key in ["user.name", "user.email", "user.signingkey"] {
        says_something |= own(key)?.is_some();
    }
    ensure!(says_something, "{} contains no Git identity", file.display());
    let needed =
        |key| value(key)?.with_context(|| format!("{} does not lead to a {key}", file.display()));
    let identity = as_in_commits(&needed("user.name")?, &needed("user.email")?)?;
    let format = value("gpg.format")?.unwrap_or_else(|| "openpgp".into());
    let program = match value(&format!("gpg.{format}.program"))? {
        None if format == "openpgp" => value("gpg.program")?,
        program => program,
    };
    let key = value("user.signingkey")?.map(|key| Key { format, key, program });
    Ok(Owner { file: file.to_owned(), identity, key })
}

/// Of a file that `for_box` wrote.
pub fn identity_in(file: &Path) -> anyhow::Result<Identity> {
    let value = |key: &str| {
        let mut git = command();
        get(git.args(["config", "--file"]).arg(file).args(["--get", key]))?
            .context("no identity was delivered yet")
    };
    Ok(Identity { name: value("user.name")?, email: value("user.email")? })
}

/// Git leaves out some characters, such as quotes at the end of a name.
fn as_in_commits(name: &str, email: &str) -> anyhow::Result<Identity> {
    let mut git = command();
    git.env("GIT_COMMITTER_NAME", name).env("GIT_COMMITTER_EMAIL", email);
    let line = get(git.args(["var", "GIT_COMMITTER_IDENT"]))?.context("Git knows no identity")?;
    let (name, rest) = line.split_once(" <").context("Git printed no address")?;
    let (email, _) = rest.split_once('>').context("Git printed no address")?;
    Ok(Identity { name: name.to_owned(), email: email.to_owned() })
}

/// Boxes choose the names of branches, and `publish` pushes to them. Fails for what Git does not
/// allow, and for characters that are invisible or change the order of the text around them.
pub fn check_branch(name: &str) -> anyhow::Result<()> {
    check_ref(name).context("the name of the branch is not allowed")
}

/// As in `v0.1.0`.
pub fn check_tag(name: &str) -> anyhow::Result<()> {
    ensure!(!name.starts_with('-'), "{name:?} cannot be a tag");
    check_ref(&format!("refs/tags/{name}")).with_context(|| format!("{name:?} cannot be a tag"))
}

/// Letters of other scripts can look like Latin ones, so they are shown by number.
pub fn plain_name(name: &str) -> String {
    let plain = |c: char| match c {
        ' '..='~' => c.to_string(),
        _ => format!("<U+{:04X}>", c as u32),
    };
    name.chars().map(plain).collect()
}

fn check_ref(name: &str) -> anyhow::Result<()> {
    ensure!(visible(name) == name, "it contains characters that hide something");
    ensure!(command().args(["check-ref-format", name]).status()?.success(), "Git refuses it");
    Ok(())
}

/// None if there is no such value.
fn get(git: &mut Command) -> anyhow::Result<Option<String>> {
    let output = git.output().context("could not run git")?;
    match output.status.code() {
        Some(0) => {
            let text = String::from_utf8(output.stdout)?;
            Ok(Some(text.strip_suffix('\n').unwrap_or(&text).to_owned()))
        }
        Some(1) => Ok(None),
        _ => bail!("{}", String::from_utf8_lossy(&output.stderr).trim()),
    }
}

/// What enters a box of the owner's file: a name, an address and the public half of an SSH key.
pub struct ForBox {
    /// Its /etc/gitconfig.
    pub config: String,
    /// Lets Git in the box recognise the owner's signatures. It cannot make any.
    pub signers: String,
}

/// Where the box finds `ForBox::signers`.
const SIGNERS: &str = "/etc/agentbako/signers";

pub fn for_box(owner: Option<&Owner>, name: &BoxName) -> ForBox {
    let agent = Identity { name: "agent".into(), email: format!("agent@{name}.invalid") };
    let Identity { name, email } = owner.map_or(&agent, |it| &it.identity);
    let quote = |text: &str| {
        let text = text.replace(char::is_control, " ");
        format!("\"{}\"", text.replace('\\', "\\\\").replace('"', "\\\""))
    };
    let mut config = format!(
        "[user]\n\tname = {}\n\temail = {}\n[init]\n\tdefaultBranch = main\n",
        quote(name),
        quote(email)
    );
    let mut signers = String::new();
    if let Some(public) = owner.and_then(|it| it.key.as_ref()?.public_ssh()) {
        config += &format!("[gpg \"ssh\"]\n\tallowedSignersFile = {SIGNERS}\n");
        // Some characters have a meaning in this file.
        let is_plain = |c: char| c.is_ascii_alphanumeric() || "@.+-_".contains(c);
        let who = if email.chars().all(is_plain) { email } else { "*" };
        signers = format!("{who} namespaces=\"git\" {public}\n");
    }
    ForBox { config, signers }
}
