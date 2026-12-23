//! Notices when two open sessions change the same file. Each tab has a list of what it changed lately.
use crate::{hook::TAB_VAR, paths, record};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{collections::BTreeMap, fs, path::PathBuf, time::Duration};

/// Later the other session is likely done with it.
const RECENT_MS: u64 = 3_600_000;

#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
struct Edits {
    /// Which files, and when.
    files: BTreeMap<String, u64>,
    /// The warnings given: for `<tab> <file>`, and for `<tab>` alone once the person has seen one.
    told: BTreeMap<String, u64>,
}

fn dir() -> PathBuf {
    paths::state().join("edits")
}

fn load(tab: &str) -> Edits {
    let mut edits: Edits = paths::read_json(&dir().join(format!("{tab}.json"))).unwrap_or_default();
    let recent = |_: &String, at: &mut u64| paths::now_ms().saturating_sub(*at) < RECENT_MS;
    edits.files.retain(recent);
    edits.told.retain(recent);
    edits
}

fn key(file: &str) -> String {
    match cfg!(windows) {
        true => file.replace('/', "\\").to_lowercase(),
        false => file.to_string(),
    }
}

/// After an edit: what to tell Claude, and the person the first time.
pub fn on_edit(event: &Value) -> Option<Value> {
    if paths::config()["warn_same_files"] == false {
        return None;
    }
    let tab = std::env::var(TAB_VAR).ok()?;
    // A `claude -p` that the session started has the variable too.
    record::load(&tab).filter(|r| event["session_id"] == r.session_id.as_str())?;
    let input = &event["tool_input"];
    let file = input["file_path"].as_str().or(input["notebook_path"].as_str())?;
    let path = key(file);
    let now = paths::now_ms();
    let mut mine = load(&tab);
    mine.files.insert(path.clone(), now);

    let mut others = Vec::new();
    let mut first = false;
    for r in record::running().iter().filter(|r| r.tab != tab && !r.deputy) {
        let Some(at) = load(&r.tab).files.get(&path).copied() else {
            continue;
        };
        if mine.told.insert(format!("{} {path}", r.tab), now).is_none() {
            first |= mine.told.insert(r.tab.clone(), now).is_none();
            let minutes = now.saturating_sub(at) / 60_000;
            let when = if minutes == 0 { "just now".into() } else { format!("{minutes} min ago") };
            others.push(format!("\"{}\" ({when})", r.title().replace('"', "'")));
        }
    }
    let _ = paths::write_json(&dir().join(format!("{tab}.json")), &mine);
    sweep();
    if others.is_empty() {
        return None;
    }
    let (others, name) = (others.join(", "), record::folder_of(file));
    let mut out = json!({"hookSpecificOutput": {"hookEventName": "PostToolUse", "additionalContext": format!(
        "Another open Claude Code session also changed {file}: {others}. Both work in the same folder. Make sure \
         that your edit did not undo its changes, and read files again before you change them. If your tasks \
         overlap, tell the user instead of overwriting the other one's work."
    )}});
    if first {
        out["systemMessage"] = json!(format!("sherd: {name} was also changed by the session {others}"));
    }
    Some(out)
}

/// Lists of tabs that are long gone.
fn sweep() {
    for e in fs::read_dir(dir()).into_iter().flatten().flatten() {
        let age = e.metadata().and_then(|m| m.modified()).ok().and_then(|t| t.elapsed().ok());
        if age.is_some_and(|a| a > Duration::from_secs(86_400)) {
            let _ = fs::remove_file(e.path());
        }
    }
}
