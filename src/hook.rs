//! `sherd hook`: Claude Code runs it on session events. It never fails the session.
use crate::{
    accounts, asks, claude, deputy, edits, groups, limits, names,
    paths::{now_ms, tail},
    providers,
    record::{self, Record, Status},
    wrapper::Command,
};
use serde_json::{json, Value};
use std::{io::Read, path::Path};

/// Set for claude by the wrapper. Sessions without it are not ours.
pub const TAB_VAR: &str = "SESSIONHERD_TAB";

/// Comes before what the user wrote while Claude was working. The page knows the message by it.
pub const WROTE: &str =
    "The user wrote this in sherd while you were working. Take it into account from here on, \
    then go on with what you were doing unless it says otherwise:\n\n";

/// Claude still believes in a wakeup that ended with the process.
const NO_WAKEUP: &str = "sherd restarted this session. The wakeup you had set with ScheduleWakeup is gone. \
    If the loop should go on, set it again after you have answered the user.";

pub fn run() {
    // Also for `claude -p`, which is not one of our tabs.
    accounts::hand_to_commands();
    let Ok(tab) = std::env::var(TAB_VAR) else {
        return;
    };
    let mut text = String::new();
    if std::io::stdin().read_to_string(&mut text).is_err() {
        return;
    }
    let Ok(event) = serde_json::from_str::<Value>(text.trim_start_matches('\u{feff}')) else {
        return;
    };
    // Comes after every step.
    if event["hook_event_name"] == "PostToolUse" {
        let edited = matches!(event["tool_name"].as_str(), Some("Edit" | "Write" | "NotebookEdit"));
        let warning = edited.then(|| edits::on_edit(&event)).flatten();
        if let Some(answer) = with_message(&tab, &event, warning) {
            println!("{answer}");
        }
        return;
    }
    // Nobody is asked, so the session does not wait either.
    if event["hook_event_name"] == "PermissionRequest"
        && record::load(&tab)
            .is_some_and(|r| event["session_id"] == r.session_id.as_str() && reads_given(&r, &event))
    {
        println!("{}", permitted(&event["tool_input"], true, ""));
        return;
    }
    let limit = (event["hook_event_name"] == "StopFailure" && event["error"] == "rate_limit")
        .then(|| record::load(&tab).filter(|r| event["session_id"] == r.session_id.as_str()))
        .flatten()
        // Only Claude has limits that reset or another account to go on with.
        .filter(|r| r.provider.is_none())
        .and_then(|r| limits::just_reached(&r));
    let (mut ours, mut slept) = (false, false);
    let Some(record) = record::update(&tab, |r| {
        let had = r.crons > 0 && event["source"] == "resume" && event["session_id"] == r.session_id.as_str();
        ours = apply(r, &event);
        slept = ours && had;
        if ours && limit.is_some() {
            r.limit = limit;
        }
        ours
    }) else {
        return;
    };
    if event["hook_event_name"] == "SessionStart" {
        providers::remember(&record.session_id);
    }
    if slept {
        let told = json!({"hookEventName": "SessionStart", "additionalContext": NO_WAKEUP});
        println!("{}", json!({"hookSpecificOutput": told}));
    }
    if ours && !record.deputy {
        if let Some(answer) = deputy::on_event(&record, &event).or_else(|| asks::wait(&record, &event)) {
            println!("{answer}");
        }
    }
}

/// Adds what the user wrote in the meantime to what Claude is told after a step.
fn with_message(tab: &str, event: &Value, answer: Option<Value>) -> Option<Value> {
    // The steps of an agent are not seen by the Claude that the user writes to.
    if event["agent_id"].is_string() || !record::command_path(tab).exists() {
        return answer;
    }
    let ours = record::load(tab).is_some_and(|r| event["session_id"] == r.session_id.as_str() && !r.deputy);
    let Some(message) = ours.then(|| Command::take_message(tab)).flatten() else {
        return answer;
    };
    remember_files(tab, &message);
    let mut answer =
        answer.unwrap_or_else(|| json!({"hookSpecificOutput": {"hookEventName": "PostToolUse"}}));
    let told = &mut answer["hookSpecificOutput"]["additionalContext"];
    let before = told.as_str().map(|t| format!("{t}\n\n")).unwrap_or_default();
    *told = json!(format!("{before}{WROTE}{message}"));
    Some(answer)
}

/// Claude may read them later without asking, see `reads_given`.
pub fn remember_files(tab: &str, message: &str) {
    let files = files_in(message);
    if !files.is_empty() {
        record::update(tab, |r| {
            r.given.extend(files);
            let old = r.given.len().saturating_sub(100);
            r.given.drain(..old);
            true
        });
    }
}

/// The files a message names as `@"path"`.
fn files_in(message: &str) -> Vec<String> {
    message.split("@\"").skip(1).filter_map(|p| Some(p.split_once('"')?.0.to_string())).collect()
}

/// Claude Code reads files that a prompt names without asking. One that came with a message in between is
/// just as much the user's.
fn reads_given(r: &Record, event: &Value) -> bool {
    let same = |a: &str, b: &str| match cfg!(windows) {
        true => a.replace('\\', "/").eq_ignore_ascii_case(&b.replace('\\', "/")),
        false => a == b,
    };
    event["tool_name"] == "Read"
        && event["tool_input"]["file_path"].as_str().is_some_and(|f| r.given.iter().any(|g| same(g, f)))
}

fn field(event: &Value, name: &str) -> String {
    event[name].as_str().unwrap_or_default().to_string()
}

/// Updates the record. False when the event belongs to another session, such as a `claude -p`
/// that this session started and that inherited the variable.
pub fn apply(r: &mut Record, event: &Value) -> bool {
    let id = field(event, "session_id");
    let name = field(event, "hook_event_name");
    if id.is_empty() {
        return false;
    }
    if id != r.session_id {
        let takes_over = name == "SessionStart" && (r.session_id.is_empty() || r.switching);
        if !takes_over {
            return false;
        }
        if event["source"] == "clear" {
            groups::follow(&r.session_id, &id);
        }
        r.prompted = event["source"] != "clear" && event["source"] != "startup";
        r.session_id = id;
        r.last_message.clear();
        r.first_prompt.clear();
        r.asking = false;
        r.crons = 0;
        r.error = None;
        r.limit = None;
        r.halted = false;
        r.left = None;
        r.given.clear();
    }
    for (value, slot) in
        [(field(event, "cwd"), &mut r.cwd), (field(event, "transcript_path"), &mut r.transcript)]
    {
        if !value.is_empty() && (name == "SessionStart" || slot.is_empty()) {
            *slot = value;
        }
    }
    if !Path::new(&r.transcript).is_file() {
        if let Some(path) = claude::file_of(r) {
            r.transcript = path.to_string_lossy().into_owned();
        }
    }
    if let Some(mode) = event["permission_mode"].as_str() {
        r.permission_mode = Some(mode.to_string());
    }
    match name.as_str() {
        "SessionStart" => {
            r.switching = false;
            r.ended = false;
            if let Some(title) = event["session_title"].as_str() {
                r.name = names::of(&r.session_id, title.to_string());
            }
            if event["source"] != "compact" {
                names::settled(&r.session_id);
                (r.crons, r.due) = (0, 0);
                r.set_status(Status::Idle);
            }
        }
        "UserPromptSubmit" => {
            r.set_status(Status::Working);
            r.prompted = true;
            r.asking = false;
            r.error = None;
            r.limit = None;
            r.halted = false;
            r.left = None;
            if r.first_prompt.is_empty() {
                r.first_prompt = field(event, "prompt").chars().take(500).collect();
            }
            if !std::mem::take(&mut r.deputy_prompt) {
                r.deputy_streak = 0;
            }
        }
        "PreToolUse" | "PermissionRequest" => {
            r.set_status(Status::Waiting);
            r.question = Some(question(event));
        }
        "Stop" => {
            let some = |key: &str| event[key].as_array().map_or(0, Vec::len);
            let crons = event["session_crons"].as_array().map_or(&[][..], Vec::as_slice);
            // A version of Claude Code that does not tell them apart may lose any of them.
            r.crons =
                crons.iter().filter(|c| c["loop"] == true || c["next_fire_at"].as_f64().is_none()).count();
            r.due = crons
                .iter()
                .filter_map(|c| c["next_fire_at"].as_f64())
                .map(|at| at as u64)
                .min()
                .unwrap_or(0);
            r.set_status(if some("background_tasks") > 0 { Status::Background } else { Status::Idle });
            r.last_message = tail(&field(event, "last_assistant_message"), 4000);
            r.asking = claude::asks(&r.last_message);
            r.halted = false;
            // Claude Code may have continued by itself after a limit.
            r.error = None;
            r.limit = None;
        }
        "StopFailure" => {
            r.set_status(Status::Idle);
            r.limit = None;
            r.error = Some(field(event, "last_assistant_message")).filter(|m| !m.is_empty());
        }
        "PostModelSwitch" => {
            // Keep an alias such as "opus" as typed, so a refresh picks up its newest version.
            let source = field(event, "source");
            if source != "auto" && source != "resume" {
                // Null means the account's default model.
                r.model = event["requested_model"].as_str().map(str::to_string);
            }
        }
        "SessionEnd" => match event["reason"].as_str() {
            Some("clear" | "resume") => r.switching = true,
            Some("prompt_input_exit" | "logout") => r.ended = true,
            // A closed window or a shutdown: the session was cut and stays restorable.
            _ => {}
        },
        _ => {}
    }
    r.updated = now_ms();
    true
}

/// One line that says what the session wants.
pub fn question(event: &Value) -> String {
    let input = &event["tool_input"];
    if let Some(list) = input["questions"].as_array() {
        let all: Vec<_> = list.iter().filter_map(|q| q["question"].as_str()).collect();
        return all.join(" / ");
    }
    let tool = field(event, "tool_name");
    if tool == "ExitPlanMode" {
        return "Approve the plan?".into();
    }
    let detail = ["command", "file_path", "url", "description"]
        .iter()
        .find_map(|k| input[k].as_str())
        .unwrap_or_default();
    format!("Allow {tool}: {detail}").trim_end_matches([':', ' ']).chars().take(400).collect()
}

/// The answer to an AskUserQuestion call, as if the user had picked it.
pub fn answered(input: &Value, answers: &Value) -> Value {
    let mut input = input.clone();
    input["answers"] = answers.clone();
    json!({"hookSpecificOutput": {"hookEventName": "PreToolUse", "permissionDecision": "allow", "updatedInput": input}})
}

/// The answer to a permission prompt.
pub fn permitted(input: &Value, allow: bool, reason: &str) -> Value {
    let decision = if allow {
        json!({"behavior": "allow", "updatedInput": input})
    } else {
        json!({"behavior": "deny", "message": reason})
    };
    json!({"hookSpecificOutput": {"hookEventName": "PermissionRequest", "decision": decision}})
}

#[cfg(test)]
mod tests {
    use super::*;

    fn event(id: &str, name: &str, more: Value) -> Value {
        let mut e = json!({"session_id": id, "hook_event_name": name, "cwd": "/w"});
        for (k, v) in more.as_object().into_iter().flatten() {
            e[k] = v.clone();
        }
        e
    }

    fn started() -> Record {
        let mut r = Record { session_id: "a".into(), ..Default::default() };
        assert!(apply(&mut r, &event("a", "SessionStart", json!({"source": "startup"}))));
        assert!(apply(&mut r, &event("a", "UserPromptSubmit", json!({"prompt": "go"}))));
        r
    }

    #[test]
    fn a_nested_claude_does_not_touch_the_record() {
        let mut r = started();
        for e in [
            event("b", "SessionStart", json!({"source": "startup"})),
            event("b", "SessionStart", json!({"source": "resume"})),
            event("b", "Stop", json!({"last_assistant_message": "x?"})),
            event("b", "SessionEnd", json!({"reason": "prompt_input_exit"})),
        ] {
            assert!(!apply(&mut r, &e));
        }
        assert_eq!((r.session_id.as_str(), r.status, r.ended), ("a", Status::Working, false));
    }

    #[test]
    fn clear_and_resume_move_the_tab_to_the_new_session() {
        let mut r = started();
        apply(&mut r, &event("a", "SessionEnd", json!({"reason": "clear"})));
        assert!(!r.ended);
        apply(&mut r, &event("b", "SessionStart", json!({"source": "clear"})));
        assert_eq!((r.session_id.as_str(), r.prompted), ("b", false));
        apply(&mut r, &event("b", "SessionEnd", json!({"reason": "resume"})));
        apply(&mut r, &event("c", "SessionStart", json!({"source": "resume"})));
        assert_eq!((r.session_id.as_str(), r.prompted), ("c", true));
    }

    #[test]
    fn only_leaving_from_the_prompt_ends_a_session() {
        let mut r = started();
        apply(&mut r, &event("a", "SessionEnd", json!({"reason": "other"})));
        assert!(!r.ended);
        apply(&mut r, &event("a", "SessionEnd", json!({"reason": "prompt_input_exit"})));
        assert!(r.ended);
    }

    #[test]
    fn what_a_stopped_session_was_doing() {
        let mut r = started();
        apply(
            &mut r,
            &event(
                "a",
                "Stop",
                json!({"last_assistant_message": "Done. Continue?", "background_tasks": [], "session_crons": [{}]}),
            ),
        );
        assert_eq!((r.status, r.asking, r.crons), (Status::Idle, true, 1));
        apply(
            &mut r,
            &event(
                "a",
                "Stop",
                json!({"last_assistant_message": "Done.", "background_tasks": [{"type": "shell"}]}),
            ),
        );
        assert_eq!((r.status, r.asking, r.crons), (Status::Background, false, 0));
        let crons = json!([{"id": "x", "next_fire_at": 9000.25}, {"loop": true, "next_fire_at": 7000}]);
        apply(&mut r, &event("a", "Stop", json!({"session_crons": crons})));
        assert_eq!((r.crons, r.due), (1, 7000), "only the loop would be lost");
    }

    #[test]
    fn a_user_prompt_resets_the_deputy_streak() {
        let mut r = started();
        r.deputy_streak = 3;
        r.deputy_prompt = true;
        apply(&mut r, &event("a", "UserPromptSubmit", json!({"prompt": "go on"})));
        assert_eq!(r.deputy_streak, 3);
        apply(&mut r, &event("a", "UserPromptSubmit", json!({"prompt": "me"})));
        assert_eq!(r.deputy_streak, 0);
    }

    #[test]
    fn a_model_alias_is_kept_as_typed() {
        let mut r = started();
        apply(
            &mut r,
            &event("a", "PostModelSwitch", json!({"source": "command", "requested_model": "opus"})),
        );
        apply(&mut r, &event("a", "PostModelSwitch", json!({"source": "auto", "requested_model": null})));
        apply(&mut r, &event("a", "PostModelSwitch", json!({"source": "resume", "requested_model": "old"})));
        assert_eq!(r.model.as_deref(), Some("opus"));
    }

    #[test]
    fn only_files_that_came_with_a_message_are_read_without_asking() {
        let given = files_in("Look at @\"/a b/c.png\" and\n@\"/d.txt\" @\"half");
        assert_eq!(given, ["/a b/c.png", "/d.txt"]);
        let r = Record { given, ..Default::default() };
        let ask = |tool: &str, file: &str| {
            event("a", "PermissionRequest", json!({"tool_name": tool, "tool_input": {"file_path": file}}))
        };
        assert!(reads_given(&r, &ask("Read", "/a b/c.png")));
        assert!(!reads_given(&r, &ask("Edit", "/a b/c.png")) && !reads_given(&r, &ask("Read", "/a b/other")));
    }

    #[test]
    fn questions_read_well() {
        let ask = json!({"tool_name": "AskUserQuestion", "tool_input": {"questions": [{"question": "Tea?"}, {"question": "Milk?"}]}});
        assert_eq!(question(&ask), "Tea? / Milk?");
        let bash = json!({"tool_name": "Bash", "tool_input": {"command": "git push"}});
        assert_eq!(question(&bash), "Allow Bash: git push");
        assert_eq!(question(&json!({"tool_name": "mcp__x__y", "tool_input": {}})), "Allow mcp__x__y");
    }
}
