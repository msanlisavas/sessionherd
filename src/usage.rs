//! `sherd usage`: which sessions used the limit. Claude Code writes the tokens of every answer into its
//! conversations; `/usage` adds them up by skill and plugin, but not by session.
use crate::{accounts, closed, paths, providers, record};
use serde::{de::IgnoredAny, Deserialize, Serialize};
use std::{
    collections::HashMap,
    fs,
    io::{self, Read, Seek, SeekFrom},
    path::{Path, PathBuf},
    sync::Mutex,
    thread,
};

const HOUR: u64 = 3_600_000;
const SHOWN: usize = 10;
/// Tokens written to the cache in one step that mean the conversation was read again from the start.
const EXPIRED: u64 = 60_000;

#[derive(Deserialize)]
struct Line {
    #[serde(rename = "type")]
    kind: String,
    timestamp: Option<String>,
    /// Copied from another conversation, where it counts already.
    #[serde(rename = "forkedFrom")]
    copied: Option<IgnoredAny>,
    message: Option<Message>,
}

#[derive(Deserialize)]
struct Message {
    id: Option<String>,
    model: Option<String>,
    usage: Option<Usage>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct Usage {
    input_tokens: u64,
    output_tokens: u64,
    cache_read_input_tokens: u64,
    cache_creation_input_tokens: u64,
    cache_creation: Option<Creation>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct Creation {
    ephemeral_1h_input_tokens: u64,
}

/// What one answer cost, by what it was spent on, in dollars at list price times a million.
#[derive(Clone, Default, Debug, PartialEq)]
struct Cost {
    /// Reading the conversation so far, from the cache.
    reread: f64,
    /// Text that was not in the conversation before.
    new: f64,
    /// Most of a long conversation at once, because the cache had expired.
    again: f64,
    written: f64,
    context: u64,
    answers: u64,
}

impl Cost {
    fn total(&self) -> f64 {
        self.reread + self.new + self.again + self.written
    }

    fn add(&mut self, other: &Cost) {
        self.reread += other.reread;
        self.new += other.new;
        self.again += other.again;
        self.written += other.written;
        self.context += other.context;
        self.answers += other.answers;
    }
}

/// Only the relation between models matters here, so a price that changed a little does no harm.
fn cost(model: &str, u: &Usage) -> Cost {
    // Input, and what reading from the cache costs of that. Output costs five times the input,
    // writing to the cache 1.25 times, or twice to keep it for an hour.
    let (price, cached) = match model {
        m if m.contains("fable") => (8.0, 0.025),
        m if m.contains("sonnet") => (2.0, 0.05),
        m if m.contains("haiku") => (0.5, 0.1),
        _ => (4.0, 0.05),
    };
    let hour = u.cache_creation.as_ref().map_or(0, |c| c.ephemeral_1h_input_tokens);
    let short = u.cache_creation_input_tokens.saturating_sub(hour);
    let fresh = price * (u.input_tokens as f64 + 1.25 * short as f64 + 2.0 * hour as f64);
    // Nobody adds that much in one step.
    let expired = u.cache_creation_input_tokens > EXPIRED.max(u.cache_read_input_tokens);
    Cost {
        reread: price * cached * u.cache_read_input_tokens as f64,
        new: if expired { 0.0 } else { fresh },
        again: if expired { fresh } else { 0.0 },
        written: price * 5.0 * u.output_tokens as f64,
        context: u.input_tokens + u.cache_read_input_tokens + u.cache_creation_input_tokens,
        answers: 1,
    }
}

/// `2026-12-22T10:11:12.123Z` in milliseconds since 1970.
fn time(text: &str) -> Option<u64> {
    let number = |from: usize, to: usize| text.get(from..to)?.parse::<i64>().ok();
    let (year, month, day) = (number(0, 4)?, number(5, 7)?, number(8, 10)?);
    // Days since 1970, counting years from March so that a leap day comes last.
    let y = year - (month <= 2) as i64;
    let era = y.div_euclid(400);
    let of_year = (153 * (month + if month > 2 { -3 } else { 9 }) + 2) / 5 + day - 1;
    let of_era = y.rem_euclid(400) * 365 + y.rem_euclid(400) / 4 - y.rem_euclid(400) / 100 + of_year;
    let days = era * 146_097 + of_era - 719_468;
    let seconds = days * 86_400 + number(11, 13)? * 3600 + number(14, 16)? * 60 + number(17, 19)?;
    u64::try_from(seconds * 1000 + number(20, 23).unwrap_or(0)).ok()
}

struct Answer {
    id: String,
    at: u64,
    model: String,
    cost: Cost,
}

fn answers(bytes: &[u8], since: u64) -> Vec<Answer> {
    let wanted = |line: &&[u8]| line.windows(8).any(|w| w == b"\"usage\":");
    let mut out: Vec<Answer> = Vec::new();
    for line in bytes.split(|b| *b == b'\n').filter(wanted) {
        let Ok(line) = serde_json::from_slice::<Line>(line) else {
            continue;
        };
        let at = line.timestamp.as_deref().and_then(time).unwrap_or(0);
        let Some(Message { id: Some(id), model: Some(model), usage: Some(usage) }) = line.message else {
            continue;
        };
        if line.kind != "assistant" || line.copied.is_some() || at < since || model.starts_with('<') {
            continue;
        }
        let cost = cost(&model, &usage);
        // One answer is several lines, each with the tokens so far.
        match out.iter_mut().rev().take(50).find(|a| a.id == id) {
            Some(same) if same.cost.total() < cost.total() => same.cost = cost,
            Some(_) => {}
            None => out.push(Answer { id, at, model, cost }),
        }
    }
    out
}

/// The end of a file from `since` on. Conversations grow at the end and can be hundreds of megabytes.
fn recent(path: &Path, since: u64) -> io::Result<Vec<u8>> {
    let mut file = fs::File::open(path)?;
    let size = file.metadata()?.len();
    let mut length = 4 << 20;
    loop {
        let from = size.saturating_sub(length);
        file.seek(SeekFrom::Start(from))?;
        let mut bytes = Vec::new();
        file.by_ref().take(length).read_to_end(&mut bytes)?;
        // The first line is cut, so it does not count.
        let first = bytes
            .split(|b| *b == b'\n')
            .skip(1)
            .find_map(|l| serde_json::from_slice::<Line>(l).ok()?.timestamp.as_deref().and_then(time));
        if from == 0 || first.is_some_and(|at| at < since) {
            return Ok(bytes);
        }
        length *= 4;
    }
}

#[derive(Default)]
struct Session {
    cost: Cost,
    subagents: f64,
    models: HashMap<String, f64>,
}

/// Every conversation file that changed since then: the session it belongs to, and whether a subagent wrote it.
fn files(dir: &Path, since: u64) -> Vec<(PathBuf, PathBuf, bool)> {
    fn walk(dir: &Path, session: Option<&Path>, since: u64, out: &mut Vec<(PathBuf, PathBuf, bool)>) {
        for e in fs::read_dir(dir).into_iter().flatten().flatten() {
            let path = e.path();
            let Ok(about) = e.metadata() else {
                continue;
            };
            if about.is_dir() {
                walk(&path, Some(session.unwrap_or(&path)), since, out);
            } else if path.extension().is_some_and(|x| x == "jsonl")
                && about.modified().is_ok_and(|m| paths::ms(m) >= since)
            {
                let of = session.map_or(path.clone(), |s| s.with_extension("jsonl"));
                out.push((path, of, session.is_some()));
            }
        }
    }
    let mut out = Vec::new();
    for project in fs::read_dir(dir.join("projects")).into_iter().flatten().flatten() {
        walk(&project.path(), None, since, &mut out);
    }
    out
}

fn collect(dir: &Path, since: u64) -> HashMap<PathBuf, Session> {
    let todo = Mutex::new(files(dir, since));
    let found = Mutex::new(Vec::new());
    // Half the processors: the sessions need the others.
    let threads = thread::available_parallelism().map_or(1, |n| (n.get() / 2).clamp(1, 4));
    thread::scope(|scope| {
        for _ in 0..threads {
            scope.spawn(|| loop {
                let Some((path, session, sub)) = todo.lock().ok().and_then(|mut t| t.pop()) else {
                    return;
                };
                let list = recent(&path, since).map(|b| answers(&b, since)).unwrap_or_default();
                if let Ok(mut found) = found.lock() {
                    found.push((path, session, sub, list));
                }
            });
        }
    });
    let mut found = found.into_inner().unwrap_or_default();
    // Which copy of an answer counts must not depend on which thread was faster.
    found.sort_by(|a, b| a.0.cmp(&b.0));
    let mut seen = std::collections::HashSet::new();
    let mut out: HashMap<PathBuf, Session> = HashMap::new();
    for (_, session, sub, list) in found {
        // Each account has all of a conversation that went from one to the other, but paid only for its part.
        let moves = accounts::moves(&session.file_stem().unwrap_or_default().to_string_lossy());
        for a in list {
            if !accounts::Move::was_in(&moves, dir, a.at) {
                continue;
            }
            if !seen.insert(a.id) {
                continue;
            }
            let s = out.entry(session.clone()).or_default();
            s.cost.add(&a.cost);
            *s.models.entry(a.model).or_default() += a.cost.total();
            if sub {
                s.subagents += a.cost.total();
            }
        }
    }
    out
}

fn thousands(tokens: u64) -> String {
    match tokens {
        0..=999 => tokens.to_string(),
        1000..=999_999 => format!("{}k", tokens / 1000),
        _ => format!("{:.1}M", tokens as f64 / 1e6),
    }
}

/// What most of it went into, in words.
fn reason(s: &Session) -> String {
    let c = &s.cost;
    if s.subagents > c.total() / 2.0 {
        return format!("{:.0}% by its subagents", 100.0 * s.subagents / c.total());
    }
    let context = thousands(c.context / c.answers.max(1));
    let most = c.reread.max(c.new).max(c.again).max(c.written);
    if most == c.reread {
        format!("long conversation: {context} tokens at each step")
    } else if most == c.again {
        "read from the start again after breaks".into()
    } else if most == c.new {
        "reading files and command output".into()
    } else {
        "writing answers and code".into()
    }
}

fn model_name(s: &Session) -> String {
    let most = s.models.iter().max_by(|a, b| a.1.total_cmp(b.1)).map_or("", |(m, _)| m.as_str());
    paths::short(most.trim_start_matches("claude-"), 14)
}

/// What one account used, as shares of that: every account has a limit of its own.
#[derive(Serialize, Clone, Debug, Default)]
pub struct Shares {
    pub account: String,
    /// The largest first.
    pub sessions: Vec<Share>,
    /// Those without a name, such as claude -p in scripts.
    pub scripts: usize,
    pub scripts_share: f64,
    /// One of the first could do with a shorter conversation.
    pub long: bool,
}

#[derive(Serialize, Clone, Debug, Default)]
pub struct Share {
    /// The conversation.
    pub id: String,
    /// From 0 to 100.
    pub share: f64,
    pub folder: String,
    pub title: String,
    pub open: bool,
    pub model: String,
    pub why: String,
}

pub fn overview(hours: u64) -> Vec<Shares> {
    let since = paths::now_ms().saturating_sub(hours * HOUR);
    let open: Vec<String> = record::running().into_iter().map(|r| r.session_id).collect();
    let mut others: HashMap<&'static str, HashMap<PathBuf, Session>> = HashMap::new();
    let mut out = Vec::new();
    for dir in accounts::dirs() {
        let mut own = HashMap::new();
        for (path, session) in collect(&dir, since) {
            // What a provider answered took nothing from the limit of the account.
            let id = path.file_stem().unwrap_or_default().to_string_lossy().into_owned();
            match providers::name_of(providers::of_session(&id).as_deref()) {
                Some(name) => others.entry(name).or_default().insert(path, session),
                None => own.insert(path, session),
            };
        }
        out.extend(shares(&own, &open).map(|s| Shares { account: accounts::title_of(&dir), ..s }));
    }
    let mut others: Vec<_> = others.into_iter().collect();
    others.sort_by_key(|(name, _)| *name);
    for (name, sessions) in others {
        let account = format!("{name}, not part of a Claude limit");
        out.extend(shares(&sessions, &open).map(|s| Shares { account, ..s }));
    }
    out
}

/// Nothing if nothing was used.
fn shares(sessions: &HashMap<PathBuf, Session>, open: &[String]) -> Option<Shares> {
    let all: f64 = sessions.values().map(|s| s.cost.total()).sum();
    if all <= 0.0 {
        return None;
    }
    let mut out = Shares::default();
    let mut rows = Vec::new();
    for (path, s) in sessions {
        match closed::describe(path) {
            Some(r) => rows.push((s, r)),
            None => {
                out.scripts += 1;
                out.scripts_share += 100.0 * s.cost.total() / all;
            }
        }
    }
    rows.sort_by(|a, b| b.0.cost.total().total_cmp(&a.0.cost.total()));
    out.long = rows.iter().take(3).any(|(s, _)| {
        s.cost.again + s.cost.reread > s.cost.total() / 2.0
            && s.cost.context / s.cost.answers.max(1) > 150_000
    });
    out.sessions = rows
        .into_iter()
        .map(|(s, r)| Share {
            share: 100.0 * s.cost.total() / all,
            id: r.session_id.clone(),
            folder: r.folder(),
            title: r.title(),
            open: open.contains(&r.session_id),
            model: model_name(s),
            why: reason(s),
        })
        .collect();
    Some(out)
}

pub fn percent(share: f64) -> String {
    match share {
        p if p < 1.0 => " <1%".to_string(),
        p => format!("{p:>3.0}%"),
    }
}

pub const TO_USE_LESS: &str =
    "To use less: /compact in a long conversation before you take a break, and /clear when you begin something else.";
pub const ESTIMATE: &str = "Estimated from the conversations on this computer and list prices. Other devices and claude.ai count towards the same limit but are not in here. /usage in Claude Code shows the limit itself.";

pub fn run(hours: u64) -> i32 {
    let span = match hours {
        h if h % 24 == 0 => format!("{} days", h / 24),
        h => format!("{h} hours"),
    };
    let all = overview(hours);
    if all.is_empty() {
        println!("No Claude Code session used anything in the last {span}.");
        return 0;
    }
    println!("What used your limit in the last {span}:\n");
    for a in &all {
        if all.len() > 1 {
            println!("{}:", a.account);
        }
        for s in a.sessions.iter().take(SHOWN) {
            let state = if s.open { "open now, " } else { "" };
            println!("{}  {} · {}", percent(s.share), paths::short(&s.folder, 24), s.title);
            println!("      {state}{}, {}", s.model, s.why);
        }
        if a.sessions.len() > SHOWN {
            let rest = a.sessions[SHOWN..].iter().map(|s| s.share).sum();
            println!("{}  {} other sessions", percent(rest), a.sessions.len() - SHOWN);
        }
        if a.scripts > 0 {
            let share = percent(a.scripts_share);
            println!("{share}  {} without a name, such as claude -p in scripts", a.scripts);
        }
        println!();
    }
    if all.iter().any(|a| a.long) {
        println!("{TO_USE_LESS}\n");
    }
    println!("{ESTIMATE}");
    0
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn times_are_read() {
        assert_eq!(time("1970-01-01T00:00:00.000Z"), Some(0));
        assert_eq!(time("2024-02-29T12:30:15.250Z"), Some(1_709_209_815_250));
        assert_eq!(time("2026-12-22T00:00:00Z"), Some(1_797_897_600_000));
        assert_eq!(time("yesterday"), None);
    }

    fn line(id: &str, at: &str, output: u64, more: serde_json::Value) -> String {
        let mut l = json!({"type": "assistant", "timestamp": at, "message": {"id": id, "model": "claude-opus-5-6",
            "usage": {"input_tokens": 10, "output_tokens": output, "cache_read_input_tokens": 1000,
                      "cache_creation_input_tokens": 100, "cache_creation": {"ephemeral_1h_input_tokens": 100}}}});
        for (k, v) in more.as_object().unwrap() {
            l[k] = v.clone();
        }
        l.to_string() + "\n"
    }

    #[test]
    fn an_answer_counts_once() {
        let now = "2026-12-22T10:00:00.000Z";
        let text = line("a", now, 1, json!({}))
            + &line("a", now, 50, json!({}))
            + &line("b", now, 7, json!({"forkedFrom": {"sessionId": "x"}}))
            + &line("c", "2026-12-20T10:00:00.000Z", 7, json!({}))
            + "{\"usage\": broken\n";
        let got = answers(text.as_bytes(), time("2026-12-22T00:00:00Z").unwrap());
        assert_eq!(got.len(), 1);
        let c = &got[0].cost;
        assert_eq!((c.reread, c.new, c.written, c.context), (200.0, 840.0, 1000.0, 1110));
    }

    #[test]
    fn a_break_is_told_apart_from_new_text() {
        let usage = |read, write| Usage {
            cache_read_input_tokens: read,
            cache_creation_input_tokens: write,
            ..Default::default()
        };
        assert!(cost("claude-opus-5-6", &usage(20_000, 180_000)).again > 0.0);
        assert!(cost("claude-opus-5-6", &usage(180_000, 80_000)).again == 0.0);
        assert!(cost("claude-opus-5-6", &usage(0, 30_000)).again == 0.0, "the first message");
    }

    #[test]
    fn only_the_end_of_a_long_file_is_read() {
        let path = std::env::temp_dir().join(format!("sherd-usage-{}.jsonl", std::process::id()));
        let filler =
            json!({"type": "user", "timestamp": "2026-12-01T10:00:00.000Z", "x": "y".repeat(1 << 20)});
        let end = line("a", "2026-12-22T10:00:00.000Z", 1, json!({}));
        fs::write(&path, format!("{filler}\n").repeat(9) + &end).unwrap();
        let since = time("2026-12-22T00:00:00Z").unwrap();
        let part = recent(&path, since).unwrap();
        let whole = recent(&path, 0).unwrap();
        let _ = fs::remove_file(&path);
        assert!(part.len() == 4 << 20 && answers(&part, since).len() == 1);
        assert_eq!(whole.len(), 9 * (filler.to_string().len() + 1) + end.len());
    }
}
