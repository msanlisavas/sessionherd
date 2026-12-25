//! Types a message into the prompt of a running Claude Code, as the person would. Nothing is restarted, so
//! background commands and loops go on. Only on Windows: elsewhere a program may not type in a terminal.
use crate::{
    claude, hook, notify,
    record::{self, Record, Status},
    sys,
    wrapper::Command,
};
use std::{
    thread::sleep,
    time::{Duration, Instant},
};

/// What the terminal shows around the cursor.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Screen {
    pub column: usize,
    pub line: usize,
    pub above: String,
    /// The line with the cursor, one entry per column.
    pub row: Vec<char>,
}

impl Screen {
    /// Is this the first line of the box for prompts, and not a menu or a list?
    fn in_box(&self) -> bool {
        self.above.starts_with("──")
            && matches!(self.row[..], ['❯' | '>', ' ' | '\u{a0}', ..])
            && self.column > 1
    }

    fn at_start(&self) -> bool {
        self.in_box() && self.column == 2
    }

    fn nothing_follows(&self) -> bool {
        self.row.iter().skip(self.column).all(|c| c.is_whitespace() || *c == '\0')
    }
}

/// Can what waits here be typed, once the prompt is free?
pub fn fits(r: &Record, c: &Command, status: Status) -> bool {
    cfg!(windows)
        && matches!(status, Status::Idle | Status::Background)
        && c.now
        && c.message_may_go(r, status)
        && !r.deputy
        && r.limit.is_none()
        && r.error.is_none()
}

/// Why a message still waits next to a background command, for the page.
pub fn held(r: &Record, c: &Command, now: u64) -> Option<&'static str> {
    if c.message.is_none() || claude::status_now(r) != Status::Background {
        return None;
    }
    if !fits(r, c, Status::Background) {
        let change = c.account.is_some() || c.mode.is_some();
        return Some(if change { "change" } else { "command" });
    }
    // Trying takes a moment. After that something else is in the prompt.
    (now.saturating_sub(c.created) > 12_000).then_some("prompt")
}

fn wait(most: u64, ready: impl Fn(&Screen) -> bool) -> Option<Screen> {
    let end = Instant::now() + Duration::from_millis(most);
    loop {
        let screen = sys::screen()?;
        if ready(&screen) {
            return Some(screen);
        }
        if Instant::now() > end {
            return None;
        }
        sleep(Duration::from_millis(40));
    }
}

/// The prompt is empty. A grey suggestion looks like text with the cursor before it, but goes when one types.
fn free() -> bool {
    let Some(screen) = sys::screen().filter(Screen::at_start) else {
        return false;
    };
    if screen.nothing_follows() {
        return true;
    }
    sys::type_text(" ");
    let empty = wait(800, |s| s.in_box() && s.column == 3).is_some_and(|s| s.nothing_follows());
    sys::type_text("\u{7f}");
    wait(800, Screen::at_start).is_some() && empty
}

/// More than this at once counts as text from somewhere else, which Claude does not take as the person's words.
const PIECE: usize = 300;

/// In small pastes, so that no letter works as a key, with Ctrl+J for a new line. Nothing in it can end a paste.
fn pasted(message: &str) -> String {
    let text = message.replace("\r\n", "\n");
    let text: String = text.chars().filter(|c| !c.is_control() || matches!(c, '\n' | '\t')).collect();
    // It would run as a command of the shell.
    let space = if text.starts_with('!') { " " } else { "" };
    let text: Vec<char> = space.chars().chain(text.chars()).collect();
    let line = |line: &[char]| {
        line.chunks(PIECE)
            .map(|c| format!("\u{1b}[200~{}\u{1b}[201~", c.iter().collect::<String>()))
            .collect::<String>()
    };
    text.split(|c| *c == '\n').map(line).collect::<Vec<_>>().join("\n")
}

/// Gives the waiting message to the Claude in this terminal. False when it still waits.
pub fn deliver(r: &Record) -> bool {
    let tab = &r.tab;
    if !free() {
        return false;
    }
    // Nobody else delivers it from here on.
    let Some(message) = Command::take_to_type(r, claude::status_now(r)) else {
        return false;
    };
    hook::remember_files(tab, &message);
    let before = record::load(tab).map_or(0, |r| r.status_at);
    sys::type_text(&pasted(&message));
    if wait(2500, |s| !s.at_start() && s.nothing_follows()).is_none() {
        let _ = Command { message: Some(message), now: true, ..Default::default() }.send(tab);
        return false;
    }
    // A long text takes a moment.
    sleep(Duration::from_millis(150));
    let accepted = || {
        record::load(tab).is_none_or(|r| r.status_at != before || claude::status_now(&r) == Status::Working)
            || sys::screen().is_some_and(|s| s.at_start())
    };
    for _ in 0..2 {
        sys::press_enter();
        for _ in 0..20 {
            sleep(Duration::from_millis(100));
            if accepted() {
                return true;
            }
        }
    }
    let title = record::load(tab).map(|r| r.title()).unwrap_or_default();
    notify::show(&title, "Your message is in the terminal, but was not sent. Press Enter there.");
    true
}

/// `sherd type <tab>`: for a tab whose own sherd is older and cannot do it.
pub fn run(tab: &str) -> i32 {
    let done = record::load(tab).is_some_and(|r| {
        r.alive()
            && Command::pending(tab).is_some_and(|c| fits(&r, &c, claude::status_now(&r)))
            && sys::join_terminal(r.claude_pid)
            && deliver(&r)
    });
    if done {
        0
    } else {
        1
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn screen(above: &str, row: &str, column: usize) -> Screen {
        Screen { above: above.into(), row: row.chars().collect(), column, line: 5 }
    }

    #[test]
    fn only_an_empty_prompt_is_typed_into() {
        let line = "──────── name ─";
        assert!(screen(line, "❯\u{a0}   ", 2).at_start());
        assert!(screen(line, "❯\u{a0}   ", 2).nothing_follows());
        assert!(!screen(line, "❯\u{a0}half", 6).at_start(), "a draft");
        assert!(!screen(line, "❯\u{a0}half", 2).nothing_follows(), "a draft or a suggestion");
        assert!(!screen("  4. Sonnet", "❯ 5. Haiku", 2).in_box(), "a menu");
        assert!(!screen(line, "!\u{a0}ls", 4).in_box(), "a command of the shell");
        assert!(!screen(line, "", 0).in_box());
    }

    #[test]
    fn a_message_cannot_press_keys() {
        let (from, to) = ("\u{1b}[200~", "\u{1b}[201~");
        assert_eq!(pasted("a\r\n\nb\u{1b}[201~\rc\u{3}"), format!("{from}a{to}\n\n{from}b[201~c{to}"));
        assert_eq!(pasted(&"x".repeat(PIECE + 1)).matches(from).count(), 2);
        assert_eq!(pasted("!rm"), "\u{1b}[200~ !rm\u{1b}[201~");
    }
}
