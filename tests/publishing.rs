//! Real repositories and keys. A folder stands in for GitHub, through the `insteadOf` rule of a
//! Git configuration like the owner's.

use agentbako::{
    private::{Known, Place},
    publish::{Refusal, Standing},
};

mod project;
use project::Project;

#[test]
fn nothing_is_published_while_github_has_a_commit_that_the_box_lacks() {
    let project = Project::published();
    project.commit_signed("Add search");
    project.on_github("Fix typo in README");

    project.compare(|it| {
        let Standing::Behind { missing } = &it.standing else { panic!("{:?}", it.standing) };
        assert_eq!(missing[0].subject, "Fix typo in README");
        // Even if it were tried, GitHub keeps its commit.
        assert!(it.push(None).is_err());
    });
    assert_eq!(project.github_tip(), "Fix typo in README");
}

#[test]
fn a_box_cannot_hide_an_unsigned_commit_by_calling_it_published() {
    let project = Project::published();
    let id = project.commit_unsigned("Add a backdoor");
    for name in ["remotes/origin/main", "remotes/github/main", "github/main"] {
        project.sh(&format!("git update-ref refs/{name} HEAD"));
    }

    project.compare(|it| assert_eq!(it.check_signatures(), Err(Refusal::Unsigned(id.clone()))));
}

#[test]
fn a_contribution_that_enters_main_is_shown_although_github_has_it_already() {
    let project = Project::published();
    project.on_github_branch("contribution", "Speed up search");
    project.sh("git merge --ff-only origin/contribution");

    project.compare(|it| {
        let [entering] = it.entering() else { panic!("{:?}", it.standing) };
        assert_eq!(entering.commit.subject, "Speed up search");
        assert!(entering.is_on_github && !entering.commit.is_signed);
        // The owner's signature on a release never covers a last commit without one.
        assert!(it.needs_tag("v0.2.0").is_err());
    });
}

#[test]
fn an_address_with_another_history_is_not_mixed_with_the_project() {
    let project = Project::published();
    project.replace_github("Some other project");
    project.compare(|it| assert_eq!(it.standing, Standing::Unrelated));
}

#[test]
fn a_release_that_was_cut_off_after_the_push_can_be_repeated() {
    let project = Project::published();
    project.commit_signed("Release 0.2.0");
    project.compare(|it| it.push(Some("v0.2.0")).unwrap());

    project.compare(|it| {
        assert_eq!(it.standing, Standing::Same);
        assert!(!it.needs_tag("v0.2.0").unwrap());
    });
}

#[test]
fn a_tag_is_published_together_with_its_commits_or_not_at_all() {
    let project = Project::published();
    project.commit_signed("Release 0.2.0");
    project.github_rejects_tags();

    project.compare(|it| {
        assert!(it.push(Some("v0.2.0")).is_err());
    });
    assert_ne!(project.github_tip(), "Release 0.2.0");
}

#[test]
fn a_new_repository_gets_everything_and_must_be_empty() {
    let project = Project::new();
    project.commit_signed("Start");
    project.commit_signed("Add search");
    project.compare(|it| {
        let subjects: Vec<_> = it.entering().iter().map(|it| &it.commit.subject).collect();
        assert_eq!(subjects, ["Start", "Add search"]);
        it.push(None).unwrap();
    });
    assert_eq!(project.github_tip(), "Add search");
    project.compare(|it| assert_eq!(it.standing, Standing::Same));
}

#[test]
fn a_new_branch_is_compared_with_the_main_branch() {
    let project = Project::published();
    project.sh("git switch -qc search");
    project.commit_signed("Add search");
    project.compare(|it| {
        let [entering] = it.entering() else { panic!("{:?}", it.standing) };
        assert_eq!(entering.commit.subject, "Add search");
        it.push(None).unwrap();
    });
    assert_eq!(project.github_tip(), "Start");
}

#[test]
fn a_tag_that_stands_for_something_else_is_never_moved() {
    let project = Project::published();
    project.compare(|it| it.push(Some("v0.1.0")).unwrap());
    project.commit_signed("Release again");
    project.compare(|it| {
        let error = it.needs_tag("v0.1.0").unwrap_err();
        assert_eq!(error.downcast_ref(), Some(&Refusal::TagTaken("v0.1.0".into())));
    });
}

#[test]
fn a_workflow_that_changes_is_pointed_out() {
    let project = Project::published();
    project
        .sh("mkdir -p .github/workflows; echo x > .github/workflows/a.yml; echo x > b; git add .");
    project.commit_signed("Build on GitHub");
    project.compare(|it| {
        assert_eq!(it.runs_on_github().unwrap(), [".github/workflows/a.yml".to_owned()].into())
    });
}

#[test]
fn the_box_gets_what_it_lacks_and_nothing_that_it_has() {
    let project = Project::published();
    project.compare(|it| assert!(it.news(None).unwrap().bundle.is_none()));
    project.on_github("Fix typo in README");
    project.compare(|it| {
        let news = it.news(None).unwrap();
        let bundle = news.bundle.unwrap().display().to_string();
        let [(branch, id)] = &news.branches[..] else { panic!("{:?}", news.branches) };
        assert_eq!(branch, "main");
        project.sh(&format!("git bundle unbundle {bundle} > /dev/null; git cat-file -e {id}"));
    });
}

#[test]
fn a_new_tag_reaches_the_box_with_its_signature() {
    let project = Project::published();
    project.compare(|it| {
        it.push(Some("v0.1.0")).unwrap();
        let news = it.news(Some("v0.1.0")).unwrap();
        let (name, id) = news.tag.unwrap();
        assert_eq!(name, "v0.1.0");
        let bundle = news.bundle.unwrap().display().to_string();
        project.sh(&format!("git bundle unbundle {bundle} > /dev/null; git cat-file tag {id}"));
    });
}

#[test]
fn settings_of_the_owner_publish_nothing_more_and_run_nothing() {
    let project = Project::published();
    project.commit_signed("Add search");
    let hooks = project.path("hooks");
    project.sh("mkdir ../hooks; printf '#!/bin/sh\ntouch ../ran\nexit 1\n' > ../hooks/pre-push; chmod 755 ../hooks/pre-push");
    let file = project.path("gitconfig");
    let text = std::fs::read_to_string(&file).unwrap();
    // Runs for every change of a branch or tag, also while fetching.
    project.sh("cp ../hooks/pre-push ../hooks/reference-transaction");
    let more = format!(
        "[core]\n\thooksPath = {}\n[push]\n\tfollowTags = true\n\tgpgSign = true\n",
        hooks.display()
    );
    std::fs::write(&file, text + &more).unwrap();

    project.compare(|it| {
        let repository = it.exported.repository().display();
        project.sh("git tag -a -m private private-note");
        project.sh(&format!("git push -q {repository} private-note"));
        it.push(None).unwrap();
    });
    assert_eq!(project.github_tip(), "Add search");
    assert_eq!(project.at("github.git", "git tag"), "");
    assert!(!project.path("ran").exists());
}

/// Whether a tag at the right commit counts as an earlier attempt of the owner's.
fn is_taken(project: &Project) -> bool {
    let mut taken = false;
    project.compare(|it| {
        let error = it.needs_tag("v0.1.0").err();
        taken =
            error.is_some_and(|it| it.downcast_ref() == Some(&Refusal::TagTaken("v0.1.0".into())));
    });
    taken
}

#[test]
fn a_tag_that_the_owner_did_not_sign_is_not_mistaken_for_an_earlier_attempt() {
    let project = Project::published();
    project.at("github.git", "git tag v0.1.0 main");
    assert!(is_taken(&project));
    let me = "git -c user.name=Me -c user.email=me@private.example";
    project.at("github.git", &format!("{me} tag -f -a -m v0.1.0 v0.1.0 main > /dev/null"));
    assert!(is_taken(&project));

    let sign = |key: &str, name: &str| {
        format!(
            "{me} -c gpg.format=ssh -c user.signingkey=$PWD/../{key} tag -f -s -m x {name} main > /dev/null"
        )
    };
    project.sh("ssh-keygen -q -t ed25519 -N '' -f ../other");
    project.at("github.git", &sign("other.pub", "v0.1.0"));
    assert!(is_taken(&project));
    // The owner's own tag of another version under this name.
    project.at(
        "github.git",
        &(sign("key.pub", "v0.0.9") + "; git update-ref refs/tags/v0.1.0 v0.0.9"),
    );
    assert!(is_taken(&project));
    project.at("github.git", &sign("key.pub", "v0.1.0"));
    assert!(!is_taken(&project));
}

#[test]
fn everything_new_is_searched_once_and_nothing_that_github_has() {
    let project = Project::published();
    project.on_github_branch("contribution", "By ada");
    project.sh("git merge -q --ff-only origin/contribution; git switch -qc ada/search");
    let first = project.commit_signed("Seen by ada while signing");
    project.commit_signed("New for ada");
    let known = Known::new(&[], None, &[], Some("ada"));
    project.compare(|it| {
        let report = it.private(&known, &[first]).unwrap();
        let places: Vec<_> = report.matches.iter().map(|it| &it.place).collect();
        assert_eq!(places, [&Place::Message, &Place::Branch]);
        assert!(report.matches[0].excerpt.contains("New for ada"));
    });
}

#[test]
fn a_branch_that_github_moved_back_or_deleted_meanwhile_is_not_restored() {
    let project = Project::published();
    project.commit_signed("Add something private");
    project.compare(|it| it.push(None).unwrap());
    project.commit_signed("Add search");
    project.compare(|it| {
        project.at("github.git", "git update-ref refs/heads/main main~");
        assert!(it.push(None).is_err());
        project.at("github.git", "git update-ref -d refs/heads/main");
        assert!(it.push(None).is_err());
    });
    assert_eq!(project.at("github.git", "git branch"), "");
}

#[test]
fn an_older_signed_version_is_told_apart_from_the_last_one() {
    let project = Project::published();
    let flawed = project.commit_signed("Add login");
    let fixed = project.sh("git commit -q -S --amend --allow-empty -m 'Add login' --date 2020-01-01; git rev-parse HEAD");
    project.compare(|it| assert!(it.contains_signed(Some(&fixed)) && it.contains_signed(None)));
    project.sh(&format!("git reset -q --hard {flawed}"));
    project.compare(|it| assert!(!it.contains_signed(Some(&fixed))));
}

#[test]
fn a_release_is_only_announced_if_github_has_something_to_run() {
    let project = Project::published();
    project.compare(|it| assert!(!it.has_workflows().unwrap()));
    project.sh("mkdir -p .github/workflows; echo x > .github/workflows/a.yml; git add .");
    project.commit_signed("Build on GitHub");
    project.compare(|it| assert!(it.has_workflows().unwrap()));
}

#[test]
fn a_branch_named_like_a_full_name_is_not_taken_for_main() {
    let project = Project::published();
    project.sh("git switch -qc refs/heads/main");
    project.compare(|it| {
        assert_eq!(it.exported.branch_title(), "refs/heads/main");
        assert!(matches!(it.standing, Standing::Ahead { new_branch: true, .. }));
    });
}

#[test]
fn the_main_branch_of_the_repository_is_known_by_name() {
    let project = Project::new();
    project.commit_signed("Start");
    project.compare(|it| {
        assert_eq!(it.main, None);
        it.push(None).unwrap();
    });
    project.compare(|it| assert_eq!(it.main.as_deref(), Some("main")));
}

#[test]
fn a_tag_on_something_else_than_a_commit_is_taken() {
    let project = Project::published();
    project.at("github.git", "git tag v0.1.0 $(echo x | git hash-object -w --stdin)");
    assert!(is_taken(&project));
}
