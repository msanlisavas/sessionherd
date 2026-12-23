//! Renaming a session without restarting it. Claude Code keeps the name in the conversation, takes over one that
//! was added there, and stays with it. But until it is started again a running claude tells others its old name,
//! so that one is remembered here.
use crate::{
    accounts, chat, claude,
    paths::{self, read_json, write_json},
    record,
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::{
    fs,
    io::{self, Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    time::{Duration, SystemTime},
};

const LONGEST: usize = 100;
const KEEP: Duration = Duration::from_secs(30 * 86_400);

#[derive(Serialize, Deserialize)]
struct New {
    name: String,
    /// What the running claude still says.
    was: String,
}

fn dir() -> PathBuf {
    paths::state().join("names")
}

fn file(session: &str) -> PathBuf {
    dir().join(format!("{session}.json"))
}

/// The name of a session that is called `told` by its claude. Another one than before was chosen there later.
pub fn of(session: &str, told: String) -> String {
    if session.is_empty() {
        return told;
    }
    match read_json::<New>(&file(session)) {
        Some(new) if new.was == told => new.name,
        _ => told,
    }
}

/// Claude has read the conversation again, and with it the name.
pub fn settled(session: &str) {
    let _ = fs::remove_file(file(session));
}

/// One line without anything that a terminal would act on.
fn tidy(name: &str) -> String {
    let name: String = name.chars().map(|c| if c.is_control() { ' ' } else { c }).collect();
    let name = name.split_whitespace().collect::<Vec<_>>().join(" ");
    name.chars().take(LONGEST).collect::<String>().trim().to_string()
}

/// What Claude Code itself adds for /rename, in one piece because it may be writing too.
fn add(path: &Path, session: &str, name: &str) -> io::Result<()> {
    let mut file = fs::OpenOptions::new().read(true).append(true).open(path)?;
    let mut text = String::new();
    // A power cut can leave half a line.
    if file.seek(SeekFrom::End(-1)).is_ok() {
        let mut last = [0];
        file.read_exact(&mut last)?;
        if last != *b"\n" {
            text.push('\n');
        }
    }
    for line in [
        json!({"type": "custom-title", "customTitle": name, "sessionId": session}),
        json!({"type": "agent-name", "agentName": name, "sessionId": session}),
    ] {
        text += &format!("{line}\n");
    }
    file.write_all(text.as_bytes())
}

/// Renames the session of a tab, or a conversation by its id.
pub fn rename(tab: &str, name: &str) -> Result<String, String> {
    let name = tidy(name);
    if name.is_empty() {
        return Err("a session needs a name".into());
    }
    let path = chat::file_of(tab).filter(|p| p.is_file());
    let path = path.ok_or("send it a first message, then you can rename it")?;
    let session = path.file_stem().unwrap_or_default().to_string_lossy().into_owned();
    if !accounts::dirs().iter().any(|d| path.starts_with(d)) {
        return Err("that is not a conversation of Claude Code".into());
    }
    let failed = |e: io::Error| format!("cannot rename it: {e}");
    let running = claude::all_live().into_iter().find(|l| l.session_id == session);
    let before = fs::metadata(&path).and_then(|m| m.modified()).map_err(failed)?;
    let known = record::all().into_iter().find(|r| r.session_id == session);

    add(&path, &session, &name).map_err(failed)?;
    if running.is_none() {
        // Nothing happened in it, so it keeps its place in the lists. The bit more shows that it was changed.
        let _ = fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .and_then(|f| f.set_modified(before + Duration::from_millis(1)));
    }
    if let Some(told) = running.map(|l| l.name).or(known.map(|r| r.name)) {
        let was = read_json::<New>(&file(&session)).map_or(told, |old| old.was);
        paths::make_dir(&dir()).map_err(failed)?;
        write_json(&file(&session), &New { name: name.clone(), was }).map_err(failed)?;
    }
    forget_old();
    Ok(format!("Renamed to {name}"))
}

fn forget_old() {
    for e in fs::read_dir(dir()).into_iter().flatten().flatten() {
        let at = e.metadata().and_then(|m| m.modified()).unwrap_or(SystemTime::now());
        if at.elapsed().is_ok_and(|age| age > KEEP) {
            let _ = fs::remove_file(e.path());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_name_is_one_short_line() {
        assert_eq!(tidy("  Login\n\tpage "), "Login page");
        assert_eq!(tidy(" \n "), "");
        assert_eq!(tidy(&"ö".repeat(200)).chars().count(), LONGEST);
    }

    #[test]
    fn a_name_is_added_after_half_a_line() {
        let path = std::env::temp_dir().join(format!("sherd-name-{}", std::process::id()));
        fs::write(&path, "{\"a\":1}\n{\"b\":").unwrap();
        add(&path, "id", "It's \"new\"").unwrap();
        add(&path, "id", "Two").unwrap();
        let text = fs::read_to_string(&path).unwrap();
        let names: Vec<String> = text
            .lines()
            .filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok())
            .filter_map(|v| v["customTitle"].as_str().map(str::to_string))
            .collect();
        assert_eq!((names, text.lines().count()), (vec!["It's \"new\"".into(), "Two".into()], 6));
        let _ = fs::remove_file(path);
    }
}
