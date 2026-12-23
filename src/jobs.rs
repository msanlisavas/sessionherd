//! What can be changed from a screen. The terminal pages and the browser page do the same things here, and
//! get one line back that says what happened.
use crate::{
    accounts, bulk,
    closed::{self, Closed},
    install, keep, keys, paths, record,
    record::Record,
    repos::{self, tidy, Repo},
    terminal,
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
        message: Option<String>,
    },
    /// Opens interrupted and closed sessions again.
    Open {
        tabs: Vec<String>,
        carry_on: bool,
    },
    /// Starts a session in a folder, or goes on with the last one there.
    New {
        folder: String,
        last: bool,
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
        /// An account that pays with it from now on.
        account: Option<String>,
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
            Job::Send { tabs, model, effort, message } => {
                let command = Command {
                    model: given(model),
                    effort: given(effort),
                    message: given(message),
                    ..Default::default()
                };
                let targets: Vec<Record> =
                    bulk::managed().into_iter().filter(|r| tabs.contains(&r.tab)).collect();
                match targets.is_empty() {
                    true => Err("that session was closed".into()),
                    false => Ok(bulk::send_to(&targets, &command)),
                }
            }
            Job::Open { tabs, carry_on } => {
                let mut found = record::cut();
                found.extend(Closed::default().list(closed::SHOWN));
                found.retain(|r| tabs.contains(&r.tab));
                match found.is_empty() {
                    true => Err("that session is no longer in the list".into()),
                    false => Ok(bulk::open_tabs(found, carry_on)),
                }
            }
            Job::New { folder, last } => {
                let repo = Repo { path: tidy(&folder), used: 0 };
                if !repo.path.is_absolute() || !repo.path.is_dir() {
                    return Err(format!("there is no folder {folder}"));
                }
                let record = match last {
                    true => repos::last_session(&repo)?,
                    false => repos::new_session(&repo).map_err(|e| e.to_string())?,
                };
                Ok(bulk::open_tabs(vec![record], false))
            }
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
            Job::SaveKey { name, value, account } => {
                let place = account.as_deref().map(accounts::place_of).transpose()?;
                let shown = keys::save(&name, &value, place.as_deref())?;
                if let Some(account) = account {
                    return Job::Pays { account, how: "api-key".into(), key: Some(name) }.run();
                }
                Ok(match shown {
                    true => format!("Saved {name}. It is too short to be hidden if a command prints it."),
                    false => format!("Saved {name}. Each project asks you once before it uses it."),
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
        }
    }
}
