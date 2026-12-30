//! Conversations that are not open anywhere, whether or not they ever ran through sherd. Claude Code
//! keeps each one in `~/.claude/projects/<folder>/<session>.jsonl`.
use crate::{
    accounts, claude, flags, keep, paths, providers,
    record::{self, Record},
    tasks, wrapper,
};
use serde_json::Value;
use std::{
    collections::{HashMap, HashSet},
    fs,
    io::{self, Read, Seek, SeekFrom},
    path::{Path, PathBuf},
    time::SystemTime,
};

const DAYS: u64 = 7;
/// How many the lists show.
pub const SHOWN: usize = 10;

/// Remembers what it read: the screen asks every second, and a conversation can be hundreds of megabytes.
#[derive(Default)]
pub struct Closed {
    read: HashMap<PathBuf, (SystemTime, Option<Record>)>,
    /// How many Claude Code deletes within days, unless the user has chosen when it does.
    pub expiring: usize,
}

impl Closed {
    fn cached(&mut self, path: &Path, at: SystemTime) -> Option<Record> {
        match self.read.get(path) {
            Some((then, found)) if *then == at => found.clone(),
            _ => {
                let found = read(path, at);
                self.read.insert(path.to_path_buf(), (at, found.clone()));
                found
            }
        }
    }

    /// Newest first. Until one is opened its `tab` is the session id.
    pub fn list(&mut self, limit: usize) -> Vec<Record> {
        let mut known: HashSet<String> = claude::all_live().into_iter().map(|l| l.session_id).collect();
        known.extend(record::running().into_iter().chain(record::cut()).map(|r| r.session_id));
        let mut files = files();
        self.expiring = 0;
        for dir in accounts::dirs().iter().filter(|d| keep::undecided(d)) {
            let old = files.iter().filter(|(p, at)| keep::warns_about(*at) && p.starts_with(dir));
            let old: Vec<_> = old.cloned().collect();
            self.expiring += old.into_iter().filter(|(path, at)| self.cached(path, *at).is_some()).count();
        }
        files.retain(|(_, at)| at.elapsed().map_or(true, |age| age.as_secs() < DAYS * 86_400));
        let mut out = Vec::new();
        for (path, at) in files {
            if out.len() == limit {
                break;
            }
            if path.file_stem().is_some_and(|s| known.contains(&*s.to_string_lossy())) {
                continue;
            }
            out.extend(self.cached(&path, at).filter(|r| Path::new(&r.cwd).is_dir()));
        }
        out
    }
}

/// The conversations of all accounts. One that went to another account is the newer of the two.
pub fn files() -> Vec<(PathBuf, SystemTime)> {
    let mut all: Vec<_> = accounts::dirs().iter().flat_map(|d| files_in(d)).collect();
    all.sort_by_key(|(_, at)| std::cmp::Reverse(*at));
    let mut seen = HashSet::new();
    all.retain(|(path, _)| seen.insert(path.file_name().map(ToOwned::to_owned)));
    all
}

pub fn files_in(claude: &Path) -> Vec<(PathBuf, SystemTime)> {
    let entries = |dir: &Path| fs::read_dir(dir).into_iter().flatten().flatten();
    entries(&claude.join("projects"))
        .flat_map(|d| entries(&d.path()).collect::<Vec<_>>())
        .filter_map(|e| Some((e.path(), e.metadata().ok()?.modified().ok()?)))
        .filter(|(p, _)| {
            p.extension().is_some_and(|x| x == "jsonl")
                && p.file_stem().is_some_and(|s| flags::is_uuid(&s.to_string_lossy()))
        })
        .collect()
}

/// Windows may write the same folder with other capitals.
pub fn project_key(name: &str) -> String {
    if cfg!(windows) {
        name.to_lowercase()
    } else {
        name.to_string()
    }
}

/// Every conversation, newest first, under its project's directory name.
pub fn by_project() -> HashMap<String, Vec<(PathBuf, SystemTime)>> {
    let mut out: HashMap<String, Vec<_>> = HashMap::new();
    for (path, at) in files() {
        if let Some(project) = path.parent().and_then(Path::file_name) {
            out.entry(project_key(&project.to_string_lossy())).or_default().push((path, at));
        }
    }
    out.values_mut().for_each(|list| list.sort_by_key(|(_, at)| std::cmp::Reverse(*at)));
    out
}

/// The newest of these that a person had. The rest can be hundreds of runs of a script.
pub fn newest(files: &[(PathBuf, SystemTime)]) -> Option<Record> {
    files.iter().take(20).find_map(|(path, at)| read(path, *at))
}

/// The entries at both ends of a conversation. Lines cut by the size limit do not parse and are skipped.
fn ends(path: &Path) -> io::Result<Vec<Value>> {
    const START: u64 = 64 * 1024;
    const END: u64 = 256 * 1024;
    let mut file = fs::File::open(path)?;
    let size = file.metadata()?.len();
    let mut bytes = Vec::new();
    if size <= START + END {
        file.read_to_end(&mut bytes)?;
    } else {
        file.by_ref().take(START).read_to_end(&mut bytes)?;
        bytes.push(b'\n');
        file.seek(SeekFrom::Start(size - END))?;
        file.read_to_end(&mut bytes)?;
    }
    Ok(bytes.split(|b| *b == b'\n').filter_map(|l| serde_json::from_slice(l).ok()).collect())
}

/// Claude names a project's directory after its folder, with a dash for everything else than a-z and 0-9.
pub fn encoded(folder: &str) -> String {
    folder
        .encode_utf16()
        .map(|u| char::from_u32(u.into()).filter(char::is_ascii_alphanumeric).unwrap_or('-'))
        .collect()
}

/// Where `--resume` finds the conversation: not always where it worked, which may be a worktree inside.
fn home_folder(entries: &[Value], project: &str) -> Option<String> {
    let folders = || entries.iter().filter_map(|e| e["cwd"].as_str());
    folders()
        .flat_map(|f| Path::new(f).ancestors())
        .map(|f| f.to_string_lossy().into_owned())
        .find(|f| encoded(f) == project)
        .or_else(|| folders().next().map(str::to_string))
}

fn read(path: &Path, at: SystemTime) -> Option<Record> {
    let entries = ends(path).ok()?;
    let last = |key: &str| {
        entries.iter().rev().find_map(|e| e[key].as_str()).filter(|s| !s.is_empty()).map(str::to_string)
    };
    // Scripts (claude -p, the SDK) and the deputy.
    if last("entrypoint").is_some_and(|e| e.starts_with("sdk"))
        || last("agentName").as_deref() == Some("sherd deputy")
    {
        return None;
    }
    let name = last("customTitle").or_else(|| last("aiTitle")).unwrap_or_default();
    let first_prompt = entries.iter().find_map(claude::prompt_of).unwrap_or_default();
    if name.is_empty() && first_prompt.is_empty() {
        return None;
    }
    let session_id = path.file_stem()?.to_string_lossy().into_owned();
    let permission_mode = last("permissionMode");
    // Claude resumes with the default model, not with the one the conversation used.
    let model = entries
        .iter()
        .rev()
        .filter(|e| e["type"] == "assistant" && e["isSidechain"] != true)
        .filter_map(|e| e["message"]["model"].as_str())
        .find(|m| !m.starts_with('<'))
        .map(str::to_string);
    let provider = providers::of_session(&session_id);
    let model = match &provider {
        Some(id) => providers::model(id, model),
        None => model,
    };
    let at = paths::ms(at);
    Some(Record {
        tab: session_id.clone(),
        cwd: home_folder(&entries, &path.parent()?.file_name()?.to_string_lossy())?,
        name,
        first_prompt: first_prompt.chars().take(200).collect(),
        // So the mode can still be switched back to.
        args: match permission_mode.as_deref() {
            Some("bypassPermissions") => vec!["--dangerously-skip-permissions".into()],
            _ => Vec::new(),
        },
        permission_mode,
        model,
        transcript: path.to_string_lossy().into_owned(),
        config_dir: Some(accounts::of_transcript(path)),
        provider,
        prompted: true,
        status_at: at,
        updated: at,
        session_id,
        ..Default::default()
    })
}

/// The conversation in a file. Nothing if a script had it.
pub fn describe(path: &Path) -> Option<Record> {
    let at = fs::metadata(path).and_then(|m| m.modified()).ok()?;
    read(path, at)
}

/// When a conversation began, as Claude Code wrote it down.
pub fn first_time(path: &Path) -> Option<String> {
    ends(path).ok()?.iter().find_map(|e| e["timestamp"].as_str().map(str::to_string))
}

/// Gives a closed conversation a tab of its own, so it can be opened like a cut one.
pub fn adopt(mut r: Record) -> io::Result<Record> {
    r.tab = wrapper::new_uuid()[..8].to_string();
    r.updated = paths::now_ms();
    // Its list waits until the person has written to it.
    r.halted = tasks::take_up(&r.session_id, &r.tab);
    record::save(&r)?;
    Ok(r)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_worktree_belongs_to_its_project() {
        let (top, inside, project) = if cfg!(windows) {
            (r"C:\work\Bürö app", r"C:\work\Bürö app\.claude\worktrees\x", "C--work-B-r--app")
        } else {
            ("/work/Bürö app", "/work/Bürö app/.claude/worktrees/x", "-work-B-r--app")
        };
        let entries = [json!({"type": "mode"}), json!({"cwd": inside})];
        assert_eq!(home_folder(&entries, project).as_deref(), Some(top));
        assert_eq!(home_folder(&entries, "something-else").as_deref(), Some(inside));
        assert_eq!(home_folder(&entries[..1], project), None);
    }

    #[test]
    fn long_conversations_are_read_at_both_ends() {
        let path = std::env::temp_dir().join(format!("sherd-ends-{}.jsonl", std::process::id()));
        let middle = format!("{}\n", json!({"n": 0, "x": "ö".repeat(5000)})).repeat(100);
        fs::write(&path, format!("{}\n{middle}{}\n", json!({"n": 1}), json!({"n": 2}))).unwrap();
        let entries = ends(&path).unwrap();
        let _ = fs::remove_file(&path);
        assert_eq!((entries[0]["n"].as_u64(), entries.last().unwrap()["n"].as_u64()), (Some(1), Some(2)));
        assert!(entries.len() < 60 && entries.len() > 20, "{}", entries.len());
    }
}
