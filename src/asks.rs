//! Permission prompts and questions that are open right now. The hook leaves what is asked in a file and
//! waits, so that the browser page can answer. Claude Code shows the same prompt in the terminal meanwhile:
//! whoever answers first decides.
use crate::{
    claude,
    paths::{self, now_ms, read_json, write_json},
    record::{self, Record, Status},
    sys, wrapper,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{fs, path::PathBuf, process, thread::sleep, time::Duration};

/// After that a prompt can only be answered in the terminal.
pub const WAIT_SECS: u64 = 6 * 3600;
const TICK: Duration = Duration::from_millis(150);
/// Claude Code needs a moment to say that it waits.
const SETTLE_MS: u64 = 2000;

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Ask {
    pub id: String,
    pub tab: String,
    pub tool: String,
    pub input: Value,
    /// What Claude Code would remember if the person never wants to be asked this again.
    pub always: Value,
    pub created: u64,
    /// The hook that waits.
    pid: u32,
    start: u64,
}

/// What the person decided on the page.
#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default)]
pub struct Reply {
    pub allow: bool,
    /// Question text to the chosen label, or to an answer in own words.
    pub answers: Option<serde_json::Map<String, Value>>,
    pub always: bool,
    /// The permission mode from now on, without a restart.
    pub mode: Option<String>,
    /// Why not, or what to do instead.
    pub message: Option<String>,
}

fn dir() -> PathBuf {
    paths::state().join("asks")
}
fn file(tab: &str, id: &str) -> PathBuf {
    dir().join(format!("{tab}-{id}.json"))
}
fn answer_file(id: &str) -> PathBuf {
    dir().join(format!("{id}.answer"))
}

/// Called by the hook of a permission prompt. Nothing when it was answered in the terminal.
pub fn wait(record: &Record, event: &Value) -> Option<Value> {
    if event["hook_event_name"] != "PermissionRequest" {
        return None;
    }
    let ask = Ask {
        id: wrapper::new_uuid()[..8].to_string(),
        tab: record.tab.clone(),
        tool: event["tool_name"].as_str()?.to_string(),
        input: event["tool_input"].clone(),
        always: event["permission_suggestions"].clone(),
        created: now_ms(),
        pid: process::id(),
        start: sys::start_time(process::id()).unwrap_or_default(),
    };
    let path = file(&ask.tab, &ask.id);
    write_json(&path, &ask).ok()?;
    let answer = loop {
        if let Some(answer) = read_json::<Value>(&answer_file(&ask.id)) {
            break Some(answer);
        }
        if now_ms() - ask.created > WAIT_SECS * 1000 || is_over(&ask) {
            break None;
        }
        sleep(TICK);
    };
    let _ = fs::remove_file(path);
    let _ = fs::remove_file(answer_file(&ask.id));
    let answer = answer?;
    record::update(&record.tab, |r| {
        r.set_status(Status::Working);
        if let Some(mode) = answer["mode"].as_str() {
            r.permission_mode = Some(mode.into());
        }
        true
    });
    Some(
        json!({"hookSpecificOutput": {"hookEventName": "PermissionRequest", "decision": answer["decision"]}}),
    )
}

/// Answered in the terminal, or the session is gone.
fn is_over(ask: &Ask) -> bool {
    let Some(r) = record::load(&ask.tab).filter(Record::alive) else {
        return true;
    };
    let later = |at: u64| at > ask.created + SETTLE_MS;
    if r.status != Status::Waiting && later(r.status_at) {
        return true;
    }
    claude::live_of(&r).is_some_and(|l| {
        l.status().is_some_and(|s| s != Status::Waiting) && l.status_updated_at > ask.created
    }) && now_ms() > ask.created + SETTLE_MS
}

/// The prompts of all tabs, the oldest first.
pub fn open() -> Vec<Ask> {
    let mut all = Vec::new();
    for e in fs::read_dir(dir()).into_iter().flatten().flatten() {
        let path = e.path();
        if path.extension().is_none_or(|x| x != "json") {
            continue;
        }
        match read_json::<Ask>(&path) {
            Some(ask) if sys::start_time(ask.pid) == Some(ask.start) => all.push(ask),
            // Claude Code ends a hook it no longer needs.
            Some(_) => drop(fs::remove_file(path)),
            None => {}
        }
    }
    all.sort_by_key(|a| a.created);
    all
}

/// What Claude Code is told.
fn decision(ask: &Ask, reply: &Reply) -> Result<Value, String> {
    if !reply.allow {
        let message = reply.message.as_deref().map(str::trim).filter(|m| !m.is_empty());
        let message = message.unwrap_or("The user does not want this. Stop and wait for the user.");
        return Ok(json!({"behavior": "deny", "message": message}));
    }
    let mut input = ask.input.clone();
    if ask.tool == "AskUserQuestion" {
        let answers = reply.answers.clone().unwrap_or_default();
        let asked = ask.input["questions"].as_array().into_iter().flatten();
        for q in asked.filter_map(|q| q["question"].as_str()) {
            if answers.get(q).and_then(Value::as_str).is_none_or(|a| a.trim().is_empty()) {
                return Err(format!("there is no answer yet to: {q}"));
            }
        }
        input["answers"] = answers.into();
    }
    let mut permissions = Vec::new();
    if reply.always {
        permissions.extend(ask.always.as_array().into_iter().flatten().cloned());
    }
    if let Some(mode) = &reply.mode {
        permissions.push(json!({"type": "setMode", "mode": mode, "destination": "session"}));
    }
    let mut decision = json!({"behavior": "allow", "updatedInput": input});
    if !permissions.is_empty() {
        decision["updatedPermissions"] = permissions.into();
    }
    Ok(decision)
}

pub fn answer(id: &str, reply: &Reply) -> Result<(), String> {
    let ask = open().into_iter().find(|a| a.id == id).ok_or("that was answered already")?;
    let answer =
        json!({"decision": decision(&ask, reply)?, "mode": reply.mode.as_ref().filter(|_| reply.allow)});
    write_json(&answer_file(&ask.id), &answer).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn answers_as_claude_code_expects_them() {
        let rule = json!([{"type": "addRules", "behavior": "allow"}]);
        let bash =
            Ask { tool: "Bash".into(), input: json!({"command": "ls"}), always: rule, ..Default::default() };
        let yes = Reply { allow: true, ..Default::default() };
        assert_eq!(
            decision(&bash, &yes).unwrap(),
            json!({"behavior": "allow", "updatedInput": {"command": "ls"}})
        );
        let more = Reply { always: true, mode: Some("auto".into()), ..yes.clone() };
        let permissions = decision(&bash, &more).unwrap()["updatedPermissions"].clone();
        assert_eq!(permissions[0]["type"], "addRules");
        assert_eq!(permissions[1], json!({"type": "setMode", "mode": "auto", "destination": "session"}));
        let no = Reply { message: Some("Use rg".into()), always: true, ..Default::default() };
        assert_eq!(decision(&bash, &no).unwrap(), json!({"behavior": "deny", "message": "Use rg"}));

        let input = json!({"questions": [{"question": "Tea?"}, {"question": "Milk?"}]});
        let ask = Ask { tool: "AskUserQuestion".into(), input, ..Default::default() };
        let mut answers = serde_json::Map::new();
        answers.insert("Tea?".into(), "Yes".into());
        let half = Reply { answers: Some(answers.clone()), ..yes };
        assert!(decision(&ask, &half).unwrap_err().contains("Milk?"));
        answers.insert("Milk?".into(), "No".into());
        let all = Reply { answers: Some(answers), ..half };
        assert_eq!(decision(&ask, &all).unwrap()["updatedInput"]["answers"]["Milk?"], "No");
    }
}
