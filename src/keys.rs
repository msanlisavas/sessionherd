//! `sherd key`: commands get keys that Claude asks for by name and does not see.
use crate::{
    bulk, paths, providers,
    redact::{self, Redactor},
    sshkey::{self, KeyFile},
    sys, terminal,
    vault::{self, Key},
};
use crossterm::{
    event::{self, Event, KeyCode, KeyEventKind, KeyModifiers},
    terminal::{disable_raw_mode, enable_raw_mode},
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::{
    env, fs,
    io::{self, IsTerminal, Read, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc,
    },
    thread::{self, sleep},
    time::{Duration, Instant},
};

const HELP: &str = "sherd key: let commands use keys that Claude does not see

  sherd key                          The saved keys and the projects that may use them
  sherd key add NAME                 Save or replace a key
  sherd key import .env [--as shop]  Save what is in a file, as shop/NAME
  sherd key import id_ed25519        Save an SSH key file
  sherd key allow NAME               Allow a key in this folder
  sherd key remove NAME [...]        Delete keys, or all of them with --all
  sherd key log                      When which command used a key

  sherd key run NAME -- command      Run a command with the key in the variable NAME
      VAR=NAME                         in another variable
      shop/                            every key that begins with shop/
      --ssh NAME                       logs in with an SSH key, password or passphrase
      -- 'one text with $NAME'         runs it in a shell, which fills in the variable";

/// Set for ssh, which then starts sherd to ask for the password.
pub const ASKPASS_VAR: &str = "SESSIONHERD_ASKPASS";
/// Set when only the passphrase of an SSH key may be told, and not to a server that asks for a password.
pub const KEY_ONLY_VAR: &str = "SESSIONHERD_ASKPASS_KEY";
/// Begins what is allowed to use a key when that is an account and not a project.
pub const ACCOUNT: &str = "account:";
/// Stands for every project, but for no account: that a key pays is a choice of its own.
pub const EVERYWHERE: &str = "*";
const LOG_LIMIT: u64 = 1_000_000;

/// What the window shows and answers.
#[derive(Serialize, Deserialize, Default)]
struct Request {
    names: Vec<String>,
    project: String,
    command: String,
    refused: bool,
}

fn request_file(id: &str) -> PathBuf {
    paths::state().join("key-requests").join(format!("{id}.json"))
}

/// The repository around the current folder, or the folder itself.
fn project() -> String {
    project_of(&env::current_dir().unwrap_or_default())
}

fn project_of(folder: &Path) -> String {
    let here = fs::canonicalize(folder).unwrap_or(folder.to_path_buf());
    let root = here.ancestors().find(|d| d.join(".git").exists()).unwrap_or(&here);
    root.to_string_lossy().trim_start_matches(r"\\?\").to_string()
}

fn same_folder(a: &str, b: &str) -> bool {
    a == b || cfg!(windows) && a.eq_ignore_ascii_case(b)
}

fn allowed(key: &Key, project: &str) -> bool {
    let everywhere = |p: &str| p == EVERYWHERE && !project.starts_with(ACCOUNT);
    key.projects.iter().any(|p| everywhere(p) || same_folder(p, project))
}

/// Exactly these projects may use the key from now on. Accounts that pay with it stay.
pub fn set_projects(name: &str, projects: &[String]) -> Result<(), String> {
    let mut key = vault::get(name)?.ok_or_else(|| format!("there is no key {name}"))?;
    let (mut new, old): (Vec<_>, Vec<_>) = key.projects.into_iter().partition(|p| p.starts_with(ACCOUNT));
    for wanted in projects {
        // A folder that is gone for now, such as one on another drive, keeps its permission.
        let one = if wanted == EVERYWHERE || old.contains(wanted) {
            wanted.clone()
        } else if Path::new(wanted).is_absolute() && Path::new(wanted).is_dir() {
            project_of(Path::new(wanted))
        } else {
            return Err(format!("there is no folder {}", paths::clean(wanted)));
        };
        if !new.iter().any(|p| same_folder(p, &one)) {
            new.push(one);
        }
    }
    key.projects = new;
    vault::set(name, &key)
}

pub fn allow(name: &str, project: &str) -> Result<(), String> {
    let mut key = vault::get(name)?.ok_or_else(|| format!("there is no key {name}"))?;
    if !allowed(&key, project) {
        key.projects.push(project.to_string());
        vault::set(name, &key)?;
    }
    Ok(())
}

/// What the pages show. Never the key itself.
#[derive(Serialize, Clone, Debug, Default)]
pub struct Overview {
    pub name: String,
    pub projects: Vec<String>,
    pub hidden: bool,
    /// It is an SSH key.
    pub ssh: bool,
    pub error: Option<String>,
}

pub fn overview() -> Vec<Overview> {
    let one = |name: String| match vault::get(&name) {
        Ok(key) => {
            let key = key?;
            let ssh = sshkey::is_saved(&key.value);
            Some(Overview { name, projects: key.projects, hidden: key.hide, ssh, error: None })
        }
        Err(e) => Some(Overview { name, error: Some(e), ..Default::default() }),
    };
    vault::names().into_iter().filter_map(one).collect()
}

/// How the lists call a place that may use a key.
pub fn place_name(place: &str) -> String {
    if place == EVERYWHERE {
        return "every project".into();
    }
    match place.strip_prefix(ACCOUNT) {
        Some(_) if providers::at(place).is_some() => {
            providers::at(place).map_or(String::new(), |p| format!("sessions with {}", p.name))
        }
        Some(account) => format!("account {}", paths::clean(account)),
        None => paths::clean(&paths::with_tilde(place)),
    }
}

/// Saves what a person typed. Permissions of the old value stay. True if commands may show it.
pub fn save(
    name: &str,
    value: &str,
    passphrase: Option<&str>,
    project: Option<&str>,
) -> Result<bool, String> {
    let ssh = sshkey::read(value)?;
    let passphrase = passphrase.filter(|p| ssh.is_some() && !p.is_empty()).map(String::from);
    let value = ssh.clone().unwrap_or_else(|| value.trim().to_string());
    if value.is_empty() {
        return Err("nothing was typed".into());
    }
    // Whoever pasted the first line of a file expects the rest to be saved too.
    if ssh.is_none() && (value.contains('\n') || value.starts_with("-----BEGIN")) {
        return Err("only a single line or a whole SSH key can be saved".into());
    }
    if let Some(why) = vault::problem() {
        return Err(why.into());
    }
    let mut projects = vault::get(name).ok().flatten().map(|k| k.projects).unwrap_or_default();
    if let Some(project) = project.filter(|new| !projects.iter().any(|p| same_folder(p, new))) {
        projects.push(project.to_string());
    }
    let short = value.len() < redact::SHORTEST;
    vault::set(name, &Key { value, projects, hide: !short, passphrase })?;
    Ok(short)
}

pub fn disallow(name: &str, project: &str) -> Result<(), String> {
    let mut key = vault::get(name)?.ok_or_else(|| format!("there is no key {name}"))?;
    key.projects.retain(|p| !same_folder(p, project));
    vault::set(name, &key)
}

/// The key an account pays with, if the person allowed that.
pub fn for_account(name: &str, account: &str) -> Result<String, String> {
    match vault::get(name)? {
        Some(key) if allowed(&key, account) => Ok(key.value),
        Some(_) => Err(format!("{name} is not allowed for it. Use: sherd account pays")),
        None => Err(format!("there is no key {name}")),
    }
}

/// Asks the person whether an account may use a key, and for the key if it is not saved yet.
pub fn permit(name: &str, account: &str) -> Result<i32, String> {
    if !vault::valid(name) {
        return Err(format!("{} is no name for a key", paths::clean(name)));
    }
    if for_account(name, account).is_ok() {
        return Ok(0);
    }
    if let Some(why) = vault::problem() {
        return Err(why.into());
    }
    if by_hand() {
        return Ok(!settle(name, account, "") as i32);
    }
    ask(vec![name.into()], account.into(), "", false)
}

/// A person at a terminal, not a program and not Claude.
pub fn by_hand() -> bool {
    env::var_os("CLAUDECODE").is_none() && io::stdin().is_terminal() && io::stdout().is_terminal()
}

pub fn main(args: &[String]) -> Result<i32, String> {
    sshkey::sweep();
    let Some((command, rest)) = args.split_first() else {
        return list();
    };
    let names = || match rest.iter().find(|n| !vault::valid(n)) {
        None if rest.is_empty() => Err("the name of the key is missing".to_string()),
        None => Ok(rest.to_vec()),
        Some(bad) => Err(format!("{} is no name for a key", paths::clean(bad))),
    };
    match command.as_str() {
        "run" => run(rest),
        "list" => list(),
        "add" => {
            if let Some(why) = vault::problem() {
                return Err(why.into());
            }
            if by_hand() {
                return Ok(names()?.iter().all(|n| ask_key(n, &project(), "")) as i32 ^ 1);
            }
            ask(names()?, project(), "", true)
        }
        "allow" => {
            let names = names()?;
            for name in &names {
                if vault::get(name)?.is_none() {
                    return Err(format!("there is no key {name}"));
                }
            }
            if !by_hand() {
                return ask(names, project(), "", false);
            }
            for name in &names {
                allow(name, &project())?;
                println!("Allowed in {}: {name}", paths::with_tilde(&project()));
            }
            Ok(0)
        }
        "import" => import(rest),
        "remove" | "rm" => {
            if !by_hand() && !cfg!(debug_assertions) {
                return Err("only you can delete keys, in a terminal of your own".into());
            }
            let all = rest == ["--all"];
            for name in if all { vault::names() } else { names()? } {
                vault::remove(&name)?;
                println!("Removed {name}");
            }
            Ok(0)
        }
        "log" => {
            let text = fs::read_to_string(log_file()).unwrap_or_default();
            let lines: Vec<&str> = text.lines().collect();
            for line in &lines[lines.len().saturating_sub(50)..] {
                let Ok(l) = serde_json::from_str::<serde_json::Value>(line) else {
                    continue;
                };
                let of = |field: &str| l[field].as_str().unwrap_or_default();
                let at = bulk::age(l["at"].as_u64().unwrap_or(0));
                let folder = paths::with_tilde(of("project"));
                println!("{at:>8}  {}  {}  {}", of("keys"), paths::short(&folder, 40), of("command"));
            }
            if lines.is_empty() {
                println!("No key was used yet.");
            }
            Ok(0)
        }
        // The window that `ask` opens.
        "answer" => Ok(answer(rest.first().map_or("", String::as_str))),
        "help" | "--help" | "-h" => {
            println!("{HELP}");
            Ok(0)
        }
        _ => Err(format!("unknown command key {}. See sherd key help", paths::clean(command))),
    }
}

fn list() -> Result<i32, String> {
    let names = vault::names();
    if names.is_empty() {
        println!("No keys saved yet. Save one with: sherd key add NAME");
        println!("Or tell Claude what you want to do: it asks for the key in a window of its own.");
        return Ok(0);
    }
    for name in names {
        match vault::get(&name) {
            Ok(Some(key)) => {
                let folders: Vec<_> = key.projects.iter().map(|p| place_name(p)).collect();
                let shown = match key.hide {
                    true if sshkey::is_saved(&key.value) => "  (SSH key)",
                    true => "",
                    false => "  (shown in output)",
                };
                let folders = if folders.is_empty() { "no project yet".into() } else { folders.join(", ") };
                println!("{name}  {folders}{shown}");
            }
            Ok(None) => {}
            Err(e) => println!("{name}  ! {e}"),
        }
    }
    Ok(0)
}

// ---- Saving what is in a .env file ----

fn parse_env(text: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for line in text.trim_start_matches('\u{feff}').lines() {
        let line = line.trim();
        let line = line.strip_prefix("export ").unwrap_or(line);
        let Some((name, value)) = line.split_once('=').filter(|_| !line.starts_with('#')) else {
            continue;
        };
        let value = value.trim();
        let quote = value.chars().next().filter(|c| "\"'".contains(*c));
        let value = match quote.and_then(|q| value[1..].split_once(q)) {
            Some((inside, _)) => inside,
            None => value.split(" #").next().unwrap_or_default().trim(),
        };
        out.push((name.trim().to_string(), value.to_string()));
    }
    out
}

/// Whether a line of a .env file is a secret and not a setting.
fn is_secret(name: &str, value: &str) -> bool {
    const WORDS: &[&str] = &["KEY", "SECRET", "TOKEN", "PASS", "PWD", "AUTH", "CREDENTIAL", "PRIVATE", "DSN"];
    let name = name.to_ascii_uppercase();
    let random = value.len() >= 20
        && value.chars().any(|c| c.is_ascii_digit())
        && value.chars().any(|c| c.is_ascii_alphabetic())
        && !value.contains([' ', '/', '.']);
    let login = value.split_once("://").is_some_and(|(_, rest)| rest.contains('@'));
    value.len() >= redact::SHORTEST && (random || login || WORDS.iter().any(|w| name.contains(w)))
}

/// The names of what was in a .env file.
#[derive(Default)]
pub struct Imported {
    pub hidden: Vec<String>,
    pub shown: Vec<String>,
    /// Not saved, and why.
    pub kept: Vec<String>,
}

/// Saves the lines of a .env file as `group/NAME`.
pub fn import_env(text: &str, group: &str, project: Option<&str>) -> Result<Imported, String> {
    if let Some(why) = vault::problem() {
        return Err(why.into());
    }
    let mut out = Imported::default();
    for (variable, value) in parse_env(text) {
        let name = format!("{group}/{variable}");
        if value.is_empty() || !is_variable(&variable) || !vault::valid(&name) {
            out.kept.push(format!("{} (empty or not a usable name)", paths::short(&variable, 40)));
            continue;
        }
        let old = vault::get(&name)?;
        // Another program must not be able to swap a key the person saved.
        if old.as_ref().is_some_and(|k| k.value != value) {
            out.kept
                .push(format!("{variable} (another value is saved; change it with sherd key add {name})"));
            continue;
        }
        let hide = is_secret(&variable, &value);
        let mut key = old.unwrap_or(Key { value, hide, ..Default::default() });
        if let Some(project) = project.filter(|p| !allowed(&key, p)) {
            key.projects.push(project.into());
        }
        vault::set(&name, &key)?;
        if hide { &mut out.hidden } else { &mut out.shown }.push(variable);
    }
    Ok(out)
}

fn import_ssh(path: &str, key: &str, name: Option<String>, project: &str) -> Result<i32, String> {
    let file = Path::new(path).file_name().unwrap_or_default().to_string_lossy();
    let name = name.unwrap_or_else(|| file.trim_end_matches(".pem").trim_end_matches(".key").to_string());
    if !vault::valid(&name) {
        return Err(format!("{} is no name for a key. Choose one: --as my-server", paths::clean(&name)));
    }
    let old = vault::get(&name)?;
    // Another program must not be able to swap a key the person saved.
    if old.as_ref().is_some_and(|k| k.value != key) {
        return Err(format!("another key is saved as {name}. Choose a name: --as my-server"));
    }
    let passphrase = old.and_then(|k| k.passphrase);
    save(&name, key, passphrase.as_deref(), Some(project))?;
    println!("Saved the SSH key {name} for {}", paths::with_tilde(project));
    if sshkey::locked(key) && passphrase.is_none() {
        println!("It has a passphrase, which is still missing. Add it in sherd ui: Keys, then Replace");
    }
    println!("Use it with: sherd key run --ssh {name} -- ssh me@example.com");
    Ok(0)
}

fn import(args: &[String]) -> Result<i32, String> {
    let project = project();
    let folder = Path::new(&project).file_name().unwrap_or_default().to_string_lossy();
    let (path, group) = match args {
        [path] => (path, folder.replace(|c: char| !c.is_ascii_alphanumeric() && !"_.-".contains(c), "-")),
        [path, flag, group] if flag == "--as" => (path, group.trim_end_matches('/').to_string()),
        _ => return Err("use: sherd key import .env [--as shop], or the file of an SSH key".into()),
    };
    let text = fs::read(path).map_err(|e| format!("{path}: {e}"))?;
    let text = paths::decode(&text);
    if let Some(key) = sshkey::read(&text)? {
        return import_ssh(path, &key, args.get(2).map(|_| group), &project);
    }
    let Imported { hidden, shown, kept } = import_env(&text, &group, Some(&project))?;
    if hidden.len() + shown.len() == 0 && kept.is_empty() {
        return Err(format!("{path} has no lines like NAME=value"));
    }
    println!("Saved as {group}/ for {}", paths::with_tilde(&project));
    for (what, list) in [("secret", hidden), ("settings, shown in output", shown), ("not saved", kept)] {
        if !list.is_empty() {
            println!("  {what}: {}", list.join(", "));
        }
    }
    println!("Use them with: sherd key run {group}/ -- <command>");
    println!("{path} still contains them. Delete it once everything runs this way.");
    Ok(0)
}

// ---- Running a command ----

fn is_variable(name: &str) -> bool {
    !name.starts_with(|c: char| c.is_ascii_digit())
        && !name.is_empty()
        && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// What `run` was asked for: variables with the key for each, the key for ssh, and the command.
#[derive(Debug, PartialEq, Default)]
struct Plan {
    variables: Vec<(String, String)>,
    ssh: Option<String>,
    command: Vec<String>,
}

fn plan(args: &[String], saved: &[String]) -> Result<Plan, String> {
    let split = args.iter().position(|a| a == "--").ok_or("write -- between the keys and the command")?;
    let mut plan = Plan { command: args[split + 1..].to_vec(), ..Default::default() };
    if plan.command.is_empty() {
        return Err("the command is missing".into());
    }
    let mut words = args[..split].iter();
    while let Some(word) = words.next() {
        if word == "--ssh" {
            let name = words.next().filter(|n| vault::valid(n)).ok_or("the key for --ssh is missing")?;
            plan.ssh = Some(name.clone());
        } else if let Some(group) = word.strip_suffix('/') {
            let before = plan.variables.len();
            for name in saved.iter().filter(|n| n.starts_with(word.as_str())) {
                plan.variables.push((name.rsplit('/').next().unwrap_or(name).to_string(), name.clone()));
            }
            if plan.variables.len() == before {
                return Err(format!("no key begins with {}/", paths::clean(group)));
            }
        } else {
            let last = word.rsplit('/').next().unwrap_or(word);
            let (variable, name) = word.split_once('=').unwrap_or((last, word));
            if !vault::valid(name) {
                return Err(format!("{} is no name for a key", paths::clean(name)));
            }
            plan.variables.push((variable.to_string(), name.to_string()));
        }
    }
    if let Some((bad, name)) = plan.variables.iter().find(|(v, _)| !is_variable(v)) {
        return Err(format!("{} cannot be a variable; write VARIABLE={name}", paths::clean(bad)));
    }
    if plan.variables.is_empty() && plan.ssh.is_none() {
        return Err("the name of the key is missing".into());
    }
    Ok(plan)
}

/// Finds `npm` as npm.cmd too, which Windows does not do by itself.
fn program(name: &str) -> PathBuf {
    let plain = PathBuf::from(name);
    if !cfg!(windows) || plain.extension().is_some() {
        return plain;
    }
    let near = name.contains(['/', '\\']);
    let dirs: Vec<PathBuf> = match env::var_os("PATH") {
        Some(path) if !near => env::split_paths(&path).collect(),
        _ => vec![PathBuf::new()],
    };
    let found = dirs.iter().flat_map(|d| ["exe", "cmd", "bat"].map(|e| d.join(format!("{name}.{e}"))));
    found.into_iter().find(|p| p.is_file()).unwrap_or(plain)
}

fn command_for(words: &[String]) -> Command {
    if let [text] = words {
        if text.contains(char::is_whitespace) && !Path::new(text).exists() {
            let shell = program("sh");
            // Without Git for Windows there is no sh.
            let (shell, flag) = if cfg!(windows) && !shell.is_file() {
                (program("powershell"), "-Command")
            } else {
                (shell, "-c")
            };
            let mut command = Command::new(shell);
            command.args([flag, text]);
            return command;
        }
    }
    let mut command = Command::new(program(&words[0]));
    command.args(&words[1..]);
    command
}

fn run(args: &[String]) -> Result<i32, String> {
    let plan = plan(args, &vault::names())?;
    let project = project();
    let wanted: Vec<&String> = plan.variables.iter().map(|(_, n)| n).chain(&plan.ssh).collect();
    let mut open: Vec<String> = Vec::new();
    for &name in &wanted {
        if !vault::get(name)?.is_some_and(|k| allowed(&k, &project)) && !open.contains(name) {
            open.push(name.clone());
        }
    }
    if !open.is_empty() {
        if let Some(why) = vault::problem() {
            return Err(why.into());
        }
        let code = if by_hand() {
            open.iter().all(|n| settle(n, &project, "")) as i32 ^ 1
        } else {
            ask(open, project.clone(), &plan.command.join(" "), false)?
        };
        if code != 0 {
            return Ok(code);
        }
    }

    let mut redactor = Redactor::default();
    let mut fetch = |name: &str| -> Result<Key, String> {
        let key = vault::get(name)?.ok_or_else(|| format!("there is no key {name}"))?;
        if key.hide {
            redactor.add(name, &key.value);
        }
        if let Some(passphrase) = &key.passphrase {
            redactor.add(name, passphrase);
        }
        Ok(key)
    };
    let login = plan.ssh.as_deref().map(&mut fetch).transpose()?;
    // Deleted at the end of this function, when the command is done.
    let key_file = match &login {
        Some(key) if sshkey::is_saved(&key.value) => Some(KeyFile::new(&key.value)?),
        _ => None,
    };
    let mut command = match &key_file {
        Some(file) => {
            let mut command = command_for(&file.add_to(&plan.command));
            command.env("GIT_SSH_COMMAND", file.command()).env("RSYNC_RSH", file.command());
            command.env("SSH_KEY_FILE", file.path());
            command
        }
        None => command_for(&plan.command),
    };
    for (variable, name) in &plan.variables {
        command.env(variable, fetch(name)?.value);
    }
    if let Some(login) = login {
        let me = env::current_exe().map_err(|e| e.to_string())?;
        command
            .env(
                ASKPASS_VAR,
                if key_file.is_some() { login.passphrase.unwrap_or_default() } else { login.value },
            )
            // The ssh of Git for Windows takes forward slashes only, the one of Windows both.
            .env("SSH_ASKPASS", me.to_string_lossy().replace('\\', if cfg!(windows) { "/" } else { "\\" }))
            .env("SSH_ASKPASS_REQUIRE", "force");
        if key_file.is_some() {
            command.env(KEY_ONLY_VAR, "1");
        }
        if env::var_os("DISPLAY").is_none() {
            command.env("DISPLAY", ":0");
        }
    }
    let names: Vec<&str> = wanted.iter().map(|n| n.as_str()).collect();
    log(&names.join(", "), &project, &redactor.text(&plan.command.join(" ")));

    // At a terminal of their own a person sees the program as it is, with colours and questions.
    if by_hand() && io::stderr().is_terminal() {
        if key_file.is_some() {
            // Ctrl+C would end this program before it has deleted the file.
            sys::leave_ctrl_c_to_child();
        }
        let status = command.status().map_err(|e| cannot_start(&plan.command[0], e))?;
        return Ok(status.code().unwrap_or(1));
    }
    sys::keep_output();
    let mut child = command
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| cannot_start(&plan.command[0], e))?;
    // Claude Code ends only this program when a command takes too long.
    let tree = sys::Tree::new(&child);
    tree.tie(true);
    // The command holds the keys now and must not keep its pipes open through this one.
    drop(command);
    let last = Arc::new(AtomicU64::new(0));
    let mut pumps = Vec::new();
    if let Some(from) = child.stdout.take() {
        pumps.push(pump(from, io::stdout(), redactor.clone(), last.clone()));
    }
    if let Some(from) = child.stderr.take() {
        pumps.push(pump(from, io::stderr(), redactor, last.clone()));
    }
    let status = child.wait().map_err(|e| e.to_string())?;
    // It ended by itself, so what it left running on purpose, such as a server, may stay.
    tree.tie(false);
    // Something it left in the background may keep the pipes open for ever.
    let ended = paths::now_ms();
    while pumps.iter().any(|p| !p.is_finished()) {
        if paths::now_ms() > ended.max(last.load(Ordering::Relaxed)) + 2000 {
            break;
        }
        sleep(Duration::from_millis(10));
    }
    Ok(status.code().unwrap_or(1))
}

fn cannot_start(name: &str, e: io::Error) -> String {
    format!("cannot start {}: {e}", paths::short(name, 80))
}

fn pump(
    mut from: impl Read + Send + 'static,
    mut to: impl Write + Send + 'static,
    mut redactor: Redactor,
    last: Arc<AtomicU64>,
) -> thread::JoinHandle<()> {
    thread::spawn(move || {
        let mut buffer = [0; 16 * 1024];
        loop {
            let read = match from.read(&mut buffer) {
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Ok(n) if n > 0 => n,
                _ => break,
            };
            last.store(paths::now_ms(), Ordering::Relaxed);
            // Go on reading when nobody listens, or the command would hang.
            let _ = to.write_all(&redactor.feed(&buffer[..read])).and_then(|_| to.flush());
        }
        let _ = to.write_all(&redactor.finish()).and_then(|_| to.flush());
    })
}

/// ssh starts sherd with its question as the only argument. Answers those for a password, and no others:
/// a new server must not be trusted, or a one-time code be sent a password, without anybody looking.
pub fn askpass(question: &str) -> i32 {
    let q = question.to_lowercase();
    let key_only = env::var_os(KEY_ONLY_VAR).is_some();
    let wanted = q.contains("passphrase") || q.contains("password") && !key_only;
    match env::var(ASKPASS_VAR) {
        Ok(value) if wanted && !value.is_empty() && !q.contains("yes/no") => {
            println!("{value}");
            0
        }
        _ => {
            eprintln!("sherd: not answered: {}", paths::clean(question));
            if q.contains("passphrase") {
                eprintln!(
                    "sherd: the passphrase of this key is not saved. Add it in sherd ui: Keys, then Replace."
                );
            }
            if q.contains("yes/no") {
                eprintln!("sherd: this server is new. Connect to it once yourself to check that it is the right one.");
            }
            1
        }
    }
}

fn log_file() -> PathBuf {
    paths::state().join("keys.log")
}

fn log(keys: &str, project: &str, command: &str) {
    let path = log_file();
    if fs::metadata(&path).is_ok_and(|m| m.len() > LOG_LIMIT) {
        let _ = fs::rename(&path, path.with_extension("log.old"));
    }
    let line = json!({"at": paths::now_ms(), "keys": keys, "project": project, "command": paths::short(command, 200)});
    let _ = paths::make_dir(&paths::state());
    let mut options = fs::OpenOptions::new();
    options.append(true).create(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    if let Ok(mut file) = options.open(path) {
        let _ = writeln!(file, "{line}");
    }
}

// ---- Asking the person ----

/// Opens a window and waits for the answer. `replace` asks for the key even when there is one.
fn ask(names: Vec<String>, project: String, command: &str, replace: bool) -> Result<i32, String> {
    let list = names.join(" ");
    let todo =
        if names.iter().any(|n| replace || !matches!(vault::get(n), Ok(Some(_)))) { "add" } else { "allow" };
    let id = format!("{}-{}", std::process::id(), paths::now_ms());
    let file = request_file(&id);
    let request =
        Request { names, project: project.clone(), command: paths::short(command, 300), refused: false };
    paths::write_json(&file, &request).map_err(|e| e.to_string())?;
    let mut args = vec!["key", "answer", id.as_str()];
    if replace {
        args.push("--replace");
    }
    if !terminal::popup(&args) {
        let _ = fs::remove_file(&file);
        if let Some(account) = project.strip_prefix(ACCOUNT) {
            eprintln!(
                "sherd: no window could be opened. The person has to run this in a terminal of their own:"
            );
            match providers::at(&project) {
                Some(p) => eprintln!("  sherd new <folder> --with {}", p.id),
                None => eprintln!("  sherd account pays {account} api-key {list}"),
            }
            return Ok(3);
        }
        eprintln!("sherd: no window could be opened. The person has to run this in a terminal of their own,");
        eprintln!("in the folder {}:", paths::clean(&project));
        eprintln!("  sherd key {todo} {list}");
        eprintln!("Then run the same command again. Never ask for the key in the chat.");
        return Ok(3);
    }
    eprintln!("sherd: a window asks the person for {list}");
    // Claude's own commands end after two minutes.
    let end = Instant::now() + Duration::from_secs(paths::secs("SESSIONHERD_KEY_WAIT_SECS", 100));
    loop {
        match paths::read_json::<Request>(&file) {
            // The window removes the request when everything is settled.
            None if !file.exists() => return Ok(0),
            Some(r) if r.refused => {
                let _ = fs::remove_file(&file);
                eprintln!("sherd: the person refused. Do not try again unless they say so.");
                return Ok(4);
            }
            _ if Instant::now() > end => {
                eprintln!("sherd: no answer yet. The window stays open: once it is answered, run the same command again.");
                return Ok(3);
            }
            _ => sleep(Duration::from_millis(150)),
        }
    }
}

/// The window itself.
fn answer(id: &str) -> i32 {
    let file = request_file(id);
    let known = id.chars().all(|c| c.is_ascii_digit() || c == '-');
    let Some(mut request) = paths::read_json::<Request>(&file).filter(|_| known && !id.is_empty()) else {
        eprintln!("sherd: this question is no longer open");
        return 1;
    };
    let replace = env::args().any(|a| a == "--replace");
    with_keys(ignore_typing);
    let settled = request.names.iter().all(|name| {
        if replace {
            ask_key(name, &request.project, &request.command)
        } else {
            settle(name, &request.project, &request.command)
        }
    });
    if settled {
        let _ = fs::remove_file(&file);
    } else {
        request.refused = true;
        let _ = paths::write_json(&file, &request);
    }
    sleep(Duration::from_millis(1200));
    !settled as i32
}

/// Asks for a key that is not saved yet, or whether a saved one may be used here.
fn settle(name: &str, project: &str, command: &str) -> bool {
    match vault::get(name) {
        Ok(Some(key)) if allowed(&key, project) => true,
        Ok(Some(_)) => ask_allow(name, project, command),
        Ok(None) => ask_key(name, project, command),
        Err(e) => {
            say(&format!("  ! {e}\n"));
            false
        }
    }
}

/// The terminal, also when the standard output goes elsewhere.
fn say(text: &str) {
    let device = if cfg!(windows) { "CONOUT$" } else { "/dev/tty" };
    // A console refuses to be opened for writing only.
    let opened = fs::OpenOptions::new().read(true).write(true).open(device);
    let text = text.replace('\n', "\r\n");
    let _ = match opened {
        Ok(mut out) => out.write_all(text.as_bytes()),
        Err(_) => io::stderr().write_all(text.as_bytes()),
    };
}

fn intro(title: &str, name: &str, project: &str, command: &str) {
    let mut text = format!("\n  {title}\n\n      {}\n\n", paths::clean(name));
    text += &match project.strip_prefix(ACCOUNT) {
        Some(_) if providers::at(project).is_some() => format!("  For   {}\n", place_name(project)),
        Some(account) => format!("  To pay for the Claude account   {}\n", paths::clean(account)),
        None => format!("  Project   {}\n", paths::clean(&paths::with_tilde(project))),
    };
    if !command.is_empty() {
        text += &format!("  Command   {}\n", paths::clean(command));
    }
    say(&(text + "\n"));
}

fn ask_allow(name: &str, project: &str, command: &str) -> bool {
    let account = project.starts_with(ACCOUNT);
    let who = match providers::at(project) {
        Some(p) => format!("sessions with {}", p.name),
        None => format!("this {}", if account { "account" } else { "project" }),
    };
    intro(&format!("May {who} use a key you saved?"), name, project, command);
    say(if account {
        "  Its sessions then pay with this key."
    } else {
        "  Commands in this project can then use it without asking again."
    });
    say("\n\n  y = allow    n = refuse  ");
    let yes = with_keys(|| loop {
        match key(None) {
            Input::Key(KeyCode::Char('y' | 'Y'), _) => return true,
            Input::Key(KeyCode::Char('n' | 'N') | KeyCode::Esc, _) | Input::Gone => return false,
            _ => {}
        }
    });
    let done = yes && allow(name, project).map_err(|e| say(&format!("\n  ! {e}\n"))).is_ok();
    say(if done { "\n\n  Allowed.\n" } else { "\n\n  Refused.\n" });
    done
}

fn ask_key(name: &str, project: &str, command: &str) -> bool {
    let old = vault::get(name).ok().flatten();
    let title = if old.is_some() { "A new value for a key you saved" } else { "A key is needed" };
    intro(title, name, project, command);
    say("  Paste it here and press Enter. It is encrypted on this computer and stays out of the chat.\n  Esc refuses.\n\n");
    loop {
        let Some(value) = with_keys(read_hidden) else {
            say("\n\n  Nothing was saved.\n");
            return false;
        };
        let value = value.trim().to_string();
        if value.is_empty() {
            say("\n  That was empty. Paste the key:\n");
            continue;
        }
        // Whoever pasted the first line of a file expects the rest to be saved too.
        if value.contains('\n') || value.starts_with("-----BEGIN") {
            say("\n  Only a single line can be pasted here. To save an SSH key file, press Esc\n  and drop it on the page Keys of sherd ui. Or paste the key here:\n");
            continue;
        }
        let count = value.chars().count();
        let short = match save(name, &value, None, Some(project)) {
            Ok(short) => short,
            Err(e) => {
                say(&format!("\n\n  ! Not saved: {e}\n"));
                return false;
            }
        };
        say(&format!("\n\n  Saved, {count} characters. It can be used now.\n"));
        if short {
            say("  It is very short, so it cannot be hidden if a command prints it.\n");
        }
        return true;
    }
}

/// The window comes to the front by itself. What the person was typing elsewhere must not answer it.
fn ignore_typing() {
    while let Input::Key(..) = key(Some(Duration::from_millis(700))) {}
}

fn with_keys<T>(work: impl FnOnce() -> T) -> T {
    let raw = enable_raw_mode().is_ok();
    let result = work();
    if raw {
        let _ = disable_raw_mode();
    }
    result
}

#[derive(Clone, Copy)]
enum Input {
    Key(KeyCode, KeyModifiers),
    /// Nothing was pressed in time.
    Quiet,
    /// The terminal is gone, or Ctrl+C.
    Gone,
}

/// The next key that is pressed. Letting go of one is no key: it follows every Enter.
fn key(wait: Option<Duration>) -> Input {
    let end = wait.map(|w| Instant::now() + w);
    loop {
        if let Some(end) = end {
            match event::poll(end.saturating_duration_since(Instant::now())) {
                Ok(true) => {}
                Ok(false) => return Input::Quiet,
                Err(_) => return Input::Gone,
            }
        }
        match event::read() {
            Ok(Event::Key(k)) if k.kind != KeyEventKind::Release => {
                let stop = k.modifiers.contains(KeyModifiers::CONTROL) && k.code == KeyCode::Char('c');
                return if stop { Input::Gone } else { Input::Key(k.code, k.modifiers) };
            }
            Ok(_) => {}
            Err(_) => return Input::Gone,
        }
    }
}

/// Something secret that a person types in this terminal.
pub fn ask_hidden(question: &str) -> Option<String> {
    say(question);
    let value = with_keys(read_hidden);
    say("\n\n");
    value.filter(|v| !v.trim().is_empty())
}

fn read_hidden() -> Option<String> {
    let mut value = String::new();
    let mut ahead = None;
    loop {
        // Redraw once per paste, not once per character.
        let mut next = ahead.take().unwrap_or_else(|| key(Some(Duration::from_millis(20))));
        if matches!(next, Input::Quiet) {
            let count = value.chars().count();
            say(&format!("\r  > {count} {}   ", if count == 1 { "character" } else { "characters" }));
            next = key(None);
        }
        let Input::Key(code, modifiers) = next else {
            return None;
        };
        match code {
            KeyCode::Esc => return None,
            // More right behind it means a paste of several lines.
            KeyCode::Enter => match key(Some(Duration::from_millis(80))) {
                Input::Quiet => return Some(value),
                more => {
                    value.push('\n');
                    ahead = Some(more);
                }
            },
            KeyCode::Backspace => drop(value.pop()),
            KeyCode::Char('u') if modifiers == KeyModifiers::CONTROL => value.clear(),
            // AltGr arrives as Ctrl and Alt together.
            KeyCode::Char(c)
                if modifiers.contains(KeyModifiers::ALT) || !modifiers.contains(KeyModifiers::CONTROL) =>
            {
                value.push(c)
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words(text: &str) -> Vec<String> {
        text.split(' ').map(String::from).collect()
    }

    #[test]
    fn keys_and_variables() {
        let saved = words("shop/A shop/B shopping/C D");
        let pair = |a: &str, b: &str| (a.to_string(), b.to_string());
        let p = plan(&words("D X=shop/A shop/ --ssh box -- npm -- test"), &saved).unwrap();
        assert_eq!(
            p.variables,
            [pair("D", "D"), pair("X", "shop/A"), pair("A", "shop/A"), pair("B", "shop/B")]
        );
        assert_eq!((p.ssh.as_deref(), p.command), (Some("box"), words("npm -- test")));
        for bad in
            ["D npm test", "-- ls", "D --", "other/ -- ls", "my-key -- ls", "a=b=c -- ls", "--ssh -- ls"]
        {
            assert!(plan(&words(bad), &saved).is_err(), "{bad}");
        }
    }

    #[test]
    fn env_files_as_people_write_them() {
        let text =
            "\u{feff}# note\nexport A=1\nB = \"x # y\" # why\r\nC='q\"'\nD=a#b # c\nnothing\nE=\nF=a=b\n";
        let pairs: Vec<String> = parse_env(text).iter().map(|(n, v)| format!("{n}|{v}")).collect();
        assert_eq!(pairs, ["A|1", "B|x # y", "C|q\"", "D|a#b", "E|", "F|a=b"]);
    }

    #[test]
    fn settings_are_no_secrets() {
        for (n, v) in
            [("PORT", "3000"), ("NODE_ENV", "production"), ("URL", "https://example.com/a1b2c3d4e5f6")]
        {
            assert!(!is_secret(n, v), "{n}");
        }
        for (n, v) in
            [("DB_PASSWORD", "hunter2"), ("DATABASE_URL", "pg://a:b@c/d"), ("X", "a1b2c3d4e5f6a1b2c3d4e5")]
        {
            assert!(is_secret(n, v), "{n}");
        }
    }
}
