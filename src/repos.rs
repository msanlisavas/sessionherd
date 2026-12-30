//! The folders someone works in, to start a session without looking for them: every folder Claude Code
//! was used in, and the git repositories next to those.
use crate::{
    accounts, claude,
    closed::{self, encoded},
    flags,
    paths::{self, user_home},
    providers,
    record::{self, Record, Status},
    wrapper,
};
use serde_json::Value;
use std::{
    collections::{BTreeSet, HashMap},
    env, fs,
    path::{Path, PathBuf},
};

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Repo {
    pub path: PathBuf,
    /// When Claude Code last wrote to a conversation here. 0: never, or long ago.
    pub used: u64,
}

impl Repo {
    pub fn name(&self) -> String {
        record::folder_of(&self.path.to_string_lossy())
    }

    pub fn place(&self) -> String {
        self.path.parent().map(|p| paths::with_tilde(&p.to_string_lossy())).unwrap_or_default()
    }
}

/// Windows does not tell `D:\Repos` from `d:/repos`.
pub fn key(path: &Path) -> String {
    let text = path.to_string_lossy();
    if cfg!(windows) {
        text.to_lowercase()
    } else {
        text.into_owned()
    }
}

/// With the separators of this system and without one at the end.
pub fn tidy(text: &str) -> PathBuf {
    let path = match text.strip_prefix('~') {
        Some(rest) if rest.is_empty() || rest.starts_with(['/', '\\']) => {
            user_home().join(rest.trim_start_matches(['/', '\\']))
        }
        _ => PathBuf::from(text),
    };
    let path: PathBuf = path.components().collect();
    match path.to_string_lossy().split_once(':') {
        Some((drive, rest)) if cfg!(windows) && drive.len() == 1 => {
            format!("{}:{rest}", drive.to_uppercase()).into()
        }
        _ => path,
    }
}

fn list_in(config: &Value, name: &str) -> Vec<PathBuf> {
    config[name].as_array().into_iter().flatten().filter_map(Value::as_str).map(tidy).collect()
}

/// The folders Claude Code keeps settings for.
fn used_with_claude() -> Vec<PathBuf> {
    let mut files: Vec<PathBuf> = accounts::dirs().iter().map(|d| d.join(".claude.json")).collect();
    // The default account has it next to its folder. A test or a user may have moved everything elsewhere.
    files.push(user_home().join(".claude.json"));
    let known = files.iter().filter_map(|f| paths::read_json::<Value>(f));
    known
        .flat_map(|k| {
            k["projects"].as_object().into_iter().flatten().map(|(p, _)| tidy(p)).collect::<Vec<_>>()
        })
        .collect()
}

/// A share on the network can take a minute to answer that it is not there.
pub fn on_network(path: &Path) -> bool {
    path.to_string_lossy().starts_with(r"\\")
}

/// Not places to come back to.
fn passing(path: &Path) -> bool {
    let text = path.to_string_lossy().replace('\\', "/");
    text.contains("/.claude/worktrees/")
        || path.starts_with(env::temp_dir())
        || path.starts_with(paths::state())
        || accounts::dirs().iter().any(|d| path.starts_with(d))
}

/// Is this a folder someone keeps repositories in? Too broad ones are not, and macOS asks the user before
/// a program may look into some.
fn holds_repos(dir: &Path) -> bool {
    let home = user_home();
    let private: &[&str] =
        if cfg!(target_os = "macos") { &["Downloads", "Documents", "Desktop"] } else { &["Downloads"] };
    dir.parent().is_some()
        && key(dir) != key(&home)
        && !private.iter().any(|name| key(dir) == key(&home.join(name)))
        && !dir.join(".git").exists()
}

fn repos_in(dir: &Path) -> Vec<PathBuf> {
    fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.join(".git").exists())
        .collect()
}

/// The last used first, then by name.
pub fn all() -> Vec<Repo> {
    let config = paths::config();
    let mut found: HashMap<String, Repo> = HashMap::new();
    let mut add = |path: PathBuf| {
        found.entry(key(&path)).or_insert(Repo { path, used: 0 });
    };
    let mut used = used_with_claude();
    let conversations = closed::by_project();
    let known: BTreeSet<String> = used.iter().map(|p| project(p)).collect();
    for (name, files) in &conversations {
        if !known.contains(name) {
            used.extend(closed::newest(files).map(|r| tidy(&r.cwd)));
        }
    }
    used.retain(|p| p.is_absolute() && !on_network(p) && !passing(p));
    let mut parents: HashMap<String, PathBuf> = HashMap::new();
    for parent in used.iter().filter_map(|p| p.parent()).filter(|p| holds_repos(p)) {
        parents.insert(key(parent), parent.into());
    }
    // What the user names is taken as it is.
    parents.extend(list_in(&config, "repo_folders").into_iter().map(|p| (key(&p), p)));
    used.into_iter().filter(|p| p.is_dir()).for_each(&mut add);
    parents.values().flat_map(|p| repos_in(p)).for_each(&mut add);

    let hidden = list_in(&config, "hide_folders");
    let mut out: Vec<Repo> = found
        .into_values()
        .filter(|r| !r.path.ancestors().any(|a| hidden.iter().any(|h| key(h) == key(a))))
        .collect();
    for r in &mut out {
        r.used =
            conversations.get(&project(&r.path)).and_then(|f| f.first()).map_or(0, |(_, at)| paths::ms(*at));
    }
    out.sort_by_cached_key(|r| (std::cmp::Reverse(r.used), r.name().to_lowercase(), key(&r.path)));
    out
}

/// The directory name Claude Code uses for conversations in this folder. It goes by where links lead.
fn project(path: &Path) -> String {
    // On Windows the resolved form is written differently, and links are rare.
    let real = if cfg!(windows) { None } else { fs::canonicalize(path).ok() };
    closed::project_key(&encoded(&real.as_deref().unwrap_or(path).to_string_lossy()))
}

/// Those that contain every word, the ones whose name starts with the text first.
pub fn search<'a>(all: &'a [Repo], text: &str) -> Vec<&'a Repo> {
    let text = text.trim().to_lowercase();
    let mut out: Vec<(u8, &Repo)> = all
        .iter()
        .filter_map(|r| {
            let (name, path) = (r.name().to_lowercase(), r.path.to_string_lossy().to_lowercase());
            let rank = match () {
                _ if name.starts_with(&text) => 0,
                _ if name.contains(&text) => 1,
                _ if text.split_whitespace().all(|w| path.contains(w)) => 2,
                _ => return None,
            };
            Some((rank, r))
        })
        .collect();
    out.sort_by_key(|(rank, _)| *rank);
    out.into_iter().map(|(_, r)| r).collect()
}

/// The one repository meant by a name or path.
fn find(wanted: &str) -> Result<Repo, String> {
    // A word is a name, even if a folder here happens to have it too.
    if wanted.starts_with(['.', '~']) || wanted.contains(['/', '\\']) {
        let path = env::current_dir().unwrap_or_default().join(tidy(wanted));
        // Without `.` and `..`, but not in the \\?\ form Windows resolves paths to.
        let mut clean = PathBuf::new();
        for part in path.components() {
            match part {
                std::path::Component::ParentDir => drop(clean.pop()),
                std::path::Component::CurDir => {}
                part => clean.push(part),
            }
        }
        if clean.is_dir() {
            return Ok(Repo { path: clean, used: 0 });
        }
        return Err(format!("there is no folder {}", clean.display()));
    }
    let all = all();
    let exact: Vec<&Repo> = all.iter().filter(|r| r.name().to_lowercase() == wanted.to_lowercase()).collect();
    let fits = if exact.is_empty() { search(&all, wanted) } else { exact };
    match fits[..] {
        [] => Err(format!("no repository is called \"{wanted}\"")),
        [one] => Ok(one.clone()),
        _ => {
            let list: Vec<String> =
                fits.iter().take(10).map(|r| format!("\n  {}", r.path.display())).collect();
            Err(format!(
                "\"{wanted}\" fits several folders, give more of the name or the path:{}\n",
                list.concat()
            ))
        }
    }
}

/// A record for a session that does not exist yet: opening it starts one.
pub fn new_session(repo: &Repo, provider: Option<&str>) -> Result<Record, String> {
    let config = paths::config();
    let args: Vec<String> = config["new_session_args"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::to_string)
        .collect();
    let parsed = flags::parse(&args);
    let account = accounts::for_folder(&repo.path.to_string_lossy());
    if let Some(id) = provider {
        providers::check(id, Some(&account), &repo.path)?;
    }
    closed::adopt(Record {
        session_id: wrapper::new_uuid(),
        cwd: repo.path.to_string_lossy().into_owned(),
        config_dir: Some(account),
        provider: provider.map(str::to_string),
        args: parsed.replay,
        // The one in the settings is a model of Claude.
        model: parsed.model.filter(|_| provider.is_none()),
        effort: parsed.effort,
        permission_mode: parsed.permission_mode,
        status: Status::Idle,
        ..Default::default()
    })
    .map_err(|e| e.to_string())
}

/// The last conversation in this folder, ready to be opened.
pub fn last_session(repo: &Repo) -> Result<Record, String> {
    let last = closed::by_project()
        .get(&project(&repo.path))
        .and_then(|files| closed::newest(files))
        .ok_or(format!("{} has no conversation yet", repo.name()))?;
    let is_open = |id: &str| {
        claude::all_live().iter().any(|l| l.session_id == id)
            || record::running().iter().any(|r| r.session_id == id)
    };
    if is_open(&last.session_id) {
        return Err(format!("The last conversation in {} is already open: {}", repo.name(), last.title()));
    }
    match record::cut().into_iter().find(|r| r.session_id == last.session_id) {
        Some(cut) => Ok(cut),
        None => closed::adopt(last).map_err(|e| e.to_string()),
    }
}

/// `sherd new <repo> [--last] [--with <provider>]`
pub fn open(wanted: &str, last: bool, with: Option<&str>) -> i32 {
    let record = find(wanted).and_then(|repo| {
        if last {
            last_session(&repo)
        } else {
            let with = with.map(providers::find).transpose()?.map(|p| p.id);
            if let Some(id) = with {
                if !providers::ask_for_key(id)? {
                    return Err("nothing was started without the key".into());
                }
            }
            new_session(&repo, with)
        }
    });
    match record {
        Ok(r) => {
            crate::terminal::open(&[r], false, &mut |line| println!("{line}"));
            0
        }
        Err(e) => {
            eprintln!("sherd: {e}");
            1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn repo(path: &str, used: u64) -> Repo {
        Repo { path: path.into(), used }
    }

    #[test]
    fn names_come_before_paths() {
        let all =
            [repo("/work/shop/api", 9), repo("/work/my-shop", 5), repo("/work/Shop", 1), repo("/x/blog", 0)];
        let names = |text: &str| search(&all, text).iter().map(|r| r.name()).collect::<Vec<_>>();
        assert_eq!(names("shop"), ["Shop", "my-shop", "api"]);
        assert_eq!(names("shop api"), ["api"]);
        assert_eq!(names(""), ["api", "my-shop", "Shop", "blog"]);
        assert!(names("zzz").is_empty());
    }

    #[test]
    fn too_broad_folders_are_not_searched() {
        let home = user_home();
        assert!(!holds_repos(&home) && !holds_repos(&home.join("Downloads")));
        assert!(!holds_repos(Path::new(if cfg!(windows) { r"D:\" } else { "/" })));
        assert!(holds_repos(&home.join("some code")));
        assert!(!holds_repos(Path::new(env!("CARGO_MANIFEST_DIR"))) || !Path::new(".git").exists());
    }

    #[test]
    fn paths_are_compared_as_the_system_does() {
        assert_eq!(tidy("~/code"), user_home().join("code"));
        assert_eq!(tidy("~x"), Path::new("~x"));
        if cfg!(windows) {
            assert_eq!(tidy("d:/Repos/a/").to_string_lossy(), r"D:\Repos\a");
            assert_eq!(key(&tidy("d:/Repos/a/")), key(Path::new(r"D:\repos\a")));
        }
    }
}
