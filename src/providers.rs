//! Sessions of Claude Code that another company's model answers. Claude Code stays the program; it gets another
//! address, a key for it and the names of the models there. A session keeps its provider for good.
use crate::{accounts, keys, paths, vault};
use serde_json::{json, Value};
use std::{
    env,
    path::{Path, PathBuf},
    process::Command,
};

pub struct Provider {
    pub id: &'static str,
    pub name: &'static str,
    /// The saved key that pays. It is sent as a bearer token.
    pub key: &'static str,
    /// Stands where a key has the folder of a project. No account can have this name, because of the dot.
    place: &'static str,
    /// To choose from. The first is the one that a new session uses.
    pub models: &'static [&'static str],
    set: &'static [(&'static str, &'static str)],
}

/// From <https://api-docs.deepseek.com/quick_start/agent_integrations/claude_code/>. Without the effort level
/// that is recommended there: as a variable it would win over the one that the user chooses.
const ALL: &[Provider] = &[Provider {
    id: "deepseek",
    name: "DeepSeek",
    key: "DEEPSEEK_API_KEY",
    place: "account:deepseek.com",
    models: &["deepseek-flash[1m]", "deepseek-v4-pro[1m]"],
    set: &[
        ("ANTHROPIC_BASE_URL", "https://api.deepseek.com/anthropic"),
        ("ANTHROPIC_MODEL", "deepseek-flash[1m]"),
        ("ANTHROPIC_DEFAULT_OPUS_MODEL", "deepseek-flash[1m]"),
        ("ANTHROPIC_DEFAULT_SONNET_MODEL", "deepseek-flash[1m]"),
        ("ANTHROPIC_DEFAULT_FABLE_MODEL", "deepseek-flash[1m]"),
        ("ANTHROPIC_DEFAULT_HAIKU_MODEL", "deepseek-flash"),
        ("CLAUDE_CODE_SUBAGENT_MODEL", "deepseek-flash"),
        ("CLAUDE_CODE_AUTO_COMPACT_WINDOW", "786432"),
    ],
}];

/// Everything that decides where Claude Code sends a conversation, and to which model. What the user has set of
/// it is for Claude and must not reach a provider, nor the other way round.
const ROUTE: &[&str] = &[
    "ANTHROPIC_BASE_URL",
    "ANTHROPIC_CUSTOM_HEADERS",
    "ANTHROPIC_MODEL",
    "ANTHROPIC_SMALL_FAST_MODEL",
    "ANTHROPIC_DEFAULT_OPUS_MODEL",
    "ANTHROPIC_DEFAULT_SONNET_MODEL",
    "ANTHROPIC_DEFAULT_FABLE_MODEL",
    "ANTHROPIC_DEFAULT_HAIKU_MODEL",
    "CLAUDE_CODE_SUBAGENT_MODEL",
    "CLAUDE_CODE_AUTO_COMPACT_WINDOW",
    "CLAUDE_CODE_USE_BEDROCK",
    "CLAUDE_CODE_USE_VERTEX",
    "CLAUDE_CODE_USE_FOUNDRY",
];
/// In the settings of Claude Code these win over what sherd passes on.
const DECIDES: &[&str] = &[
    "ANTHROPIC_BASE_URL",
    "ANTHROPIC_AUTH_TOKEN",
    "ANTHROPIC_CUSTOM_HEADERS",
    "CLAUDE_CODE_USE_BEDROCK",
    "CLAUDE_CODE_USE_VERTEX",
    "CLAUDE_CODE_USE_FOUNDRY",
];
pub const TOKEN: &str = "ANTHROPIC_AUTH_TOKEN";
/// The provider of the session that this program runs in.
const VAR: &str = "SESSIONHERD_PROVIDER";

pub fn find(id: &str) -> Result<&'static Provider, String> {
    ALL.iter().find(|p| p.id.eq_ignore_ascii_case(id)).ok_or_else(|| {
        let known: Vec<&str> = ALL.iter().map(|p| p.id).collect();
        format!("there is no provider {}. Choose from: {}", paths::clean(id), known.join(", "))
    })
}

pub fn name_of(id: Option<&str>) -> Option<&'static str> {
    id.and_then(|id| find(id).ok()).map(|p| p.name)
}

/// The provider that a key is allowed for.
pub fn at(place: &str) -> Option<&'static Provider> {
    ALL.iter().find(|p| p.place == place)
}

/// Does the environment of this program belong to a session of a provider?
pub fn inside() -> Option<&'static Provider> {
    env::var(VAR).ok().and_then(|id| find(&id).ok())
}

/// What the pages always know.
pub fn shown() -> Vec<Value> {
    ALL.iter().map(|p| json!({"id": p.id, "name": p.name, "key": p.key, "models": p.models})).collect()
}

/// Which of them can be used. Reads keys, so it is only asked where one is chosen.
pub fn keys() -> Value {
    let saved = vault::names();
    ALL.iter()
        .map(|p| {
            let state = match keys::for_account(p.key, p.place) {
                Ok(_) => "ready",
                Err(_) if saved.iter().any(|n| n == p.key) => "ask",
                Err(_) => "none",
            };
            (p.id.to_string(), json!(state))
        })
        .collect::<serde_json::Map<_, _>>()
        .into()
}

/// A person gave the key, or allowed the one that is saved already.
pub fn give_key(id: &str, value: &str) -> Result<String, String> {
    let p = find(id)?;
    match value.trim() {
        "" => keys::allow(p.key, p.place)?,
        value => drop(keys::save(p.key, value, None, Some(p.place))?),
    }
    Ok(format!("Sessions with {} can use {}", p.name, p.key))
}

/// The same in a terminal. True if the key can be used now.
pub fn ask_for_key(id: &str) -> Result<bool, String> {
    let p = find(id)?;
    Ok(keys::permit(p.key, p.place)? == 0)
}

/// Would Claude Code really send the conversation to the provider?
pub fn check(id: &str, config_dir: Option<&str>, folder: &Path) -> Result<(), String> {
    let p = find(id)?;
    keys::for_account(p.key, p.place).map_err(|_| format!("{} needs a key: {}", p.name, p.key))?;
    let user = match config_dir {
        Some(dir) if !dir.is_empty() => PathBuf::from(dir),
        Some(_) => paths::user_home().join(".claude"),
        None => paths::claude(),
    };
    let project = folder.join(".claude");
    let files =
        [user.join("settings.json"), project.join("settings.json"), project.join("settings.local.json")];
    for file in files {
        let settings: Value = paths::read_json(&file).unwrap_or_default();
        if let Some(name) = DECIDES.iter().find(|n| !settings["env"][**n].is_null()) {
            let file = paths::with_tilde(&file.to_string_lossy());
            return Err(format!("{name} in {file} would win over {}. Remove it there first", p.name));
        }
    }
    Ok(())
}

/// Gives a program the account of a session and the provider that answers it. Without a provider it is Claude,
/// also when a session of a provider starts it. Fails rather than let the wrong one answer.
pub fn apply(
    command: &mut Command,
    provider: Option<&str>,
    config_dir: Option<&str>,
    folder: &Path,
) -> Result<(), String> {
    let chosen = match provider {
        Some(id) => {
            check(id, config_dir, folder)?;
            let p = find(id)?;
            Some((p, keys::for_account(p.key, p.place)?))
        }
        None => None,
    };
    accounts::apply(command, config_dir, chosen.is_some());
    let inside = env::var_os(VAR).is_some();
    if !inside && chosen.is_none() {
        return Ok(());
    }
    for name in ROUTE {
        let kept = accounts::kept(name);
        match (env::var_os(if inside { kept.as_str() } else { *name }), &chosen) {
            (Some(own), Some(_)) => command.env_remove(name).env(kept, own),
            (Some(own), None) => command.env(name, own).env_remove(kept),
            (None, _) => command.env_remove(name).env_remove(kept),
        };
    }
    match chosen {
        Some((p, key)) => command.envs(p.set.iter().copied()).env(TOKEN, key).env(VAR, p.id),
        None => command.env_remove(VAR),
    };
    Ok(())
}

/// For the commands of a session, such as claude -p: they get neither the key nor the address of the provider.
/// Both or none, or a login for Claude would be sent there.
pub fn lines_for_commands() -> Vec<String> {
    if env::var_os(VAR).is_none() {
        return Vec::new();
    }
    let line = |name: &str| {
        let kept = accounts::kept(name);
        match env::var_os(&kept).is_some() {
            true => format!("export {name}=\"${kept}\"\n"),
            false => format!("unset {name}\n"),
        }
    };
    // The token of the user, if there is one, is handed over with the other credentials.
    let token = env::var_os(accounts::kept(TOKEN)).is_none().then_some(TOKEN);
    ROUTE.iter().copied().chain(token).map(line).chain([format!("unset {VAR}\n")]).collect()
}

fn file(session: &str) -> PathBuf {
    paths::state().join("providers").join(format!("{session}.json"))
}

/// Written down when a conversation starts, so that it also goes on with its provider after it was closed.
pub fn remember(session: &str) {
    if !crate::flags::is_uuid(session) {
        return;
    }
    match inside() {
        Some(p) => drop(paths::write_json(&file(session), &p.id)),
        None => drop(std::fs::remove_file(file(session))),
    }
}

pub fn of_session(session: &str) -> Option<String> {
    crate::flags::is_uuid(session).then(|| paths::read_json(&file(session))).flatten()
}

/// The model as it was chosen, from the name that stands in a conversation.
pub fn model(id: &str, used: Option<String>) -> Option<String> {
    let used = used?;
    let short = |m: &str| m.split('[').next().unwrap_or_default().to_string();
    find(id).ok()?.models.iter().find(|m| short(m) == short(&used)).map(|m| m.to_string())
}

/// Does whoever answers a session have this model? All sessions can be told to change at once.
pub fn has_model(provider: Option<&str>, model: &str) -> bool {
    match provider {
        Some(id) => model.starts_with(id),
        None => !ALL.iter().any(|p| model.starts_with(p.id)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn providers_are_complete() {
        for p in ALL {
            assert!(p.set.iter().all(|(name, _)| ROUTE.contains(name)), "{} is not taken back", p.id);
            assert!(p.set.iter().any(|(n, v)| *n == "ANTHROPIC_BASE_URL" && v.starts_with("https://")));
            assert!(p.set.contains(&("ANTHROPIC_MODEL", p.models[0])));
            assert!(p.place.starts_with(keys::ACCOUNT) && p.place.contains('.'));
            assert!(vault::valid(p.key));
        }
        assert!(DECIDES.iter().all(|n| ROUTE.contains(n) || *n == TOKEN));
        assert!(find("DeepSeek").is_ok() && find("nobody").is_err());
    }

    #[test]
    fn a_model_is_chosen_as_it_was() {
        let of = |used: &str| model("deepseek", Some(used.into()));
        assert_eq!(of("deepseek-v4-pro").as_deref(), Some("deepseek-v4-pro[1m]"));
        assert_eq!(of("claude-opus-5-6"), None);
        assert!(ALL.iter().all(|p| p.models.iter().all(|m| has_model(Some(p.id), m) && !has_model(None, m))));
        assert!(has_model(None, "opus") && !has_model(Some("deepseek"), "opus"));
    }
}
