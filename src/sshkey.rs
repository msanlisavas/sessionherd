//! SSH key files among the saved keys. `ssh` only takes a key from a file, so it gets one for as long as it runs.
use crate::{paths, sys};
use std::{
    fs,
    path::{Path, PathBuf},
};

/// How every OpenSSH key without a passphrase begins: "openssh-key-v1", and "none" as its cipher.
const OPEN: &str = "b3BlbnNzaC1rZXktdjEAAAAABG5vbm";

fn is_key(text: &str) -> bool {
    text.lines().any(|l| l.starts_with("-----BEGIN ") && l.trim_end().ends_with("PRIVATE KEY-----"))
}

/// The key as `ssh` wants it, `None` if this is something else, or why it cannot be used.
pub fn read(text: &str) -> Result<Option<String>, String> {
    let text = text.trim();
    if text.starts_with("PuTTY-User-Key-File") {
        return Err("this is a key of PuTTY. Open it in PuTTYgen, choose Conversions, Export OpenSSH key, and use that file".into());
    }
    let public = ["ssh-", "ecdsa-sha2-", "sk-ssh-", "sk-ecdsa-"].iter().any(|p| text.starts_with(p));
    if public && text.contains(" AAAA") || text.starts_with("---- BEGIN SSH2 PUBLIC KEY") {
        return Err("this is the public half of an SSH key. Use the file without .pub".into());
    }
    if !is_key(text) {
        return Ok(None);
    }
    if !text.lines().any(|l| l.starts_with("-----END ") && l.trim_end().ends_with("PRIVATE KEY-----")) {
        return Err("the end of this SSH key is missing. Use the whole file".into());
    }
    // OpenSSH refuses a key without a line break at its end, and some versions one with those of Windows.
    Ok(Some(text.lines().map(|l| l.trim_end().to_string() + "\n").collect()))
}

/// Whether a saved value is an SSH key.
pub fn is_saved(value: &str) -> bool {
    value.contains('\n') && is_key(value)
}

/// Whether it can only be used with its passphrase.
pub fn locked(key: &str) -> bool {
    if key.contains("BEGIN OPENSSH PRIVATE KEY") {
        let body: String = key.lines().filter(|l| !l.starts_with("-----")).collect();
        return !body.starts_with(OPEN);
    }
    key.contains("ENCRYPTED")
}

fn dir() -> PathBuf {
    paths::state().join("key-files")
}

/// A key in a file of its own, which is deleted when this is dropped.
pub struct KeyFile(PathBuf);

impl KeyFile {
    pub fn new(key: &str) -> Result<KeyFile, String> {
        let me = std::process::id();
        let file = dir().join(format!("{me}-{}", sys::start_time(me).unwrap_or_default()));
        let made = KeyFile(file);
        paths::write_atomic(&made.0, key).map_err(|e| format!("the SSH key cannot be given to ssh: {e}"))?;
        Ok(made)
    }

    /// Both the ssh of Git for Windows and the one of Windows take forward slashes.
    pub fn path(&self) -> String {
        let path = self.0.to_string_lossy();
        if cfg!(windows) {
            path.replace('\\', "/")
        } else {
            path.into_owned()
        }
    }

    fn options(&self) -> [String; 4] {
        // Without the last one, ssh tries the keys of an agent first and may be thrown out before it gets to this.
        ["-i".into(), self.path(), "-o".into(), "IdentitiesOnly=yes".into()]
    }

    /// For programs that start ssh by themselves.
    pub fn command(&self) -> String {
        let quoted = format!("'{}'", self.path().replace('\'', r"'\''"));
        format!("ssh -i {quoted} -o IdentitiesOnly=yes")
    }

    /// The command with this key, if it is ssh itself.
    pub fn add_to(&self, words: &[String]) -> Vec<String> {
        let mut words = words.to_vec();
        let name = Path::new(&words[0]).file_stem().unwrap_or_default().to_ascii_lowercase();
        if ["ssh", "scp", "sftp"].iter().any(|p| name == *p) {
            words.splice(1..1, self.options());
        }
        words
    }
}

impl Drop for KeyFile {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

/// Deletes what a sherd left behind that was ended before its command was done.
pub fn sweep() {
    for file in fs::read_dir(dir()).into_iter().flatten().flatten() {
        let name = file.file_name().to_string_lossy().into_owned();
        let owner = name.split_once('-').and_then(|(pid, start)| {
            // While it is written it ends in .<pid>.tmp
            Some((pid.parse::<u32>().ok()?, start.split('.').next()?.parse::<u64>().ok()?))
        });
        let alive = owner.is_some_and(|(pid, start)| sys::start_time(pid).unwrap_or_default() == start);
        if !alive {
            let _ = fs::remove_file(file.path());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(kind: &str, body: &str) -> String {
        format!("-----BEGIN {kind}PRIVATE KEY-----\r\n{body}\r\n-----END {kind}PRIVATE KEY-----")
    }

    #[test]
    fn keys_as_people_have_them() {
        let open = key("OPENSSH ", &format!("{OPEN}UAAAAEbm9uZQ"));
        let saved = read(&open).unwrap().unwrap();
        assert!(saved.ends_with("-----\n") && !saved.contains('\r') && is_saved(&saved));
        assert!(!locked(&saved));
        assert!(locked(&key("OPENSSH ", "b3BlbnNzaC1rZXktdjEAAAAACmFlczI1Ni1jdHI")));
        assert!(!locked(&key("RSA ", "MIIE")) && !locked(&key("", "MIIE")));
        assert!(locked(&key("ENCRYPTED ", "MIIE")));
        assert!(locked(&key("RSA ", "Proc-Type: 4,ENCRYPTED\r\n\r\nMIIE")));
    }

    #[test]
    fn what_is_no_key_for_ssh() {
        assert_eq!(read("sk_test_1234"), Ok(None));
        assert_eq!(read("ssh-is-my-password"), Ok(None));
        assert_eq!(read("-----BEGIN CERTIFICATE-----\nMIIE\n-----END CERTIFICATE-----"), Ok(None));
        for bad in [
            "ssh-ed25519 AAAAC3Nz me@pc",
            "PuTTY-User-Key-File-3: ssh-rsa",
            "-----BEGIN PRIVATE KEY-----\nMII",
        ] {
            assert!(read(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn only_ssh_itself_gets_options() {
        let file = KeyFile(PathBuf::from("/it's/1-2"));
        let words = |t: &str| t.split(' ').map(String::from).collect::<Vec<_>>();
        let with = |t: &str| file.add_to(&words(t)).join(" ");
        assert_eq!(with("ssh me@box ls"), "ssh -i /it's/1-2 -o IdentitiesOnly=yes me@box ls");
        assert_eq!(with("git push"), "git push");
        assert_eq!(file.command(), r"ssh -i '/it'\''s/1-2' -o IdentitiesOnly=yes");
    }
}
