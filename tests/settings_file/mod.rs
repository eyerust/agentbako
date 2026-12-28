use std::fs;

use agentbako::config::{Edited, Places, edit};
use tempfile::TempDir;

pub struct SettingsFile {
    folder: TempDir,
}

pub struct Editing<'a> {
    file: &'a SettingsFile,
    editor: &'a str,
}

impl SettingsFile {
    pub fn missing() -> Self {
        Self { folder: tempfile::tempdir().unwrap() }
    }

    pub fn with(text: &str) -> Self {
        let it = Self::missing();
        fs::create_dir_all(it.folder.path().join("config/agentbako")).unwrap();
        fs::write(it.places().settings_file(), text).unwrap();
        it
    }

    pub fn places(&self) -> Places {
        let at = |name: &str| self.folder.path().join(name);
        Places { home: at("home"), data: at("data"), config: at("config") }
    }

    pub fn text(&self) -> String {
        fs::read_to_string(self.places().settings_file()).unwrap()
    }

    pub fn edit_with<'a>(&'a self, editor: &'a str) -> Editing<'a> {
        Editing { file: self, editor }
    }
}

impl Editing<'_> {
    /// Answers no to "Edit it again?"
    pub fn give_up(self) {
        let edited = edit(&self.file.places(), self.editor, |_| false).unwrap();
        assert!(matches!(edited, Edited::Discarded));
    }

    /// Returns the names of settings that the file does not mention.
    pub fn save(self) -> Vec<&'static str> {
        match edit(&self.file.places(), self.editor, |error| panic!("{error:#}")).unwrap() {
            Edited::Saved { unmentioned, .. } => unmentioned,
            Edited::Discarded | Edited::Unchanged { .. } => panic!("nothing was saved"),
        }
    }

    pub fn fail(self) -> String {
        format!("{:#}", edit(&self.file.places(), self.editor, |_| false).err().unwrap())
    }
}
