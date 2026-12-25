//! Opens cut sessions again, each in its own tab.
use crate::{paths, record::Record, sys};
use std::{
    collections::HashMap,
    env,
    path::Path,
    process::{Command, Stdio},
    thread::sleep,
    time::{Duration, Instant},
};

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Terminal {
    /// Windows Terminal.
    Wt,
    /// A PowerShell window of its own.
    Console,
    ITerm,
    /// Terminal.app on macOS.
    Apple,
    Tmux,
    Gnome,
    /// Print the commands.
    None,
}

fn in_path(name: &str) -> bool {
    env::var_os("PATH").is_some_and(|p| env::split_paths(&p).any(|d| d.join(name).exists()))
}

pub fn detect() -> Terminal {
    let set = |name: &str| env::var_os(name).is_some_and(|v| !v.is_empty());
    if let Ok(name) = env::var("SESSIONHERD_TERMINAL") {
        return match name.as_str() {
            "wt" => Terminal::Wt,
            "console" => Terminal::Console,
            "iterm" => Terminal::ITerm,
            "terminal" => Terminal::Apple,
            "tmux" => Terminal::Tmux,
            "gnome" => Terminal::Gnome,
            _ => Terminal::None,
        };
    }
    if cfg!(windows) {
        return if in_path("wt.exe") { Terminal::Wt } else { Terminal::Console };
    }
    if set("TMUX") {
        return Terminal::Tmux;
    }
    if cfg!(target_os = "macos") {
        return if env::var("TERM_PROGRAM").is_ok_and(|t| t == "iTerm.app") {
            Terminal::ITerm
        } else {
            Terminal::Apple
        };
    }
    if (set("DISPLAY") || set("WAYLAND_DISPLAY")) && in_path("gnome-terminal") {
        return Terminal::Gnome;
    }
    Terminal::None
}

fn sh_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', r"'\''"))
}

fn ps_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "''"))
}

/// Windows Terminal splits its command line at `;`, even inside quotes.
fn wt_escape(s: &str) -> String {
    s.replace(';', r"\;")
}

fn apple_quote(s: &str) -> String {
    format!("\"{}\"", s.replace('\\', r"\\").replace('"', "\\\""))
}

/// The program and arguments that open one tab running `sherd <args>`.
pub fn command(terminal: Terminal, sherd: &str, cwd: &str, title: &str, args: &[&str]) -> Vec<String> {
    let own = |list: &[&str]| list.iter().map(|s| s.to_string()).collect::<Vec<_>>();
    let title: String = title.chars().filter(|c| !c.is_control()).collect();
    // Tab ids and flags only: nothing here needs quoting.
    let args = args.join(" ");
    let ps = format!("& {} {args}", ps_quote(sherd));
    // The shell stays open afterwards, like a tab the user opened.
    let sh = format!("{} {args}; exec \"${{SHELL:-/bin/sh}}\" -l", sh_quote(sherd));
    let in_folder = format!("cd {} && {} {args}", sh_quote(cwd), sh_quote(sherd));
    match terminal {
        Terminal::Wt => own(&[
            "wt.exe", "-w", "0", "new-tab", "--title", &wt_escape(&title), "-d", &wt_escape(cwd),
            "powershell.exe", "-NoLogo", "-NoExit", "-Command", &wt_escape(&ps),
        ]),
        Terminal::Console => own(&["powershell.exe", "-NoLogo", "-NoExit", "-Command", &ps]),
        Terminal::Tmux => own(&["tmux", "new-window", "-d", "-c", cwd, "-n", &title, &sh]),
        Terminal::Gnome => own(&[
            "gnome-terminal", "--tab", "--title", &title, "--working-directory", cwd, "--", "sh", "-c", &sh,
        ]),
        Terminal::ITerm => own(&[
            "osascript",
            "-e",
            &format!(
                "tell application \"iTerm2\"\nactivate\nif (count of windows) = 0 then\ncreate window with default profile\nelse\ntell current window to create tab with default profile\nend if\ntell current session of current window to write text {}\nend tell",
                apple_quote(&in_folder)
            ),
        ]),
        Terminal::Apple => own(&[
            "osascript",
            "-e",
            &format!("tell application \"Terminal\"\nactivate\ndo script {}\nend tell", apple_quote(&in_folder)),
        ]),
        Terminal::None if cfg!(windows) => vec![format!("cd {}; {ps}", ps_quote(cwd))],
        Terminal::None => vec![in_folder],
    }
}

/// The shell a session was started from. It stays behind in its tab when the session ends.
pub struct Shell {
    pid: u32,
    start: u64,
    wrapper: (u32, u64),
}

/// The shells of open sessions, as far as closing them closes nothing but the tab.
pub fn shells(records: &[Record]) -> Vec<Shell> {
    let all = sys::processes();
    let shell_of = |r: &Record| {
        let own = all.iter().find(|p| p.pid == r.wrapper_pid && r.alive())?;
        let shell = all.iter().find(|p| p.pid == own.parent && p.is_shell())?;
        let start = sys::start_time(shell.pid)?;
        // A later process may have been given the id of a parent that is gone.
        (start <= r.wrapper_start && sys::owns_tab(shell, &all)).then_some(Shell {
            pid: shell.pid,
            start,
            wrapper: (r.wrapper_pid, r.wrapper_start),
        })
    };
    records.iter().filter_map(shell_of).collect()
}

/// Closes the tabs in the background once their sessions have ended and `ready` agrees. A tab in which
/// something else runs stays.
pub fn close_tabs(mut shells: Vec<Shell>, ready: impl Fn() -> bool + Send + 'static) {
    /// Prompts start short-lived programs of their own. What takes longer is the user's.
    const BUSY: Duration = Duration::from_secs(3);
    /// A shell that runs a script may need a moment to start the next program in it.
    const NEXT: Duration = Duration::from_millis(1500);
    std::thread::spawn(move || {
        let end = Instant::now() + Duration::from_secs(20);
        let mut ended: HashMap<u32, Instant> = HashMap::new();
        while !shells.is_empty() && Instant::now() < end {
            sleep(Duration::from_millis(250));
            if !ready() {
                continue;
            }
            let all = sys::processes();
            shells.retain(|shell| {
                if sys::start_time(shell.wrapper.0) == Some(shell.wrapper.1) {
                    return true;
                }
                if sys::start_time(shell.pid) != Some(shell.start) {
                    return false;
                }
                let since = *ended.entry(shell.pid).or_insert_with(Instant::now);
                if all.iter().any(|p| p.parent == shell.pid && p.name != "conhost") {
                    return since.elapsed() < BUSY;
                }
                if since.elapsed() < NEXT {
                    return true;
                }
                sys::end_shell(shell.pid);
                false
            });
        }
    });
}

/// Set by claude for what it starts. A new tab opened from inside a session is not part of it.
const OF_A_SESSION: &[&str] = &[
    crate::hook::TAB_VAR,
    "AI_AGENT",
    "CLAUDECODE",
    "CLAUDE_EFFORT",
    "CLAUDE_PID",
    "CLAUDE_CODE_CHILD_NOTES_DIR",
    "CLAUDE_CODE_CHILD_SESSION",
    "CLAUDE_CODE_ENTRYPOINT",
    "CLAUDE_CODE_EXECPATH",
    "CLAUDE_CODE_MESSAGING_SOCKET",
    "CLAUDE_CODE_MESSAGING_TOKEN",
    "CLAUDE_CODE_SESSION_ATTENDED",
    "CLAUDE_CODE_SESSION_ID",
    "CLAUDE_CODE_STARTER_READS_FOLDER_SETTINGS",
];

/// Opens every record and reports each through `say`. Returns how many tabs were asked for.
pub fn open(records: &[Record], carry_on: bool, say: &mut dyn FnMut(String)) -> usize {
    let terminal = detect();
    let sherd = env::current_exe().unwrap_or_else(|_| "sherd".into());
    let sherd = sherd.to_string_lossy();
    let mut opened = 0;
    if terminal == Terminal::None {
        say("No supported terminal found. Run each of these in a tab of its own:".into());
    }
    for r in records {
        let title = r.title();
        let tab_title = if r.prompted { r.title() } else { r.folder() };
        if !Path::new(&r.cwd).is_dir() {
            say(format!("  ! {}: the folder {} is gone, skipped", title, paths::clean(&r.cwd)));
            continue;
        }
        let mut args = vec!["resume", r.tab.as_str()];
        if carry_on {
            args.push("--continue");
        }
        let line = command(terminal, &sherd, &r.cwd, &paths::short(&tab_title, 40), &args);
        if terminal == Terminal::None {
            say(format!("  {}", line[0]));
            continue;
        }
        let mut process = Command::new(&line[0]);
        for name in OF_A_SESSION {
            process.env_remove(name);
        }
        process.args(&line[1..]).current_dir(&r.cwd);
        #[cfg(windows)]
        if terminal == Terminal::Console {
            const CREATE_NEW_CONSOLE: u32 = 0x10;
            std::os::windows::process::CommandExt::creation_flags(&mut process, CREATE_NEW_CONSOLE);
        }
        if terminal != Terminal::Console {
            process.stdin(Stdio::null()).stdout(Stdio::null());
        }
        match process.spawn() {
            Ok(mut child) => {
                opened += 1;
                say(format!("  + {} · {}", r.folder(), title));
                if terminal != Terminal::Console {
                    let _ = child.wait();
                }
                // Tabs opened at the same moment can land in the wrong order or window.
                sleep(Duration::from_millis(300));
            }
            Err(e) => say(format!("  ! {}: cannot open {}: {e}", title, line[0])),
        }
    }
    opened
}

/// Opens a small window that runs `sherd <args>` and closes when that ends.
pub fn popup(args: &[&str]) -> bool {
    let sherd = env::current_exe().unwrap_or_else(|_| "sherd".into());
    let terminal = detect();
    if terminal == Terminal::None {
        return false;
    }
    let line = format!("{} {}", sh_quote(&sherd.to_string_lossy()), args.join(" "));
    let mut process = match terminal {
        // The program itself in a new window, which also comes to the front.
        Terminal::Wt | Terminal::Console => Command::new(&sherd),
        Terminal::Tmux => Command::new("tmux"),
        Terminal::Gnome => Command::new("gnome-terminal"),
        _ => Command::new("osascript"),
    };
    match terminal {
        Terminal::Wt | Terminal::Console => process.args(args),
        Terminal::Tmux => process.args(["new-window", &line]),
        Terminal::Gnome => process.args(["--", "sh", "-c", &line]),
        // Terminal.app: iTerm2 may not be allowed to be controlled by the program that asks.
        _ => {
            let script = apple_quote(&format!("{line}; exit"));
            process.args([
                "-e",
                &format!("tell application \"Terminal\"\nactivate\ndo script {script}\nend tell"),
            ])
        }
    };
    for name in OF_A_SESSION {
        process.env_remove(name);
    }
    #[cfg(windows)]
    {
        const CREATE_NEW_CONSOLE: u32 = 0x10;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        // Tests type into a console that nobody has to look at. Not in released programs.
        let hidden = cfg!(debug_assertions) && env::var_os("SESSIONHERD_HIDDEN_POPUP").is_some();
        let flags = if hidden { CREATE_NO_WINDOW } else { CREATE_NEW_CONSOLE };
        std::os::windows::process::CommandExt::creation_flags(&mut process, flags);
    }
    let started = process.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn();
    match started {
        Ok(_) if cfg!(windows) => true,
        Ok(mut child) => child.wait().is_ok_and(|s| s.success()),
        Err(_) => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ARGS: &[&str] = &["resume", "ab12"];

    #[test]
    fn names_with_special_characters_arrive_intact() {
        let c = command(Terminal::Wt, r"C:\it's\sherd.exe", r"D:\a;b c", "x; y \"ö\"", ARGS);
        assert!(c.contains(&r"D:\a\;b c".to_string()) && c.contains(&"x\\; y \"ö\"".to_string()));
        assert_eq!(c.last().unwrap(), r"& 'C:\it''s\sherd.exe' resume ab12");

        let c = command(Terminal::Tmux, "/opt/it's/sherd", "/a b", "t", ARGS);
        assert!(c.last().unwrap().starts_with(r"'/opt/it'\''s/sherd' resume ab12; exec"));

        let c = command(Terminal::Apple, "/bin/sherd", "/a\"b", "t", ARGS);
        assert!(c[2].contains(r#"do script "cd '/a\"b' && '/bin/sherd' resume ab12""#));
    }

    #[test]
    fn without_a_terminal_the_command_is_complete() {
        if cfg!(windows) {
            assert_eq!(
                command(Terminal::None, r"C:\sherd.exe", r"D:\a b", "t", ARGS),
                [r"cd 'D:\a b'; & 'C:\sherd.exe' resume ab12"]
            );
            return;
        }
        assert_eq!(
            command(Terminal::None, "/bin/sherd", "/a b", "t", ARGS),
            ["cd '/a b' && '/bin/sherd' resume ab12"]
        );
    }
}
