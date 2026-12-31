//! Everything a box tells its agents. It is written before every start into one folder, which the
//! box sees read-only as /etc/agentbako. The image links each agent to it. The project's own
//! AGENTS.md is not part of this: agents find it in /workspace themselves.

use std::{
    borrow::Cow,
    fs::{self, Permissions},
    os::unix::fs::PermissionsExt,
    path::Path,
};

use crate::{
    choices::{Choices, Profile, Workflow},
    name::BoxName,
    podman::write_readable,
};

/// One author's share of the instructions. Layers do not refer to each other.
#[derive(Clone, Debug)]
pub struct Layer {
    /// Named by `check-instructions`.
    pub source: &'static str,
    pub rules: Cow<'static, str>,
    pub skills: &'static [Skill],
}

#[derive(Clone, Copy, Debug)]
pub struct Skill {
    pub name: &'static str,
    pub text: &'static str,
}

macro_rules! layer {
    ($source:literal, $folder:literal $(, $skill:literal)*) => {
        Layer {
            source: $source,
            rules: Cow::Borrowed(include_str!(concat!("../", $folder, "/AGENTS.md"))),
            skills: &[$(Skill {
                name: $skill,
                text: include_str!(concat!("../", $folder, "/skills/", $skill, "/SKILL.md")),
            }),*],
        }
    };
}

const BOX: Layer = layer!("box", "instructions", "manage-services");
const BASE: Layer = layer!("profile", "profiles/base", "use-browser");
const GTK: Layer = layer!("profile", "profiles/gtk", "check-gtk-app");
const SOFTWARE: Layer =
    layer!("workflow", "workflows/software", "review-change", "show-change", "test-behavior");

pub fn layers(name: &BoxName, choices: &Choices) -> Vec<Layer> {
    let rules = BOX.rules.replace("{name}", &name.to_string()).into();
    let mut layers = vec![Layer { rules, ..BOX }, BASE];
    match choices.profile {
        Profile::Base => {}
        Profile::Gtk => layers.push(GTK),
    }
    match choices.workflow {
        Workflow::None => {}
        Workflow::Software => layers.push(SOFTWARE),
    }
    layers
}

/// Agents load only one file besides the project's, so all rules go into it.
pub fn rules(layers: &[Layer]) -> String {
    layers.iter().map(|it| it.rules.trim()).collect::<Vec<_>>().join("\n\n") + "\n"
}

/// The box is down, so nothing reads the folder. A write that was cut off is repeated by the next
/// start.
pub fn write(folder: &Path, layers: &[Layer]) -> anyhow::Result<()> {
    let skills = folder.join("skills");
    if skills.exists() {
        fs::remove_dir_all(&skills)?;
    }
    for folder in [folder, &skills] {
        create_folder(folder)?;
    }
    write_readable(&folder.join("AGENTS.md"), &rules(layers))?;
    for skill in layers.iter().flat_map(|it| it.skills) {
        create_folder(&skills.join(skill.name))?;
        write_readable(&skills.join(skill.name).join("SKILL.md"), skill.text)?;
    }
    Ok(())
}

/// Agents are other users, whatever the owner's umask says.
fn create_folder(path: &Path) -> anyhow::Result<()> {
    fs::create_dir_all(path)?;
    Ok(fs::set_permissions(path, Permissions::from_mode(0o755))?)
}
