//! `check-instructions`: asks an agent what it was given and compares that with what it should
//! have been given.

use std::collections::HashSet;

use anyhow::{Context, ensure};
use serde_json::Value;

use crate::{
    agent::Agent,
    instructions::{Layer, rules},
};

const QUESTION: &str = "This is a check of your configuration. Use no tools. List every \
    Markdown heading in the instruction files you were given, one per line, exactly as written \
    including the # signs. Then write the last line of every instruction file you were given, as: \
    last: LINE. Then list every skill available to you, one per line, as: \
    skill: NAME: DESCRIPTION, with the description exactly as you were given it. Write nothing \
    else.";

/// Claude Code gets no tools except the one that brings the list of skills, and no second turn in
/// which it could use what that returns. Codex can print what it gives to its model, which is
/// more reliable than asking the model. Antigravity cannot do without tools, so `answer` looks for
/// their use.
pub fn command(agent: Agent) -> Vec<&'static str> {
    match agent {
        Agent::Claude => vec!["claude", "-p", "--tools", "Skill", "--max-turns", "1", QUESTION],
        Agent::Codex => vec!["codex", "debug", "prompt-input"],
        Agent::Antigravity => {
            vec!["agy", "--no-server", "--output-format", "stream-json", "-p", QUESTION]
        }
    }
}

/// What an agent was given.
#[derive(Debug)]
pub enum Answer {
    /// As the agent wrote it, following `QUESTION`.
    Told(String),
    /// Exactly what the model gets.
    Given { rules: String, skills: String },
}

/// Finds the answer in what `command` printed.
pub fn answer(agent: Agent, printed: &str) -> anyhow::Result<Answer> {
    match agent {
        Agent::Claude => Ok(Answer::Told(printed.to_owned())),
        Agent::Codex => {
            let messages: Vec<Value> = serde_json::from_str(printed)?;
            let texts = |role: &str, start: &str| {
                let messages = messages.iter().filter(|it| it["role"] == role);
                let parts = messages.filter_map(|it| it["content"].as_array()).flatten();
                let texts = parts.filter_map(|it| it["text"].as_str());
                texts.filter(|it| it.starts_with(start)).collect::<Vec<_>>().join("\n")
            };
            // Rules may contain the same words as the list of skills.
            let skills = texts("developer", "<skills_instructions>");
            Ok(Answer::Given { rules: texts("user", ""), skills })
        }
        Agent::Antigravity => {
            let events: Vec<Value> =
                printed.lines().map(serde_json::from_str).collect::<Result<_, _>>()?;
            let used_tool = events.iter().any(|it| it["step_update"]["step_type"] == "tool");
            ensure!(!used_tool, "it looked things up instead of answering. Please try again");
            let mut responses = events.iter().filter_map(|it| it["result"]["response"].as_str());
            Ok(Answer::Told(responses.next().context("it did not answer")?.to_owned()))
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Missing {
    Rules {
        source: &'static str,
        heading: String,
    },
    /// The end of a file, which an agent cuts off if the file is too long.
    End {
        source: &'static str,
    },
    Skill(String),
}

/// What the project offers to every agent, whether or not each one finds it.
#[derive(Clone, Debug, Default)]
pub struct Project {
    /// `AGENTS.md`
    pub rules: String,
    /// Each `SKILL.md` in `.agents/skills`
    pub skills: Vec<String>,
}

pub fn missing(layers: &[Layer], project: &Project, answer: &Answer) -> Vec<Missing> {
    let (rules_seen, skills_seen, skill_mark) = match answer {
        Answer::Told(text) => (text, text, "skill: "),
        Answer::Given { rules, skills } => (rules, skills, "- "),
    };
    let lines: HashSet<_> = rules_seen.lines().map(str::trim).collect();
    let has_whole = |text: &str| match answer {
        Answer::Given { rules, .. } => rules.contains(text.trim()),
        Answer::Told(_) => {
            let end = text.trim_end().lines().last().unwrap_or_default();
            let end = format!("last: {}", start_of(end.trim()));
            lines.iter().any(|it| it.starts_with(&end))
        }
    };
    let mut missing = Vec::new();
    let mut check = |source, text| {
        let unseen = headings(text).filter(|it| !lines.contains(it));
        missing.extend(unseen.map(|it| Missing::Rules { source, heading: it.to_owned() }));
    };
    layers.iter().for_each(|it| check(it.source, &it.rules));
    check("project", &project.rules);
    for (source, text) in [("shared", &rules(layers)), ("project", &project.rules)] {
        if !text.trim().is_empty() && !has_whole(text) {
            missing.push(Missing::End { source });
        }
    }
    let shared = layers.iter().flat_map(|it| it.skills).map(|it| it.text);
    for skill in shared.chain(project.skills.iter().map(String::as_str)) {
        let (name, description) = (field(skill, "name"), field(skill, "description"));
        // The rules mention skills by name, so only the description proves that one was loaded.
        let entry = format!("{skill_mark}{name}: {}", start_of(&description));
        let is_seen = skills_seen.lines().any(|it| it.trim().starts_with(&entry));
        // Without a description, nothing would prove it.
        if description.is_empty() || !is_seen {
            missing.push(Missing::Skill(name));
        }
    }
    missing
}

/// Enough to recognise a text by. Agents may shorten the rest.
fn start_of(text: &str) -> String {
    text.chars().take(40).collect()
}

/// The first line of a value from the YAML between --- at the top of a `SKILL.md`.
pub fn field(skill: &str, key: &str) -> String {
    let mut lines = skill.lines().skip(1).take_while(|line| line.trim_end() != "---");
    let value = lines.find_map(|line| line.strip_prefix(key)?.strip_prefix(':'));
    let value = value.unwrap_or_default().trim();
    let is_below = value.is_empty() || value.starts_with(['>', '|']);
    let below = || lines.map(str::trim).find(|line| !line.is_empty()).unwrap_or_default();
    let value = if is_below { below() } else { value };
    if let Some(value) = value.strip_prefix('"') {
        value.trim_end_matches('"').replace("\\\"", "\"").replace("\\\\", "\\")
    } else if let Some(value) = value.strip_prefix('\'') {
        value.trim_end_matches('\'').replace("''", "'")
    } else {
        value.to_owned()
    }
}

/// Comments in code blocks also start with a #. A block ends with at least as many of the
/// characters that it started with.
fn headings(text: &str) -> impl Iterator<Item = &str> {
    let mut block: Option<(char, usize)> = None;
    let count = |line: &str, sign| line.chars().take_while(|c| *c == sign).count();
    text.lines().map(str::trim_end).filter(move |line| {
        let start = line.trim_start();
        match block {
            Some((sign, length)) => {
                if count(start, sign) >= length && start.trim_matches(sign).is_empty() {
                    block = None;
                }
                false
            }
            None => {
                block =
                    ['`', '~'].map(|it| (it, count(start, it))).into_iter().find(|it| it.1 >= 3);
                let level = count(line, '#');
                (1..=6).contains(&level) && line[level..].starts_with(' ')
            }
        }
    })
}
