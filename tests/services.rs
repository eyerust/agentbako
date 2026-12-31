//! What the box offers to systemd from a project's folder.

use std::{fs, os::unix::fs::symlink, path::Path, process::Command};

/// Everything that systemd would find, and what the box would start.
fn offered(services: &Path) -> (Vec<String>, Vec<String>) {
    let folder = tempfile::tempdir().unwrap();
    let installed = folder.path().join("installed");
    fs::create_dir(&installed).unwrap();
    fs::write(installed.join("cron.service"), "").unwrap();
    let script = fs::read_to_string("image/agentbako-services")
        .unwrap()
        .replace("/workspace/.agentbako/services", services.to_str().unwrap())
        .replace("/usr/lib/systemd/system", installed.to_str().unwrap());
    let late = folder.path().join("late");
    let output = Command::new("sh").args(["-uc", &script, "sh", "", ""]).arg(&late).output();
    let output = output.unwrap();
    assert!(output.stderr.is_empty(), "{output:?}");

    let names = |folder| {
        let entries = fs::read_dir(folder).unwrap().map(|it| it.unwrap().file_name());
        let mut names: Vec<_> = entries.map(|it| it.into_string().unwrap()).collect();
        names.retain(|it| !it.ends_with(".wants"));
        names.sort();
        names
    };
    (names(late.clone()), names(late.join("agentbako-services.target.wants")))
}

fn folder_with(files: &[&str]) -> tempfile::TempDir {
    let folder = tempfile::tempdir().unwrap();
    for file in files {
        fs::write(folder.path().join(file), "[Service]\n").unwrap();
    }
    folder
}

#[test]
fn a_job_waits_for_its_timer_while_other_services_start() {
    let folder = folder_with(&["job.service", "job.timer", "server.service", "notes.md"]);
    let (known, started) = offered(folder.path());

    assert_eq!(known, ["job.service", "job.timer", "server.service"]);
    assert_eq!(started, ["job.timer", "server.service"]);
}

#[test]
fn a_project_can_neither_replace_nor_start_the_services_of_the_box() {
    let own = [
        "agentbako-links.service",
        "agentbako-remote@claude.service",
        "cron.service",
        "cron.timer",
    ];

    assert_eq!(offered(folder_with(&own).path()), (vec![], vec![]));
}

#[test]
fn a_link_counts_neither_as_a_service_nor_as_the_timer_of_one() {
    let folder = folder_with(&["server.service"]);
    symlink("/etc/passwd", folder.path().join("server.timer")).unwrap();
    symlink("/etc/passwd", folder.path().join("other.service")).unwrap();
    let (known, started) = offered(folder.path());

    assert_eq!(known, ["server.service"]);
    assert_eq!(started, ["server.service"]);
}

#[test]
fn a_folder_that_leads_out_of_the_project_is_ignored() {
    let elsewhere = folder_with(&["server.service"]);
    let project = tempfile::tempdir().unwrap();
    symlink(elsewhere.path(), project.path().join("services")).unwrap();

    assert_eq!(offered(&project.path().join("services")), (vec![], vec![]));
}

#[test]
fn a_project_without_services_is_fine() {
    let folder = folder_with(&[]);

    assert_eq!(offered(folder.path()), (vec![], vec![]));
    assert_eq!(offered(&folder.path().join("missing")), (vec![], vec![]));
}
