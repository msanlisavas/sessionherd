//! Finds words in every conversation on this computer, also in those that no list shows any more.
use crate::{claude, closed, paths, record::Record};
use serde::Serialize;
use serde_json::Value;
use std::{
    fs::File,
    io::{BufRead, BufReader},
    path::{Path, PathBuf},
    sync::Mutex,
    thread,
    time::{Duration, Instant, SystemTime},
};

const SHOWN: usize = 40;
const PATIENCE: Duration = Duration::from_secs(20);
const AROUND: usize = 70;

#[derive(Serialize, Clone, Debug)]
pub struct Found {
    pub session: String,
    pub title: String,
    pub folder: String,
    pub place: String,
    /// When the conversation was last used.
    pub at: u64,
    /// The last place with all the words: before them, from the first to its end, and after.
    pub before: String,
    pub hit: String,
    pub after: String,
    /// The person said it, not Claude.
    pub you: bool,
}

#[derive(Serialize, Default)]
pub struct Answer {
    pub found: Vec<Found>,
    /// There was no time for all conversations, or there are more.
    pub more: bool,
}

/// Lower case letters that stay as long as they were, so that places in the text stay the same.
fn lower(text: &str) -> Vec<char> {
    text.chars()
        .map(|c| match c {
            'İ' => 'i',
            c => {
                let mut l = c.to_lowercase();
                match (l.next(), l.next()) {
                    (Some(one), None) => one,
                    _ => c,
                }
            }
        })
        .collect()
}

fn position(text: &[char], word: &[char]) -> Option<usize> {
    text.windows(word.len()).position(|w| w == word)
}

/// Lines without it need not be read as JSON, which takes most of the time.
fn plain_part(words: &[Vec<char>]) -> Vec<u8> {
    let parts = words.iter().flat_map(|w| w.split(|c| !c.is_ascii_alphanumeric() || *c == 'i'));
    parts.max_by_key(|p| p.len()).unwrap_or_default().iter().map(|c| *c as u8).collect()
}

fn has(line: &[u8], part: &[u8]) -> bool {
    let Some(first) = part.first() else {
        return true;
    };
    let (a, b) = (first.to_ascii_lowercase(), first.to_ascii_uppercase());
    let mut rest = line;
    while let Some(at) = rest.iter().position(|c| *c == a || *c == b) {
        rest = &rest[at..];
        if rest.get(..part.len()).is_some_and(|w| w.eq_ignore_ascii_case(part)) {
            return true;
        }
        rest = &rest[1..];
    }
    false
}

/// The last thing said in this file that has all the words.
fn search(path: &Path, words: &[Vec<char>], end: Instant) -> Option<(bool, String, String, String)> {
    let part = plain_part(words);
    let mut file = BufReader::with_capacity(1 << 18, File::open(path).ok()?);
    let mut line = Vec::new();
    let mut hit = None;
    loop {
        line.clear();
        if file.read_until(b'\n', &mut line).ok()? == 0 || Instant::now() > end {
            break;
        }
        // Long ones are pictures and what tools gave back.
        if line.len() > 1 << 20 || !has(&line, &part) {
            continue;
        }
        let Ok(entry) = serde_json::from_slice::<Value>(&line) else {
            continue;
        };
        // Claude's own summary repeats what was said before.
        if entry["isCompactSummary"] == true {
            continue;
        }
        let Some((kind, text)) = claude::text_of(&entry) else {
            continue;
        };
        let small = lower(&text);
        let places: Option<Vec<usize>> = words.iter().map(|w| position(&small, w)).collect();
        if let Some(at) = places.and_then(|p| p.first().copied()) {
            let text: Vec<char> = text.chars().collect();
            let to = at + words[0].len();
            let one_line =
                |c: &[char]| c.iter().map(|c| if c.is_whitespace() { ' ' } else { *c }).collect::<String>();
            hit = Some((
                kind == "user",
                one_line(&text[at.saturating_sub(AROUND)..at]),
                one_line(&text[at..to]),
                one_line(&text[to..(to + 2 * AROUND).min(text.len())]),
            ));
        }
    }
    hit
}

pub fn all(query: &str) -> Answer {
    let words: Vec<Vec<char>> = query.split_whitespace().map(lower).collect();
    if words.iter().map(Vec::len).sum::<usize>() < 2 {
        return Answer::default();
    }
    let end = Instant::now() + PATIENCE;
    let mut files: Vec<(PathBuf, SystemTime)> = closed::files();
    // The oldest first, because they are taken from the end.
    files.sort_by_key(|(_, at)| *at);
    let todo = Mutex::new(files);
    let found: Mutex<Vec<Found>> = Mutex::default();
    // Half the processors: the sessions need the others.
    let threads = thread::available_parallelism().map_or(1, |n| (n.get() / 2).clamp(1, 6));
    thread::scope(|scope| {
        for _ in 0..threads {
            scope.spawn(|| loop {
                let enough = found.lock().map_or(true, |f| f.len() >= SHOWN);
                if enough || Instant::now() > end {
                    return;
                }
                let Some((path, _)) = todo.lock().ok().and_then(|mut t| t.pop()) else {
                    return;
                };
                let Some((you, before, hit, after)) = search(&path, &words, end) else {
                    continue;
                };
                let Some(r) = closed::describe(&path) else {
                    continue;
                };
                let one = |r: Record| Found {
                    title: r.title(),
                    folder: r.folder(),
                    place: paths::with_tilde(&r.cwd),
                    at: r.status_at,
                    session: r.session_id,
                    before,
                    hit,
                    after,
                    you,
                };
                if let Ok(mut found) = found.lock() {
                    found.push(one(r));
                }
            });
        }
    });
    let mut found = found.into_inner().unwrap_or_default();
    found.sort_by_key(|f| std::cmp::Reverse(f.at));
    Answer { found, more: todo.into_inner().is_ok_and(|t| !t.is_empty()) }
}

/// `sherd find <words>`
pub fn run(query: &str) -> i32 {
    let answer = all(query);
    for f in &answer.found {
        println!("{:>4}  {} · {}", crate::bulk::age(f.at), f.folder, paths::short(&f.title, 60));
        println!("      {}", paths::short(&format!("{}{}{}", f.before, f.hit, f.after), 200));
        println!("      claude --resume {}\n", f.session);
    }
    if answer.found.is_empty() {
        println!("No conversation has that in it.");
    } else if answer.more {
        println!("There may be more in older conversations. Use more words to find them.");
    }
    answer.found.is_empty() as i32
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn finds_words_in_any_order_and_case() {
        let path = std::env::temp_dir().join(format!("sherd-find-{}.jsonl", std::process::id()));
        let line =
            |kind: &str, text: &str| json!({"type": kind, "message": {"content": text}}).to_string() + "\n";
        let text = line("user", "Why does the payment fail?")
            + &line("assistant", "The PAYMENT provider\nsent ÖDEME İptal, a timeout.")
            + &json!({"type": "user", "message": {"content": [{"type": "tool_result", "content": "payment timeout secret"}]}}).to_string();
        std::fs::write(&path, text).unwrap();
        let look = |q: &str| {
            let words: Vec<Vec<char>> = q.split_whitespace().map(lower).collect();
            search(&path, &words, Instant::now() + PATIENCE)
        };
        let (you, before, hit, after) = look("payment timeout").unwrap();
        assert_eq!((you, before.as_str(), hit.as_str()), (false, "The ", "PAYMENT"));
        assert!(after.starts_with(" provider sent"));
        assert!(look("payment why").unwrap().0);
        assert_eq!(look("ödeme iptal").unwrap().2, "ÖDEME");
        assert!(look("secret").is_none(), "what tools gave back is not searched");
        let _ = std::fs::remove_file(path);
    }
}
