//! A list of things to do for a session. When one is done, its tab gets the next one. The list stops when
//! somebody is needed: at a question, an error or a limit.
use crate::{
    bulk, claude, limits, paths,
    record::{self, Record, Status},
    wrapper::Command,
};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

const MOST: usize = 50;
/// Shorter than for other changes: whoever makes a list expects it to go on.
const QUIET_SECS: u64 = 20;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Task {
    pub id: u64,
    pub text: String,
}

fn file(tab: &str) -> PathBuf {
    paths::state().join("tasks").join(format!("{tab}.json"))
}

pub fn of(tab: &str) -> Vec<Task> {
    paths::read_json(&file(tab)).unwrap_or_default()
}

pub fn forget(tab: &str) {
    let _ = std::fs::remove_file(file(tab));
}

/// Keeps the list of a session that was closed, for when it is opened again in another tab.
pub fn put_aside(tab: &str, session: &str) {
    let list = file(tab);
    if list.exists() && !session.is_empty() {
        let _ = std::fs::rename(list, file(session));
    }
}

pub fn take_up(session: &str, tab: &str) -> bool {
    !session.is_empty() && std::fs::rename(file(session), file(tab)).is_ok()
}

/// Changes the list while nobody else does.
fn change<T>(tab: &str, work: impl FnOnce(&mut Vec<Task>) -> Result<T, String>) -> Result<T, String> {
    record::locked(tab, || {
        let mut list = of(tab);
        let before = list.clone();
        let out = work(&mut list)?;
        if list.is_empty() {
            forget(tab);
        } else if list != before {
            paths::write_json(&file(tab), &list).map_err(|e| e.to_string())?;
        }
        Ok(out)
    })
    .map_err(|e| e.to_string())?
}

/// Only the sherd in the tab itself can start the next one.
pub fn add_to(r: &Record, text: &str) -> Result<(), String> {
    if !r.runs_since(0, 4) {
        return Err(
            "that session began with an older sherd. Close and reopen it once, then this works".into()
        );
    }
    add(&r.tab, text)
}

fn add(tab: &str, text: &str) -> Result<(), String> {
    let text = text.trim();
    if text.is_empty() {
        return Err("there is nothing to do in that".into());
    }
    change(tab, |list| {
        if list.len() >= MOST {
            return Err(format!("a list has at most {MOST} tasks"));
        }
        let id = list.iter().map(|t| t.id).max().unwrap_or(0).max(paths::now_ms()) + 1;
        list.push(Task { id, text: text.into() });
        Ok(())
    })
}

/// Puts a task somewhere else in the list, or takes it off.
pub fn place(tab: &str, id: u64, to: Option<usize>) -> Result<(), String> {
    change(tab, |list| {
        let at = list.iter().position(|t| t.id == id).ok_or("the session has begun with that already")?;
        let task = list.remove(at);
        if let Some(to) = to {
            list.insert(to.min(list.len()), task);
        }
        Ok(())
    })
}

/// Would the session begin with the next task if it were quiet?
fn free(r: &Record, status: Status) -> bool {
    status == Status::Idle
        && r.crons == 0
        && !r.asking
        && r.error.is_none()
        && r.left.is_none()
        && !r.deputy
        && !r.halted
}

/// Gives the session the next task if it is done with the last.
pub fn next_step(r: &Record, input_idle: Option<u64>, now: u64) {
    if !file(&r.tab).exists() || Command::pending(&r.tab).is_some() {
        return;
    }
    if !free(r, claude::status_now(r)) || !limits::calm(r, input_idle, QUIET_SECS, now) {
        return;
    }
    let next = change(&r.tab, |list| Ok((!list.is_empty()).then(|| list.remove(0))));
    let Ok(Some(next)) = next else {
        return;
    };
    let command = Command { message: Some(next.text.clone()), now: true, ..Default::default() };
    if command.send(&r.tab).is_err() {
        let _ = change(&r.tab, |list| {
            list.insert(0, next);
            Ok(())
        });
    }
}

/// `sherd task <session> [text]`
pub fn run(which: &str, text: &str, clear: bool) -> Result<i32, String> {
    let r = bulk::managed().into_iter().filter(|r| r.matches(which)).collect::<Vec<_>>();
    let [r] = &r[..] else {
        return Err(format!(
            "{} open sessions are called {which}",
            if r.is_empty() { "no".into() } else { r.len().to_string() }
        ));
    };
    if clear {
        forget(&r.tab);
    } else if !text.trim().is_empty() {
        add_to(r, text)?;
    }
    let list = of(&r.tab);
    if list.is_empty() {
        println!("Nothing is on the list of {}.", r.title());
    }
    for (n, task) in list.iter().enumerate() {
        println!("{:>3}  {}", n + 1, paths::short(&task.text, 100));
    }
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_list_stops_when_somebody_is_needed() {
        let r = Record::default();
        assert!(free(&r, Status::Idle) && !free(&r, Status::Working) && !free(&r, Status::Background));
        assert!(!free(&Record { halted: true, ..r.clone() }, Status::Idle));
        assert!(!free(&Record { asking: true, ..r.clone() }, Status::Idle));
        assert!(!free(&Record { error: Some("x".into()), ..r.clone() }, Status::Idle));
        assert!(!free(&Record { left: Some(Default::default()), ..r }, Status::Idle));
    }
}
