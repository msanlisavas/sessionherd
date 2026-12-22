//! The `claude` and `sherd` commands in cmd.exe, which has no profile or functions. It has macros, and a
//! registry value with a command that every new window runs first.
#![cfg_attr(not(windows), allow(dead_code))]
use crate::paths;
use std::path::{Path, PathBuf};

const START: &str = "(if not defined SESSIONHERD_TAB if exist \"";
const END: &str = "cmd-macros.txt\" >nul 2>nul)";

pub fn macro_file() -> PathBuf {
    paths::state().join("bin").join("cmd-macros.txt")
}

/// Macros apply to what a person types, not to batch files. cmd reads the file in an old encoding, so
/// the user's folder, which may have any name, stays a variable.
pub fn macros(sherd: &str, home: &str) -> String {
    let path = match sherd.strip_prefix(home).filter(|r| !home.is_empty() && r.starts_with('\\')) {
        Some(rest) => format!("%USERPROFILE%{rest}"),
        None => sherd.to_string(),
    };
    format!("claude=\"{path}\" run $*\r\nsherd=\"{path}\" $*\r\n")
}

/// Ours goes first, in brackets, so it cannot become part of a condition in the user's own command.
fn with_ours(old: &str, sherd: &str, file: &Path) -> String {
    let ours = format!("{START}{sherd}\" doskey /macrofile=\"{}\" >nul 2>nul)", file.display());
    match without_ours(old) {
        old if old.is_empty() => ours,
        old => format!("{ours}&{old}"),
    }
}

fn without_ours(old: &str) -> String {
    let Some(from) = old.find(START) else {
        return old.to_string();
    };
    let Some(to) = old[from..].find(END).map(|i| from + i + END.len()) else {
        return old.to_string();
    };
    let rest = &old[to..];
    format!("{}{}", &old[..from], rest.strip_prefix('&').unwrap_or(rest))
}

#[cfg(windows)]
mod registry {
    use std::io;
    use windows_sys::Win32::{Foundation::ERROR_FILE_NOT_FOUND, System::Registry::*};

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain([0]).collect()
    }

    fn key() -> Vec<u16> {
        // The variable is for tests.
        wide(&std::env::var("SESSIONHERD_CMD_KEY").unwrap_or(r"Software\Microsoft\Command Processor".into()))
    }

    fn check(code: u32) -> io::Result<()> {
        if code == 0 {
            return Ok(());
        }
        Err(io::Error::from_raw_os_error(code as i32))
    }

    /// The value and its type.
    pub fn read() -> io::Result<Option<(String, u32)>> {
        let (key, name) = (key(), wide("AutoRun"));
        let flags = RRF_RT_REG_SZ | RRF_RT_REG_EXPAND_SZ | RRF_NOEXPAND;
        let mut kind = 0;
        let mut buffer = vec![0u16; 16 * 1024];
        let mut bytes = (buffer.len() * 2) as u32;
        let code = unsafe {
            RegGetValueW(
                HKEY_CURRENT_USER,
                key.as_ptr(),
                name.as_ptr(),
                flags,
                &mut kind,
                buffer.as_mut_ptr().cast(),
                &mut bytes,
            )
        };
        if code == ERROR_FILE_NOT_FOUND {
            return Ok(None);
        }
        check(code)?;
        let length = buffer.iter().position(|&u| u == 0).unwrap_or(buffer.len());
        Ok(Some((String::from_utf16_lossy(&buffer[..length]), kind)))
    }

    pub fn write(value: &str, kind: u32) -> io::Result<()> {
        let (key, name, value) = (key(), wide("AutoRun"), wide(value));
        check(unsafe {
            RegSetKeyValueW(
                HKEY_CURRENT_USER,
                key.as_ptr(),
                name.as_ptr(),
                kind,
                value.as_ptr().cast(),
                (value.len() * 2) as u32,
            )
        })
    }

    pub fn delete() -> io::Result<()> {
        let (key, name) = (key(), wide("AutoRun"));
        check(unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, key.as_ptr(), name.as_ptr()) })
    }

    pub const TEXT: u32 = REG_SZ;
}

#[cfg(windows)]
pub fn install(sherd: &str) -> std::io::Result<bool> {
    let home = paths::user_home();
    paths::write_atomic(&macro_file(), macros(sherd, &home.to_string_lossy()))?;
    let (old, kind) = registry::read()?.unwrap_or((String::new(), registry::TEXT));
    let new = with_ours(&old, sherd, &macro_file());
    if new == old {
        return Ok(false);
    }
    registry::write(&new, kind).map(|_| true)
}

#[cfg(windows)]
pub fn uninstall() -> std::io::Result<bool> {
    let Some((old, kind)) = registry::read()? else {
        return Ok(false);
    };
    let new = without_ours(&old);
    if new == old {
        return Ok(false);
    }
    if new.is_empty() { registry::delete() } else { registry::write(&new, kind) }.map(|_| true)
}

#[cfg(windows)]
pub fn installed() -> bool {
    macro_file().is_file() && registry::read().ok().flatten().is_some_and(|(v, _)| v.contains(START))
}

#[cfg(not(windows))]
pub fn install(_: &str) -> std::io::Result<bool> {
    Ok(false)
}
#[cfg(not(windows))]
pub fn uninstall() -> std::io::Result<bool> {
    Ok(false)
}
#[cfg(not(windows))]
pub fn installed() -> bool {
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_command_of_the_user_stays() {
        let file = Path::new("C:/s/bin/cmd-macros.txt");
        for old in ["", "if exist a.cmd call a.cmd", "@chcp 65001>nul & doskey ls=dir"] {
            let new = with_ours(old, "C:/s/bin/sherd.exe", file);
            assert!(new.ends_with(old) && new.len() > old.len());
            assert_eq!(with_ours(&new, "C:/s/bin/sherd.exe", file), new, "twice changes nothing");
            assert_eq!(without_ours(&new), old);
        }
        // Someone put a command in front of ours later.
        let new = format!("a&{}", with_ours("b", "x", file));
        assert_eq!(without_ours(&new), "a&b");
    }

    #[test]
    fn macros_do_not_contain_the_users_name() {
        let text = macros(r"C:\Users\Özgür\.sessionherd\bin\sherd.exe", r"C:\Users\Özgür");
        assert!(text.is_ascii());
        assert!(text.starts_with("claude=\"%USERPROFILE%\\.sessionherd\\bin\\sherd.exe\" run $*\r\n"));
        assert!(macros(r"D:\x\sherd.exe", r"C:\Users\me").contains("\"D:\\x\\sherd.exe\" $*"));
    }
}
