//! One JSON file per tab: everything needed to bring the session back.
use crate::{
    files,
    limits::Reached,
    names,
    paths::{self, now_ms},
    sys, tasks,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashSet,
    fs, io,
    path::{Path, PathBuf},
    thread::sleep,
    time::{Duration, Instant},
};

const KEEP_DAYS: u64 = 14;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Status {
    Working,
    /// A question or permission prompt is open.
    Waiting,
    /// Idle, but a background command is still running.
    Background,
    #[default]
    Idle,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Record {
    pub tab: String,
    pub session_id: String,
    pub cwd: String,
    pub name: String,
    /// Launch flags replayed on every relaunch. Model, effort and permission mode are kept apart.
    pub args: Vec<String>,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub permission_mode: Option<String>,
    pub status: Status,
    pub status_at: u64,
    /// The last message ends with a question in plain text.
    pub asking: bool,
    pub question: Option<String>,
    pub last_message: String,
    pub first_prompt: String,
    pub error: Option<String>,
    /// The error is that the account has used up its limit.
    pub limit: Option<Reached>,
    /// Somebody stopped it in the middle of its work. Its task list waits until they write to it.
    pub halted: bool,
    pub transcript: String,
    /// Files that the user gave it while it was working.
    pub given: Vec<String>,
    /// `CLAUDE_CONFIG_DIR` of its account. Empty for the default, nothing in records of older versions.
    pub config_dir: Option<String>,
    /// Who answers instead of Claude, see providers.rs.
    pub provider: Option<String>,
    /// The conversation has at least one prompt, so `--resume` will find it.
    pub prompted: bool,
    /// Wakeups that Claude set for itself, as in /loop. They end with the process, other scheduled prompts
    /// come back when the conversation is resumed.
    pub crons: usize,
    /// When the next scheduled prompt is due. It is lost if the session is just being restarted then.
    pub due: u64,
    pub wrapper_pid: u32,
    pub wrapper_start: u64,
    /// The version of the sherd that runs the tab. Nothing before 0.3.0.
    pub wrapper_version: String,
    pub claude_pid: u32,
    /// The user left the session from its prompt.
    pub ended: bool,
    /// The current session ended through /clear or /resume; the next one takes over the tab.
    pub switching: bool,
    pub deputy: bool,
    pub deputy_streak: u32,
    /// The next prompt comes from the deputy, not from the user.
    pub deputy_prompt: bool,
    pub updated: u64,
    /// Starting claude already asked whether to bring this one back.
    pub offered: bool,
    /// What a cut session was doing. Kept after it is opened again until the user goes on with it.
    pub left: Option<Left>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Left {
    pub status: Status,
    pub question: Option<String>,
    pub error: Option<String>,
}

impl Record {
    pub fn alive(&self) -> bool {
        self.wrapper_pid != 0 && sys::start_time(self.wrapper_pid) == Some(self.wrapper_start)
    }

    pub fn set_status(&mut self, status: Status) {
        self.status = status;
        self.status_at = now_ms();
        if status != Status::Waiting {
            self.question = None;
        }
    }

    /// Before a cut session is opened again: remember what it was doing.
    pub fn keep_left(&mut self) {
        self.recall_left();
        if self.status != Status::Idle || self.error.is_some() {
            self.left = Some(Left {
                status: self.status,
                question: self.question.clone(),
                error: self.error.clone(),
            });
        }
    }

    /// Cut again before anyone went on with it: it is still in the state of the first cut.
    fn recall_left(&mut self) {
        if let Some(left) = self.left.take() {
            if self.status == Status::Idle && self.error.is_none() {
                (self.status, self.question, self.error) = (left.status, left.question, left.error);
            }
        }
    }

    pub fn folder(&self) -> String {
        folder_of(&self.cwd)
    }

    /// The name, or something that identifies the session when it has none.
    pub fn title(&self) -> String {
        let id = if self.prompted { self.session_id.as_str() } else { "new session" };
        [self.name.as_str(), self.first_prompt.as_str(), id]
            .into_iter()
            .find(|s| !s.is_empty())
            .map(|s| paths::short(&files::named(s), 48))
            .unwrap_or_default()
    }

    /// Was in the middle of something when it was cut.
    pub fn unfinished(&self) -> bool {
        self.status != Status::Idle || self.asking || self.error.is_some()
    }

    /// Is the sherd in its tab this version or a newer one? It stays the one the tab was opened with.
    pub fn runs_since(&self, major: u32, minor: u32) -> bool {
        let mut parts = self.wrapper_version.split('.').map(|n| n.parse().unwrap_or(0));
        (parts.next().unwrap_or(0), parts.next().unwrap_or(0)) >= (major, minor)
    }

    pub fn matches(&self, wanted: &str) -> bool {
        let w = wanted.to_lowercase();
        self.name.to_lowercase() == w
            || self.folder().to_lowercase() == w
            || self.tab == w
            || (w.len() >= 6 && self.session_id.starts_with(&w))
    }

    pub fn resume_command(&self) -> String {
        format!("claude --resume {}", self.session_id)
    }
}

pub fn folder_of(cwd: &str) -> String {
    Path::new(cwd).file_name().map_or_else(|| cwd.to_string(), |n| n.to_string_lossy().into_owned())
}

pub fn dir() -> PathBuf {
    paths::state().join("tabs")
}

fn path(tab: &str) -> PathBuf {
    dir().join(format!("{tab}.json"))
}

/// Held while a record is read, changed and written back.
struct Lock(PathBuf);

impl Lock {
    fn take(tab: &str) -> io::Result<Lock> {
        paths::make_dir(&dir())?;
        let path = dir().join(format!("{tab}.lock"));
        let start = Instant::now();
        loop {
            match fs::OpenOptions::new().write(true).create_new(true).open(&path) {
                Ok(_) => return Ok(Lock(path)),
                Err(e) if start.elapsed() > Duration::from_secs(3) => return Err(e),
                Err(_) => {
                    let stale = fs::metadata(&path)
                        .and_then(|m| m.modified())
                        .ok()
                        .and_then(|t| t.elapsed().ok())
                        .is_some_and(|age| age > Duration::from_secs(2));
                    if stale {
                        let _ = fs::remove_file(&path);
                    }
                    sleep(Duration::from_millis(5));
                }
            }
        }
    }
}

impl Drop for Lock {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

fn named(mut r: Record) -> Record {
    r.name = names::of(&r.session_id, r.name);
    r
}

pub fn load(tab: &str) -> Option<Record> {
    paths::read_json(&path(tab)).map(named)
}

pub fn save(record: &Record) -> io::Result<()> {
    let _lock = Lock::take(&record.tab)?;
    paths::write_json(&path(&record.tab), record)
}

/// Changes a record under its lock. `change` returns false to leave the file alone.
pub fn update(tab: &str, change: impl FnOnce(&mut Record) -> bool) -> Option<Record> {
    let _lock = Lock::take(tab).ok()?;
    let mut record = load(tab)?;
    if change(&mut record) {
        record.updated = now_ms();
        paths::write_json(&path(tab), &record).ok()?;
    }
    Some(record)
}

/// Runs `work` while nobody else changes this tab's files.
pub fn locked<T>(tab: &str, work: impl FnOnce() -> T) -> io::Result<T> {
    let _lock = Lock::take(tab)?;
    Ok(work())
}

/// What other commands asked this tab to do.
pub fn command_path(tab: &str) -> PathBuf {
    paths::state().join("commands").join(format!("{tab}.json"))
}

pub fn remove(tab: &str) {
    let _ = fs::remove_file(command_path(tab));
    if let Some(r) = load(tab) {
        tasks::put_aside(tab, &r.session_id);
    }
    let _ = fs::remove_file(path(tab));
}

/// Every record, oldest first. Dead records nobody touched for two weeks are dropped.
pub fn all() -> Vec<Record> {
    let mut out: Vec<Record> = fs::read_dir(dir())
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.path().extension().is_some_and(|x| x == "json"))
        .filter_map(|e| paths::read_json(&e.path()).map(named))
        .filter(|r: &Record| {
            let old = now_ms().saturating_sub(r.updated) > KEEP_DAYS * 86_400_000;
            if old && !r.alive() {
                remove(&r.tab);
            }
            !old || r.alive()
        })
        .collect();
    out.sort_by(|a, b| a.folder().to_lowercase().cmp(&b.folder().to_lowercase()).then(a.tab.cmp(&b.tab)));
    out
}

pub fn running() -> Vec<Record> {
    all().into_iter().filter(|r| r.alive()).collect()
}

/// Sessions that lost their terminal, the ones cut in the middle of something first.
pub fn cut() -> Vec<Record> {
    let mut out: Vec<Record> = all()
        .into_iter()
        .filter(|r| !r.alive() && !r.ended && !r.deputy && r.prompted && !r.session_id.is_empty())
        .collect();
    // The same conversation may have been resumed by hand in another tab since.
    let mut seen: HashSet<String> = running().into_iter().map(|r| r.session_id).collect();
    out.sort_by_key(|r| std::cmp::Reverse(r.updated));
    out.retain(|r| seen.insert(r.session_id.clone()));
    out.sort_by_key(|r| (r.folder().to_lowercase(), r.tab.clone()));
    out.iter_mut().for_each(Record::recall_left);
    out.sort_by_key(|r| !r.unfinished());
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_reused_process_id_is_not_alive() {
        let me = std::process::id();
        let start = sys::start_time(me).expect("own start time");
        let mut r = Record { wrapper_pid: me, wrapper_start: start, ..Default::default() };
        assert!(r.alive());
        r.wrapper_start = start.wrapping_add(1);
        assert!(!r.alive());
        assert!(!Record::default().alive());
    }

    #[test]
    fn a_second_cut_does_not_hide_the_first() {
        let mut r = Record { status: Status::Waiting, question: Some("Tea?".into()), ..Default::default() };
        for _ in 0..2 {
            r.keep_left();
            r.set_status(Status::Idle); // opened again, nobody typed, cut again
        }
        r.recall_left();
        assert_eq!((r.status, r.question.as_deref()), (Status::Waiting, Some("Tea?")));
    }

    #[test]
    fn unknown_or_missing_fields_do_not_lose_a_record() {
        let r: Record = serde_json::from_str(r#"{"tab":"a","future":1}"#).unwrap();
        assert_eq!(r.tab, "a");
        assert_eq!(r.status, Status::Idle);
    }

    #[test]
    fn matches_name_folder_and_id() {
        let r = Record {
            name: "Invoice Fix".into(),
            cwd: "/work/billing api".into(),
            session_id: "c27e5fd9-a7e1".into(),
            ..Default::default()
        };
        assert!(r.matches("invoice fix") && r.matches("Billing API") && r.matches("c27e5f"));
        assert!(!r.matches("c27") && !r.matches("invoice"));
    }
}
