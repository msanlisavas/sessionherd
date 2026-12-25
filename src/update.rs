//! `sherd update`, and once a day the question whether there is a newer version. This is the only part of sherd
//! that talks to another computer. It uses the programs that every system has for that, asks nothing but the
//! releases page of sherd, and sends nothing about the person. New versions are only installed on request.
use crate::paths::{self, now_ms, read_json, write_json};
use serde::{Deserialize, Serialize};
use std::{
    env,
    ffi::OsStr,
    fs,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

pub const HERE: &str = env!("CARGO_PKG_VERSION");
const RELEASES: &str = "https://github.com/msanlisavas/sessionherd/releases";
const HOUR: u64 = 3_600_000;
const DAY: u64 = 24 * HOUR;

#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
struct Known {
    /// When to ask again.
    next: u64,
    latest: String,
}

fn file() -> PathBuf {
    paths::state().join("update.json")
}

fn number(version: &str) -> Option<[u32; 3]> {
    let parts: Vec<u32> = version.split('.').map(|p| p.parse().ok()).collect::<Option<_>>()?;
    parts.try_into().ok()
}

fn is_newer(version: &str, than: &str) -> bool {
    number(version).zip(number(than)).is_some_and(|(a, b)| a > b)
}

/// The newer version, if there is one as far as is known.
pub fn available() -> Option<String> {
    let known: Known = read_json(&file())?;
    is_newer(&known.latest, HERE).then_some(known.latest)
}

/// Asks once a day, unless the person does not want that.
pub fn check() {
    let known: Known = read_json(&file()).unwrap_or_default();
    if paths::config()["check_updates"] == false || now_ms() < known.next {
        return;
    }
    let found = latest();
    let wait = if found.is_ok() { DAY } else { HOUR };
    let _ = write_json(&file(), &Known { next: now_ms() + wait, latest: found.unwrap_or(known.latest) });
}

/// The program of the system, not one that happens to come first in PATH.
fn tool(name: &str) -> Command {
    let mut command = match env::var_os("SystemRoot").filter(|_| cfg!(windows)) {
        Some(root) => Command::new(Path::new(&root).join("System32").join(format!("{name}.exe"))),
        None => Command::new(name),
    };
    command.stdin(Stdio::null());
    command
}

fn output(command: &mut Command) -> Result<String, String> {
    let name = command.get_program().to_string_lossy().into_owned();
    let out = command.output().map_err(|e| format!("cannot start {name}: {e}"))?;
    if !out.status.success() {
        let why = String::from_utf8_lossy(&out.stderr).trim().to_string();
        return Err(if why.is_empty() { format!("{name} failed") } else { why });
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

fn curl() -> Command {
    let mut command = tool("curl");
    // -q: settings of the person are for other things.
    command.args(["-q", "-sS", "--fail", "--proto", "=https", "--connect-timeout", "10"]);
    command
}

fn latest() -> Result<String, String> {
    let nowhere = if cfg!(windows) { "NUL" } else { "/dev/null" };
    let ask = format!("{RELEASES}/latest");
    let to = output(curl().args(["--max-time", "20", "-I", "-o", nowhere, "-w", "%{redirect_url}", &ask]))?;
    version_in(&to).ok_or_else(|| "GitHub did not say which version is the newest".into())
}

/// From the address that the newest release has.
fn version_in(address: &str) -> Option<String> {
    let version = address.trim().strip_prefix(RELEASES)?.strip_prefix("/tag/v")?;
    number(version).map(|_| version.to_string())
}

fn archive() -> Option<&'static str> {
    Some(match (env::consts::OS, env::consts::ARCH) {
        ("windows", "x86_64") => "sherd-x86_64-pc-windows-msvc.zip",
        ("linux", "x86_64") => "sherd-x86_64-unknown-linux-musl.tar.gz",
        ("linux", "aarch64") => "sherd-aarch64-unknown-linux-musl.tar.gz",
        ("macos", "aarch64") => "sherd-aarch64-apple-darwin.tar.gz",
        ("macos", "x86_64") => "sherd-x86_64-apple-darwin.tar.gz",
        _ => return None,
    })
}

fn sha256(path: &Path) -> Result<String, String> {
    let text = if cfg!(windows) {
        output(tool("certutil").arg("-hashfile").arg(path).arg("SHA256"))?
    } else {
        output(tool("sha256sum").arg(path))
            .or_else(|_| output(tool("shasum").args(["-a", "256"]).arg(path)))?
    };
    hash_in(&text).ok_or_else(|| "cannot check the download".into())
}

/// The first word or line that is a hash. Old versions of Windows put spaces into it.
fn hash_in(text: &str) -> Option<String> {
    let is_hash = |t: &String| t.len() == 64 && t.bytes().all(|b| b.is_ascii_hexdigit());
    let lines = text.lines().map(|l| l.replace(' ', ""));
    text.split_whitespace().map(str::to_string).chain(lines).find(is_hash).map(|h| h.to_ascii_lowercase())
}

/// What SHA256SUMS says about a file.
fn expected(sums: &str, name: &str) -> Option<String> {
    let line = sums
        .lines()
        .find(|l| l.split_whitespace().nth(1).is_some_and(|n| n.trim_start_matches('*') == name))?;
    hash_in(line)
}

/// Loads a version into `dir`, checks it, and says where its program is.
fn load(version: &str, dir: &Path) -> Result<PathBuf, String> {
    let name = archive().ok_or("there is no download for this system. Use cargo install")?;
    let get = |name: &str| {
        let from = format!("{RELEASES}/download/v{version}/{name}");
        let args = ["-L", "--proto-redir", "=https", "--max-time", "300", "-o"].map(OsStr::new);
        output(curl().args(args).arg(dir.join(name)).arg(from))
    };
    get("SHA256SUMS")?;
    get(name)?;
    let sums = fs::read_to_string(dir.join("SHA256SUMS")).map_err(|e| e.to_string())?;
    if Some(sha256(&dir.join(name))?) != expected(&sums, name) {
        return Err("the download is damaged, nothing was changed".into());
    }
    output(tool("tar").arg("-xf").arg(dir.join(name)).arg("-C").arg(dir))?;
    let program = dir.join(format!("sherd{}", env::consts::EXE_SUFFIX));
    match output(Command::new(&program).arg("--version"))?.trim() == format!("sherd {version}") {
        true => Ok(program),
        false => Err("the download is another version, nothing was changed".into()),
    }
}

/// Installs the newest version and says which one that is. Nothing if this is it already.
pub fn update() -> Result<Option<String>, String> {
    let version = latest()?;
    let _ = write_json(&file(), &Known { next: now_ms() + DAY, latest: version.clone() });
    if !is_newer(&version, HERE) {
        return Ok(None);
    }
    let dir = paths::state().join(format!("update-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    paths::make_dir(&dir).map_err(|e| e.to_string())?;
    let result = load(&version, &dir).and_then(|program| output(Command::new(program).arg("install")));
    let _ = fs::remove_dir_all(&dir);
    result.map(|_| Some(version))
}

/// `sherd update [--check]`
pub fn run(only_check: bool) -> i32 {
    let result = if only_check { latest().map(|v| is_newer(&v, HERE).then_some(v)) } else { update() };
    match result {
        Ok(None) => println!("sherd {HERE} is the newest version."),
        Ok(Some(new)) if only_check => {
            println!("sherd {new} is available, this is {HERE}. To install it: sherd update")
        }
        Ok(Some(new)) => {
            println!("Updated from {HERE} to {new}. What is new: {RELEASES}/tag/v{new}");
            println!("Open sessions keep running, and use it once they are closed and reopened.");
            if crate::remote::is_shared() {
                println!("The page for other computers still runs {HERE}. To renew it: sherd share");
            }
        }
        Err(e) => {
            eprintln!("sherd: {e}");
            return 1;
        }
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_are_numbers() {
        assert!(is_newer("0.10.0", "0.9.9") && is_newer("1.0.0", "0.99.0"));
        assert!(!is_newer("0.3.1", "0.3.1") && !is_newer("0.3", "0.2.0") && !is_newer("", "0.2.0"));
        let of = |end: &str| version_in(&format!("{RELEASES}{end}"));
        assert_eq!(of("/tag/v0.4.0\n").as_deref(), Some("0.4.0"));
        assert_eq!(of("/tag/v0.4.0/../../x"), None);
        assert_eq!(version_in("https://evil.example/releases/tag/v9.0.0"), None);
    }

    #[test]
    fn a_download_is_compared_with_its_own_sum() {
        let (a, b) = ("a".repeat(64), "B".repeat(64));
        let sums = format!("{a}  one.zip\n{b} *two.zip\n");
        assert_eq!(expected(&sums, "two.zip"), Some("b".repeat(64)));
        assert_eq!(expected(&sums, "three.zip"), None);
        assert_eq!(
            hash_in(&format!("SHA256 hash of x:\n{}\nCertUtil: done", "ab ".repeat(32))),
            Some("ab".repeat(32))
        );

        let path = env::temp_dir().join(format!("sherd-sum-{}", std::process::id()));
        fs::write(&path, "abc").unwrap();
        assert_eq!(
            sha256(&path).unwrap(),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        let _ = fs::remove_file(path);
    }
}
