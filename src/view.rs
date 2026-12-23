//! What the screen of `ui.rs` looks like. Every page says in words what it shows and what Enter does.
use crate::{
    bulk, claude, keep, limits,
    pages::TABS,
    paths,
    paths::{clean, short},
    record::{Record, Status},
    repos,
    ui::{key_of, Action, App, Kind, Mode, Row, ACTIONS, HELP_ROWS},
    update,
    wrapper::Command,
};
use crossterm::{
    cursor, queue,
    style::{Attribute, Color, Print, ResetColor, SetAttribute, SetForegroundColor},
    terminal as screen,
};
use std::io::{self, stdout, Write};

/// Wider lines are hard to follow.
const WIDEST: usize = 120;
const AGE: usize = 8;

#[derive(Default)]
pub struct Line {
    /// The cursor is on it.
    here: bool,
    parts: Vec<(Color, bool, String)>,
}

impl Line {
    pub fn new(text: impl Into<String>) -> Line {
        Line::default().plain(text)
    }

    pub fn part(mut self, color: Color, bold: bool, text: impl Into<String>) -> Line {
        self.parts.push((color, bold, text.into()));
        self
    }

    pub fn plain(self, text: impl Into<String>) -> Line {
        self.part(Color::Reset, false, text)
    }

    pub fn dim(self, text: impl Into<String>) -> Line {
        self.part(Color::DarkGrey, false, text)
    }

    pub fn text(&self) -> String {
        self.parts.iter().map(|p| p.2.as_str()).collect()
    }
}

#[derive(Default)]
pub struct Page {
    /// Stays in place while the rest scrolls.
    pub head: Vec<Line>,
    pub body: Vec<Line>,
    /// The line of `body` that has to be visible.
    at: usize,
    /// What Enter does here, then the other keys.
    pub keys: [String; 2],
}

impl Page {
    pub fn choice(&mut self, here: bool, line: Line) {
        if here {
            self.at = self.body.len();
        }
        let mut parts = vec![(Color::Reset, false, if here { " › " } else { "   " }.to_string())];
        parts.extend(line.parts);
        self.body.push(Line { here, parts });
    }

    fn paragraph(&mut self, text: &str, width: usize) {
        self.body
            .extend(wrap(text, width.saturating_sub(4)).into_iter().map(|l| Line::new(format!("   {l}"))));
    }
}

pub fn wrap(text: &str, width: usize) -> Vec<String> {
    let width = width.max(10);
    let mut out = Vec::new();
    for line in text.lines() {
        let mut now = String::new();
        for word in line.split_whitespace() {
            let mut word: Vec<char> = clean(word).chars().collect();
            if !now.is_empty() && now.chars().count() + 1 + word.len() > width {
                out.push(std::mem::take(&mut now));
            }
            while word.len() > width {
                out.push(word.drain(..width).collect());
            }
            if !now.is_empty() {
                now.push(' ');
            }
            now.extend(word);
        }
        out.push(now);
    }
    out
}

/// Cut or filled to exactly this width.
pub fn cell(text: &str, width: usize) -> String {
    format!("{:<width$}", short(text, width))
}

fn many(count: usize, what: &str) -> String {
    format!("{count} {what}{}", if count == 1 { "" } else { "s" })
}

fn ago(at: u64, suffix: &str) -> String {
    if at == 0 {
        return String::new();
    }
    bulk::age(at) + suffix
}

pub fn outside_name(l: &claude::Live) -> String {
    let r = Record { cwd: l.cwd.clone(), name: l.name.clone(), ..Default::default() };
    match r.name.is_empty() {
        true => r.folder(),
        false => format!("{} · {}", r.folder(), r.title()),
    }
}

/// What an open session is doing.
pub fn state(r: &Record) -> String {
    let quoted = |text: &str| format!("\"{}\"", short(text, 200));
    let queued = if Command::pending(&r.tab).is_some() { ", change queued" } else { "" };
    let state = match r.status {
        Status::Waiting => r.question.as_deref().map_or("asks for your permission or answer".into(), quoted),
        Status::Working => "working".into(),
        Status::Background => "running a background command".into(),
        Status::Idle if r.limit.is_some() => limits::label(r).unwrap_or_default(),
        Status::Idle if r.error.is_some() => {
            format!("stopped with an error: {}", r.error.as_deref().unwrap_or_default())
        }
        Status::Idle if r.asking => quoted(bulk::last_line(&r.last_message)),
        Status::Idle if r.left.is_some() => "reopened, not continued yet".into(),
        Status::Idle if !r.prompted => "ready for your first message".into(),
        Status::Idle => "finished".into(),
    };
    state + queued
}

/// One session: folder, title, state and time, in columns that fit the width.
fn session(app: &App, r: &Record, color: Color, state: &str, time: &str, width: usize) -> Line {
    let mut line = Line::default();
    let name = (width / 5).clamp(8, 22);
    let mut taken = 3 + 2 + name + 2 + 2 + 1 + AGE;
    if !app.selected.is_empty() {
        line = line.plain(if app.selected.contains(&r.tab) { "[x] " } else { "[ ] " });
        taken += 4;
    }
    let rest = width.saturating_sub(taken);
    let title = if state.is_empty() { rest } else { (rest * 2 / 5).min(36) };
    let (dot, dot_color) = match (r.status, color) {
        // Nothing runs there.
        _ if r.wrapper_pid == 0 || state.is_empty() => ("○ ", Color::DarkGrey),
        (_, Color::Reset) => ("● ", Color::DarkGrey),
        (_, color) => ("● ", color),
    };
    line.part(dot_color, false, dot)
        .part(Color::Reset, true, cell(&r.folder(), name) + "  ")
        .plain(cell(&bulk::titled(r), title) + "  ")
        .part(color, false, cell(state, rest - title))
        .dim(format!(" {time:>AGE$}"))
}

fn summary(app: &App) -> Line {
    let open: Vec<&Record> = app.open().collect();
    let needing = open.iter().filter(|r| bulk::needs_you(r)).count();
    let working = open.iter().filter(|r| r.status == Status::Working).count();
    let outside = app.rows.iter().filter(|r| matches!(r, Row::Outside(_))).count();
    let cut = app.cut().filter(|r| r.unfinished()).count();
    let warn = |text: String| Line::default().part(Color::Yellow, true, format!(" ▲ {text}"));
    if app.rows.iter().any(|r| matches!(r, Row::Setup)) {
        warn("Welcome. One step is missing: sherd is not connected to Claude Code yet.".into())
    } else if app.away {
        Line::default().part(
            Color::Cyan,
            true,
            " Away mode is on: the deputy answers for you. Press w when you are back.",
        )
    } else if needing > 0 {
        let verb = if needing == 1 { "is" } else { "are" };
        warn(format!("{} {verb} waiting for you", many(needing, "session")))
    } else if cut > 0 {
        let verb = if cut == 1 { "was" } else { "were" };
        warn(format!("{} {verb} interrupted before finishing. Reopen below.", many(cut, "session")))
    } else if working > 0 {
        Line::new(format!(" Nothing needs you. {} working.", many(working, "session")))
    } else if !open.is_empty() {
        Line::new(" Nothing needs you. All sessions have finished.")
    } else if outside > 0 {
        Line::new(" sherd keeps track of your Claude Code sessions. Those open now started without it.")
    } else if app.rows.len() > 1 {
        Line::new(" No session is open. Start one, or reopen one from the list.")
    } else {
        Line::new(" Welcome. sherd keeps track of your Claude Code sessions.")
    }
}

/// What Enter does on this row.
fn enter(app: &App) -> String {
    let which = |list: Vec<Record>| match list.as_slice() {
        [one] => one.folder(),
        list => format!("the {} selected", list.len()),
    };
    match app.current() {
        None => String::new(),
        Some(Row::Setup) => "Enter: connect sherd to Claude Code".into(),
        Some(Row::New) => "Enter: choose a repo and start a session there".into(),
        Some(Row::Open(_)) => {
            let targets = app.targets();
            match targets.as_slice() {
                [r] if r.status == Status::Waiting => format!("Enter: show the question of {}", r.folder()),
                [r] if r.asking => format!("Enter: read and answer {}", r.folder()),
                _ => format!("Enter: change model, send a message or restart {}", which(targets)),
            }
        }
        Some(Row::Outside(_)) => "Enter: how to add this session to sherd".into(),
        Some(Row::Reopen { .. }) => {
            let n = many(app.to_open().len(), "session");
            format!("Enter: reopen {n} in new tabs   c: and let them continue")
        }
        Some(Row::Cut(_)) => {
            format!("Enter: reopen {}   c: and let it continue   d: remove from list", which(app.to_open()))
        }
        Some(Row::Closed(_)) => format!("Enter: reopen {} in a new tab", which(app.to_open())),
    }
}

/// The names of all pages, with a mark under this one.
fn tabs(app: &App, width: usize) -> Vec<Line> {
    let now = app.tab();
    let all: usize = TABS.iter().map(|t| t.name().len() + 3).sum();
    let start = " sherd    ";
    let mut names = Line::default().part(Color::Cyan, true, start);
    let (mut before, mut under) = (start.len(), 0);
    let mut used = start.len();
    if width < start.len() + all {
        names = names.part(Color::Reset, true, now.name()).dim("   ←→ more");
        under = now.name().len();
        used += under + 10;
    } else {
        for tab in TABS {
            if tab == now {
                (before, under) = (used, tab.name().len());
                names = names.part(Color::Reset, true, tab.name());
            } else {
                names = names.dim(tab.name());
            }
            names = names.plain("   ");
            used += tab.name().len() + 3;
        }
    }
    let open = format!("{} open", app.open().count());
    if width > used + open.len() {
        names = names.dim(format!("{open:>w$}", w = width - used - 1));
    }
    let after = width.saturating_sub(before + under);
    let rule = Line::default().dim("─".repeat(before)).part(Color::Cyan, true, "━".repeat(under));
    vec![names, rule.dim("─".repeat(after))]
}

fn list(app: &App, width: usize) -> Page {
    let mut page = Page { head: tabs(app, width), ..Default::default() };
    page.head.extend([summary(app), Line::default()]);
    let known = app.rows.iter().any(|r| !matches!(r, Row::New | Row::Setup));

    let mut section = "";
    for (i, row) in app.rows.iter().enumerate() {
        let here = i == app.cursor;
        let (name, color, about) = match row {
            Row::Setup | Row::New => ("", Color::Reset, ""),
            Row::Open(r) if bulk::needs_you(r) => ("NEEDS YOU", Color::Yellow, ""),
            Row::Open(_) => ("OPEN NOW", Color::Green, ""),
            Row::Outside(_) => ("OPEN, BUT STARTED WITHOUT SHERD", Color::Reset, ""),
            Row::Reopen { .. } | Row::Cut(_) => {
                ("INTERRUPTED", Color::Red, "the computer or the tab was closed")
            }
            Row::Closed(_) => ("RECENTLY CLOSED", Color::Reset, ""),
        };
        if name != section {
            section = name;
            page.body.push(Line::default());
            page.body.push(Line::default().part(color, true, format!(" {name}")).dim(format!("   {about}")));
        }
        let line = match row {
            Row::Setup => {
                Line::default().part(Color::Yellow, true, "Set up sherd").dim("   takes a few seconds")
            }
            Row::New if known => Line::default()
                .part(Color::Cyan, true, "+ Start a new session")
                .dim("   in one of your repos"),
            Row::New => Line::default()
                .part(Color::Cyan, true, "+ Start your first session")
                .dim("   in one of your repos"),
            Row::Reopen { unfinished } => {
                let n = app.cut().filter(|r| !unfinished || r.unfinished()).count();
                let text = match unfinished {
                    true => format!("Reopen the {n} that had not finished"),
                    false => format!("Reopen all {n}"),
                };
                Line::default().part(Color::Cyan, true, text)
            }
            Row::Open(r) => {
                let color = match r.status {
                    _ if bulk::needs_you(r) => Color::Yellow,
                    Status::Working | Status::Background => Color::Green,
                    _ => Color::Reset,
                };
                session(app, r, color, &state(r), &ago(r.status_at, ""), width)
            }
            Row::Outside(l) => Line::default().dim(short(&outside_name(l), width.saturating_sub(4))),
            Row::Cut(r) => {
                session(app, r, Color::Reset, &bulk::cut_label(r), &ago(r.status_at, " ago"), width)
            }
            Row::Closed(r) => session(app, r, Color::Reset, "", &ago(r.status_at, " ago"), width),
        };
        page.choice(here, line);
    }
    if app.expiring > 0 {
        let what = many(app.expiring, "old conversation");
        page.body.push(Line::default());
        page.body.push(
            Line::default().dim(format!(
                "   Claude Code deletes {what} within {} days. To keep them: History",
                keep::SOON
            )),
        );
    }
    if let Some(newer) = &app.newer {
        page.body.push(Line::default());
        page.body
            .push(Line::default().dim(format!("   sherd {newer} is available. To install it: sherd update")));
    }
    if !known {
        page.body.push(Line::default());
        page.body.push(
            Line::default().dim("   Or type claude in any new terminal. The session will show up here."),
        );
    }
    let select = match app.selected.len() {
        0 => "Space: select several".into(),
        n => format!("{n} selected, Esc: clear"),
    };
    page.keys = [enter(app), format!("↑↓: move   ←→: other pages   {select}   q: quit")];
    page
}

/// Which sessions a page is about.
fn about(app: &App) -> String {
    match app.acting.as_slice() {
        [r] => format!("{} · {}", r.folder(), r.title()),
        list => format!(
            "{} sessions: {}",
            list.len(),
            list.iter().map(Record::folder).collect::<Vec<_>>().join(", ")
        ),
    }
}

fn titled(title: &str, width: usize) -> Page {
    let title = format!(" {}", short(title, width.saturating_sub(2)));
    Page { head: vec![Line::default().part(Color::Cyan, true, title), Line::default()], ..Default::default() }
}

fn menu(app: &App, at: usize, width: usize) -> Page {
    let mut page = titled(&about(app), width);
    let one = match app.acting.as_slice() {
        [r] => Some(r),
        _ => None,
    };
    if app.locked() {
        for r in &app.acting {
            page.paragraph(r.question.as_deref().unwrap_or("Asks for your permission or answer."), width);
            page.body.push(Line::default());
        }
        page.paragraph("Answer it in its own terminal tab. Until then sherd leaves the session alone, so the question is not lost.", width);
        page.keys = ["Enter: back".into(), String::new()];
        return page;
    }
    if let Some(r) = one.filter(|r| r.asking || r.error.is_some()) {
        let text = r.error.as_deref().unwrap_or(&r.last_message);
        let lines = wrap(text.trim(), width.saturating_sub(4));
        // The question is at the end.
        let from = lines.len().saturating_sub(8);
        if from > 0 {
            page.body.push(Line::default().dim("   ..."));
        }
        page.body.extend(lines.into_iter().skip(from).map(|l| Line::new(format!("   {l}"))));
        page.body.push(Line::default());
    }
    for (i, action) in ACTIONS.into_iter().enumerate() {
        let now = |value: &Option<String>| {
            value.as_ref().map_or(String::new(), |v| format!("now {}", short(v, 30)))
        };
        let (name, hint) = match action {
            Action::Ask(Kind::Message) if one.is_some_and(|r| r.asking) => ("Answer", String::new()),
            Action::Ask(Kind::Message) => ("Send a message", String::new()),
            Action::Ask(Kind::Model) => ("Change model", one.map_or(String::new(), |r| now(&r.model))),
            Action::Ask(Kind::Effort) => ("Change effort", one.map_or(String::new(), |r| now(&r.effort))),
            Action::Restart => ("Restart", "keeps the conversation".into()),
        };
        page.choice(i == at, Line::new(format!("{name:<18}")).dim(format!("{}   {hint}", key_of(action))));
    }
    page.body.push(Line::default());
    let busy =
        app.acting.iter().any(|r| bulk::plan(r, &Default::default()).is_some_and(|when| when != "now"));
    page.paragraph(COST, width);
    if busy {
        page.paragraph(
            "Busy sessions follow once they are done and you have not typed for 2 minutes.",
            width,
        );
    }
    page.keys = ["Enter: choose".into(), "↑↓: move   Esc: back".into()];
    page
}

const COST: &str = "The session restarts in its own tab for this and keeps its conversation. Text you typed there but did not send is lost.";

fn pick(app: &App, kind: Kind, at: usize, width: usize) -> Page {
    let mut page = titled(&format!("{} for {}", kind.name(), about(app)), width);
    for (i, option) in kind.options().iter().enumerate() {
        page.choice(i == at, Line::new(*option));
    }
    page.body.push(Line::default());
    page.paragraph(COST, width);
    page.keys = ["Enter: change it".into(), "↑↓: move   Esc: back".into()];
    page
}

fn typing(app: &App, kind: Kind, text: &str, width: usize) -> Page {
    let mut page = titled(&format!("{} for {}", kind.name(), about(app)), width);
    page.paragraph(&format!("{text}_"), width);
    page.at = page.body.len().saturating_sub(1);
    page.body.push(Line::default());
    page.paragraph(COST, width);
    page.keys =
        [if kind == Kind::Message { "Enter: send" } else { "Enter: change it" }.into(), "Esc: back".into()];
    page
}

fn find(app: &App, text: &str, at: usize, width: usize) -> Page {
    let mut page = titled("Start a session in which repo?", width);
    page.head.push(Line::new(" Type to search: ").part(Color::Reset, true, format!("{}_", clean(text))));
    page.head.push(Line::default());
    let found = repos::search(&app.repos, text);
    let name = 28.min(width / 3);
    let place = width.saturating_sub(3 + name + 2 + 1 + AGE);
    for (i, r) in found.iter().enumerate() {
        let line = Line::default()
            .part(Color::Reset, true, cell(&r.name(), name) + "  ")
            .plain(cell(&r.place(), place))
            .dim(format!(" {:>AGE$}", ago(r.used, " ago")));
        page.choice(i == at, line);
    }
    if app.repos.is_empty() {
        page.paragraph("No repos found yet. Tell sherd which folder they are in, by writing this", width);
        page.paragraph(&format!("into {}:", paths::config_file().display()), width);
        page.body.push(Line::default());
        page.paragraph("{\"repo_folders\": [\"~/code\"]}", width);
    } else if found.is_empty() {
        page.paragraph("No repo has that in its name.", width);
    }
    page.keys =
        ["Enter: new session   Tab: continue the last one there".into(), "↑↓: move   Esc: back".into()];
    page
}

fn outside(name: &str, width: usize) -> Page {
    let mut page = titled(name, width);
    page.paragraph(
        "This session was started without sherd, so sherd can see it but not restart or reopen it.",
        width,
    );
    page.body.push(Line::default());
    page.paragraph("To add it:", width);
    page.paragraph("1. Go to its tab and type /exit once it is done.", width);
    page.paragraph("2. Come back here. It is now under RECENTLY CLOSED.", width);
    page.paragraph("3. Press Enter on it. It opens again with the same conversation.", width);
    page.body.push(Line::default());
    page.paragraph("Sessions you start with claude in a new terminal are added by themselves.", width);
    page.keys = ["Enter: back".into(), String::new()];
    page
}

fn help(app: &App, at: usize, width: usize) -> Page {
    let mut page = Page { head: tabs(app, width), ..Default::default() };
    let away = match app.away {
        true => ("I am back", "ends away mode and shows what was answered"),
        false => ("Go away", "a Claude session answers the others while you are gone"),
    };
    let rows: [(&str, &str); HELP_ROWS] = [
        away,
        ("Open in the browser", "the same with buttons, and closes with the page"),
        ("Check the setup", "finds out what is wrong if something does not work"),
    ];
    for (i, (name, hint)) in rows.iter().enumerate() {
        page.choice(i == at, Line::new(format!("{name:<20}")).dim(*hint));
    }
    page.body.push(Line::default());
    page.body.push(Line::default().part(Color::Reset, true, " SHORTCUTS IN THE LIST"));
    for (key, what) in [
        ("n", "start a new session in a repo"),
        ("m  e", "change model, change effort"),
        ("s  r", "send a message, restart"),
        ("c", "reopen interrupted sessions and let them continue"),
        ("d", "remove an interrupted session from the list, the conversation is kept"),
        ("Space  a", "select one, select all open sessions"),
        ("w", "go away, or come back"),
        ("b", "open all of this in the browser"),
        ("←  →", "the other pages"),
        ("q", "quit; your sessions keep running"),
    ] {
        page.body.push(Line::default().part(Color::Reset, true, format!("   {key:<10}")).plain(what));
    }
    page.body.push(Line::default());
    page.paragraph(
        "Inside any Claude Code session you can also just ask: /sherd move everything to opus",
        width,
    );
    page.body.push(Line::default());
    page.body.push(Line::default().dim(format!("   sherd {}. To update: sherd update", update::HERE)));
    page.keys = ["Enter: choose".into(), "↑↓: move   ←→: other pages   q: quit".into()];
    page
}

fn page(app: &App, width: usize) -> Page {
    match &app.mode {
        Mode::List => list(app, width),
        Mode::Menu(at) => menu(app, *at, width),
        Mode::Pick(kind, at) => pick(app, *kind, *at, width),
        Mode::Type(kind, text) => typing(app, *kind, text, width),
        Mode::Find(text, at) => find(app, text, *at, width),
        Mode::Outside(name) => outside(name, width),
        Mode::Help(at) => help(app, *at, width),
        Mode::Page => {
            let mut page = Page { head: tabs(app, width), ..Default::default() };
            app.pages.draw(&mut page, width);
            page
        }
    }
}

/// The lines of the whole screen.
fn lines(app: &App, width: usize, height: usize) -> Vec<Line> {
    let mut page = page(app, width);
    // With little room everything scrolls.
    if height < 14 {
        page.at += page.head.len();
        page.head.append(&mut page.body);
        page.body = std::mem::take(&mut page.head);
    }
    let room = height.saturating_sub(page.head.len() + 3).max(1);
    let total = page.body.len();
    let skip = (page.at + 2).min(total).saturating_sub(room);
    let below = total.saturating_sub(skip + room);
    let mut out = page.head;
    let end = out.len() + room;
    out.extend(page.body.into_iter().skip(skip).take(room));
    out.resize_with(end, Line::default);
    let more = if below > 0 { format!(" ↓ {} below ", many(below, "more line")) } else { String::new() };
    let rule = "─".repeat(width.saturating_sub(1 + more.chars().count()));
    out.push(Line::default().dim(format!(" {more}{rule}")));
    let [enter, keys] = page.keys;
    out.push(match app.note.is_empty() {
        true => Line::default().part(Color::Reset, true, format!(" {enter}")),
        false => Line::default().part(Color::Cyan, true, format!(" {}", clean(&app.note))),
    });
    out.push(Line::default().dim(format!(" {keys}")));
    out
}

pub fn draw(app: &App) -> io::Result<()> {
    let (columns, height) = screen::size()?;
    // The last column stays free: writing there makes some terminals wrap.
    let width = (columns as usize).saturating_sub(1).min(WIDEST);
    let mut out = stdout().lock();
    queue!(out, screen::BeginSynchronizedUpdate)?;
    for (y, line) in lines(app, width, height as usize).into_iter().take(height as usize).enumerate() {
        queue!(out, cursor::MoveTo(0, y as u16), screen::Clear(screen::ClearType::CurrentLine))?;
        if line.here {
            // One color over the whole width, or the bar has holes.
            let text: String = line.text().chars().take(width).collect();
            queue!(out, SetAttribute(Attribute::Reverse), Print(format!("{text:<width$}")))?;
            queue!(out, SetAttribute(Attribute::Reset))?;
            continue;
        }
        let mut left = width;
        for (color, bold, text) in line.parts {
            let text: String = text.chars().take(left).collect();
            left -= text.chars().count();
            if bold {
                queue!(out, SetAttribute(Attribute::Bold))?;
            }
            queue!(out, SetForegroundColor(color), Print(text), ResetColor, SetAttribute(Attribute::Reset))?;
        }
    }
    queue!(out, screen::Clear(screen::ClearType::UntilNewLine), screen::EndSynchronizedUpdate)?;
    out.flush()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::tests::example;

    fn text(app: &App, width: usize, height: usize) -> String {
        lines(app, width, height).iter().map(|l| l.text().trim_end().to_string() + "\n").collect()
    }

    #[test]
    fn the_list_explains_itself() {
        let app = example();
        let all = text(&app, 79, 40);
        for wanted in [
            "1 session is waiting for you",
            "NEEDS YOU",
            "\"Delete it?\"",
            "OPEN NOW",
            "INTERRUPTED",
            "Reopen the 1 that had not finished",
            "Reopen all 2",
            "RECENTLY CLOSED",
            "Enter: show the question of asks",
        ] {
            assert!(all.contains(wanted), "{wanted} is missing in\n{all}");
        }
        assert!(!all.contains("[ ]"), "boxes only once something is selected");
        assert!(all.lines().all(|l| l.chars().count() <= 79), "{all}");
    }

    #[test]
    fn the_cursor_and_the_keys_are_visible_in_any_size() {
        let mut app = example();
        for (width, height) in [(20, 5), (40, 10), (80, 15), (200, 50)] {
            for cursor in 0..app.rows.len() {
                app.cursor = cursor;
                let all = lines(&app, width, height);
                assert_eq!(all.len(), height);
                assert_eq!(all.iter().filter(|l| l.here).count(), 1, "{width}x{height}, row {cursor}");
                assert!(all[height - 2].text().starts_with(" Enter: "));
            }
        }
    }

    #[test]
    fn every_page_fits_and_says_what_enter_does() {
        use crate::pages::{tests::example as pages, Tab};
        let mut app = example();
        app.mode = Mode::Page;
        for tab in [Tab::Usage, Tab::Accounts, Tab::Keys, Tab::History] {
            app.pages = pages(tab);
            for (width, height) in [(40, 10), (79, 24), (119, 45)] {
                let all = lines(&app, width, height);
                assert_eq!(all.len(), height);
                assert_eq!(all.iter().filter(|l| l.here).count(), 1, "{width}x{height} {}", tab.name());
                assert!(all[height - 2].text().starts_with(" Enter: "));
            }
            let all = text(&app, 79, 40);
            assert!(all.lines().all(|l| l.chars().count() <= 79), "{all}");
            println!("{all}");
        }
    }

    #[test]
    fn help_offers_everything_in_one_place() {
        let mut app = example();
        app.expiring = 2;
        assert!(text(&app, 100, 50).contains("deletes 2 old conversations within 3 days"));
        for at in 0..HELP_ROWS {
            app.mode = Mode::Help(at);
            assert_eq!(lines(&app, 80, 40).iter().filter(|l| l.here).count(), 1);
        }
        let all = text(&app, 80, 40);
        for wanted in ["Go away", "Check the setup", "Usage", "Accounts", "Keys", "History"] {
            assert!(all.contains(wanted), "{wanted} is missing in\n{all}");
        }
    }

    #[test]
    fn long_text_is_wrapped() {
        assert_eq!(
            wrap("one two three four\n\nabcdefghijkl", 10),
            ["one two", "three four", "", "abcdefghij", "kl"]
        );
    }
}
