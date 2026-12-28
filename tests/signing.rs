//! Real repositories and keys, with a folder in place of the box.

use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
};

use agentbako::{
    git::{Identity, Key, Owner},
    private::{Kind, Known, Place},
    sign::{Commit, Exported, to_sign},
};
use tempfile::TempDir;

struct Workspace {
    folder: TempDir,
}

fn me() -> Identity {
    Identity { name: "Me".into(), email: "me@private.example".into() }
}

impl Workspace {
    fn new() -> Self {
        let it = Self { folder: tempfile::tempdir().unwrap() };
        for key in ["mine", "other"] {
            it.sh(&format!("ssh-keygen -q -t ed25519 -N '' -C {key} -f ../{key}"));
        }
        it.sh("git init -q -b main; git config user.name Me; git config user.email me@private.example");
        it
    }

    fn path(&self, name: &str) -> PathBuf {
        self.folder.path().join(name)
    }

    fn sh(&self, script: &str) -> String {
        let project = self.path("project");
        fs::create_dir_all(&project).unwrap();
        let output = Command::new("bash")
            .args(["-euc", script])
            .current_dir(project)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .output()
            .unwrap();
        assert!(output.status.success(), "{script}\n{}", String::from_utf8_lossy(&output.stderr));
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    }

    fn commit(&self, file: &str, text: &str) {
        fs::write(self.path("project").join(file), text).unwrap();
        self.sh(&format!("git add -A; git commit -qm 'Change {file}'"));
    }

    fn owner(&self, key: &str) -> Owner {
        let key = Key { format: "ssh".into(), key: key.into(), program: None };
        Owner { file: "unused".into(), identity: me(), key: Some(key) }
    }

    fn export_with(&self, key: &str) -> anyhow::Result<(TempDir, Exported)> {
        self.sh("git bundle create -q ../exported $(git symbolic-ref HEAD) --remotes");
        let folder = tempfile::tempdir()?;
        let bundle = fs::File::open(self.path("exported"))?;
        let branch = self.sh("git symbolic-ref HEAD");
        let it = Exported::receive(
            "box".into(),
            branch,
            bundle,
            1 << 30,
            folder.path(),
            self.owner(key),
        )?;
        Ok((folder, it))
    }

    fn export(&self) -> (TempDir, Exported) {
        self.export_with(&self.path("mine.pub").display().to_string()).unwrap()
    }

    fn sign(&self) -> Vec<Commit> {
        self.sign_with(&self.path("mine.pub").display().to_string())
    }

    fn sign_with(&self, key: &str) -> Vec<Commit> {
        let (_folder, exported) = self.export_with(key).unwrap();
        let commits = to_sign(&exported.unpushed, &me()).unwrap().to_vec();
        let signed = exported.sign(&commits).unwrap();
        self.sh(&format!(
            "git fetch -q {} refs/heads/signed; git update-ref {} {} {}",
            signed.bundle.display(),
            exported.branch,
            signed.tip,
            exported.tip
        ));
        commits
    }

    fn changes(&self) -> String {
        let (_folder, exported) = self.export();
        fs::read_to_string(exported.changes(&exported.unpushed).unwrap().file).unwrap()
    }

    fn verified(&self) -> String {
        let key = fs::read_to_string(self.path("mine.pub")).unwrap();
        fs::write(self.path("signers"), format!("* {key}")).unwrap();
        self.sh("git -c gpg.ssh.allowedSignersFile=../signers log --format=%G? | tr -d '\\n'")
    }
}

#[test]
fn signing_changes_nothing_but_the_signature() {
    let box_ = Workspace::new();
    box_.commit("one", "1");
    box_.sh("GIT_AUTHOR_NAME=Ada GIT_AUTHOR_EMAIL=ada@example GIT_AUTHOR_DATE='2001-02-03 04:05:06 +0700' \
             git commit -q --allow-empty -m $'Title\\n\\nBody with trailing space \\n\\n- list'");
    let details = "git log --format='%T %an %ae %aD %cn %ce %cD %B'";
    let before = box_.sh(details);

    assert_eq!(box_.sign().len(), 2);

    assert_eq!(box_.sh(details), before);
    assert_eq!(box_.verified(), "GG");
    assert_eq!(box_.sh("git status --porcelain"), "");
    let (_folder, exported) = box_.export();
    assert_eq!(to_sign(&exported.unpushed, &me()), Ok(&[][..]), "it would be signed twice");
}

#[test]
fn only_commits_that_no_remote_has_are_signed() {
    let box_ = Workspace::new();
    box_.commit("old", "1");
    box_.sh("git update-ref refs/remotes/origin/main HEAD");
    let pushed = box_.sh("git rev-parse HEAD");
    box_.commit("new", "2");

    let signed = box_.sign();

    assert_eq!(signed.iter().map(|it| it.subject.as_str()).collect::<Vec<_>>(), ["Change new"]);
    assert_eq!(box_.sh("git rev-parse HEAD~1"), pushed);
}

#[test]
fn a_signature_by_another_key_counts_for_nothing() {
    let box_ = Workspace::new();
    box_.sh("git config gpg.format ssh; git config user.signingkey ../other.pub");
    fs::write(box_.path("project/evil"), "1").unwrap();
    box_.sh("git add -A; git commit -q -S -m 'Looks signed'");
    box_.commit("typo", "2");

    let (_folder, exported) = box_.export();

    let shown = to_sign(&exported.unpushed, &me()).unwrap();
    assert_eq!(shown.len(), 2, "the commit below was not shown");
}

#[test]
fn a_change_that_a_later_commit_removes_is_shown() {
    let box_ = Workspace::new();
    box_.commit("file", "backdoor\n");
    box_.commit("file", "harmless\n");
    assert!(box_.changes().contains("+backdoor"));
}

#[test]
fn a_repository_cannot_hide_its_changes() {
    let box_ = Workspace::new();
    box_.commit(".gitattributes", "* -diff\n*.txt binary\n");
    box_.commit(
        "a.txt",
        "backdoor\n\u{1b}[8minvisible\u{1b}[0m\n\u{202e}reversed\nzero\u{200b}width\n",
    );
    box_.sh("git update-index --add --cacheinfo 160000,$(git rev-parse HEAD),library
             git commit -qm 'Change a submodule'");

    let shown = box_.changes();

    assert!(shown.contains("+backdoor") && shown.contains("+<U+001B>[8minvisible"), "{shown}");
    assert!(shown.contains("+<U+202E>reversed") && shown.contains("zero<U+200B>width"), "{shown}");
    assert!(shown.contains("+Subproject commit"), "{shown}");
}

#[test]
fn a_huge_line_is_shown_in_parts_and_a_flood_of_branches_is_refused() {
    let box_ = Workspace::new();
    // An added line whose second part looks like a deleted one: the first holds 65,536 bytes.
    box_.commit("file", &("x".repeat(65_535) + "-call()\n"));
    let shown = box_.changes();
    assert!(shown.lines().all(|line| line.len() < 70_000));
    let green =
        shown.lines().find(|line| line.contains("+xxx")).unwrap().split('+').next().unwrap();
    assert!(shown.contains(&format!("{green}(same line) -call()")), "{}", shown.replace("xx", ""));

    box_.sh("id=$(git rev-parse HEAD); for i in $(seq 9000); do
        echo \"create refs/remotes/a/b/c/d/$i $id\"; done | git update-ref --stdin");
    let refused = box_.export_with("none").err().unwrap();
    assert!(refused.to_string().contains("too many remote branches"), "{refused}");
}

#[test]
fn settings_and_hooks_in_a_repository_never_run_on_the_host() {
    let box_ = Workspace::new();
    let trap = box_.path("trap");
    let run = format!("touch {}", trap.display());
    box_.commit("file", "1");
    for key in ["core.fsmonitor", "core.pager", "gpg.program", "gpg.ssh.program", "diff.external"] {
        box_.sh(&format!("git config {key} '{run}'"));
    }
    for hook in ["post-commit", "reference-transaction", "pre-auto-gc"] {
        let path = box_.path("project/.git/hooks").join(hook);
        fs::write(&path, format!("#!/bin/sh\n{run}\n")).unwrap();
        make_executable(&path);
    }
    let (_folder, exported) = box_.export();
    // Git inside the box may have run them.
    let _ = fs::remove_file(&trap);

    exported.changes(&exported.unpushed).unwrap();
    exported.sign(&exported.unpushed).unwrap();

    assert!(!trap.exists());
}

#[test]
fn every_way_to_name_an_ssh_key_works_and_is_recognised_again() {
    let literal = |box_: &Workspace| fs::read_to_string(box_.path("mine.pub")).unwrap();
    let ways: [&dyn Fn(&Workspace) -> String; 3] = [
        &|box_| box_.path("mine").display().to_string(),
        &|box_| box_.path("mine.pub").display().to_string(),
        &|box_| format!("key::{}", literal(box_).trim()),
    ];
    for (index, key) in ways.iter().enumerate() {
        let box_ = Workspace::new();
        box_.commit("file", "1");
        let key = key(&box_);
        if index < 2 {
            assert_eq!(box_.sign_with(&key).len(), 1, "{key}");
        } else {
            // Needs an agent to sign, but recognises a signature without one.
            box_.sign();
        }
        let (_folder, exported) = box_.export_with(&key).unwrap();
        assert_eq!(to_sign(&exported.unpushed, &me()), Ok(&[][..]), "{key}");
    }
}

#[test]
fn a_commit_is_refused_if_signing_would_change_more_than_the_signature() {
    let box_ = Workspace::new();
    box_.sh("git -c i18n.commitEncoding=ISO-8859-1 commit -q --allow-empty -m Encoded");
    let (_folder, exported) = box_.export();
    assert!(exported.sign(&exported.unpushed).is_err());
}

#[test]
fn a_committer_with_invisible_characters_is_not_the_owner() {
    let box_ = Workspace::new();
    box_.sh("GIT_COMMITTER_NAME=$'Me\\u202e' git commit -q --allow-empty -m Disguised");
    let (_folder, exported) = box_.export();
    assert!(to_sign(&exported.unpushed, &me()).is_err());
}

#[test]
fn malformed_objects_are_refused_but_old_mistakes_are_not() {
    let malformed = Workspace::new();
    malformed.sh("tree=$(git mktree < /dev/null)
        id=$(printf \"tree $tree\\nauthor Me <me@private.example> 1 +0000\\n\\nNo committer\\n\" \\
            | git hash-object -t commit -w --stdin --literally)
        git update-ref refs/heads/main $id");
    assert!(malformed.export_with("none").is_err());

    let old = Workspace::new();
    old.sh("tree=$(git mktree < /dev/null); who='Me <me@private.example> 1 +051800'
        id=$(printf \"tree $tree\\nauthor $who\\ncommitter $who\\n\\nOdd time zone\\n\" \\
            | git hash-object -t commit -w --stdin --literally)
        git update-ref refs/heads/main $id");
    old.export_with("none").unwrap();
}

fn make_executable(path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

#[test]
fn a_secret_that_a_later_commit_removes_is_found_all_the_same() {
    let it = Workspace::new();
    it.commit("notes.md", "cd /var/home/ada\n");
    it.commit("notes.md", "\n");
    it.sh("git mv notes.md .env; git commit -qm 'Rename notes'");

    let known = Known::new(&[], Some("/var/home/ada"), &[], None);
    let (_folder, exported) = it.export();
    let matches = exported.private(&exported.unpushed, &known).unwrap().matches;
    let kinds: Vec<_> = matches.iter().map(|it| it.kind).collect();
    assert_eq!(kinds, [Kind::File, Kind::Home]);
}

#[test]
fn nothing_in_a_repository_silences_the_search() {
    let it = Workspace::new();
    it.commit("start", "x\n");
    it.sh("git switch -qc other; echo '/home/ada in a merge' > merged; git add -A; git commit -qm Other");
    it.sh("git switch -q main");
    // Attributes, a line that looks like one of Git's own, and no line break at the end.
    it.commit(".gitattributes", "* -diff\n*.bin binary\n");
    it.commit("a.bin", "++ b/fake\n@@ -0,0 +1 @@\ncd /home/ada");
    it.sh("git merge -q --no-commit other; echo 'cd /home/ada' > only-in-merge; git add -A; git commit -qm Merge");

    let known = Known::new(&[], Some("/var/home/ada"), &[], None);
    let (_folder, exported) = it.export();
    let matches = exported.private(&exported.unpushed, &known).unwrap().matches;
    let line = |file: &str, number| Place::Line { file: file.into(), number };
    let places: Vec<_> = matches.into_iter().map(|it| it.place).collect();
    assert!(places.contains(&line("a.bin", 3)), "{places:?}");
    assert!(places.contains(&line("merged", 1)), "{places:?}");
    assert!(places.contains(&line("only-in-merge", 1)), "{places:?}");
}

#[test]
fn messages_and_authors_are_searched_too() {
    let it = Workspace::new();
    it.commit("start", "x\n");
    it.sh("git commit -q --allow-empty --author 'Ada <ada@workshop.local>' \
             -m 'Fix it' -m 'Tested in /home/ada'");
    let known = Known::new(&[], Some("/home/ada"), &["workshop".into()], None);
    let (_folder, exported) = it.export();
    let matches = exported.private(&exported.unpushed, &known).unwrap().matches;
    let places: Vec<_> = matches.into_iter().map(|it| it.place).collect();
    assert_eq!(places, [Place::Author, Place::Message]);
}

#[test]
fn many_harmless_names_hide_no_login() {
    let it = Workspace::new();
    let login = format!("ghp_{}", "a1B2".repeat(9));
    let names = "ask ada\n".repeat(3000);
    it.commit("notes", &format!("{names}token {login}\n"));

    let known = Known::new(&[], None, &[], Some("ada"));
    let (_folder, exported) = it.export();
    let report = exported.private(&exported.unpushed, &known).unwrap();
    assert!(report.matches.iter().any(|it| it.kind == Kind::Secret("a GitHub login")));
    assert_eq!(report.matches.len(), 21);
    assert_eq!(report.left_out, [(Kind::User, 2980)]);
}

#[test]
fn a_login_does_not_hide_behind_another_one_in_the_same_place() {
    let it = Workspace::new();
    for part in ["a1B2", "c3D4"] {
        it.commit("settings", &format!("ghp_{}\n", part.repeat(9)));
    }
    let (_folder, exported) = it.export();
    let known = Known::new(&[], None, &[], None);
    let report = exported.private(&exported.unpushed, &known).unwrap();
    assert_eq!(report.matches.len(), 2);

    // The same for lines of one message.
    let message = ["a1B2", "c3D4"].map(|it| format!("-m ghp_{}", it.repeat(9))).join(" ");
    it.sh(&format!("git commit -q --allow-empty {message}"));
    let (_folder, exported) = it.export();
    let report = exported.private(&exported.unpushed, &known).unwrap();
    assert_eq!(report.matches.len(), 4);
}

#[test]
fn a_login_in_a_very_long_line_is_found_wherever_it_is() {
    let it = Workspace::new();
    let login = format!("ghp_{}", "a1B2".repeat(9));
    for (number, spaces) in [65_500, 65_531, 65_536, 200_000].into_iter().enumerate() {
        it.commit(&format!("file{number}"), &(" ".repeat(spaces) + &login + &" ".repeat(90_000)));
    }
    let (_folder, exported) = it.export();
    let known = Known::new(&[], None, &[], None);
    let report = exported.private(&exported.unpushed, &known).unwrap();
    assert_eq!(report.count(), 4);
}

#[test]
fn a_file_with_an_unusual_name_is_named_as_it_is() {
    let it = Workspace::new();
    it.commit("a\tb \"c\" ü", "cd /home/ada\n");
    let (_folder, exported) = it.export();
    let known = Known::new(&[], Some("/home/ada"), &[], None);
    let report = exported.private(&exported.unpushed, &known).unwrap();
    let place = Place::Line { file: "a\tb \"c\" ü".into(), number: 1 };
    assert_eq!(report.matches[0].place, place);
}
