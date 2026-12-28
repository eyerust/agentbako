//! Signs commits on the host after the owner accepted them. Git may run commands that a
//! repository's configuration names, so the host never runs it in a workspace. Commits travel as a
//! Git bundle into an empty repository and back. The owner decides by what that copy contains, not
//! by what an agent says about it.

use std::{
    collections::HashSet,
    ffi::OsString,
    fs::{self, File},
    hash::{DefaultHasher, Hash, Hasher},
    io::{self, BufRead, BufReader, BufWriter, Read, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

use anstyle::Style;
use anyhow::{Context, bail, ensure};

use crate::{
    git::{self, Identity, Key, Owner},
    podman::{Undoable, forget_interrupt, run},
    private::{Added, Kind, Known, Match, Place},
    ui::{self, paint},
};

const MAX_CHANGES: u64 = 1 << 30;
const MAX_LINE: u64 = 64 << 10;
/// Files with longer lines are refused by GitHub anyway.
const MAX_PART: u64 = 512 << 20;
/// Beyond this, something else than new work is about to be signed.
const MAX_COMMITS: usize = 200_000;
/// Of each kind. More of them would hide the others.
const MAX_SHOWN: usize = 20;
/// For everything that is fetched. Objects stay packed, so that a few bytes cannot turn into huge
/// files. The three kinds of flaws are common in old repositories and harmless.
pub(crate) const CHECKED: [&str; 5] = [
    "fetch.unpackLimit=1",
    "fetch.fsckObjects=true",
    "fetch.fsck.zeroPaddedFilemode=ignore",
    "fetch.fsck.missingSpaceBeforeDate=ignore",
    "fetch.fsck.badTimezone=ignore",
];
/// Of all names of branches. Each becomes a file or a folder.
const MAX_NAME_PARTS: usize = 50_000;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Commit {
    pub id: String,
    pub parents: Vec<String>,
    pub author: Identity,
    pub committer: Identity,
    /// With the box's key, and checked. Anybody can write something that looks like a signature.
    pub is_signed: bool,
    pub subject: String,
}

/// What `Known` found. Secrets are always complete, so that no number of harmless names hides one.
#[derive(Debug, Default)]
pub struct Report {
    pub matches: Vec<Match>,
    /// Those that were left out because there are many of the same kind.
    pub left_out: Vec<(Kind, usize)>,
    seen: HashSet<u64>,
}

impl Report {
    pub fn search(&mut self, known: &Known, commit: &str, place: Place, text: &[u8]) {
        for it in known.search(&Added { commit, place, text }) {
            // A merge shows a file once for each of its parents.
            let mut hasher = DefaultHasher::new();
            (&it.commit, &it.place, it.kind).hash(&mut hasher);
            let is_file = matches!(it.place, Place::Name { .. } | Place::Line { .. });
            if is_file && !self.seen.insert(hasher.finish()) {
                continue;
            }
            let count = self.matches.iter().filter(|other| other.kind == it.kind).count();
            if count < MAX_SHOWN || it.kind.is_secret() && count < 50 * MAX_SHOWN {
                self.matches.push(it);
                continue;
            }
            match self.left_out.iter_mut().find(|(kind, _)| *kind == it.kind) {
                Some((_, count)) => *count += 1,
                None => self.left_out.push((it.kind, 1)),
            }
        }
    }

    pub fn count(&self) -> usize {
        self.matches.len() + self.left_out.iter().map(|(_, count)| count).sum::<usize>()
    }
}

/// What the owner approves, as text in a file.
pub struct Changes {
    pub file: PathBuf,
    /// Files whose contents Git cannot show, such as images.
    pub without_text: usize,
}

/// The branch that is checked out in the box, copied to the host with its whole history.
pub struct Exported {
    /// Only this container gets the signed commits, not another one that has its name by then.
    pub container: String,
    /// As in `refs/heads/main`.
    pub branch: String,
    /// The box's branch must still be here when the signed commits return.
    pub tip: String,
    /// Those that no remote has, as far as the box says. Oldest first.
    pub unpushed: Vec<Commit>,
    repository: PathBuf,
    owner: Owner,
    /// For each file that signing writes.
    max_size: u64,
}

/// What goes back to the box.
pub struct Signed {
    pub bundle: PathBuf,
    pub tip: String,
    /// The new commits. Oldest first.
    pub ids: Vec<String>,
    /// As in `Exported::branch`.
    pub branch: String,
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum Refusal {
    #[error(
        "{} was committed as {} <{}>, which is not the box's identity",
        short(id), ui::plain(&committer.name), ui::plain(&committer.email)
    )]
    OtherIdentity { id: String, committer: Identity },
    #[error("{} is a merge. Squash or rebase first", short(.0))]
    Merge(String),
}

pub fn short(id: &str) -> &str {
    id.get(..10).unwrap_or(id)
}

/// From the oldest unsigned commit to the newest. A signed commit above an unsigned one is signed
/// again, because its parent changes. Empty if everything is signed.
pub fn to_sign<'a>(unpushed: &'a [Commit], identity: &Identity) -> Result<&'a [Commit], Refusal> {
    let first = unpushed.iter().position(|it| !it.is_signed).unwrap_or(unpushed.len());
    let commits = &unpushed[first..];
    for it in commits {
        if it.parents.len() > 1 {
            return Err(Refusal::Merge(it.id.clone()));
        }
        if it.committer != *identity {
            return Err(Refusal::OtherIdentity {
                id: it.id.clone(),
                committer: it.committer.clone(),
            });
        }
    }
    Ok(commits)
}

impl Exported {
    /// Unpacks a bundle that a box prints, of `max_size` at most. `folder` is empty.
    pub fn receive(
        container: String,
        branch: String,
        bundle: impl Read,
        max_size: u64,
        folder: &Path,
        owner: Owner,
    ) -> anyhow::Result<Self> {
        let file = folder.join("bundle");
        let size = io::copy(&mut bundle.take(max_size), &mut File::create(&file)?)?;
        ensure!(size < max_size, "there is not enough disk space for a copy of the repository");
        let mut it = Self {
            container,
            branch,
            tip: String::new(),
            unpushed: Vec::new(),
            repository: folder.join("repository"),
            owner,
            max_size,
        };
        run(git::command().args(["init", "--quiet", "--bare", "--template="]).arg(&it.repository))?;
        let heads = run(it.limited().args(["bundle", "list-heads"]).arg(&file))
            .context("could not read the box's commits")?;
        ensure!(
            heads.matches('/').count() <= MAX_NAME_PARTS,
            "the project has too many remote branches"
        );
        run(it
            .limited()
            .args(CHECKED.iter().flat_map(|it| ["-c", it]))
            .args([
                "fetch",
                "--quiet",
                "--no-tags",
                "--no-write-fetch-head",
                "--no-auto-maintenance",
            ])
            .arg(&file)
            .args([format!("+{}:refs/heads/box", it.branch)])
            .arg("+refs/remotes/*:refs/remotes/*"))
        .context("could not read the box's commits")?;
        fs::remove_file(&file)?;
        it.tip = run(it.limited().args(["rev-parse", "refs/heads/box"]))?.trim().to_owned();
        it.unpushed = it.commits(&["refs/heads/box", "--not", "--remotes"])?;
        Ok(it)
    }

    /// For Git's options about revisions. Oldest first.
    pub(crate) fn commits(&self, revisions: &[&str]) -> anyhow::Result<Vec<Commit>> {
        let trusted = self.trusted_key()?;
        let mut git = self.verifying(trusted.as_ref());
        git.args(["log", "--reverse", "--topo-order", "--no-show-signature"]);
        git.arg("--format=%H%x00%P%x00%an%x00%ae%x00%cn%x00%ce%x00%G?%x00%GF%x00%GP%x00%s");
        git.args(revisions).arg("--");
        let mut commits = Vec::new();
        for_each_part(git, b'\n', |line| {
            let line = String::from_utf8_lossy(line);
            let parts: Vec<_> = line.split('\0').collect();
            let [id, parents, author, author_email, name, email, verdict, key, primary, subject] =
                parts[..]
            else {
                bail!("a commit contains characters that hide something");
            };
            let identity =
                |name: &str, email: &str| Identity { name: name.into(), email: email.into() };
            commits.push(Commit {
                id: id.to_owned(),
                parents: parents.split_whitespace().map(str::to_owned).collect(),
                author: identity(author, author_email),
                committer: identity(name, email),
                is_signed: trusted.as_ref().is_some_and(|it| it.covers(verdict, key, primary)),
                subject: subject.to_owned(),
            });
            ensure!(commits.len() <= MAX_COMMITS, "there are more than {MAX_COMMITS} new commits");
            Ok(true)
        })?;
        Ok(commits)
    }

    /// None if the key cannot be found out. Then no signature counts, and commits are signed again.
    fn trusted_key(&self) -> anyhow::Result<Option<Trusted>> {
        let Some(signing_key) = &self.owner.key else { return Ok(None) };
        let Key { format, key, program } = signing_key;
        let signers = self.repository.with_file_name("signers");
        fs::write(&signers, "")?;
        let prints = match format.as_str() {
            "ssh" => {
                let Some(public) = signing_key.public_ssh() else { return Ok(None) };
                fs::write(&signers, format!("* {public}\n"))?;
                let public_file = self.repository.with_file_name("key.pub");
                fs::write(&public_file, format!("{public}\n"))?;
                let printed = run(Command::new("ssh-keygen").arg("-lf").arg(&public_file));
                printed
                    .map(|it| it.split_whitespace().nth(1).map(str::to_owned).into_iter().collect())
            }
            "openpgp" => {
                let list = ["--batch", "--with-colons", "--fingerprint", "--list-keys", "--"];
                let gpg = program.as_deref().unwrap_or("gpg");
                let id = key.trim_end_matches('!');
                let printed = run(Command::new(gpg).args(list).arg(id));
                if let Ok(printed) = &printed {
                    let keys = printed.lines().filter(|line| line.starts_with("pub:")).count();
                    ensure!(
                        keys == 1,
                        "{key} matches {keys} GPG keys. Set user.signingkey to a fingerprint"
                    );
                }
                printed.map(|it| {
                    let prints = it.lines().filter_map(|line| line.strip_prefix("fpr:"));
                    let mut prints: Vec<_> =
                        prints.map(|print| print.trim_matches(':').to_owned()).collect();
                    // The sign at the end asks for this very subkey.
                    if key.ends_with('!') {
                        let id = id.trim_start_matches("0x").to_uppercase();
                        prints.retain(|print| print.ends_with(&id));
                    }
                    prints
                })
            }
            _ => return Ok(None),
        };
        let is_subkey = key.ends_with('!');
        Ok(prints.ok().map(|prints| Trusted { prints, is_subkey, signers }))
    }

    /// Git picks the way to verify from the signature itself, whatever the box's key is.
    fn verifying(&self, trusted: Option<&Trusted>) -> Command {
        let mut git = self.limited();
        if let Some(trusted) = trusted {
            git.arg("-c").arg(assign("gpg.ssh.allowedSignersFile", &trusted.signers));
        }
        if let Some(Key { format, program: Some(program), .. }) = &self.owner.key
            && format == "openpgp"
        {
            git.args(["-c", &format!("gpg.program={program}")]);
        }
        git
    }

    /// Everything that signing these commits would approve. Each commit on its own, because a
    /// later one can hide what an earlier one did.
    pub fn changes(&self, commits: &[Commit]) -> anyhow::Result<Changes> {
        let mut git = self.limited();
        git.arg(format!("--attr-source={}", self.nothing()?));
        git.args(["log", "--no-walk=unsorted", "--patch", "--stat", "--summary"]);
        git.args(["--no-color", "--no-ext-diff", "--no-textconv", "--no-show-signature"]);
        git.args(["--ignore-submodules=none", "--submodule=short", "--format=fuller"]);
        git.args(["--no-mailmap", "--no-notes", "--no-decorate"]);
        git.args(["--stdin", "--"]).stdin(self.listed(commits)?);
        let mut git = git.stdout(Stdio::piped()).spawn()?;
        let mut lines = BufReader::new(git.stdout.take().context("it has no output")?);
        let file = self.repository.with_file_name("changes");
        let mut output = BufWriter::new(File::create(&file)?);
        let max_size = MAX_CHANGES.min(self.max_size);
        let (mut size, mut without_text) = (0, 0);
        // A box can send a line of any length, which must not fill the memory.
        let (mut part, mut is_start, mut style) = (Vec::new(), true, Style::new());
        while (&mut lines).take(MAX_LINE).read_until(b'\n', &mut part)? > 0 {
            let mut text = visible(String::from_utf8_lossy(&part).trim_end_matches('\n'));
            if is_start {
                style = style_of(&text);
                // Lines of a file start with a sign or a space, so none can pretend to be this.
                without_text += usize::from(text.starts_with("Binary files "));
            } else {
                // Keeps the look of its line, or what follows could pass for another change.
                text.insert_str(0, "(same line) ");
            }
            is_start = part.ends_with(b"\n");
            part.clear();
            let text = paint(style, text);
            size += text.len() as u64 + 1;
            if size > max_size {
                git.kill()?;
                git.wait()?;
                bail!("the changes are too large to show, so they cannot be signed");
            }
            writeln!(output, "{text}")?;
        }
        output.flush()?;
        ensure!(git.wait()?.success(), "could not list all changes");
        Ok(Changes { file, without_text })
    }

    /// What these commits would reveal, each on its own: what a later one removes is still in the
    /// history. File names come from `--raw -z` and lines from `--patch --text`, whose hunks say
    /// how many follow. So neither attributes nor lines that look like Git's own hide anything.
    pub fn private(&self, commits: &[Commit], known: &Known) -> anyhow::Result<Report> {
        let mut report = Report::default();
        if commits.is_empty() {
            return Ok(report);
        }
        for it in commits.iter().filter(|it| it.author != self.owner.identity) {
            let author = format!("{} <{}>", it.author.name, it.author.email);
            report.search(known, &it.id, Place::Author, author.as_bytes());
        }
        let mut git = self.limited();
        git.args(["log", "--no-walk=unsorted", "--no-patch", "--format=tformat:%x00%H%n%B"]);
        git.args(["--stdin", "--"]).stdin(self.listed(commits)?);
        let mut commit = String::new();
        for_each_part(git, b'\n', |line| {
            // No message can contain this character.
            match line.strip_prefix(b"\0") {
                Some(id) => commit = String::from_utf8_lossy(id).into_owned(),
                None => report.search(known, &commit, Place::Message, line),
            }
            Ok(true)
        })?;
        self.changed_files(commits, &[], |commit, file| {
            let place = Place::Name { file: String::from_utf8_lossy(file).into_owned() };
            report.search(known, commit, place, file);
            true
        })?;
        self.added_lines(commits, |commit, place, line| {
            report.search(known, commit, place, line);
        })?;
        Ok(report)
    }

    /// Calls `found` with the commit and every file that it added or changed, until that returns
    /// false. `only` names folders. A small repository can expand to millions of files, so nothing
    /// here collects them.
    pub(crate) fn changed_files(
        &self,
        commits: &[Commit],
        only: &[&str],
        mut found: impl FnMut(&str, &[u8]) -> bool,
    ) -> anyhow::Result<()> {
        if commits.is_empty() {
            return Ok(());
        }
        let mut git = self.limited();
        git.args(["log", "--no-walk=unsorted", "--raw", "-z", "--no-abbrev", "--no-renames"]);
        git.args(["--diff-merges=separate", "--diff-filter=d", "--format=tformat:commit %H"]);
        git.args(["--stdin", "--"]).args(only).stdin(self.listed(commits)?);
        let (mut commit, mut is_name) = (String::new(), false);
        for_each_part(git, b'\0', |part| {
            if std::mem::take(&mut is_name) {
                return Ok(found(&commit, part));
            }
            let part = part.strip_prefix(b"\n").unwrap_or(part);
            match part.strip_prefix(b"commit ") {
                Some(id) => commit = String::from_utf8_lossy(id).trim().to_owned(),
                None => is_name = part.starts_with(b":"),
            }
            Ok(true)
        })
    }

    fn added_lines(
        &self,
        commits: &[Commit],
        mut found: impl FnMut(&str, Place, &[u8]),
    ) -> anyhow::Result<()> {
        let mut git = self.limited();
        git.args(["-c", "core.quotePath=false"]);
        git.args(["log", "--no-walk=unsorted", "--patch", "--unified=0", "--text"]);
        git.args(["--diff-merges=separate", "--format=tformat:commit %H"]);
        git.args(["--stdin", "--"]).stdin(self.listed(commits)?);
        let (mut commit, mut file) = (String::new(), String::new());
        // Added lines still to come in the current hunk, and the number of the last one.
        let (mut left, mut number) = (0u32, 0u32);
        for_each_part(git, b'\n', |text| {
            if left > 0 {
                if let Some(added) = text.strip_prefix(b"+") {
                    (left, number) = (left - 1, number + 1);
                    found(&commit, Place::Line { file: file.clone(), number }, added);
                }
                return Ok(true);
            }
            let text = String::from_utf8_lossy(text);
            if let Some(id) = text.strip_prefix("commit ") {
                commit = id.to_owned();
            } else if let Some(name) = text.strip_prefix("+++ ") {
                let name = unquoted(name.trim_end_matches('\t'));
                file = name.strip_prefix("b/").unwrap_or(&name).to_owned();
            } else if let Some(hunk) = text.strip_prefix("@@ -") {
                let (start, count) = new_lines(hunk).context("Git printed an unknown change")?;
                (left, number) = (count, start.saturating_sub(1));
            }
            Ok(true)
        })
        .context("could not search all changes")
    }

    /// Their IDs as input for Git, since there can be more than fit into a command.
    fn listed(&self, commits: &[Commit]) -> anyhow::Result<File> {
        let path = self.repository.with_file_name("commits");
        let ids: String = commits.iter().map(|it| format!("{}\n", it.id)).collect();
        fs::write(&path, ids)?;
        Ok(File::open(path)?)
    }

    /// The ID of an empty tree. As the source of attributes it keeps a repository from declaring
    /// its files as binary, which would hide what is in them.
    fn nothing(&self) -> anyhow::Result<String> {
        let id = run(self.limited().args(["hash-object", "-w", "-t", "tree", "/dev/null"]))?;
        Ok(id.trim().to_owned())
    }

    /// As in `main`.
    pub fn branch_title(&self) -> &str {
        self.branch.strip_prefix("refs/heads/").unwrap_or(&self.branch)
    }

    pub fn repository(&self) -> &Path {
        &self.repository
    }

    pub(crate) fn owner(&self) -> &Owner {
        &self.owner
    }

    /// At the box's last commit, as `refs/tags/NAME`.
    pub(crate) fn sign_tag(&self, name: &str) -> anyhow::Result<()> {
        let mut git = self.signing()?;
        let Identity { name: who, email } = &self.owner.identity;
        git.env("GIT_COMMITTER_NAME", who).env("GIT_COMMITTER_EMAIL", email);
        git.args(["tag", "--sign", "--message", name, "--", name, &self.tip]);
        // Signing may ask for a passphrase in the terminal, so errors go there too.
        ensure!(git.stdin(Stdio::null()).status()?.success(), "could not sign the tag {name}");
        ensure!(
            self.is_signed_tag(&format!("refs/tags/{name}"), name)?,
            "the tag was signed by another key than expected"
        );
        Ok(())
    }

    /// Whether the owner signed it under this title. Git would also accept the tag of another
    /// version that somebody renamed.
    pub(crate) fn is_signed_tag(&self, name: &str, title: &str) -> anyhow::Result<bool> {
        let Some(trusted) = self.trusted_key()? else { return Ok(false) };
        let id = run(self.limited().args(["rev-parse", "--verify", name]))?;
        let mut git = self.limited();
        // A tag without a signature may be nothing but another name for the commit.
        let text = run(git.args(["cat-file", "-p", id.trim()]))?;
        let head = text.split_once("\n\n").map_or("", |(head, _)| head);
        if !head.lines().any(|line| line.strip_prefix("tag ") == Some(title)) {
            return Ok(false);
        }
        let mut git = self.verifying(Some(&trusted));
        let output = git.args(["verify-tag", "--raw", id.trim()]).output()?;
        let printed = String::from_utf8_lossy(&output.stderr);
        Ok(output.status.success() && trusted.covers_tag(&printed))
    }

    /// None if the box has all of these already, as part of the branch that it sent.
    pub(crate) fn bundle_beyond_tip(&self, ids: &[&str]) -> anyhow::Result<Option<PathBuf>> {
        let bundle = self.repository.with_file_name("news");
        // A bundle needs names, and only takes those that lead to something new.
        let mut names = Vec::new();
        for (number, id) in ids.iter().enumerate() {
            let mut git = self.limited();
            let new =
                run(git.args(["rev-list", "--objects", "--max-count=1", id, "--not", &self.tip]))?;
            if !new.is_empty() {
                let name = format!("refs/news/{number}");
                run(self.limited().args(["update-ref", &name, id]))?;
                names.push(name);
            }
        }
        if names.is_empty() {
            return Ok(None);
        }
        let mut git = self.limited();
        git.args(["bundle", "create", "--quiet"]).arg(&bundle).args(names);
        run(git.arg(format!("^{}", self.tip)))?;
        Ok(Some(bundle))
    }

    /// Repeats the commits with a signature. Files, authors, messages and dates stay the same.
    pub fn sign(&self, commits: &[Commit]) -> anyhow::Result<Signed> {
        let first = commits.first().context("nothing to sign")?;
        let mut ids: Vec<String> = Vec::new();
        for commit in commits {
            let parent = ids.last().or(first.parents.first()).map(String::as_str);
            ids.push(self.sign_one(&commit.id, parent)?);
        }
        let tip = ids.last().context("nothing was signed")?.clone();
        run(self.limited().args(["update-ref", "refs/heads/signed", &tip]))?;
        let bundle = self.repository.with_file_name("signed");
        let mut git = self.limited();
        git.args(["bundle", "create", "--quiet"]).arg(&bundle).arg("refs/heads/signed");
        git.args(first.parents.first().map(|it| format!("^{it}")));
        run(&mut git)?;
        Ok(Signed { bundle, tip, ids, branch: self.branch.clone() })
    }

    fn sign_one(&self, id: &str, parent: Option<&str>) -> anyhow::Result<String> {
        let old = self.raw(id)?;
        let mut git = self.signing()?;
        git.args(["commit-tree", "-S", old.header("tree")?]);
        git.args(parent.iter().flat_map(|it| ["-p", it]));
        for (role, header) in [("AUTHOR", "author"), ("COMMITTER", "committer")] {
            let (who, date) = old.header(header)?.split_once("> ").context("a date is missing")?;
            let (name, email) = who.split_once('<').context("an address is missing")?;
            git.env(format!("GIT_{role}_NAME"), name.trim_end());
            git.env(format!("GIT_{role}_EMAIL"), email);
            git.env(format!("GIT_{role}_DATE"), format!("@{date}"));
        }
        // Signing may ask for a passphrase in the terminal, so errors go there too.
        let mut git = git.stdin(Stdio::piped()).stdout(Stdio::piped()).spawn()?;
        git.stdin.take().context("it has no input")?.write_all(old.message.as_bytes())?;
        let output = git.wait_with_output()?;
        ensure!(output.status.success(), "could not sign {}", short(id));
        let new_id = String::from_utf8(output.stdout)?.trim().to_owned();

        let new = self.raw(&new_id)?;
        ensure!(new.is_signed(), "Git did not sign {}", short(id));
        ensure!(
            new.unsigned() == old.unsigned() && new.message == old.message,
            "{} contains something that would change if it were signed",
            short(id)
        );
        if let Some(trusted) = self.trusted_key()? {
            let format = "--format=%G?%x00%GF%x00%GP";
            let mut git = self.verifying(Some(&trusted));
            let printed = run(git.args(["log", "-1", "--no-show-signature", format, &new_id]))?;
            let parts: Vec<_> = printed.trim_end_matches('\n').split('\0').collect();
            let is_right =
                matches!(parts[..], [verdict, key, main] if trusted.covers(verdict, key, main));
            ensure!(is_right, "{} was signed by another key than expected", short(id));
        }
        Ok(new_id)
    }

    /// With the key that the owner was shown, even if the file changed since.
    fn signing(&self) -> anyhow::Result<Command> {
        let key = self.owner.key.as_ref().context("there is no signing key")?;
        let mut git = self.git();
        git.args(["-c", &format!("gpg.format={}", key.format)]);
        git.args(["-c", &format!("user.signingkey={}", key.key)]);
        if let Some(program) = &key.program {
            git.args(["-c", &format!("gpg.{}.program={program}", key.format)]);
        }
        Ok(git)
    }

    fn raw(&self, id: &str) -> anyhow::Result<Raw> {
        let text = run(self.limited().args(["cat-file", "commit", id])).with_context(|| {
            format!("{} cannot be signed. Its text may not be UTF-8", short(id))
        })?;
        let (head, message) = text.split_once("\n\n").context("a commit has no message")?;
        ensure!(!text.contains('\0'), "{} contains characters that hide something", short(id));
        Ok(Raw { head: head.to_owned(), message: message.to_owned() })
    }

    /// Without the settings, hooks and attributes of the host, which could change what is shown or
    /// run something.
    fn git(&self) -> Command {
        let mut git = git::command();
        git.env("GIT_CONFIG_GLOBAL", "/dev/null").env("GIT_CONFIG_NOSYSTEM", "1");
        git.env("GIT_ATTR_NOSYSTEM", "1");
        git.arg("--git-dir").arg(&self.repository);
        git
    }

    /// For everything that handles contents from the box: a small file can expand to a huge one.
    pub(crate) fn limited(&self) -> Command {
        let git = self.git();
        let mut limited = Command::new("prlimit");
        limited.args(["--as=8589934592", "--fsize=10737418240", "--cpu=900", "--", "git"]);
        limited.args(["-c", "core.bigFileThreshold=50m", "-c", "gc.auto=0"]);
        limited.args(git.get_args()).current_dir("/");
        for (variable, value) in git.get_envs() {
            match value {
                Some(value) => limited.env(variable, value),
                None => limited.env_remove(variable),
            };
        }
        limited
    }
}

/// The box's key, as Git names it when it verifies a signature.
struct Trusted {
    /// Fingerprints, including those of subkeys.
    prints: Vec<String>,
    /// Then signatures by its siblings do not count.
    is_subkey: bool,
    /// Without this file, Git does not verify SSH signatures at all.
    signers: PathBuf,
}

impl Trusted {
    /// G is a good signature. U is one by a key that Git does not trust, which may be the owner's
    /// own. In both cases the fingerprint decides.
    fn covers(&self, verdict: &str, key: &str, primary: &str) -> bool {
        let is_mine = |print: &String| print == key || (!self.is_subkey && print == primary);
        matches!(verdict, "G" | "U") && self.prints.iter().any(is_mine)
    }

    /// What Git prints about the signature of a tag. For SSH it only knows the owner's key anyway.
    fn covers_tag(&self, printed: &str) -> bool {
        let valid = printed.lines().find_map(|it| it.strip_prefix("[GNUPG:] VALIDSIG "));
        valid.is_none_or(|it| {
            let words: Vec<_> = it.split(' ').collect();
            words.first().is_some_and(|key| self.covers("G", key, words.last().unwrap_or(key)))
        })
    }
}

/// Of a hunk, as in `3,2 +4 @@`: where the added lines start and how many there are.
fn new_lines(hunk: &str) -> Option<(u32, u32)> {
    let new = hunk.split(' ').nth(1)?.strip_prefix('+')?;
    let (start, count) = new.split_once(',').unwrap_or((new, "1"));
    Some((start.parse().ok()?, count.parse().ok()?))
}

fn assign(key: &str, path: &Path) -> OsString {
    let mut text = OsString::from(format!("{key}="));
    text.push(path);
    text
}

struct Raw {
    head: String,
    message: String,
}

impl Raw {
    fn header(&self, name: &str) -> anyhow::Result<&str> {
        let mut lines = self.head.lines();
        let value = lines.find_map(|line| line.strip_prefix(name)?.strip_prefix(' '));
        value.with_context(|| format!("a commit has no {name}"))
    }

    fn is_signed(&self) -> bool {
        self.head.lines().any(|it| it.starts_with("gpgsig"))
    }

    /// Every header except for signatures and parents. A line that starts with a space continues
    /// the one before.
    fn unsigned(&self) -> Vec<&str> {
        let mut is_left_out = false;
        let mut lines: Vec<_> = self.head.lines().collect();
        lines.retain(|line| {
            if !line.starts_with(' ') {
                is_left_out = line.starts_with("gpgsig") || line.starts_with("parent ");
            }
            !is_left_out
        });
        lines
    }
}

impl Changes {
    /// Opens a pager. Ctrl+C belongs to it meanwhile.
    pub fn show(&self) -> anyhow::Result<()> {
        let undoable = Undoable::begin();
        let pager = Command::new("less").arg("-R").arg(&self.file).status();
        drop(undoable);
        match pager {
            Ok(status) => {
                forget_interrupt();
                ensure!(status.success(), "could not show the changes");
            }
            Err(_) => drop(io::copy(&mut File::open(&self.file)?, &mut anstream::stdout())?),
        }
        Ok(())
    }
}

/// Runs it and hands over its output in parts that end with `end`, until `found` returns false.
fn for_each_part(
    mut command: Command,
    end: u8,
    mut found: impl FnMut(&[u8]) -> anyhow::Result<bool>,
) -> anyhow::Result<()> {
    let mut child = command.stdout(Stdio::piped()).spawn()?;
    let mut output = BufReader::new(child.stdout.take().context("it has no output")?);
    let mut read = || -> anyhow::Result<bool> {
        let mut part = Vec::new();
        while (&mut output).take(MAX_PART).read_until(end, &mut part)? > 0 {
            if part.last() == Some(&end) {
                part.pop();
            } else {
                ensure!((part.len() as u64) < MAX_PART, "a line is longer than {MAX_PART} bytes");
            }
            if !found(&part)? {
                return Ok(false);
            }
            part.clear();
        }
        Ok(true)
    };
    let is_complete = read();
    if !matches!(is_complete, Ok(true)) {
        child.kill()?;
        child.wait()?;
        return is_complete.map(drop);
    }
    ensure!(child.wait()?.success(), "Git ended early");
    Ok(())
}

/// Git writes unusual names in quotes, with some characters as in C.
fn unquoted(name: &str) -> String {
    let Some(inner) = name.strip_prefix('"').and_then(|it| it.strip_suffix('"')) else {
        return name.to_owned();
    };
    let mut bytes = Vec::new();
    let mut rest = inner.bytes().peekable();
    while let Some(byte) = rest.next() {
        if byte != b'\\' {
            bytes.push(byte);
            continue;
        }
        bytes.push(match rest.next() {
            Some(b'a') => 7,
            Some(b'b') => 8,
            Some(b't') => b'\t',
            Some(b'n') => b'\n',
            Some(b'v') => 11,
            Some(b'f') => 12,
            Some(b'r') => b'\r',
            Some(first @ b'0'..=b'3') => {
                let digits = [first, rest.next().unwrap_or(b'0'), rest.next().unwrap_or(b'0')];
                digits.iter().fold(0u8, |all, it| all.wrapping_mul(8).wrapping_add(it & 7))
            }
            Some(other) => other,
            None => b'\\',
        });
    }
    String::from_utf8_lossy(&bytes).into_owned()
}

/// Characters that do something else than appear could hide a change or control the terminal.
pub(crate) fn visible(line: &str) -> String {
    let mut visible = String::new();
    for character in line.chars() {
        match character {
            '\t' => visible.push_str("→   "),
            // Letters without a shape are among them.
            '\u{ad}'
            | '\u{34f}'
            | '\u{61c}'
            | '\u{115f}'..='\u{1160}'
            | '\u{180b}'..='\u{180f}'
            | '\u{2028}'..='\u{2029}'
            | '\u{3164}'
            | '\u{ffa0}'
            | '\u{200b}'..='\u{200f}'
            | '\u{202a}'..='\u{202e}'
            | '\u{2060}'..='\u{206f}'
            | '\u{feff}'
            | '\u{e0000}'..='\u{e0fff}' => visible += &format!("<U+{:04X}>", character as u32),
            _ if character.is_control() => visible += &format!("<U+{:04X}>", character as u32),
            _ => visible.push(character),
        }
    }
    visible
}

fn style_of(line: &str) -> Style {
    match line.as_bytes().first() {
        Some(b'+') => ui::GOOD,
        Some(b'-') => ui::BAD,
        Some(b'@') => ui::NOTE,
        _ if line.starts_with("commit ") => ui::WARNING,
        _ => Style::new(),
    }
}
