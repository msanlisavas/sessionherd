//! What happens when a session reaches the usage limit of its account. The person chooses: Claude Code decides
//! (it can wait in the open session), sherd continues the work after the reset, or another account of theirs
//! goes on with it. Nothing here happens before that choice.
use crate::{
    accounts, bulk, chat, claude, paths,
    record::{self, Record, Status},
    statusline,
    wrapper::Command,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{path::Path, thread::sleep, time::Duration};

/// Claude Code continues by itself a moment after the reset, if it still can.
const GRACE_MS: u64 = 180_000;
/// Time to read what happened, and to go on typing.
const SETTLED_MS: u64 = 20_000;
const QUIET_SECS: u64 = 120;
/// If Claude Code names no reset, or one that is over already.
const AGAIN_SECS: u64 = 1800;
const FULL: f64 = 99.5;
pub const GO_ON: &str =
    "The usage limit stopped you. Check what is already done, then continue the unfinished work.";

/// A limit that stopped a session.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Reached {
    /// In seconds since 1970. Zero if Claude Code did not say.
    pub until: u64,
    /// As Claude Code calls it, such as `five_hour`.
    pub kind: String,
    /// The model of the session, for a limit that is not for all of them.
    pub model: Option<String>,
}

impl Reached {
    fn for_all_models(&self) -> bool {
        matches!(self.kind.as_str(), "" | "five_hour" | "seven_day")
    }

    fn stops(&self, model: Option<&str>, now: u64) -> bool {
        self.until * 1000 > now
            && (self.for_all_models() || model.is_none() || self.model.as_deref() == model)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Policy {
    Leave,
    Continue,
    /// These accounts stand in for each other.
    Switch(Vec<String>),
}

const FIELD: &str = "at_limit";

pub fn policy() -> Policy {
    read(&paths::config()[FIELD])
}

fn read(v: &Value) -> Policy {
    match v["do"].as_str() {
        Some("continue") => Policy::Continue,
        Some("switch") => Policy::Switch(
            v["accounts"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect(),
        ),
        _ => Policy::Leave,
    }
}

pub fn shown() -> Value {
    match policy() {
        Policy::Leave => json!({"do": "leave", "accounts": []}),
        Policy::Continue => json!({"do": "continue", "accounts": []}),
        Policy::Switch(accounts) => json!({"do": "switch", "accounts": accounts}),
    }
}

pub fn choose(how: &str, names: &[String]) -> Result<String, String> {
    let (value, said) = match how {
        "leave" => (Value::Null, "Claude Code decides what happens at a limit".to_string()),
        "continue" => {
            (json!({"do": "continue"}), "Sessions continue by themselves once their limit has reset".into())
        }
        "switch" => {
            let mut pool: Vec<String> = Vec::new();
            for name in names {
                let name = accounts::known(name)?;
                if !pool.contains(&name) {
                    accounts::can_stand_in(&name)?;
                    pool.push(name);
                }
            }
            if pool.len() < 2 {
                return Err("choose at least two accounts that stand in for each other".into());
            }
            let said =
                format!("At a limit, sessions go on with another account of these: {}", pool.join(", "));
            (json!({"do": "switch", "accounts": pool}), said)
        }
        _ => return Err("choose one: leave, continue or switch".into()),
    };
    accounts::change(|config| {
        match value {
            Value::Null => drop(config.as_object_mut().and_then(|c| c.shift_remove(FIELD))),
            value => config[FIELD] = value,
        }
        Ok(())
    })?;
    Ok(said)
}

/// The limit that ended the conversation in this file, if that is the last thing in it.
fn at_the_end(transcript: &Path) -> Option<Reached> {
    let entry = chat::last_turn(transcript)?;
    if entry["error"] != "rate_limit" {
        return None;
    }
    // A server that is busy says "rate limit" too, but nothing about a quota.
    let quota = entry["quotaLimits"].as_object()?;
    Some(Reached {
        until: quota.get("resetsAt").and_then(Value::as_u64).unwrap_or(0),
        kind: quota.get("rateLimitType").and_then(Value::as_str).unwrap_or_default().into(),
        model: None,
    })
}

/// For the hook: which limit stopped the session just now? Claude Code may still be writing it down.
pub fn just_reached(r: &Record) -> Option<Reached> {
    let file = claude::file_of(r)?;
    let mut found = None;
    for _ in 0..10 {
        found = at_the_end(&file);
        if found.is_some() {
            break;
        }
        sleep(Duration::from_millis(100));
    }
    let model =
        statusline::used(&r.session_id).and_then(|u| u.model).or(chat::last(&file).1.and_then(|u| u.model));
    let mut found = Reached { model, ..found? };
    let now = paths::now_ms() / 1000;
    if found.until <= now {
        found.until = now + AGAIN_SECS;
    }
    if let Some(account) = account_of(r) {
        remember(&account, &found);
    }
    Some(found)
}

/// Nothing for a folder that sherd does not know as an account.
fn account_of(r: &Record) -> Option<String> {
    let dir = r.config_dir.clone().unwrap_or_else(|| accounts::of_transcript(Path::new(&r.transcript)));
    accounts::name_of(Some(&dir)).or_else(|| accounts::is_default(&dir).then(|| "default".into()))
}

/// The conversation could not be copied to this account. Not again before the limit is over.
pub fn unreachable(account: &str, limit: Option<&Reached>) {
    let later = paths::now_ms() / 1000 + AGAIN_SECS;
    remember(account, &Reached { until: limit.map_or(later, |l| l.until.max(later)), ..Default::default() });
}

fn reached_file(account: &str) -> std::path::PathBuf {
    paths::state().join("reached").join(format!("{account}.json"))
}

fn reached(account: &str) -> Vec<Reached> {
    paths::read_json(&reached_file(account)).unwrap_or_default()
}

/// So that no other session goes to this account until then.
fn remember(account: &str, new: &Reached) {
    let _ = record::locked("reached", || {
        let now = paths::now_ms();
        let mut all = reached(account);
        all.retain(|r| r.until * 1000 > now && (&r.kind, &r.model) != (&new.kind, &new.model));
        all.push(new.clone());
        paths::write_json(&reached_file(account), &all)
    });
}

/// How much of its limits an account has used, from 0 to 100. Nothing if it has none left for this model.
fn used(account: &str, limits: &[Value], reached: &[Reached], model: Option<&str>, now: u64) -> Option<f64> {
    if reached.iter().any(|r| r.stops(model, now)) {
        return None;
    }
    let of = limits.iter().find(|l| l["account"] == account);
    let used = |window: &str| of.and_then(|l| l["limits"][window]["used_percentage"].as_f64()).unwrap_or(0.0);
    Some(used("five_hour").max(used("seven_day"))).filter(|u| *u < FULL)
}

/// The account that goes on with the work of this session: the one with the most left.
fn stand_in(r: &Record, pool: &[String], now: u64) -> Option<String> {
    let own = account_of(r)?;
    if !pool.contains(&own) {
        return None;
    }
    let limits = statusline::limits();
    let model = r.limit.as_ref().and_then(|l| l.model.as_deref());
    pool.iter()
        .filter(|name| **name != own && accounts::can_stand_in(name).is_ok())
        .filter_map(|name| Some((used(name, &limits, &reached(name), model, now)?, name)))
        .min_by(|a, b| a.0.total_cmp(&b.0))
        .map(|(_, name)| name.clone())
}

/// Nobody has typed for a moment, and the session stopped a while ago.
pub fn calm(r: &Record, input_idle: Option<u64>, quiet: u64, now: u64) -> bool {
    // Where nobody can tell whether somebody types, the time since the stop has to do.
    let input_idle = input_idle.or(Some(now.saturating_sub(r.status_at) / 1000));
    now.saturating_sub(r.status_at) >= paths::secs("SESSIONHERD_SETTLED_MS", SETTLED_MS)
        && input_idle.is_none_or(|s| s >= paths::secs("SESSIONHERD_SETTLED_MS", quiet * 1000) / 1000)
}

/// What a session that was stopped by a limit is told now, if anything.
pub fn next_step(r: &Record, input_idle: Option<u64>, now: u64) -> Option<Command> {
    let limit = r.limit.as_ref()?;
    let policy = policy();
    // A running command would end with the session.
    let blocked = r.crons > 0 || matches!(claude::status_now(r), Status::Background | Status::Waiting);
    if policy == Policy::Leave || blocked || !calm(r, input_idle, QUIET_SECS, now) {
        return None;
    }
    let other = match &policy {
        Policy::Switch(pool) => stand_in(r, pool, now),
        _ => None,
    };
    let over = limit.until > 0 && now > limit.until * 1000 + paths::secs("SESSIONHERD_GRACE_MS", GRACE_MS);
    if other.is_none() && !over {
        return None;
    }
    // Claude Code, or somebody in the terminal, may have gone on already.
    at_the_end(&claude::file_of(r)?)?;
    let account = other.filter(|_| !over);
    let message = Command::pending(&r.tab).and_then(|c| c.message).is_none().then(|| GO_ON.to_string());
    // Claude Code may count its own waiting for the reset as work.
    Some(Command { account, message, now: true, stop: true, ..Default::default() })
}

/// The person does not want this session to go on by itself.
pub fn stay(tab: &str) -> Result<String, String> {
    let mut there = false;
    record::update(tab, |r| {
        there = r.limit.take().is_some();
        there
    });
    match there {
        true => Ok("It stays stopped until you write to it".into()),
        false => Err("that session is not waiting for a limit".into()),
    }
}

/// Does sherd take care of it? Then nobody has to.
pub fn handled(r: &Record) -> bool {
    r.limit.as_ref().is_some_and(|l| match policy() {
        Policy::Leave => false,
        Policy::Continue => l.until > 0,
        Policy::Switch(pool) => l.until > 0 || account_of(r).is_some_and(|a| pool.contains(&a)),
    })
}

/// For the lists.
pub fn label(r: &Record) -> Option<String> {
    let limit = r.limit.as_ref()?;
    let left = (limit.until * 1000).saturating_sub(paths::now_ms()) / 1000;
    let when = if left > 0 { format!(", resets in {}", bulk::span(left)) } else { String::new() };
    let then = if handled(r) { ", then goes on by itself" } else { "" };
    Some(format!("limit reached{when}{then}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn limit(until: u64, kind: &str, model: &str) -> Reached {
        Reached { until, kind: kind.into(), model: Some(model.into()) }
    }

    #[test]
    fn an_account_without_room_is_not_used() {
        let limits = [
            json!({"account": "default", "limits": {"five_hour": {"used_percentage": 100}}}),
            json!({"account": "two", "limits": {"five_hour": {"used_percentage": 10}, "seven_day": {"used_percentage": 70}}}),
        ];
        let used = |name, reached: &[Reached], model| used(name, &limits, reached, Some(model), 5_000);
        assert_eq!(used("default", &[], "opus"), None);
        assert_eq!(used("two", &[], "opus"), Some(70.0));
        assert_eq!(used("new", &[], "opus"), Some(0.0), "never used yet");
        assert_eq!(used("two", &[limit(9, "five_hour", "opus")], "sonnet"), None);
        assert_eq!(used("two", &[limit(4, "five_hour", "opus")], "opus"), Some(70.0), "it has reset");
        let of_model = [limit(9, "seven_day_opus", "opus")];
        assert_eq!((used("two", &of_model, "opus"), used("two", &of_model, "sonnet")), (None, Some(70.0)));
    }

    #[test]
    fn nothing_happens_without_a_choice() {
        assert_eq!(read(&Value::Null), Policy::Leave);
        assert_eq!(read(&json!({"do": "else"})), Policy::Leave);
        assert_eq!(
            read(&json!({"do": "switch", "accounts": ["a", "b"]})),
            Policy::Switch(vec!["a".into(), "b".into()])
        );
    }
}
