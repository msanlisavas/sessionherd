//! Files that were given to the page. A browser does not tell where a file is, so a copy is kept that Claude
//! can read. Messages name it as `@"path"`, which Claude Code reads without asking.
use crate::{paths, sys};
use std::{fs, io, path::PathBuf, time::Duration};

pub const LIMIT: usize = 50 * 1024 * 1024;
const KEPT: Duration = Duration::from_secs(30 * 86_400);
const LONGEST: usize = 100;

fn dir() -> PathBuf {
    paths::state().join("files")
}

/// A name that is a name everywhere, and cannot end the quotes around the path.
fn safe(name: &str) -> String {
    let name = name.rsplit(['/', '\\']).next().unwrap_or_default();
    let name: String =
        name.chars().map(|c| if c.is_control() || r#"<>:"|?*"#.contains(c) { '_' } else { c }).collect();
    // The end says what kind of file it is.
    let extra = name.chars().count().saturating_sub(LONGEST);
    let name: String = name.chars().skip(extra).collect();
    match name.trim().trim_end_matches(['.', ' ']) {
        "" => "file".into(),
        name => name.into(),
    }
}

/// Keeps a copy and says where.
pub fn add(name: &str, content: &[u8]) -> io::Result<String> {
    sweep();
    let id: String = sys::random()?.iter().take(8).map(|b| format!("{b:02x}")).collect();
    let folder = dir().join(id);
    fs::create_dir_all(&folder)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(dir(), fs::Permissions::from_mode(0o700))?;
    }
    let path = folder.join(safe(name));
    if let Err(e) = fs::write(&path, content) {
        let _ = fs::remove_dir_all(&folder);
        return Err(e);
    }
    let path = path.to_string_lossy().into_owned();
    Ok(if cfg!(windows) { path.replace('\\', "/") } else { path })
}

/// Copies that nobody needs any more. Claude has read them into its conversation.
fn sweep() {
    for e in fs::read_dir(dir()).into_iter().flatten().flatten() {
        let age = e.metadata().and_then(|m| m.modified()).ok().and_then(|t| t.elapsed().ok());
        if age.is_some_and(|a| a > KEPT) {
            let _ = fs::remove_dir_all(e.path());
        }
    }
}

/// The text with only the names of such files, for a title.
pub fn named(text: &str) -> String {
    let mut out = String::new();
    let mut rest = text;
    while let Some((before, after)) = rest.split_once("@\"") {
        out += before;
        let ours = after.split_once('"').filter(|(path, _)| is_ours(path));
        match ours {
            Some((path, after)) => {
                out += path.rsplit('/').next().unwrap_or_default();
                rest = after;
            }
            None => {
                out += "@\"";
                rest = after;
            }
        }
    }
    out + rest
}

fn is_ours(path: &str) -> bool {
    let mut parts = path.rsplit('/').skip(1);
    parts.next().is_some_and(|id| id.len() == 16 && id.bytes().all(|b| b.is_ascii_hexdigit()))
        && parts.next() == Some("files")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_cannot_leave_the_folder_or_the_quotes() {
        assert_eq!(safe("shot 1.png"), "shot 1.png");
        assert_eq!(safe("../../a\\b\"c\n.txt"), "b_c_.txt");
        assert_eq!(safe(".."), "file");
        assert_eq!(safe("  "), "file");
        let long = safe(&("ö".repeat(300) + ".pdf"));
        assert!(long.chars().count() == LONGEST && long.ends_with(".pdf"));
    }

    #[test]
    fn titles_have_names_instead_of_paths() {
        let path = "C:/Users/x/.sessionherd/files/0123456789abcdef/shot 1.png";
        assert_eq!(named(&format!("look\n@\"{path}\"")), "look\nshot 1.png");
        assert_eq!(named("say @\"src/a.rs\" and @\"b"), "say @\"src/a.rs\" and @\"b");
    }
}
