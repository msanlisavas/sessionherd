//! `sherd ui`: the same as the screen, as a page in the browser. A small server runs for as long as the page
//! is open. Whoever can talk to it can give orders to sessions, so it only listens on this computer, only
//! answers the page it opened itself, and never tells what a saved key is.
use crate::{
    accounts, asks, bulk,
    chat::{self, Want},
    claude, deputy, diff, files, find, groups, install,
    jobs::Job,
    keep, keys, limits, notes, paths, providers,
    record::{self, Record, Status},
    repos, statusline, sys, tasks, terminal, typed,
    ui::{App, Kind, Row},
    update, usage, view,
    wrapper::Command,
};
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    env, fs,
    io::{self, BufRead, BufReader, IsTerminal, Read, Write},
    net::{Ipv4Addr, TcpListener, TcpStream},
    process::{self, Stdio},
    sync::{Condvar, Mutex, MutexGuard, PoisonError},
    thread::{self, sleep},
    time::{Duration, Instant},
};

const HTML: &str = include_str!("web/index.html");
const CSS: &str = include_str!("web/app.css");
const SCRIPT: &str = include_str!("web/app.js");
const TICK: &str = include_str!("web/tick.js");
const PREACT: &str = include_str!("web/preact.js");

/// Nothing from elsewhere, no text that turns into a script, and no other page around this one.
const POLICY: &str = "default-src 'none'; script-src 'self'; style-src 'self'; connect-src 'self'; img-src data: blob:; base-uri 'none'; form-action 'none'; frame-ancestors 'none'";
const HEAD_LIMIT: u64 = 16 * 1024;
const BODY_LIMIT: usize = 256 * 1024;
/// More connections than one person's pages need are closed at once.
const MOST: usize = 40;

#[derive(Default)]
struct Shared {
    /// Counts up whenever `text` changes.
    version: u64,
    text: String,
    /// Pages that are open now.
    pages: usize,
    connections: usize,
    /// Another version has taken over.
    over: bool,
    /// When the last page was closed, or the start.
    alone: Option<Instant>,
    /// Works once: it is in the address the browser is started with, where others may see it.
    code: Option<String>,
    /// Until when, on a page for other computers, which does not end by itself.
    code_ends: Option<Instant>,
}

pub struct Server {
    port: u16,
    /// The name of this computer, if the page is for others in the network.
    host: Option<String>,
    /// Every request but the first has to have it.
    token: String,
    shared: Mutex<Shared>,
    changed: Condvar,
    /// One change at a time.
    working: Mutex<()>,
}

fn secret() -> io::Result<String> {
    Ok(sys::random()?.iter().map(|b| format!("{b:02x}")).collect())
}

/// Takes the same time wherever the difference is.
fn equal(a: &str, b: &str) -> bool {
    a.len() == b.len() && a.bytes().zip(b.bytes()).fold(0, |all, (x, y)| all | (x ^ y)) == 0
}

struct Request {
    method: String,
    path: String,
    host: String,
    origin: Option<String>,
    token: String,
    body: Vec<u8>,
}

/// Only whoever has the token may send a whole file.
fn read_request(stream: &TcpStream, token: &str) -> Option<Request> {
    let mut reader = BufReader::new(stream.take(HEAD_LIMIT));
    let mut line = String::new();
    reader.read_line(&mut line).ok()?;
    let mut words = line.split_whitespace();
    let (method, path) = (words.next()?.to_string(), words.next()?.to_string());
    let mut r =
        Request { method, path, host: String::new(), origin: None, token: String::new(), body: Vec::new() };
    let mut length = 0;
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line).ok()? == 0 {
            return None;
        }
        let line = line.trim_end();
        if line.is_empty() {
            break;
        }
        let (name, value) = line.split_once(':')?;
        let value = value.trim();
        match name.to_ascii_lowercase().as_str() {
            "host" => r.host = value.into(),
            "origin" => r.origin = Some(value.into()),
            "x-sherd" => r.token = value.into(),
            "content-length" => length = value.parse().ok()?,
            _ => {}
        }
    }
    let file = r.method == "POST" && r.path.starts_with("/file?") && equal(&r.token, token);
    if length > if file { files::LIMIT } else { BODY_LIMIT } {
        return None;
    }
    r.body = vec![0; length];
    reader.get_mut().set_limit(length as u64);
    reader.read_exact(&mut r.body).ok()?;
    Some(r)
}

fn head(status: &str, kind: &str, length: Option<usize>) -> String {
    let length = length.map_or(String::new(), |n| format!("Content-Length: {n}\r\n"));
    format!(
        "HTTP/1.1 {status}\r\nContent-Type: {kind}; charset=utf-8\r\n{length}Connection: close\r\nCache-Control: no-store\r\nX-Content-Type-Options: nosniff\r\nReferrer-Policy: no-referrer\r\nCross-Origin-Resource-Policy: same-origin\r\nCross-Origin-Opener-Policy: same-origin\r\nContent-Security-Policy: {POLICY}\r\n\r\n"
    )
}

fn reply(mut stream: &TcpStream, status: &str, kind: &str, body: &str) -> io::Result<()> {
    stream.write_all((head(status, kind, Some(body.len())) + body).as_bytes())?;
    stream.flush()
}

fn reply_json(stream: &TcpStream, status: &str, value: Value) -> io::Result<()> {
    reply(stream, status, "application/json", &value.to_string())
}

impl Server {
    fn shared(&self) -> MutexGuard<'_, Shared> {
        self.shared.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn is_ours(&self, r: &Request) -> bool {
        // Another name for this computer is a trick of a website to get in here.
        if self.host.is_some() {
            // It came through a tunnel, whose other end has a port of its own.
            let local = r.host.strip_prefix("127.0.0.1:").or(r.host.strip_prefix("localhost:"));
            return local.is_some_and(|port| port.parse::<u16>().is_ok())
                && r.origin.as_ref().is_none_or(|o| *o == format!("http://{}", r.host));
        }
        let known = [format!("127.0.0.1:{}", self.port), format!("localhost:{}", self.port)];
        known.contains(&r.host) && r.origin.as_ref().is_none_or(|o| *o == format!("http://{}", r.host))
    }

    fn serve(&self, stream: &TcpStream) -> io::Result<()> {
        stream.set_read_timeout(Some(Duration::from_secs(10)))?;
        stream.set_write_timeout(Some(Duration::from_secs(10)))?;
        let Some(r) = read_request(stream, &self.token) else {
            return reply(stream, "400 Bad Request", "text/plain", "");
        };
        if !self.is_ours(&r) {
            return reply(stream, "403 Forbidden", "text/plain", "");
        }
        let (path, query) = r.path.split_once('?').unwrap_or((&r.path, ""));
        match (r.method.as_str(), path) {
            ("GET", "/") => return reply(stream, "200 OK", "text/html", HTML),
            ("GET", "/app.css") => return reply(stream, "200 OK", "text/css", CSS),
            ("GET", "/app.js") => return reply(stream, "200 OK", "text/javascript", SCRIPT),
            ("GET", "/tick.js") => return reply(stream, "200 OK", "text/javascript", TICK),
            ("GET", "/preact.js") => return reply(stream, "200 OK", "text/javascript", PREACT),
            ("POST", "/enter") => {
                let given = String::from_utf8_lossy(&r.body).into_owned();
                let mut shared = self.shared();
                let late = shared.code_ends.is_some_and(|end| Instant::now() > end);
                if !late && shared.code.as_ref().is_some_and(|c| equal(c, &given)) {
                    shared.code = None;
                    shared.alone = Some(Instant::now());
                    drop(shared);
                    return reply_json(stream, "200 OK", json!({"token": self.token}));
                }
                drop(shared);
                return reply(stream, "403 Forbidden", "text/plain", "");
            }
            _ => {}
        }
        if !equal(&r.token, &self.token) {
            return reply(stream, "403 Forbidden", "text/plain", "");
        }
        match (r.method.as_str(), path) {
            ("GET", "/events") => self.events(stream),
            ("GET", "/data") => match data(query) {
                Some(value) => reply_json(stream, "200 OK", value),
                None => reply(stream, "404 Not Found", "text/plain", ""),
            },
            ("POST", "/used") => {
                tasks::page_used();
                reply_json(stream, "200 OK", json!({}))
            }
            ("POST", "/find-file") => {
                let known = serde_json::from_slice(&r.body).ok();
                reply_json(stream, "200 OK", json!({"path": known.and_then(|k| files::find(&k))}))
            }
            ("POST", "/file") => {
                let (name, id) = query.split_once("&id=").unwrap_or((query, ""));
                let name = name.strip_prefix("name=").map(unescape).unwrap_or_default();
                let value = match files::add(&name, id, &r.body) {
                    Ok(path) => json!({"path": path}),
                    Err(e) => json!({"error": format!("{name} cannot be kept: {e}")}),
                };
                reply_json(stream, "200 OK", value)
            }
            ("POST", "/do") => {
                let mut updated = false;
                let result = match serde_json::from_slice::<Job>(&r.body) {
                    Ok(Job::Update) if self.host.is_some() => {
                        Err("update sherd on the computer itself, with sherd update".into())
                    }
                    Ok(Job::Update) => {
                        let _one = self.working.lock().unwrap_or_else(PoisonError::into_inner);
                        let result = Job::Update.run();
                        updated = result.is_ok();
                        result
                    }
                    Ok(job) => {
                        let _one = self.working.lock().unwrap_or_else(PoisonError::into_inner);
                        job.run()
                    }
                    Err(_) => Err("the page and sherd do not fit together. Reload the page".into()),
                };
                let value = match result {
                    Ok(note) => json!({"note": note}),
                    Err(error) => json!({"error": error}),
                };
                let result = reply_json(stream, "200 OK", value);
                if updated {
                    // The new version opens a page of its own.
                    let _ = sys::spawn_apart(
                        process::Command::new(install::installed())
                            .arg("ui")
                            .stdin(Stdio::null())
                            .stdout(Stdio::null())
                            .stderr(Stdio::null()),
                    );
                    self.shared().over = true;
                }
                result
            }
            _ => reply(stream, "404 Not Found", "text/plain", ""),
        }
    }

    /// One line whenever something changed. An empty one now and then finds out whether the page is still there.
    fn events(&self, mut stream: &TcpStream) -> io::Result<()> {
        stream.write_all(head("200 OK", "application/x-ndjson", None).as_bytes())?;
        self.shared().pages += 1;
        self.changed.notify_all();
        let mut seen = 0;
        let result = loop {
            let shared = self.shared();
            let (shared, _) = self
                .changed
                .wait_timeout_while(shared, Duration::from_secs(4), |s| s.version == seen)
                .unwrap_or_else(PoisonError::into_inner);
            let line = if shared.version == seen { "\n".into() } else { shared.text.clone() + "\n" };
            seen = shared.version;
            drop(shared);
            if let Err(e) = stream.write_all(line.as_bytes()) {
                break Err(e);
            }
        };
        let mut shared = self.shared();
        shared.pages -= 1;
        shared.alone = Some(Instant::now());
        result
    }

    /// Looks what the sessions do, as long as somebody looks at the page.
    fn watch(&self) {
        let mut app = App::for_page();
        let mut glances = Glances::new();
        let mut tried = HashMap::new();
        loop {
            let shared = self.shared();
            drop(self.changed.wait_while(shared, |s| s.pages == 0).unwrap_or_else(PoisonError::into_inner));
            app.load();
            type_for_older(&mut tried);
            let mut now = state(&app, &mut glances);
            now["host"] = json!(self.host);
            let text = now.to_string();
            let mut shared = self.shared();
            if shared.text != text {
                shared.text = text;
                shared.version += 1;
                self.changed.notify_all();
            }
            drop(shared);
            sleep(Duration::from_millis(1000));
        }
    }

    pub fn port(&self) -> u16 {
        self.port
    }

    /// Another code that opens the page once.
    pub fn new_code(&self) -> io::Result<String> {
        let code = secret()?;
        let mut shared = self.shared();
        shared.code = Some(code.clone());
        shared.code_ends = Some(Instant::now() + Duration::from_secs(300));
        Ok(code)
    }

    /// Nobody has had the page open for a while. A reload takes a moment, and so does a browser that starts.
    fn done(&self) -> bool {
        let shared = self.shared();
        let patience = paths::secs("SESSIONHERD_UI_SECS", 12);
        let patience = if shared.code.is_some() { patience * 25 } else { patience };
        shared.over
            || shared.pages == 0 && shared.alone.is_some_and(|t| t.elapsed() > Duration::from_secs(patience))
    }
}

/// The sherd in a tab may be too old to type a message next to a background command. This one can do it.
fn type_for_older(tried: &mut HashMap<String, Instant>) {
    let waits = |r: &Record| {
        r.wrapper_version != update::HERE
            && Command::pending(&r.tab).is_some_and(|c| {
                let status = claude::status_now(r);
                status == Status::Background && typed::fits(r, &c, status)
            })
    };
    for r in record::running().iter().filter(|r| waits(r)) {
        if tried.get(&r.tab).is_some_and(|t| t.elapsed() < Duration::from_secs(10)) {
            continue;
        }
        tried.insert(r.tab.clone(), Instant::now());
        if let Ok(exe) = env::current_exe() {
            let _ = sys::spawn_apart(std::process::Command::new(exe).args(["type", &r.tab]));
        }
    }
}

/// What each tab did last, and how long its conversation was then.
type Glances = HashMap<String, Glance>;

#[derive(Default)]
struct Glance {
    size: u64,
    last: Option<Value>,
    used: Option<statusline::Used>,
}

/// Hooks and the command line have different names for the first one.
fn mode_of(r: &Record) -> &str {
    let bypass = r.args.iter().any(|a| a == "--dangerously-skip-permissions");
    match r.permission_mode.as_deref() {
        Some("default") => "manual",
        Some(mode) => mode,
        None if bypass => "bypassPermissions",
        None => "",
    }
}

/// `chat=<tab>`, and `&since=` or `&before=` with a place in its file.
fn conversation(what: &str) -> Option<Value> {
    let mut parts = what.split('&');
    let tab = parts.next()?;
    let want = match parts.next().and_then(|p| p.split_once('=')) {
        None => Want::End,
        Some(("since", n)) => Want::Since(n.parse().ok()?),
        Some(("before", n)) => Want::Before(n.parse().ok()?),
        Some(_) => return None,
    };
    // A session that was just started has no file yet.
    let part = chat::file_of(tab).and_then(|path| chat::read(&path, want).ok()).unwrap_or_default();
    Some(json!(part))
}

/// The sessions as the page shows them, in the order of the screen.
fn state(app: &App, glances: &mut Glances) -> Value {
    let mut asks = asks::open();
    let teams = groups::all();
    let mut one = |r: &Record, group: &str, text: String| {
        let (own, others) = std::mem::take(&mut asks).into_iter().partition::<Vec<_>, _>(|a| a.tab == r.tab);
        asks = others;
        let asks: Vec<Value> = own
            .iter()
            .map(
                |a| json!({"id": a.id, "tool": a.tool, "input": chat::trimmed(&a.input), "always": a.always}),
            )
            .collect();
        let live = matches!(group, "needs" | "open");
        let file = live.then(|| claude::file_of(r)).flatten().unwrap_or_default();
        let size = fs::metadata(&file).map(|m| m.len()).unwrap_or_default();
        let known = glances.entry(r.tab.clone()).or_default();
        if known.size != size {
            let (last, used) = chat::last(&file);
            *known = Glance { size, last, used: used.or(known.used.take()) };
        }
        let told = statusline::used(&r.session_id).filter(|_| live).unwrap_or_default();
        let answered = known.used.clone().unwrap_or_default();
        // One that was just chosen is not in use yet. "opus" was chosen, and claude-opus-5-6 is in use.
        let model = match (&r.model, told.model.or(answered.model)) {
            (Some(chosen), Some(used)) if !used.contains(chosen.as_str()) => Some(chosen.clone()),
            (chosen, used) => used.or(chosen.clone()),
        };
        let effort = told.effort.or(r.effort.clone()).or(answered.effort);
        let queued = Command::pending(&r.tab).filter(|_| live);
        let doing = known.last.clone().filter(|_| r.status == Status::Working && live);
        json!({
            "tab": r.tab, "session": r.session_id, "group": group, "folder": r.folder(), "place": paths::with_tilde(&r.cwd),
            "title": r.title(), "name": r.name, "project": notes::project(&r.cwd), "account": accounts::name_of(r.config_dir.as_deref()), "provider": r.provider,
            "text": text, "status": r.status, "at": r.status_at,
            "model": model, "effort": effort, "mode": mode_of(r),
            "waiting": r.status == Status::Waiting, "asking": r.asking, "asks": asks,
            // Grows with the conversation.
            "size": live.then_some(size), "doing": doing,
            "resume": r.resume_command(), "halted": r.halted,
            // What the sherd in its tab cannot do: 1, lists and other accounts. 2, also modes and stopping.
            "old": if !live || r.runs_since(0, 4) { 0 } else if r.wrapper_version.is_empty() { 2 } else { 1 },
            "tasks": tasks::of(&r.tab), "team": teams.get(&r.session_id),
            "limit": r.limit.as_ref().filter(|_| live).map(|l| json!({"until": l.until, "handled": limits::handled(r)})),
            "unfinished": r.unfinished(), "queued": queued, "held": queued.as_ref().and_then(|c| typed::held(r, c, paths::now_ms())),
            "message": r.error.as_ref().or(r.question.as_ref()).unwrap_or(&r.last_message),
        })
    };
    let sessions: Vec<Value> = app
        .rows
        .iter()
        .filter_map(|row| match row {
            Row::Open(r) if bulk::needs_you(r) => Some(one(r, "needs", view::state(r))),
            Row::Open(r) => Some(one(r, "open", view::state(r))),
            Row::Cut(r) => Some(one(r, "cut", bulk::cut_label(r))),
            Row::Closed(r) => Some(one(r, "closed", String::new())),
            Row::Outside(l) => Some(json!({
                "tab": l.session_id, "session": l.session_id, "group": "outside", "title": l.name, "name": l.name,
                "folder": Record { cwd: l.cwd.clone(), ..Default::default() }.folder(),
                "place": paths::with_tilde(&l.cwd),
            })),
            Row::Setup | Row::New | Row::Reopen { .. } => None,
        })
        .collect();
    json!({
        "sessions": sessions, "away": app.away, "expiring": app.expiring, "setUp": !app.not_set_up,
        "models": Kind::Model.options(), "efforts": Kind::Effort.options(), "limits": statusline::limits(),
        "accounts": accounts::names(), "providers": providers::shown(), "atLimit": limits::shown(), "messages": groups::messages(), "notes": notes::all(), "voice": paths::config()["voice"],
        "version": update::HERE, "types": cfg!(windows), "update": update::available(),
    })
}

/// Text as it stands in an address.
fn unescape(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        let code = (bytes[i] == b'%').then(|| text.get(i + 1..i + 3)).flatten();
        match code.and_then(|c| u8::from_str_radix(c, 16).ok()) {
            Some(b) => {
                out.push(b);
                i += 3;
            }
            None => {
                out.push(bytes[i]);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// What the other parts of the page ask for when they are opened.
fn data(what: &str) -> Option<Value> {
    if let Some(what) = what.strip_prefix("chat=") {
        return conversation(what);
    }
    if let Some(what) = what.strip_prefix("find=") {
        return Some(json!(find::all(&unescape(what))));
    }
    if let Some(what) = what.strip_prefix("changes=") {
        let (tab, all) = what.strip_suffix("&all").map_or((what, false), |tab| (tab, true));
        return Some(json!(diff::of(tab, all)));
    }
    Some(match what {
        "usage" => json!(usage::overview(5)),
        "week" => json!(usage::overview(7 * 24)),
        "accounts" => {
            json!({"accounts": accounts::overview(), "overriding": accounts::undecided(), "keys": crate::vault::names()})
        }
        "providers" => providers::keys(),
        "keys" => {
            let of = |k: keys::Overview| {
                let places: Vec<Value> =
                    k.projects.iter().map(|p| json!({"id": p, "name": keys::place_name(p)})).collect();
                json!({"name": k.name, "places": places, "hidden": k.hidden, "ssh": k.ssh, "error": k.error})
            };
            json!({"keys": keys::overview().into_iter().map(of).collect::<Vec<_>>()})
        }
        "history" => {
            let days = [30, 90, 365, 3650];
            let options: Vec<Value> = days
                .iter()
                .map(|d| json!({"days": d, "name": keep::named(*d), "deletes": keep::would_delete(*d)}))
                .collect();
            let all: Vec<Value> = keep::overview()
                .into_iter()
                .map(|k| json!({"name": keep::named(k.days), "kept": k}))
                .collect();
            json!({"accounts": all, "options": options})
        }
        "away" => {
            let rules = fs::read_to_string(deputy::rules_file());
            json!({"rules": rules.unwrap_or_else(|_| include_str!("default-rules.md").into())})
        }
        "repos" => {
            let one = |r: repos::Repo| {
                json!({"name": r.name(), "place": r.place(), "path": r.path, "used": r.used,
                       "shown": paths::with_tilde(&r.path.to_string_lossy())})
            };
            json!(repos::all().into_iter().map(one).collect::<Vec<_>>())
        }
        _ => return None,
    })
}

pub fn open_browser(url: &str) -> bool {
    // Tests have nobody to look at it. Not in released programs.
    if cfg!(debug_assertions) && env::var_os("SESSIONHERD_NO_BROWSER").is_some() {
        return true;
    }
    let (program, args): (&str, &[&str]) = if cfg!(windows) {
        ("rundll32", &["url.dll,FileProtocolHandler"])
    } else if cfg!(target_os = "macos") {
        ("open", &[])
    } else {
        ("xdg-open", &[])
    };
    let mut command = process::Command::new(program);
    command.args(args).arg(url).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    command.spawn().is_ok()
}

/// The last line that the server in the background says.
const READY: &str = "ready";

/// Opens the page. The server goes on without this terminal and ends when the page was closed.
pub fn open() -> i32 {
    let show = io::stdout().is_terminal();
    let start = || {
        let mut command = process::Command::new(env::current_exe()?);
        command.args(["ui", "--background"]).args(show.then_some("--address"));
        command.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null());
        sys::spawn_apart(&mut command)
    };
    let mut server = match start() {
        Ok(server) => server,
        Err(e) => {
            eprintln!("sherd: {e}");
            return 1;
        }
    };
    for line in server.stdout.take().into_iter().flat_map(|out| BufReader::new(out).lines()).flatten() {
        if line == READY {
            return 0;
        }
        println!("{line}");
    }
    1
}

pub enum Start {
    /// In this terminal, and somebody else opens the page.
    Here,
    Background {
        address: bool,
    },
}

fn prepare(host: Option<String>, code: Option<String>) -> io::Result<(TcpListener, &'static Server)> {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
    let shared = Shared { code, alone: Some(Instant::now()), ..Default::default() };
    let server = Server {
        port: listener.local_addr()?.port(),
        host,
        token: secret()?,
        shared: Mutex::new(shared),
        changed: Condvar::new(),
        working: Mutex::new(()),
    };
    // It lives as long as the threads, which end with the program or stay without anyone to serve.
    Ok((listener, Box::leak(Box::new(server))))
}

fn work(listener: TcpListener, server: &'static Server) {
    crate::sshkey::sweep();
    thread::spawn(move || server.watch());
    thread::spawn(|| loop {
        update::check();
        sleep(Duration::from_secs(1800));
    });
    thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let mut shared = server.shared();
            if shared.connections >= MOST {
                continue;
            }
            shared.connections += 1;
            drop(shared);
            thread::spawn(move || {
                let _ = server.serve(&stream);
                server.shared().connections -= 1;
            });
        }
    });
}

/// The page for other computers. It too listens on this one only: `remote` lets the others through to it.
pub fn shared() -> io::Result<&'static Server> {
    let name = ["COMPUTERNAME", "HOSTNAME"].iter().find_map(|v| env::var(v).ok());
    let name = name.or_else(|| fs::read_to_string("/etc/hostname").ok()).unwrap_or_default();
    let name = Some(paths::short(&name, 40)).filter(|n| !n.is_empty()).unwrap_or("another computer".into());
    let (listener, server) = prepare(Some(name), None)?;
    work(listener, server);
    Ok(server)
}

/// Returns when the page was closed.
pub fn run(how: Start) -> i32 {
    let open = matches!(how, Start::Background { .. });
    // The page can do what only a person may do, such as deleting keys.
    let person = env::var_os("CLAUDECODE").is_none() || cfg!(debug_assertions);
    let address = !matches!(how, Start::Background { address: false });
    if address && !person {
        eprintln!("sherd: only a person can use --no-open, in a terminal of their own");
        return 2;
    }
    let start = || -> io::Result<_> {
        let code = secret()?;
        let (listener, server) = prepare(None, Some(code.clone()))?;
        Ok((listener, server, format!("http://127.0.0.1:{}/#{code}", server.port)))
    };
    let (listener, server, url) = match start() {
        Ok(all) => all,
        Err(e) => {
            // Also read by the one who started it in the background.
            println!("sherd: {e}");
            return 1;
        }
    };
    if open && !open_browser(&url) {
        println!("sherd: no browser could be started. Open the address below yourself.");
    } else if open {
        println!("sherd is open in your browser. You can close this terminal. sherd ends with the page.");
    }
    if address {
        println!("If no page opens, use this address. It works once:\n\n  {url}\n");
    }
    if terminal::detect() == terminal::Terminal::None {
        println!("Sessions cannot be opened from the page here: no terminal that sherd knows was found.");
    }
    if open {
        println!("{READY}");
        let _ = io::stdout().flush();
        sys::silence();
    }
    work(listener, server);
    while !server.done() {
        sleep(Duration::from_millis(500));
    }
    println!("The page was closed.");
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_its_own_page_gets_in() {
        let server = Server {
            port: 4000,
            host: None,
            token: "t".into(),
            shared: Default::default(),
            changed: Condvar::new(),
            working: Mutex::new(()),
        };
        let ours = |host: &str, origin: Option<&str>| {
            server.is_ours(&Request {
                method: "GET".into(),
                path: "/".into(),
                host: host.into(),
                origin: origin.map(Into::into),
                token: String::new(),
                body: Vec::new(),
            })
        };
        assert!(ours("127.0.0.1:4000", None) && ours("localhost:4000", Some("http://localhost:4000")));
        assert!(!ours("evil.example:4000", None), "a website that points its name here");
        assert!(!ours("127.0.0.1:4000", Some("https://evil.example")));
        assert!(!ours("127.0.0.1:4000", Some("null")));
        assert!(!ours("", None));
    }

    #[test]
    fn secrets_differ() {
        let (a, b) = (secret().unwrap(), secret().unwrap());
        assert!(a.len() == 64 && a != b);
        assert!(equal(&a, &a.clone()) && !equal(&a, &b) && !equal(&a, ""));
    }
}
