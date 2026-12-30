//! Commands that act on many sessions at once.
use crate::{
    accounts, claude,
    closed::{self, Closed},
    groups, limits, paths,
    paths::short,
    providers,
    record::{self, Record, Status},
    terminal,
    wrapper::Command,
};
use serde_json::json;
use std::{
    io::{IsTerminal, Write},
    thread::sleep,
    time::{Duration, Instant},
};

pub fn label(r: &Record) -> String {
    let queued = if Command::pending(&r.tab).is_some() { ", restart queued" } else { "" };
    let state = match r.status {
        Status::Working => "working".into(),
        Status::Waiting => format!("needs you: {}", r.question.as_deref().unwrap_or("a question")),
        Status::Background => "background command running".into(),
        Status::Idle if r.limit.is_some() => limits::label(r).unwrap_or_default(),
        Status::Idle if r.error.is_some() => format!("error: {}", r.error.as_deref().unwrap_or_default()),
        Status::Idle if r.asking => format!("asks: {}", last_line(&r.last_message)),
        Status::Idle if r.left.is_some() => "restored, not continued yet".into(),
        Status::Idle => "idle".into(),
    };
    state + queued
}

pub fn cut_label(r: &Record) -> String {
    match r.status {
        Status::Working | Status::Background => "was working".into(),
        Status::Waiting => format!("was asking: {}", r.question.as_deref().unwrap_or("a question")),
        Status::Idle if r.error.is_some() => "stopped with an error".into(),
        Status::Idle if r.asking => format!("asked: {}", last_line(&r.last_message)),
        Status::Idle => "had finished".into(),
    }
}

pub fn closed_label(r: &Record) -> String {
    format!("closed {} ago", age(r.status_at))
}

pub fn last_line(text: &str) -> &str {
    text.trim().lines().last().unwrap_or_default().trim()
}

pub fn mark(r: &Record) -> char {
    match r.status {
        Status::Working => '*',
        Status::Waiting => '?',
        Status::Background => '~',
        Status::Idle if limits::handled(r) => '-',
        Status::Idle if r.asking || r.error.is_some() => '?',
        Status::Idle => '-',
    }
}

/// Has a question, or stopped with an error.
pub fn needs_you(r: &Record) -> bool {
    mark(r) == '?'
}

pub fn row(r: &Record, label: &str) -> String {
    format!("{} {:<18} {:<34} {}", mark(r), short(&r.folder(), 18), short(&titled(r), 34), short(label, 70))
}

/// The title, after the name of its provider, or of its account if that is not the default one.
pub fn titled(r: &Record) -> String {
    let provider = providers::name_of(r.provider.as_deref()).map(str::to_string);
    match provider.or_else(|| accounts::name_of(r.config_dir.as_deref())) {
        Some(name) => format!("{name}: {}", r.title()),
        None => r.title(),
    }
}

/// Running sessions, with the status claude reports right now.
pub fn managed() -> Vec<Record> {
    let mut all = record::running();
    all.retain(|r| !r.deputy);
    all.iter_mut().for_each(|r| r.status = claude::status_now(r));
    all
}

/// Running sessions that match any of the names; all of them without names.
fn select(names: &[String]) -> Result<Vec<Record>, String> {
    pick(managed(), names)
}

fn pick(all: Vec<Record>, names: &[String]) -> Result<Vec<Record>, String> {
    // Groups have an @ in front, so that they are not mistaken for a folder.
    let of = groups::all();
    let fits = |r: &Record, n: &String| match n.strip_prefix('@') {
        Some(group) => of.get(&r.session_id).is_some_and(|g| g.to_lowercase() == group.to_lowercase()),
        None => r.matches(n),
    };
    if let Some(unknown) = names.iter().find(|n| !all.iter().any(|r| fits(r, n))) {
        return Err(format!("no session or folder is called \"{unknown}\""));
    }
    Ok(all.into_iter().filter(|r| names.is_empty() || names.iter().any(|n| fits(r, n))).collect())
}

/// The conversations of the open sessions with these names.
pub fn sessions(names: &[String]) -> Result<Vec<String>, String> {
    Ok(pick(managed(), names)?.into_iter().map(|r| r.session_id).collect())
}

fn confirmed(yes: bool) -> bool {
    if yes {
        return true;
    }
    if !std::io::stdin().is_terminal() {
        eprintln!("sherd: add --yes to run this without a terminal");
        return false;
    }
    print!("Go ahead? [y/N] ");
    let _ = std::io::stdout().flush();
    let mut line = String::new();
    std::io::stdin().read_line(&mut line).is_ok() && matches!(line.trim(), "y" | "Y" | "yes")
}

/// What `command` will do to a session, or None when it must be left alone.
pub fn plan(r: &Record, command: &Command) -> Option<&'static str> {
    Some(match r.status {
        Status::Waiting => return None,
        _ if command.stop => "now",
        Status::Working => "working, will be done later",
        Status::Background if !command.force => {
            "background command running, will be done later (--force ends it)"
        }
        Status::Idle if r.crons > 0 && !command.force && !(command.now && command.message.is_some()) => {
            "in a loop, will be done later (--force ends the loop)"
        }
        _ => "now",
    })
}

/// A model of Claude is nothing for a session that a provider answers, nor the other way round.
fn takes(r: &Record, command: &Command) -> bool {
    command.model.as_ref().is_none_or(|m| providers::has_model(r.provider.as_deref(), m))
}

/// The tab of the one session with that name, open or not.
pub fn find_one(wanted: &str) -> Result<String, String> {
    let mut all = record::running();
    all.extend(record::cut());
    all.extend(crate::closed::Closed::default().list(200));
    let found: Vec<&Record> = all.iter().filter(|r| r.matches(wanted)).collect();
    match found[..] {
        [one] => Ok(one.tab.clone()),
        [] => Err(format!("no session is called {wanted}. See the names with: sherd status")),
        _ => Err(format!("{} sessions are called {wanted}. Rename it on the page: sherd ui", found.len())),
    }
}

/// A tab goes on with the sherd it was started with, and older ones would only restart the session.
pub fn too_old(targets: &[Record], command: &Command) -> Option<String> {
    let old = targets.iter().filter(|r| r.wrapper_version.is_empty()).count();
    let new = command.mode.is_some() || command.stop;
    let other = targets.iter().find_map(|r| providers::name_of(r.provider.as_deref()));
    if let Some(name) = other.filter(|_| command.account.is_some()) {
        return Some(format!("sessions with {name} cannot go to a Claude account"));
    }
    if command.account.is_some() && targets.iter().any(|r| !r.runs_since(0, 4)) {
        return Some("sessions that began with an older sherd cannot move to another account. Close and reopen them once, then this works".into());
    }
    (new && old > 0).then(|| {
        format!(
            "{old} of these sessions began with an older sherd. Close and reopen them once, then this works"
        )
    })
}

/// Closes sessions and opens them again as they were, so that their tabs run this version. Every version
/// knows how to close.
pub fn renew(all: Vec<Record>, carry_on: bool, mode: Option<String>) -> Result<String, String> {
    let end = Instant::now() + Duration::from_secs(15);
    let shells = terminal::shells(&all);
    let mut closing = Vec::new();
    for r in all {
        let queued = Command::pending(&r.tab).filter(|c| !c.quit);
        let quit = Command { quit: true, ..Default::default() };
        quit.send(&r.tab).map_err(|e| e.to_string())?;
        closing.push((r, queued));
    }
    let mut closed = Vec::new();
    let mut problem = None;
    for (mut r, queued) in closing {
        while record::load(&r.tab).is_some_and(|now| now.alive()) && Instant::now() < end {
            sleep(Duration::from_millis(50));
        }
        if record::load(&r.tab).is_some_and(|now| now.alive()) {
            problem = Some(format!("{} does not close. Type /exit in its terminal", r.title()));
            continue;
        }
        r.wrapper_pid = 0;
        r.wrapper_version.clear();
        r.permission_mode = mode.clone().or(r.permission_mode);
        if !carry_on {
            r.set_status(Status::Idle);
        }
        let r = closed::adopt(r).map_err(|e| e.to_string())?;
        if let Some(queued) = queued {
            queued.send(&r.tab).map_err(|e| e.to_string())?;
        }
        closed.push(r);
    }
    // The old tabs go after the new ones are there, or a window with only one tab would close.
    let new: Vec<String> = closed.iter().map(|r| r.tab.clone()).collect();
    if !new.is_empty() {
        terminal::close_tabs(shells, move || {
            new.iter().all(|tab| record::load(tab).is_some_and(|r| r.alive()))
        });
    }
    match (closed.is_empty(), problem) {
        (_, Some(problem)) => {
            open_tabs(closed, carry_on);
            Err(problem)
        }
        (true, None) => Err("that session was closed already".into()),
        (false, None) => Ok(open_tabs(closed, carry_on)),
    }
}

/// Gives open sessions a command and says in one line what comes of it.
pub fn send_to(targets: &[Record], command: &Command) -> String {
    let (mut now, mut later, mut asking, mut failed, mut other) = (0, 0, 0, 0, 0);
    for r in targets {
        if !takes(r, command) {
            other += 1;
            continue;
        }
        match plan(r, command) {
            None => asking += 1,
            Some(_) if command.clone().send(&r.tab).is_err() => failed += 1,
            Some("now") => now += 1,
            Some(_) => later += 1,
        }
    }
    let told = command.message.as_ref().is_some_and(|m| !m.starts_with('/')) && command.account.is_none();
    let now_doing = match command {
        Command { message: Some(_), .. } => "getting your message now",
        Command { stop: true, .. } => "stopped",
        _ => "restarting now",
    };
    let parts = [
        (now, now_doing),
        (later, if told { "will get it while working" } else { "will follow once idle" }),
        (asking, "skipped, waiting for your answer"),
        (failed, "could not be reached"),
        (other, "skipped, this model is not theirs"),
    ];
    let parts: Vec<String> =
        parts.iter().filter(|p| p.0 > 0).map(|(n, what)| format!("{n} {what}")).collect();
    parts.join(" · ")
}

/// Opens interrupted and closed sessions in tabs and says in one line what came of it.
pub fn open_tabs(records: Vec<Record>, carry_on: bool) -> String {
    let mut lines = Vec::new();
    adopt_and_open(records, carry_on, &mut |line| lines.push(line.trim().to_string()));
    match lines.iter().find(|l| !l.starts_with('+')) {
        Some(problem) => problem.trim_start_matches("! ").to_string(),
        None if lines.len() == 1 => format!("Opened in a new tab: {}", lines[0].trim_start_matches("+ ")),
        None => format!("Opened {} new tabs", lines.len()),
    }
}

pub fn adopt_and_open(records: Vec<Record>, carry_on: bool, say: &mut dyn FnMut(String)) {
    let mut all = Vec::new();
    for r in records {
        // Closed ones have no tab yet.
        match if r.tab == r.session_id { closed::adopt(r) } else { Ok(r) } {
            Ok(r) => all.push(r),
            Err(e) => say(format!("sherd: {e}")),
        }
    }
    terminal::open(&all, carry_on, say);
}

pub fn send(names: &[String], command: Command, yes: bool) -> i32 {
    let targets = match select(names) {
        Ok(targets) => targets,
        Err(error) => {
            eprintln!("sherd: {error}");
            return 1;
        }
    };
    if targets.is_empty() {
        println!("No running sessions. Sessions appear here once they are started through sherd.");
        return 0;
    }
    if let Some(error) = too_old(&targets, &command) {
        eprintln!("sherd: {error}");
        return 1;
    }
    let (targets, other): (Vec<_>, Vec<_>) = targets.into_iter().partition(|r| takes(r, &command));
    for r in &other {
        println!("  {}", row(r, "this model is not theirs, skipped"));
    }
    for r in &targets {
        println!("  {}", row(r, plan(r, &command).unwrap_or("waiting for your answer, skipped")));
    }
    if targets.iter().all(|r| plan(r, &command).is_none()) {
        println!("\nNothing to do.");
        return 0;
    }
    println!("\nEach session is relaunched in its tab with the same conversation. Text you typed there");
    println!("but did not send is lost, and its next message may re-read the conversation uncached.");
    if !confirmed(yes) {
        return 1;
    }
    let mut failed = 0;
    for r in targets.iter().filter(|r| plan(r, &command).is_some()) {
        if let Err(e) = command.clone().send(&r.tab) {
            eprintln!("sherd: {}: {e}", r.title());
            failed = 1;
        }
    }
    if targets.iter().any(|r| plan(r, &command).is_some_and(|when| when != "now")) {
        println!("Queued sessions follow once they are idle and you have not typed for 2 minutes.");
    }
    failed
}

/// `sherd apply`: do what is queued as soon as each session is idle, whoever is typing.
pub fn apply(names: &[String]) -> i32 {
    let targets = match select(names) {
        Ok(targets) => targets,
        Err(error) => {
            eprintln!("sherd: {error}");
            return 1;
        }
    };
    let mut count = 0;
    for r in targets {
        count += Command::hurry(&r.tab) as u32;
    }
    println!("{count} queued session(s) will be restarted as soon as they are idle.");
    0
}

/// Cut sessions with these names. A name that only fits closed conversations means the newest of them:
/// a folder can have dozens.
fn by_name(cut: &[Record], names: &[String]) -> Result<Vec<Record>, String> {
    let is_cut = |name: &String| cut.iter().any(|r| r.matches(name));
    let (of_cut, others): (Vec<String>, Vec<String>) = names.iter().cloned().partition(is_cut);
    if others.is_empty() {
        return pick(cut.to_vec(), names);
    }
    let mut chosen = if of_cut.is_empty() { Vec::new() } else { pick(cut.to_vec(), &of_cut)? };
    let all = Closed::default().list(usize::MAX);
    let mut found: Vec<Record> = Vec::new();
    for name in others {
        let r = all
            .iter()
            .find(|r| r.matches(&name))
            .ok_or(format!("no session or folder is called \"{name}\""))?;
        if !found.iter().any(|f| f.session_id == r.session_id) {
            found.push(r.clone());
        }
    }
    for r in found {
        chosen.push(closed::adopt(r).map_err(|e| e.to_string())?);
    }
    Ok(chosen)
}

pub fn restore(names: &[String], all: bool, carry_on: bool) -> i32 {
    let cut = record::cut();
    let chosen = match by_name(&cut, names) {
        Ok(chosen) => chosen,
        Err(error) => {
            eprintln!("sherd: {error}");
            return 1;
        }
    };
    let chosen: Vec<Record> =
        chosen.into_iter().filter(|r| all || !names.is_empty() || r.unfinished()).collect();
    if chosen.is_empty() {
        match cut.len() {
            0 => println!("Nothing to restore."),
            n => println!("Nothing was left unfinished. {n} finished session(s): sherd restore --all"),
        }
        return 0;
    }
    terminal::open(&chosen, carry_on, &mut |line| println!("{line}"));
    0
}

/// Sessions sessionherd can see but not manage.
pub fn unmanaged(managed: &[Record]) -> Vec<claude::Live> {
    claude::all_live()
        .into_iter()
        .filter(|l| !managed.iter().any(|r| r.claude_pid == l.pid || r.session_id == l.session_id))
        .collect()
}

pub fn status(as_json: bool) -> i32 {
    let mut running = record::running();
    running.iter_mut().for_each(|r| r.status = claude::status_now(r));
    let others = unmanaged(&running);
    let cut = record::cut();
    let closed = Closed::default().list(closed::SHOWN);
    if as_json {
        let one = |r: &Record, state: &str| {
            json!({
                "tab": r.tab, "session_id": r.session_id, "name": r.name, "cwd": r.cwd,
                "state": state, "status": r.status, "asking": r.asking, "question": r.question,
                "error": r.error,
                "limit": r.limit, "model": r.model, "effort": r.effort,
                "queued": Command::pending(&r.tab).is_some(), "status_at": r.status_at,
            })
        };
        let mut list: Vec<_> = running.iter().filter(|r| !r.deputy).map(|r| one(r, "running")).collect();
        list.extend(cut.iter().map(|r| one(r, "cut")));
        list.extend(closed.iter().map(|r| one(r, "closed")));
        list.extend(others.iter().map(|l| {
            json!({"session_id": l.session_id, "name": l.name, "cwd": l.cwd, "state": "unmanaged", "status": l.status()})
        }));
        println!("{}", serde_json::to_string_pretty(&list).unwrap_or_default());
        return 0;
    }
    if running.is_empty() && others.is_empty() && cut.is_empty() && closed.is_empty() {
        println!("No sessions yet. Start claude in a new tab.");
        return 0;
    }
    for r in running.iter().filter(|r| !r.deputy) {
        println!("{}", row(r, &label(r)));
    }
    for l in others {
        println!("{}", unmanaged_row(&l));
    }
    if !cut.is_empty() {
        println!("\nInterrupted:");
        for r in cut {
            println!("{}", row(&r, &cut_label(&r)));
        }
        println!("\nBring them back: sherd restore");
    }
    if !closed.is_empty() {
        println!("\nRecently closed:");
        for r in closed {
            println!("{}", row(&r, &closed_label(&r)));
        }
        println!("\nOpen one again: sherd, or sherd restore <name>");
    }
    0
}

pub fn unmanaged_row(l: &claude::Live) -> String {
    let r = Record {
        cwd: l.cwd.clone(),
        name: l.name.clone(),
        status: l.status().unwrap_or_default(),
        ..Default::default()
    };
    let state = match l.status() {
        Some(Status::Working) => "working",
        Some(Status::Waiting) => "needs you",
        Some(Status::Background) => "background command running",
        Some(Status::Idle) => "idle",
        None => "running",
    };
    row(&r, &format!("{state} (not managed: close it, then open it again with sherd)"))
}

pub fn age(ms: u64) -> String {
    span(paths::now_ms().saturating_sub(ms) / 1000)
}

pub fn span(s: u64) -> String {
    match s {
        0..=59 => format!("{s}s"),
        60..=3599 => format!("{}m", s / 60),
        3600..=86_399 => format!("{}h", s / 3600),
        _ => format!("{}d", s / 86_400),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn r(name: &str, status: Status) -> Record {
        Record { name: name.into(), status, ..Default::default() }
    }

    #[test]
    fn waiting_sessions_are_skipped_and_busy_ones_queued() {
        let c = Command::default();
        assert_eq!(plan(&r("a", Status::Waiting), &Command { force: true, ..c.clone() }), None);
        assert_eq!(plan(&r("a", Status::Idle), &c), Some("now"));
        assert!(plan(&r("a", Status::Working), &c).unwrap().contains("later"));
        assert!(plan(&r("a", Status::Background), &c).unwrap().contains("later"));
        assert_eq!(plan(&r("a", Status::Background), &Command { force: true, ..c }), Some("now"));
    }

    #[test]
    fn older_tabs_are_not_restarted_for_nothing() {
        let old = [r("a", Status::Idle)];
        let new = [Record { wrapper_version: "0.3.0".into(), ..old[0].clone() }];
        let mode = Command { mode: Some("auto".into()), ..Default::default() };
        assert!(too_old(&old, &mode).is_some() && too_old(&new, &mode).is_none());
        assert!(too_old(&old, &Command { model: Some("opus".into()), ..Default::default() }).is_none());
    }

    #[test]
    fn an_unknown_name_stops_the_whole_command() {
        let all = vec![r("a", Status::Idle), r("b", Status::Idle)];
        assert!(pick(all.clone(), &["a".into(), "typo".into()]).is_err());
        assert_eq!(pick(all.clone(), &["B".into()]).unwrap().len(), 1);
        assert_eq!(pick(all, &[]).unwrap().len(), 2);
    }
}
