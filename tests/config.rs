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

/// The editor adds a line, or nothing would be saved.
#[test]
fn settings_from_a_newer_version_are_shown_where_they_belong() {
    let file = SettingsFile::with(
        "auto_update = false # mine\n\n# For builds\n[box]\n#cpus = 4\n[links]\nhost = \"a.example\"\n",
    );
    let before = file.places().settings().unwrap();
    file.edit_with("echo '# end' >>").save();

    let expected = r#"auto_update = false # mine

# Of the whole machine's memory. Boxes give way first
#max_memory_used = "90%"

# Below this, all boxes are stopped
#min_disk_free = "50GB"

# For builds
[box]
#processes = 4096
#cpus = 4
[links]
host = "a.example"

# Let one box learn from the conversations of agents in others. Copied only when you run
# agentbako collect. Restart the box that receives them once. Off without it
[feedback]
#to = "agentbako"
#from = ["my-app", "site"]
# end
"#;
    assert_eq!(file.text(), expected);
    assert_eq!(file.places().settings().unwrap(), before);
}

#[test]
fn settings_that_were_only_shown_are_not_written_into_the_file() {
    let file = SettingsFile::with("[box]\ncpus = 8\n");
    let edited = edit(&file.places(), "true", |_| false).unwrap();
    assert!(matches!(edited, Edited::Unchanged { is_new: false }));
    assert_eq!(file.text(), "[box]\ncpus = 8\n");
}

#[test]
fn a_shown_setting_works_once_its_sign_is_removed() {
    let file = SettingsFile::with("[box]\ncpus = 8\n");
    file.edit_with(
        "sed -i 's/^#to/to/; s/^#proc/proc/; s/^#auto_update = true/auto_update = false/'",
    )
    .save();
    let settings = file.places().settings().unwrap();
    assert_eq!(settings.feedback.to, Some("agentbako".parse().unwrap()));
    assert!(!settings.auto_update && settings.per_box.cpus.get() == 8);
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
fn a_file_written_in_an_unusual_way_is_never_broken() {
    let in_one_line = "auto_update = true\nmax_memory_used = \"90%\"\nmin_disk_free = \"9GB\"\n\
                       box = { cpus = 8 }\nfeedback.to = \"lab\"\n";
    let like_a_section = "note = \"\"\"\n[box]\n\"\"\"\n";
    assert_eq!(shown(like_a_section), like_a_section);
    let text = shown(in_one_line);
    assert!(text.starts_with(in_one_line) && text.contains("#host") && !text.contains("[box]"));
    assert!(SettingsFile::with(&text).places().settings().is_ok(), "{text}");
}

#[test]
fn missing_sections_come_in_the_order_of_the_template() {
    let text = shown("[box]\ncpus = 8\n");
    assert!(text.find("[links]").unwrap() < text.find("[feedback]").unwrap(), "{text}");
}

/// In the editor.
fn shown(text: &str) -> String {
    let file = SettingsFile::with(text);
    let copy = file.places().settings_file().with_file_name("shown");
    let editor = format!("f() {{ cp \"$1\" {}; }}; f", copy.display());
    let _ = edit(&file.places(), &editor, |_| false);
    std::fs::read_to_string(copy).unwrap()
}

#[test]
fn a_mistake_can_be_corrected_in_the_same_go() {
    let file = SettingsFile::with("");
    let tries = std::cell::Cell::new(0);
    let editor = "f() { if grep -q nonsense \"$1\"; then echo 'auto_update = false' > \"$1\"; else echo nonsense > \"$1\"; fi; }; f";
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
    assert!(matches!(edited, Edited::Unchanged { is_new: false }));
}
