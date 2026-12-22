//! Where things live, and JSON files that are never half written.
use serde::{de::DeserializeOwned, Serialize};
use std::{
    env, fs, io,
    path::{Path, PathBuf},
    thread::sleep,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

pub fn user_home() -> PathBuf {
    let var = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
    env::var_os(var).map(PathBuf::from).unwrap_or_default()
}

/// sessionherd's own folder.
pub fn state() -> PathBuf {
    match env::var_os("SESSIONHERD_HOME") {
        Some(p) => p.into(),
        None => user_home().join(".sessionherd"),
    }
}

/// Claude Code's folder.
pub fn claude() -> PathBuf {
    match env::var_os("CLAUDE_CONFIG_DIR") {
        Some(p) => p.into(),
        None => user_home().join(".claude"),
    }
}

pub fn now_ms() -> u64 {
    ms(SystemTime::now())
}

pub fn ms(time: SystemTime) -> u64 {
    time.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64)
}

pub fn config_file() -> PathBuf {
    state().join("config.json")
}

/// The user's settings. Nothing if there are none.
pub fn config() -> serde_json::Value {
    read_json(&config_file()).unwrap_or_default()
}

/// A path with the home folder as `~`.
pub fn with_tilde(path: &str) -> String {
    tilde_for(path, &user_home().to_string_lossy())
}

pub fn tilde_for(path: &str, home: &str) -> String {
    match path.strip_prefix(home).filter(|_| !home.is_empty()) {
        Some(rest) if rest.is_empty() || rest.starts_with(['/', '\\']) => format!("~{rest}"),
        _ => path.to_string(),
    }
}

/// A duration in seconds that tests can shorten.
pub fn secs(var: &str, default: u64) -> u64 {
    env::var(var).ok().and_then(|v| v.parse().ok()).unwrap_or(default)
}

pub fn make_dir(dir: &Path) -> io::Result<()> {
    if dir.is_dir() {
        return Ok(());
    }
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder.create(dir)
}

pub fn read_json<T: DeserializeOwned>(path: &Path) -> Option<T> {
    let text = fs::read_to_string(path).ok()?;
    serde_json::from_str(text.trim_start_matches('\u{feff}')).ok()
}

/// Writes next to the target and renames, so a power cut leaves the old or the new file.
pub fn write_atomic(path: &Path, content: impl AsRef<[u8]>) -> io::Result<()> {
    if let Some(dir) = path.parent() {
        make_dir(dir)?;
    }
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(format!(".{}.tmp", std::process::id()));
    let tmp = PathBuf::from(tmp);
    {
        let mut options = fs::OpenOptions::new();
        options.write(true).create(true).truncate(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        let mut file = options.open(&tmp)?;
        io::Write::write_all(&mut file, content.as_ref())?;
        file.sync_all()?;
    }
    // On Windows a reader can hold the target open for a moment.
    let mut last = Ok(());
    for _ in 0..40 {
        last = fs::rename(&tmp, path);
        if last.is_ok() {
            return last;
        }
        sleep(Duration::from_millis(5));
    }
    let _ = fs::remove_file(&tmp);
    last
}

pub fn write_json<T: Serialize>(path: &Path, value: &T) -> io::Result<()> {
    write_atomic(path, &serde_json::to_string(value)?)
}

/// Text from a file in any of the encodings Windows programs write.
pub fn decode(bytes: &[u8]) -> String {
    let wide = |unit: fn([u8; 2]) -> u16| {
        let units: Vec<u16> = bytes[2..].chunks_exact(2).map(|b| unit([b[0], b[1]])).collect();
        String::from_utf16_lossy(&units)
    };
    match bytes {
        [0xff, 0xfe, ..] => wide(u16::from_le_bytes),
        [0xfe, 0xff, ..] => wide(u16::from_be_bytes),
        _ => String::from_utf8_lossy(bytes).trim_start_matches('\u{feff}').to_string(),
    }
}

/// Drops control characters, so text from a session cannot send commands to the terminal.
pub fn clean(text: &str) -> String {
    text.chars().filter(|c| !c.is_control()).collect()
}

/// First `max` characters, on one line, safe to print.
pub fn short(text: &str, max: usize) -> String {
    let line = clean(&text.split_whitespace().collect::<Vec<_>>().join(" "));
    if line.chars().count() <= max {
        return line;
    }
    line.chars().take(max.saturating_sub(1)).collect::<String>() + "…"
}

/// Last `max` characters, unchanged otherwise.
pub fn tail(text: &str, max: usize) -> String {
    let count = text.chars().count();
    text.chars().skip(count.saturating_sub(max)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn terminal_commands_in_text_are_harmless() {
        assert_eq!(short("a\x1b]52;c;eA==\x07b\u{9b}2J", 50), "a]52;c;eA==b2J");
    }

    #[test]
    fn decodes_what_windows_writes() {
        let utf16: Vec<u8> = [0xfeff, 'é' as u16, 'x' as u16].iter().flat_map(|u| u.to_le_bytes()).collect();
        assert_eq!(decode(&utf16), "éx");
        assert_eq!(decode("\u{feff}éx".as_bytes()), "éx");
        assert!(decode(b"no pushes \xfe").starts_with("no pushes"));
    }

    #[test]
    fn short_counts_characters_not_bytes() {
        assert_eq!(short("çığ  \n öşü", 20), "çığ öşü");
        assert_eq!(short("çığöşü", 4), "çığ…");
        assert_eq!(tail("çığöşü", 2), "şü");
    }
}
