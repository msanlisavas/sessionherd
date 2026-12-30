//! A stand-in for claude in the integration tests. It logs its arguments, reports hook events to
//! sherd like claude does, and follows instructions from a file.
use serde_json::{json, Value};
use std::{
    env, fs,
    io::Write,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    thread::sleep,
    time::Duration,
};

fn log(dir: &Path, line: &str) {
    let mut f = fs::OpenOptions::new().create(true).append(true).open(dir.join("log")).unwrap();
    f.write_all(format!("{line}\n").as_bytes()).unwrap();
}

fn hook(dir: &Path, id: &str, name: &str, more: Value) {
    let mut event = json!({"session_id": id, "hook_event_name": name, "cwd": env::current_dir().unwrap()});
    for (k, v) in more.as_object().unwrap() {
        event[k] = v.clone();
    }
    let mut child = Command::new(env::var("FAKE_SHERD").unwrap())
        .arg("hook")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(event.to_string().as_bytes()).unwrap();
    let out = child.wait_with_output().unwrap();
    let out = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if !out.is_empty() {
        log(dir, &format!("hook {name} {out}"));
    }
}

fn main() {
    let args: Vec<String> = env::args().skip(1).collect();
    if args == ["sleep"] {
        sleep(Duration::from_secs(60));
        return;
    }
    let dir = PathBuf::from(env::var("FAKE_DIR").unwrap());
    log(&dir, &format!("args {}", json!(args)));
    log(&dir, &format!("key {}", env::var("ANTHROPIC_API_KEY").unwrap_or_else(|_| "none".into())));
    for name in ["ANTHROPIC_AUTH_TOKEN", "ANTHROPIC_BASE_URL", "ANTHROPIC_MODEL"] {
        log(&dir, &format!("{name} {}", env::var(name).unwrap_or_else(|_| "none".into())));
    }
    log(&dir, &format!("config {}", env::var("CLAUDE_CONFIG_DIR").unwrap_or_else(|_| "default".into())));
    if env::var_os("CLAUDE_CODE_DISABLE_ACCOUNT_DIALOG").is_some() {
        log(&dir, "no account dialog");
    }
    let after = |flag: &str| args.iter().position(|a| a == flag).map(|i| args[i + 1].clone());
    let resumed = after("--resume");
    let id = resumed.clone().or_else(|| after("--session-id")).expect("a session id");
    let source = if resumed.is_some() { "resume" } else { "startup" };
    hook(&dir, &id, "SessionStart", json!({"source": source}));
    if args.iter().any(|a| a == "sherd deputy") {
        log(&dir, "deputy ready");
        sleep(Duration::from_secs(60));
        return;
    }
    if let Some(prompt) = after("--") {
        hook(&dir, &id, "UserPromptSubmit", json!({"prompt": prompt}));
        hook(&dir, &id, "Stop", json!({"last_assistant_message": "Did it."}));
    }
    log(&dir, "ready");
    let orders = dir.join("do");
    loop {
        sleep(Duration::from_millis(30));
        let Ok(order) = fs::read_to_string(&orders) else {
            continue;
        };
        let _ = fs::remove_file(&orders);
        let (what, text) = order.split_once(' ').unwrap_or((&order, ""));
        match what {
            "prompt" => hook(&dir, &id, "UserPromptSubmit", json!({"prompt": text})),
            "stop" => hook(&dir, &id, "Stop", json!({"last_assistant_message": text})),
            "scheduled" => {
                let crons = serde_json::from_str::<Value>(text).unwrap();
                hook(&dir, &id, "Stop", json!({"last_assistant_message": "Set.", "session_crons": crons}));
            }
            "background" => {
                // Left running on purpose: the tests check that sherd ends it.
                #[allow(clippy::zombie_processes)]
                let child = Command::new(env::current_exe().unwrap()).arg("sleep").spawn().unwrap();
                log(&dir, &format!("child {}", child.id()));
                hook(
                    &dir,
                    &id,
                    "Stop",
                    json!({"last_assistant_message": "Server runs.", "background_tasks": [{}]}),
                );
            }
            "ask" => hook(
                &dir,
                &id,
                "PreToolUse",
                json!({"tool_name": "AskUserQuestion", "tool_input": {"questions": [{"question": text}]}}),
            ),
            // The hook waits until somebody answers, while the session goes on listening.
            "permit" => {
                let (dir, id, input) =
                    (dir.clone(), id.clone(), serde_json::from_str::<Value>(text).unwrap());
                std::thread::spawn(move || hook(&dir, &id, "PermissionRequest", input));
            }
            "edit" => hook(
                &dir,
                &id,
                "PostToolUse",
                json!({"tool_name": "Edit", "tool_input": {"file_path": text}}),
            ),
            // The account has used up its limit until then.
            "limit" => {
                let config = env::var("CLAUDE_CONFIG_DIR").map(PathBuf::from);
                let config = config.unwrap_or_else(|_| Path::new(&env::var("HOME").unwrap()).join(".claude"));
                let project = config.join("projects").join("fake-project");
                fs::create_dir_all(&project).unwrap();
                let message = "You've hit your session limit";
                let entry = json!({
                    "type": "assistant", "isApiErrorMessage": true, "error": "rate_limit", "sessionId": id,
                    "message": {"content": [{"type": "text", "text": message}]},
                    "quotaLimits": {"status": "rejected", "rateLimitType": "five_hour",
                                    "resetsAt": text.parse::<u64>().unwrap()},
                });
                let mut f = fs::OpenOptions::new();
                let mut f = f.create(true).append(true).open(project.join(format!("{id}.jsonl"))).unwrap();
                f.write_all(format!("{entry}\n").as_bytes()).unwrap();
                let failure = json!({"error": "rate_limit", "last_assistant_message": message});
                hook(&dir, &id, "StopFailure", failure);
            }
            "exit" => {
                hook(&dir, &id, "SessionEnd", json!({"reason": "prompt_input_exit"}));
                return;
            }
            other => panic!("unknown order {other}"),
        }
        log(&dir, &format!("done {what}"));
    }
}
