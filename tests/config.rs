//! `true`, `sed` and the like stand in for the owner's editor.

use agentbako::config::{Edited, Settings, TEMPLATE, edit};

mod settings_file;
use settings_file::SettingsFile;

#[test]
fn the_first_use_leaves_a_file_that_explains_all_settings_and_changes_none() {
    let file = SettingsFile::missing();
    let edited = edit(&file.places(), "true", |_| false).unwrap();
    assert!(matches!(edited, Edited::Unchanged { is_new: true, .. }));
    assert_eq!(file.text(), TEMPLATE);
}

#[test]
fn a_mistake_never_reaches_the_file() {
    let file = SettingsFile::with("[box]\ncpus = 8\n");
    file.edit_with("sed -i s/8/lots/").give_up();
    assert_eq!(file.text(), "[box]\ncpus = 8\n");
}

#[test]
fn a_file_with_a_mistake_can_be_opened_and_corrected() {
    let file = SettingsFile::with("[box]\ncpus = lots # for builds\n");
    file.edit_with("sed -i s/lots/8/").save();
    assert_eq!(file.text(), "[box]\ncpus = 8 # for builds\n");
}

#[test]
fn settings_from_a_newer_version_are_named_and_not_written_into_the_file() {
    let text = "auto_update = false\n[box]\n#cpus = 4\n[links]\n";
    let file = SettingsFile::with(text);
    let unmentioned = file.edit_with("echo '# mine' >>").save();
    assert_eq!(
        unmentioned,
        ["max_memory_used", "min_disk_free", "processes", "host", "to", "from"]
    );
    assert_eq!(file.text(), format!("{text}# mine\n"));
}

#[test]
fn a_change_by_another_program_is_not_overwritten() {
    let file = SettingsFile::with("[box]\ncpus = 8\n");
    let other =
        format!("echo '[box]\ncpus = 2' > {}; echo >>", file.places().settings_file().display());
    assert!(file.edit_with(&other).fail().contains("config-not-saved.toml"));
    assert_eq!(file.text(), "[box]\ncpus = 2\n");
}

#[test]
fn a_link_into_a_folder_of_dotfiles_stays_a_link() {
    let file = SettingsFile::with("");
    let path = file.places().settings_file();
    let dotfile = path.with_file_name("dotfile");
    std::fs::rename(&path, &dotfile).unwrap();
    std::os::unix::fs::symlink("dotfile", &path).unwrap();

    file.edit_with("echo 'auto_update = false' >").save();
    assert!(path.is_symlink());
    assert_eq!(std::fs::read_to_string(dotfile).unwrap(), "auto_update = false\n");
}

#[test]
fn every_way_to_write_a_setting_counts_as_mentioning_it() {
    let file =
        SettingsFile::with("box = { cpus = 8, processes = 100 }\nlinks.host = \"a.example\"\n");
    assert_eq!(
        file.edit_with("echo >>").save(),
        ["auto_update", "max_memory_used", "min_disk_free", "to", "from"]
    );
}

#[test]
fn a_mistake_can_be_corrected_in_the_same_go() {
    let file = SettingsFile::with("");
    let tries = std::cell::Cell::new(0);
    let editor = "f() { if [ -s \"$1\" ]; then echo 'auto_update = false' > \"$1\"; else echo nonsense > \"$1\"; fi; }; f";
    let edited = edit(&file.places(), editor, |_| {
        tries.set(tries.get() + 1);
        true
    });
    assert!(matches!(edited.unwrap(), Edited::Saved { .. }) && tries.get() == 1);
    assert_eq!(file.text(), "auto_update = false\n");
}

#[test]
fn only_settings_that_a_box_gets_at_its_start_need_a_restart() {
    let app = "app".parse().unwrap();
    let needs_restart = |text: &str| {
        let file = SettingsFile::with(text);
        Settings::default().needs_restart(&file.places().settings().unwrap(), &app)
    };
    assert!(needs_restart("[box]\ncpus = 8") && needs_restart("[links]\nhost = \"a.example\""));
    assert!(!needs_restart("auto_update = false\nmin_disk_free = \"5GB\""));
    assert!(
        needs_restart("feedback.to = \"app\"")
            && !needs_restart("feedback.to = \"lab\"")
            && !needs_restart("feedback.from = [\"app\"]")
    );
}

#[test]
fn an_editor_that_does_not_wait_is_not_reported_as_saved() {
    let file = SettingsFile::with("[box]\ncpus = 8\n");
    let edited = edit(&file.places(), "true", |_| false).unwrap();
    let Edited::Unchanged { is_new: false, unmentioned } = edited else { panic!() };
    // Those that a new version brought are named all the same.
    assert!(unmentioned.contains(&"auto_update"));
}
