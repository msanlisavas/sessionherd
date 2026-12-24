//! Notes that the person keeps for each project, to give one to Claude when its time has come.
use crate::{groups::change, paths, record, repos};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, HashMap},
    path::{Path, PathBuf},
    sync::{Mutex, PoisonError},
};

const MOST: usize = 200;
const LONGEST: usize = 20_000;

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Note {
    id: u64,
    text: String,
    /// When Claude got it last.
    used: u64,
}

#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
struct Project {
    path: PathBuf,
    notes: Vec<Note>,
}

/// By the key of their folder.
type Projects = BTreeMap<String, Project>;

fn file() -> PathBuf {
    paths::state().join("notes.json")
}

/// The repository a folder is in, or else the folder. A worktree belongs to its main repository.
fn root_of(folder: &Path) -> PathBuf {
    if repos::on_network(folder) {
        return folder.into();
    }
    let home = repos::key(&paths::user_home());
    // Some keep their settings in a repository that is their whole home folder.
    let inside = folder.ancestors().take_while(|p| repos::key(p) != home);
    let Some(root) = inside.into_iter().find(|p| p.join(".git").exists()) else {
        return folder.into();
    };
    let main = std::fs::read_to_string(root.join(".git")).ok().and_then(|text| {
        let git = repos::tidy(text.strip_prefix("gitdir:")?.trim());
        let list = git.parent().filter(|p| p.ends_with(".git/worktrees"))?;
        Some(list.parent()?.parent()?.to_path_buf())
    });
    main.filter(|p| p.is_dir()).unwrap_or_else(|| root.into())
}

/// Asked for every session whenever something changes, so it is remembered.
fn project_of(folder: &str) -> PathBuf {
    static KNOWN: Mutex<Option<HashMap<String, PathBuf>>> = Mutex::new(None);
    let mut known = KNOWN.lock().unwrap_or_else(PoisonError::into_inner);
    known
        .get_or_insert_default()
        .entry(folder.into())
        .or_insert_with(|| root_of(&repos::tidy(folder)))
        .clone()
}

fn shown(path: &Path) -> Value {
    let text = path.to_string_lossy();
    json!({"key": repos::key(path), "path": text, "name": record::folder_of(&text), "place": paths::with_tilde(&text)})
}

/// The project of a session as the page shows it.
pub fn project(folder: &str) -> Value {
    shown(&project_of(folder))
}

/// Every project that has notes, by its key.
pub fn all() -> Value {
    let all: Projects = paths::read_json(&file()).unwrap_or_default();
    let with_notes = |(key, p): (String, Project)| {
        let mut one = shown(&p.path);
        one["notes"] = json!(p.notes);
        (key, one)
    };
    Value::Object(all.into_iter().map(with_notes).collect())
}

fn within(folder: &str, work: impl FnOnce(&mut Vec<Note>) -> Result<(), String>) -> Result<(), String> {
    let path = project_of(folder);
    if !path.is_absolute() {
        return Err(format!("there is no folder {folder}"));
    }
    change(&file(), |all: &mut Projects| {
        let key = repos::key(&path);
        let project = all.entry(key.clone()).or_insert_with(|| Project { path, notes: Vec::new() });
        work(&mut project.notes)?;
        if project.notes.is_empty() {
            all.remove(&key);
        }
        Ok(())
    })
}

fn checked(text: &str) -> Result<String, String> {
    match text.trim() {
        "" => Err("write something first".into()),
        t if t.chars().count() > LONGEST => Err(format!("a note has at most {LONGEST} letters")),
        t => Ok(t.into()),
    }
}

const GONE: &str = "that note is not there any more";

pub fn add(folder: &str, text: &str) -> Result<(), String> {
    let text = checked(text)?;
    within(folder, |notes| {
        if notes.len() >= MOST {
            return Err(format!("a project has at most {MOST} notes"));
        }
        let id = notes.iter().map(|n| n.id).max().unwrap_or(0).max(paths::now_ms()) + 1;
        notes.push(Note { id, text, used: 0 });
        Ok(())
    })
}

pub fn edit(folder: &str, id: u64, text: &str) -> Result<(), String> {
    let text = checked(text)?;
    within(folder, |notes| {
        notes.iter_mut().find(|n| n.id == id).ok_or(GONE)?.text = text;
        Ok(())
    })
}

/// Puts a note somewhere else in the list, or deletes it.
pub fn place(folder: &str, id: u64, to: Option<usize>) -> Result<(), String> {
    within(folder, |notes| {
        let at = notes.iter().position(|n| n.id == id).ok_or(GONE)?;
        let note = notes.remove(at);
        if let Some(to) = to {
            notes.insert(to.min(notes.len()), note);
        }
        Ok(())
    })
}

pub fn used(folder: &str, id: u64) -> Result<(), String> {
    within(folder, |notes| {
        notes.iter_mut().find(|n| n.id == id).ok_or(GONE)?.used = paths::now_ms();
        Ok(())
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn a_worktree_and_a_folder_inside_belong_to_the_repository() {
        let dir = std::env::temp_dir().join(format!("sherd-notes-{}", std::process::id()));
        let (main, tree) = (dir.join("main"), dir.join("tree"));
        fs::create_dir_all(main.join(".git").join("worktrees").join("t")).unwrap();
        fs::create_dir_all(main.join("src").join("deep")).unwrap();
        fs::create_dir_all(tree.join("src")).unwrap();
        let link = main.join(".git").join("worktrees").join("t");
        fs::write(tree.join(".git"), format!("gitdir: {}\n", link.display().to_string().replace('\\', "/")))
            .unwrap();
        for inside in [main.clone(), main.join("src").join("deep"), tree.join("src")] {
            assert_eq!(repos::key(&root_of(&inside)), repos::key(&main), "{}", inside.display());
        }
        let _ = fs::remove_dir_all(&dir);
        assert_eq!(root_of(&dir), dir, "no repository");
    }
}
