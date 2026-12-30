//! `sherd statusline`: two lines under Claude Code's prompt. The first is about this session, the
//! second about limits and all the other sessions.
use crate::{
    accounts, bulk, deputy,
    paths::{self, clean, now_ms, short},
    providers,
    record::{self, Status},
    wrapper::Command as Queued,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    env, fs,
    io::Read,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    thread::{self, sleep},
    time::{Duration, Instant},
};

/// The timer keeps the other sessions current while this one is idle.
pub const REFRESH_SECS: u64 = 10;
/// Without news from this session, its folder is only looked at this often.
const GIT_AGAIN_MS: u64 = 60_000;
/// The person looks at the prompt, not at a slow disk.
const GIT_PATIENCE: Duration = Duration::from_millis(1500);

const DIM: &str = "2";
const RED: &str = "31";
const GREEN: &str = "32";
const YELLOW: &str = "33";
const BLUE: &str = "34";
const CYAN: &str = "36";

/// A piece of a line. When there is no room, the pieces with the highest number go first.
struct Part {
    drop: u8,
    spans: Vec<(&'static str, String)>,
}

impl Part {
    fn new(drop: u8, color: &'static str, text: impl Into<String>) -> Part {
        Part { drop, spans: vec![(color, text.into())] }
    }

    fn and(mut self, color: &'static str, text: impl Into<String>) -> Part {
        self.spans.push((color, text.into()));
        self
    }

    fn width(&self) -> usize {
        self.spans.iter().map(|(_, t)| t.chars().count()).sum()
    }
}

fn fit(mut parts: Vec<Part>, width: usize, color: bool) -> String {
    const GAP: usize = 3;
    while parts.len() > 1 && parts.iter().map(Part::width).sum::<usize>() + GAP * (parts.len() - 1) > width {
        let last = (0..parts.len()).max_by_key(|&i| (parts[i].drop, i)).unwrap_or(0);
        parts.remove(last);
    }
    let paint = |(code, text): &(&str, String)| match color && !code.is_empty() {
        true => format!("\x1b[{code}m{text}\x1b[0m"),
        false => text.clone(),
    };
    let parts: Vec<String> = parts.iter().map(|p| p.spans.iter().map(paint).collect()).collect();
    parts.join(if color { " \x1b[2m·\x1b[0m " } else { " · " })
}

fn level(percent: f64) -> &'static str {
    match percent {
        p if p < 50.0 => GREEN,
        p if p < 80.0 => YELLOW,
        _ => RED,
    }
}

fn bar(percent: f64) -> (String, String) {
    const CELLS: usize = 10;
    let percent = percent.clamp(0.0, 100.0);
    // Something used is never shown as nothing.
    let full = ((percent / 100.0 * CELLS as f64).round() as usize).max((percent >= 1.0) as usize);
    ("█".repeat(full), "░".repeat(CELLS - full))
}

fn tokens(n: u64) -> String {
    match n {
        0..=999 => n.to_string(),
        1000..=999_499 => format!("{}k", (n + 500) / 1000),
        _ => format!("{:.1}M", n as f64 / 1e6),
    }
}

fn until(epoch_secs: u64, now: u64) -> String {
    let minutes = (epoch_secs * 1000).saturating_sub(now).div_ceil(60_000);
    match minutes {
        0..=59 => format!("{minutes}m"),
        60..=1439 => format!("{}h{:02}m", minutes / 60, minutes % 60),
        _ => format!("{}d{}h", minutes / 1440, minutes % 1440 / 60),
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
struct Git {
    branch: String,
    ahead: u32,
    behind: u32,
    files: u32,
    added: u32,
    removed: u32,
}

fn parse_git(status: &str, numbers: &str) -> Option<Git> {
    let mut g = Git::default();
    let mut commit = "";
    for line in status.lines() {
        if let Some(rest) = line.strip_prefix("# branch.oid ") {
            commit = rest.get(..7).unwrap_or(rest);
        } else if let Some(rest) = line.strip_prefix("# branch.head ") {
            g.branch = rest.to_string();
        } else if let Some(rest) = line.strip_prefix("# branch.ab ") {
            let mut n = rest.split(' ').filter_map(|x| x.get(1..)?.parse().ok());
            (g.ahead, g.behind) = (n.next().unwrap_or(0), n.next().unwrap_or(0));
        } else if !line.starts_with('#') {
            g.files += 1;
        }
    }
    if g.branch == "(detached)" {
        g.branch = commit.to_string();
    }
    for part in numbers.split(',') {
        let n = part.split_whitespace().next().and_then(|n| n.parse().ok()).unwrap_or(0);
        if part.contains("insertion") {
            g.added = n;
        } else if part.contains("deletion") {
            g.removed = n;
        }
    }
    (!g.branch.is_empty()).then_some(g)
}

fn git(cwd: &str, args: &[&str]) -> Option<String> {
    ask_git(cwd, args, GIT_PATIENCE)
}

/// Output of git, or nothing when it fails or takes too long.
pub fn ask_git(cwd: &str, args: &[&str], patience: Duration) -> Option<String> {
    let mut command = Command::new("git");
    // Never in the way of a git command that the session runs at the same time.
    command.arg("--no-optional-locks").args(args).current_dir(cwd);
    command.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null());
    #[cfg(windows)]
    std::os::windows::process::CommandExt::creation_flags(&mut command, 0x0800_0000);
    let mut child = command.spawn().ok()?;
    let mut out = child.stdout.take()?;
    let reader = thread::spawn(move || {
        let mut bytes = Vec::new();
        let _ = out.read_to_end(&mut bytes);
        String::from_utf8_lossy(&bytes).into_owned()
    });
    let start = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return reader.join().ok().filter(|_| status.success()),
            Ok(None) if start.elapsed() < patience => sleep(Duration::from_millis(3)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
}

#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
struct Cache {
    key: String,
    at: u64,
    git: Option<Git>,
}

/// The timer runs this again and again: ask git only after this session did something.
fn git_state(v: &Value, cwd: &str) -> Option<Git> {
    let id: String =
        text(v, "/session_id").chars().filter(|c| c.is_ascii_alphanumeric() || *c == '-').collect();
    let dir = paths::state().join("line");
    let file = dir.join(format!("{id}.json"));
    let key = format!("{cwd}|{}|{}", v["cost"]["total_api_duration_ms"], v["prompt_id"]);
    let old: Cache = paths::read_json(&file).unwrap_or_default();
    if old.key == key && now_ms().saturating_sub(old.at) < GIT_AGAIN_MS {
        return old.git;
    }
    let git = thread::scope(|s| {
        let numbers = s.spawn(|| git(cwd, &["diff", "--shortstat", "HEAD"]));
        let status = git(cwd, &["status", "--porcelain=v2", "--branch"]);
        let numbers = numbers.join().ok().flatten().unwrap_or_default();
        parse_git(&status?, &numbers)
    });
    if !id.is_empty() {
        let _ = paths::write_json(&file, &Cache { key, at: now_ms(), git: git.clone() });
        forget_old(&dir);
    }
    git
}

fn forget_old(dir: &Path) {
    for e in fs::read_dir(dir).into_iter().flatten().flatten() {
        let age = e.metadata().and_then(|m| m.modified()).ok().and_then(|t| t.elapsed().ok());
        if age.is_some_and(|a| a > Duration::from_secs(2 * 86_400)) {
            let _ = fs::remove_file(e.path());
        }
    }
}

/// The last two folders of a long path.
fn end_of_path(path: &str) -> String {
    if path.chars().count() <= 40 {
        return path.to_string();
    }
    match path.rmatch_indices(['/', '\\']).nth(1) {
        Some((at, _)) => format!("…{}", &path[at..]),
        None => path.to_string(),
    }
}

fn text(v: &Value, path: &str) -> String {
    clean(v.pointer(path).and_then(Value::as_str).unwrap_or_default())
}

fn number(v: &Value, path: &str) -> Option<f64> {
    v.pointer(path).and_then(Value::as_f64)
}

fn session_line(v: &Value, git: Option<&Git>, home: &str) -> Vec<Part> {
    let mut parts = Vec::new();
    let model = text(v, "/model/display_name");
    let mut first = Part::new(0, "1;36", if model.is_empty() { "Claude".into() } else { model });
    // The effort level is left out: Claude Code shows it on the right.
    if v["fast_mode"] == true {
        first = first.and(YELLOW, " fast");
    }
    parts.push(first);

    let used = number(v, "/context_window/used_percentage").unwrap_or(0.0);
    let (full, empty) = bar(used);
    let mut context =
        Part::new(1, level(used), full).and(DIM, empty).and(level(used), format!(" {used:.0}%"));
    let size = number(v, "/context_window/total_input_tokens").unwrap_or(0.0) as u64;
    if size > 0 {
        context = context.and(DIM, format!(" {}", tokens(size)));
    }
    parts.push(context);

    // Worth knowing before typing: the next message pays for the whole conversation again.
    let again = number(v, "/prompt_cache/recache_tokens_if_cold").unwrap_or(0.0) as u64;
    if v["prompt_cache"]["warm"] == false && v["prompt_cache"]["caching_observed"] == true && again >= 20_000
    {
        parts.push(Part::new(5, YELLOW, format!("cache cold, {} to re-read", tokens(again))));
    }

    if let Some(g) = git {
        let mut p = Part::new(2, if g.files > 0 { YELLOW } else { GREEN }, short(&g.branch, 32));
        if g.files > 0 {
            p = p.and(DIM, format!(" {} changed", g.files));
        }
        if g.added > 0 {
            p = p.and(GREEN, format!(" +{}", g.added));
        }
        if g.removed > 0 {
            p = p.and(RED, format!(" -{}", g.removed));
        }
        if g.ahead > 0 {
            p = p.and(CYAN, format!(" ↑{}", g.ahead));
        }
        if g.behind > 0 {
            p = p.and(CYAN, format!(" ↓{}", g.behind));
        }
        parts.push(p);
    }
    if let Some(n) = number(v, "/pr/number") {
        let (color, state) = match v["pr"]["review_state"].as_str() {
            Some("approved") => (GREEN, " approved"),
            Some("changes_requested") => (RED, " changes requested"),
            Some("draft") => (DIM, " draft"),
            _ => (BLUE, ""),
        };
        let mark = if v["pr"]["kind"] == "mr" { "!" } else { "#" };
        parts.push(Part::new(4, color, format!("{mark}{n}{state}")));
    }
    let cwd = text(v, "/workspace/current_dir");
    let place = paths::tilde_for(&cwd, home);
    if !place.is_empty() {
        parts.push(Part::new(6, DIM, end_of_path(&place)));
    }
    // Claude Code counts with the prices of Claude.
    let cost = number(v, "/cost/total_cost_usd").filter(|_| providers::inside().is_none());
    if let Some(cost) = cost.filter(|c| *c >= 0.005) {
        parts.push(Part::new(7, DIM, format!("${cost:.2}")));
    }
    parts
}

fn limit(v: &Value, name: &str, label: &str, drop: u8, now: u64) -> Option<Part> {
    let used = number(v, &format!("/rate_limits/{name}/used_percentage"))?;
    let reset = number(v, &format!("/rate_limits/{name}/resets_at"))? as u64;
    if reset * 1000 <= now {
        return None;
    }
    let part = Part::new(drop, DIM, format!("{label} ")).and(level(used), format!("{used:.0}%"));
    Some(part.and(DIM, format!(" resets in {}", until(reset, now))))
}

/// The state of all other sessions.
#[derive(Default)]
struct Herd {
    working: usize,
    waiting: Vec<String>,
    cut: usize,
    away: bool,
    /// Who answers or whose limits these are, if not the default account.
    account: Option<String>,
    /// A change for this session that waits until it is idle.
    queued: bool,
}

fn herd(own: &str) -> Herd {
    let managed = bulk::managed();
    let mut h = Herd {
        away: deputy::active(),
        account: match providers::inside() {
            Some(p) => Some(p.name.into()),
            None => accounts::current_name().map(|name| format!("account {name}")),
        },
        cut: record::cut().iter().filter(|r| r.unfinished()).count(),
        queued: managed.iter().any(|r| r.session_id == own && Queued::pending(&r.tab).is_some()),
        ..Default::default()
    };
    for l in bulk::unmanaged(&record::running()).iter().filter(|l| l.session_id != own) {
        match l.status() {
            Some(Status::Working) => h.working += 1,
            Some(Status::Waiting) => h.waiting.push(record::folder_of(&l.cwd)),
            _ => {}
        }
    }
    for r in managed.iter().filter(|r| r.session_id != own) {
        match (bulk::mark(r), r.status) {
            ('?', _) => h.waiting.push(r.folder()),
            (_, Status::Working) => h.working += 1,
            _ => {}
        }
    }
    h
}

fn herd_line(v: &Value, h: &Herd, now: u64) -> Vec<Part> {
    let mut parts = Vec::new();
    if !h.waiting.is_empty() {
        let mut names: Vec<String> = h.waiting.iter().take(3).map(|n| short(n, 20)).collect();
        if h.waiting.len() > 3 {
            names.push(format!("+{}", h.waiting.len() - 3));
        }
        parts.push(Part::new(0, "1;33", format!("needs you: {}", names.join(", "))));
    }
    if h.cut > 0 {
        parts.push(Part::new(1, RED, format!("{} interrupted, run sherd", h.cut)));
    }
    if h.queued {
        parts.push(Part::new(2, CYAN, "restart queued"));
    }
    if h.away {
        parts.push(Part::new(2, CYAN, "away mode"));
    }
    if let Some(name) = &h.account {
        parts.push(Part::new(3, CYAN, name.clone()));
    }
    parts.extend(limit(v, "five_hour", "5h", 3, now));
    parts.extend(limit(v, "seven_day", "7d", 5, now));
    parts.extend(limit(v, "spend_limit", "spend", 4, now));
    if h.working > 0 {
        parts.push(Part::new(6, DIM, format!("{} other working", h.working)));
    }
    parts
}

fn limits_dir() -> PathBuf {
    paths::state().join("limits")
}

/// Only the status line is told how much of the limits is used. The browser page shows it too.
/// The model and effort level that a session uses.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Used {
    pub model: Option<String>,
    pub effort: Option<String>,
}

const USED_AGAIN: Duration = Duration::from_secs(60);

fn used_file(session: &str) -> PathBuf {
    paths::state().join("used").join(format!("{session}.json"))
}

fn age(path: &Path) -> Option<Duration> {
    fs::metadata(path).ok()?.modified().ok()?.elapsed().ok()
}

fn keep_used(v: &Value) {
    let text = |p: &str| v.pointer(p).and_then(Value::as_str).map(str::to_string);
    let new = Used { model: text("/model/id"), effort: text("/effort/level") };
    let session = text("/session_id").filter(|s| crate::flags::is_uuid(s));
    let Some(session) = session.filter(|_| new.model.is_some()) else {
        return;
    };
    let path = used_file(&session);
    if age(&path).is_some_and(|a| a < USED_AGAIN) && paths::read_json(&path).as_ref() == Some(&new) {
        return;
    }
    if !path.exists() {
        for e in fs::read_dir(path.with_file_name("")).into_iter().flatten().flatten() {
            if age(&e.path()).is_some_and(|a| a > Duration::from_secs(30 * 86_400)) {
                let _ = fs::remove_file(e.path());
            }
        }
    }
    let _ = paths::write_json(&path, &new);
}

/// What an open session told its status line, unless it has stopped telling.
pub fn used(session: &str) -> Option<Used> {
    let path = used_file(session);
    age(&path).filter(|a| *a < 3 * USED_AGAIN)?;
    paths::read_json(&path)
}

fn keep_limits(v: &Value) {
    let limits = &v["rate_limits"];
    if !limits.is_object() {
        return;
    }
    let account = accounts::name_of(env::var("CLAUDE_CONFIG_DIR").ok().as_deref());
    let account = account.unwrap_or_else(|| "default".into());
    let path = limits_dir().join(format!("{account}.json"));
    let new = json!({"account": account, "limits": limits});
    let same = paths::read_json::<Value>(&path).is_some_and(|old| old["limits"] == new["limits"]);
    if !same {
        let _ = paths::write_json(&path, &new);
    }
}

/// For each account what it has used of its limits, as far as they have not begun again.
pub fn limits() -> Vec<Value> {
    let now = now_ms() / 1000;
    let mut all: Vec<Value> = fs::read_dir(limits_dir())
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| paths::read_json::<Value>(&e.path()))
        .collect();
    for one in &mut all {
        if let Some(limits) = one["limits"].as_object_mut() {
            limits.retain(|_, l| l["resets_at"].as_f64().is_some_and(|at| at as u64 > now));
        }
    }
    all.sort_by_key(|one| (one["account"] != "default", one["account"].to_string()));
    all
}

pub fn run() {
    let mut input = Vec::new();
    let _ = std::io::stdin().read_to_end(&mut input);
    let v: Value = serde_json::from_str(&paths::decode(&input)).unwrap_or_default();
    let columns = env::var("COLUMNS").ok().and_then(|c| c.parse::<usize>().ok()).unwrap_or(100);
    // Claude Code needs four columns itself.
    let width = columns.saturating_sub(4).max(20);
    keep_limits(&v);
    keep_used(&v);
    let color = env::var_os("NO_COLOR").is_none_or(|v| v.is_empty());
    let cwd = v.pointer("/workspace/current_dir").and_then(Value::as_str).unwrap_or(".");
    let (git, herd) = thread::scope(|s| {
        let git = s.spawn(|| git_state(&v, cwd));
        let herd = herd(v["session_id"].as_str().unwrap_or_default());
        (git.join().ok().flatten(), herd)
    });
    let home = paths::user_home();
    println!("{}", fit(session_line(&v, git.as_ref(), &home.to_string_lossy()), width, color));
    let second = herd_line(&v, &herd, now_ms());
    if !second.is_empty() {
        println!("{}", fit(second, width, color));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn data() -> Value {
        json!({
            "model": {"display_name": "Opus 5.6"},
            "workspace": {"current_dir": r"D:\repos\new"},
            "context_window": {"used_percentage": 42.4, "total_input_tokens": 84_321},
            "cost": {"total_cost_usd": 3.104}, "pr": {"number": 12, "review_state": "approved"},
            "prompt_cache": {"warm": false, "caching_observed": true, "recache_tokens_if_cold": 84_000},
            "rate_limits": {"five_hour": {"used_percentage": 63.0, "resets_at": 5400},
                            "seven_day": {"used_percentage": 41.0, "resets_at": 200_000}}
        })
    }

    #[test]
    fn everything_about_a_session_on_one_line() {
        let git =
            Git { branch: "main".into(), ahead: 2, files: 3, added: 12, removed: 4, ..Default::default() };
        assert_eq!(
            fit(session_line(&data(), Some(&git), r"C:\Users\me"), 200, false),
            r"Opus 5.6 · ████░░░░░░ 42% 84k · cache cold, 84k to re-read · main 3 changed +12 -4 ↑2 · #12 approved · D:\repos\new · $3.10"
        );
    }

    #[test]
    fn a_narrow_terminal_keeps_what_matters() {
        let line = |width| fit(session_line(&data(), None, r"D:\repos"), width, false);
        assert!(line(200).contains(r"~\new"));
        assert_eq!(line(40), "Opus 5.6 · ████░░░░░░ 42% 84k");
        assert_eq!(line(20), "Opus 5.6");
        let h = Herd { waiting: vec!["api".into(); 5], working: 2, ..Default::default() };
        assert_eq!(
            fit(herd_line(&data(), &h, 0), 200, false),
            "needs you: api, api, api, +2 · 5h 63% resets in 1h30m · 7d 41% resets in 2d7h · 2 other working"
        );
        assert_eq!(fit(herd_line(&data(), &h, 0), 30, false), "needs you: api, api, api, +2");
    }

    #[test]
    fn long_paths_keep_their_end() {
        assert_eq!(end_of_path("~/repos/website"), "~/repos/website");
        assert_eq!(end_of_path(&format!("~/{}/live/wörk", "x".repeat(40))), "…/live/wörk");
        assert_eq!(end_of_path(&"x".repeat(50)), "x".repeat(50));
    }

    #[test]
    fn missing_data_is_left_out() {
        assert_eq!(fit(session_line(&json!({}), None, ""), 100, false), "Claude · ░░░░░░░░░░ 0%");
        assert!(herd_line(&json!({}), &Herd::default(), 0).is_empty());
        assert!(limit(&data(), "five_hour", "5h", 0, 5_400_000).is_none(), "already reset");
    }

    #[test]
    fn reads_git() {
        let status = "# branch.oid 1234567890\n# branch.head main\n# branch.upstream o/main\n# branch.ab +2 -1\n1 .M x a\n? b\n";
        let g = parse_git(status, " 1 file changed, 10 insertions(+), 1 deletion(-)\n").unwrap();
        assert_eq!((g.ahead, g.behind, g.files, g.added, g.removed), (2, 1, 2, 10, 1));
        let detached = parse_git("# branch.oid 1234567890\n# branch.head (detached)\n", "").unwrap();
        assert_eq!(detached.branch, "1234567");
        assert!(parse_git("", "").is_none());
    }
}
