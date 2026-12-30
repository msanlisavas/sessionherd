//! Several Claude accounts side by side. Claude Code keeps an account, its settings and its conversations
//! in one folder, chosen with `CLAUDE_CONFIG_DIR`. sherd picks the folder that belongs to the project.
use crate::{
    bulk, claude, hook, install, keys, limits, paths, providers,
    record::{self, Record},
    repos::{key, tidy},
    wrapper,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    env, fs,
    io::{self, IsTerminal, Read, Write},
    path::{Path, PathBuf},
    process::Command,
};

const VAR: &str = "CLAUDE_CONFIG_DIR";

#[derive(Debug, Clone, PartialEq)]
pub struct Account {
    pub name: String,
    pub dir: PathBuf,
    /// Everything in these folders uses it.
    pub projects: Vec<PathBuf>,
    pub pays: Option<Pays>,
}

/// Where the setting of the default account is. It has no entry of its own.
const DEFAULT_PAYS: &str = "default_account_pays";
const DEFAULT_KEY: &str = "default_account_key";

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Pays {
    Subscription,
    ApiKey,
}

impl Pays {
    fn from(value: &Value) -> Option<Pays> {
        match value.as_str()? {
            "subscription" => Some(Pays::Subscription),
            "api-key" => Some(Pays::ApiKey),
            _ => None,
        }
    }

    fn text(pays: Option<Pays>) -> &'static str {
        match pays {
            Some(Pays::Subscription) => ", pays with its subscription",
            Some(Pays::ApiKey) => ", pays with the API key",
            None => "",
        }
    }
}

fn read(config: &Value) -> Vec<Account> {
    let list = |v: &Value| v.as_array().into_iter().flatten().filter_map(Value::as_str).map(tidy).collect();
    config["accounts"]
        .as_object()
        .into_iter()
        .flatten()
        .filter_map(|(name, a)| {
            let dir = tidy(a["dir"].as_str().filter(|d| !d.is_empty())?);
            Some(Account {
                name: name.clone(),
                dir,
                projects: list(&a["projects"]),
                pays: Pays::from(&a["pays"]),
            })
        })
        .collect()
}

pub fn all() -> Vec<Account> {
    read(&paths::config())
}

/// For a choice between them: nothing if there is only one.
pub fn names() -> Vec<String> {
    let others: Vec<String> = all().into_iter().map(|a| a.name).collect();
    if others.is_empty() {
        return others;
    }
    std::iter::once("default".to_string()).chain(others).collect()
}

fn default_dir() -> PathBuf {
    paths::user_home().join(".claude")
}

/// Is this the folder that a variable or a record names? It may be written in another way there.
fn is(dir: &Path, named: &str) -> bool {
    key(dir) == key(&tidy(named))
}

/// Every folder with conversations: the one in use first, then the default one and those of the accounts.
pub fn dirs() -> Vec<PathBuf> {
    let mut out = vec![paths::claude()];
    for dir in [default_dir()].into_iter().chain(all().into_iter().map(|a| a.dir)) {
        if !out.iter().any(|d| key(d) == key(&dir)) {
            out.push(dir);
        }
    }
    out
}

fn of_folder<'a>(accounts: &'a [Account], folder: &Path) -> Option<&'a Account> {
    let folder = PathBuf::from(key(folder));
    let depth = |a: &Account| {
        let around = a.projects.iter().filter(|p| folder.starts_with(key(p)));
        around.map(|p| p.components().count()).max()
    };
    accounts.iter().filter_map(|a| Some((depth(a)?, a))).max_by_key(|(depth, _)| *depth).map(|(_, a)| a)
}

/// The value for `Record::config_dir` of a session that starts in this folder. Empty means the default.
pub fn for_folder(folder: &str) -> String {
    let accounts = all();
    if let Ok(chosen) = env::var(VAR) {
        // A session of an account passes its variable on to everything it starts, also in other projects.
        let passed_on = env::var_os(hook::TAB_VAR).is_some() && accounts.iter().any(|a| is(&a.dir, &chosen));
        if !chosen.is_empty() && !passed_on {
            return chosen;
        }
    }
    of_folder(&accounts, Path::new(folder)).map_or(String::new(), |a| a.dir.to_string_lossy().into_owned())
}

/// The same for a conversation that exists already: it stays with its account.
pub fn of_transcript(path: &Path) -> String {
    let dirs = dirs();
    match dirs.iter().find(|d| path.starts_with(d.join("projects"))) {
        Some(dir) if key(dir) != key(&default_dir()) => dir.to_string_lossy().into_owned(),
        _ => String::new(),
    }
}

/// Gives a program the account of a session. Records of older versions have none, and nothing is changed.
/// With `other`, somebody else answers and none of the credentials for Claude may get there.
pub fn apply(command: &mut Command, config_dir: Option<&str>, other: bool) {
    match config_dir {
        None => {}
        Some("") => drop(command.env_remove(VAR)),
        Some(dir) => drop(command.env(VAR, dir)),
    }
    choose_credential(command, config_dir, other);
}

/// Do both sessions belong to one account? Records of older versions tell it by their conversation.
pub fn same(a: &Record, b: &Record) -> bool {
    let dir = |r: &Record| {
        let known = r.config_dir.clone().unwrap_or_else(|| of_transcript(Path::new(&r.transcript)));
        key(&if known.is_empty() { default_dir() } else { tidy(&known) })
    };
    dir(a) == dir(b)
}

/// Claude Code prefers these to the login of an account.
const API_KEY: &str = "ANTHROPIC_API_KEY";
const CREDENTIALS: [&str; 3] = ["ANTHROPIC_AUTH_TOKEN", API_KEY, "CLAUDE_CODE_OAUTH_TOKEN"];
/// Before the name of a credential that a session has, but that Claude Code itself must not use.
const KEPT: &str = "SESSIONHERD_KEPT_";

pub fn kept(name: &str) -> String {
    format!("{KEPT}{name}")
}

/// Set when the API key is the saved one of the account.
const ACCOUNT_KEY: &str = "SESSIONHERD_ACCOUNT_KEY";

fn variable(name: &str) -> Option<String> {
    env::var(name).ok().filter(|v| !v.is_empty())
}

fn overriding() -> Option<&'static str> {
    CREDENTIALS.into_iter().find(|name| variable(name).is_some())
}

/// Has the user said who pays? If not, a key in the environment may, without a word.
fn pays(config: &Value, config_dir: &str) -> Option<Pays> {
    if config_dir.is_empty() || is(&default_dir(), config_dir) {
        return Pays::from(&config[DEFAULT_PAYS]);
    }
    read(config).into_iter().find(|a| is(&a.dir, config_dir))?.pays
}

/// The saved key that an account pays with, and the name under which that is allowed.
fn saved_key(config: &Value, config_dir: &str) -> Option<(String, String)> {
    let (account, key) = if config_dir.is_empty() || is(&default_dir(), config_dir) {
        ("default".to_string(), &config[DEFAULT_KEY])
    } else {
        let name = read(config).into_iter().find(|a| is(&a.dir, config_dir))?.name;
        let key = &config["accounts"][&name]["key"];
        (name, key)
    };
    Some((key.as_str()?.to_string(), place(&account)))
}

/// Stands where a key has the folder of a project.
fn place(account: &str) -> String {
    format!("{}{account}", keys::ACCOUNT)
}

fn choose_credential(command: &mut Command, config_dir: Option<&str>, other: bool) {
    let current = variable(VAR).unwrap_or_default();
    let dir = config_dir.unwrap_or(&current);
    let config = paths::config();
    let pays = pays(&config, dir);
    let login = pays == Some(Pays::Subscription);
    let saved = saved_key(&config, dir).filter(|_| pays == Some(Pays::ApiKey) && !other);
    let from_provider = providers::inside().is_some();
    let from_account = variable(ACCOUNT_KEY).is_some();
    command.env_remove(ACCOUNT_KEY);
    for name in CREDENTIALS {
        let kept = kept(name);
        // The key of the account or the provider that this program runs in is for that one alone.
        let foreign = from_account && name == API_KEY || from_provider && name == providers::TOKEN;
        let own = variable(name).filter(|_| !foreign);
        // A session of a subscription may start one that pays with the key.
        let Some(value) = own.or_else(|| variable(&kept)) else {
            command.env_remove(name);
            continue;
        };
        // On a computer without a browser this token is the login of the default account.
        let is_login = dir.is_empty() && name == "CLAUDE_CODE_OAUTH_TOKEN";
        if other || saved.is_some() || login && !is_login {
            command.env_remove(name).env(kept, value);
        } else {
            command.env(name, value).env_remove(kept);
        }
    }
    if let Some((name, place)) = saved {
        match keys::for_account(&name, &place) {
            Ok(value) => drop(command.env(API_KEY, value).env(ACCOUNT_KEY, "1")),
            // Never pay with another key instead.
            Err(e) => eprintln!("sherd: this account has no key now: {e}"),
        }
    }
}

/// Lets the commands of a session see the credentials that were kept from Claude Code. Only names are
/// written: the file stays on the disk.
pub fn hand_to_commands() {
    let Some(file) = env::var_os("CLAUDE_ENV_FILE") else { return };
    let before = fs::read_to_string(&file).unwrap_or_default();
    // The key of the account is for Claude Code, not for what it runs.
    let unset = format!("unset {API_KEY}\n");
    let unset =
        variable(ACCOUNT_KEY).map(|_| unset).filter(|_| variable(&format!("{KEPT}{API_KEY}")).is_none());
    let lines: String = CREDENTIALS
        .into_iter()
        .filter(|name| variable(&format!("{KEPT}{name}")).is_some())
        .map(|name| format!("export {name}=\"${KEPT}{name}\"\n"))
        .chain(unset)
        .chain(providers::lines_for_commands())
        .filter(|line| !before.contains(line.as_str()))
        .collect();
    if !lines.is_empty() {
        if let Ok(mut file) = fs::OpenOptions::new().create(true).append(true).open(file) {
            let _ = file.write_all(lines.as_bytes());
        }
    }
}

/// Said where accounts are listed, as long as the user has not decided.
fn warn() {
    let config = paths::config();
    let mut open: Vec<String> =
        read(&config).into_iter().filter(|a| a.pays.is_none()).map(|a| a.name).collect();
    if Pays::from(&config[DEFAULT_PAYS]).is_none() {
        open.insert(0, "default".into());
    }
    if let (Some(name), Some(first)) = (overriding(), open.first()) {
        println!(
            "\n! {name} is set on this computer. Claude Code may use it instead of your subscription, and"
        );
        println!("  claude -p always does. Not decided yet for: {}. Choose one:", open.join(", "));
        println!("    sherd account pays {first} subscription");
        println!("    sherd account pays {first} api-key");
    }
}

/// How the lists call it. Nothing for the default account.
pub fn name_of(config_dir: Option<&str>) -> Option<String> {
    let dir = config_dir.filter(|d| !d.is_empty())?;
    all().into_iter().find(|a| is(&a.dir, dir)).map(|a| a.name)
}

/// The folder of the account that every other project uses, in either spelling.
pub fn is_default(config_dir: &str) -> bool {
    config_dir.is_empty() || key(&tidy(config_dir)) == key(&default_dir())
}

/// The account of this program's own environment.
pub fn current_name() -> Option<String> {
    name_of(env::var(VAR).ok().as_deref())
}

pub fn title_of(dir: &Path) -> String {
    match name_of(dir.to_str()) {
        Some(name) => format!("account {name}"),
        None if key(dir) == key(&default_dir()) => "default account".into(),
        None => paths::with_tilde(&dir.to_string_lossy()),
    }
}

/// The name as it was given to the account.
pub fn known(name: &str) -> Result<String, String> {
    Ok(named(name)?.map_or("default".into(), |a| a.name))
}

fn dir_of(name: &str) -> Result<PathBuf, String> {
    Ok(named(name)?.map_or_else(default_dir, |a| a.dir))
}

/// What Claude Code knows about an account. For the default one it is next to the folder, not in it.
fn about(dir: &Path) -> PathBuf {
    match key(dir) == key(&default_dir()) {
        true => paths::user_home().join(".claude.json"),
        false => dir.join(".claude.json"),
    }
}

/// Can this account go on with the work of another one? Only with a login of its own: an API key costs extra.
pub fn can_stand_in(name: &str) -> Result<(), String> {
    let dir = dir_of(name)?;
    if pays(&paths::config(), &text(&dir)) == Some(Pays::ApiKey) {
        return Err(format!("{name} pays with an API key, which has no limit to switch at"));
    }
    if let Some(key) = overriding().filter(|_| pays(&paths::config(), &text(&dir)).is_none()) {
        return Err(format!(
            "{key} may pay for {name}. Choose first: sherd account pays {name} subscription"
        ));
    }
    let known: Value = paths::read_json(&about(&dir)).unwrap_or_default();
    match known["oauthAccount"].is_object() {
        true => Ok(()),
        false => Err(format!("nobody is signed in to {name}. Do that first: sherd account login {name}")),
    }
}

/// Lets another account go on with the conversation of a tab whose claude has ended. The old account keeps
/// its copy.
pub fn carry(tab: &str, to: &str) -> Result<(), String> {
    let r = record::load(tab).ok_or("the session is gone")?;
    if let Some(name) = providers::name_of(r.provider.as_deref()) {
        return Err(format!("{name} answers it, not a Claude account"));
    }
    let dir = dir_of(to)?;
    let is_default = key(&dir) == key(&default_dir());
    let from = r.config_dir.clone().unwrap_or_else(|| of_transcript(Path::new(&r.transcript)));
    let from = if from.is_empty() { default_dir() } else { tidy(&from) };
    if key(&from) == key(&dir) {
        return Ok(());
    }
    let mut transcript = None;
    if let Some(source) = claude::file_of(&r) {
        let project = source.parent().and_then(Path::file_name).ok_or("its conversation has no folder")?;
        let target = dir.join("projects").join(project).join(format!("{}.jsonl", r.session_id));
        let copy = || -> io::Result<()> {
            // What its subagents and long commands wrote, and the files to go back to.
            copy_folder(&source.with_extension(""), &target.with_extension(""))?;
            let files = |d: &Path| d.join("file-history").join(&r.session_id);
            copy_folder(&files(&from), &files(&dir))?;
            copy_conversation(&source, &target)
        };
        copy().map_err(|e| format!("its conversation could not be copied: {e}"))?;
        transcript = Some(target);
    }
    // Without this Claude Code asks about the folder and waits. The user has trusted it with the old account.
    let _ = pass_trust(&about(&from), &about(&dir), &r.cwd);
    record::update(tab, |r| {
        // That was the limit of the other one.
        r.limit = None;
        r.error = None;
        r.config_dir = Some(if is_default { String::new() } else { text(&dir) });
        if let Some(path) = &transcript {
            r.transcript = text(path);
        }
        true
    })
    .ok_or("its record could not be written")?;
    let mut moves = moves(&r.session_id);
    moves.push(Move { at: paths::now_ms(), from: key(&from), to: key(&dir) });
    let _ = paths::write_json(&moved_file(&r.session_id), &moves);
    Ok(())
}

/// When a conversation went from one account's folder to another's.
#[derive(Serialize, Deserialize, Default)]
pub struct Move {
    pub at: u64,
    from: String,
    to: String,
}

impl Move {
    /// Which of these folders did the conversation belong to at this time?
    pub fn was_in(moves: &[Move], dir: &Path, at: u64) -> bool {
        match moves.iter().rfind(|m| m.at <= at) {
            Some(m) => m.to == key(dir),
            None => moves.first().is_none_or(|m| m.from == key(dir)),
        }
    }
}

fn moved_file(session: &str) -> PathBuf {
    paths::state().join("moved").join(format!("{session}.json"))
}

pub fn moves(session: &str) -> Vec<Move> {
    paths::read_json(&moved_file(session)).unwrap_or_default()
}

/// Did the person let another account go on with this conversation than the one it was made with?
pub fn was_moved(session: &str) -> bool {
    !session.is_empty() && moved_file(session).exists()
}

fn copy_folder(from: &Path, to: &Path) -> io::Result<()> {
    if !from.is_dir() || fs::canonicalize(from).ok().is_some_and(|f| fs::canonicalize(to).ok() == Some(f)) {
        return Ok(());
    }
    paths::make_dir(to)?;
    for e in fs::read_dir(from)? {
        let (e, kind) = e.and_then(|e| e.file_type().map(|kind| (e, kind)))?;
        let target = to.join(e.file_name());
        if kind.is_dir() {
            copy_folder(&e.path(), &target)?;
        } else if kind.is_file() {
            let size = |p: &Path| fs::metadata(p).ok().map(|m| m.len());
            if size(&target) != size(&e.path()) {
                fs::copy(e.path(), &target)?;
            }
        }
    }
    Ok(())
}

/// Whole or not at all. A copy that went on in another way is kept under another name.
fn copy_conversation(source: &Path, target: &Path) -> io::Result<()> {
    if target.exists() {
        if fs::canonicalize(source)? == fs::canonicalize(target)? {
            return Ok(());
        }
        if !starts_with(source, target)? {
            fs::rename(target, target.with_extension(format!("{}.old", paths::now_ms())))?;
        }
    }
    if let Some(dir) = target.parent() {
        paths::make_dir(dir)?;
    }
    let part = target.with_extension("part");
    fs::copy(source, &part)?;
    fs::OpenOptions::new().write(true).open(&part)?.sync_all()?;
    if fs::metadata(&part)?.len() != fs::metadata(source)?.len() {
        let _ = fs::remove_file(&part);
        return Err(io::Error::other("it is still changing"));
    }
    fs::rename(&part, target)
}

/// Does the first file begin with all of the second?
fn starts_with(long: &Path, short: &Path) -> io::Result<bool> {
    let (mut long, mut short) = (fs::File::open(long)?, fs::File::open(short)?);
    if short.metadata()?.len() > long.metadata()?.len() {
        return Ok(false);
    }
    let (mut a, mut b) = (vec![0; 1 << 16], vec![0; 1 << 16]);
    loop {
        let n = short.read(&mut a)?;
        if n == 0 {
            return Ok(true);
        }
        long.read_exact(&mut b[..n])?;
        if a[..n] != b[..n] {
            return Ok(false);
        }
    }
}

fn pass_trust(from: &Path, to: &Path, folder: &str) -> Option<()> {
    const TRUSTED: &str = "hasTrustDialogAccepted";
    const STARTED: &str = "hasCompletedOnboarding";
    let source: Value = paths::read_json(from)?;
    let mut target: Value = paths::read_json(to)?;
    let before = target.clone();
    if source[STARTED] == true {
        target[STARTED] = json!(true);
    }
    // A folder is trusted with the ones above it.
    let folder = tidy(folder);
    let above: Vec<String> = folder.ancestors().map(key).collect();
    let trusted = source["projects"].as_object().into_iter().flatten();
    for (name, _) in trusted.filter(|(name, p)| p[TRUSTED] == true && above.contains(&key(&tidy(name)))) {
        target["projects"][name][TRUSTED] = json!(true);
    }
    // A running claude writes to it too.
    if target != before && paths::read_json::<Value>(to).as_ref() == Some(&before) {
        paths::write_atomic(to, serde_json::to_string_pretty(&target).ok()?).ok()?;
    }
    Some(())
}

// ---- Commands ----

/// Changes `accounts` in the settings of sherd and leaves the rest of the file alone.
pub fn change(work: impl FnOnce(&mut Value) -> Result<(), String>) -> Result<(), String> {
    let path = paths::config_file();
    let mut config = match fs::read_to_string(&path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => json!({}),
        Err(e) => return Err(format!("{}: {e}", path.display())),
        Ok(text) => serde_json::from_str(text.trim_start_matches('\u{feff}'))
            .map_err(|e| format!("{} was left alone, it is not valid JSON: {e}", path.display()))?,
    };
    if !config.is_object() || !(config["accounts"].is_null() || config["accounts"].is_object()) {
        return Err(format!("{} was left alone, it has another form", path.display()));
    }
    work(&mut config)?;
    let text = serde_json::to_string_pretty(&config).unwrap_or_default() + "\n";
    paths::write_atomic(&path, text).map_err(|e| format!("{}: {e}", path.display()))
}

fn text(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

fn valid(name: &str) -> bool {
    name != "default"
        && (1..=30).contains(&name.len())
        && name.chars().all(|c| c.is_ascii_alphanumeric() || "-_".contains(c))
}

fn here(folder: Option<&String>) -> Result<PathBuf, String> {
    let current = env::current_dir().map_err(|e| e.to_string())?;
    let folder = folder.map_or(current.clone(), |f| current.join(tidy(f)));
    match folder.is_dir() {
        true => Ok(tidy(&folder.to_string_lossy())),
        false => Err(format!("there is no folder {}", folder.display())),
    }
}

pub fn main(args: &[String]) -> Result<i32, String> {
    let words: Vec<&str> = args.iter().map(String::as_str).collect();
    match words.as_slice() {
        [] | ["list"] => Ok(list()),
        ["add", name] => add(name, Pays::Subscription),
        ["add", name, "--api-key"] | ["add", "--api-key", name] => add(name, Pays::ApiKey),
        ["pays", name, how] => set_pays(name, how, None),
        ["pays", name, "api-key", key] => set_pays(name, "api-key", Some(key)),
        ["use", name] | ["use", name, _] => choose(name, &here(args.get(2))?),
        ["login", name] => login(&find(name)?),
        ["remove", name] => remove(&find(name)?),
        ["limit"] => {
            let now = limits::shown();
            let pool: Vec<&str> =
                now["accounts"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
            println!("At a usage limit: {} {}", now["do"].as_str().unwrap_or_default(), pool.join(" "));
            println!("Change it with: sherd account limit leave, continue, or switch <account> <account>");
            Ok(0)
        }
        ["limit", how, ..] => {
            person()?;
            println!("{}", limits::choose(how, &args[2..])?);
            Ok(0)
        }
        ["move", to, ..] => {
            person()?;
            let to = known(to)?;
            can_stand_in(&to)?;
            println!(
                "The conversation is copied to the account {to}, which can read all of it from then on."
            );
            Ok(bulk::send(&args[2..], wrapper::Command { account: Some(to), ..Default::default() }, false))
        }
        _ => Err("use: sherd account [add|use|pays|login|remove|move|limit] <name>".into()),
    }
}

/// A session must not hand conversations to another account by itself.
fn person() -> Result<(), String> {
    match env::var_os("CLAUDECODE") {
        Some(_) => Err("only a person can do this, in a terminal of their own".into()),
        None => Ok(()),
    }
}

fn find(name: &str) -> Result<Account, String> {
    all().into_iter().find(|a| a.name.eq_ignore_ascii_case(name)).ok_or_else(|| {
        format!("there is no account {}. Add it with: sherd account add <name>", paths::clean(name))
    })
}

fn list() -> i32 {
    let accounts = all();
    if accounts.is_empty() {
        println!("All projects use one Claude account.");
        println!("To use another one in some projects, for example for work:\n");
        println!("  sherd account add work          sign in to it once");
        println!("  sherd account use work          in the folder of a project, or of all work projects");
        warn();
        return 0;
    }
    let default = pays(&paths::config(), "");
    let config = paths::config();
    let key = |dir: &str| saved_key(&config, dir).map_or(String::new(), |(name, _)| format!(" {name}"));
    println!("default  every folder that is not listed below{}{}", Pays::text(default), key(""));
    for a in &accounts {
        let dir = text(&a.dir);
        println!("{}  {}{}{}", a.name, paths::with_tilde(&dir), Pays::text(a.pays), key(&dir));
        for p in &a.projects {
            println!("    {}", paths::with_tilde(&text(p)));
        }
        if a.projects.is_empty() {
            println!("    no folder yet: sherd account use {}", a.name);
        }
    }
    warn();
    0
}

/// What the pages show.
#[derive(Serialize, Clone, Debug, Default)]
pub struct Overview {
    /// `default` for the one that every other folder uses.
    pub name: String,
    pub dir: String,
    pub folders: Vec<String>,
    /// `subscription`, `api-key`, or nothing as long as nobody chose.
    pub pays: Option<&'static str>,
    /// The saved key it pays with.
    pub key: Option<String>,
    /// Who is signed in, as far as Claude Code wrote that down.
    pub login: Option<String>,
}

pub fn overview() -> Vec<Overview> {
    let config = paths::config();
    let one = |name: String, dir: &Path, about: PathBuf, folders: Vec<String>| {
        let place = text(dir);
        let known: Value = paths::read_json(&about).unwrap_or_default();
        let pays = pays(&config, &place);
        Overview {
            name,
            dir: paths::with_tilde(&place),
            folders,
            pays: pays.map(pays_name),
            key: saved_key(&config, &place).map(|(key, _)| key).filter(|_| pays == Some(Pays::ApiKey)),
            login: known["oauthAccount"]["emailAddress"].as_str().map(str::to_string),
        }
    };
    let default = default_dir();
    let mut out = vec![one("default".into(), &default, paths::user_home().join(".claude.json"), Vec::new())];
    for a in read(&config) {
        let folders = a.projects.iter().map(|p| paths::with_tilde(&text(p))).collect();
        out.push(one(a.name.clone(), &a.dir, a.dir.join(".claude.json"), folders));
    }
    out
}

/// The credential in the environment that may pay although nobody chose that.
pub fn undecided() -> Option<&'static str> {
    let config = paths::config();
    let open = Pays::from(&config[DEFAULT_PAYS]).is_none() || read(&config).iter().any(|a| a.pays.is_none());
    overriding().filter(|_| open)
}

/// Can a new account have this name?
pub fn check_new(name: &str) -> Result<(), String> {
    if !valid(name) {
        return Err("use letters, digits, - and _ for the name of an account".into());
    }
    match find(name) {
        Ok(a) => Err(format!("there is an account {} already", a.name)),
        Err(_) => Ok(()),
    }
}

/// Sets up the folder of a new account. True if the folder was there before.
pub fn create(name: &str, api_key: bool) -> Result<bool, String> {
    check_new(name)?;
    let pays = if api_key { Pays::ApiKey } else { Pays::Subscription };
    let dir = paths::user_home().join(format!(".claude-{name}"));
    let known = dir.exists();
    paths::make_dir(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    install::connect(&dir)?;
    change(|config| {
        config["accounts"][name] = json!({"dir": text(&dir), "projects": [], "pays": pays_name(pays)});
        Ok(())
    })?;
    Ok(known)
}

fn add(name: &str, pays: Pays) -> Result<i32, String> {
    let known = create(name, pays == Pays::ApiKey)?;
    let account = find(name)?;
    println!(
        "Added {name}. {} {}.",
        if known { "It uses the existing folder" } else { "It is kept in" },
        account.dir.display()
    );
    println!("Settings, skills and CLAUDE.md of your default account do not apply to it.\n");
    let code = if pays == Pays::ApiKey {
        println!(
            "It pays with ANTHROPIC_API_KEY, or a key of its own: sherd account pays {name} api-key KEYNAME\nThe first session asks whether to use the key: answer Yes."
        );
        if variable("ANTHROPIC_API_KEY").is_none() {
            println!("! ANTHROPIC_API_KEY is not set in this terminal.");
        }
        0
    } else if io::stdin().is_terminal() && env::var_os("CLAUDECODE").is_none() {
        login(&account)?
    } else {
        println!("Sign in, in a terminal of your own: sherd account login {name}");
        0
    };
    println!("\nThen choose the projects that use it: sherd account use {name} <folder>");
    Ok(code)
}

fn pays_name(pays: Pays) -> &'static str {
    match pays {
        Pays::Subscription => "subscription",
        Pays::ApiKey => "api-key",
    }
}

/// How the default account is told apart from the others.
fn named(name: &str) -> Result<Option<Account>, String> {
    if name == "default" {
        Ok(None)
    } else {
        find(name).map(Some)
    }
}

/// Stands where a key has the folder of a project, for an account that exists.
pub fn place_of(name: &str) -> Result<String, String> {
    Ok(place(named(name)?.as_ref().map_or("default", |a| &a.name)))
}

/// Writes down what pays. A key has to be allowed for the account already.
pub fn decide(name: &str, how: &str, key: Option<&str>) -> Result<(), String> {
    let pays = Pays::from(&json!(how)).ok_or("choose one: subscription or api-key")?;
    let account = named(name)?;
    change(|config| {
        let (place, pays_field, key_field) = match &account {
            Some(a) => (&mut config["accounts"][&a.name], "pays", "key"),
            None => (config, DEFAULT_PAYS, DEFAULT_KEY),
        };
        place[pays_field] = json!(pays_name(pays));
        match key {
            Some(key) => place[key_field] = json!(key),
            None => drop(place.as_object_mut().and_then(|p| p.shift_remove(key_field))),
        }
        Ok(())
    })
}

fn set_pays(name: &str, how: &str, key: Option<&str>) -> Result<i32, String> {
    let pays = Pays::from(&json!(how)).ok_or("choose one: subscription or api-key")?;
    let place = place_of(name)?;
    if let Some(key) = key {
        let code = keys::permit(key, &place)?;
        if code != 0 {
            return Ok(code);
        }
    }
    decide(name, how, key)?;
    match key {
        Some(key) => println!("Sessions of the account {name} now pay with the saved key {key}."),
        None => {
            println!("Sessions of the account {name} now pay with the {}.", how.replace("api-key", "API key"))
        }
    }
    match pays {
        Pays::Subscription => {
            println!(
                "Claude Code no longer sees ANTHROPIC_API_KEY there. Commands it runs in Bash still do;"
            );
            println!("PowerShell commands do not, for those use: sherd key run");
        }
        Pays::ApiKey => {
            println!("If Claude Code asks whether to use the key, answer Yes. /status shows what is used.")
        }
    }
    println!("Open sessions change when they are restarted.");
    Ok(0)
}

pub fn sign_in(name: &str) -> Result<i32, String> {
    login(&find(name)?)
}

fn login(account: &Account) -> Result<i32, String> {
    let claude = claude::find().ok_or("claude was not found in PATH")?;
    println!(
        "Sign in to the account for {}. The browser may still be signed in to another one.\n",
        account.name
    );
    let mut command = claude.command(&["auth".into(), "login".into()]);
    providers::apply(&mut command, None, Some(&text(&account.dir)), &account.dir)?;
    let status = command.status().map_err(|e| e.to_string())?;
    Ok(status.code().unwrap_or(1))
}

/// Gives a folder to an account. Returns the account that still has it because of a folder around it.
pub fn give(name: &str, folder: &Path) -> Result<Option<String>, String> {
    if !folder.is_dir() {
        return Err(format!("there is no folder {}", folder.display()));
    }
    take(name, folder)
}

fn take(name: &str, folder: &Path) -> Result<Option<String>, String> {
    let account = named(name)?;
    let mut inside = None;
    change(|config| {
        for a in config["accounts"].as_object_mut().into_iter().flatten().map(|(_, a)| a) {
            if let Some(projects) = a["projects"].as_array_mut() {
                projects.retain(|p| p.as_str().is_none_or(|p| key(&tidy(p)) != key(folder)));
            }
        }
        match &account {
            Some(a) => match config["accounts"][&a.name]["projects"].as_array_mut() {
                Some(projects) => projects.push(json!(text(folder))),
                None => config["accounts"][&a.name]["projects"] = json!([text(folder)]),
            },
            None => inside = of_folder(&read(config), folder).map(|a| a.name.clone()),
        }
        Ok(())
    })?;
    Ok(inside)
}

/// Also when the folder no longer exists.
pub fn give_back(folder: &str) -> Result<Option<String>, String> {
    take("default", &tidy(folder))
}

fn choose(name: &str, folder: &Path) -> Result<i32, String> {
    if let Some(outer) = give(name, folder)? {
        println!("A folder around it still belongs to {outer}, so this one does too. See: sherd account");
        return Ok(1);
    }
    println!("New sessions in {} use the account: {name}", paths::with_tilde(&text(folder)));
    println!("Conversations that exist already stay with the account they were made with.");
    Ok(0)
}

/// Forgets an account and returns its folder, which stays.
pub fn detach(name: &str) -> Result<PathBuf, String> {
    let account = find(name)?;
    install::disconnect(&account.dir)?;
    change(|config| {
        if let Some(accounts) = config["accounts"].as_object_mut() {
            accounts.shift_remove(&account.name);
        }
        Ok(())
    })?;
    Ok(account.dir)
}

fn remove(account: &Account) -> Result<i32, String> {
    detach(&account.name)?;
    println!("sherd no longer uses {}. Its login and conversations are still in", account.name);
    println!("{}; delete that folder if you do not need them.", account.dir.display());
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_nearest_folder_decides() {
        let config = json!({"accounts": {
            "work": {"dir": "/c/work", "projects": ["/w/firm", "/w/firm/oss/mine"]},
            "oss": {"dir": "/c/oss", "projects": ["/w/firm/oss"]},
            "broken": {"projects": ["/w"]}, "empty": {"dir": "/c/empty"}
        }});
        let accounts = read(&config);
        let of = |folder: &str| of_folder(&accounts, Path::new(folder)).map_or("", |a| &a.name);
        assert_eq!(of("/w/firm"), "work");
        assert_eq!(of("/w/firm/shop/src"), "work");
        assert_eq!(of("/w/firm/oss/lib"), "oss");
        assert_eq!(of("/w/firm/oss/mine"), "work");
        assert_eq!(of("/w/firm2"), "");
        assert_eq!(of("/w"), "");
        if cfg!(windows) {
            assert_eq!(of("/W/Firm/x"), "work");
        }
    }

    #[test]
    fn who_pays_is_read_per_account() {
        let config = json!({"default_account_pays": "subscription", "accounts": {
            "api": {"dir": "/c/api", "pays": "api-key"}, "open": {"dir": "/c/open", "pays": "??"}}});
        assert_eq!(pays(&config, ""), Some(Pays::Subscription));
        assert_eq!(pays(&config, &text(&default_dir())), Some(Pays::Subscription));
        assert_eq!(pays(&config, "/c/api"), Some(Pays::ApiKey));
        assert_eq!(pays(&config, "/c/open"), None);
        assert_eq!(pays(&config, "/c/elsewhere"), None);
        assert_eq!(pays(&json!({}), ""), None);
    }

    #[test]
    fn names_are_safe_in_a_path() {
        assert!(valid("work") && valid("my-firm_2"));
        assert!(!["", "default", "a b", "../x", "a/b", "ş"].iter().any(|n| valid(n)));
    }
}
