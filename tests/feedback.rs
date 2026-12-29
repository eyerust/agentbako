//! What the receiving box gets. Plain folders stand in for boxes, and `bash` reads them as it does
//! in the container. Podman, user IDs and SELinux are not part of these tests.

use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
};

use agentbako::{
    agent::Agent,
    feedback::{ARCHIVE, FeedbackSettings, Shared, Sharing, collect},
    name::BoxName,
    private::Known,
};
use anyhow::ensure;
use bytesize::ByteSize;
use tempfile::TempDir;

const CLAUDE: &str = ".claude/projects/-workspace";
const KEY: &str = "0123456789abcdef0123456789abcdef";

#[test]
fn a_new_copy_replaces_the_old_one_entirely() {
    let machine = Machine::with(&["agentbako", "app"]);
    machine.write("app", &format!("{CLAUDE}/january.jsonl"), "old");
    machine.collect("agentbako", &["app"]).unwrap();

    machine.delete("app", &format!("{CLAUDE}/january.jsonl"));
    machine.write("app", &format!("{CLAUDE}/march.jsonl"), "new");
    assert_eq!(machine.copy("agentbako"), ["app/claude/-workspace/january.jsonl"]);

    machine.collect("agentbako", &["app"]).unwrap();
    assert_eq!(machine.copy("agentbako"), ["app/claude/-workspace/march.jsonl"]);
}

#[test]
fn if_one_box_cannot_be_read_the_old_copy_stays_complete() {
    let mut machine = Machine::with(&["agentbako", "app", "site"]);
    for name in ["app", "site"] {
        machine.write(name, &format!("{CLAUDE}/a.jsonl"), "first");
    }
    machine.collect("agentbako", &["app", "site"]).unwrap();
    let before = machine.copy("agentbako");

    machine.write("app", &format!("{CLAUDE}/b.jsonl"), "second");
    machine.broken = Some("site".parse().unwrap());
    let error = machine.collect("agentbako", &["app", "site"]).unwrap_err();
    assert!(format!("{error:#}").contains("site"), "{error:#}");
    assert_eq!(machine.copy("agentbako"), before);
}

#[test]
fn a_copy_never_takes_the_space_that_the_machine_needs() {
    let mut machine = Machine::with(&["agentbako", "app"]);
    machine.write("app", &format!("{CLAUDE}/a.jsonl"), "first");
    machine.collect("agentbako", &["app"]).unwrap();

    machine.write("app", &format!("{CLAUDE}/b.jsonl"), &"long ".repeat(10_000));
    machine.space = ByteSize::kb(20);
    machine.collect("agentbako", &["app"]).unwrap_err();
    assert_eq!(machine.copy("agentbako"), ["app/claude/-workspace/a.jsonl"]);
    let folder = machine.folder(&"agentbako".parse().unwrap());
    assert_eq!(fs::read_dir(folder).unwrap().count(), 1, "an unfinished copy is left");
}

#[test]
fn a_box_that_was_removed_or_misspelled_stops_the_collect() {
    let machine = Machine::with(&["agentbako", "app"]);
    machine.write("app", &format!("{CLAUDE}/a.jsonl"), "first");
    machine.collect("agentbako", &["app"]).unwrap();

    machine.collect("agentbako", &["app", "gone"]).unwrap_err();
    assert_eq!(machine.copy("agentbako").len(), 1);
}

#[test]
fn a_box_taken_out_of_the_list_is_gone_after_the_next_collect() {
    let machine = Machine::with(&["agentbako", "app", "site"]);
    machine.write("app", &format!("{CLAUDE}/a.jsonl"), "one");
    machine.write("site", &format!("{CLAUDE}/b.jsonl"), "two");
    machine.collect("agentbako", &["app", "site"]).unwrap();

    machine.collect("agentbako", &["site"]).unwrap();
    assert_eq!(machine.copy("agentbako"), ["site/claude/-workspace/b.jsonl"]);
    machine.collect("agentbako", &[]).unwrap();
    assert!(machine.copy("agentbako").is_empty());
}

#[test]
fn only_the_box_that_receives_now_has_the_copy() {
    let machine = Machine::with(&["agentbako", "app", "lab"]);
    machine.write("app", &format!("{CLAUDE}/a.jsonl"), "text");
    machine.collect("agentbako", &["app"]).unwrap();

    machine.collect("lab", &["app"]).unwrap();
    assert!(machine.copy("agentbako").is_empty());
    assert_eq!(machine.copy("lab").len(), 1);
}

#[test]
fn what_a_killed_collect_left_disappears_even_if_another_box_receives_now() {
    let machine = Machine::with(&["agentbako", "lab"]);
    let folder = machine.folder(&"agentbako".parse().unwrap());
    fs::create_dir_all(folder.join("making/app")).unwrap();
    machine.collect("lab", &[]).unwrap();
    assert_eq!(fs::read_dir(folder).unwrap().count(), 0);
}

#[test]
fn conversations_of_all_agents_come_with_their_subagents_and_without_logins() {
    let machine = Machine::with(&["agentbako", "app"]);
    let brain = ".gemini/antigravity-cli/brain/1/.system_generated";
    for file in [
        &format!("{CLAUDE}/1.jsonl"),
        &format!("{CLAUDE}/1/subagents/agent-2.jsonl"),
        &format!("{CLAUDE}/1/tool-results/3.txt"),
        ".codex/sessions/2026/12/29/rollout-1.jsonl",
        &format!("{brain}/logs/transcript_full.jsonl"),
        &format!("{brain}/steps/7/output.txt"),
        // From here on, nothing is copied: logins, and what is there twice.
        ".claude/.credentials.json",
        ".codex/auth.json",
        &format!("{CLAUDE}/1/remote-control/1.jsonl"),
        &format!("{brain}/logs/transcript.jsonl"),
    ] {
        machine.write("app", file, "text");
    }
    let shared = machine.collect("agentbako", &["app"]).unwrap();
    let expected = [(Agent::Claude, 2), (Agent::Codex, 1), (Agent::Antigravity, 1)];
    assert_eq!(shared.conversations, expected.into());
    assert_eq!(machine.copy("agentbako").len(), 6);
}

#[test]
fn known_keys_are_masked_even_right_after_a_line_break() {
    let machine = Machine::with(&["agentbako", "app"]);
    let login = format!("ghp_{}", "a1B2".repeat(9));
    let private =
        ["-----BEGIN OPENSSH PRIVATE ", "KEY-----\nb3Blbn\n-----END OPENSSH PRIVATE KEY-----"]
            .concat();
    let said = format!("see http://pc:28100/?key={KEY}\n{login}\n{private}\ndone");
    // As an agent stores it, and once more inside the arguments of a tool.
    let line = serde_json::json!({ "text": said, "arguments": serde_json::json!({ "cmd": said }).to_string() });
    machine.write("app", &format!("{CLAUDE}/a.jsonl"), &line.to_string());

    let shared = machine.collect("agentbako", &["app"]).unwrap();
    let copy = machine.read_copy("agentbako", "app/claude/-workspace/a.jsonl");
    assert_eq!(shared.masked, 6);
    for secret in [KEY, &login, "b3Blbn"] {
        assert!(!copy.contains(secret), "{copy}");
    }
    let line: serde_json::Value = serde_json::from_str(&copy).unwrap();
    assert!(line["text"].as_str().unwrap().ends_with("\ndone"));
}

#[test]
fn a_private_key_is_masked_even_if_it_was_cut_off_and_nothing_else_is() {
    let machine = Machine::with(&["agentbako", "app"]);
    let start = ["-----BEGIN PGP PRIVATE ", "KEY BLOCK-----"].concat();
    let end = "-----END PGP PRIVATE KEY BLOCK-----";
    let body = "lQdGBGPq0T8BEADFb3Bl";
    let messages = [format!("{start}\n{body}\n{body}"), "in between".into(), format!("x {end}")];
    let lines = messages.map(|it| serde_json::json!({ "text": it }).to_string());
    machine.write("app", &format!("{CLAUDE}/a.jsonl"), &lines.join("\n"));

    machine.collect("agentbako", &["app"]).unwrap();
    let copy = machine.read_copy("agentbako", "app/claude/-workspace/a.jsonl");
    assert!(!copy.contains(body) && copy.contains("in between"), "{copy}");
    assert_eq!(copy.lines().count(), 3);
}

#[test]
fn a_private_key_is_masked_with_line_numbers_or_indentation() {
    let machine = Machine::with(&["agentbako", "app"]);
    let body = "lQdGBGPq0T8BEADFb3Bl";
    let start = ["-----BEGIN OPENSSH PRIVATE ", "KEY-----"].concat();
    for mark in ["→", "\t", ""] {
        let number = |it: u32| if mark.is_empty() { "\t".into() } else { format!("     {it}") };
        let cut_off = format!("{start}\n{}{mark}{body}\n{}{mark}{body}", number(2), number(3));
        let whole =
            format!("{cut_off}\n     4{mark}-----END OPENSSH PRIVATE KEY-----\n     5{mark}end");
        for text in [cut_off, whole] {
            let line = serde_json::json!({ "text": text }).to_string();
            machine.write("app", &format!("{CLAUDE}/a.jsonl"), &line);
            machine.collect("agentbako", &["app"]).unwrap();
            let copy = machine.read_copy("agentbako", "app/claude/-workspace/a.jsonl");
            assert!(!copy.contains(body), "{copy}");
            assert_eq!(copy.contains("end"), text.contains("end"), "{copy}");
        }
    }
}

#[test]
fn a_key_in_an_unknown_format_is_copied() {
    let machine = Machine::with(&["agentbako", "app"]);
    machine.write("app", &format!("{CLAUDE}/a.jsonl"), "MY_SERVICE_KEY=correct-horse");
    machine.collect("agentbako", &["app"]).unwrap();
    let copy = machine.read_copy("agentbako", "app/claude/-workspace/a.jsonl");
    assert!(copy.contains("correct-horse"));
}

#[test]
fn a_link_that_a_box_planted_is_not_followed() {
    let machine = Machine::with(&["agentbako", "app"]);
    let secret = machine.folder.path().join("owners-file.jsonl");
    fs::write(&secret, "private").unwrap();
    machine.write("app", &format!("{CLAUDE}/a.jsonl"), "text");
    let home = machine.home("app");
    std::os::unix::fs::symlink(&secret, home.join(CLAUDE).join("b.jsonl")).unwrap();
    std::os::unix::fs::symlink(machine.folder.path(), home.join(".codex")).unwrap();

    machine.collect("agentbako", &["app"]).unwrap();
    assert_eq!(machine.copy("agentbako"), ["app/claude/-workspace/a.jsonl"]);
}

struct Machine {
    folder: TempDir,
    boxes: Vec<BoxName>,
    broken: Option<BoxName>,
    space: ByteSize,
}

impl Machine {
    fn with(names: &[&str]) -> Self {
        let it = Self {
            folder: tempfile::tempdir().unwrap(),
            boxes: names.iter().map(|it| it.parse().unwrap()).collect(),
            broken: None,
            space: ByteSize::mb(100),
        };
        names.iter().for_each(|name| fs::create_dir_all(it.home(name)).unwrap());
        it
    }

    fn home(&self, name: &str) -> PathBuf {
        self.folder.path().join(name).join("home")
    }

    fn write(&self, name: &str, file: &str, text: &str) {
        let path = self.home(name).join(file);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    fn delete(&self, name: &str, file: &str) {
        fs::remove_file(self.home(name).join(file)).unwrap();
    }

    /// The settings as in the file, then `agentbako collect`. Returns what the first box shared.
    fn collect(&self, to: &str, from: &[&str]) -> anyhow::Result<Shared> {
        let settings: FeedbackSettings =
            toml::from_str(&format!("to = {to:?}\nfrom = {from:?}")).unwrap();
        let known = Known::new(&[format!("28100 {KEY}").parse().unwrap()], None, &[], None);
        let shared = collect(&settings, self, &known)?;
        Ok(shared.into_values().next().unwrap_or_default())
    }

    /// The files that this box sees, in order.
    fn copy(&self, name: &str) -> Vec<String> {
        let copy = self.folder(&name.parse().unwrap()).join("conversations");
        let mut files = Vec::new();
        list(&copy, &mut files);
        let mut files: Vec<_> = files
            .iter()
            .map(|it| it.strip_prefix(&copy).unwrap().to_str().unwrap().to_owned())
            .collect();
        files.sort();
        files
    }

    fn read_copy(&self, name: &str, file: &str) -> String {
        let copy = self.folder(&name.parse().unwrap()).join("conversations");
        fs::read_to_string(copy.join(file)).unwrap()
    }
}

fn list(folder: &Path, files: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(folder).into_iter().flatten() {
        let path = entry.unwrap().path();
        if path.is_dir() { list(&path, files) } else { files.push(path) }
    }
}

impl Sharing for Machine {
    type Archive = std::io::Cursor<Vec<u8>>;

    fn boxes(&self) -> anyhow::Result<Vec<BoxName>> {
        Ok(self.boxes.clone())
    }

    fn archive(&self, name: &BoxName) -> anyhow::Result<Self::Archive> {
        ensure!(self.broken.as_ref() != Some(name), "it does not answer");
        let home = self.home(&name.to_string());
        let output = Command::new("bash").args(["-c", ARCHIVE, "bash"]).arg(home).output()?;
        ensure!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
        Ok(std::io::Cursor::new(output.stdout))
    }

    fn space(&self) -> anyhow::Result<ByteSize> {
        Ok(self.space)
    }

    fn folder(&self, name: &BoxName) -> PathBuf {
        self.folder.path().join(name.to_string()).join("feedback")
    }
}
