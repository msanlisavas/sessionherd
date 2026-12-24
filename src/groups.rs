//! Groups that the person puts sessions in, and messages they send often.
use crate::{paths, record};
use serde::{de::DeserializeOwned, Serialize};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

const LONGEST: usize = 40;
const MOST_MESSAGES: usize = 50;

fn groups_file() -> PathBuf {
    paths::state().join("groups.json")
}

/// The group of each conversation that has one.
pub fn all() -> BTreeMap<String, String> {
    paths::read_json(&groups_file()).unwrap_or_default()
}

/// Changes a file of ours while nobody else does. One that cannot be read is not replaced by an empty one.
pub fn change<T: Default + Serialize + DeserializeOwned>(
    file: &Path,
    work: impl FnOnce(&mut T) -> Result<(), String>,
) -> Result<(), String> {
    record::locked("groups", || {
        let mut all = match paths::read_json(file) {
            Some(all) => all,
            None if file.exists() => return Err(format!("{} cannot be read", file.display())),
            None => T::default(),
        };
        work(&mut all)?;
        paths::write_json(file, &all).map_err(|e| e.to_string())
    })
    .map_err(|e| e.to_string())?
}

/// An empty name takes them out of their group.
pub fn put(sessions: &[String], name: &str) -> Result<String, String> {
    let name: String = paths::clean(&name.split_whitespace().collect::<Vec<_>>().join(" "));
    let name = name.trim_start_matches('@');
    if name.chars().count() > LONGEST {
        return Err(format!("a group's name has at most {LONGEST} letters"));
    }
    // The same group, however it is typed.
    let name =
        all().values().find(|g| g.to_lowercase() == name.to_lowercase()).cloned().unwrap_or(name.into());
    change(&groups_file(), |all: &mut BTreeMap<String, String>| {
        for id in sessions.iter().filter(|id| !id.is_empty()) {
            match name.is_empty() {
                true => drop(all.remove(id)),
                false => drop(all.insert(id.clone(), name.clone())),
            }
        }
        Ok(())
    })?;
    let who = if sessions.len() == 1 { "It is".into() } else { format!("{} sessions are", sessions.len()) };
    Ok(match name.is_empty() {
        true => format!("{who} in no group now"),
        false => format!("{who} in the group {name} now"),
    })
}

/// `/clear` gives a tab a new conversation, which stays in the group.
pub fn follow(old: &str, new: &str) {
    if let Some(name) = all().remove(old) {
        let _ = change(&groups_file(), |all: &mut BTreeMap<String, String>| {
            all.insert(new.into(), name);
            Ok(())
        });
    }
}

fn messages_file() -> PathBuf {
    paths::state().join("messages.json")
}

pub fn messages() -> Vec<String> {
    paths::read_json(&messages_file()).unwrap_or_default()
}

pub fn keep_message(text: &str, keep: bool) -> Result<String, String> {
    let text = text.trim();
    change(&messages_file(), |all: &mut Vec<String>| {
        all.retain(|m| m != text);
        if keep && text.is_empty() {
            return Err("write a message first".into());
        }
        if keep && all.len() >= MOST_MESSAGES {
            return Err(format!("{MOST_MESSAGES} messages are saved already"));
        }
        if keep {
            all.push(text.into());
        }
        Ok(())
    })?;
    Ok(if keep { "Saved. It is in the list of saved messages." } else { "Deleted" }.into())
}
