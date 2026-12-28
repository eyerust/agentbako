//! Publishes signed commits. The box says what its branch contains. What is new, and what somebody
//! else already published, is decided by GitHub's answer alone.

use std::{collections::BTreeSet, path::PathBuf, process::Command};

use anyhow::{Context, ensure};

use crate::{
    git,
    github::Repository,
    podman::run,
    private::{Known, Place},
    sign::{CHECKED, Commit, Exported, Report},
};

/// Nothing from a box can be here, whatever its bundle contains.
const BRANCHES: &str = "refs/github/heads/";
const TAGS: &str = "refs/github/tags/";
/// Where GitHub's main branch is.
const MAIN: &str = "refs/github/main";

/// The box's branch next to what GitHub has now, in one repository on the host. GitHub's branches
/// are in `refs/github/`, where nothing from a box can be.
pub struct Comparison<'a> {
    pub exported: &'a Exported,
    pub repository: &'a Repository,
    pub standing: Standing,
    /// The name of GitHub's main branch. None if the repository is empty.
    pub main: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Standing {
    /// GitHub's branch is where the box's is.
    Same,
    /// Everything that would enter GitHub's branch, or its main branch if this one is new there.
    /// Oldest first.
    Ahead { new_branch: bool, entering: Vec<Entering> },
    /// GitHub has these and the box's branch does not. Publishing would drop them.
    Behind { missing: Vec<Commit> },
    /// Not one common commit. Most likely the address is wrong.
    Unrelated,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entering {
    pub commit: Commit,
    /// In another branch, such as a contribution. If the owner did not sign it, the question says
    /// so. Elsewhere, an unsigned commit is refused.
    pub is_on_github: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum Refusal {
    #[error(
        "{} is not signed with the box's key. Sign first. If there is nothing to sign, the commit \
         came from another repository, whose history you have to push yourself once",
        crate::sign::short(.0)
    )]
    Unsigned(String),
    #[error("GitHub already has another {0}. Choose the next version")]
    TagTaken(String),
    #[error("the last commit is not signed with the box's key, so it cannot become a release")]
    UnsignedRelease,
}

/// What the box should know about GitHub.
pub struct News {
    /// The commits it lacks, if any.
    pub bundle: Option<PathBuf>,
    /// Every branch, as in `feature/search`, and where it is.
    pub branches: Vec<(String, String)>,
    pub tag: Option<(String, String)>,
}

impl<'a> Comparison<'a> {
    /// Uses the owner's Git configuration, including the box's own file for its login. Objects are
    /// checked like those of a box.
    pub fn fetch(exported: &'a Exported, repository: &'a Repository) -> anyhow::Result<Self> {
        let mut it = Self { exported, repository, standing: Standing::Unrelated, main: None };
        let unreachable = || format!("could not reach {repository} with your Git login");
        // Without its many other names, such as those of pull requests.
        let mut git = it.network();
        git.args([
            "ls-remote",
            "--symref",
            &repository.url(),
            "HEAD",
            "refs/heads/*",
            "refs/tags/*",
        ]);
        let listed = run(&mut git).with_context(unreachable)?;
        let names: Vec<_> = listed.lines().filter_map(|it| it.split_once('\t')).collect();
        it.main = names
            .iter()
            .find(|(_, name)| *name == "HEAD")
            .and_then(|(target, _)| target.strip_prefix("ref: refs/heads/"))
            .map(str::to_owned);
        if !names.is_empty() {
            let mut git = it.network();
            git.args(["fetch", "--quiet", "--no-tags", "--no-write-fetch-head"]);
            git.args(["--no-auto-maintenance", &repository.url()]);
            git.args([format!("+refs/heads/*:{BRANCHES}*"), format!("+refs/tags/*:{TAGS}*")]);
            if names.iter().any(|(id, name)| *name == "HEAD" && !id.starts_with("ref: ")) {
                git.arg(format!("+HEAD:{MAIN}"));
            }
            run(&mut git).with_context(unreachable)?;
        }
        it.standing = it.compare()?;
        Ok(it)
    }

    fn compare(&self) -> anyhow::Result<Standing> {
        let tip = self.exported.tip.as_str();
        let branches = self.refs(BRANCHES)?;
        if branches.is_empty() {
            return Ok(Standing::Ahead { new_branch: true, entering: self.entering_since(&[])? });
        }
        let target = self.at(&self.on_github())?;
        let target = target.as_deref();
        if target == Some(tip) {
            return Ok(Standing::Same);
        }
        let others: Vec<_> = match target {
            Some(id) => vec![id],
            None => branches.iter().map(|(_, id)| id.as_str()).collect(),
        };
        if !self.has_common_commit(tip, &others)? {
            return Ok(Standing::Unrelated);
        }
        if let Some(target) = target {
            let missing = self.exported.commits(&[target, "--not", tip])?;
            if !missing.is_empty() {
                return Ok(Standing::Behind { missing });
            }
            return Ok(Standing::Ahead {
                new_branch: false,
                entering: self.entering_since(&[target])?,
            });
        }
        let main = self.at(MAIN)?;
        let base = main.as_deref().map_or(others, |main| vec![main]);
        Ok(Standing::Ahead { new_branch: true, entering: self.entering_since(&base)? })
    }

    fn entering_since(&self, base: &[&str]) -> anyhow::Result<Vec<Entering>> {
        let tip = self.exported.tip.as_str();
        let commits = self.exported.commits(&[&[tip, "--not"], base].concat())?;
        let on_no_branch = format!("--glob={BRANCHES}*");
        let new = run(self.exported.limited().args(["rev-list", tip, "--not", &on_no_branch]))?;
        let new: BTreeSet<_> = new.lines().collect();
        let entering =
            |commit: Commit| Entering { is_on_github: !new.contains(commit.id.as_str()), commit };
        Ok(commits.into_iter().map(entering).collect())
    }

    fn has_common_commit(&self, tip: &str, others: &[&str]) -> anyhow::Result<bool> {
        let mut git = self.exported.limited();
        let output = git.args(["merge-base", tip]).args(others).output()?;
        match output.status.code() {
            Some(0) => Ok(true),
            Some(1) => Ok(false),
            _ => anyhow::bail!("could not compare the histories"),
        }
    }

    pub fn entering(&self) -> &[Entering] {
        match &self.standing {
            Standing::Ahead { entering, .. } => entering,
            _ => &[],
        }
    }

    pub fn check_signatures(&self) -> Result<(), Refusal> {
        match self.entering().iter().find(|it| !it.commit.is_signed && !it.is_on_github) {
            Some(it) => Err(Refusal::Unsigned(it.commit.id.clone())),
            None => Ok(()),
        }
    }

    /// False if an earlier attempt published it already, at this commit and with the owner's
    /// signature. The signature covers everything below, so the commit has to carry one too.
    pub fn needs_tag(&self, name: &str) -> anyhow::Result<bool> {
        git::check_tag(name)?;
        let tip = &self.exported.tip;
        let existing = format!("{TAGS}{name}");
        if self.at(&existing)?.is_some() {
            let target = format!("{existing}^{{commit}}");
            let target = run(self.exported.limited().args(["rev-parse", "--verify", &target]));
            // Fails for a tag on something else than a commit.
            ensure!(
                target.is_ok_and(|it| it.trim() == tip)
                    && self.exported.is_signed_tag(&existing, name)?,
                Refusal::TagTaken(name.into())
            );
            return Ok(false);
        }
        let last = self.exported.commits(&["--max-count=1", tip])?;
        ensure!(last.iter().all(|it| it.is_signed), Refusal::UnsignedRelease);
        Ok(true)
    }

    /// Leaves out commits that `sign` searched a moment ago, and those that GitHub has already.
    pub fn private(&self, known: &Known, searched: &[String]) -> anyhow::Result<Report> {
        let is_new = |it: &&Entering| !it.is_on_github && !searched.contains(&it.commit.id);
        let commits: Vec<_> =
            self.entering().iter().filter(is_new).map(|it| it.commit.clone()).collect();
        let mut report = self.exported.private(&commits, known)?;
        if matches!(self.standing, Standing::Ahead { new_branch: true, .. }) {
            report.search(known, "", Place::Branch, self.exported.branch_title().as_bytes());
        }
        Ok(report)
    }

    /// Changed files that GitHub runs by itself, such as `.github/workflows/release.yml`. At most
    /// 100.
    pub fn runs_on_github(&self) -> anyhow::Result<BTreeSet<String>> {
        let commits: Vec<_> = self.entering().iter().map(|it| it.commit.clone()).collect();
        let mut files = BTreeSet::new();
        self.exported.changed_files(
            &commits,
            &[".github/workflows", ".github/actions"],
            |_, file| {
                files.insert(String::from_utf8_lossy(file).into_owned());
                files.len() < 100
            },
        )?;
        Ok(files)
    }

    /// False if the owner signed something on this branch that it no longer contains. A box could
    /// go back to an earlier commit that carries a signature too.
    pub fn contains_signed(&self, last: Option<&str>) -> bool {
        let Some(last) = last else { return true };
        let mut git = self.exported.limited();
        let contained = git.args(["merge-base", "--is-ancestor", last, &self.exported.tip]);
        contained.output().is_ok_and(|it| it.status.success())
    }

    /// Whether GitHub may start something because of a tag.
    pub fn has_workflows(&self) -> anyhow::Result<bool> {
        let mut git = self.exported.limited();
        let listed = run(git.args(["ls-tree", &self.exported.tip, "--", ".github/workflows"]))?;
        Ok(!listed.is_empty())
    }

    /// Exactly the commits that were shown, and a tag that is signed here, both or neither. Only if
    /// GitHub's branch is still where it was: somebody may have moved it back or deleted it to get
    /// rid of something. No hooks, no submodules and no other tags, whatever the owner's
    /// configuration says.
    pub fn push(&self, new_tag: Option<&str>) -> anyhow::Result<()> {
        let tip = &self.exported.tip;
        // The lease below replaces Git's own check that nothing gets lost.
        ensure!(
            matches!(self.standing, Standing::Same | Standing::Ahead { .. }),
            "publishing would drop commits on GitHub"
        );
        if let Some(name) = new_tag {
            self.exported.sign_tag(name)?;
        }
        // Empty for a branch that must not exist.
        let before = self.at(&self.on_github())?.unwrap_or_default();
        let mut git = self.network();
        git.args(["push", "--quiet", "--atomic", "--no-verify", "--no-follow-tags"]);
        git.arg(format!("--force-with-lease={}:{before}", self.exported.branch));
        git.args(["--no-signed", "--recurse-submodules=no", &self.repository.url()]);
        git.arg(format!("{tip}:{}", self.exported.branch));
        git.args(new_tag.map(|it| format!("refs/tags/{it}:refs/tags/{it}")));
        run(&mut git).context(
            "GitHub did not confirm it. Run the same command again to see whether it arrived",
        )?;
        // What a new fetch would show.
        run(self.exported.limited().args(["update-ref", &self.on_github(), tip]))?;
        if let Some(name) = new_tag {
            let (from, to) = (format!("refs/tags/{name}"), format!("{TAGS}{name}"));
            run(self.exported.limited().args(["update-ref", &to, &from]))?;
        }
        Ok(())
    }

    /// `tag` was asked for, whether it is new or was already published.
    pub fn news(&self, tag: Option<&str>) -> anyhow::Result<News> {
        let short = |(name, id): (String, String)| Some((name.strip_prefix(BRANCHES)?.into(), id));
        let branches: Vec<_> = self.refs(BRANCHES)?.into_iter().filter_map(short).collect();
        let tag = match tag {
            Some(name) => self.at(&format!("{TAGS}{name}"))?.map(|id| (name.to_owned(), id)),
            None => None,
        };
        let wanted = branches.iter().chain(&tag).map(|(_, id)| id.as_str());
        let bundle = self.exported.bundle_beyond_tip(&wanted.collect::<Vec<_>>())?;
        Ok(News { bundle, branches, tag })
    }

    /// Where GitHub's version of the box's branch is.
    fn on_github(&self) -> String {
        format!("{BRANCHES}{}", self.exported.branch_title())
    }

    fn at(&self, name: &str) -> anyhow::Result<Option<String>> {
        Ok(self.refs(name)?.into_iter().find(|(it, _)| it == name).map(|(_, id)| id))
    }

    /// Everything below, with full names.
    fn refs(&self, below: &str) -> anyhow::Result<Vec<(String, String)>> {
        let mut git = self.exported.limited();
        let listed = run(git.args(["for-each-ref", "--format=%(refname) %(objectname)", below]))?;
        let pair = |line: &str| {
            let (name, id) = line.split_once(' ')?;
            Some((name.to_owned(), id.to_owned()))
        };
        Ok(listed.lines().filter_map(pair).collect())
    }

    /// The only commands that use the owner's own configuration, because it holds the login. The
    /// repository contains files from a box, so nothing in it may run.
    fn network(&self) -> Command {
        let mut git = git::command();
        git.arg("--git-dir").arg(self.exported.repository());
        let mut include = std::ffi::OsString::from("include.path=");
        include.push(&self.exported.owner().file);
        git.arg("-c").arg(include);
        let own = ["core.hooksPath=/dev/null", "core.fsmonitor=false", "gc.auto=0"];
        let own = own.iter().chain(&["fetch.recurseSubmodules=no"]);
        git.args(own.chain(&CHECKED).flat_map(|it| ["-c", it]));
        git
    }
}
