//! Finds what the owner may not want to publish. It catches carelessness, not intent: anything
//! compressed, encoded or paraphrased gets through.

use std::{env, fmt, fs, ops::Range};

use regex::bytes::{Captures, Regex};

use crate::{config::Places, links::Links, sign::visible};

/// Values on this machine that no project needs to contain, and formats of logins. What an earlier
/// pattern found is not reported again by a later one.
pub struct Known(Vec<Pattern>);

struct Pattern {
    kind: Kind,
    /// What counts is the last group, if there is one.
    regex: Regex,
    /// Short words appear in binary files by chance.
    only_in_text: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Kind {
    LinkKey,
    User,
    Home,
    Machine,
    /// A private key, or a login of an agent, GitHub or another common service, by its format.
    Secret(&'static str),
    /// By its name, such as `.env` or `auth.json`.
    File,
}

impl Kind {
    pub fn is_secret(self) -> bool {
        matches!(self, Self::LinkKey | Self::Secret(_))
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Match {
    /// Empty for the name of a branch.
    pub commit: String,
    pub place: Place,
    pub kind: Kind,
    /// The text around it, shortened. Keys and logins are masked, since a terminal has a history.
    pub excerpt: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Place {
    Branch,
    Author,
    Message,
    Name { file: String },
    Line { file: String, number: u32 },
}

/// A piece of text that would become public.
pub struct Added<'a> {
    pub commit: &'a str,
    pub place: Place,
    /// Not always text. In binary files only secrets and long values count, because short words
    /// appear in them by chance.
    pub text: &'a [u8],
}

/// Its start is enough to find one. The rest is masked too, up to its end or as far as its lines
/// go. Line breaks may be written as `\n`, and agents number lines when they read a file. A
/// quotation mark ends it, so it stays in one message.
const PRIVATE_KEY: &str = concat!(
    r"-----BEGIN [A-Z0-9 ]*PRIVATE KEY(?: BLOCK)?(?:-----(?:",
    r"(?:-{0,4}[^\x22-])*-----END [A-Z0-9 ]*PRIVATE KEY(?: BLOCK)?-----",
    r"|(?:(?:\\+[nr]|[\r\n])+(?:[ \t]|\\+t)*(?:[0-9]+(?:→|\\+t|[\t:|]) *)?[A-Za-z0-9+/=]{16,})*",
    r"))?"
);

/// Where a login can start. In a conversation, a line break before it is written as `\n`, `&`
/// sometimes as `\u0026`, and a color as `[32m`.
const START: &str = r"(?:\b|\\[nrt]|\\u[0-9a-f]{4}|\[[0-9;]*m)";

const SECRETS: &[(&str, &str)] = &[
    ("a GitHub login", r"gh[pousr]_[A-Za-z0-9]{30,}|github_pat_[A-Za-z0-9_]{40,}"),
    ("an Anthropic login", r"sk-ant-[A-Za-z0-9_-]{20,}"),
    ("an OpenAI key", r"sk-(?:proj-|svcacct-|admin-)?[A-Za-z0-9_-]{32,}"),
    ("a Google login", r"AIza[0-9A-Za-z_-]{35}|ya29\.[0-9A-Za-z_.-]{20,}|1//0[0-9A-Za-z_-]{30,}"),
    ("an AWS key", r"(?:AKIA|ASIA)[0-9A-Z]{16}\b"),
    ("a Slack login", r"xox[abeprs]-[0-9A-Za-z-]{10,}"),
    ("a Tailscale key", r"tskey-[a-z]+-[0-9A-Za-z-]{10,}"),
    ("a GitLab login", r"glpat-[0-9A-Za-z_-]{20,}"),
    ("an npm login", r"npm_[A-Za-z0-9]{36}"),
    ("a Hugging Face login", r"hf_[A-Za-z0-9]{30,}"),
    ("a login token", r"eyJ[0-9A-Za-z_-]{10,}\.eyJ[0-9A-Za-z_-]{10,}\.[0-9A-Za-z_-]{10,}"),
    (
        "a login in a header",
        r"(?i:authorization)[\x22'\\]*\s*[:=](?:[\s\x22'\\]|\\[nrt])*(?i:bearer|basic|token)(?:\s|\\+t)+([A-Za-z0-9+/_.=-]{8,})",
    ),
    (
        "a password in an address",
        r"[a-z][a-z0-9+]*://[^/\s:@'\x22]+:([^$<{/\s:@'\x22][^/\s:@'\x22]{2,})@",
    ),
];

const MASK: &str = "••••••";

pub struct Masked {
    pub text: Vec<u8>,
    pub count: usize,
}

/// Names that say nothing about anybody.
const COMMON_USERS: &[&str] = &["root", "user", "admin", "agent", "test"];

impl Known {
    /// `public` holds names that are published anyway: the owner's on commits and on GitHub.
    pub fn on_this_machine(places: &Places, links: Vec<Links>, public: &[&str]) -> Self {
        let is_public = |name: &str| {
            let words = public.iter().flat_map(|it| it.split(|c: char| !c.is_alphanumeric()));
            public.contains(&name) || words.into_iter().any(|it| it.eq_ignore_ascii_case(name))
        };
        let home = places.home.to_str().filter(|it| it.len() > 1).map(str::to_owned);
        let user = env::var("USER")
            .ok()
            .filter(|it| it.len() > 1 && !COMMON_USERS.contains(&it.as_str()) && !is_public(it));
        let read = |path| fs::read_to_string(path).unwrap_or_default();
        let system = read("/etc/os-release");
        let link_host = places.last_valid_settings().links.host.map(|it| it.to_string());
        let machine =
            machine_names(read("/proc/sys/kernel/hostname").trim(), &system, link_host.as_deref());
        Self::new(&links, home.as_deref(), &machine, user.as_deref())
    }

    /// Names are found as whole words.
    pub fn new(
        links: &[Links],
        home: Option<&str>,
        machine: &[String],
        user: Option<&str>,
    ) -> Self {
        let mut patterns = Vec::new();
        let mut add = |kind, only_in_text, regex: &str| {
            patterns.push(Pattern { kind, regex: Regex::new(regex).unwrap(), only_in_text });
        };
        add(Kind::LinkKey, false, "[?&]key=([0-9a-f]{32})");
        links.iter().for_each(|it| add(Kind::LinkKey, false, it.key.as_str()));
        add(Kind::Secret("a private key"), false, PRIVATE_KEY);
        SECRETS.iter().for_each(|(name, regex)| {
            add(Kind::Secret(name), false, &format!("{START}({regex})"));
        });
        // On Fedora Atomic, /home leads to /var/home.
        if let Some(home) = home.map(|it| it.strip_prefix("/var").unwrap_or(it)) {
            add(Kind::Home, false, &format!(r"{}\b{{end-half}}", regex::escape(home)));
        }
        let word = |it| format!(r"\b{{start-half}}{}\b{{end-half}}", regex::escape(it));
        for it in machine {
            add(Kind::Machine, !it.contains('.'), &format!("(?i){}", word(it)));
        }
        user.iter().for_each(|it| add(Kind::User, true, &word(it)));
        Self(patterns)
    }

    pub fn search(&self, added: &Added) -> Vec<Match> {
        let text = added.text;
        let is_text = str::from_utf8(text).is_ok();
        let mut found: Vec<(Kind, Range<usize>)> = Vec::new();
        let mut secrets = Vec::new();
        // What the patterns before this one cover, in order and without overlaps.
        let mut covered: Vec<Range<usize>> = Vec::new();
        for it in self.0.iter().filter(|it| is_text || !it.only_in_text) {
            let mut own = Vec::new();
            let mut next = 0;
            for groups in it.regex.captures_iter(text) {
                let at = last_group(&groups);
                while covered.get(next).is_some_and(|it| it.end <= at.start) {
                    next += 1;
                }
                // One of each kind is enough for a line.
                let is_new = !covered.get(next).is_some_and(|it| it.start <= at.start);
                if is_new && !found.iter().any(|(kind, _)| *kind == it.kind) {
                    found.push((it.kind, at.clone()));
                }
                own.push(at);
            }
            if it.kind.is_secret() {
                secrets.extend(own.iter().cloned());
            }
            covered.extend(own);
            covered = joined(covered);
        }
        if matches!(&added.place, Place::Name { file } if is_secret_file(file)) {
            found.push((Kind::File, 0..text.len()));
        }
        let secrets = joined(secrets);
        let to_match = |(kind, at)| Match {
            commit: added.commit.to_owned(),
            place: self.without_secrets(&added.place),
            kind,
            excerpt: excerpt(text, at, &secrets),
        };
        found.into_iter().map(to_match).collect()
    }

    /// For text that another box may read. Only logins and keys are masked, not names.
    pub fn without_secrets_in(&self, text: &[u8]) -> Masked {
        let secrets = self.0.iter().filter(|it| it.kind.is_secret());
        let found = secrets.flat_map(|it| it.regex.captures_iter(text).map(|it| last_group(&it)));
        let found = joined(found.collect());
        let mut masked = Vec::with_capacity(text.len());
        let mut next = 0;
        for it in &found {
            masked.extend_from_slice(&text[next..it.start]);
            masked.extend_from_slice(MASK.as_bytes());
            next = it.end;
        }
        masked.extend_from_slice(&text[next..]);
        Masked { text: masked, count: found.len() }
    }

    /// The name of a file can contain a key as well, and it is shown for every line in it.
    fn without_secrets(&self, place: &Place) -> Place {
        let masked = |file: &str| {
            let secrets = self.0.iter().filter(|it| it.kind.is_secret());
            let found = secrets.flat_map(|it| it.regex.find_iter(file.as_bytes()));
            let found = joined(found.map(|it| it.range()).collect());
            mask(file.as_bytes(), 0..file.len(), &found)
        };
        match place {
            Place::Name { file } => Place::Name { file: masked(file) },
            Place::Line { file, number } => Place::Line { file: masked(file), number: *number },
            other => other.clone(),
        }
    }
}

fn last_group(groups: &Captures) -> Range<usize> {
    groups.iter().flatten().last().map_or(0..0, |it| it.range())
}

/// Its short name, unless that is just the name of its system, such as `fedora` or `bazzite`, the
/// name in the private network, and that network itself.
fn machine_names(short: &str, system: &str, link_host: Option<&str>) -> Vec<String> {
    let mut names = Vec::new();
    let is_system = |name: &str| {
        let name = name.to_ascii_lowercase();
        ["localhost", "fedora", "linux"].contains(&name.as_str())
            || system.lines().any(|line| {
                let value = line.split_once('=').map_or("", |(_, value)| value.trim_matches('"'));
                value.to_ascii_lowercase().split_whitespace().any(|it| it == name)
            })
    };
    let first = short.split('.').next().unwrap_or(short);
    if first.len() > 1 && !is_system(first) {
        names.push(first.to_owned());
    }
    if let Some(host) = link_host.filter(|it| it.contains('.')) {
        names.push(host.to_owned());
        // `example.ts.net` belongs to one person, while `home.arpa` belongs to everybody.
        if let Some((_, network)) = host.split_once('.')
            && network.ends_with(".ts.net")
        {
            names.push(network.to_owned());
        }
    }
    names
}

fn is_secret_file(path: &str) -> bool {
    let name = path.rsplit('/').next().unwrap_or(path);
    let exact = [
        ".env",
        ".netrc",
        ".pypirc",
        ".git-credentials",
        ".credentials.json",
        "credentials.json",
        "auth.json",
        "id_rsa",
        "id_ecdsa",
        "id_ed25519",
    ];
    let is_example = ["example", "sample", "template", "dist", "test"];
    exact.contains(&name) || name.strip_prefix(".env.").is_some_and(|it| !is_example.contains(&it))
}

/// In order, with those that touch or overlap as one.
fn joined(mut ranges: Vec<Range<usize>>) -> Vec<Range<usize>> {
    ranges.sort_by_key(|it| it.start);
    let mut joined: Vec<Range<usize>> = Vec::new();
    for it in ranges {
        match joined.last_mut() {
            Some(last) if it.start <= last.end => last.end = last.end.max(it.end),
            _ => joined.push(it),
        }
    }
    joined
}

fn excerpt(text: &[u8], at: Range<usize>, secrets: &[Range<usize>]) -> String {
    const AROUND: usize = 40;
    let start = at.start.saturating_sub(AROUND);
    let end = (at.end + AROUND).min(text.len()).min(start + 4 * AROUND);
    let dots = |is_cut| if is_cut { "…" } else { "" };
    let part = mask(text, start..end, secrets);
    visible(format!("{}{part}{}", dots(start > 0), dots(end < text.len())).trim())
}

fn mask(text: &[u8], part: Range<usize>, secrets: &[Range<usize>]) -> String {
    let mut masked = String::new();
    let mut next = part.start;
    for it in secrets.iter().filter(|it| it.start < part.end && it.end > part.start) {
        masked += &String::from_utf8_lossy(&text[next..it.start.max(next)]);
        masked += MASK;
        next = it.end.min(part.end);
    }
    masked + &String::from_utf8_lossy(&text[next..part.end])
}

impl fmt::Display for Kind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::LinkKey => "the key of a link",
            Self::User => "your user name",
            Self::Home => "your home folder",
            Self::Machine => "a name of your machine or network",
            Self::Secret(name) => name,
            Self::File => "a file that usually holds logins",
        })
    }
}

impl fmt::Display for Place {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Branch => f.write_str("the name of the branch"),
            Self::Author => f.write_str("the author"),
            Self::Message => f.write_str("the message"),
            Self::Name { file } => write!(f, "{}, its name", visible(file)),
            Self::Line { file, number } => write!(f, "{}, line {number}", visible(file)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_machine_named_after_its_system_does_not_make_every_mention_of_it_private() {
        let bazzite = "NAME=\"Bazzite\"\nID=bazzite\nID_LIKE=\"fedora\"";
        let host = Some("bazzite.example.ts.net");
        assert_eq!(
            machine_names("bazzite", bazzite, host),
            ["bazzite.example.ts.net", "example.ts.net"]
        );
        assert_eq!(machine_names("workshop", bazzite, None), ["workshop"]);
    }

    #[test]
    fn a_folder_that_only_starts_like_the_home_is_another() {
        let known = Known::new(&[], Some("/var/home/ada"), &[], None);
        let search = |text: &str| {
            let added = Added { commit: "a", place: Place::Message, text: text.as_bytes() };
            known.search(&added).len()
        };
        assert_eq!(search("/home/ada/x") + search("cd /var/home/ada"), 2);
        assert_eq!(search("/home/adam"), 0);
    }
}
