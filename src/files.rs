//! Files that were given to the page. A browser does not tell where a file is, but it tells enough to find it
//! where people keep files. Only what is not found, or is no file yet, such as a screenshot, is kept as a copy.
//! Messages name a file as `@"path"`, which Claude Code reads without asking.
use crate::{paths, record, repos, sys};
use serde::Deserialize;
use std::{
    collections::{HashSet, VecDeque},
    fs, io,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

pub const LIMIT: usize = 50 * 1024 * 1024;
const KEPT: Duration = Duration::from_secs(7 * 86_400);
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

/// What a browser tells about a file.
#[derive(Deserialize)]
pub struct Known {
    name: String,
    size: u64,
    /// When it was changed, in milliseconds.
    at: u64,
}

/// Longer than this nobody waits. A copy is made then.
const PATIENCE: Duration = Duration::from_millis(1500);
const DEEPEST: usize = 7;

fn worth_a_look(name: &str) -> bool {
    // macOS asks the user before a program may look into some.
    let private = cfg!(target_os = "macos") && matches!(name, "Desktop" | "Documents" | "Downloads");
    !private
        && !name.starts_with(['.', '$'])
        && !matches!(name, "node_modules" | "target" | "obj" | "AppData" | "Library" | "__pycache__" | "venv")
}

/// Where the file is that somebody gave to the page.
pub fn find(known: &Known) -> Option<String> {
    let open = record::all().into_iter().map(|r| PathBuf::from(r.cwd));
    let places = open.chain([paths::user_home()]).chain(repos::all().into_iter().map(|r| r.path));
    look(places, known, Instant::now() + PATIENCE).map(|p| written(&p))
}

/// Folders that are near come first, the places one after the other in each round.
fn look(places: impl Iterator<Item = PathBuf>, known: &Known, end: Instant) -> Option<PathBuf> {
    let mut seen = HashSet::new();
    let mut next: VecDeque<(PathBuf, usize)> =
        places.filter(|p| p.is_absolute() && !repos::on_network(p)).map(|p| (p, 0)).collect();
    while let Some((dir, depth)) = next.pop_front() {
        if Instant::now() > end {
            return None;
        }
        if !seen.insert(repos::key(&dir)) {
            continue;
        }
        for e in fs::read_dir(&dir).into_iter().flatten().flatten() {
            let (Ok(kind), name) = (e.file_type(), e.file_name()) else { continue };
            let name = name.to_string_lossy();
            if kind.is_dir() && depth < DEEPEST && worth_a_look(&name) {
                next.push_back((e.path(), depth + 1));
            } else if kind.is_file() && name == known.name.as_str() {
                let same = e.metadata().is_ok_and(|m| {
                    m.len() == known.size
                        && m.modified().is_ok_and(|t| paths::ms(t).abs_diff(known.at) < 1000)
                });
                // Quotes would end the path in the message.
                if same && !e.path().to_string_lossy().contains('"') {
                    return Some(e.path());
                }
            }
        }
    }
    None
}

fn written(path: &Path) -> String {
    let path = path.to_string_lossy().into_owned();
    if cfg!(windows) {
        path.replace('\\', "/")
    } else {
        path
    }
}

/// Keeps a copy and says where. The same content under the same name is kept once.
pub fn add(name: &str, id: &str, content: &[u8]) -> io::Result<String> {
    sweep();
    let id = match id.len() == 16 && id.bytes().all(|b| b.is_ascii_hexdigit()) {
        true => id.into(),
        false => sys::random()?.iter().take(8).map(|b| format!("{b:02x}")).collect::<String>(),
    };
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
    Ok(written(&path))
}

/// Copies that nobody needs any more. Claude has read them into its conversation.
fn sweep() {
    for e in fs::read_dir(dir()).into_iter().flatten().flatten() {
        // A copy that is used again is written again.
        let files = fs::read_dir(e.path()).into_iter().flatten().flatten().map(|f| f.path());
        let changed = files.chain([e.path()]).filter_map(|p| fs::metadata(p).ok()?.modified().ok());
        let Some(last) = changed.max() else { continue };
        if last.elapsed().is_ok_and(|a| a > KEPT) {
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
        let ours = after.split_once('"').filter(|(path, _)| is_whole(path));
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

/// A whole path, as the page writes it.
fn is_whole(path: &str) -> bool {
    path.starts_with('/') || path.as_bytes().get(1..3) == Some(b":/")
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
    fn finds_the_file_itself() {
        let root = std::env::temp_dir().join(format!("sherd-find-{}", std::process::id()));
        let deep = root.join("a").join("b");
        fs::create_dir_all(&deep).unwrap();
        fs::create_dir_all(root.join("node_modules")).unwrap();
        for dir in [&deep, &root.join("node_modules")] {
            fs::write(dir.join("x.txt"), "123").unwrap();
        }
        let at = paths::ms(fs::metadata(deep.join("x.txt")).unwrap().modified().unwrap());
        let find = |name: &str, size, at| {
            let end = Instant::now() + Duration::from_secs(9);
            look([root.clone()].into_iter(), &Known { name: name.into(), size, at }, end)
        };
        assert_eq!(find("x.txt", 3, at), Some(deep.join("x.txt")));
        assert_eq!(find("x.txt", 4, at), None, "another size");
        assert_eq!(find("x.txt", 3, at - 5000), None, "changed at another time");
        assert_eq!(find("y.txt", 3, at), None);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn titles_have_names_instead_of_paths() {
        let path = "C:/Users/x/.sessionherd/files/0123456789abcdef/shot 1.png";
        assert_eq!(named(&format!("look\n@\"{path}\"")), "look\nshot 1.png");
        assert_eq!(named("say @\"src/a.rs\" and @\"b"), "say @\"src/a.rs\" and @\"b");
    }
}
