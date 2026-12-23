//! `sherd keep`: how long Claude Code keeps conversations. It deletes old ones when it starts, without a word.
use crate::{accounts, closed, install, paths, record::Record};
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

fn named(days: u64) -> String {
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

pub fn show() -> i32 {
    let dirs = used();
    let mut shortest = u64::MAX;
    for dir in &dirs {
        let limit = chosen(dir).unwrap_or(DEFAULT);
        shortest = shortest.min(limit);
        if dirs.len() > 1 {
            println!("{}:", accounts::title_of(dir));
        }
        let of = if undecided(dir) { ", its default" } else { "" };
        println!("Claude Code deletes a conversation {} after it was last used{of}.", named(limit));
        println!("All of them take {:.1} GB now.", size(&dir.join("projects")) as f64 / 1e9);
        let soon = list(dir, |at| goes_soon(at, limit, 7));
        if !soon.is_empty() {
            println!("\nThese go within a week:");
            for r in soon.iter().take(10) {
                println!("  {} · {}", r.folder(), r.title());
            }
            if soon.len() > 10 {
                println!("  and {} more", soon.len() - 10);
            }
        }
        println!();
    }
    if shortest < 365 && confirm("Keep conversations for a year instead?") {
        return set(365, false);
    }
    println!("To change it: sherd keep <days>, for example sherd keep 365");
    0
}

/// The same for all accounts.
pub fn set(days: u64, yes: bool) -> i32 {
    let dirs = used();
    let mut lost = 0;
    let mut longer = false;
    for dir in &dirs {
        let now = chosen(dir).unwrap_or(DEFAULT);
        longer |= days > now;
        if days < now {
            lost += list(dir, |at| days_old(at) >= days).len();
        }
    }
    if lost > 0 && !yes {
        println!("Claude Code would delete {lost} conversations the next time it starts.");
        if !confirm("Go on?") {
            println!("Nothing was changed. To do it anyway: sherd keep {days} --yes");
            return 1;
        }
    }
    for dir in &dirs {
        if let Err(e) = install::change_settings(dir, |settings| settings[NAME] = json!(days)) {
            eprintln!("sherd: {e}");
            return 1;
        }
    }
    println!("Conversations are now kept for {} after they were last used.", named(days));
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
