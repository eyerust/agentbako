mod support;

use agentbako::resources::Shortage;
use agentbako::{
    agent::Agent,
    choices::{Choices, Git, Profile, Workflow},
    host::{
        Folder::{Home, Workspace},
        Host,
    },
    lifecycle::{
        BoxState::{
            Absent, CreationInterrupted, Down, Kept, Missing, RemovalInterrupted, Running,
            StillRunning, Stopped,
        },
        Error,
        KeptWorkspace::{Refuse, Reuse},
        Refusal,
        Removal::{DeleteWorkspace, KeepWorkspace},
        Trouble,
    },
};
use bytesize::ByteSize;
use support::{Step, demo, machine, named};

fn refusal<T>(result: Result<T, Error>) -> Option<Refusal> {
    match result {
        Err(Error::Refused(refusal)) => Some(refusal),
        _ => None,
    }
}

#[test]
fn a_stop_resets_everything_except_workspace_and_home() {
    let mut boxes = machine();
    boxes.create(&demo(), Refuse, &Choices::default()).unwrap();
    boxes.host.save(Workspace, "project");
    boxes.host.save(Home, "claude login");
    boxes.host.install_package("ripgrep");

    boxes.stop(&demo()).unwrap();
    boxes.start(&demo()).unwrap();

    assert!(boxes.host.has(Workspace, "project"));
    assert!(boxes.host.has(Home, "claude login"));
    assert!(!boxes.host.has_package("ripgrep"));
}

fn gtk_with_workflow() -> Choices {
    Choices {
        profile: Profile::Gtk,
        workflow: Workflow::Software,
        git: Git::File("/home/me/Projects/Private/.gitconfig".into()),
        kvm: true,
        gpu: false,
    }
}

#[test]
fn a_box_keeps_its_choices_until_it_is_removed() {
    let mut boxes = machine();
    boxes.create(&demo(), Refuse, &gtk_with_workflow()).unwrap();

    boxes.stop(&demo()).unwrap();
    boxes.start(&demo()).unwrap();
    boxes.host.reboot();
    assert_eq!(boxes.host.choices(&demo()).unwrap(), Some(gtk_with_workflow()));

    boxes.remove(&demo(), KeepWorkspace).unwrap();
    assert_eq!(boxes.host.choices(&demo()).unwrap(), None);
}

#[test]
fn a_box_follows_the_image_of_its_own_profile() {
    let mut boxes = machine();
    boxes.create(&demo(), Refuse, &gtk_with_workflow()).unwrap();
    let is_waiting = |boxes: &support::Machine| boxes.list().unwrap()[0].update_waiting;

    boxes.host.update_image(Profile::Base);
    assert!(!is_waiting(&boxes));
    boxes.host.update_image(Profile::Gtk);
    assert!(is_waiting(&boxes));

    boxes.stop(&demo()).unwrap();
    boxes.start(&demo()).unwrap();
    assert!(!is_waiting(&boxes));
    assert_eq!(boxes.host.ensured, [Profile::Gtk, Profile::Gtk]);
}

#[test]
fn a_kept_workspace_can_get_other_choices() {
    let mut boxes = machine();
    boxes.create(&demo(), Refuse, &gtk_with_workflow()).unwrap();
    boxes.host.save(Workspace, "project");
    boxes.remove(&demo(), KeepWorkspace).unwrap();

    boxes.create(&demo(), Reuse, &Choices::default()).unwrap();

    assert!(boxes.host.has(Workspace, "project"));
    assert_eq!(boxes.host.choices(&demo()).unwrap(), Some(Choices::default()));
}

#[test]
fn removing_a_box_deletes_its_home_and_keeps_its_workspace() {
    let mut boxes = machine();
    boxes.create(&demo(), Refuse, &Choices::default()).unwrap();
    boxes.host.save(Workspace, "project");
    boxes.host.save(Home, "claude login");

    boxes.remove(&demo(), KeepWorkspace).unwrap();

    assert!(matches!(boxes.state(&demo()).unwrap(), Kept { .. }));
    assert!(boxes.host.has(Workspace, "project"));
    assert!(!boxes.host.has(Home, "claude login"));
}

#[test]
fn a_kept_workspace_is_reused_only_when_asked() {
    let mut boxes = machine();
    boxes.create(&demo(), Refuse, &Choices::default()).unwrap();
    boxes.host.save(Workspace, "project");
    boxes.remove(&demo(), KeepWorkspace).unwrap();

    assert_eq!(
        refusal(boxes.create(&demo(), Refuse, &Choices::default())),
        Some(Refusal::WorkspaceKept)
    );

    boxes.create(&demo(), Reuse, &Choices::default()).unwrap();
    assert!(boxes.host.has(Workspace, "project"));
}

#[test]
fn a_failed_create_leaves_nothing_behind() {
    let mut boxes = machine();
    boxes.host.fail_at(Step::Start);

    boxes.create(&demo(), Refuse, &Choices::default()).unwrap_err();

    assert_eq!(boxes.state(&demo()).unwrap(), Absent);
}

#[test]
fn a_failed_create_leaves_a_reused_workspace_alone() {
    let mut boxes = machine();
    boxes.create(&demo(), Refuse, &Choices::default()).unwrap();
    boxes.host.save(Workspace, "project");
    boxes.remove(&demo(), KeepWorkspace).unwrap();
    boxes.host.fail_at(Step::Start);

    boxes.create(&demo(), Reuse, &Choices::default()).unwrap_err();

    assert!(matches!(boxes.state(&demo()).unwrap(), Kept { .. }));
    assert!(boxes.host.has(Workspace, "project"));
}

#[test]
fn a_create_cut_off_by_a_power_loss_is_undone_by_the_next_change() {
    let mut boxes = machine();
    boxes.host.lose_power_at(Step::CreateHome);
    boxes.create(&demo(), Refuse, &Choices::default()).unwrap_err();
    boxes.host.reboot();
    assert_eq!(boxes.state(&demo()).unwrap(), CreationInterrupted);

    boxes.create(&named("other"), Refuse, &Choices::default()).unwrap();

    assert_eq!(boxes.state(&demo()).unwrap(), Absent);
}

#[test]
fn a_stopped_box_stays_stopped_after_a_reboot() {
    let mut boxes = machine();
    boxes.create(&demo(), Refuse, &Choices::default()).unwrap();
    boxes.host.reboot();
    assert_eq!(boxes.state(&demo()).unwrap(), Running);

    boxes.stop(&demo()).unwrap();
    boxes.host.reboot();
    assert_eq!(boxes.state(&demo()).unwrap(), Stopped);
}

#[test]
fn a_lost_workspace_is_never_replaced_by_an_empty_one() {
    let mut boxes = machine();
    boxes.create(&demo(), Refuse, &Choices::default()).unwrap();
    boxes.stop(&demo()).unwrap();
    boxes.host.lose(Workspace);

    assert_eq!(refusal(boxes.start(&demo())), Some(Refusal::Missing(Workspace)));
}

#[test]
fn a_box_that_cannot_be_stopped_loses_nothing() {
    let mut boxes = machine();
    boxes.create(&demo(), Refuse, &Choices::default()).unwrap();
    boxes.host.save(Home, "claude login");
    boxes.host.fail_at(Step::Stop);

    boxes.remove(&demo(), KeepWorkspace).unwrap_err();

    assert_eq!(boxes.state(&demo()).unwrap(), Running);
    assert!(boxes.host.has(Home, "claude login"));
}

#[test]
fn list_names_agents_whose_remote_control_is_down() {
    let mut boxes = machine();
    boxes.create(&demo(), Refuse, &Choices::default()).unwrap();
    boxes.host.kill_remote(Agent::Codex);

    let listed = boxes.list().unwrap();

    assert_eq!(listed[0].unreachable, Ok(vec![Agent::Codex]));
}

#[test]
fn an_interrupted_removal_is_finished_by_removing_again() {
    let mut boxes = machine();
    boxes.create(&demo(), Refuse, &Choices::default()).unwrap();
    boxes.host.save(Workspace, "project");
    boxes.host.lose_power_at(Step::DeleteHome);
    boxes.remove(&demo(), KeepWorkspace).unwrap_err();
    boxes.host.reboot();
    assert_eq!(boxes.state(&demo()).unwrap(), RemovalInterrupted);
    assert_eq!(
        refusal(boxes.create(&demo(), Reuse, &Choices::default())),
        Some(Refusal::RemovalInterrupted)
    );

    boxes.remove(&demo(), KeepWorkspace).unwrap();

    assert!(matches!(boxes.state(&demo()).unwrap(), Kept { .. }));
    assert!(boxes.host.has(Workspace, "project"));
}

#[test]
fn a_kept_workspace_can_be_deleted_after_a_create_was_cut_off() {
    let mut boxes = machine();
    boxes.create(&demo(), Refuse, &Choices::default()).unwrap();
    boxes.remove(&demo(), KeepWorkspace).unwrap();
    boxes.host.lose_power_at(Step::CreateHome);
    boxes.create(&demo(), Reuse, &Choices::default()).unwrap_err();
    boxes.host.reboot();

    boxes.prepare_removal(&demo(), DeleteWorkspace).unwrap();
    boxes.remove(&demo(), DeleteWorkspace).unwrap();

    assert_eq!(boxes.state(&demo()).unwrap(), Absent);
}

#[test]
fn asking_about_a_removal_leaves_other_boxes_alone() {
    let mut boxes = machine();
    boxes.create(&demo(), Refuse, &Choices::default()).unwrap();
    boxes.host.lose_power_at(Step::CreateHome);
    boxes.create(&named("other"), Refuse, &Choices::default()).unwrap_err();
    boxes.host.reboot();

    boxes.prepare_removal(&demo(), DeleteWorkspace).unwrap();

    assert_eq!(boxes.state(&named("other")).unwrap(), CreationInterrupted);
}

#[test]
fn a_box_that_was_told_to_stop_does_not_count_as_running() {
    let mut boxes = machine();
    boxes.create(&demo(), Refuse, &Choices::default()).unwrap();
    boxes.host.fail_at(Step::Stop);
    boxes.stop(&demo()).unwrap_err();

    assert_eq!(boxes.state(&demo()).unwrap(), StillRunning);
    assert_eq!(refusal(boxes.require_running(&demo())), Some(Refusal::Stopped));
}

#[test]
fn undoing_a_create_never_deletes_a_folder_it_did_not_make() {
    for folder in [Workspace, Home] {
        let mut boxes = machine();
        boxes.host.restore_meanwhile(folder, "from a backup");

        boxes.create(&demo(), Refuse, &Choices::default()).unwrap_err();

        assert!(boxes.host.has(folder, "from a backup"));
    }
}

#[test]
fn undoing_a_create_after_a_power_loss_never_deletes_a_folder_it_did_not_make() {
    let mut boxes = machine();
    boxes.host.restore_meanwhile(Workspace, "from a backup");
    boxes.host.lose_power_at(Step::CreateWorkspace);
    boxes.create(&demo(), Refuse, &Choices::default()).unwrap_err();
    boxes.host.reboot();
    assert_eq!(boxes.state(&demo()).unwrap(), CreationInterrupted);

    boxes.create(&named("other"), Refuse, &Choices::default()).unwrap();

    assert!(boxes.host.has(Workspace, "from a backup"));
}

#[test]
fn a_box_can_be_stopped_when_the_disk_is_full() {
    let mut boxes = machine();
    boxes.create(&demo(), Refuse, &Choices::default()).unwrap();
    boxes.host.fail_at(Step::Define);

    boxes.stop(&demo()).unwrap_err();

    assert_eq!(boxes.state(&demo()).unwrap(), Down);
}

#[test]
fn a_box_that_lost_a_folder_can_be_stopped_for_good() {
    for folder in [Workspace, Home] {
        let mut boxes = machine();
        boxes.create(&demo(), Refuse, &Choices::default()).unwrap();
        boxes.host.lose(folder);

        boxes.stop(&demo()).unwrap();

        assert_eq!(boxes.state(&demo()).unwrap(), Missing(folder));
        boxes.host.put_back(folder);
        boxes.host.reboot();
        assert_eq!(boxes.state(&demo()).unwrap(), Stopped);
    }
}

#[test]
fn while_the_disk_is_nearly_full_no_box_is_created_or_started() {
    let mut boxes = machine();
    boxes.create(&demo(), Refuse, &Choices::default()).unwrap();
    boxes.stop(&demo()).unwrap();
    let full = Shortage::Disk { free: ByteSize::gb(41), needed: ByteSize::gb(50) };
    boxes.host.run_short_of(Some(full));

    assert_eq!(refusal(boxes.start(&demo())), Some(Refusal::Shortage(full)));
    assert_eq!(
        refusal(boxes.create(&named("other"), Refuse, &Choices::default())),
        Some(Refusal::Shortage(full))
    );
    assert_eq!(boxes.state(&named("other")).unwrap(), Absent);

    boxes.host.run_short_of(None);
    boxes.start(&demo()).unwrap();
}

#[test]
fn an_update_waits_until_the_box_starts_again_and_a_reboot_counts() {
    let mut boxes = machine();
    boxes.create(&demo(), Refuse, &Choices::default()).unwrap();
    boxes.host.update_image(Profile::Base);
    assert!(boxes.list().unwrap()[0].update_waiting);

    boxes.host.reboot();

    assert!(!boxes.list().unwrap()[0].update_waiting);
}

#[test]
fn a_box_full_of_processes_does_not_hide_the_others() {
    let mut boxes = machine();
    boxes.create(&demo(), Refuse, &Choices::default()).unwrap();
    boxes.create(&named("other"), Refuse, &Choices::default()).unwrap();
    boxes.host.fill_with_processes();

    let listed = boxes.list().unwrap();

    assert_eq!(listed[0].unreachable, Err(Trouble::TooManyProcesses));
    assert_eq!(listed[1].unreachable, Ok(vec![]));
}

#[test]
fn a_box_that_does_not_answer_does_not_hide_the_others() {
    let mut boxes = machine();
    boxes.create(&demo(), Refuse, &Choices::default()).unwrap();
    boxes.create(&named("other"), Refuse, &Choices::default()).unwrap();
    boxes.host.stop_answering();

    let listed = boxes.list().unwrap();

    assert_eq!(listed[0].unreachable, Err(Trouble::NotResponding));
    assert_eq!(listed[1].unreachable, Ok(vec![]));
}

#[test]
fn a_confirmed_removal_spares_a_box_that_was_created_meanwhile() {
    let mut boxes = machine();
    boxes.create(&demo(), Refuse, &Choices::default()).unwrap();
    boxes.remove(&demo(), KeepWorkspace).unwrap();
    let asked_about = boxes.prepare_removal(&demo(), DeleteWorkspace).unwrap();

    boxes.create(&demo(), Reuse, &Choices::default()).unwrap();

    let removed = boxes.remove_confirmed(&demo(), DeleteWorkspace, asked_about);
    assert_eq!(refusal(removed), Some(Refusal::Changed));
    assert_eq!(boxes.state(&demo()).unwrap(), Running);
}

#[test]
fn an_update_does_not_start_a_box_that_was_stopped_meanwhile() {
    let mut boxes = machine();
    boxes.create(&demo(), Refuse, &Choices::default()).unwrap();
    boxes.host.update_image(Profile::Base);
    boxes.stop(&demo()).unwrap();

    assert!(!boxes.restart_for_update(&demo()).unwrap());

    assert_eq!(boxes.state(&demo()).unwrap(), Stopped);
}

#[test]
fn a_box_that_could_not_start_again_is_not_stopped_by_a_restart() {
    let mut boxes = machine();
    boxes.create(&demo(), Refuse, &Choices::default()).unwrap();
    boxes.host.install_package("qemu");
    let shortage = Shortage::Disk { free: ByteSize::gb(40), needed: ByteSize::gb(50) };
    boxes.host.run_short_during_the_build(shortage);

    assert!(boxes.restart(&demo()).is_err());
    assert_eq!(boxes.state(&demo()).unwrap(), Running);
    assert!(boxes.host.has_package("qemu"));
}

#[test]
fn a_restart_that_is_cut_off_by_a_power_cut_still_ends_with_a_running_box() {
    let mut boxes = machine();
    boxes.create(&demo(), Refuse, &Choices::default()).unwrap();
    boxes.host.lose_power_at(Step::Start);
    assert!(boxes.restart(&demo()).is_err());

    boxes.host.reboot();
    assert_eq!(boxes.state(&demo()).unwrap(), Running);
}
