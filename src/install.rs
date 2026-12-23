//! `sherd install`, `uninstall` and `doctor`. Everything install adds, uninstall removes, and nothing else.
use crate::{accounts, asks, claude, cmd, deputy, paths, record, statusline, vault};
use serde_json::{json, Value};
use std::{
    env, fs, io,
    path::{Path, PathBuf},
    process::Command,
    sync::atomic::{AtomicBool, Ordering},
};

const BEGIN: &str = "# >>> sessionherd >>>";
const END: &str = "# <<< sessionherd <<<";
const SKILL_MARK: &str = "Installed by sessionherd";

/// Event, matcher, and how long Claude Code waits for the hook in seconds.
const EVENTS: &[(&str, Option<&str>, u64)] = &[
    ("SessionStart", None, 10),
    ("UserPromptSubmit", None, 10),
    ("PreToolUse", Some("AskUserQuestion"), deputy::HOLD_SECS + 30),
    ("PostToolUse", Some("Edit|Write|NotebookEdit"), 10),
    ("PermissionRequest", None, asks::WAIT_SECS + deputy::HOLD_SECS + 60),
    ("Stop", None, 10),
    ("StopFailure", None, 10),
    ("PostModelSwitch", None, 10),
    ("SessionEnd", None, 5),
];

fn exe_name() -> &'static str {
    if cfg!(windows) {
        "sherd.exe"
    } else {
        "sherd"
    }
}

/// The copy that hooks and shell functions point to.
pub fn installed() -> PathBuf {
    paths::state().join("bin").join(exe_name())
}

/// `/sherd`, and what Claude reads when a task needs a key.
const SKILLS: &[(&str, &str)] =
    &[("sherd", include_str!("skill.md")), ("sherd-keys", include_str!("skill-keys.md"))];

fn skill_file(dir: &Path, name: &str) -> PathBuf {
    dir.join("skills").join(name).join("SKILL.md")
}

fn skill(text: &str, sherd: &str) -> String {
    // Claude Code's Bash tool on Windows takes forward slashes too.
    let quoted = format!("\"{}\"", sherd.replace('\\', "/"));
    let (head, body) = text.split_once("\n---\n").unwrap_or_default();
    // The head is YAML, where the path stands in single quotes.
    let head = head.replace("{{sherd}}", &quoted.replace('\'', "''"));
    format!("{head}\n---\n{}", body.replace("{{sherd}}", &quoted))
}

/// Someone else's skill of the same name is not ours to change.
fn foreign_skill(path: &Path) -> bool {
    path.exists() && !fs::read(path).is_ok_and(|b| paths::decode(&b).contains(SKILL_MARK))
}

/// Set while a screen is shown, which printed lines would spoil.
pub static QUIET: AtomicBool = AtomicBool::new(false);

macro_rules! tell {
    ($($text:tt)*) => {
        if !QUIET.load(Ordering::Relaxed) {
            println!($($text)*);
        }
    };
}

fn is_ours(hook: &Value) -> bool {
    let program = hook["command"].as_str().unwrap_or_default().replace('\\', "/");
    program.ends_with(&format!("/{}", exe_name())) && hook["args"] == json!(["hook"])
}

pub fn without_hooks(mut settings: Value) -> Value {
    let Some(events) = settings.get_mut("hooks").and_then(Value::as_object_mut) else {
        return settings;
    };
    for groups in events.values_mut() {
        let Some(groups) = groups.as_array_mut() else {
            continue;
        };
        groups.retain_mut(|group| {
            let Some(hooks) = group.get_mut("hooks").and_then(Value::as_array_mut) else {
                return true;
            };
            let before = hooks.len();
            hooks.retain(|h| !is_ours(h));
            before == hooks.len() || !hooks.is_empty()
        });
    }
    events.retain(|_, groups| groups.as_array().is_none_or(|g| !g.is_empty()));
    if events.is_empty() {
        if let Some(root) = settings.as_object_mut() {
            root.shift_remove("hooks");
        }
    }
    settings
}

fn is_our_line(line: &Value) -> bool {
    let command = line["command"].as_str().unwrap_or_default().replace('"', "");
    command.ends_with(&format!("/{} statusline", exe_name()))
}

/// Claude Code runs it in Git Bash, or in PowerShell when there is no Git Bash.
fn line_command(sherd: &str, bash: bool) -> String {
    let path = sherd.replace('\\', "/");
    if path.chars().all(|c| c.is_alphanumeric() || "/:._-".contains(c)) {
        return format!("{path} statusline");
    }
    let call = if bash { "" } else { "& " };
    format!("{call}\"{path}\" statusline")
}

fn has_bash() -> bool {
    let known = ["ProgramFiles", "LOCALAPPDATA"].iter().filter_map(env::var_os).any(|d| {
        let d = PathBuf::from(d);
        d.join("Git/bin/bash.exe").exists() || d.join("Programs/Git/bin/bash.exe").exists()
    });
    let on_path =
        || env::var_os("PATH").is_some_and(|p| env::split_paths(&p).any(|d| d.join("git.exe").exists()));
    !cfg!(windows) || known || on_path()
}

/// The status line that ours replaced.
fn old_line_file(dir: &Path) -> PathBuf {
    let name = accounts::name_of(dir.to_str()).map_or(String::new(), |n| format!("-{n}"));
    paths::state().join(format!("statusline-before{name}.json"))
}

/// Sets our status line. False when the user has one of their own and did not ask to replace it.
pub fn with_line(settings: &mut Value, command: &str, replace: bool, keep: impl FnOnce(&Value)) -> bool {
    let old = settings.get("statusLine").filter(|l| !l.is_null() && !is_our_line(l));
    if let Some(old) = old {
        if !replace {
            return false;
        }
        keep(old);
    }
    settings["statusLine"] =
        json!({"type": "command", "command": command, "refreshInterval": statusline::REFRESH_SECS});
    true
}

pub fn without_line(settings: &mut Value, old: Option<Value>) {
    if !settings.get("statusLine").is_some_and(is_our_line) {
        return;
    }
    match (old, settings.as_object_mut()) {
        (Some(old), _) => settings["statusLine"] = old,
        (None, Some(root)) => drop(root.shift_remove("statusLine")),
        _ => {}
    }
}

pub fn with_hooks(settings: Value, program: &str) -> Result<Value, String> {
    let mut settings = without_hooks(settings);
    let root = settings.as_object_mut().ok_or("it is not a JSON object")?;
    let events = root.entry("hooks").or_insert_with(|| json!({}));
    let events = events.as_object_mut().ok_or("\"hooks\" is not an object")?;
    for (event, matcher, timeout) in EVENTS {
        let mut group =
            json!({"hooks": [{"type": "command", "command": program, "args": ["hook"], "timeout": timeout}]});
        if let Some(matcher) = matcher {
            group["matcher"] = json!(matcher);
        }
        let groups = events.entry(*event).or_insert_with(|| json!([]));
        groups.as_array_mut().ok_or(format!("\"hooks.{event}\" is not a list"))?.push(group);
    }
    Ok(settings)
}

/// Replaces or appends our block; an empty block removes it.
pub fn with_block(text: &str, block: &str) -> String {
    let newline = if text.contains("\r\n") { "\r\n" } else { "\n" };
    let mut out = text.to_string();
    if let (Some(from), Some(to)) = (text.find(BEGIN), text.find(END)) {
        if from < to {
            let rest = text[to + END.len()..].trim_start_matches(['\r', '\n']);
            out = format!("{}{rest}", &text[..from]);
        }
    }
    if block.is_empty() {
        return out;
    }
    if !out.is_empty() && !out.ends_with('\n') {
        out += newline;
    }
    out + &format!("{BEGIN}\n{block}\n{END}\n").replace('\n', newline)
}

struct Profile {
    path: PathBuf,
    block: String,
    /// PowerShell may not run scripts, so a profile would only print an error in every window.
    blocked: bool,
}

fn posix_block(sherd: &str) -> String {
    let q = format!("'{}'", sherd.replace('\\', "/").replace('\'', r"'\''"));
    // An alias would win over the function, or break its definition. It must go on an earlier line.
    format!(
        "unalias claude sherd 2>/dev/null || true\nsherd() {{ {q} \"$@\"; }}\nclaude() {{ if [ -x {q} ]; then {q} run \"$@\"; else command claude \"$@\"; fi; }}"
    )
}

/// The path as a PowerShell expression in plain ASCII: Windows PowerShell reads a profile without
/// a byte order mark in the system's old encoding.
fn powershell_path(path: &str) -> String {
    let quoted = path.replace('\'', "''");
    if path.is_ascii() {
        return format!("'{quoted}'");
    }
    let escaped: String = quoted
        .replace('\\', r"\\")
        .encode_utf16()
        .map(|u| if u < 128 { (u as u8 as char).to_string() } else { format!("\\u{u:04x}") })
        .collect();
    format!("([regex]::Unescape('{escaped}'))")
}

fn powershell_block(sherd: &str) -> String {
    let path = powershell_path(sherd);
    // $input keeps `... | claude -p` working. PowerShell turns a,b into a list, which is joined again.
    [
        &format!("function sherd {{ & {path} @args }}"),
        "function claude {",
        "  $real = Get-Command claude -CommandType Application -ErrorAction SilentlyContinue | Select-Object -First 1",
        "  $list = @($args | ForEach-Object { if ($_ -is [array]) { $_ -join ',' } else { $_ } })",
        "  if ($MyInvocation.ExpectingInput) { $input | & $real @list }",
        &format!("  elseif (Test-Path -LiteralPath {path}) {{ & {path} run @list }}"),
        "  else { & $real @list }",
        "}",
    ]
    .join("\n")
}

/// The profile of each PowerShell, and whether it may run it.
fn powershell_profiles() -> Vec<(PathBuf, bool)> {
    if let Some(p) = env::var_os("SESSIONHERD_PROFILE") {
        return vec![(p.into(), false)];
    }
    const ASK: &str =
        "[Console]::OutputEncoding=[Text.Encoding]::UTF8; $PROFILE.CurrentUserAllHosts; Get-ExecutionPolicy";
    ["powershell.exe", "pwsh.exe"]
        .iter()
        .filter_map(|shell| {
            // Documents may be redirected, so ask each PowerShell. The variable is a policy that only
            // holds for the terminal sherd was started from.
            let out = Command::new(shell)
                .args(["-NoProfile", "-NonInteractive", "-Command", ASK])
                .env_remove("PSExecutionPolicyPreference")
                .output()
                .ok()?;
            let text = paths::decode(&out.stdout);
            let mut lines = text.lines().map(str::trim).filter(|l| !l.is_empty());
            let path = lines.next()?.into();
            Some((path, matches!(lines.next(), Some("Restricted" | "AllSigned"))))
        })
        .collect()
}

/// A profile as text that can be written back byte for byte, whatever its encoding.
struct Text {
    text: String,
    encoding: Encoding,
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Encoding {
    Utf8,
    Utf16Le,
    Utf16Be,
    /// Unknown: every byte is one character.
    Bytes,
}

impl Text {
    fn read(bytes: &[u8]) -> Text {
        let wide = |unit: fn([u8; 2]) -> u16| {
            let units: Vec<u16> = bytes.chunks_exact(2).map(|b| unit([b[0], b[1]])).collect();
            String::from_utf16(&units).ok().filter(|_| bytes.len() % 2 == 0)
        };
        let (text, encoding) = match bytes {
            [0xff, 0xfe, ..] => (wide(u16::from_le_bytes), Encoding::Utf16Le),
            [0xfe, 0xff, ..] => (wide(u16::from_be_bytes), Encoding::Utf16Be),
            _ => (String::from_utf8(bytes.to_vec()).ok(), Encoding::Utf8),
        };
        match text {
            Some(text) => Text { text, encoding },
            None => Text { text: bytes.iter().map(|&b| b as char).collect(), encoding: Encoding::Bytes },
        }
    }

    /// The same file with our block replaced, or removed when `block` is empty.
    fn with(&self, block: &str) -> Vec<u8> {
        let block = match self.encoding {
            Encoding::Bytes => block.bytes().map(|b| b as char).collect(),
            _ => block.to_string(),
        };
        let text = with_block(&self.text, &block);
        match self.encoding {
            Encoding::Utf8 => text.into_bytes(),
            Encoding::Utf16Le => text.encode_utf16().flat_map(u16::to_le_bytes).collect(),
            Encoding::Utf16Be => text.encode_utf16().flat_map(u16::to_be_bytes).collect(),
            Encoding::Bytes => text.chars().map(|c| c as u8).collect(),
        }
    }
}

/// Changes our block in one profile. A file that cannot be read is an error, never an empty file.
fn edit_profile(path: &Path, block: &str) -> io::Result<()> {
    let before = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == io::ErrorKind::NotFound => Vec::new(),
        Err(e) => return Err(e),
    };
    replace(path, &before, &Text::read(&before).with(block))
}

fn profiles(sherd: &str) -> Vec<Profile> {
    let home = paths::user_home();
    let mut out = Vec::new();
    if cfg!(windows) {
        for (path, blocked) in powershell_profiles() {
            out.push(Profile { path, block: powershell_block(sherd), blocked });
        }
    }
    for (file, always) in [(".bashrc", cfg!(target_os = "linux")), (".zshrc", cfg!(target_os = "macos"))] {
        let path = home.join(file);
        if always || path.exists() {
            out.push(Profile { path, block: posix_block(sherd), blocked: false });
        }
    }
    let fish = home.join(".config").join("fish");
    if fish.is_dir() {
        let q = format!("'{}'", sherd.replace('\\', "/").replace('\'', r"\'"));
        out.push(Profile {
            path: fish.join("conf.d").join("sessionherd.fish"),
            block: format!("function sherd; {q} $argv; end\nfunction claude; if test -x {q}; {q} run $argv; else; command claude $argv; end; end"),
            blocked: false,
        });
    }
    out
}

/// What opens the list at login: a file and its content.
fn login_file(sherd: &str) -> Option<(PathBuf, String)> {
    let home = paths::user_home();
    if cfg!(windows) {
        let startup =
            PathBuf::from(env::var_os("APPDATA")?).join(r"Microsoft\Windows\Start Menu\Programs\Startup");
        let line = format!(
            "@echo off\r\nchcp 65001 >nul\r\nstart \"\" \"{}\" at-login\r\n",
            sherd.replace('%', "%%")
        );
        return Some((startup.join("sessionherd.cmd"), line));
    }
    if cfg!(target_os = "macos") {
        let xml = |s: &str| s.replace('&', "&amp;").replace('<', "&lt;");
        let script = format!("tell application \"Terminal\" to do script \"'{sherd}' at-login\"");
        return Some((
            home.join("Library/LaunchAgents/io.github.sessionherd.plist"),
            format!("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n<plist version=\"1.0\"><dict><key>Label</key><string>io.github.sessionherd</string><key>RunAtLoad</key><true/><key>ProgramArguments</key><array><string>/usr/bin/osascript</string><string>-e</string><string>{}</string></array></dict></plist>\n", xml(&script)),
        ));
    }
    Some((
        home.join(".config/autostart/sessionherd.desktop"),
        format!(
            "[Desktop Entry]\nType=Application\nName=sessionherd\nExec=\"{sherd}\" at-login\nTerminal=true\n"
        ),
    ))
}

fn read_settings(path: &Path) -> Result<(String, Value), String> {
    let text = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok((String::new(), json!({}))),
        Err(e) => return Err(e.to_string()),
    };
    if text.trim().is_empty() {
        return Ok((text, json!({})));
    }
    let value = serde_json::from_str(text.trim_start_matches('\u{feff}'))
        .map_err(|e| format!("it is not valid JSON ({e})"))?;
    Ok((text, value))
}

fn replace(path: &Path, before: &[u8], after: &[u8]) -> io::Result<()> {
    if before == after {
        return Ok(());
    }
    // Follow links, so a dotfiles repository keeps its link.
    let target = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    if target.exists() {
        let mut backup = target.as_os_str().to_owned();
        backup.push(".before-sessionherd");
        if !Path::new(&backup).exists() {
            fs::copy(&target, backup)?;
        }
    }
    let permissions = fs::metadata(&target).ok().map(|m| m.permissions());
    paths::write_atomic(&target, after)?;
    if let Some(p) = permissions {
        fs::set_permissions(&target, p)?;
    }
    tell!("  changed {}", path.display());
    Ok(())
}

fn copy_self(to: &Path) -> io::Result<()> {
    let me = env::current_exe()?;
    if fs::canonicalize(&me).ok() == fs::canonicalize(to).ok() {
        return Ok(());
    }
    if let Some(dir) = to.parent() {
        paths::make_dir(dir)?;
    }
    // A running program can be renamed but not overwritten.
    if to.exists() {
        let old = to.with_extension(format!("old-{}", paths::now_ms()));
        fs::rename(to, &old)?;
        let _ = fs::remove_file(old);
    }
    fs::copy(&me, to).map(drop)
}

fn fail(what: &str, error: impl std::fmt::Display) -> i32 {
    eprintln!("sherd: {what}: {error}");
    1
}

/// `cargo install` and downloads put a new version elsewhere, but the shell function runs the
/// installed copy. Hand over to a newer one in PATH.
fn newer() -> Option<PathBuf> {
    let me = env::current_exe().ok()?;
    if fs::canonicalize(&me).ok()? != fs::canonicalize(installed()).ok()? {
        return None;
    }
    let built = |p: &Path| fs::metadata(p).and_then(|m| m.modified()).ok();
    let mine = built(&me)?;
    let mut dirs: Vec<PathBuf> =
        env::var_os("PATH").map(|p| env::split_paths(&p).collect()).unwrap_or_default();
    dirs.push(paths::user_home().join(".cargo").join("bin"));
    dirs.iter().map(|d| d.join(exe_name())).find(|p| built(p).is_some_and(|t| t > mine))
}

/// Changes Claude Code's settings and nothing else in the file, with a copy of how it was before sherd.
pub fn change_settings(dir: &Path, change: impl FnOnce(&mut Value)) -> Result<(), String> {
    let path = dir.join("settings.json");
    let left = |e: String| format!("{} was left alone: {e}", path.display());
    let (before, mut settings) = read_settings(&path).map_err(left)?;
    if !settings.is_object() {
        return Err(left("it is not a JSON object".into()));
    }
    change(&mut settings);
    let after = serde_json::to_string_pretty(&settings).unwrap_or_default() + "\n";
    replace(&path, before.as_bytes(), after.as_bytes()).map_err(|e| left(e.to_string()))
}

fn add_skills(dir: &Path, sherd: &str) -> Result<(), String> {
    for (name, text) in SKILLS {
        let path = skill_file(dir, name);
        if foreign_skill(&path) {
            tell!("  ! {} is a skill of yours and was left alone; /{name} is not available.", path.display());
            continue;
        }
        paths::write_atomic(&path, skill(text, sherd)).map_err(|e| format!("{}: {e}", path.display()))?;
        tell!("  added {}", path.display());
    }
    Ok(())
}

/// What `install` does in Claude Code's folder, for the folder of another account.
pub fn connect(dir: &Path) -> Result<(), String> {
    let sherd = installed();
    if !sherd.is_file() {
        return Err("run sherd install first".into());
    }
    let sherd = sherd.to_string_lossy();
    let mut problem = None;
    change_settings(dir, |settings| match with_hooks(settings.clone(), &sherd) {
        Ok(mut changed) => {
            with_line(&mut changed, &line_command(&sherd, has_bash()), false, |_| {});
            *settings = changed;
        }
        Err(e) => problem = Some(e),
    })?;
    if let Some(e) = problem {
        return Err(format!("the settings in {} were left alone: {e}", dir.display()));
    }
    add_skills(dir, &sherd)
}

pub fn disconnect(dir: &Path) -> Result<(), String> {
    if dir.join("settings.json").is_file() {
        change_settings(dir, |settings| {
            *settings = without_hooks(settings.take());
            without_line(settings, paths::read_json(&old_line_file(dir)));
        })?;
    }
    for path in SKILLS.iter().map(|(name, _)| skill_file(dir, name)) {
        if path.exists() && !foreign_skill(&path) && fs::remove_file(&path).is_ok() {
            tell!("  removed {}", path.display());
            // Only when nothing else is in it.
            let _ = path.parent().map(fs::remove_dir);
        }
    }
    Ok(())
}

/// The folders of the accounts, without the one that `install` and `uninstall` treat anyway.
fn other_accounts() -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = accounts::all().into_iter().map(|a| a.dir).filter(|d| d.is_dir()).collect();
    dirs.retain(|d| *d != main_dir());
    dirs
}

/// Inside a session of another account the variable points there, but the setup is the one of the user.
fn main_dir() -> PathBuf {
    let dir = paths::claude();
    match accounts::name_of(dir.to_str()) {
        Some(_) => paths::user_home().join(".claude"),
        None => dir,
    }
}

pub fn install(at_login: bool, replace_line: bool) -> i32 {
    if let Some(newer) = newer() {
        println!("Found a newer version: {}", newer.display());
        let status = Command::new(&newer)
            .arg("install")
            .args(at_login.then_some("--at-login"))
            .args(replace_line.then_some("--statusline"))
            .status();
        return match status {
            Ok(status) => status.code().unwrap_or(1),
            Err(e) => fail(&newer.display().to_string(), e),
        };
    }
    let settings_path = main_dir().join("settings.json");
    // Read first: a broken settings file must stop us before anything changes.
    let (before, settings) = match read_settings(&settings_path) {
        Ok(found) => found,
        Err(e) => return fail(&format!("{} was left alone", settings_path.display()), e),
    };
    let bin = installed();
    let sherd = bin.to_string_lossy().into_owned();
    let mut settings = match with_hooks(settings, &sherd) {
        Ok(settings) => settings,
        Err(e) => return fail(&format!("{} was left alone", settings_path.display()), e),
    };
    if let Err(e) = copy_self(&bin) {
        return fail(&format!("cannot copy to {}", bin.display()), e);
    }
    println!("Installing {}", bin.display());
    let command = line_command(&sherd, has_bash());
    let mut kept = Ok(());
    let has_line = with_line(&mut settings, &command, replace_line, |old| {
        kept = paths::write_json(&old_line_file(&main_dir()), old);
    });
    if let Err(e) = kept {
        return fail(&old_line_file(&main_dir()).display().to_string(), e);
    }
    if !has_line {
        println!("  ! You have a status line of your own, so it was left alone.");
        println!("    To use the one from sherd: sherd install --statusline");
    }
    let after = serde_json::to_string_pretty(&settings).unwrap_or_default() + "\n";
    if let Err(e) = replace(&settings_path, before.as_bytes(), after.as_bytes()) {
        return fail(&settings_path.display().to_string(), e);
    }
    for profile in profiles(&sherd) {
        if profile.blocked {
            println!("  ! PowerShell may not run scripts, so {} was left alone.", profile.path.display());
            println!("    Allow it with: Set-ExecutionPolicy -Scope CurrentUser RemoteSigned");
            println!("    Then run sherd install again.");
            continue;
        }
        if let Err(e) = edit_profile(&profile.path, &profile.block) {
            return fail(&format!("{} was left alone", profile.path.display()), e);
        }
    }
    match cmd::install(&sherd) {
        Ok(true) => println!("  changed AutoRun of cmd.exe in the registry"),
        Ok(false) => {}
        Err(e) => return fail("cmd.exe was left alone", e),
    }
    if let Err(e) = add_skills(&main_dir(), &sherd) {
        return fail("the skills", e);
    }
    for dir in other_accounts() {
        if let Err(e) = connect(&dir) {
            return fail(&accounts::title_of(&dir), e);
        }
    }
    if at_login {
        if let Some((path, text)) = login_file(&sherd) {
            if let Err(e) = paths::write_atomic(&path, &text) {
                return fail(&path.display().to_string(), e);
            }
            println!("  added {}", path.display());
        }
    }
    println!("\nOpen a new terminal and use claude as before. `sherd` shows your sessions.");
    println!("Sessions that are open now join once you close them and open them again from `sherd`.");
    0
}

pub fn uninstall() -> i32 {
    let mut code = 0;
    let settings_path = main_dir().join("settings.json");
    match read_settings(&settings_path) {
        Ok((before, settings)) if !before.trim().is_empty() => {
            let mut clean = without_hooks(settings.clone());
            without_line(&mut clean, paths::read_json(&old_line_file(&main_dir())));
            if clean != settings {
                let after = serde_json::to_string_pretty(&clean).unwrap_or_default() + "\n";
                if let Err(e) = replace(&settings_path, before.as_bytes(), after.as_bytes()) {
                    code = fail(&settings_path.display().to_string(), e);
                }
            }
        }
        Ok(_) => {}
        Err(e) => code = fail(&format!("{} was left alone", settings_path.display()), e),
    }
    for profile in profiles("").iter().filter(|p| p.path.exists()) {
        if let Err(e) = edit_profile(&profile.path, "") {
            code = fail(&format!("{} was left alone", profile.path.display()), e);
        }
    }
    match cmd::uninstall() {
        Ok(true) => println!("  changed AutoRun of cmd.exe in the registry"),
        Ok(false) => {}
        Err(e) => code = fail("cmd.exe was left alone", e),
    }
    for path in SKILLS.iter().map(|(name, _)| skill_file(&main_dir(), name)) {
        if path.exists() && !foreign_skill(&path) && fs::remove_file(&path).is_ok() {
            println!("  removed {}", path.display());
            // Only when nothing else is in it.
            let _ = path.parent().map(fs::remove_dir);
        }
    }
    for dir in other_accounts() {
        if let Err(e) = disconnect(&dir) {
            code = fail(&accounts::title_of(&dir), e);
        }
    }
    if let Some((path, _)) = login_file("") {
        if fs::remove_file(&path).is_ok() {
            println!("  removed {}", path.display());
        }
    }
    println!("Removed. Running sessions are not affected; open a new terminal for plain claude.");
    println!("The program, records and rules stay in {}.", paths::state().display());
    let keys = vault::names().len();
    if keys > 0 {
        println!("{keys} saved keys stay too. Delete them first with: sherd key remove --all");
    }
    println!("Delete that folder once no managed session is open to remove everything.");
    code
}

fn has_hooks(dir: &Path) -> Result<bool, String> {
    let (_, settings) = read_settings(&dir.join("settings.json"))?;
    Ok(EVENTS.iter().all(|(event, ..)| {
        settings["hooks"][event].as_array().is_some_and(|groups| {
            groups.iter().any(|g| g["hooks"].as_array().is_some_and(|h| h.iter().any(is_ours)))
        })
    }))
}

/// `sherd install` was run.
pub fn hooked() -> bool {
    has_hooks(&main_dir()).unwrap_or(false)
}

pub fn doctor() -> i32 {
    let mut bad = 0;
    let mut check = |ok: bool, what: &str, help: &str| {
        println!(
            "{} {what}{}",
            if ok { "ok  " } else { "FAIL" },
            if ok { String::new() } else { format!(": {help}") }
        );
        bad += !ok as i32;
    };
    println!("sessionherd {} on {}", env!("CARGO_PKG_VERSION"), env::consts::OS);
    let config = paths::config_file();
    if config.is_file() {
        let help = "not valid JSON, so it is ignored. In paths write / or \\\\";
        check(paths::config().is_object(), &format!("settings: {}", config.display()), help);
    }
    match claude::find() {
        Some(p) => check(true, &format!("claude: {}", p.exe.display()), ""),
        None => check(false, "claude", "not found in PATH"),
    }
    check(installed().is_file(), &format!("program: {}", installed().display()), "run sherd install");
    for a in accounts::all() {
        let found = has_hooks(&a.dir).unwrap_or(false);
        check(found, &format!("hooks for the account {}", a.name), "run sherd install");
    }
    match has_hooks(&main_dir()) {
        Ok(found) => check(found, "hooks in Claude Code's settings", "run sherd install"),
        Err(e) => check(false, "Claude Code's settings", &e),
    }
    for p in profiles("") {
        let found = fs::read(&p.path).is_ok_and(|b| paths::decode(&b).contains(BEGIN));
        let help =
            if p.blocked { "PowerShell may not run scripts, see sherd install" } else { "run sherd install" };
        check(found, &format!("claude function in {}", p.path.display()), help);
    }
    if cfg!(windows) {
        check(cmd::installed(), "claude command in cmd.exe", "run sherd install");
    }
    if let Some(why) = vault::problem() {
        println!("     keys: {why}");
    }
    let live = claude::all_live();
    let known = live.iter().filter(|l| l.status().is_some()).count();
    check(
        known == live.len(),
        "live status from Claude Code",
        "its format changed; status comes from hooks only",
    );
    println!("     terminal for restore: {:?}", crate::terminal::detect());
    println!(
        "     sessions: {} running, {} interrupted, {} seen in total",
        record::running().len(),
        record::cut().len(),
        live.len()
    );
    println!("     away mode: {}", if deputy::active() { "on" } else { "off" });
    bad.min(1)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn program() -> String {
        format!("/home/me/.sessionherd/bin/{}", exe_name())
    }

    #[test]
    fn other_hooks_and_settings_survive_install_and_uninstall() {
        let mine = json!({
            "model": "opus",
            "hooks": {
                "Stop": [{"hooks": [{"type": "command", "command": "beep"}]}],
                "PreToolUse": [{"matcher": "Bash", "hooks": [{"type": "command", "command": "guard"}]}]
            },
            "zeta": 1
        });
        let once = with_hooks(mine.clone(), &program()).unwrap();
        assert_eq!(once["hooks"]["Stop"].as_array().unwrap().len(), 2);
        assert_eq!(with_hooks(once.clone(), &program()).unwrap(), once, "twice changes nothing");
        assert_eq!(without_hooks(once).to_string(), mine.to_string(), "order included");
        assert_eq!(without_hooks(with_hooks(json!({}), &program()).unwrap()), json!({}));
    }

    #[test]
    fn a_status_line_of_the_user_is_only_replaced_when_asked() {
        let ours = line_command(&program(), true);
        assert!(is_our_line(&json!({"command": ours})));
        let mut s = json!({"model": "opus"});
        assert!(with_line(&mut s, &ours, false, |_| panic!("nothing to keep")));
        assert!(with_line(&mut s, &ours, false, |_| panic!("ours is not the user's")));
        without_line(&mut s, None);
        assert_eq!(s, json!({"model": "opus"}));

        let mine = json!({"statusLine": {"type": "command", "command": "mine.sh"}, "model": "opus"});
        let mut s = mine.clone();
        assert!(!with_line(&mut s, &ours, false, |_| ()));
        without_line(&mut s, None);
        assert_eq!(s, mine);
        let mut old = None;
        assert!(with_line(&mut s, &ours, true, |o| old = Some(o.clone())));
        assert_ne!(s, mine);
        without_line(&mut s, old);
        assert_eq!(s.to_string(), mine.to_string());
    }

    #[test]
    fn the_status_line_command_suits_the_shell() {
        assert_eq!(line_command(r"C:\Users\Özgür\sherd.exe", false), "C:/Users/Özgür/sherd.exe statusline");
        assert_eq!(line_command(r"C:\a b\sherd.exe", true), r#""C:/a b/sherd.exe" statusline"#);
        assert_eq!(line_command(r"C:\a b\sherd.exe", false), r#"& "C:/a b/sherd.exe" statusline"#);
    }

    #[test]
    fn settings_of_an_unexpected_shape_are_refused() {
        assert!(with_hooks(json!([]), "x").is_err());
        assert!(with_hooks(json!({"hooks": []}), "x").is_err());
        assert!(with_hooks(json!({"hooks": {"Stop": {}}}), "x").is_err());
    }

    #[test]
    fn profiles_in_any_encoding_come_back_byte_for_byte() {
        let wide = |f: fn(u16) -> [u8; 2]| "\u{feff}# ğü\r\n".encode_utf16().flat_map(f).collect::<Vec<u8>>();
        let ansi = b"# \xf0\xfc\r\nalias a b\r\n".to_vec();
        let bom = "\u{feff}# ğü\r\n".as_bytes().to_vec();
        for original in [wide(u16::to_le_bytes), wide(u16::to_be_bytes), ansi, bom, Vec::new()] {
            let with = Text::read(&original).with("x 'ö'");
            assert!(paths::decode(&with).contains(BEGIN));
            assert_eq!(Text::read(&with).with(""), original);
        }
    }

    #[test]
    fn the_skill_runs_the_installed_program() {
        let text = skill(SKILLS[0].1, r"C:\it's\sherd.exe");
        assert!(text.starts_with("---\nname: sherd\n"));
        assert!(text.contains(r#"  - 'Bash("C:/it''s/sherd.exe" status)'"#), "{text}");
        assert!(text.contains(r#"quotes included: "C:/it's/sherd.exe""#));
        assert!(text.contains(SKILL_MARK) && !text.contains("{{") && text.contains("$ARGUMENTS"));
    }

    #[test]
    fn the_powershell_block_is_plain_ascii() {
        let block = powershell_block(r"C:\Users\Özgür's\sherd.exe");
        assert!(block.is_ascii());
        assert!(block.contains(r"[regex]::Unescape('C:\\Users\\\u00d6zg\u00fcr''s\\sherd.exe')"), "{block}");
    }

    #[test]
    fn the_profile_block_is_replaced_and_removed_cleanly() {
        for original in ["", "alias a=b\n", "alias a=b", "a\r\nb\r\n"] {
            let one = with_block(original, "x");
            let two = with_block(&one, "y");
            assert_eq!(two.matches(BEGIN).count(), 1);
            assert!(two.contains('y') && !two.contains("x\n"));
            assert_eq!(with_block(&two, "").trim_end(), original.trim_end());
        }
    }
}
