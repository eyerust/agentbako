//! One test, because it changes the environment of its process.

use std::{env, fs, process::Command};

use agentbako::{
    git::{self, Key},
    github::Repository,
    publish::Comparison,
    sign::{Exported, to_sign},
};

#[test]
fn commits_are_signed_and_recognised_with_a_gpg_key() {
    let folder = tempfile::tempdir().unwrap();
    let path = |name: &str| folder.path().join(name);
    // SAFETY: nothing else runs in this process.
    unsafe {
        env::set_var("GNUPGHOME", folder.path());
        env::set_var("GIT_CONFIG_GLOBAL", "/dev/null");
    }
    let sh = |script: &str| {
        let output = Command::new("bash")
            .args(["-euc", script])
            .current_dir(folder.path())
            .output()
            .unwrap();
        assert!(output.status.success(), "{script}\n{}", String::from_utf8_lossy(&output.stderr));
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    };
    sh("chmod 700 .; for name in mine other; do
            gpg --batch --quiet --passphrase '' --quick-gen-key \"$name <$name@example>\" ed25519 sign never
        done");
    fs::write(
        path("config"),
        "[user]\nname = Me\nemail = mine@example\nsigningkey = mine@example\n",
    )
    .unwrap();
    sh("git init -q -b main project; cd project
        git config user.name Me; git config user.email mine@example
        git -c user.signingkey=other@example commit -q --allow-empty -S -m 'By another key'
        git bundle create -q ../exported main");
    let receive = |bundle: &str, target: &str| {
        fs::create_dir(path(target)).unwrap();
        let owner = git::read(&path("config")).unwrap();
        let bundle = fs::File::open(path(bundle)).unwrap();
        let branch = "refs/heads/main".into();
        Exported::receive("box".into(), branch, bundle, 1 << 30, &path(target), owner).unwrap()
    };
    let exported = receive("exported", "first");
    let me = git::read(&path("config")).unwrap().identity;
    let commits = to_sign(&exported.unpushed, &me).unwrap();
    assert_eq!(commits.len(), 1, "the signature by another key was accepted");

    let signed = exported.sign(commits).unwrap();

    sh(&format!(
        "cd project; git fetch -q {} refs/heads/signed; git reset -q --hard FETCH_HEAD
         git bundle create -q ../again main",
        signed.bundle.display()
    ));
    let again = receive("again", "second");
    assert_eq!(to_sign(&again.unpushed, &me).unwrap(), []);

    // Tags, with a folder as GitHub's repository.
    sh("git init -q --bare -b main github; git -C project push -q ../github main
        printf '[url \"%s/github\"]\\ninsteadOf = git@github.com:ada/notes.git\\n' \"$PWD\" >> config");
    let repository: Repository = "ada/notes".parse().unwrap();
    Comparison::fetch(&again, &repository).unwrap().push(Some("v0.1.0")).unwrap();
    let tag = |key: &str| {
        sh(&format!(
            "git -C github -c user.name=Me -c user.email=mine@example -c user.signingkey={key} \\
                 tag -f -s -m x v0.2.0 main > /dev/null"
        ));
    };
    let is_mine = |name: &str, target: &str| {
        let exported = receive("again", target);
        let needs_tag = Comparison::fetch(&exported, &repository).unwrap().needs_tag(name);
        needs_tag.is_ok_and(|it| !it)
    };
    assert!(is_mine("v0.1.0", "fifth"));
    // The other key is in the owner's keyring too.
    tag("other@example");
    assert!(!is_mine("v0.2.0", "sixth"));
    tag("mine@example");
    assert!(is_mine("v0.2.0", "seventh"));

    // An address that two keys share does not say which of them is meant.
    sh(
        "gpg --batch --quiet --passphrase '' --quick-gen-key 'new <mine@example>' ed25519 sign never",
    );
    fs::create_dir(path("fourth")).unwrap();
    let owner = git::read(&path("config")).unwrap();
    let bundle = fs::File::open(path("again")).unwrap();
    let shared = Exported::receive(
        "box".into(),
        "refs/heads/main".into(),
        bundle,
        1 << 30,
        &path("fourth"),
        owner,
    );
    assert!(shared.err().unwrap().to_string().contains("matches 2 GPG keys"));

    // The same signature counts for nothing in a box that signs with SSH.
    sh("ssh-keygen -q -t ed25519 -N '' -f key");
    fs::create_dir(path("third")).unwrap();
    let mut owner = git::read(&path("config")).unwrap();
    let key = path("key.pub").display().to_string();
    owner.key = Some(Key { format: "ssh".into(), key, program: None });
    let bundle = fs::File::open(path("again")).unwrap();
    let ssh = Exported::receive(
        "box".into(),
        "refs/heads/main".into(),
        bundle,
        1 << 30,
        &path("third"),
        owner,
    )
    .unwrap();
    assert_eq!(to_sign(&ssh.unpushed, &me).unwrap().len(), 1);
    sh("gpgconf --kill all");
}
