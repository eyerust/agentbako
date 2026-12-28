use std::{
    fs::{self, File},
    path::PathBuf,
    process::Command,
};

use agentbako::{
    git::{Identity, Key, Owner},
    publish::Comparison,
    sign::Exported,
};
use tempfile::TempDir;

const ADDRESS: &str = "https://github.com/ada/notes";

/// A project in a box, with a folder as its GitHub repository.
pub struct Project {
    folder: TempDir,
}

impl Project {
    pub fn new() -> Self {
        let it = Self { folder: tempfile::tempdir().unwrap() };
        for folder in ["box", "clone"] {
            fs::create_dir(it.path(folder)).unwrap();
        }
        it.at("box", "ssh-keygen -q -t ed25519 -N '' -f ../key; git init -q -b main");
        it.at("box", "git init -q --bare -b main ../github.git");
        it.at(
            "box",
            "git config user.name Me; git config user.email me@private.example
             git config user.signingkey \"$PWD/../key.pub\"; git config gpg.format ssh",
        );
        let github = it.path("github.git");
        let rule = format!("[url \"{}\"]\n\tinsteadOf = {ADDRESS}.git\n", github.display());
        fs::write(it.path("gitconfig"), rule).unwrap();
        it
    }

    /// With one signed commit that both have.
    pub fn published() -> Self {
        let it = Self::new();
        it.commit_signed("Start");
        it.sh("git push -q ../github.git main; git fetch -q ../github.git main:refs/remotes/origin/main");
        it
    }

    pub fn path(&self, name: &str) -> PathBuf {
        self.folder.path().join(name)
    }

    pub fn commit_signed(&self, subject: &str) -> String {
        self.sh(&format!("git commit -q -S --allow-empty -m '{subject}'; git rev-parse HEAD"))
    }

    pub fn commit_unsigned(&self, subject: &str) -> String {
        self.sh(&format!("git commit -q --allow-empty -m '{subject}'; git rev-parse HEAD"))
    }

    /// By somebody else.
    pub fn on_github(&self, subject: &str) {
        self.push_as_ada("main", subject);
    }

    /// Brought into the box as well.
    pub fn on_github_branch(&self, branch: &str, subject: &str) {
        self.push_as_ada(branch, subject);
        self.sh("git fetch -q ../github.git '+refs/heads/*:refs/remotes/origin/*'");
    }

    fn push_as_ada(&self, branch: &str, subject: &str) {
        self.at(
            "clone",
            &format!(
                "rm -rf it; git clone -q ../github.git it; cd it
                 git -c user.name=Ada -c user.email=ada@example commit -q --allow-empty -m '{subject}'
                 git push -q origin HEAD:refs/heads/{branch}"
            ),
        );
    }

    pub fn replace_github(&self, subject: &str) {
        self.at("box", "rm -rf ../github.git; git init -q --bare -b main ../github.git");
        self.on_github(subject);
    }

    pub fn github_rejects_tags(&self) {
        self.sh(
            "printf '#!/bin/sh\\ncase $1 in refs/tags/*) exit 1 ;; esac\\n' > ../github.git/hooks/update
             chmod 755 ../github.git/hooks/update",
        );
    }

    pub fn github_tip(&self) -> String {
        self.at("github.git", "git log -1 --format=%s main")
    }

    pub fn sh(&self, script: &str) -> String {
        self.at("box", script)
    }

    pub fn at(&self, folder: &str, script: &str) -> String {
        let output = Command::new("bash")
            .args(["-euc", script])
            .current_dir(self.path(folder))
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .output()
            .unwrap();
        assert!(output.status.success(), "{script}\n{}", String::from_utf8_lossy(&output.stderr));
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    }

    /// What `agentbako publish` does before it asks.
    pub fn compare(&self, then: impl FnOnce(&Comparison)) {
        self.sh("git bundle create -q ../exported $(git symbolic-ref HEAD) --remotes");
        let folder = tempfile::tempdir().unwrap();
        let key = self.path("key.pub").display().to_string();
        let owner = Owner {
            file: self.path("gitconfig"),
            identity: Identity { name: "Me".into(), email: "me@private.example".into() },
            key: Some(Key { format: "ssh".into(), key, program: None }),
        };
        let exported = Exported::receive(
            "box".into(),
            self.sh("git symbolic-ref HEAD"),
            File::open(self.path("exported")).unwrap(),
            1 << 30,
            folder.path(),
            owner,
        );
        let exported = exported.unwrap();
        then(&Comparison::fetch(&exported, &ADDRESS.parse().unwrap()).unwrap());
    }
}
