use std::fs;

use agentbako::{
    git::{ForBox, Identity, Key, Owner, for_box},
    sign::{Commit, Refusal, to_sign},
};

fn me() -> Identity {
    Identity { name: "Me".into(), email: "me@private.example".into() }
}

fn commit(id: &str) -> Commit {
    Commit {
        id: id.into(),
        parents: vec!["parent".into()],
        author: me(),
        committer: me(),
        is_signed: false,
        subject: "Add a feature".into(),
    }
}

fn signed(id: &str) -> Commit {
    Commit { is_signed: true, ..commit(id) }
}

fn ids(commits: &[Commit]) -> Vec<&str> {
    commits.iter().map(|it| it.id.as_str()).collect()
}

#[test]
fn signing_starts_at_the_oldest_unsigned_commit() {
    let unpushed = [signed("a"), commit("b"), signed("c"), commit("d")];
    // c is signed again, because its parent b gets a new ID.
    assert_eq!(ids(to_sign(&unpushed, &me()).unwrap()), ["b", "c", "d"]);
}

#[test]
fn nothing_is_signed_twice() {
    assert_eq!(to_sign(&[signed("a"), signed("b")], &me()), Ok(&[][..]));
}

#[test]
fn a_commit_made_under_another_identity_is_refused() {
    let academic = Identity { name: "Me".into(), email: "me@university.example".into() };
    let unpushed = [commit("a"), Commit { committer: academic.clone(), ..commit("b") }];

    let refusal = to_sign(&unpushed, &me()).unwrap_err();
    assert_eq!(refusal, Refusal::OtherIdentity { id: "b".into(), committer: academic });
}

#[test]
fn a_patch_from_somebody_else_can_be_signed() {
    let author = Identity { name: "Ada".into(), email: "ada@example".into() };
    let patch = Commit { author, ..commit("a") };
    assert_eq!(ids(to_sign(&[patch], &me()).unwrap()), ["a"]);
}

#[test]
fn a_merge_is_refused() {
    let merge = Commit { parents: vec!["a".into(), "x".into()], ..commit("m") };
    assert_eq!(to_sign(&[commit("a"), merge], &me()), Err(Refusal::Merge("m".into())));
}

#[test]
fn commits_from_a_box_without_an_identity_never_look_like_the_owner() {
    let ForBox { config, signers } = for_box(None, &"notes".parse().unwrap());
    assert!(config.contains("name = \"agent\"") && config.contains("agent@notes.invalid"));
    assert!(signers.is_empty() && !config.contains("allowedSigners"));
}

#[test]
fn only_the_public_half_of_a_key_enters_the_box() {
    let folder = tempfile::tempdir().unwrap();
    let path = |name: &str| folder.path().join(name);
    fs::write(path("key"), "-----BEGIN OPENSSH PRIVATE KEY-----\nsecret\n").unwrap();
    fs::write(path("key.pub"), "ssh-ed25519 AAAA me@host\n").unwrap();
    // Both halves in the wrong place.
    fs::write(path("mistake.pub"), "-----BEGIN OPENSSH PRIVATE KEY-----\nsecret\n").unwrap();
    let signers = |key: &str, format: &str| {
        let key = path(key).display().to_string();
        let key = Some(Key { format: format.into(), key, program: None });
        let owner = Owner { file: path("config"), identity: me(), key };
        for_box(Some(&owner), &"demo".parse().unwrap()).signers
    };

    let expected = "me@private.example namespaces=\"git\" ssh-ed25519 AAAA\n";
    assert_eq!(signers("key", "ssh"), expected);
    assert_eq!(signers("key.pub", "ssh"), expected);
    assert_eq!(signers("mistake.pub", "ssh"), "");
    assert_eq!(signers("key", "openpgp"), "");
}
