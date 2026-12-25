//! The pages of the screen besides the sessions: usage, accounts, keys and history. `items` says once what
//! is on a page and what Enter does there; drawing and key presses both go by it.
use crate::{
    accounts,
    jobs::Job,
    keep, keys, paths,
    paths::short,
    repos::{self, Repo},
    usage, vault,
    view::{cell, wrap, Line, Page},
};
use crossterm::{event::KeyCode, style::Color};
use std::{
    path::Path,
    sync::mpsc::{channel, Receiver},
    thread,
};

#[derive(Clone, Copy, PartialEq, Debug, Default)]
pub enum Tab {
    #[default]
    Sessions,
    Usage,
    Accounts,
    Keys,
    History,
    Help,
}

pub const TABS: [Tab; 6] = [Tab::Sessions, Tab::Usage, Tab::Accounts, Tab::Keys, Tab::History, Tab::Help];

impl Tab {
    pub fn name(self) -> &'static str {
        match self {
            Tab::Sessions => "Sessions",
            Tab::Usage => "Usage",
            Tab::Accounts => "Accounts",
            Tab::Keys => "Keys",
            Tab::History => "History",
            Tab::Help => "Help",
        }
    }

    /// The tab that many places further on. It stops at both ends.
    pub fn next(self, by: isize) -> Tab {
        let at = TABS.iter().position(|t| *t == self).unwrap_or(0);
        TABS[at.saturating_add_signed(by).min(TABS.len() - 1)]
    }
}

/// A page behind one of the tabs.
#[derive(Clone, PartialEq)]
enum View {
    Account(String),
    /// What pays for this account.
    PayWith(String),
    /// Looking for a folder for this account: the text so far.
    Folder(String, String),
    AccountName(String),
    AccountPays(String),
    Key(String),
    /// The name of a new key, and the account that will pay with it.
    KeyName(String, Option<String>),
    KeyValue {
        name: String,
        account: Option<String>,
        text: String,
    },
    Sure {
        question: String,
        yes: String,
        job: Job,
    },
}

#[derive(Clone, PartialEq)]
enum Act {
    Go(View),
    Do(Job),
    /// Keep conversations for that many days. Asks first if that deletes some.
    Keep(u64),
    /// Between hours and days.
    Span,
    SignIn(String),
    Back,
}

// There are only a few of them at a time.
#[allow(clippy::large_enum_variant)]
enum Item {
    Text(Line),
    /// The line, what Enter does in words, and what it does.
    Choice(Line, String, Act),
}

enum Data {
    Usage(u64, Vec<usage::Shares>),
    Accounts(Vec<accounts::Overview>, Option<&'static str>, Vec<String>),
    Keys(Vec<keys::Overview>),
    History(Vec<keep::Kept>),
}

pub const HOURS: u64 = 5;
pub const WEEK: u64 = 7 * 24;

/// What a key press leads to outside of these pages.
#[derive(PartialEq, Debug)]
pub enum Then {
    Stay,
    Say(String),
    Leave,
    /// Needs the normal terminal.
    SignIn(String),
}

#[derive(Default)]
pub struct Pages {
    pub tab: Tab,
    stack: Vec<View>,
    at: usize,
    week: bool,
    /// For a folder of an account.
    repos: Vec<Repo>,
    usage: Option<(u64, Vec<usage::Shares>)>,
    accounts: Option<Vec<accounts::Overview>>,
    /// A credential that may pay although nobody chose that.
    overriding: Option<&'static str>,
    names: Vec<String>,
    keys: Option<Vec<keys::Overview>>,
    history: Option<Vec<keep::Kept>>,
    loading: Option<Receiver<Data>>,
}

fn dim(text: impl Into<String>) -> Item {
    Item::Text(Line::default().dim(text))
}

fn blank() -> Item {
    Item::Text(Line::default())
}

fn paragraph(text: &str, width: usize) -> impl Iterator<Item = Item> {
    wrap(text, width.saturating_sub(4)).into_iter().map(|l| dim(format!("   {l}")))
}

fn choice(name: impl Into<String>, hint: impl Into<String>, does: &str, act: Act) -> Item {
    let hint: String = hint.into();
    let line = Line::new(format!("{:<26}", name.into())).dim(hint);
    Item::Choice(line, does.into(), act)
}

fn plus(text: &str, does: &str, act: Act) -> Item {
    Item::Choice(Line::default().part(Color::Cyan, true, format!("+ {text}")), does.into(), act)
}

/// `████████░░░░░░░░`
fn bar(share: f64, width: usize) -> (String, String) {
    let full = ((share / 100.0 * width as f64).round() as usize).clamp((share > 0.0) as usize, width);
    ("█".repeat(full), "░".repeat(width - full))
}

fn pays(a: &accounts::Overview) -> String {
    match (a.pays, &a.key) {
        (Some("subscription"), _) => "pays with its subscription".into(),
        (Some(_), Some(key)) => format!("pays with the key {key}"),
        (Some(_), None) => "pays with ANTHROPIC_API_KEY".into(),
        (None, _) => "not decided what pays".into(),
    }
}

impl Pages {
    pub fn open(&mut self, tab: Tab) {
        (self.tab, self.at) = (tab, 0);
        self.stack.clear();
        self.load();
    }

    /// Reads in the background: a week of conversations takes a moment, and so does a keychain.
    fn load(&mut self) {
        let (send, receive) = channel();
        let (tab, hours) = (self.tab, self.hours());
        thread::spawn(move || {
            let data = match tab {
                Tab::Usage => Data::Usage(hours, usage::overview(hours)),
                Tab::Accounts => Data::Accounts(accounts::overview(), accounts::undecided(), vault::names()),
                Tab::Keys => Data::Keys(keys::overview()),
                _ => Data::History(keep::overview()),
            };
            let _ = send.send(data);
        });
        self.loading = Some(receive);
    }

    pub fn is_loading(&self) -> bool {
        self.loading.is_some()
    }

    /// Takes what was read meanwhile.
    pub fn take(&mut self) {
        let Some(data) = self.loading.as_ref().and_then(|l| l.try_recv().ok()) else { return };
        self.loading = None;
        self.set(data);
    }

    fn set(&mut self, data: Data) {
        match data {
            Data::Usage(hours, all) => self.usage = Some((hours, all)),
            Data::Accounts(all, overriding, names) => {
                (self.accounts, self.overriding, self.names) = (Some(all), overriding, names)
            }
            Data::Keys(all) => self.keys = Some(all),
            Data::History(all) => self.history = Some(all),
        }
        let gone = |v: &View| match v {
            View::Account(name) => self.account(name).is_none(),
            View::Key(name) => self.key_named(name).is_none(),
            _ => false,
        };
        if let Some(at) = self.stack.iter().position(gone) {
            self.stack.truncate(at);
        }
        self.at = self.at.min(self.choices().len().saturating_sub(1));
    }

    fn hours(&self) -> u64 {
        if self.week {
            WEEK
        } else {
            HOURS
        }
    }

    fn account(&self, name: &str) -> Option<&accounts::Overview> {
        self.accounts.iter().flatten().find(|a| a.name == name)
    }

    fn key_named(&self, name: &str) -> Option<&keys::Overview> {
        self.keys.iter().flatten().find(|k| k.name == name)
    }

    /// Letters are text here and not shortcuts.
    pub fn typing(&mut self) -> Option<&mut String> {
        match self.stack.last_mut()? {
            View::Folder(_, text) | View::AccountName(text) | View::KeyName(text, _) => Some(text),
            View::KeyValue { text, .. } => Some(text),
            _ => None,
        }
    }

    // ---- What is on the page ----

    /// The heading of a page behind a tab, and its lines.
    fn items(&self, width: usize) -> (String, Vec<Item>) {
        match self.stack.last() {
            Some(view) => self.view(view, width),
            None => {
                let items = match self.tab {
                    Tab::Usage => self.usage_page(width),
                    Tab::Accounts => self.accounts_page(width),
                    Tab::Keys => self.keys_page(width),
                    _ => self.history_page(width),
                };
                (String::new(), items.unwrap_or_else(|| vec![dim("   Reading...")]))
            }
        }
    }

    fn usage_page(&self, width: usize) -> Option<Vec<Item>> {
        let (hours, all) = self.usage.as_ref().filter(|(hours, _)| *hours == self.hours())?;
        let (span, other) = match *hours {
            WEEK => ("the last 7 days", "the last 5 hours"),
            _ => ("the last 5 hours", "the last 7 days"),
        };
        let does = format!("Enter: show {other}");
        let title = Line::default().part(Color::Reset, true, "What used your limit in ").part(
            Color::Cyan,
            true,
            span,
        );
        let mut out = vec![Item::Choice(title, does.clone(), Act::Span), blank()];
        if all.is_empty() {
            out.push(dim("   No session used anything."));
        }
        let long = (width / 5).clamp(6, 20);
        for a in all {
            if all.len() > 1 {
                out.push(Item::Text(Line::default().part(Color::Reset, true, format!(" {}", a.account))));
            }
            let row = |share: f64, name: String, name_color: Color| {
                let (full, rest) = bar(share, long);
                Line::new(format!("{}  ", usage::percent(share)))
                    .part(Color::Cyan, false, full)
                    .dim(rest + "  ")
                    .part(name_color, name_color == Color::Reset, name)
            };
            let room = width.saturating_sub(long + 13);
            for s in a.sessions.iter().take(10) {
                let name = short(&format!("{} · {}", s.folder, s.title), room);
                out.push(Item::Choice(row(s.share, name, Color::Reset), does.clone(), Act::Span));
                let state = if s.open { "open now, " } else { "" };
                let why = short(&format!("{state}{}, {}", s.model, s.why), room);
                out.push(dim(format!("{:w$}{why}", "", w = long + 11)));
            }
            let mut rest = |count: usize, share: f64, what: &str| {
                if count > 0 {
                    let line = row(share, short(&format!("{count} {what}"), room), Color::DarkGrey);
                    out.push(Item::Choice(line, does.clone(), Act::Span));
                }
            };
            let others = a.sessions.get(10..).unwrap_or_default();
            rest(others.len(), others.iter().map(|s| s.share).sum(), "other sessions");
            rest(a.scripts, a.scripts_share, "without a name, such as claude -p in scripts");
            out.push(blank());
        }
        if all.iter().any(|a| a.long) {
            out.extend(paragraph(usage::TO_USE_LESS, width));
            out.push(blank());
        }
        out.extend(paragraph(usage::ESTIMATE, width));
        Some(out)
    }

    fn accounts_page(&self, width: usize) -> Option<Vec<Item>> {
        let mut out = Vec::new();
        for a in self.accounts.as_ref()? {
            let line = Line::default()
                .part(Color::Reset, true, cell(&a.name, 14))
                .plain(cell(&pays(a), 34))
                .dim(short(a.login.as_deref().unwrap_or_default(), width.saturating_sub(53)));
            let does = format!("Enter: change the account {}", a.name);
            out.push(Item::Choice(line, does, Act::Go(View::Account(a.name.clone()))));
            for f in &a.folders {
                out.push(dim(format!("     {f}")));
            }
            if a.folders.is_empty() {
                let none = if a.name == "default" { "every other folder" } else { "no folder yet" };
                out.push(dim(format!("     {none}")));
            }
            out.push(blank());
        }
        let act = Act::Go(View::AccountName(String::new()));
        out.push(plus("Add an account", "Enter: add another Claude account", act));
        out.push(blank());
        if let Some(name) = self.overriding {
            let text = format!("▲ {name} is set on this computer. Claude Code may use it instead of a subscription, and claude -p always does. Choose what pays for each account.");
            for line in wrap(&text, width.saturating_sub(4)) {
                out.push(Item::Text(Line::default().part(Color::Yellow, false, format!("   {line}"))));
            }
            out.push(blank());
        }
        out.extend(paragraph("An account is used in its folders and everything below them. Conversations that exist already stay with the account they were made with.", width));
        Some(out)
    }

    fn keys_page(&self, width: usize) -> Option<Vec<Item>> {
        let mut out = Vec::new();
        for k in self.keys.as_ref()? {
            let what = match (&k.error, k.projects.len()) {
                (Some(e), _) => format!("▲ {e}"),
                (None, 0) => "not used by any project yet".into(),
                (None, _) => k.projects.iter().map(|p| keys::place_name(p)).collect::<Vec<_>>().join(", "),
            };
            let line = Line::default()
                .part(Color::Reset, true, cell(&k.name, 28))
                .dim(short(&what, width.saturating_sub(33)));
            out.push(Item::Choice(
                line,
                format!("Enter: change {}", k.name),
                Act::Go(View::Key(k.name.clone())),
            ));
        }
        if !out.is_empty() {
            out.push(blank());
        }
        let act = Act::Go(View::KeyName(String::new(), None));
        out.push(plus("Save a key", "Enter: save an API key, password or passphrase", act));
        out.push(blank());
        out.extend(paragraph("Claude uses these by name and does not see them. Your operating system encrypts them. Each project has to ask you once before it can use one.", width));
        Some(out)
    }

    fn history_page(&self, width: usize) -> Option<Vec<Item>> {
        let all = self.history.as_ref()?;
        let mut out = Vec::new();
        for k in all {
            if all.len() > 1 {
                out.push(Item::Text(Line::default().part(Color::Reset, true, format!("   {}", k.account))));
            }
            let of = if k.undecided { ", the default of Claude Code" } else { "" };
            out.push(Item::Text(
                Line::new("   Conversations are kept for ")
                    .part(Color::Cyan, true, keep::named(k.days))
                    .plain(of),
            ));
            out.push(dim(format!("   They take {:.1} GB now", k.bytes as f64 / 1e9)));
            if !k.soon.is_empty() {
                out.push(blank());
                out.push(Item::Text(Line::default().part(
                    Color::Yellow,
                    true,
                    format!("   ▲ Deleted within a week: {}", k.soon.len()),
                )));
                for title in k.soon.iter().take(8) {
                    out.push(dim(format!("     {}", short(title, width.saturating_sub(6)))));
                }
            }
            out.push(blank());
        }
        out.push(Item::Text(Line::default().part(Color::Reset, true, " Keep them for")));
        for days in [30, 90, 365, 3650] {
            let now = if all.iter().all(|k| k.days == days) { "now" } else { "" };
            let does = format!("Enter: keep conversations for {}", keep::named(days));
            out.push(choice(keep::named(days), now, &does, Act::Keep(days)));
        }
        out.push(blank());
        out.extend(paragraph("Counted from when a conversation was last used. Claude Code deletes older ones when it starts, and you can no longer reopen them.", width));
        Some(out)
    }

    fn view(&self, view: &View, width: usize) -> (String, Vec<Item>) {
        let mut out = Vec::new();
        let typed = |text: &str| Item::Text(Line::default().part(Color::Reset, true, format!("   {text}_")));
        let title = match view {
            View::Account(name) => {
                let Some(a) = self.account(name) else { return (name.clone(), out) };
                let act = Act::Go(View::PayWith(name.clone()));
                out.push(choice("Choose what pays", pays(a), "Enter: subscription or API key", act));
                if name != "default" {
                    let act = Act::Go(View::Folder(name.clone(), String::new()));
                    let hint = "projects that use this account";
                    out.push(choice("Add a folder", hint, "Enter: choose a folder", act));
                    let act = Act::SignIn(name.clone());
                    let hint = a.login.clone().unwrap_or_else(|| "opens your browser".into());
                    out.push(choice("Sign in", hint, "Enter: sign in to this account", act));
                    for f in &a.folders {
                        let job = Job::Use { account: "default".into(), folder: f.clone() };
                        let does = "Enter: use the default account there again";
                        out.push(choice("Take away a folder", f, does, Act::Do(job)));
                    }
                    let sure = View::Sure {
                        question: format!(
                            "Remove the account {name} from sherd? Its login and conversations stay in {}.",
                            a.dir
                        ),
                        yes: "Remove it".into(),
                        job: Job::RemoveAccount { name: name.clone() },
                    };
                    out.push(choice("Remove this account", "", "Enter: asks first", Act::Go(sure)));
                    out.push(blank());
                    out.extend(paragraph(&format!("Kept in {}. Settings, skills and CLAUDE.md of your default account do not apply to it.", a.dir), width));
                }
                format!("Account {name}")
            }
            View::PayWith(name) => {
                let now = self.account(name).map(|a| (a.pays, a.key.clone())).unwrap_or_default();
                let mark = |how, key: Option<&String>| {
                    if now == (Some(how), key.cloned()) {
                        "now"
                    } else {
                        ""
                    }
                };
                let job = |how: &str, key: Option<&String>| {
                    Act::Do(Job::Pays { account: name.clone(), how: how.into(), key: key.cloned() })
                };
                let does = "Enter: pay with this";
                out.push(choice(
                    "Its subscription",
                    mark("subscription", None),
                    does,
                    job("subscription", None),
                ));
                out.push(choice("ANTHROPIC_API_KEY", mark("api-key", None), does, job("api-key", None)));
                for key in &self.names {
                    let hint = Some(mark("api-key", Some(key))).filter(|m| !m.is_empty());
                    out.push(choice(key, hint.unwrap_or("saved key"), does, job("api-key", Some(key))));
                }
                let act = Act::Go(View::KeyName(String::new(), Some(name.clone())));
                out.push(plus("Another API key", "Enter: save a key for this account", act));
                out.push(blank());
                out.extend(paragraph("With a subscription, Claude Code does not get ANTHROPIC_API_KEY, but Bash commands still do. A saved key is only for Claude Code: Bash commands do not get it, PowerShell commands can see it.", width));
                format!("What pays for the account {name}?")
            }
            View::Folder(name, text) => {
                out.push(typed(text));
                out.push(blank());
                let mut offer = |path: &Path| {
                    let folder = path.to_string_lossy().into_owned();
                    let line = Line::default()
                        .part(Color::Reset, true, cell(&crate::record::folder_of(&folder), 26) + "  ")
                        .dim(short(&paths::with_tilde(&folder), width.saturating_sub(32)));
                    let job = Job::Use { account: name.clone(), folder };
                    let does = format!("Enter: use {name} there and in everything below");
                    out.push(Item::Choice(line, does, Act::Do(job)));
                };
                let path = repos::tidy(text.trim());
                if path.is_absolute() && path.is_dir() {
                    offer(&path);
                }
                repos::search(&self.repos, text).into_iter().take(30).for_each(|r| offer(&r.path));
                format!("Which folder uses {name}? Type to search, or a whole path")
            }
            View::AccountName(text) => {
                out.push(typed(text));
                out.push(blank());
                out.extend(paragraph("For example work. Letters, digits, - and _.", width));
                "A name for the new account".into()
            }
            View::AccountPays(name) => {
                let job = |api_key| Act::Do(Job::AddAccount { name: name.clone(), api_key });
                let does = "Enter: add the account";
                out.push(choice("A subscription", "you sign in to it next", does, job(false)));
                out.push(choice("An API key", "nothing to sign in to", does, job(true)));
                format!("What pays for {name}?")
            }
            View::Key(name) => {
                let Some(k) = self.key_named(name) else { return (name.clone(), out) };
                let act = Act::Go(View::KeyValue { name: name.clone(), account: None, text: String::new() });
                out.push(choice(
                    "Replace it",
                    "projects keep their permission",
                    "Enter: type a new value",
                    act,
                ));
                for p in &k.projects {
                    let job = Job::Disallow { name: name.clone(), project: p.clone() };
                    let does = "Enter: it has to ask you again";
                    out.push(choice("Take away permission", keys::place_name(p), does, Act::Do(job)));
                }
                let sure = View::Sure {
                    question: format!("Delete {name}? It cannot be brought back."),
                    yes: "Delete it".into(),
                    job: Job::RemoveKey { name: name.clone() },
                };
                out.push(choice("Delete it", "", "Enter: asks first", Act::Go(sure)));
                if !k.hidden && k.error.is_none() {
                    out.push(blank());
                    out.extend(paragraph(
                        "This is a setting and not a secret, so commands may show it.",
                        width,
                    ));
                }
                format!("Key {name}")
            }
            View::KeyName(text, _) => {
                out.push(typed(text));
                out.push(blank());
                out.extend(paragraph("For example STRIPE_KEY, or shop/DATABASE_URL to keep those of a project together. You type the key itself next.", width));
                "A name for the key".into()
            }
            View::KeyValue { name, text, .. } => {
                let count = text.chars().count();
                let dots = "•".repeat(count.min(width.saturating_sub(24)));
                out.push(typed(&dots));
                out.push(dim(format!("   {count} character{}", if count == 1 { "" } else { "s" })));
                out.push(blank());
                out.extend(paragraph(
                    "Paste it here. It is encrypted on this computer and never shown again.",
                    width,
                ));
                format!("The value of {name}")
            }
            View::Sure { question, yes, job } => {
                out.push(choice("No, go back", "", "Enter: change nothing", Act::Back));
                out.push(choice(yes, "", &format!("Enter: {}", yes.to_lowercase()), Act::Do(job.clone())));
                question.clone()
            }
        };
        (title, out)
    }

    fn choices(&self) -> Vec<(String, Act)> {
        let one = |i| if let Item::Choice(_, does, act) = i { Some((does, act)) } else { None };
        self.items(80).1.into_iter().filter_map(one).collect()
    }

    /// Fills the page below the tabs.
    pub fn draw(&self, page: &mut Page, width: usize) {
        let (title, items) = self.items(width);
        if !title.is_empty() {
            for line in wrap(&title, width.saturating_sub(2)) {
                page.head.push(Line::default().part(Color::Cyan, true, format!(" {line}")));
            }
            page.head.push(Line::default());
        }
        let mut does = match self.stack.last() {
            Some(View::KeyValue { .. }) => "Enter: save it".to_string(),
            Some(View::AccountName(_) | View::KeyName(..)) => "Enter: next".into(),
            _ => String::new(),
        };
        let mut n = 0;
        for item in items {
            match item {
                Item::Text(line) => page.body.push(line),
                Item::Choice(line, enter, _) => {
                    if n == self.at {
                        does = enter;
                    }
                    page.choice(n == self.at, line);
                    n += 1;
                }
            }
        }
        let keys = match (self.stack.is_empty(), n) {
            (true, _) => "↑↓: move   ←→: other pages   q: quit",
            (false, 0) => "Esc: back",
            (false, _) => "↑↓: move   Esc: back",
        };
        page.keys = [does, keys.into()];
    }

    // ---- Keys ----

    pub fn key(&mut self, code: KeyCode) -> Then {
        let choices = self.choices();
        match code {
            KeyCode::Up => self.at = self.at.saturating_sub(1),
            KeyCode::Down => self.at = (self.at + 1).min(choices.len().saturating_sub(1)),
            KeyCode::Home => self.at = 0,
            KeyCode::End => self.at = choices.len().saturating_sub(1),
            KeyCode::Esc => {
                if self.stack.pop().is_none() {
                    return Then::Leave;
                }
                self.at = 0;
            }
            KeyCode::Enter => {
                return match choices.into_iter().nth(self.at) {
                    Some((_, act)) => self.act(act),
                    None => self.typed(),
                }
            }
            code => {
                let Some(text) = self.typing() else { return Then::Stay };
                match code {
                    KeyCode::Char(c) => text.push(c),
                    KeyCode::Backspace => drop(text.pop()),
                    _ => return Then::Stay,
                }
                self.at = 0;
            }
        }
        Then::Stay
    }

    fn go(&mut self, view: View) {
        if matches!(view, View::Folder(..)) {
            self.repos = repos::all();
        }
        self.stack.push(view);
        self.at = 0;
    }

    fn act(&mut self, act: Act) -> Then {
        match act {
            Act::Go(view) => self.go(view),
            Act::Back => {
                self.stack.pop();
                self.at = 0;
            }
            Act::Span => {
                self.week = !self.week;
                self.at = 0;
                self.load();
            }
            Act::SignIn(name) => return Then::SignIn(name),
            Act::Do(job) => return self.run(job),
            Act::Keep(days) => match keep::would_delete(days) {
                0 => return self.run(Job::Keep { days }),
                lost => self.go(View::Sure {
                    question: format!(
                        "Claude Code would delete {lost} conversations the next time it starts. Go on?"
                    ),
                    yes: "Delete them".into(),
                    job: Job::Keep { days },
                }),
            },
        }
        Then::Stay
    }

    /// Enter after typing.
    fn typed(&mut self) -> Then {
        let Some(view) = self.stack.last().cloned() else { return Then::Stay };
        match view {
            View::AccountName(text) => match accounts::check_new(text.trim()) {
                Ok(()) => self.go(View::AccountPays(text.trim().into())),
                Err(e) => return Then::Say(e),
            },
            View::KeyName(text, account) => {
                let name = text.trim().to_string();
                if !vault::valid(&name) {
                    return Then::Say("Use letters, digits and _ . - / for the name of a key".into());
                }
                if vault::names().contains(&name) {
                    return Then::Say(format!("There is a key {name} already. Choose it from the list"));
                }
                self.go(View::KeyValue { name, account, text: String::new() });
            }
            View::KeyValue { name, account, text } => {
                return self.run(Job::SaveKey {
                    name,
                    value: text,
                    passphrase: None,
                    projects: None,
                    account,
                })
            }
            _ => {}
        }
        Then::Stay
    }

    fn run(&mut self, job: Job) -> Then {
        let added = match &job {
            Job::AddAccount { name, .. } => Some(name.clone()),
            _ => None,
        };
        let note = match job.run() {
            Err(e) => return Then::Say(e),
            Ok(note) => note,
        };
        // Back to what it was about.
        self.stack.retain(|v| matches!(v, View::Account(_) | View::Key(_)));
        self.at = 0;
        if let Some(name) = added {
            // The next steps are on the page of the account.
            self.accounts
                .get_or_insert_default()
                .push(accounts::Overview { name: name.clone(), ..Default::default() });
            self.stack = vec![View::Account(name)];
        }
        self.load();
        Then::Say(note)
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use KeyCode::{Char, Down, End, Enter, Esc};

    fn words(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    /// With something on every page, and nothing read from the computer.
    pub fn example(tab: Tab) -> Pages {
        let mut pages = Pages { tab, ..Default::default() };
        let share = |share, folder: &str, title: &str, open, why: &str| usage::Share {
            id: String::new(),
            share,
            folder: folder.into(),
            title: title.into(),
            open,
            model: "opus-5-6".into(),
            why: why.into(),
        };
        let sessions = vec![
            share(60.0, "website", "Pricing page", true, "long conversation: 241k tokens at each step"),
            share(
                23.0,
                "billing-api",
                "Invoice rounding fix",
                true,
                "read from the start again after breaks",
            ),
            share(12.0, "shop", "Search", false, "86% by its subagents"),
        ];
        let account = "default account".into();
        let one = usage::Shares { account, sessions, scripts: 4, scripts_share: 5.0, long: true };
        pages.set(Data::Usage(HOURS, vec![one]));
        let work = accounts::Overview {
            name: "work".into(),
            dir: "~/.claude-work".into(),
            folders: words(&["~/code/firm", "~/code/tools"]),
            pays: Some("api-key"),
            key: Some("FIRM_KEY".into()),
            login: None,
        };
        let default = accounts::Overview {
            name: "default".into(),
            dir: "~/.claude".into(),
            login: Some("me@example.com".into()),
            ..Default::default()
        };
        let names = words(&["FIRM_KEY", "STRIPE_KEY"]);
        pages.set(Data::Accounts(vec![default, work], Some("ANTHROPIC_API_KEY"), names));
        let key = |name: &str, projects: &[&str]| keys::Overview {
            name: name.into(),
            projects: words(projects),
            hidden: true,
            ssh: false,
            error: None,
        };
        pages.set(Data::Keys(vec![key("FIRM_KEY", &["account:work"]), key("STRIPE_KEY", &["/w/shop"])]));
        let soon = words(&["shop · Old search", "blog · First post"]);
        let account = "default account".into();
        pages.set(Data::History(vec![keep::Kept {
            account,
            days: 30,
            undecided: true,
            bytes: 2_400_000_000,
            soon,
        }]));
        pages
    }

    fn open(tab: Tab, keys: &[KeyCode]) -> Pages {
        let mut pages = example(tab);
        for &k in keys {
            assert!(pages.key(k) == Then::Stay);
        }
        pages
    }

    fn act(pages: &Pages) -> Act {
        pages.choices().into_iter().nth(pages.at).unwrap().1
    }

    #[test]
    fn what_pays_is_chosen_with_the_arrows() {
        let mut p = open(Tab::Accounts, &[Down, Enter, Enter]);
        assert!(p.stack == [View::Account("work".into()), View::PayWith("work".into())]);
        p.key(Down);
        p.key(Down);
        p.key(Down);
        let job = Job::Pays { account: "work".into(), how: "api-key".into(), key: Some("STRIPE_KEY".into()) };
        assert!(act(&p) == Act::Do(job));
        p.key(Esc);
        p.key(Esc);
        assert!(p.key(Esc) == Then::Leave);
    }

    #[test]
    fn deleting_asks_and_begins_at_no() {
        let p = open(Tab::Keys, &[Down, Enter, End, Enter]);
        assert!(act(&p) == Act::Back);
        let p = open(Tab::Keys, &[Down, Enter, End, Enter, Down]);
        assert!(act(&p) == Act::Do(Job::RemoveKey { name: "STRIPE_KEY".into() }));
    }

    #[test]
    fn a_typed_key_is_never_on_the_screen() {
        let mut p = open(Tab::Keys, &[Enter, Enter]);
        assert!(p.typing().is_some());
        "secret-123".chars().for_each(|c| drop(p.key(Char(c))));
        let mut page = Page::default();
        p.draw(&mut page, 80);
        let all: String = page.head.iter().chain(&page.body).map(Line::text).collect();
        assert!(all.contains("10 characters") && !all.contains("secret"), "{all}");
    }

    #[test]
    fn what_is_gone_closes_its_page() {
        let mut p = open(Tab::Keys, &[Enter, End, Enter]);
        p.set(Data::Keys(Vec::new()));
        assert!(p.stack.is_empty() && p.at == 0);
    }

    #[test]
    fn bars_show_even_little() {
        assert_eq!(bar(0.4, 4).0, "█");
        assert_eq!(bar(100.0, 4), ("████".into(), String::new()));
    }
}
