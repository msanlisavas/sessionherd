//! What a session has changed, as git sees it.
use crate::{closed, paths, record, statusline};
use serde::Serialize;
use std::{path::Path, time::Duration};

/// More than anybody reads, and what a browser shows without getting slow.
const LINES: usize = 1500;
const ALL_LINES: usize = 12_000;
const FILES: usize = 300;
const NEW_FILES: usize = 40;
const PATIENCE: Duration = Duration::from_secs(10);

#[derive(Serialize, Default, Debug)]
pub struct Change {
    pub path: String,
    /// `new`, `deleted`, `renamed` or `changed`.
    pub what: &'static str,
    pub added: usize,
    pub removed: usize,
    /// Each begins with a space, `+`, `-` or `@`.
    pub lines: Vec<String>,
    /// There are more lines than are shown, or it is not text.
    pub cut: bool,
}

#[derive(Serialize, Default, Debug)]
pub struct Changes {
    pub files: Vec<Change>,
    pub branch: String,
    /// The repository.
    pub folder: String,
    /// Commits since the session began.
    pub commits: Vec<String>,
    /// More files than are shown.
    pub more: usize,
    pub error: Option<&'static str>,
}

// A repository can name programs to run in its settings. Looking at it must not start them.
const SAFE: [&str; 6] = ["-c", "core.fsmonitor=false", "-c", "core.quotePath=false", "-c", "diff.external="];

fn git(cwd: &str, args: &[&str]) -> Option<String> {
    let mut all = SAFE.to_vec();
    all.extend(args);
    statusline::ask_git(cwd, &all, PATIENCE)
}

fn parse(text: &str, out: &mut Changes, budget: &mut usize) {
    let mut in_lines = false;
    for line in text.lines() {
        if line.starts_with("diff --git ") {
            in_lines = false;
            if out.files.len() >= FILES {
                out.more += 1;
                continue;
            }
            // Only a name for files that are empty or not text. Others say it again below.
            let path = line.rsplit_once(" b/").map_or("", |(_, p)| p).trim_end_matches('"').to_string();
            out.files.push(Change { path, what: "changed", ..Default::default() });
            continue;
        }
        let Some(file) = out.files.last_mut().filter(|_| out.more == 0) else {
            continue;
        };
        if !in_lines {
            match line {
                l if l.starts_with("new file") => file.what = "new",
                l if l.starts_with("deleted file") => file.what = "deleted",
                l if l.starts_with("rename from") => file.what = "renamed",
                l if l.starts_with("Binary files") => file.cut = true,
                l if l.starts_with("+++ b/") => file.path = l[6..].trim_end_matches('\t').to_string(),
                _ => {}
            }
            in_lines = line.starts_with("@@");
            if !in_lines {
                continue;
            }
        }
        match line.as_bytes().first() {
            Some(b'+') => file.added += 1,
            Some(b'-') => file.removed += 1,
            Some(b'\\') => continue,
            _ => {}
        }
        if file.lines.len() < LINES && *budget > 0 {
            *budget -= 1;
            file.lines.push(line.chars().take(600).collect());
        } else {
            file.cut = true;
        }
    }
}

/// The time of the first entry, as git understands it.
fn began(tab: &str) -> Option<String> {
    let path = crate::chat::file_of(tab)?;
    closed::first_time(&path)
}

pub fn of(tab: &str, since_start: bool) -> Changes {
    let mut out = Changes::default();
    let cwd = record::load(tab)
        .map(|r| r.cwd)
        .or_else(|| Some(closed::describe(&crate::chat::file_of(tab)?)?.cwd))
        .unwrap_or_default();
    if cwd.is_empty() || !Path::new(&cwd).is_dir() {
        out.error = Some("The folder of this session is gone.");
        return out;
    }
    let is_repo = |p: &Path| p.ancestors().any(|a| a.join(".git").exists());
    // A session can begin in a folder with many repositories and work in one of them.
    let place = match is_repo(Path::new(&cwd)) {
        true => Some(cwd.clone().into()),
        false => crate::chat::file_of(tab)
            .and_then(|f| crate::chat::places(&f).into_iter().find(|p| p.is_dir() && is_repo(p))),
    };
    let top = place.and_then(|p: std::path::PathBuf| {
        git(&p.to_string_lossy(), &["rev-parse", "--show-toplevel"]).map(|t| t.trim().to_string())
    });
    let Some(top) = top.filter(|t| !t.is_empty()) else {
        out.error = Some("This folder is not a git repository, so there is nothing to compare with.");
        return out;
    };
    let cwd = top.clone();
    out.folder = record::folder_of(&top);
    out.branch = git(&cwd, &["branch", "--show-current"]).unwrap_or_default().trim().into();
    // Before the first commit there is only the empty tree.
    const EMPTY: &str = "4b825dc642cb6eb9a060e54bf8d69288fbee4904";
    let head = git(&cwd, &["rev-parse", "--verify", "-q", "HEAD"]).map(|h| h.trim().to_string());
    let mut base = head.clone().filter(|h| !h.is_empty()).unwrap_or(EMPTY.into());
    if let Some(at) = began(tab).filter(|_| since_start && head.is_some()) {
        let before = git(&cwd, &["rev-list", "-1", &format!("--before={at}"), "HEAD"]).unwrap_or_default();
        base = if before.trim().is_empty() { EMPTY.into() } else { before.trim().into() };
        let log = git(&cwd, &["log", "--format=%h %s", "-n", "50", &format!("{base}..HEAD")]);
        out.commits =
            log.filter(|_| base != EMPTY).unwrap_or_default().lines().map(|l| paths::short(l, 120)).collect();
    }
    let mut budget = ALL_LINES;
    match git(
        &cwd,
        &[
            "diff",
            "--no-ext-diff",
            "--no-textconv",
            "--no-color",
            "-M",
            "--src-prefix=a/",
            "--dst-prefix=b/",
            &base,
            "--",
        ],
    ) {
        Some(text) => parse(&text, &mut out, &mut budget),
        None => out.error = Some("git did not answer. There may be too much to compare."),
    }
    let new = git(&cwd, &["ls-files", "--others", "--exclude-standard", "--full-name", "-z", ":/"]);
    let new = new.unwrap_or_default();
    let new: Vec<&str> = new.split('\0').filter(|p| !p.is_empty()).collect();
    out.more += new.len().saturating_sub(NEW_FILES);
    for path in new.into_iter().take(NEW_FILES) {
        out.files.push(untracked(Path::new(&top), path, &mut budget));
    }
    out
}

fn untracked(top: &Path, path: &str, budget: &mut usize) -> Change {
    let mut change = Change { path: path.into(), what: "new", ..Default::default() };
    let full = top.join(path);
    let small = std::fs::symlink_metadata(&full).is_ok_and(|m| m.is_file() && m.len() < 1 << 20);
    let text = small.then(|| std::fs::read(&full).ok()).flatten().and_then(|b| String::from_utf8(b).ok());
    let Some(text) = text.filter(|t| !t.contains('\0')) else {
        change.cut = true;
        return change;
    };
    change.added = text.lines().count();
    let shown = change.added.min(LINES).min(*budget);
    *budget -= shown;
    change.cut = shown < change.added;
    change.lines =
        text.lines().take(shown).map(|l| format!("+{}", l.chars().take(600).collect::<String>())).collect();
    change
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_what_git_says() {
        let text = "diff --git a/src/a b.rs b/src/a b.rs\nindex 1..2 100644\n--- a/src/a b.rs\t\n+++ b/src/a b.rs\t\n@@ -1,2 +1,2 @@ fn x\n same\n--- old\n+++ new\n\\ No newline at end of file\ndiff --git a/x.png b/x.png\nnew file mode 100644\nBinary files /dev/null and b/x.png differ\ndiff --git a/old b/old\ndeleted file mode 100644\n--- a/old\n+++ /dev/null\n@@ -1 +0,0 @@\n-gone\n";
        let mut out = Changes::default();
        parse(text, &mut out, &mut 100);
        let seen: Vec<_> =
            out.files.iter().map(|f| (f.path.as_str(), f.what, f.added, f.removed, f.cut)).collect();
        assert_eq!(
            seen,
            [
                ("src/a b.rs", "changed", 1, 1, false),
                ("x.png", "new", 0, 0, true),
                ("old", "deleted", 0, 1, false)
            ]
        );
        assert_eq!(out.files[0].lines, ["@@ -1,2 +1,2 @@ fn x", " same", "--- old", "+++ new"]);
        let mut few = Changes::default();
        parse(text, &mut few, &mut 1);
        assert!(few.files[0].cut && few.files[0].lines.len() == 1 && few.files[0].added == 1);
    }
}
