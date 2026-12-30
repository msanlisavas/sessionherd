//! `sherd run` and `sherd resume`: claude as a child in the same terminal, relaunched there on request.
use crate::{
    accounts, bulk,
    claude::{self, Program},
    flags::{self, Session},
    hook::TAB_VAR,
    limits, notify, paths,
    paths::now_ms,
    providers,
    record::{self, Record, Status},
    sys, tasks, terminal, typed,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::hash_map::RandomState,
    env, fs,
    hash::{BuildHasher, Hasher},
    io::{IsTerminal, Write},
    process::{Child, ExitStatus},
    thread::sleep,
    time::{Duration, Instant},
};

const TICK: Duration = Duration::from_millis(300);
/// A command given to an idle session this recently was confirmed by the user just now.
const JUST_NOW_MS: u64 = 10_000;
/// No restart this close to a scheduled prompt.
const DUE_MS: u64 = 20_000;

/// What other commands ask a tab to do. The file stays until it is done.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Command {
    pub model: Option<String>,
    pub effort: Option<String>,
    pub mode: Option<String>,
    /// The name of the account that goes on with the conversation.
    pub account: Option<String>,
    pub message: Option<String>,
    /// Also when a background command or a loop would be lost.
    pub force: bool,
    /// Interrupts the work that is going on.
    pub stop: bool,
    /// Do not wait until the user is away from the keyboard.
    pub now: bool,
    /// The user asked for a relaunch, whatever the deputy adds.
    pub refresh: bool,
    /// A relaunch that was asked for without a message, so it is still due after one was handed over.
    pub restart: bool,
    pub deputy_message: Option<String>,
    /// When the session stopped for the question the deputy answers. Later stops are other questions.
    pub deputy_for: u64,
    pub quit: bool,
    pub created: u64,
}

impl Command {
    pub fn pending(tab: &str) -> Option<Command> {
        paths::read_json(&record::command_path(tab))
    }

    pub fn discard(tab: &str) {
        let _ = fs::remove_file(record::command_path(tab));
    }

    /// Adds to a command that is still waiting: later settings win, messages line up.
    pub fn send(mut self, tab: &str) -> std::io::Result<()> {
        self.created = now_ms();
        self.refresh |= self.deputy_message.is_none() && !self.quit;
        self.restart |= self.refresh && self.message.is_none();
        record::locked(tab, || {
            if let Some(old) = Self::pending(tab) {
                self.model = self.model.take().or(old.model);
                self.effort = self.effort.take().or(old.effort);
                self.mode = self.mode.take().or(old.mode);
                self.account = self.account.take().or(old.account);
                self.force |= old.force;
                self.stop |= old.stop;
                self.now |= old.now;
                self.refresh |= old.refresh;
                self.restart |= old.restart;
                if self.deputy_message.is_none() {
                    (self.deputy_message, self.deputy_for) = (old.deputy_message, old.deputy_for);
                }
                self.message = both(old.message, self.message.take());
            }
            paths::write_json(&record::command_path(tab), &self)
        })?
    }

    /// Lets a waiting command run as soon as the session is idle. False when there is none.
    pub fn hurry(tab: &str) -> bool {
        record::locked(tab, || {
            Self::pending(tab).is_some_and(|c| {
                paths::write_json(&record::command_path(tab), &Command { now: true, ..c }).is_ok()
            })
        })
        .unwrap_or(false)
    }

    /// The session has moved on since the deputy's answer: forget the answer, keep what the user asked.
    fn drop_deputy(tab: &str) {
        let _ = record::locked(tab, || match Self::pending(tab) {
            Some(c) if c.refresh => {
                let _ = paths::write_json(&record::command_path(tab), &Command { deputy_message: None, ..c });
            }
            _ => Self::discard(tab),
        });
    }

    /// Takes out a message that Claude can be told while it works. The rest of the command stays.
    pub fn take_message(tab: &str) -> Option<String> {
        if !record::command_path(tab).exists() {
            return None;
        }
        record::locked(tab, || {
            let mut c = Self::pending(tab)?;
            if c.stop || c.quit || c.account.is_some() {
                return None;
            }
            // Slash commands only work as a prompt, and Claude Code cuts what is longer.
            let message =
                c.message.take_if(|m| !m.trim_start().starts_with('/') && m.chars().count() < 9000)?;
            let changes = [&c.model, &c.effort, &c.mode, &c.deputy_message].iter().any(|v| v.is_some());
            if changes || c.restart {
                paths::write_json(&record::command_path(tab), &c).ok()?;
            } else {
                fs::remove_file(record::command_path(tab)).ok()?;
            }
            Some(message)
        })
        .ok()?
    }

    /// Can its message go to Claude without a restart? Next to a background command other changes may have to
    /// wait for long, so the message goes ahead of them.
    pub fn message_may_go(&self, r: &Record, status: Status) -> bool {
        // Claude must not get it with more freedom than the person has chosen for it.
        let careful =
            self.mode.is_some() && freedom(self.mode.as_deref()) < freedom(r.permission_mode.as_deref());
        let changes = self.model.is_some() || self.effort.is_some() || self.mode.is_some() || self.restart;
        let held =
            self.stop || self.quit || self.force || self.account.is_some() || self.deputy_message.is_some();
        self.message.is_some() && !held && !careful && (!changes || status == Status::Background)
    }

    /// Takes out the message if it may go. What else was asked for stays.
    pub fn take_to_type(r: &Record, status: Status) -> Option<String> {
        record::locked(&r.tab, || {
            let mut c = Self::pending(&r.tab).filter(|c| c.message_may_go(r, status))?;
            let message = c.message.take()?;
            let path = record::command_path(&r.tab);
            if c.model.is_some() || c.effort.is_some() || c.mode.is_some() || c.restart {
                paths::write_json(&path, &c).ok()?;
            } else {
                fs::remove_file(path).ok()?;
            }
            Some(message)
        })
        .ok()?
    }

    /// Reads and removes the command in one step, so nothing is done twice or lost.
    fn take(tab: &str) -> Option<Command> {
        record::locked(tab, || {
            let command = Self::pending(tab)?;
            fs::remove_file(record::command_path(tab)).ok()?;
            Some(command)
        })
        .ok()?
    }
}

/// How much a permission mode lets Claude do without asking.
fn freedom(mode: Option<&str>) -> u8 {
    match mode {
        Some("plan") => 0,
        Some("acceptEdits") => 2,
        Some("auto") => 3,
        Some("bypassPermissions") => 4,
        _ => 1,
    }
}

fn both(a: Option<String>, b: Option<String>) -> Option<String> {
    match (a, b) {
        (Some(a), Some(b)) => Some(format!("{a}\n\n{b}")),
        (a, b) => a.or(b),
    }
}

#[derive(Debug, PartialEq)]
pub enum Decision {
    Now,
    Later,
    /// Ready, but nobody can tell whether the user is typing.
    Ask,
}

/// May this session be relaunched? An open question would be lost, running work would be repeated.
pub fn decide(r: &Record, c: &Command, input_idle: Option<u64>, quiet: u64, now: u64) -> Decision {
    if c.quit {
        return Decision::Now;
    }
    if c.stop && r.status != Status::Waiting {
        return Decision::Now;
    }
    // It would only reach the limit again.
    if c.message.is_some()
        && c.account.is_none()
        && !c.now
        && r.limit.as_ref().is_some_and(|l| l.until * 1000 > now)
    {
        return Decision::Later;
    }
    let settled = match r.status {
        Status::Working | Status::Waiting => false,
        Status::Background => c.force,
        // What the person writes goes to Claude at once, as in the terminal, also between the turns of a loop.
        Status::Idle => {
            let due = r.due > 0 && now.abs_diff(r.due) < DUE_MS;
            c.force || !due && (r.crons == 0 || c.now && c.message.is_some())
        }
    };
    if !settled {
        return Decision::Later;
    }
    let just_asked = r.status_at < c.created && now.saturating_sub(c.created) < JUST_NOW_MS;
    if c.now || c.deputy_message.is_some() || just_asked {
        return Decision::Now;
    }
    if now.saturating_sub(r.status_at) < quiet * 1000 {
        return Decision::Later;
    }
    match input_idle {
        Some(idle) if idle >= quiet => Decision::Now,
        Some(_) => Decision::Later,
        None => Decision::Ask,
    }
}

/// `claude` arguments that bring this session back as it was.
pub fn relaunch_args(r: &Record, message: Option<&str>) -> Vec<String> {
    let resume = claude::has_conversation(r);
    let mut args: Vec<String> = if resume {
        vec!["--resume".into(), r.session_id.clone()]
    } else {
        // Nothing was said yet, so there is nothing to resume.
        vec!["--session-id".into(), r.session_id.clone()]
    };
    if !resume && !r.name.is_empty() {
        args.extend(["--name".into(), r.name.clone()]);
    }
    // The flag would win over the mode the user has switched to, so only keep the mode available.
    const BYPASS: &str = "--dangerously-skip-permissions";
    let bypass = r.args.iter().any(|a| a == BYPASS);
    args.extend(
        r.args
            .iter()
            .map(|a| if a == BYPASS { "--allow-dangerously-skip-permissions" } else { a }.to_string()),
    );
    let mut set = |flag: &str, value: &Option<String>| {
        if let Some(v) = value {
            args.extend([flag.to_string(), v.clone()]);
        }
    };
    set("--model", &r.model);
    set("--effort", &r.effort);
    let mode = match r.permission_mode.as_deref() {
        // Hooks and the command line have different names for it.
        Some("default") => Some("manual".into()),
        None if bypass => Some("bypassPermissions".into()),
        mode => mode.map(str::to_string),
    };
    set("--permission-mode", &mode);
    if let Some(message) = message {
        args.extend(["--".into(), message.into()]);
    }
    args
}

pub fn new_uuid() -> String {
    // RandomState is seeded by the operating system.
    let random = || RandomState::new().build_hasher().finish();
    let (a, b) = (random(), random());
    format!(
        "{:08x}-{:04x}-4{:03x}-{:04x}-{:012x}",
        a >> 32,
        a >> 16 & 0xffff,
        a & 0xfff,
        0x8000 | b >> 48 & 0x3fff,
        b & 0xffff_ffff_ffff
    )
}

fn claim(r: &mut Record) {
    r.wrapper_pid = std::process::id();
    r.wrapper_start = sys::start_time(r.wrapper_pid).unwrap_or_default();
    r.wrapper_version = env!("CARGO_PKG_VERSION").into();
    r.claude_pid = 0;
    r.offered = false;
    r.updated = now_ms();
}

/// Runs claude and nothing else.
fn pass_through(claude: &Program, args: &[String]) -> i32 {
    let mut command = claude.command(args);
    let here = env::current_dir().unwrap_or_default();
    let account = accounts::for_folder(&here.to_string_lossy());
    if let Err(problem) = providers::apply(&mut command, None, Some(&account), &here) {
        eprintln!("sherd: {problem}");
        return 1;
    }
    command.env_remove(TAB_VAR);
    #[cfg(unix)]
    {
        let error = std::os::unix::process::CommandExt::exec(&mut command);
        eprintln!("sherd: cannot start {}: {error}", claude.exe.display());
        127
    }
    #[cfg(windows)]
    {
        sys::leave_ctrl_c_to_child();
        match command.status() {
            Ok(status) => status.code().unwrap_or(1),
            Err(error) => {
                eprintln!("sherd: cannot start {}: {error}", claude.exe.display());
                127
            }
        }
    }
}

pub fn has_terminal() -> bool {
    // The variable is for tests, which have no terminal.
    env::var_os("SESSIONHERD_ASSUME_TERMINAL").is_some()
        || std::io::stdin().is_terminal() && std::io::stdout().is_terminal()
}

fn find_claude() -> Result<Program, i32> {
    claude::find().ok_or_else(|| {
        eprintln!("sherd: claude was not found in PATH");
        127
    })
}

/// After a reboot nobody thinks of sherd first: starting claude asks once about sessions that were cut.
fn offer_restore() {
    let config = paths::config();
    if config["offer_restore"] == false {
        return;
    }
    let mut cut = Vec::new();
    for r in record::cut().into_iter().filter(|r| r.unfinished() && !r.offered) {
        // Two terminals opened together must not both ask.
        let mut first = false;
        record::update(&r.tab, |r| {
            first = !std::mem::replace(&mut r.offered, true);
            first
        });
        if first {
            cut.push(r);
        }
    }
    if cut.is_empty() {
        return;
    }
    println!("sherd: {} session(s) were interrupted in the middle of something:", cut.len());
    for r in &cut {
        println!("  {}", bulk::row(r, &bulk::cut_label(r)));
    }
    print!("Open them in new tabs? Enter: yes, c: yes and continue their work, n: no > ");
    let _ = std::io::stdout().flush();
    let mut answer = String::new();
    if !matches!(std::io::stdin().read_line(&mut answer), Ok(1..)) {
        println!();
        return;
    }
    match answer.trim().to_lowercase().as_str() {
        "" | "y" | "yes" => drop(terminal::open(&cut, false, &mut |line| println!("{line}"))),
        "c" => drop(terminal::open(&cut, true, &mut |line| println!("{line}"))),
        _ => println!("They stay in the list: sherd"),
    }
}

/// `sherd run [claude arguments]`
pub fn run(args: &[String]) -> i32 {
    let claude = match find_claude() {
        Ok(claude) => claude,
        Err(code) => return code,
    };
    let parsed = flags::parse(args);
    if !parsed.managed || !has_terminal() || env::var_os(TAB_VAR).is_some() {
        return pass_through(&claude, args);
    }
    if parsed.session == Session::New && !parsed.has_prompt {
        offer_restore();
    }
    let mut first: Vec<String> = Vec::new();
    let session_id = match &parsed.session {
        Session::New => {
            let id = new_uuid();
            first.extend(["--session-id".into(), id.clone()]);
            id
        }
        Session::Known(id) => id.clone(),
        Session::Unknown => String::new(),
    };
    first.extend(args.iter().cloned());
    let cwd = env::current_dir().unwrap_or_default().to_string_lossy().into_owned();
    let record = Record {
        tab: new_uuid()[..8].to_string(),
        session_id,
        config_dir: Some(accounts::for_folder(&cwd)),
        cwd,
        name: parsed.name.unwrap_or_default(),
        args: parsed.replay,
        model: parsed.model,
        effort: parsed.effort,
        permission_mode: parsed.permission_mode,
        provider: match &parsed.session {
            Session::Known(id) => providers::of_session(id),
            _ => None,
        },
        prompted: matches!(parsed.session, Session::Known(_))
            && !args.iter().any(|a| a.starts_with("--session-id")),
        ..Default::default()
    };
    start(&claude, record, &first)
}

/// Starts a new managed session with exactly these arguments.
pub fn start(claude: &Program, mut record: Record, args: &[String]) -> i32 {
    claim(&mut record);
    record.set_status(Status::Idle);
    if let Err(error) = record::save(&record) {
        eprintln!(
            "sherd: cannot write {}: {error}. Starting claude without sessionherd.",
            record::dir().display()
        );
        return pass_through(claude, args);
    }
    supervise(claude, &record.tab, args, true)
}

/// What to tell a session that was cut, if anything.
fn pick_up(r: &Record) -> Option<&'static str> {
    match r.status {
        Status::Waiting => Some("The terminal closed before I could answer your last question. Please ask it again."),
        Status::Idle if r.error.is_none() => None,
        _ => Some("The terminal closed while you were working. Check what is already done, then continue the unfinished work."),
    }
}

/// `sherd resume <tab> [--continue]`: brings a cut session back in this terminal.
pub fn resume(tab: &str, carry_on: bool) -> i32 {
    let claude = match find_claude() {
        Ok(claude) => claude,
        Err(code) => return code,
    };
    let Some(found) = record::load(tab) else {
        eprintln!("sherd: no such session: {tab}");
        return 1;
    };
    let open_elsewhere = claude::all_live().iter().any(|l| l.session_id == found.session_id);
    let mut mine = false;
    // Checked and claimed under one lock, so two restores cannot both open it.
    let record = record::update(tab, |r| {
        mine = !open_elsewhere && !r.alive();
        if mine {
            r.keep_left();
            claim(r);
            r.ended = false;
        }
        mine
    });
    let Some(record) = record.filter(|_| mine) else {
        eprintln!("sherd: \"{}\" is already open", found.title());
        return 1;
    };
    if env::set_current_dir(&record.cwd).is_err() {
        eprintln!("sherd: the folder {} is gone", record.cwd);
        return 1;
    }
    // What was queued when the session was cut still counts. The deputy's answers do not: the user is back.
    let mut queued = Command::pending(tab).unwrap_or_default();
    if let Some(problem) = queued.account.take().and_then(|to| accounts::carry(tab, &to).err()) {
        eprintln!("sherd: it stays with its account: {problem}");
    }
    let record = record::update(tab, |r| {
        r.model = queued.model.clone().or(r.model.take());
        r.effort = queued.effort.clone().or(r.effort.take());
        r.permission_mode = queued.mode.clone().or(r.permission_mode.take());
        true
    })
    .unwrap_or(record);
    let message = both(pick_up(&record).filter(|_| carry_on).map(str::to_string), queued.message);
    supervise(&claude, tab, &relaunch_args(&record, message.as_deref()), false)
}

fn spawn(
    claude: &Program,
    tab: &str,
    args: &[String],
    status: Status,
) -> std::io::Result<(Child, sys::Tree)> {
    let mut command = claude.command(args);
    let record = record::load(tab).unwrap_or_default();
    // A session of a provider without its key does not start: Claude must not answer instead.
    let folder = env::current_dir().unwrap_or_default();
    providers::apply(&mut command, record.provider.as_deref(), record.config_dir.as_deref(), &folder)
        .map_err(std::io::Error::other)?;
    if accounts::was_moved(&record.session_id) {
        // Claude Code would ask whether this account may read the conversation. The user has said so.
        command.env("CLAUDE_CODE_DISABLE_ACCOUNT_DIALOG", "1");
    }
    let child = command.env(TAB_VAR, tab).spawn()?;
    let tree = sys::Tree::new(&child);
    record::update(tab, |r| {
        r.claude_pid = child.id();
        // Without a message it still has the limit to wait for.
        if status != Status::Idle || r.limit.is_none() {
            r.error = None;
            r.limit = None;
        }
        r.set_status(status);
        true
    });
    Ok((child, tree))
}

/// Leaves the alternate screen, mouse, paste, focus and keyboard modes a killed claude left on, and
/// clears the screen: the relaunched claude prints the conversation again.
fn reset_screen(terminal: &sys::Terminal) {
    terminal.restore();
    print!("\x1b[?1049l\x1b[?1000l\x1b[?1002l\x1b[?1003l\x1b[?1006l\x1b[?2004l\x1b[?1004l\x1b[<u\x1b[?25h\x1b[0m\x1b[2J\x1b[H");
    let _ = std::io::stdout().flush();
}

/// Shells report a program ended by a signal as 128 and the signal's number.
fn exit_code(status: ExitStatus) -> i32 {
    #[cfg(unix)]
    if let Some(signal) = std::os::unix::process::ExitStatusExt::signal(&status) {
        return 128 + signal;
    }
    status.code().unwrap_or(1)
}

fn supervise(claude: &Program, tab: &str, args: &[String], first_start: bool) -> i32 {
    let terminal = sys::Terminal::save();
    sys::leave_ctrl_c_to_child();
    let (mut child, mut tree) = match spawn(claude, tab, args, Status::Idle) {
        Ok(started) => started,
        Err(error) => {
            eprintln!("sherd: cannot start {}: {error}", claude.exe.display());
            // A cut session stays restorable.
            if first_start {
                record::remove(tab);
            }
            return 127;
        }
    };
    Command::discard(tab);
    let quiet = paths::secs("SESSIONHERD_QUIET_SECS", 120);
    let mut watch = notify::Watch::default();
    let mut launched = Instant::now();
    let mut relaunched = false;
    let mut told_ready = false;
    let mut not_before = None;
    let mut ticks = 0u32;
    loop {
        match child.try_wait() {
            Ok(None) => {}
            other => {
                let code = other.ok().flatten().map_or(1, exit_code);
                return finish(tab, code, relaunched && launched.elapsed() < Duration::from_secs(5));
            }
        }
        ticks = ticks.wrapping_add(1);
        if ticks % 3 == 0 {
            if let Some(record) = observe(tab) {
                watch.see(&record);
            }
        }
        if ticks % 10 == 0 {
            if let Some(record) = record::load(tab) {
                let idle = sys::input_idle_secs();
                if record.limit.is_none() {
                    tasks::next_step(&record, idle, now_ms());
                } else if let Some(next) = limits::next_step(&record, idle, now_ms()) {
                    let _ = next.send(tab);
                }
            }
        }
        if let Some(command) = Command::pending(tab) {
            let Some(mut record) = record::load(tab) else {
                Command::discard(tab);
                continue;
            };
            if command.deputy_message.is_some() && record.status_at > command.deputy_for {
                Command::drop_deputy(tab);
                continue;
            }
            record.status = claude::status_now(&record);
            // Without a restart if the prompt is free. A test or a pipe has none.
            if terminal.is_one()
                && typed::fits(&record, &command, record.status)
                && not_before.is_none_or(|t| Instant::now() > t)
            {
                if typed::deliver(&record) {
                    continue;
                }
                not_before = Some(Instant::now() + Duration::from_secs(2));
            }
            match decide(&record, &command, sys::input_idle_secs(), quiet, now_ms()) {
                Decision::Now => {
                    let Some(command) = Command::take(tab) else {
                        continue;
                    };
                    let _ = tree.stop(&mut child);
                    reset_screen(&terminal);
                    if command.quit {
                        record::remove(tab);
                        return 0;
                    }
                    let mut command = command;
                    if let Some(to) = command.account.take() {
                        match accounts::carry(tab, &to) {
                            // Whoever moves it after a limit wants it to go on.
                            Ok(()) if record.limit.is_some() && command.message.is_none() => {
                                command.message = Some(limits::GO_ON.into());
                            }
                            Ok(()) => {}
                            Err(problem) => {
                                limits::unreachable(&to, record.limit.as_ref());
                                let what = format!("Stays with its account: {problem}");
                                notify::show(&record.title(), &what);
                                // Sent to the old account it would only reach the limit again.
                                let message =
                                    command.message.take_if(|m| record.limit.is_some() && m != limits::GO_ON);
                                command.message = command.message.filter(|m| m != limits::GO_ON);
                                if message.is_some() {
                                    let _ = Command { message, ..Default::default() }.send(tab);
                                }
                            }
                        }
                    }
                    let halted = command.stop && command.message.is_none() && record.limit.is_none();
                    let Some(record) = record::update(tab, |r| {
                        r.model = command.model.clone().or(r.model.take());
                        r.effort = command.effort.clone().or(r.effort.take());
                        r.permission_mode = command.mode.clone().or(r.permission_mode.take());
                        r.deputy_prompt = command.deputy_message.is_some();
                        r.halted |= halted;
                        true
                    }) else {
                        eprintln!(
                            "sherd: the session record is gone. To continue: {}",
                            record.resume_command()
                        );
                        return 1;
                    };
                    let message = both(command.deputy_message.clone(), command.message.clone());
                    let args = relaunch_args(&record, message.as_deref());
                    let status = if message.is_some() { Status::Working } else { Status::Idle };
                    match spawn(claude, tab, &args, status) {
                        Ok(started) => (child, tree) = started,
                        Err(error) => {
                            // Kept for when the session is restored.
                            let _ = command.send(tab);
                            eprintln!(
                                "sherd: cannot start claude: {error}. To continue: {}",
                                record.resume_command()
                            );
                            return 1;
                        }
                    }
                    launched = Instant::now();
                    relaunched = true;
                    told_ready = false;
                }
                Decision::Ask if !told_ready => {
                    told_ready = true;
                    notify::show(&record.title(), "Ready to restart. Run: sherd apply");
                }
                _ => {}
            }
        }
        sleep(TICK);
    }
}

/// Takes over the name and status claude itself reports.
fn observe(tab: &str) -> Option<Record> {
    let record = record::load(tab)?;
    let Some(live) = claude::live_of(&record).or_else(|| claude::live(record.claude_pid)) else {
        return Some(record);
    };
    if claude::apply(&live, &mut record.clone()) {
        return record::update(tab, |r| claude::apply(&live, r));
    }
    Some(record)
}

fn finish(tab: &str, code: i32, failed_relaunch: bool) -> i32 {
    let Some(record) = record::load(tab) else {
        return code;
    };
    if failed_relaunch && !record.ended {
        eprintln!("sherd: claude stopped right after the relaunch. To continue: {}", record.resume_command());
    }
    if record.ended || record.deputy || !record.prompted {
        record::remove(tab);
    }
    code
}

#[cfg(test)]
mod tests {
    use super::*;

    fn idle_since(ms: u64) -> Record {
        Record { status_at: ms, prompted: true, session_id: "id".into(), ..Default::default() }
    }

    fn command(created: u64) -> Command {
        Command { model: Some("opus".into()), created, ..Default::default() }
    }

    #[test]
    fn a_message_does_not_wait_for_other_changes() {
        let r = Record { permission_mode: Some("auto".into()), ..Default::default() };
        let message = || Command { message: Some("go".into()), now: true, ..Default::default() };
        let may = |c: Command, status| c.message_may_go(&r, status);
        assert!(may(message(), Status::Idle) && may(message(), Status::Background));
        let effort = || Command { effort: Some("xhigh".into()), restart: true, ..message() };
        assert!(may(effort(), Status::Background), "the change waits for the background command");
        assert!(!may(effort(), Status::Idle), "both follow at once");
        let mode = |m: &str| Command { mode: Some(m.into()), ..message() };
        assert!(may(mode("bypassPermissions"), Status::Background));
        assert!(!may(mode("plan"), Status::Background), "Claude would do it instead of planning it");
        assert!(!may(Command { account: Some("work".into()), ..message() }, Status::Background));
        assert!(!may(Command { force: true, ..message() }, Status::Background));
        assert!(!may(Command { message: None, ..effort() }, Status::Background));
    }

    #[test]
    fn uuids_are_valid_and_different() {
        let (a, b) = (new_uuid(), new_uuid());
        assert!(flags::is_uuid(&a) && a != b);
        assert_eq!(&a[14..15], "4");
        assert!("89ab".contains(&a[19..20]));
    }

    #[test]
    fn an_idle_session_is_refreshed_at_once_when_the_user_asks() {
        assert_eq!(decide(&idle_since(1000), &command(5000), Some(0), 120, 5300), Decision::Now);
    }

    #[test]
    fn a_queued_session_waits_until_nobody_is_typing() {
        let r = idle_since(1_000_000);
        let c = command(500_000); // given while it was working
        let at = |s: u64| 1_000_000 + s * 1000;
        assert_eq!(decide(&r, &c, Some(999), 120, at(119)), Decision::Later);
        assert_eq!(decide(&r, &c, Some(5), 120, at(200)), Decision::Later);
        assert_eq!(decide(&r, &c, Some(130), 120, at(200)), Decision::Now);
        assert_eq!(decide(&r, &c, None, 120, at(200)), Decision::Ask);
        assert_eq!(decide(&r, &Command { now: true, ..c }, None, 120, at(1)), Decision::Now);
    }

    #[test]
    fn work_and_open_questions_are_never_interrupted() {
        let forced = Command { force: true, now: true, ..command(5000) };
        for status in [Status::Working, Status::Waiting] {
            let r = Record { status, ..idle_since(1000) };
            assert_eq!(decide(&r, &forced, Some(999), 120, 5300), Decision::Later);
            // Unless the user asks for just that. An open question still has to be answered.
            let stop = Command { stop: true, ..command(5000) };
            let expected = if status == Status::Working { Decision::Now } else { Decision::Later };
            assert_eq!(decide(&r, &stop, Some(0), 120, 5300), expected);
        }
        let background = Record { status: Status::Background, ..idle_since(1000) };
        let scheduled = Record { crons: 1, ..idle_since(1000) };
        for r in [background, scheduled] {
            assert_eq!(decide(&r, &command(5000), Some(999), 120, 5300), Decision::Later);
            assert_eq!(decide(&r, &forced, Some(999), 120, 5300), Decision::Now);
        }
    }

    #[test]
    fn a_message_does_not_wait_for_a_loop() {
        let looping = Record { crons: 1, ..idle_since(1000) };
        let told = Command { message: Some("yes".into()), now: true, ..command(5000) };
        assert_eq!(decide(&looping, &told, Some(0), 120, 900_000), Decision::Now);
        let changed = Command { message: None, ..told.clone() };
        assert_eq!(decide(&looping, &changed, Some(0), 120, 900_000), Decision::Later);
        let due = Record { due: 905_000, ..idle_since(1000) };
        assert_eq!(decide(&due, &told, Some(0), 120, 900_000), Decision::Later, "about to begin");
        assert_eq!(decide(&due, &told, Some(0), 120, 926_000), Decision::Now);
    }

    #[test]
    fn a_relaunch_repeats_model_mode_and_flags() {
        let r = Record {
            args: vec!["--dangerously-skip-permissions".into()],
            model: Some("opus".into()),
            permission_mode: Some("bypassPermissions".into()),
            ..idle_since(0)
        };
        assert_eq!(
            relaunch_args(&r, Some("-go on")),
            [
                "--resume",
                "id",
                "--allow-dangerously-skip-permissions",
                "--model",
                "opus",
                "--permission-mode",
                "bypassPermissions",
                "--",
                "-go on"
            ]
        );
        let plan = Record { permission_mode: Some("plan".into()), ..r };
        assert!(relaunch_args(&plan, None).ends_with(&["--permission-mode".into(), "plan".into()]));
        let asks = Record { permission_mode: Some("default".into()), ..plan };
        let args = relaunch_args(&asks, None);
        assert!(args.ends_with(&["--permission-mode".into(), "manual".into()]), "stricter than at the start");
        assert!(!args.contains(&"--dangerously-skip-permissions".to_string()));
    }

    #[test]
    fn a_session_without_a_conversation_is_not_resumed() {
        let r = Record { prompted: false, name: "n".into(), ..idle_since(0) };
        assert_eq!(relaunch_args(&r, None), ["--session-id", "id", "--name", "n"]);
    }
}
