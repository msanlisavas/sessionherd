//! What can be changed from a screen. The terminal pages and the browser page do the same things here, and
//! get one line back that says what happened.
use crate::{
    accounts,
    asks::{self, Reply},
    bulk, chat,
    closed::{self, Closed},
    deputy, flags, groups, install, keep, keys, limits, names, notes, paths, providers, record,
    record::Record,
    repos::{self, tidy, Repo},
    tasks, terminal, update,
    wrapper::Command,
};
use serde::Deserialize;
use std::sync::atomic::Ordering;

#[derive(Deserialize, Clone, PartialEq)]
#[serde(tag = "do", rename_all = "kebab-case", rename_all_fields = "camelCase")]
pub enum Job {
    /// Changes open sessions. Nothing but tabs restarts them.
    Send {
        tabs: Vec<String>,
        model: Option<String>,
        effort: Option<String>,
        /// The permission mode.
        mode: Option<String>,
        /// The account that goes on with the conversation.
        account: Option<String>,
        message: Option<String>,
        /// Interrupts what the session is doing. Otherwise a working session gets it after its current step.
        #[serde(default)]
        stop: bool,
        /// Does not wait until the keyboard was quiet for a while.
        #[serde(default)]
        now: bool,
    },
    /// Answers a permission prompt or question that is open.
    Answer {
        id: String,
        #[serde(flatten)]
        reply: Reply,
    },
    /// Forgets what a working session was going to get.
    Unsend {
        tab: String,
    },
    /// Puts something on the list of a session, which it does when it is done with the rest.
    AddTask {
        tab: String,
        text: String,
    },
    EditTask {
        tab: String,
        id: u64,
        text: String,
    },
    /// Puts a task somewhere else in the list, or takes it off.
    PlaceTask {
        tab: String,
        id: u64,
        to: Option<usize>,
    },
    /// The language that somebody speaks to the page, chosen when they first use the microphone.
    Voice {
        lang: String,
    },
    /// Notes belong to the project that the folder is in.
    AddNote {
        folder: String,
        text: String,
    },
    EditNote {
        folder: String,
        id: u64,
        text: String,
    },
    /// Without a place it is deleted.
    PlaceNote {
        folder: String,
        id: u64,
        to: Option<usize>,
    },
    /// Which project a folder is in, as the page shows it.
    Project {
        folder: String,
    },
    /// Claude got it.
    NoteUsed {
        folder: String,
        id: u64,
    },
    /// Keeps a message to send again, or forgets it.
    KeepMessage {
        text: String,
        keep: bool,
    },
    /// Puts conversations in a group, or takes them out if it has no name.
    Group {
        sessions: Vec<String>,
        name: String,
    },
    /// What happens when an account has used up its limit.
    AtLimit {
        how: String,
        #[serde(default)]
        accounts: Vec<String>,
    },
    /// A session that reached its limit does not go on by itself.
    Stay {
        tab: String,
    },
    /// Ends open sessions. Their conversations can be opened again.
    Close {
        tabs: Vec<String>,
    },
    /// Closes open sessions and opens them again in new tabs, which run this version of sherd.
    Renew {
        tabs: Vec<String>,
        carry_on: bool,
        #[serde(default)]
        mode: String,
    },
    /// Opens interrupted and closed sessions again.
    Open {
        tabs: Vec<String>,
        carry_on: bool,
        message: Option<String>,
    },
    /// Starts a session in a folder, or goes on with the last one there.
    New {
        folder: String,
        last: bool,
        model: Option<String>,
        effort: Option<String>,
        mode: Option<String>,
        message: Option<String>,
        /// Who answers instead of Claude. The last conversation stays with whoever it has.
        provider: Option<String>,
    },
    /// The key for a provider. Without a value the saved one may be used.
    ProviderKey {
        provider: String,
        value: String,
    },
    Rename {
        tab: String,
        name: String,
    },
    /// Takes an interrupted session off the list.
    Forget {
        tab: String,
    },
    AddAccount {
        name: String,
        api_key: bool,
    },
    RemoveAccount {
        name: String,
    },
    SignIn {
        name: String,
    },
    Pays {
        account: String,
        how: String,
        key: Option<String>,
    },
    Use {
        account: String,
        folder: String,
    },
    SaveKey {
        name: String,
        value: String,
        /// Of an SSH key that has one.
        passphrase: Option<String>,
        /// Who may use it. Without this, whoever could before.
        projects: Option<Vec<String>>,
        /// An account that pays with it from now on.
        account: Option<String>,
    },
    /// The lines of a .env file, as `group/NAME`.
    ImportKeys {
        group: String,
        text: String,
        projects: Option<Vec<String>>,
    },
    /// Exactly these projects may use the keys. `*` stands for all.
    KeyProjects {
        names: Vec<String>,
        projects: Vec<String>,
    },
    Disallow {
        name: String,
        project: String,
    },
    RemoveKey {
        name: String,
    },
    Keep {
        days: u64,
    },
    /// Installs the newest version of sherd.
    Update,
    /// The deputy answers, or stops doing so.
    Away {
        on: bool,
        rules: Option<String>,
    },
}

/// As the command line of Claude Code calls them.
pub const MODES: &[&str] = &["manual", "acceptEdits", "plan", "auto", "bypassPermissions"];

fn mode(name: Option<String>) -> Result<Option<String>, String> {
    match given(name) {
        Some(m) if !MODES.contains(&m.as_str()) => Err(format!("there is no permission mode {m}")),
        m => Ok(m),
    }
}

/// Text from a form: nothing if it is empty.
fn given(text: Option<String>) -> Option<String> {
    text.map(|t| t.trim().to_string()).filter(|t| !t.is_empty())
}

impl Job {
    pub fn run(self) -> Result<String, String> {
        install::QUIET.store(true, Ordering::Relaxed);
        let result = self.work();
        install::QUIET.store(false, Ordering::Relaxed);
        result
    }

    fn work(self) -> Result<String, String> {
        match self {
            Job::Send { tabs, model, effort, mode: to, account, message, stop, now } => {
                let account = given(account).map(|a| accounts::known(&a)).transpose()?;
                if let Some(account) = &account {
                    accounts::can_stand_in(account)?;
                }
                let command = Command {
                    model: given(model),
                    effort: given(effort),
                    mode: mode(to)?,
                    account,
                    message: given(message),
                    stop,
                    now,
                    ..Default::default()
                };
                let targets: Vec<Record> =
                    bulk::managed().into_iter().filter(|r| tabs.contains(&r.tab)).collect();
                if let Some(error) = bulk::too_old(&targets, &command) {
                    return Err(error);
                }
                match targets.is_empty() {
                    true => Err("that session was closed".into()),
                    false => Ok(bulk::send_to(&targets, &command)),
                }
            }
            Job::Answer { id, reply } => {
                mode(reply.mode.clone())?;
                asks::answer(&id, &reply)?;
                Ok(if reply.allow { "Answered. The session goes on." } else { "Told Claude not to." }.into())
            }
            Job::Unsend { tab } => {
                let waiting =
                    bulk::managed().iter().any(|r| r.tab == tab) && Command::pending(&tab).is_some();
                if !waiting {
                    return Err("the session has it already".into());
                }
                Command::discard(&tab);
                Ok("Taken back".into())
            }
            Job::AddTask { tab, text } => {
                let all = bulk::managed();
                let r = all.iter().find(|r| r.tab == tab).ok_or("that session was closed")?;
                tasks::add_to(r, &text)?;
                Ok("In the queue".into())
            }
            Job::EditTask { tab, id, text } => {
                tasks::edit(&tab, id, &text)?;
                Ok("Changed".into())
            }
            Job::PlaceTask { tab, id, to } => {
                tasks::place(&tab, id, to)?;
                Ok(if to.is_some() { "Moved" } else { "Taken off the queue" }.into())
            }
            Job::Voice { lang } => {
                let fits = (2..=20).contains(&lang.len())
                    && lang.chars().all(|c| c.is_ascii_alphanumeric() || c == '-');
                if !fits {
                    return Err(format!("{lang} is not a language"));
                }
                accounts::change(|config| {
                    config["voice"] = lang.into();
                    Ok(())
                })?;
                Ok("Saved".into())
            }
            Job::AddNote { folder, text } => notes::add(&folder, &text).map(|_| "Noted".into()),
            Job::EditNote { folder, id, text } => notes::edit(&folder, id, &text).map(|_| "Changed".into()),
            Job::PlaceNote { folder, id, to } => {
                notes::place(&folder, id, to)?;
                Ok(if to.is_some() { "Moved" } else { "Deleted" }.into())
            }
            Job::Project { folder } => Ok(notes::project(&folder).to_string()),
            Job::NoteUsed { folder, id } => notes::used(&folder, id).map(|_| "Sent".into()),
            Job::KeepMessage { text, keep } => groups::keep_message(&text, keep),
            Job::Group { sessions, name } => groups::put(&sessions, &name),
            Job::AtLimit { how, accounts } => limits::choose(&how, &accounts),
            Job::Stay { tab } => limits::stay(&tab),
            Job::Close { tabs } => {
                let quit = Command { quit: true, ..Default::default() };
                let mut all = bulk::managed();
                all.retain(|r| tabs.contains(&r.tab));
                let shells = terminal::shells(&all);
                all.retain(|r| quit.clone().send(&r.tab).is_ok());
                terminal::close_tabs(shells, || true);
                match all.len() {
                    0 => Err("that session was closed already".into()),
                    1 => Ok("Closed. You can reopen it from the list.".into()),
                    n => Ok(format!("Closed {n} sessions. You can reopen them from the list.")),
                }
            }
            Job::Renew { tabs, carry_on, mode: to } => {
                let to = mode(Some(to))?;
                let all = bulk::managed().into_iter().filter(|r| tabs.contains(&r.tab)).collect();
                bulk::renew(all, carry_on, to)
            }
            Job::Open { tabs, carry_on, message } => {
                let mut found = record::cut();
                found.extend(Closed::default().list(closed::SHOWN));
                found.retain(|r| tabs.contains(&r.tab));
                // Older ones than the list shows, from a search.
                let open = bulk::managed();
                for id in tabs.iter().filter(|t| flags::is_uuid(t)) {
                    let known = |all: &[Record]| all.iter().any(|r| r.session_id == *id);
                    if !known(&found) && !known(&open) {
                        found.extend(chat::file_of(id).and_then(|path| closed::describe(&path)));
                    }
                }
                if found.is_empty() {
                    return Err("that session is no longer in the list".into());
                }
                let message = given(message);
                let first = Command { message, ..Default::default() };
                if first.message.is_some() {
                    for r in &mut found {
                        if r.tab == r.session_id {
                            *r = closed::adopt(r.clone()).map_err(|e| e.to_string())?;
                        }
                        first.clone().send(&r.tab).map_err(|e| e.to_string())?;
                    }
                }
                Ok(bulk::open_tabs(found, carry_on))
            }
            Job::New { folder, last, model, effort, mode: to, message, provider } => {
                let repo = Repo { path: tidy(&folder), used: 0 };
                if !repo.path.is_absolute() || !repo.path.is_dir() {
                    return Err(format!("there is no folder {folder}"));
                }
                let record = match last {
                    true => repos::last_session(&repo)?,
                    false => repos::new_session(&repo, given(provider).as_deref())?,
                };
                // A session that is opened begins with what is queued for it.
                let first = Command {
                    model: given(model),
                    effort: given(effort),
                    mode: mode(to)?,
                    message: given(message),
                    ..Default::default()
                };
                if first != Command::default() {
                    first.send(&record.tab).map_err(|e| e.to_string())?;
                }
                Ok(bulk::open_tabs(vec![record], false))
            }
            Job::ProviderKey { provider, value } => providers::give_key(&provider, &value),
            Job::Rename { tab, name } => names::rename(&tab, &name),
            Job::Forget { tab } => {
                let cut = record::cut();
                let r = cut.iter().find(|r| r.tab == tab).ok_or("that session is not in the list")?;
                record::remove(&r.tab);
                Ok(format!("Removed from the list. The conversation is kept: {}", r.resume_command()))
            }
            Job::AddAccount { name, api_key } => {
                accounts::create(&name, api_key)?;
                Ok(match api_key {
                    true => format!("Added {name}. Now choose the folders that use it."),
                    false => format!("Added {name}. Now sign in to it and choose the folders that use it."),
                })
            }
            Job::RemoveAccount { name } => {
                let dir = accounts::detach(&name)?;
                Ok(format!("Removed {name}. Its login and conversations are still in {}", dir.display()))
            }
            Job::SignIn { name } => {
                accounts::place_of(&name)?;
                match name != "default" && terminal::popup(&["account", "login", &name]) {
                    true => Ok("Sign in in the window that opened.".into()),
                    false => Err(format!("no window could be opened. Type: sherd account login {name}")),
                }
            }
            Job::Pays { account, how, key } => {
                let key = given(key);
                if let Some(key) = &key {
                    keys::allow(key, &accounts::place_of(&account)?)?;
                }
                accounts::decide(&account, &how, key.as_deref())?;
                let what = match (&key, how.as_str()) {
                    (Some(key), _) => format!("the key {key}"),
                    (None, "subscription") => "its subscription".into(),
                    (None, _) => "ANTHROPIC_API_KEY".into(),
                };
                Ok(format!("{account} now pays with {what}. Open sessions change when they are restarted."))
            }
            Job::Use { account, folder } => {
                let outer = match account.as_str() {
                    "default" => accounts::give_back(&folder)?,
                    _ => accounts::give(&account, &tidy(&folder))?,
                };
                match outer {
                    Some(outer) => {
                        Err(format!("A folder around it belongs to {outer}, so this one still does too"))
                    }
                    None => Ok(format!(
                        "New sessions use the account {account} in {}",
                        paths::with_tilde(&folder)
                    )),
                }
            }
            Job::SaveKey { name, value, passphrase, projects, account } => {
                let place = account.as_deref().map(accounts::place_of).transpose()?;
                let shown = keys::save(&name, &value, passphrase.as_deref(), place.as_deref())?;
                if let Some(projects) = &projects {
                    keys::set_projects(&name, projects)?;
                }
                if let Some(account) = account {
                    return Job::Pays { account, how: "api-key".into(), key: Some(name) }.run();
                }
                Ok(match shown {
                    true => format!("Saved {name}. It is too short to be hidden if a command prints it."),
                    false if projects.is_some_and(|p| !p.is_empty()) => format!("Saved {name}"),
                    false => format!("Saved {name}. Each project asks you once before it uses it."),
                })
            }
            Job::ImportKeys { group, text, projects } => {
                let keys::Imported { hidden, shown, kept } = keys::import_env(&text, group.trim(), None)?;
                for variable in hidden.iter().chain(&shown).filter(|_| projects.is_some()) {
                    let name = format!("{}/{variable}", group.trim());
                    keys::set_projects(&name, projects.as_deref().unwrap_or_default())?;
                }
                let saved = hidden.len() + shown.len();
                let left =
                    if kept.is_empty() { String::new() } else { format!("Not saved: {}", kept.join(", ")) };
                match saved {
                    0 if kept.is_empty() => Err("the file has no lines like NAME=value".into()),
                    0 => Err(left),
                    n => {
                        Ok(format!("Saved {n} from the file as {}/. {left}", group.trim()).trim().to_string())
                    }
                }
            }
            Job::KeyProjects { names, projects } => {
                for name in &names {
                    keys::set_projects(name, &projects)?;
                }
                let what =
                    if let [name] = &names[..] { name.clone() } else { format!("{} keys", names.len()) };
                Ok(match projects.len() {
                    0 => format!("Each project asks you before it uses {what}"),
                    _ if projects.iter().any(|p| p == keys::EVERYWHERE) => {
                        format!("Every project may use {what}")
                    }
                    1 => format!("1 project may use {what}"),
                    n => format!("{n} projects may use {what}"),
                })
            }
            Job::Disallow { name, project } => {
                keys::disallow(&name, &project)?;
                Ok(format!("{} has to ask again before it uses {name}", keys::place_name(&project)))
            }
            Job::RemoveKey { name } => {
                crate::vault::remove(&name)?;
                Ok(format!("Deleted {name}"))
            }
            Job::Keep { days } => keep::choose(days),
            Job::Update => match update::update()? {
                Some(version) => Ok(format!("Updated to {version}")),
                None => Err(format!("{} is the newest version already", update::HERE)),
            },
            Job::Away { on: true, rules } => {
                if let Some(rules) = given(rules) {
                    paths::write_atomic(&deputy::rules_file(), &(rules + "\n")).map_err(|e| e.to_string())?;
                }
                if deputy::active() {
                    return Err("away mode is on already".into());
                }
                match terminal::popup(&["away"]) {
                    true => Ok("The deputy starts in a window of its own. Leave that open.".into()),
                    false => Err("no window could be opened. Type: sherd away".into()),
                }
            }
            Job::Away { on: false, .. } => Ok(deputy::end()),
        }
    }
}
