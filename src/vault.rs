//! Saved keys, encrypted by the operating system: DPAPI on Windows, Keychain on macOS, Secret Service on Linux.
use crate::paths;
use serde::{Deserialize, Serialize};
use std::{fs, path::PathBuf};

/// What is encrypted. The projects are in it too, so that no text editor can allow one.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
pub struct Key {
    pub value: String,
    /// Folders whose sessions may use it.
    pub projects: Vec<String>,
    /// False for settings such as a port, which would only make the output unreadable.
    pub hide: bool,
    /// Of an SSH key that has one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub passphrase: Option<String>,
}

pub fn valid(name: &str) -> bool {
    let part = |p: &str| !p.is_empty() && p.chars().all(|c| c.is_ascii_alphanumeric() || "_.-".contains(c));
    name.len() <= 100 && name.split('/').all(part)
}

/// One file per key. On Windows it holds the encrypted key, elsewhere it only marks that there is one.
fn file(name: &str) -> PathBuf {
    paths::state().join("keys").join(name.replace('/', "+") + ".key")
}

pub fn names() -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(paths::state().join("keys"))
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| Some(e.file_name().to_str()?.strip_suffix(".key")?.replace('+', "/")))
        .filter(|n| valid(n))
        .collect();
    names.sort();
    names
}

/// `None` when there is no such key.
pub fn get(name: &str) -> Result<Option<Key>, String> {
    if !valid(name) || !file(name).exists() {
        return Ok(None);
    }
    let text = store::read(name)?;
    serde_json::from_slice(&text).map(Some).map_err(|_| format!("the saved key {name} is damaged"))
}

pub fn set(name: &str, key: &Key) -> Result<(), String> {
    if !valid(name) {
        return Err(format!("{} is no name for a key: use letters, digits and _ . - /", paths::clean(name)));
    }
    let text = serde_json::to_vec(key).map_err(|e| e.to_string())?;
    store::write(name, &text)?;
    // The tools of the system may cut long values without a word.
    match get(name) {
        Ok(Some(saved)) if saved == *key => Ok(()),
        _ => Err(format!("{name} could not be read back after saving it")),
    }
}

pub fn remove(name: &str) -> Result<(), String> {
    if !valid(name) || !file(name).exists() {
        return Err(format!("there is no key {}", paths::clean(name)));
    }
    store::delete(name)?;
    fs::remove_file(file(name)).map_err(|e| e.to_string())
}

/// Why keys cannot be saved on this computer.
pub fn problem() -> Option<&'static str> {
    store::problem()
}

#[cfg(windows)]
mod store {
    use super::{file, paths};
    use std::{fs, ptr::null, slice};
    use windows_sys::Win32::{
        Foundation::LocalFree,
        Security::Cryptography::{
            CryptProtectData, CryptUnprotectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB,
        },
    };

    fn convert(data: &[u8], encrypt: bool) -> Result<Vec<u8>, String> {
        let input = CRYPT_INTEGER_BLOB { cbData: data.len() as u32, pbData: data.as_ptr() as *mut u8 };
        let mut output = CRYPT_INTEGER_BLOB { cbData: 0, pbData: std::ptr::null_mut() };
        unsafe {
            let ok = if encrypt {
                CryptProtectData(
                    &input,
                    null(),
                    null(),
                    null(),
                    null(),
                    CRYPTPROTECT_UI_FORBIDDEN,
                    &mut output,
                )
            } else {
                CryptUnprotectData(
                    &input,
                    std::ptr::null_mut(),
                    null(),
                    null(),
                    null(),
                    CRYPTPROTECT_UI_FORBIDDEN,
                    &mut output,
                )
            };
            if ok == 0 {
                return Err(format!("Windows: {}", std::io::Error::last_os_error()));
            }
            let result = slice::from_raw_parts(output.pbData, output.cbData as usize).to_vec();
            LocalFree(output.pbData.cast());
            Ok(result)
        }
    }

    pub fn read(name: &str) -> Result<Vec<u8>, String> {
        convert(&fs::read(file(name)).map_err(|e| e.to_string())?, false)
    }

    pub fn write(name: &str, text: &[u8]) -> Result<(), String> {
        paths::write_atomic(&file(name), convert(text, true)?).map_err(|e| e.to_string())
    }

    pub fn delete(_: &str) -> Result<(), String> {
        Ok(())
    }

    pub fn problem() -> Option<&'static str> {
        None
    }
}

#[cfg(unix)]
mod store {
    use super::{file, paths};
    use std::{
        fs,
        io::Write,
        process::{Command, Stdio},
    };

    const MAC: bool = cfg!(target_os = "macos");

    /// Tests must not touch the keychain of whoever runs them. Not in released programs.
    fn plain() -> bool {
        cfg!(debug_assertions) && std::env::var_os("SESSIONHERD_PLAIN_KEYS").is_some()
    }

    /// Keys go in through standard input, because other users can read arguments.
    fn tool(args: &[&str], input: &str) -> Result<String, String> {
        let program = if MAC { "/usr/bin/security" } else { "secret-tool" };
        let fail = |e: std::io::Error| match problem() {
            Some(why) => why.to_string(),
            None => format!("{program}: {e}"),
        };
        let mut child = Command::new(program)
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(fail)?;
        if let Some(mut pipe) = child.stdin.take() {
            pipe.write_all(input.as_bytes()).map_err(fail)?;
        }
        let out = child.wait_with_output().map_err(fail)?;
        let error = String::from_utf8_lossy(&out.stderr);
        // `security -i` reports success whatever its commands did.
        if !out.status.success() || (args == ["-i"] && !error.trim().is_empty()) {
            return Err(format!("{program}: {}", paths::short(&error, 200)));
        }
        Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
    }

    /// As hexadecimal digits, which need no quoting anywhere.
    fn hex(text: &[u8]) -> String {
        text.iter().map(|b| format!("{b:02x}")).collect()
    }

    fn unhex(text: &str) -> Option<Vec<u8>> {
        let digits = text.as_bytes();
        let byte = |pair: &[u8]| u8::from_str_radix(std::str::from_utf8(pair).ok()?, 16).ok();
        (digits.len() % 2 == 0).then(|| digits.chunks(2).map(byte).collect())?
    }

    pub fn read(name: &str) -> Result<Vec<u8>, String> {
        let text = if plain() {
            fs::read_to_string(file(name)).map_err(|e| e.to_string())?
        } else if MAC {
            tool(&["find-generic-password", "-s", "sessionherd", "-a", name, "-w"], "")?
        } else {
            tool(&["lookup", "service", "sessionherd", "name", name], "")?
        };
        unhex(&text).ok_or_else(|| format!("the saved key {name} is damaged"))
    }

    pub fn write(name: &str, text: &[u8]) -> Result<(), String> {
        let text = hex(text);
        if plain() {
            return paths::write_atomic(&file(name), text).map_err(|e| e.to_string());
        }
        if MAC {
            let line = format!("add-generic-password -U -s sessionherd -a {name} -w {text}\n");
            tool(&["-i"], &line)?;
        } else {
            let label = format!("sherd key {name}");
            tool(&["store", "--label", &label, "service", "sessionherd", "name", name], &text)?;
        }
        paths::write_atomic(&file(name), "").map_err(|e| e.to_string())
    }

    pub fn delete(name: &str) -> Result<(), String> {
        if plain() {
            return Ok(());
        }
        let result = if MAC {
            tool(&["delete-generic-password", "-s", "sessionherd", "-a", name], "")
        } else {
            tool(&["clear", "service", "sessionherd", "name", name], "")
        };
        result.map(drop)
    }

    pub fn problem() -> Option<&'static str> {
        let found = || {
            std::env::var_os("PATH")
                .is_some_and(|p| std::env::split_paths(&p).any(|d| d.join("secret-tool").exists()))
        };
        (!MAC && !plain() && !found()).then_some(
            "secret-tool is missing. Install libsecret-tools (Debian, Ubuntu) or libsecret (Fedora, Arch)",
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_name_cannot_leave_the_folder() {
        for good in ["STRIPE_KEY", "shop/DATABASE_URL", "my-server.com"] {
            assert!(valid(good), "{good}");
        }
        for bad in ["", "/", "a/", "/a", "a//b", "a b", "a+b", r"a\b", "a:b", "ş", "$(x)"] {
            assert!(!valid(bad), "{bad}");
        }
        // Dots alone are part of a longer file name, never a folder.
        assert!(file("../x").ends_with("keys/..+x.key"));
    }
}
