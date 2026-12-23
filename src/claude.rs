//! What sessionherd reads from Claude Code itself. None of these files are a documented interface,
//! so everything here returns "don't know" rather than failing.
use crate::{
    accounts, names, paths,
    record::{Record, Status},
};
use serde::Deserialize;
use serde_json::Value;
use std::{
    env, fs,
    io::{Read, Seek, SeekFrom},
    path::{Path, PathBuf},
    process::Command,
};

/// `~/.claude/sessions/<pid>.json`: one per running session.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Live {
    pub pid: u32,
    pub session_id: String,
    pub cwd: String,
    pub name: String,
    pub kind: String,
    pub status: String,
    pub status_updated_at: u64,
    pub started_at: u64,
}

impl Live {
    /// False for a file left behind by a dead session whose process id something else has now.
    fn runs(&self) -> bool {
        const CLOCK_SLACK_MS: u64 = 60_000;
        crate::sys::started_ms(self.pid)
            .is_some_and(|ms| self.started_at == 0 || ms <= self.started_at + CLOCK_SLACK_MS)
    }

    pub fn status(&self) -> Option<Status> {
        Some(match self.status.as_str() {
            "busy" => Status::Working,
            "idle" => Status::Idle,
            "shell" => Status::Background,
            "waiting" => Status::Waiting,
            _ => return None,
        })
    }
}

impl Live {
    /// At a usage limit Claude Code asks in the terminal how to go on. That is no question of the work.
    fn status_for(&self, r: &Record) -> Option<Status> {
        self.status().filter(|s| *s != Status::Waiting || r.limit.is_none())
    }
}

fn named(mut l: Live) -> Live {
    l.name = names::of(&l.session_id, l.name);
    l
}

pub fn live(pid: u32) -> Option<Live> {
    let file = format!("{pid}.json");
    accounts::dirs().iter().find_map(|d| paths::read_json(&d.join("sessions").join(&file))).map(named)
}

/// Every interactive session whose process still runs.
pub fn all_live() -> Vec<Live> {
    accounts::dirs()
        .iter()
        .filter_map(|d| fs::read_dir(d.join("sessions")).ok())
        .flatten()
        .flatten()
        .filter(|e| e.path().extension().is_some_and(|x| x == "json"))
        .filter_map(|e| paths::read_json::<Live>(&e.path()))
        .filter(|l| l.pid != 0 && l.kind == "interactive")
        .filter(Live::runs)
        .map(named)
        .collect()
}

/// What claude reports about the session in this tab.
pub fn live_of(r: &Record) -> Option<Live> {
    // Behind a launcher script the process id is not claude's own.
    live(r.claude_pid)
        .filter(|l| l.session_id == r.session_id)
        .or_else(|| all_live().into_iter().find(|l| l.session_id == r.session_id))
}

/// The status to go by before ending claude. Another hook can keep a session working after its Stop
/// event, so claude's own "busy" counts however old it is.
pub fn status_now(r: &Record) -> Status {
    match live_of(r).and_then(|l| l.status_for(r)) {
        Some(s @ (Status::Working | Status::Waiting)) => s,
        Some(Status::Background) if r.status == Status::Idle => Status::Background,
        _ => r.status,
    }
}

/// Does `--resume` have something to find? Claude writes the file for more than prompts, /clear for one.
pub fn has_conversation(r: &Record) -> bool {
    r.prompted && !is_of(Path::new(&r.transcript), r) || file_of(r).is_some()
}

fn is_of(path: &Path, r: &Record) -> bool {
    !r.session_id.is_empty() && path.file_stem().is_some_and(|s| s == r.session_id.as_str())
}

/// The file with the conversation. In a session that went to another folder, Claude Code can name a file there
/// that does not exist, while it goes on writing to the one in the folder where the session began.
pub fn file_of(r: &Record) -> Option<PathBuf> {
    let told = PathBuf::from(&r.transcript);
    if r.session_id.is_empty() || is_of(&told, r) && told.is_file() {
        return (!r.session_id.is_empty()).then_some(told);
    }
    let file = format!("{}.jsonl", r.session_id);
    accounts::dirs()
        .iter()
        .filter_map(|d| fs::read_dir(d.join("projects")).ok())
        .flatten()
        .flatten()
        .filter_map(|d| {
            let path = d.path().join(&file);
            let about = fs::metadata(&path).ok().filter(|m| m.is_file())?;
            Some((about.modified().ok(), path))
        })
        // An account that another one took over from keeps an older copy.
        .max()
        .map(|(_, path)| path)
}

/// How to start claude.
#[derive(Clone, Debug, PartialEq)]
pub struct Program {
    pub exe: PathBuf,
    /// Set when `exe` is node.
    script: Option<PathBuf>,
}

impl Program {
    pub fn command(&self, args: &[String]) -> Command {
        let mut command = Command::new(&self.exe);
        command.args(&self.script);
        let batch = self
            .exe
            .extension()
            .is_some_and(|x| x.eq_ignore_ascii_case("cmd") || x.eq_ignore_ascii_case("bat"));
        if batch {
            // Batch files cannot be given line breaks.
            command.args(args.iter().map(|a| a.replace(['\r', '\n'], " ")));
        } else {
            command.args(args);
        }
        command
    }
}

/// Looks through the launcher npm writes on Windows: ending or feeding the program itself is reliable.
fn behind_shim(cmd: &Path) -> Option<Program> {
    let text = fs::read_to_string(cmd).ok()?;
    let dir = cmd.parent()?;
    let target = text
        .split('"')
        .filter_map(|part| part.strip_prefix("%dp0%").or(part.strip_prefix("%~dp0")))
        .map(|rest| dir.join(rest.trim_start_matches('\\').replace('\\', "/")))
        .rfind(|p| p.is_file() && p.file_name().is_some_and(|n| n != "node.exe"))?;
    match target.extension()?.to_str()? {
        "exe" => Some(Program { exe: target, script: None }),
        "js" | "cjs" | "mjs" => {
            let node = dir.join("node.exe");
            let exe = if node.is_file() { node } else { "node".into() };
            Some(Program { exe, script: Some(target) })
        }
        _ => None,
    }
}

/// The real claude, never sessionherd itself.
pub fn find() -> Option<Program> {
    let path = find_file()?;
    let shim = path.extension().is_some_and(|x| x.eq_ignore_ascii_case("cmd"));
    Some(shim.then(|| behind_shim(&path)).flatten().unwrap_or(Program { exe: path, script: None }))
}

fn find_file() -> Option<PathBuf> {
    if let Some(p) = env::var_os("SESSIONHERD_CLAUDE") {
        return Some(p.into());
    }
    let names: &[&str] = if cfg!(windows) { &["claude.exe", "claude.cmd"] } else { &["claude"] };
    let mut dirs: Vec<PathBuf> =
        env::var_os("PATH").map(|p| env::split_paths(&p).collect()).unwrap_or_default();
    dirs.push(paths::user_home().join(".local").join("bin"));
    dirs.push(paths::claude().join("local"));
    dirs.iter().flat_map(|d| names.iter().map(move |n| d.join(n))).find(|p| p.is_file())
}

/// What this entry holds of what was said: `user` or `assistant`, and the text.
pub fn text_of(entry: &Value) -> Option<(&str, String)> {
    let kind = entry["type"].as_str()?;
    if !matches!(kind, "user" | "assistant") || entry["isSidechain"] == true || entry["isMeta"] == true {
        return None;
    }
    let text = match &entry["message"]["content"] {
        Value::String(s) => s.clone(),
        Value::Array(parts) => parts
            .iter()
            .filter(|p| p["type"] == "text")
            .filter_map(|p| p["text"].as_str())
            .collect::<Vec<_>>()
            .join("\n"),
        _ => return None,
    };
    let text = text.trim();
    // Slash commands and other machine-written entries start with a tag.
    (!text.is_empty() && !text.starts_with('<')).then(|| (kind, text.to_string()))
}

/// What the user typed, if that is what this entry holds.
pub fn prompt_of(entry: &Value) -> Option<String> {
    text_of(entry).filter(|(kind, _)| *kind == "user").map(|(_, text)| text)
}

/// The first request and the last few messages of a conversation.
pub fn conversation(transcript: &Path) -> (String, Vec<String>) {
    const PART: u64 = 512 * 1024;
    let read = || -> std::io::Result<(String, String)> {
        let mut file = fs::File::open(transcript)?;
        let size = file.metadata()?.len();
        let (mut head, mut end) = (Vec::new(), Vec::new());
        file.by_ref().take(PART).read_to_end(&mut head)?;
        file.seek(SeekFrom::Start(size.saturating_sub(PART)))?;
        file.read_to_end(&mut end)?;
        Ok((String::from_utf8_lossy(&head).into_owned(), String::from_utf8_lossy(&end).into_owned()))
    };
    let Ok((head, end)) = read() else {
        return Default::default();
    };
    // Lines cut by the size limit do not parse and are skipped.
    let entries = |part: &str| -> Vec<(String, String)> {
        part.lines()
            .filter_map(|l| serde_json::from_str::<Value>(l).ok())
            .filter_map(|v| text_of(&v).map(|(k, t)| (k.to_string(), t)))
            .collect()
    };
    let task = entries(&head)
        .into_iter()
        .find(|(kind, _)| kind == "user")
        .map(|(_, text)| text.chars().take(2000).collect())
        .unwrap_or_default();
    let recent = entries(&end);
    let recent = recent[recent.len().saturating_sub(8)..]
        .iter()
        .map(|(kind, text)| format!("{kind}: {}", paths::tail(text, 1500)))
        .collect();
    (task, recent)
}

/// Does the last paragraph ask something? Works for any language that uses a question mark.
pub fn asks(message: &str) -> bool {
    message.trim().rsplit("\n\n").next().is_some_and(|p| p.contains(['?', '？', '؟']))
}

/// Takes over what claude itself says about a session, if it is newer than what the hooks said.
pub fn apply(live: &Live, r: &mut Record) -> bool {
    if !r.session_id.is_empty() && live.session_id != r.session_id {
        return false;
    }
    let mut changed = false;
    if !live.name.is_empty() && live.name != r.name {
        r.name = live.name.clone();
        changed = true;
    }
    if let Some(status) = live.status_for(r) {
        if status != r.status && live.status_updated_at > r.status_at {
            // The hook for a normal end comes too, and takes this back.
            r.halted |= r.status == Status::Working && status == Status::Idle;
            r.set_status(status);
            // Also when the hooks do not run, as with --bare.
            r.prompted |= status == Status::Working;
            changed = true;
        }
    }
    changed
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn questions_in_plain_text() {
        assert!(asks("Step 1 is done.\n\nShall I continue?"));
        assert!(asks("That is done. Shall I go on?\n"));
        assert!(asks("Which one?\n- A\n- B"));
        assert!(!asks("Why did it fail? A typo.\n\nFixed and tested."));
        assert!(!asks(""));
    }

    #[test]
    fn the_menu_at_a_limit_is_no_question() {
        let live = Live { status: "waiting".into(), status_updated_at: 5, ..Default::default() };
        let mut r = Record { limit: Some(Default::default()), ..Default::default() };
        apply(&live, &mut r);
        assert_eq!(r.status, Status::Idle);
        r.limit = None;
        apply(&live, &mut r);
        assert_eq!(r.status, Status::Waiting);
    }

    #[test]
    fn a_reused_process_id_is_not_a_session() {
        let me = std::process::id();
        let started = crate::sys::started_ms(me).unwrap();
        let now = paths::now_ms();
        assert!(started <= now + 2000 && now - started.min(now) < 3_600_000, "{started} {now}");
        assert!(Live { pid: me, started_at: now, ..Default::default() }.runs());
        assert!(!Live { pid: me, started_at: started - 3_600_000, ..Default::default() }.runs());
    }

    #[test]
    fn looks_behind_the_npm_launcher() {
        let dir = env::temp_dir().join(format!("sherd-shim-{}", std::process::id()));
        fs::create_dir_all(dir.join("node_modules/cc")).unwrap();
        fs::write(dir.join("node_modules/cc/cli.js"), "").unwrap();
        let cmd = dir.join("claude.cmd");
        fs::write(
            &cmd,
            "IF EXIST \"%dp0%\\node.exe\" (x)\r\n\"%_prog%\"  \"%dp0%\\node_modules\\cc\\cli.js\" %*",
        )
        .unwrap();
        let p = behind_shim(&cmd).unwrap();
        assert_eq!(p.exe, Path::new("node"));
        assert!(p.script.unwrap().ends_with("cli.js"));
        fs::write(dir.join("node_modules/cc/claude.exe"), "").unwrap();
        fs::write(&cmd, "\"%dp0%\\node_modules\\cc\\claude.exe\"   %*").unwrap();
        assert!(behind_shim(&cmd).unwrap().exe.ends_with("claude.exe"));
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn newer_information_wins() {
        let mut r = Record { session_id: "a".into(), ..Default::default() };
        r.set_status(Status::Waiting);
        let mut l = Live { session_id: "a".into(), status: "busy".into(), ..Default::default() };
        assert!(!apply(&l, &mut r), "older than the hook");
        l.status_updated_at = r.status_at + 1;
        assert!(apply(&l, &mut r));
        assert_eq!(r.status, Status::Working);
        l.session_id = "b".into();
        l.status = "idle".into();
        l.status_updated_at += 5;
        assert!(!apply(&l, &mut r), "another session");
    }
}
