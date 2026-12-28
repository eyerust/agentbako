use std::{
    fmt::Display,
    io::{ErrorKind, IsTerminal, Write, stdin, stdout},
    thread::park,
    time::{Duration, SystemTime},
};

use anstyle::{AnsiColor, Style};
use anyhow::{bail, ensure};
use clap::{ValueEnum, builder::PossibleValue};
use dialoguer::{
    Select,
    console::{Term, truncate_str},
    theme::ColorfulTheme,
};
use indicatif::ProgressBar;

use crate::{name::BoxName, podman::on_interrupt};

pub const GOOD: Style = AnsiColor::Green.on_default();
pub const BAD: Style = AnsiColor::Red.on_default().bold();
pub const WARNING: Style = AnsiColor::Yellow.on_default().bold();
pub const NOTE: Style = AnsiColor::Cyan.on_default();
pub const NAME: Style = AnsiColor::Cyan.on_default().bold();
pub const FAINT: Style = Style::new().dimmed();

pub fn paint(style: Style, text: impl Display) -> String {
    format!("{style}{text}{style:#}")
}

/// How a box name looks in every sentence, so that it cannot be read as a word.
pub fn name(name: &BoxName) -> String {
    paint(NAME, name)
}

pub fn done(text: impl Display) {
    anstream::println!("{text}");
}

pub fn error(text: impl Display) {
    anstream::eprintln!("{} {text}", paint(BAD, "error:"));
}

pub fn note(text: impl Display) {
    anstream::eprintln!("{text}");
}

pub fn hint(text: impl Display) {
    anstream::eprintln!("{} {text}", paint(NOTE, "hint:"));
}

/// Drops everything that could control the terminal or reorder the text, since a box may print
/// anything.
pub fn plain(text: &str) -> String {
    let reorders = |c| matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}');
    let mut plain = String::new();
    let mut characters = text.chars();
    while let Some(character) = characters.next() {
        if character == '\u{1b}' {
            characters.by_ref().find(|c| c.is_ascii_alphabetic());
        } else if !character.is_control() && !reorders(character) {
            plain.push(character);
        }
    }
    plain
}

/// Shown only in a terminal.
pub fn spinner(text: impl Into<String>) -> ProgressBar {
    let spinner = ProgressBar::new_spinner().with_message(text.into());
    spinner.enable_steady_tick(Duration::from_millis(100));
    spinner
}

/// Enter gives the default. The end of input means no.
pub fn ask(question: &str, default: bool) -> anyhow::Result<bool> {
    let choices = if default { "[Y/n]" } else { "[y/N]" };
    loop {
        let Some(answer) = prompt(&format!("{question} {choices} "))? else { return Ok(false) };
        match answer.to_ascii_lowercase().as_str() {
            "" => return Ok(default),
            "y" | "yes" => return Ok(true),
            "n" | "no" => return Ok(false),
            _ => {}
        }
    }
}

/// The same after every Ctrl+C. A menu hides the cursor while it is open.
pub fn cancelled() {
    let _ = Term::stderr().show_cursor();
    anstream::eprintln!("\nCancelled");
}

/// A menu of every value with its description.
pub fn choose<T: ValueEnum>(question: &str) -> anyhow::Result<T> {
    let values: Vec<_> = T::value_variants().iter().filter_map(T::to_possible_value).collect();
    let help = |it: &PossibleValue| it.get_help().map(ToString::to_string).unwrap_or_default();
    let options: Vec<_> = values.iter().map(|it| (it.get_name().to_owned(), help(it))).collect();
    Ok(T::value_variants()[pick(question, &options)?].clone())
}

/// A menu for the arrow keys.
pub fn pick(question: &str, options: &[(String, String)]) -> anyhow::Result<usize> {
    ensure!(stdin().is_terminal(), "choices are missing. See: agentbako create --help");
    let terminal = Term::stderr();
    // A longer line would wrap, and the menu would draw over itself.
    let room = usize::from(terminal.size().1).saturating_sub(4);
    let width = options.iter().map(|(name, _)| name.chars().count()).max().unwrap_or(0);
    let lines = options.iter().map(|(name, help)| {
        truncate_str(&format!("{name:width$}  {help}"), room, "…").into_owned()
    });
    let theme = ColorfulTheme::default();
    let menu = Select::with_theme(&theme);
    let menu = menu.with_prompt(question).items(lines).default(0).report(false);
    let chosen = match menu.interact_on_opt(&terminal) {
        Ok(Some(chosen)) => chosen,
        // Escape means the same as Ctrl+C, which arrives here while its handler is still at work.
        Ok(None) => {
            on_interrupt();
            bail!("interrupted")
        }
        Err(dialoguer::Error::IO(error)) if error.kind() == ErrorKind::Interrupted => loop {
            park();
        },
        Err(error) => return Err(error.into()),
    };
    done(format!("{} {question}: {}", paint(GOOD, "✓"), options[chosen].0));
    Ok(chosen)
}

pub fn prompt(text: &str) -> anyhow::Result<Option<String>> {
    ensure!(stdin().is_terminal(), "this needs an answer, so it must run in a terminal");
    anstream::print!("{text}");
    stdout().flush()?;
    let mut line = String::new();
    if stdin().read_line(&mut line)? == 0 {
        println!();
        return Ok(None);
    }
    Ok(Some(line.trim().to_owned()))
}

/// As in `1 commit` or `2 matches`.
pub fn count(count: usize, what: &str) -> String {
    let end = match count {
        1 => "",
        _ if what.ends_with("ch") => "es",
        _ => "s",
    };
    format!("{count} {what}{end}")
}

pub fn duration(length: Duration) -> String {
    match length.as_secs() {
        0..60 => format!("{:.1}s", length.as_secs_f32()),
        seconds => format!("{}m {:02}s", seconds / 60, seconds % 60),
    }
}

pub fn ago(time: SystemTime) -> String {
    let minutes = time.elapsed().unwrap_or_default().as_secs() / 60;
    let (count, unit) = match minutes {
        0 => return "just now".into(),
        1..60 => (minutes, "minute"),
        60..1440 => (minutes / 60, "hour"),
        1440..20160 => (minutes / 1440, "day"),
        _ => (minutes / 10080, "week"),
    };
    format!("{count} {unit}{} ago", if count == 1 { "" } else { "s" })
}
