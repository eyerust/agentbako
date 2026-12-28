//! What the owner chooses when creating a box. It holds until the box is removed. The contents
//! behind a choice may change, and arrive when the box next starts.

use std::{convert::Infallible, fmt, path::PathBuf, str::FromStr};

use clap::ValueEnum;

use crate::devices::Device;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Choices {
    pub profile: Profile,
    pub workflow: Workflow,
    pub git: Git,
    pub kvm: bool,
    pub gpu: bool,
}

impl Choices {
    pub const NONE: Self = Self {
        profile: Profile::Base,
        workflow: Workflow::None,
        git: Git::None,
        kvm: false,
        gpu: false,
    };

    pub fn devices(&self) -> Vec<Device> {
        let chosen = |it: &Device| match it {
            Device::Kvm => self.kvm,
            Device::Gpu => self.gpu,
        };
        Device::ALL.into_iter().filter(chosen).collect()
    }
}

/// The programs in a box. Each profile is an image.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, ValueEnum)]
pub enum Profile {
    /// The agents, Node, just, difit and a browser
    Base,
    /// Adds Rust, GTK 4, libadwaita, Flatpak and Broadway
    Gtk,
}

/// How agents should work: rules and skills.
#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum Workflow {
    /// No rules beyond the facts about the box
    None,
    /// Design, build and review software with you
    Software,
}

/// Whose name commits carry, and which key signs them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Git {
    /// Commits are made as `agent` and cannot be signed.
    None,
    /// A Git configuration file on the host, read again at every start.
    File(PathBuf),
}

/// Boxes from before there was a choice.
impl Default for Choices {
    fn default() -> Self {
        Self::NONE
    }
}

impl fmt::Display for Profile {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Base => "base",
            Self::Gtk => "gtk",
        })
    }
}

impl fmt::Display for Workflow {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::None => "none",
            Self::Software => "software",
        })
    }
}

impl fmt::Display for Git {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::None => f.write_str("none"),
            Self::File(path) => path.display().fmt(f),
        }
    }
}

impl FromStr for Git {
    type Err = Infallible;
    fn from_str(text: &str) -> Result<Self, Infallible> {
        Ok(if text == "none" { Self::None } else { Self::File(text.into()) })
    }
}
