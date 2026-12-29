//! A conversation as the browser page shows it, read in parts from the file Claude Code keeps.
use crate::{
    claude, closed, flags,
    hook::WROTE,
    record::{self, Record},
    statusline::Used,
};
use serde::Serialize;
use serde_json::{json, Value};
use std::{
    fs::File,
    io::{self, Read, Seek, SeekFrom},
    path::{Path, PathBuf},
};

/// How much of the file is read for one part at first. Pictures and long output can fill that with little to
/// show, so it goes on until there is enough to read.
const PART: u64 = 384 * 1024;
const ENOUGH: usize = 60;
const MOST: u64 = 8 * 1024 * 1024;
/// If more than this was added since the last look, the page starts over with the end.
const NEWS: u64 = 4 * 1024 * 1024;
const GLANCE: u64 = 64 * 1024;
const TEXT: usize = 40_000;
const DETAIL: usize = 4_000;

#[derive(Serialize, Default, Debug)]
pub struct Part {
    pub items: Vec<Value>,
    /// Where this part begins and ends in the file.
    pub from: u64,
    pub to: u64,
    /// The page has to forget what it has.
    pub fresh: bool,
    /// How much Claude reads with every answer now.
    pub tokens: Option<u64>,
}

pub enum Want {
    End,
    Since(u64),
    Before(u64),
}

/// Shortens a long text in the middle of nowhere and says so.
fn cut(text: &str, most: usize) -> String {
    match text.char_indices().nth(most) {
        Some((at, _)) => format!("{}\n[shortened]", &text[..at]),
        None => text.to_string(),
    }
}

/// The same with every text in it shortened.
pub fn trimmed(value: &Value) -> Value {
    match value {
        Value::String(s) => cut(s, DETAIL).into(),
        Value::Array(list) => list.iter().take(50).map(trimmed).collect(),
        Value::Object(map) => map.iter().map(|(k, v)| (k.clone(), trimmed(v))).collect(),
        other => other.clone(),
    }
}

fn between<'a>(text: &'a str, a: &str, b: &str) -> Option<&'a str> {
    let rest = &text[text.find(a)? + a.len()..];
    Some(&rest[..rest.find(b)?])
}

/// Claude Code marks what was pasted into the terminal with a tag that the user never sees.
fn without_paste_tags(text: &str) -> String {
    let mut out = String::new();
    let mut rest = text;
    while let Some(at) = rest.find("<pasted_content id=\"").or_else(|| rest.find("</pasted_content")) {
        let Some(len) = rest[at..].find('>') else {
            break;
        };
        out += &rest[..at];
        rest = &rest[at + len + 1..];
    }
    out + rest
}

/// What a text of the user is: typed, a slash command, or written by the program.
fn typed(text: &str) -> Option<Value> {
    let text = without_paste_tags(text);
    let text = text.trim();
    if text.starts_with("[Request interrupted") {
        return Some(json!({"kind": "note", "text": "Interrupted"}));
    }
    if text.starts_with('<') {
        let name = between(text, "<command-name>", "</command-name>")?;
        let args = between(text, "<command-args>", "</command-args>").unwrap_or_default();
        return Some(json!({"kind": "you", "text": format!("{name} {args}").trim()}));
    }
    (!text.is_empty()).then(|| json!({"kind": "you", "text": cut(text, TEXT)}))
}

fn result_text(content: &Value) -> String {
    match content {
        Value::String(s) => s.clone(),
        Value::Array(parts) => {
            parts.iter().map(|p| p["text"].as_str().unwrap_or("[image]")).collect::<Vec<_>>().join("\n")
        }
        _ => String::new(),
    }
}

/// Adds what one line of the file shows.
fn read_entry(entry: &Value, part: &mut Part) {
    if entry["isSidechain"] == true || entry["isMeta"] == true {
        return;
    }
    let mut add = |mut item: Value| {
        item["at"] = entry["timestamp"].clone();
        part.items.push(item);
    };
    let content = &entry["message"]["content"];
    match entry["type"].as_str().unwrap_or_default() {
        "user" if entry["isCompactSummary"] == true => {
            add(json!({"kind": "note", "text": "The conversation was compacted here"}));
        }
        "user" => match content {
            Value::String(text) => typed(text).into_iter().for_each(add),
            Value::Array(parts) => {
                for p in parts {
                    match p["type"].as_str().unwrap_or_default() {
                        "text" => {
                            typed(p["text"].as_str().unwrap_or_default()).into_iter().for_each(&mut add)
                        }
                        "image" => add(json!({"kind": "you", "text": "[image]"})),
                        "tool_result" => add(json!({
                            "kind": "result", "id": p["tool_use_id"], "failed": p["is_error"] == true,
                            "text": cut(result_text(&p["content"]).trim(), DETAIL),
                        })),
                        _ => {}
                    }
                }
            }
            _ => {}
        },
        "assistant" => {
            for p in content.as_array().into_iter().flatten() {
                match p["type"].as_str().unwrap_or_default() {
                    "text" => {
                        let text = p["text"].as_str().unwrap_or_default().trim();
                        let kind = if entry["isApiErrorMessage"] == true { "error" } else { "claude" };
                        if !text.is_empty() {
                            add(json!({"kind": kind, "text": cut(text, TEXT)}));
                        }
                    }
                    "tool_use" => add(json!({
                        "kind": "tool", "id": p["id"], "name": p["name"], "input": trimmed(&p["input"]),
                    })),
                    _ => {}
                }
            }
            let usage = &entry["message"]["usage"];
            let read: u64 = ["input_tokens", "cache_read_input_tokens", "cache_creation_input_tokens"]
                .iter()
                .filter_map(|k| usage[k].as_u64())
                .sum();
            if read > 0 {
                part.tokens = Some(read);
            }
        }
        // Typed while Claude was working.
        "attachment" if entry["attachment"]["type"] == "queued_command" => {
            if let Some(text) = entry["attachment"]["prompt"].as_str() {
                typed(text).into_iter().for_each(add);
            }
        }
        // Handed over by our hook while Claude was working.
        "attachment" if entry["attachment"]["type"] == "hook_additional_context" => {
            let texts = entry["attachment"]["content"].as_array().into_iter().flatten();
            for text in texts.filter_map(|t| Some(t.as_str()?.split_once(WROTE)?.1)) {
                typed(text).into_iter().for_each(&mut add);
            }
        }
        _ => {}
    }
}

/// Whole lines between two places in the file.
fn lines(file: &mut File, from: u64, to: u64) -> io::Result<(u64, Vec<u8>)> {
    // One byte earlier shows whether `from` is the start of a line.
    let begin = from.saturating_sub(1);
    let mut bytes = Vec::new();
    file.seek(SeekFrom::Start(begin))?;
    file.take(to - begin).read_to_end(&mut bytes)?;
    if from > 0 {
        let skip = bytes.iter().position(|b| *b == b'\n').map_or(bytes.len(), |i| i + 1);
        bytes.drain(..skip);
        return Ok((begin + skip as u64, bytes));
    }
    Ok((0, bytes))
}

pub fn read(path: &Path, want: Want) -> io::Result<Part> {
    let mut file = File::open(path)?;
    let size = file.metadata()?.len();
    let (mut from, end, fresh) = match want {
        Want::Since(n) if n <= size && size - n <= NEWS => (n, size, false),
        Want::Before(n) if n <= size => (n.saturating_sub(PART), n, false),
        _ => (size.saturating_sub(PART), size, true),
    };
    let since = matches!(want, Want::Since(_)) && !fresh;
    loop {
        let (start, mut bytes) = lines(&mut file, from, end)?;
        // The last line may still be written.
        let whole = bytes.iter().rposition(|b| *b == b'\n').map_or(0, |i| i + 1);
        bytes.truncate(whole);
        let mut part = Part { from: start, to: start + whole as u64, fresh, ..Default::default() };
        let mut pos = start;
        for line in bytes.split(|b| *b == b'\n') {
            let known = part.items.len();
            if let Ok(entry) = serde_json::from_slice::<Value>(line) {
                read_entry(&entry, &mut part);
            }
            // The page forgets what is far up, and asks for it again with this.
            part.items[known..].iter_mut().for_each(|item| item["pos"] = pos.into());
            pos += line.len() as u64 + 1;
        }
        let enough = part.items.len() >= ENOUGH || end - from >= MOST && !part.items.is_empty();
        if since || from == 0 || enough {
            return Ok(part);
        }
        from = from.saturating_sub((end - from) * 2);
    }
}

/// What was said or done last, and what the last answer was made with.
pub fn last(path: &Path) -> (Option<Value>, Option<Used>) {
    let (item, used) = end(path, GLANCE);
    // Pictures and long output can be all that is there.
    let used = used.or_else(|| end(path, 32 * GLANCE).1);
    (item, used)
}

fn end(path: &Path, much: u64) -> (Option<Value>, Option<Used>) {
    let Ok(bytes) = File::open(path).and_then(|mut file| {
        let size = file.metadata()?.len();
        Ok(lines(&mut file, size.saturating_sub(much), size)?.1)
    }) else {
        return (None, None);
    };
    let mut part = Part::default();
    let mut used = None;
    for line in bytes.split(|b| *b == b'\n') {
        if let Ok(entry) = serde_json::from_slice::<Value>(line) {
            read_entry(&entry, &mut part);
            let text = |v: &Value| v.as_str().filter(|t| !t.starts_with('<')).map(str::to_string);
            let model = text(&entry["message"]["model"]).filter(|_| entry["isSidechain"] != true);
            if model.is_some() && entry["type"] == "assistant" {
                used = Some(Used { model, effort: text(&entry["effort"]) });
            }
        }
    }
    let shown = |i: &Value| matches!(i["kind"].as_str(), Some("you" | "claude" | "tool"));
    (part.items.into_iter().rfind(shown), used)
}

/// The last thing that was said, by either side.
pub fn last_turn(path: &Path) -> Option<Value> {
    let mut file = File::open(path).ok()?;
    let size = file.metadata().ok()?.len();
    [GLANCE, 32 * GLANCE].iter().find_map(|much| {
        let bytes = lines(&mut file, size.saturating_sub(*much), size).ok()?.1;
        let entries = bytes.rsplit(|b| *b == b'\n').filter_map(|l| serde_json::from_slice::<Value>(l).ok());
        entries
            .filter(|e| e["isSidechain"] != true && e["isMeta"] != true)
            .find(|e| e["type"] == "assistant" || e["type"] == "user")
    })
}

/// Where the session worked last: the folders of files that it changed, and those it was in.
pub fn places(path: &Path) -> Vec<PathBuf> {
    let Ok(bytes) = File::open(path).and_then(|mut file| {
        let size = file.metadata()?.len();
        Ok(lines(&mut file, size.saturating_sub(MOST), size)?.1)
    }) else {
        return Vec::new();
    };
    let mut out: Vec<PathBuf> = Vec::new();
    for line in bytes.rsplit(|b| *b == b'\n') {
        let Ok(entry) = serde_json::from_slice::<Value>(line) else {
            continue;
        };
        let tools = entry["message"]["content"].as_array().into_iter().flatten();
        let changed = tools
            .filter(|t| matches!(t["name"].as_str(), Some("Edit" | "Write" | "NotebookEdit")))
            .filter_map(|t| t["input"]["file_path"].as_str().or(t["input"]["notebook_path"].as_str()))
            .filter_map(|f| Path::new(f).parent());
        for place in changed.chain(entry["cwd"].as_str().map(Path::new)) {
            if !out.iter().any(|p| p == place) {
                out.push(place.into());
            }
        }
    }
    out
}

/// The file of a conversation. `tab` is what the page knows a session by: a tab, or a conversation without one.
pub fn file_of(tab: &str) -> Option<PathBuf> {
    let session = if flags::is_uuid(tab) {
        tab.to_string()
    } else {
        let known = tab.len() == 8 && tab.bytes().all(|b| b.is_ascii_hexdigit());
        let r: Record = known.then(|| record::load(tab)).flatten()?;
        return claude::file_of(&r);
    };
    let is_it = |p: &PathBuf| p.file_stem().is_some_and(|s| s == session.as_str());
    closed::files().into_iter().map(|(path, _)| path).find(is_it)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pasted_text_is_shown_without_its_tag() {
        let text = "Look:\n<pasted_content id=\"075f\">\nline <b>\n</pasted_content id=\"075f\">\nplease";
        assert_eq!(typed(text).unwrap()["text"], "Look:\n\nline <b>\n\nplease");
        assert!(typed("<system-reminder>x</system-reminder>").is_none());
    }

    #[test]
    fn what_was_forgotten_can_be_read_again() {
        let path = std::env::temp_dir().join(format!("sherd-again-{}.jsonl", std::process::id()));
        let say = |n: usize| json!({"type": "user", "message": {"content": format!("message {n} ü")}});
        let text: String = (0..100).map(|n| format!("{}\n", say(n))).collect();
        std::fs::write(&path, text).unwrap();
        let all = read(&path, Want::End).unwrap().items;
        let part = read(&path, Want::Before(all[80]["pos"].as_u64().unwrap())).unwrap();
        let _ = std::fs::remove_file(&path);
        assert_eq!(all.len(), 100);
        assert_eq!(all[0]["pos"], 0);
        assert_eq!(part.items, all[..80]);
    }

    #[test]
    fn knows_where_a_session_worked_last() {
        let path = std::env::temp_dir().join(format!("sherd-places-{}.jsonl", std::process::id()));
        let edit = |file: &str| json!({"cwd": "/all", "message": {"content": [{"type": "tool_use", "name": "Edit", "input": {"file_path": file}}]}});
        let text =
            [edit("/all/one/a.rs"), json!({"cwd": "/all"}), edit("/all/two/src/b.rs")].map(|e| e.to_string());
        std::fs::write(&path, text.join("\n")).unwrap();
        let found = places(&path);
        let _ = std::fs::remove_file(&path);
        assert_eq!(found, ["/all/two/src", "/all", "/all/one"].map(PathBuf::from));
    }
    use std::{env, fs, process};

    #[test]
    fn reads_a_conversation_in_parts() {
        let path = env::temp_dir().join(format!("sherd-chat-{}.jsonl", process::id()));
        let entry = |v: Value| v.to_string() + "\n";
        let first = entry(json!({"type": "user", "message": {"content": "Fix <b>it</b>"}}));
        let mut all = first.clone();
        all += &entry(
            json!({"type": "assistant", "message": {"usage": {"input_tokens": 5, "cache_read_input_tokens": 95},
            "content": [{"type": "thinking", "thinking": "hm"}, {"type": "text", "text": "Sure."},
                        {"type": "tool_use", "id": "t1", "name": "Bash", "input": {"command": "x".repeat(9000)}}]}}),
        );
        all += &entry(
            json!({"type": "user", "message": {"content": [{"type": "tool_result", "tool_use_id": "t1", "is_error": true, "content": [{"type": "text", "text": "no"}]}]}}),
        );
        all += &entry(json!({"type": "user", "isMeta": true, "message": {"content": "hidden"}}));
        all += &entry(
            json!({"type": "user", "message": {"content": "<command-name>/compact</command-name><command-args></command-args>"}}),
        );
        all += &entry(
            json!({"type": "user", "message": {"content": "<local-command-stdout>x</local-command-stdout>"}}),
        );
        fs::write(&path, format!("{all}{{\"type\": \"us")).unwrap();
        let part = read(&path, Want::End).unwrap();
        let kinds: Vec<&str> = part.items.iter().map(|i| i["kind"].as_str().unwrap()).collect();
        assert_eq!(kinds, ["you", "claude", "tool", "result", "you"]);
        assert_eq!(part.items[4]["text"], "/compact");
        assert_eq!((part.items[3]["failed"].as_bool(), part.tokens), (Some(true), Some(100)));
        assert!(part.items[2]["input"]["command"].as_str().unwrap().len() < 5000);
        assert_eq!(last(&path).0.unwrap()["text"], "/compact");
        assert_eq!((part.from, part.to), (0, all.len() as u64), "the half line waits");

        let told = json!([format!("A warning.\n\n{WROTE}Use <b>tabs</b>")]);
        let told = entry(
            json!({"type": "attachment", "attachment": {"type": "hook_additional_context", "content": told}}),
        );
        fs::write(&path, format!("{first}{told}")).unwrap();
        assert_eq!(read(&path, Want::End).unwrap().items[1]["text"], "Use <b>tabs</b>");

        fs::write(&path, format!("{all}{first}")).unwrap();
        let news = read(&path, Want::Since(part.to)).unwrap();
        assert_eq!((news.items.len(), news.fresh), (1, false));
        let old = read(&path, Want::Before(first.len() as u64)).unwrap();
        assert_eq!((old.items.len(), old.from), (1, 0));
        assert!(read(&path, Want::Since(1 << 40)).unwrap().fresh, "the file was replaced");

        let picture = entry(json!({"type": "user", "isMeta": true, "x": "y".repeat(PART as usize * 2)}));
        fs::write(&path, format!("{first}{picture}")).unwrap();
        assert_eq!(read(&path, Want::End).unwrap().items.len(), 1, "looks past a long line");
        let _ = fs::remove_file(path);
    }
}
