//! Links to web pages in a box. Each box has two, which stay the same until it is removed.

use std::{fmt, ops::Range, str::FromStr};

use anyhow::{Context, ensure};
use rustix::rand::{GetRandomFlags, getrandom};
use serde::Deserialize;

use crate::{instructions::Layer, name::BoxName};

/// What the owner can open. Each has a fixed port inside every box, since boxes share no network.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Page {
    /// difit
    Review,
    /// A web prototype, or a GTK app through Broadway
    Preview,
}

impl Page {
    pub const ALL: [Self; 2] = [Self::Review, Self::Preview];

    pub fn title(self) -> &'static str {
        match self {
            Self::Review => "Review",
            Self::Preview => "Preview",
        }
    }

    pub fn port_in_box(self) -> u16 {
        match self {
            Self::Review => 4966,
            Self::Preview => 8080,
        }
    }
}

/// Two neighbors on the owner's machine: one for each page.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Ports {
    first: u16,
}

impl Ports {
    /// Fixed, so that one firewall rule covers every box there will be.
    pub const ALL: Range<u16> = 28100..28200;

    /// The next ones after those that were handed out last. To a browser, a new box on the ports of
    /// a removed one is the same website, and a tab of the old one could control it. So ports come
    /// back only after all others had their turn. None if all are taken. `is_free` asks the
    /// machine, where any program may use a port.
    pub fn next(last: Option<Self>, used: &[Self], is_free: impl Fn(u16) -> bool) -> Option<Self> {
        let start = last.map_or(Self::ALL.start, |it| it.first + 2);
        (start..Self::ALL.end)
            .chain(Self::ALL.start..start)
            .step_by(2)
            .map(|first| Self { first })
            .find(|it| !used.contains(it) && Page::ALL.iter().all(|page| is_free(it.of(*page))))
    }

    /// None if no box can have them.
    pub fn starting_at(first: u16) -> Option<Self> {
        Self::ALL.step_by(2).any(|it| it == first).then_some(Self { first })
    }

    pub fn first(self) -> u16 {
        self.first
    }

    pub fn of(self, page: Page) -> u16 {
        match page {
            Page::Review => self.first,
            Page::Preview => self.first + 1,
        }
    }
}

/// Opens both pages of one box. Other boxes can reach the ports, so this is what keeps them out.
#[derive(Clone, PartialEq, Eq)]
pub struct Key(String);

impl Key {
    /// 128 random bits.
    pub fn new() -> anyhow::Result<Self> {
        let mut bytes = [0; 16];
        // The kernel fills so few bytes completely or not at all.
        let count = getrandom(&mut bytes, GetRandomFlags::empty())?;
        ensure!(count == bytes.len(), "the kernel gave no random numbers");
        Ok(Self(bytes.iter().map(|byte| format!("{byte:02x}")).collect()))
    }

    /// Takes the same time wherever the first difference is.
    pub fn is(&self, other: &[u8]) -> bool {
        let pairs = self.0.bytes().zip(other.iter().copied());
        self.0.len() == other.len() && pairs.fold(0, |all, (a, b)| all | (a ^ b)) == 0
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// Written to the box's unit file as `Links=28100 KEY`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Links {
    pub ports: Ports,
    pub key: Key,
}

impl Links {
    pub fn url(&self, host: &LinkHost, page: Page) -> String {
        format!("http://{host}:{}/?key={}", self.ports.of(page), self.key.as_str())
    }

    /// What agents copy into their messages.
    pub fn markdown(&self, name: &BoxName, host: &LinkHost, page: Page) -> String {
        format!("[{} {name}]({})", page.title(), self.url(host, page))
    }

    /// Only for boxes on a machine where links are on, so agents never offer one that cannot work.
    pub fn layer(&self, name: &BoxName, host: &LinkHost) -> Layer {
        let rules = include_str!("../instructions/links.md")
            .replace("{review}", &self.markdown(name, host, Page::Review))
            .replace("{preview}", &self.markdown(name, host, Page::Preview));
        Layer { source: "links", rules: rules.into(), skills: &[] }
    }
}

/// A name or IPv4 address that leads to this machine in the owner's private network. Without
/// `http://` and port.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(try_from = "String")]
pub struct LinkHost(String);

impl TryFrom<String> for LinkHost {
    type Error = anyhow::Error;
    fn try_from(text: String) -> anyhow::Result<Self> {
        let is_plain = |c: char| c.is_ascii_alphanumeric() || c == '.' || c == '-';
        ensure!(
            !text.is_empty() && text.chars().all(is_plain),
            "must be a name or an IPv4 address, without http:// and port"
        );
        Ok(Self(text))
    }
}

impl fmt::Display for LinkHost {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl fmt::Display for Links {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} {}", self.ports.first, self.key.as_str())
    }
}

impl FromStr for Links {
    type Err = anyhow::Error;
    fn from_str(text: &str) -> anyhow::Result<Self> {
        let (first, key) = text.split_once(' ').context("a port and a key are needed")?;
        let ports = Ports::starting_at(first.parse()?).context("no port for links")?;
        ensure!(key.len() == 32 && key.chars().all(|c| c.is_ascii_hexdigit()), "invalid key");
        Ok(Self { ports, key: Key(key.into()) })
    }
}

/// Kept out of logs.
impl fmt::Debug for Key {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Key")
    }
}
