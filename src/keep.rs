//! `sherd keep`: how long Claude Code keeps conversations. It deletes old ones when it starts, without a word.
use crate::{accounts, closed, install, paths, record::Record};
use serde::Serialize;
use serde_json::{json, Value};
use std::{
    fs,
    io::{self, IsTerminal, Write},
    path::{Path, PathBuf},
    time::SystemTime,
};

const DEFAULT: u64 = 30;
/// Warn this many days before.
pub const SOON: u64 = 3;
const NAME: &str = "cleanupPeriodDays";

/// What the user chose for an account, if they did.
fn chosen(dir: &Path) -> Option<u64> {
    let settings: Value = paths::read_json(&dir.join("settings.json"))?;
    settings[NAME].as_u64()
}

fn days_old(at: SystemTime) -> u64 {
    at.elapsed().map_or(0, |a| a.as_secs() / 86_400)
}

/// Claude Code removes it at one of its next starts. Older ones that are still there are kept for
/// another reason, so nothing is said about them.
fn goes_soon(at: SystemTime, limit: u64, within: u64) -> bool {
    let age = days_old(at);
    age <= limit && age + within >= limit
}

/// When to warn in the list: only as long as the user has not chosen a time.
pub fn warns_about(at: SystemTime) -> bool {
    goes_soon(at, DEFAULT, SOON)
}

pub fn undecided(dir: &Path) -> bool {
    chosen(dir).is_none()
}

fn size(dir: &Path) -> u64 {
    fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| Some((e.path(), e.metadata().ok()?)))
        .map(|(path, about)| if about.is_dir() { size(&path) } else { about.len() })
        .sum()
}

pub fn named(days: u64) -> String {
    match days {
        1 => "1 day".into(),
        365 => "a year".into(),
        d if d >= 3650 => format!("{} years", d / 365),
        d => format!("{d} days"),
    }
}

/// Those that a limit would delete now, or that go within some days.
fn list(dir: &Path, wanted: impl Fn(SystemTime) -> bool) -> Vec<Record> {
    closed::files_in(dir)
        .into_iter()
        .filter(|(_, at)| wanted(*at))
        .filter_map(|(p, _)| closed::describe(&p))
        .collect()
}

/// The accounts that have conversations. At least one, so there is always an answer.
fn used() -> Vec<PathBuf> {
    let mut dirs = accounts::dirs();
    let first = dirs.remove(0);
    dirs.retain(|d| d.join("projects").is_dir());
    dirs.insert(0, first);
    dirs
}

fn confirm(question: &str) -> bool {
    if !io::stdin().is_terminal() || std::env::var_os("CLAUDECODE").is_some() {
        return false;
    }
    print!("{question} [y/N] ");
    let _ = io::stdout().flush();
    let mut answer = String::new();
    io::stdin().read_line(&mut answer).is_ok() && answer.trim().eq_ignore_ascii_case("y")
}

/// What the pages show, one for each account.
#[derive(Serialize, Clone, Debug, Default)]
pub struct Kept {
    pub account: String,
    pub days: u64,
    /// The default of Claude Code, because nobody chose.
    pub undecided: bool,
    pub bytes: u64,
    /// Those that go within a week.
    pub soon: Vec<String>,
}

pub fn overview() -> Vec<Kept> {
    let one = |dir: PathBuf| {
        let days = chosen(&dir).unwrap_or(DEFAULT);
        let soon = list(&dir, |at| goes_soon(at, days, 7));
        Kept {
            account: accounts::title_of(&dir),
            days,
            undecided: undecided(&dir),
            bytes: size(&dir.join("projects")),
            soon: soon.iter().map(|r| format!("{} · {}", r.folder(), r.title())).collect(),
        }
    };
    used().into_iter().map(one).collect()
}

pub fn show() -> i32 {
    let all = overview();
    for k in &all {
        if all.len() > 1 {
            println!("{}:", k.account);
        }
        let of = if k.undecided { ", its default" } else { "" };
        println!("Claude Code deletes a conversation {} after it was last used{of}.", named(k.days));
        println!("All of them take {:.1} GB now.", k.bytes as f64 / 1e9);
        if !k.soon.is_empty() {
            println!("\nThese go within a week:");
            for title in k.soon.iter().take(10) {
                println!("  {title}");
            }
            if k.soon.len() > 10 {
                println!("  and {} more", k.soon.len() - 10);
            }
        }
        println!();
    }
    if all.iter().any(|k| k.days < 365) && confirm("Keep conversations for a year instead?") {
        return set(365, false);
    }
    println!("To change it: sherd keep <days>, for example sherd keep 365");
    0
}

/// How many conversations a shorter time would delete at the next start.
pub fn would_delete(days: u64) -> usize {
    let shorter = used().into_iter().filter(|d| days < chosen(d).unwrap_or(DEFAULT));
    shorter.map(|d| list(&d, |at| days_old(at) >= days).len()).sum()
}

/// The same for all accounts.
pub fn choose(days: u64) -> Result<String, String> {
    if !(1..=36_500).contains(&days) {
        return Err("give a number of days from 1 to 36500".into());
    }
    for dir in used() {
        install::change_settings(&dir, |settings| settings[NAME] = json!(days))?;
    }
    Ok(format!("Conversations are now kept for {} after they were last used.", named(days)))
}

pub fn set(days: u64, yes: bool) -> i32 {
    let longer = used().iter().any(|d| days > chosen(d).unwrap_or(DEFAULT));
    let lost = if yes { 0 } else { would_delete(days) };
    if lost > 0 {
        println!("Claude Code would delete {lost} conversations the next time it starts.");
        if !confirm("Go on?") {
            println!("Nothing was changed. To do it anyway: sherd keep {days} --yes");
            return 1;
        }
    }
    match choose(days) {
        Ok(done) => println!("{done}"),
        Err(e) => {
            eprintln!("sherd: {e}");
            return 1;
        }
    }
    if longer {
        println!("They need more space over time; sherd keep shows how much.");
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn a_warning_comes_in_time_and_ends() {
        let old = |days: u64| SystemTime::now() - Duration::from_secs(days * 86_400 + 60);
        let warned: Vec<u64> = (0..40).filter(|d| warns_about(old(*d))).collect();
        assert_eq!(warned, [27, 28, 29, 30]);
    }
}
