use std::{
    env, fs, io,
    num::NonZeroU32,
    path::{Path, PathBuf},
    process::Command,
};

use anyhow::{Context, bail, ensure};
use bytesize::ByteSize;
use serde::Deserialize;

use crate::{
    feedback::FeedbackSettings,
    links::LinkHost,
    name::BoxName,
    podman::{self, Undoable},
};

/// What `agentbako config` starts from if there is no file. Every setting is commented out, so that a new version
/// can still change a default.
pub const TEMPLATE: &str = include_str!("../host/config.toml");

/// The owner's folders.
#[derive(Clone, Debug)]
pub struct Places {
    pub home: PathBuf,
    /// Usually `~/.local/share`.
    pub data: PathBuf,
    /// Usually `~/.config`.
    pub config: PathBuf,
}

impl Places {
    pub fn find() -> anyhow::Result<Self> {
        let home = PathBuf::from(env::var_os("HOME").context("HOME is not set")?);
        let folder = |variable: &str, default: &str| {
            let path = env::var_os(variable).map(PathBuf::from);
            path.filter(|path| path.is_absolute()).unwrap_or_else(|| home.join(default))
        };
        let data = folder("XDG_DATA_HOME", ".local/share");
        let config = folder("XDG_CONFIG_HOME", ".config");
        Ok(Self { data, config, home })
    }

    pub fn settings(&self) -> anyhow::Result<Settings> {
        Settings::load(&self.settings_file())
    }

    /// For everything that must go on despite a mistake in the file: the settings as they were
    /// before it, even if the machine was restarted since.
    pub fn last_valid_settings(&self) -> Settings {
        let copy = self.data.join("agentbako/valid-config.toml");
        let saved = fs::read_to_string(&copy);
        match fs::read_to_string(self.settings_file()) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                // Otherwise a mistake in a later file would bring these back.
                let _ = fs::remove_file(&copy);
                return Settings::default();
            }
            Ok(text) => {
                if let Ok(settings) = Settings::parse(&text) {
                    if saved.ok().as_ref() != Some(&text) {
                        let _ = fs::create_dir_all(self.data.join("agentbako"));
                        let _ = podman::write(&copy, &text);
                    }
                    return settings;
                }
            }
            Err(_) => {}
        }
        saved.ok().and_then(|text| Settings::parse(&text).ok()).unwrap_or_default()
    }

    pub fn settings_file(&self) -> PathBuf {
        self.config.join("agentbako/config.toml")
    }

    /// Where the services expect agentbako.
    pub fn program(&self) -> PathBuf {
        self.home.join(".local/bin/agentbako")
    }
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Settings {
    pub auto_update: bool,
    /// Of the whole machine. Boxes give way first.
    pub max_memory_used: Percent,
    /// Below this, boxes are stopped.
    pub min_disk_free: ByteSize,
    #[serde(rename = "box")]
    pub per_box: PerBox,
    pub links: LinkSettings,
    pub feedback: FeedbackSettings,
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct PerBox {
    pub cpus: NonZeroU32,
    pub processes: NonZeroU32,
}

/// Off without a host.
#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct LinkSettings {
    pub host: Option<LinkHost>,
}

/// Written as "90%".
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(try_from = "String")]
pub struct Percent(u64);

impl Percent {
    pub fn get(self) -> u64 {
        self.0
    }
}

impl TryFrom<String> for Percent {
    type Error = anyhow::Error;
    fn try_from(text: String) -> anyhow::Result<Self> {
        let number = text.strip_suffix('%').and_then(|number| number.parse().ok());
        let percent = number.filter(|percent| (10..=95).contains(percent));
        percent.map(Self).context("must be between \"10%\" and \"95%\"")
    }
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            auto_update: true,
            max_memory_used: Percent(90),
            min_disk_free: ByteSize::gb(50),
            per_box: PerBox::default(),
            links: LinkSettings::default(),
            feedback: FeedbackSettings::default(),
        }
    }
}

impl Default for PerBox {
    fn default() -> Self {
        Self { cpus: NonZeroU32::new(4).unwrap(), processes: NonZeroU32::new(4096).unwrap() }
    }
}

/// What came of editing the file.
pub enum Edited {
    /// The owner gave up on a file with a mistake. The old one is as it was.
    Discarded,
    /// The owner changed nothing, or the editor did not wait for them.
    Unchanged {
        /// There was no file before.
        is_new: bool,
    },
    Saved {
        /// The last valid ones.
        before: Box<Settings>,
        after: Box<Settings>,
    },
}

/// As Git does it: a command for the shell, which may contain arguments.
pub fn editor() -> String {
    let named = |variable| env::var(variable).ok().filter(|it| !it.trim().is_empty());
    named("VISUAL").or_else(|| named("EDITOR")).unwrap_or_else(|| "nano".into())
}

/// Opens a copy in the editor and replaces the file only with one that is valid. If there is no
/// file, the copy starts as `TEMPLATE`. Otherwise it also shows the settings that the file lacks. A link, such as into a folder of dotfiles, stays one.
/// Fails if the file was changed elsewhere in the meantime.
pub fn edit(
    places: &Places,
    editor: &str,
    try_again: impl Fn(&anyhow::Error) -> bool,
) -> anyhow::Result<Edited> {
    let file = places.settings_file();
    // A link that leads nowhere is still a link: the file appears where it points.
    let file = match fs::read_link(&file) {
        Ok(target) => file.parent().context("a file needs a folder")?.join(target),
        Err(_) => file,
    };
    let old = podman::read(&file)?;
    let before = places.last_valid_settings();
    let own_folder = places.data.join("agentbako");
    fs::create_dir_all(&own_folder)?;
    let folder = tempfile::tempdir_in(&own_folder)?;
    let copy = folder.path().join("config.toml");
    let shown = old.as_deref().map_or(TEMPLATE.to_owned(), with_missing);
    fs::write(&copy, &shown)?;
    loop {
        run_editor(editor, &copy)?;
        let text = fs::read_to_string(&copy).context("the editor left no file")?;
        let after = match Settings::parse(&text) {
            Ok(after) => after,
            Err(error) if try_again(&error) => continue,
            Err(_) => return Ok(Edited::Discarded),
        };
        let _lock =
            podman::lock_file(&own_folder.join("config.lock"), "Waiting for another editor")?;
        if podman::read(&file)? != old {
            let kept = own_folder.join("config-not-saved.toml");
            podman::write(&kept, &text)?;
            bail!(
                "{} was changed by another program meanwhile. Your version is in {}",
                file.display(),
                kept.display()
            );
        }
        let is_new = old.is_none();
        if text == shown && !is_new {
            return Ok(Edited::Unchanged { is_new });
        }
        fs::create_dir_all(file.parent().context("a file needs a folder")?)?;
        podman::replace(&file, &text)?;
        return Ok(match text == shown {
            true => Edited::Unchanged { is_new },
            false => Edited::Saved { before: before.into(), after: after.into() },
        });
    }
}

fn run_editor(editor: &str, file: &Path) -> anyhow::Result<()> {
    // Ctrl+C belongs to the editor meanwhile.
    let undoable = Undoable::begin();
    let mut shell = Command::new("sh");
    let status = shell.args(["-c", &format!("{editor} \"$@\""), "sh"]).arg(file).status();
    drop(undoable);
    podman::forget_interrupt();
    ensure!(
        status?.success(),
        "the editor failed, so nothing was changed. To use another one, set EDITOR: {editor}"
    );
    Ok(())
}

/// One that the template explains, still commented out.
struct Explained<'a> {
    section: Option<&'a str>,
    key: &'a str,
    /// With the lines above it that explain it.
    text: String,
}

/// The settings in the template, and what is above each section, with its name in brackets.
fn explained(template: &str) -> (Vec<Explained<'_>>, Vec<(&str, String)>) {
    let mut settings = Vec::new();
    let mut sections = Vec::new();
    let mut section = None;
    let mut above = String::new();
    for line in template.lines() {
        // Explanations start with a space after the sign.
        let setting = line.strip_prefix('#').filter(|it| !it.starts_with(' '));
        let text = format!("{above}{line}\n");
        if let Some(name) = section_name(line) {
            section = Some(name);
            sections.push((name, text));
        } else if let Some((key, _)) = setting.and_then(|it| it.split_once(" = ")) {
            settings.push(Explained { section, key, text });
        } else {
            above = if line.is_empty() { String::new() } else { text };
            continue;
        }
        above.clear();
    }
    (settings, sections)
}

fn section_name(line: &str) -> Option<&str> {
    let line = line.split('#').next().unwrap_or_default().trim();
    Some(line.strip_prefix('[')?.strip_suffix(']')?.trim())
}

/// Adds the settings that the file mentions nowhere, as the template explains them. They are
/// commented out, so nothing changes, and the owner's lines stay as they are.
fn with_missing(text: &str) -> String {
    let Ok(table) = text.parse::<toml::Table>() else { return text.to_owned() };
    let is_commented_out = |key: &str| {
        text.lines().any(|line| {
            let line = line.trim_start().strip_prefix('#').unwrap_or_default().trim_start();
            line.strip_prefix(key).is_some_and(|rest| rest.trim_start().starts_with('='))
        })
    };
    let (mut settings, sections) = explained(TEMPLATE);
    settings.retain(|it| {
        let is_set = match it.section {
            None => table.contains_key(it.key),
            Some(name) => table.get(name).is_some_and(|section| section.get(it.key).is_some()),
        };
        !is_set && !is_commented_out(it.key)
    });
    let missing_in = |section: Option<&str>| -> Vec<&str> {
        let own = settings.iter().filter(|it| it.section == section);
        own.map(|it| it.text.as_str()).collect()
    };

    let lines: Vec<_> = text.lines().collect();
    // Everything after the first section would belong to that. What is written right above it stays there.
    let first = lines.iter().position(|it| it.trim_start().starts_with('[')).unwrap_or(lines.len());
    let above = lines[..first].iter().rev().take_while(|it| it.starts_with('#')).count();
    let mut added = String::new();
    for (number, line) in lines.iter().enumerate() {
        if number == first - above {
            missing_in(None).iter().for_each(|it| added += &format!("{it}\n"));
        }
        added += &format!("{line}\n");
        section_name(line)
            .map(|it| missing_in(Some(it)).concat())
            .iter()
            .for_each(|it| added += it);
    }
    if lines.len() == first - above {
        missing_in(None).iter().for_each(|it| added += &format!("\n{it}"));
    }
    for (name, heading) in sections {
        let missing = missing_in(Some(name));
        if !table.contains_key(name) && !missing.is_empty() {
            added += &format!("\n{heading}{}", missing.concat());
        }
    }
    // Text can look like a section without being one, such as in a string of several lines.
    let values = |text: &str| {
        let mut table = text.parse::<toml::Table>().ok()?;
        table.retain(|_, it| it.as_table().is_none_or(|section| !section.is_empty()));
        Some(table)
    };
    if values(&added) == values(text) { added } else { text.to_owned() }
}

impl Settings {
    /// Whether this box has to restart. Other settings apply at once, because the services read the
    /// file again and again.
    pub fn needs_restart(&self, after: &Self, name: &BoxName) -> bool {
        self.per_box != after.per_box
            || self.links != after.links
            || (self.feedback.to != after.feedback.to && after.feedback.to.as_ref() == Some(name))
    }

    fn load(path: &Path) -> anyhow::Result<Self> {
        match fs::read_to_string(path) {
            Ok(text) => Self::parse(&text),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Self::default()),
            Err(error) => Err(error.into()),
        }
        .with_context(|| format!("could not read {}", path.display()))
    }

    fn parse(text: &str) -> anyhow::Result<Self> {
        Ok(toml::from_str(text)?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unset_settings_keep_their_defaults() {
        let settings = Settings::parse("min_disk_free = \"20G\"\n[box]\ncpus = 8").unwrap();
        assert_eq!(settings.min_disk_free, ByteSize::gb(20));
        assert_eq!(settings.per_box.cpus.get(), 8);
        assert_eq!(settings.per_box.processes, PerBox::default().processes);
        assert_eq!(settings.max_memory_used, Percent(90));
    }

    #[test]
    fn a_mistake_does_not_change_the_settings_that_protect_the_machine() {
        let folder = tempfile::tempdir().unwrap();
        let at = |name: &str| folder.path().join(name);
        let places = Places { home: at("home"), data: at("data"), config: at("config") };
        fs::create_dir_all(at("config/agentbako")).unwrap();
        let file = places.settings_file();
        assert_eq!(places.last_valid_settings(), Settings::default());

        fs::write(&file, "auto_update = false\nmin_disk_free = \"5GB\"").unwrap();
        let valid = places.last_valid_settings();
        assert_eq!(valid.min_disk_free, ByteSize::gb(5));

        fs::write(&file, "auto_update = nope").unwrap();
        assert!(places.settings().is_err());
        assert_eq!(places.last_valid_settings(), valid);
    }

    #[test]
    fn the_file_that_doctor_writes_changes_nothing_and_shows_the_real_defaults() {
        assert_eq!(Settings::parse(TEMPLATE).unwrap(), Settings::default());

        let is_text = |line: &&str| !line.starts_with("# ");
        let settings: Vec<_> =
            TEMPLATE.lines().filter(is_text).map(|line| line.trim_start_matches('#')).collect();
        let mut settings = Settings::parse(&settings.join("\n")).unwrap();
        assert!(settings.links.host.take().is_some());
        assert!(settings.feedback.to.take().is_some());
        assert_eq!(std::mem::take(&mut settings.feedback.from).len(), 2);
        assert_eq!(settings, Settings::default());
    }

    #[test]
    fn mistakes_are_reported_instead_of_ignored() {
        for text in [
            "memmory = \"8G\"",
            "min_disk_free = \"lots\"",
            "max_memory_used = \"100%\"",
            "[box]\ncpus = 0",
        ] {
            assert!(Settings::parse(text).is_err(), "{text}");
        }
    }
}
