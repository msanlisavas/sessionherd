//! `sherd` without arguments. The arrows and Enter are enough for everything; the keys are shortcuts.
//! What it looks like is in `view.rs`.
use crate::{
    accounts, bulk, claude,
    closed::{self, Closed},
    deputy, install,
    pages::{Pages, Tab, Then},
    record::{self, Record, Status},
    repos::{self, Repo},
    terminal, update, view, web,
    wrapper::Command,
};
use crossterm::{
    cursor,
    event::{self, Event, KeyCode, KeyEventKind, KeyModifiers},
    execute, terminal as screen,
};
use std::{
    collections::HashSet,
    io::{self, stdout, IsTerminal},
    time::{Duration, Instant},
};

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Kind {
    Model,
    Effort,
    Message,
}

/// What the help page offers, in the order of `view::help`.
pub const HELP_ROWS: usize = 3;

const OTHER: &str = "other...";

impl Kind {
    /// What to choose from. A message is typed.
    pub fn options(self) -> &'static [&'static str] {
        match self {
            Kind::Model => &["opus", "sonnet", "haiku", "fable", OTHER],
            Kind::Effort => &["low", "medium", "high", "xhigh", "max"],
            Kind::Message => &[],
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Kind::Model => "Model",
            Kind::Effort => "Effort",
            Kind::Message => "Message",
        }
    }

    fn command(self, value: String) -> Command {
        let value = Some(value);
        match self {
            Kind::Model => Command { model: value, ..Default::default() },
            Kind::Effort => Command { effort: value, ..Default::default() },
            Kind::Message => Command { message: value, ..Default::default() },
        }
    }
}

/// What can be done with open sessions, in the order of the menu.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Action {
    Ask(Kind),
    Restart,
}

pub const ACTIONS: [Action; 4] =
    [Action::Ask(Kind::Message), Action::Ask(Kind::Model), Action::Ask(Kind::Effort), Action::Restart];

#[derive(Clone, Default, PartialEq, Debug)]
pub enum Mode {
    #[default]
    List,
    /// What to do with the open sessions in `acting`.
    Menu(usize),
    Pick(Kind, usize),
    Type(Kind, String),
    /// Looking for a repository: the text so far and the row the cursor is on.
    Find(String, usize),
    /// How to take in a session that was started without sherd.
    Outside(String),
    Help(usize),
    /// One of the other pages, which `pages` keeps.
    Page,
}

impl Mode {
    /// The next mode, and the value once there is one.
    fn key(self, code: KeyCode) -> (Mode, Option<(Kind, String)>) {
        if code == KeyCode::Esc {
            return (Mode::Menu(0), None);
        }
        match self {
            Mode::Pick(kind, at) => {
                let options = kind.options();
                let chosen = match code {
                    KeyCode::Up | KeyCode::Left => return (Mode::Pick(kind, at.saturating_sub(1)), None),
                    KeyCode::Down | KeyCode::Right | KeyCode::Tab => {
                        return (Mode::Pick(kind, (at + 1).min(options.len() - 1)), None)
                    }
                    KeyCode::Enter => options.get(at),
                    KeyCode::Char(c) => {
                        c.to_digit(10).and_then(|n| options.get((n as usize).wrapping_sub(1)))
                    }
                    _ => None,
                };
                match chosen {
                    Some(&OTHER) => (Mode::Type(kind, String::new()), None),
                    Some(value) => (Mode::List, Some((kind, value.to_string()))),
                    None => (Mode::Pick(kind, at), None),
                }
            }
            Mode::Type(kind, mut text) => {
                match code {
                    KeyCode::Char(c) => text.push(c),
                    KeyCode::Backspace => drop(text.pop()),
                    KeyCode::Enter => {
                        let text = text.trim().to_string();
                        return (Mode::List, (!text.is_empty()).then_some((kind, text)));
                    }
                    _ => {}
                }
                (Mode::Type(kind, text), None)
            }
            _ => (Mode::List, None),
        }
    }
}

/// What the cursor can be on.
#[derive(Clone)]
pub enum Row {
    /// Hooks are missing: nothing works before that.
    Setup,
    New,
    /// All interrupted sessions, or only those that were in the middle of something.
    Reopen {
        unfinished: bool,
    },
    Open(Record),
    Outside(claude::Live),
    Cut(Record),
    Closed(Record),
}

impl Row {
    /// Stays the same while the list changes around it.
    fn id(&self) -> String {
        match self {
            Row::Setup => "setup".into(),
            Row::New => "new".into(),
            Row::Reopen { unfinished } => format!("reopen {unfinished}"),
            Row::Open(r) | Row::Cut(r) | Row::Closed(r) => r.tab.clone(),
            Row::Outside(l) => format!("pid {}", l.pid),
        }
    }

    pub fn record(&self) -> Option<&Record> {
        match self {
            Row::Open(r) | Row::Cut(r) | Row::Closed(r) => Some(r),
            _ => None,
        }
    }
}

/// Why the screen closes. What follows needs the normal terminal.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Exit {
    Quit,
    /// Open the sessions in `opening`. True: and tell them to continue.
    Open(bool),
    Away,
    Back,
    /// To the account in `sign_in`.
    SignIn,
    Browser,
    Doctor,
    Setup,
}

#[derive(Default)]
struct Found {
    running: Vec<Record>,
    outside: Vec<claude::Live>,
    cut: Vec<Record>,
    closed: Vec<Record>,
}

#[derive(Default)]
pub struct App {
    reader: Closed,
    /// In the order of the screen.
    pub rows: Vec<Row>,
    pub cursor: usize,
    pub selected: HashSet<String>,
    pub mode: Mode,
    /// The open sessions that the menu is about.
    pub acting: Vec<Record>,
    opening: Vec<Record>,
    /// Read when the search starts.
    pub repos: Vec<Repo>,
    pub note: String,
    pub away: bool,
    pub not_set_up: bool,
    /// Conversations that Claude Code deletes within days.
    pub expiring: usize,
    /// A newer version of sherd.
    pub newer: Option<String>,
    pub pages: Pages,
    sign_in: String,
}

impl App {
    /// For the page in the browser, which shows the same rows.
    pub fn for_page() -> App {
        App { not_set_up: !install::hooked(), ..Default::default() }
    }

    pub fn load(&mut self) {
        self.away = deputy::active();
        let found = Found {
            cut: record::cut(),
            running: bulk::managed(),
            outside: bulk::unmanaged(&record::running()),
            closed: self.reader.list(closed::SHOWN),
        };
        self.expiring = self.reader.expiring;
        self.newer = update::available();
        self.arrange(found);
    }

    fn arrange(&mut self, found: Found) {
        let was = self.rows.get(self.cursor).map(Row::id);
        let (needing, others): (Vec<_>, Vec<_>) = found.running.into_iter().partition(bulk::needs_you);
        let unfinished = found.cut.iter().filter(|r| r.unfinished()).count();
        let mut rows = Vec::new();
        rows.extend(self.not_set_up.then_some(Row::Setup));
        rows.push(Row::New);
        rows.extend(needing.into_iter().chain(others).map(Row::Open));
        rows.extend(found.outside.into_iter().map(Row::Outside));
        if found.cut.len() > 1 {
            if (1..found.cut.len()).contains(&unfinished) {
                rows.push(Row::Reopen { unfinished: true });
            }
            rows.push(Row::Reopen { unfinished: false });
        }
        rows.extend(found.cut.into_iter().map(Row::Cut));
        rows.extend(found.closed.into_iter().map(Row::Closed));
        self.rows = rows;

        // The list changes by itself: the cursor stays with its session, not with its line.
        self.cursor = match was {
            Some(id) => self.rows.iter().position(|r| r.id() == id).unwrap_or(self.cursor),
            None => self.start(),
        }
        .min(self.rows.len() - 1);
        let tabs: HashSet<&str> = self.rows.iter().filter_map(Row::record).map(|r| r.tab.as_str()).collect();
        self.selected.retain(|t| tabs.contains(t.as_str()));
        if matches!(self.mode, Mode::Menu(_) | Mode::Pick(..) | Mode::Type(..)) {
            let open: Vec<Record> = self.open().cloned().collect();
            self.acting = std::mem::take(&mut self.acting)
                .into_iter()
                .filter_map(|a| open.iter().find(|r| r.tab == a.tab).cloned())
                .collect();
            if self.acting.is_empty() {
                self.mode = Mode::List;
                self.note = "That session was closed".into();
            }
        }
    }

    /// Where the cursor is at first: on what most likely has to be done.
    fn start(&self) -> usize {
        let first = |wanted: fn(&Row) -> bool| self.rows.iter().position(wanted);
        first(|r| matches!(r, Row::Setup))
            .or_else(|| first(|r| matches!(r, Row::Open(r) if bulk::needs_you(r))))
            .or_else(|| first(|r| matches!(r, Row::Reopen { unfinished: true })))
            .or_else(|| {
                let left = self.cut().any(Record::unfinished);
                left.then(|| first(|r| matches!(r, Row::Reopen { .. } | Row::Cut(_)))).flatten()
            })
            .or_else(|| first(|r| matches!(r, Row::Open(_))))
            .or_else(|| first(|r| matches!(r, Row::Reopen { .. } | Row::Cut(_))))
            .or_else(|| first(|r| matches!(r, Row::New)))
            .unwrap_or(0)
    }

    pub fn current(&self) -> Option<&Row> {
        self.rows.get(self.cursor)
    }

    pub fn open(&self) -> impl Iterator<Item = &Record> {
        self.rows.iter().filter_map(|r| if let Row::Open(r) = r { Some(r) } else { None })
    }

    pub fn cut(&self) -> impl Iterator<Item = &Record> {
        self.rows.iter().filter_map(|r| if let Row::Cut(r) = r { Some(r) } else { None })
    }

    /// Selected open sessions, else the one under the cursor.
    pub fn targets(&self) -> Vec<Record> {
        let chosen: Vec<Record> = self.open().filter(|r| self.selected.contains(&r.tab)).cloned().collect();
        match self.current() {
            Some(Row::Open(r)) if chosen.is_empty() => vec![r.clone()],
            _ => chosen,
        }
    }

    /// What Enter opens: selected interrupted and closed sessions, else what the cursor is on.
    pub fn to_open(&self) -> Vec<Record> {
        if let Some(Row::Reopen { unfinished }) = self.current() {
            return self.cut().filter(|r| !unfinished || r.unfinished()).cloned().collect();
        }
        let chosen: Vec<Record> = self
            .rows
            .iter()
            .filter_map(|r| if let Row::Cut(r) | Row::Closed(r) = r { Some(r) } else { None })
            .filter(|r| self.selected.contains(&r.tab))
            .cloned()
            .collect();
        match self.current() {
            Some(Row::Cut(r) | Row::Closed(r)) if chosen.is_empty() => vec![r.clone()],
            _ => chosen,
        }
    }

    /// Opens tabs while the screen stays.
    fn open_here(&mut self, carry_on: bool) -> io::Result<()> {
        self.note = "Opening...".into();
        view::draw(self)?;
        let opening = std::mem::take(&mut self.opening);
        self.selected.retain(|t| !opening.iter().any(|r| r.tab == *t));
        self.note = bulk::open_tabs(opening, carry_on);
        // Keys pressed meanwhile were not meant for the list as it is now.
        while event::poll(Duration::ZERO)? {
            event::read()?;
        }
        Ok(())
    }

    fn send(&mut self, command: Command) {
        self.note = bulk::send_to(&std::mem::take(&mut self.acting), &command);
        self.selected.clear();
        self.mode = Mode::List;
    }

    fn act(&mut self, action: Action) {
        let same = |of: fn(&Record) -> &Option<String>, kind: Kind| {
            let now = self.acting.first().and_then(|r| of(r).clone()).unwrap_or_default();
            Mode::Pick(kind, kind.options().iter().position(|o| now.contains(o)).unwrap_or(0))
        };
        self.mode = match action {
            Action::Restart => return self.send(Command::default()),
            Action::Ask(Kind::Message) => Mode::Type(Kind::Message, String::new()),
            Action::Ask(Kind::Model) => same(|r| &r.model, Kind::Model),
            // "high" is also in "xhigh".
            Action::Ask(Kind::Effort) => {
                let now = self.acting.first().and_then(|r| r.effort.clone());
                let at = Kind::Effort.options().iter().position(|o| Some(*o) == now.as_deref());
                Mode::Pick(Kind::Effort, at.unwrap_or(0))
            }
        };
    }

    /// An open question would be lost, so there is nothing to do but answer it.
    pub fn locked(&self) -> bool {
        self.acting.iter().all(|r| r.status == Status::Waiting)
    }

    fn menu_key(&mut self, code: KeyCode, at: usize) {
        if code == KeyCode::Esc || (self.locked() && code == KeyCode::Enter) {
            self.mode = Mode::List;
            return;
        }
        if self.locked() {
            return;
        }
        match code {
            KeyCode::Up | KeyCode::Char('k') => self.mode = Mode::Menu(at.saturating_sub(1)),
            KeyCode::Down | KeyCode::Char('j') => self.mode = Mode::Menu((at + 1).min(ACTIONS.len() - 1)),
            KeyCode::Enter => self.act(ACTIONS[at.min(ACTIONS.len() - 1)]),
            KeyCode::Char(c) => {
                if let Some(action) = shortcut(c) {
                    self.act(action);
                }
            }
            _ => {}
        }
    }

    fn help_key(&mut self, code: KeyCode, at: usize) -> Option<Exit> {
        match code {
            KeyCode::Up | KeyCode::Char('k') => self.mode = Mode::Help(at.saturating_sub(1)),
            KeyCode::Down | KeyCode::Char('j') => self.mode = Mode::Help((at + 1).min(HELP_ROWS - 1)),
            KeyCode::Enter => {
                return Some(match at {
                    0 => self.away_or_back(),
                    1 => Exit::Browser,
                    _ => Exit::Doctor,
                });
            }
            KeyCode::Char('q') => return Some(Exit::Quit),
            KeyCode::Esc | KeyCode::Char('?') => self.mode = Mode::List,
            _ => {}
        }
        None
    }

    pub fn tab(&self) -> Tab {
        match self.mode {
            Mode::Help(_) => Tab::Help,
            Mode::Page => self.pages.tab,
            _ => Tab::Sessions,
        }
    }

    fn go(&mut self, tab: Tab) {
        self.mode = match tab {
            Tab::Sessions => Mode::List,
            Tab::Help => Mode::Help(0),
            tab => {
                self.pages.open(tab);
                Mode::Page
            }
        };
    }

    fn page_key(&mut self, code: KeyCode) -> Option<Exit> {
        if self.pages.typing().is_none() {
            match code {
                KeyCode::Char('q') => return Some(Exit::Quit),
                KeyCode::Char('?') => {
                    self.go(Tab::Help);
                    return None;
                }
                _ => {}
            }
        }
        match self.pages.key(code) {
            Then::Stay => {}
            Then::Say(note) => self.note = note,
            Then::Leave => self.go(Tab::Sessions),
            Then::SignIn(name) => {
                self.sign_in = name;
                return Some(Exit::SignIn);
            }
        }
        None
    }

    fn away_or_back(&self) -> Exit {
        if self.away {
            Exit::Back
        } else {
            Exit::Away
        }
    }

    fn find_key(&mut self, code: KeyCode, mut text: String, mut at: usize) -> Option<Exit> {
        match code {
            KeyCode::Esc => {
                self.mode = Mode::List;
                return None;
            }
            KeyCode::Up => at = at.saturating_sub(1),
            KeyCode::Down => at = (at + 1).min(repos::search(&self.repos, &text).len().saturating_sub(1)),
            KeyCode::Char(c) => (text, at) = (text + c.encode_utf8(&mut [0; 4]), 0),
            KeyCode::Backspace => {
                text.pop();
                at = 0;
            }
            KeyCode::Enter | KeyCode::Tab => {
                if let Some(repo) = repos::search(&self.repos, &text).get(at) {
                    let record = if code == KeyCode::Enter {
                        repos::new_session(repo).map_err(|e| e.to_string())
                    } else {
                        repos::last_session(repo)
                    };
                    match record {
                        Ok(r) => {
                            self.opening = vec![r];
                            self.mode = Mode::List;
                            return Some(Exit::Open(false));
                        }
                        Err(e) => self.note = e,
                    }
                }
            }
            _ => {}
        }
        self.mode = Mode::Find(text, at);
        None
    }

    fn find(&mut self) {
        self.repos = repos::all();
        self.mode = Mode::Find(String::new(), 0);
    }

    fn enter(&mut self) -> Option<Exit> {
        match self.current()?.clone() {
            Row::Setup => return Some(Exit::Setup),
            Row::New => self.find(),
            Row::Open(_) => {
                self.acting = self.targets();
                self.mode = Mode::Menu(0);
            }
            Row::Outside(l) => self.mode = Mode::Outside(view::outside_name(&l)),
            Row::Reopen { .. } | Row::Cut(_) | Row::Closed(_) => {
                self.opening = self.to_open();
                return Some(Exit::Open(false));
            }
        }
        None
    }

    /// Some to close the screen.
    fn key(&mut self, code: KeyCode) -> Option<Exit> {
        self.note.clear();
        let by = match code {
            KeyCode::Right | KeyCode::Tab => 1,
            KeyCode::Left | KeyCode::BackTab => -1,
            _ => 0,
        };
        let on_tab = matches!(self.mode, Mode::List | Mode::Help(_) | Mode::Page);
        if by != 0 && on_tab && (self.mode != Mode::Page || self.pages.typing().is_none()) {
            let (now, next) = (self.tab(), self.tab().next(by));
            if now != next {
                self.go(next);
            }
            return None;
        }
        match self.mode.clone() {
            Mode::Page => return self.page_key(code),
            Mode::List => return self.list_key(code),
            Mode::Find(text, at) => return self.find_key(code, text, at),
            Mode::Help(at) => return self.help_key(code, at),
            Mode::Menu(at) => self.menu_key(code, at),
            Mode::Outside(_) => {
                if matches!(code, KeyCode::Esc | KeyCode::Enter | KeyCode::Char('q')) {
                    self.mode = Mode::List;
                }
            }
            mode => {
                let (mode, value) = mode.key(code);
                self.mode = mode;
                if let Some((kind, value)) = value {
                    self.send(kind.command(value));
                }
            }
        }
        None
    }

    fn list_key(&mut self, code: KeyCode) -> Option<Exit> {
        match code {
            KeyCode::Char('q') => return Some(Exit::Quit),
            KeyCode::Esc if self.selected.is_empty() => self.note = "Press q to quit".into(),
            KeyCode::Esc => self.selected.clear(),
            KeyCode::Enter => return self.enter(),
            KeyCode::Char('c') => {
                self.opening = self.to_open();
                if !self.opening.is_empty() {
                    return Some(Exit::Open(true));
                }
                self.note = "Move to an interrupted session first".into();
            }
            KeyCode::Char('n') => self.find(),
            KeyCode::Char('w') => return Some(self.away_or_back()),
            KeyCode::Char('b') => return Some(Exit::Browser),
            KeyCode::Char('?') => self.mode = Mode::Help(0),
            KeyCode::Up | KeyCode::Char('k') => self.cursor = self.cursor.saturating_sub(1),
            KeyCode::Down | KeyCode::Char('j') => {
                self.cursor = (self.cursor + 1).min(self.rows.len().saturating_sub(1))
            }
            KeyCode::Home => self.cursor = 0,
            KeyCode::End => self.cursor = self.rows.len().saturating_sub(1),
            KeyCode::Char(' ') => match self.current().and_then(Row::record).map(|r| r.tab.clone()) {
                Some(tab) => {
                    if !self.selected.remove(&tab) {
                        self.selected.insert(tab);
                    }
                }
                None => self.note = "Only sessions can be selected".into(),
            },
            KeyCode::Char('a') => {
                let all: HashSet<String> = self.open().map(|r| r.tab.clone()).collect();
                if all.iter().all(|t| self.selected.contains(t)) {
                    self.selected.retain(|t| !all.contains(t));
                } else {
                    self.selected.extend(all);
                }
            }
            KeyCode::Char('d') => {
                if let Some(Row::Cut(r)) = self.current() {
                    let kept =
                        format!("Removed from this list. The conversation is kept: {}", r.resume_command());
                    record::remove(&r.tab);
                    self.note = kept;
                }
            }
            KeyCode::Char(c) => {
                if let Some(action) = shortcut(c) {
                    self.acting = self.targets();
                    if self.acting.is_empty() {
                        self.note = "Move to an open session first, or press a to select all of them".into();
                    } else if self.locked() {
                        self.mode = Mode::Menu(0);
                    } else {
                        self.act(action);
                    }
                }
            }
            _ => {}
        }
        None
    }
}

fn shortcut(c: char) -> Option<Action> {
    ACTIONS.into_iter().find(|a| key_of(*a) == c)
}

pub fn key_of(action: Action) -> char {
    match action {
        Action::Ask(Kind::Message) => 's',
        Action::Ask(Kind::Model) => 'm',
        Action::Ask(Kind::Effort) => 'e',
        Action::Restart => 'r',
    }
}

pub fn run() -> i32 {
    if !stdout().is_terminal() || !io::stdin().is_terminal() {
        return bulk::status(false);
    }
    std::thread::spawn(update::check);
    let mut app = App::for_page();
    loop {
        let result = screen::enable_raw_mode()
            .and_then(|_| execute!(stdout(), screen::EnterAlternateScreen, cursor::Hide))
            .and_then(|_| events(&mut app));
        let _ = execute!(stdout(), cursor::Show, screen::LeaveAlternateScreen);
        let _ = screen::disable_raw_mode();
        match result {
            Ok(Exit::Quit) => return 0,
            // Only without a terminal to open tabs in: the commands to type have to stay readable.
            Ok(Exit::Open(carry_on)) => {
                let opening = std::mem::take(&mut app.opening);
                bulk::adopt_and_open(opening, carry_on, &mut |line| println!("{line}"));
                return 0;
            }
            Ok(Exit::Away) => return deputy::away(None, None),
            Ok(Exit::Back) => drop(deputy::back()),
            Ok(Exit::SignIn) => {
                if let Err(e) = accounts::sign_in(&app.sign_in) {
                    eprintln!("sherd: {e}");
                }
                app.go(Tab::Accounts);
            }
            Ok(Exit::Browser) => {
                web::open();
                continue;
            }
            Ok(Exit::Doctor) => drop(install::doctor()),
            Ok(Exit::Setup) => {
                install::install(false, false);
                app.not_set_up = !install::hooked();
            }
            Err(e) => {
                eprintln!("sherd: {e}");
                return 1;
            }
        }
        println!("\nPress Enter to go back to sherd.");
        if !io::stdin().read_line(&mut String::new()).is_ok_and(|n| n > 0) {
            return 0;
        }
    }
}

/// The next key press, if one comes in time.
fn press(wait: Duration) -> io::Result<Option<event::KeyEvent>> {
    let end = Instant::now() + wait;
    while event::poll(end.saturating_duration_since(Instant::now()))? {
        match event::read()? {
            Event::Key(key) if key.kind != KeyEventKind::Release => return Ok(Some(key)),
            Event::Resize(..) => return Ok(None),
            _ => {}
        }
    }
    Ok(None)
}

fn events(app: &mut App) -> io::Result<Exit> {
    let mut next = None;
    // About one per second.
    let mut quiet = 0;
    loop {
        let key = match next.take() {
            Some(key) => key,
            None => {
                app.load();
                app.pages.take();
                view::draw(app)?;
                let wait = if app.pages.is_loading() { 60 } else { 1000 };
                match press(Duration::from_millis(wait))? {
                    Some(key) => key,
                    None => {
                        quiet += (wait == 1000) as u32;
                        if quiet == 8 {
                            app.note.clear();
                        }
                        continue;
                    }
                }
            }
        };
        quiet = 0;
        if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('c') {
            return Ok(Exit::Quit);
        }
        let text = match &mut app.mode {
            Mode::Type(_, text) => Some(text),
            Mode::Page => app.pages.typing(),
            _ => None,
        };
        if let (Some(text), KeyCode::Enter) = (text, key.code) {
            // Nobody types this fast: it is a line break in pasted text, not the end of the input.
            next = press(Duration::from_millis(30))?;
            if next.is_some() {
                text.push('\n');
                continue;
            }
        }
        match app.key(key.code) {
            Some(Exit::Open(carry_on)) if terminal::detect() != terminal::Terminal::None => {
                app.open_here(carry_on)?
            }
            Some(exit) => return Ok(exit),
            None => {}
        }
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;

    fn press_all(mut mode: Mode, keys: &[KeyCode]) -> (Mode, Option<(Kind, String)>) {
        let mut value = None;
        for &code in keys {
            (mode, value) = mode.key(code);
        }
        (mode, value)
    }

    fn record(tab: &str) -> Record {
        Record { tab: tab.into(), name: tab.into(), cwd: format!("/w/{tab}"), ..Default::default() }
    }

    fn list(tabs: &[&str]) -> Vec<Record> {
        tabs.iter().map(|t| record(t)).collect()
    }

    /// Two open sessions, of which one asks, two interrupted and two closed ones.
    pub fn example() -> App {
        let mut app = App::default();
        let asks = Record { status: Status::Waiting, question: Some("Delete it?".into()), ..record("asks") };
        let busy = Record { status: Status::Working, ..record("cut-busy") };
        app.arrange(Found {
            running: vec![record("run"), asks],
            cut: vec![busy, record("cut-done")],
            closed: list(&["c1", "c2"]),
            ..Default::default()
        });
        app
    }

    fn go(app: &mut App, id: &str) {
        app.cursor = app.rows.iter().position(|r| r.id() == id).unwrap();
    }

    fn opened(app: &mut App, id: &str) -> Vec<String> {
        go(app, id);
        assert_eq!(app.key(KeyCode::Enter), Some(Exit::Open(false)));
        std::mem::take(&mut app.opening).into_iter().map(|r| r.tab).collect()
    }

    #[test]
    fn enter_does_what_the_row_says() {
        let mut app = example();
        assert_eq!(app.current().unwrap().id(), "asks", "starts at what needs the user");
        assert_eq!(opened(&mut app, "reopen true"), ["cut-busy"]);
        assert_eq!(opened(&mut app, "reopen false"), ["cut-busy", "cut-done"]);
        assert_eq!(opened(&mut app, "c2"), ["c2"]);
        app.selected.extend(["c1".to_string(), "cut-done".to_string()]);
        assert_eq!(opened(&mut app, "c2"), ["cut-done", "c1"], "the selected ones");
        go(&mut app, "run");
        assert_eq!(app.key(KeyCode::Enter), None);
        assert_eq!((&app.mode, app.acting[0].tab.as_str()), (&Mode::Menu(0), "run"));
        app.key(KeyCode::Down);
        app.key(KeyCode::Enter);
        assert_eq!(app.mode, Mode::Pick(Kind::Model, 0));
        app.key(KeyCode::Esc);
        app.key(KeyCode::Esc);
        assert_eq!(app.mode, Mode::List);
        app.key(KeyCode::Esc);
        assert!(app.selected.is_empty());
        assert_eq!(app.key(KeyCode::Esc), None, "never quits by one Esc too many");
    }

    #[test]
    fn an_open_question_can_only_be_read() {
        let mut app = example();
        app.key(KeyCode::Char('m'));
        assert_eq!(app.mode, Mode::Menu(0));
        app.key(KeyCode::Char('r'));
        assert_eq!(app.mode, Mode::Menu(0));
        app.key(KeyCode::Enter);
        assert_eq!(app.mode, Mode::List);
    }

    #[test]
    fn the_cursor_and_the_menu_stay_with_their_session() {
        let mut app = example();
        go(&mut app, "run");
        app.key(KeyCode::Enter);
        let asks = Record { asking: true, ..record("run") };
        app.arrange(Found { running: vec![record("new"), asks], ..Default::default() });
        assert_eq!((app.current().unwrap().id().as_str(), app.cursor), ("run", 1));
        assert!(app.acting[0].asking, "up to date");
        app.arrange(Found { running: vec![record("new")], ..Default::default() });
        assert_eq!(app.mode, Mode::List, "never acts on another session");
    }

    #[test]
    fn it_starts_at_what_is_most_likely_next() {
        let mut app = App { not_set_up: true, ..Default::default() };
        app.arrange(Found::default());
        assert_eq!(app.key(KeyCode::Enter), Some(Exit::Setup));
        let mut app = App::default();
        app.arrange(Found::default());
        assert!(matches!(app.current(), Some(Row::New)));
        let starts = |running: &[&str], cut: Vec<Record>| {
            let mut app = App::default();
            app.arrange(Found { running: list(running), cut, ..Default::default() });
            app.current().unwrap().id()
        };
        let busy = Record { status: Status::Working, ..record("busy") };
        assert_eq!(starts(&["run"], vec![busy.clone(), busy]), "reopen false", "after a power cut");
        assert_eq!(starts(&["run"], list(&["a", "b"])), "run", "finished ones are not urgent");
        assert_eq!(starts(&[], list(&["a", "b"])), "reopen false");
    }

    #[test]
    fn a_repository_is_found_by_typing() {
        let repo = |path: &str| Repo { path: path.into(), used: 0 };
        let mut app =
            App { repos: vec![repo("/w/shop"), repo("/w/blog"), repo("/w/jobs")], ..Default::default() };
        app.mode = Mode::Find(String::new(), 0);
        for code in [KeyCode::Down, KeyCode::Down, KeyCode::Down] {
            app.key(code);
        }
        assert_eq!(app.mode, Mode::Find("".into(), 2), "stops at the last one");
        for c in ['q', 'n', 'x'] {
            assert_eq!(app.key(KeyCode::Char(c)), None, "a letter, not a command");
        }
        assert_eq!(app.key(KeyCode::Enter), None, "nothing fits");
        assert_eq!(app.mode, Mode::Find("qnx".into(), 0));
        app.key(KeyCode::Backspace);
        assert_eq!(app.mode, Mode::Find("qn".into(), 0));
        app.key(KeyCode::Esc);
        assert_eq!(app.mode, Mode::List);
    }

    #[test]
    fn a_model_is_chosen_or_typed() {
        use KeyCode::*;
        let start = || Mode::Pick(Kind::Model, 0);
        let got = |value: &str| (Mode::List, Some((Kind::Model, value.to_string())));
        assert_eq!(press_all(start(), &[Enter]), got("opus"));
        assert_eq!(press_all(start(), &[Down, Down, Up, Enter]), got("sonnet"));
        assert_eq!(press_all(start(), &[Char('3')]), got("haiku"));
        assert_eq!(press_all(start(), &[Char('5'), Char('x'), Char('1'), Enter]), got("x1"));
        assert_eq!(press_all(start(), &[Char('9')]), (start(), None));
        assert_eq!(press_all(start(), &[Char('0')]), (start(), None));
        assert_eq!(press_all(start(), &[Down, Esc]), (Mode::Menu(0), None));
        assert_eq!(press_all(Mode::Type(Kind::Message, " ".into()), &[Enter]), (Mode::List, None));
    }
}
