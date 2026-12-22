//! Reads a `claude` command line: may sessionherd manage it, and what must a relaunch repeat?

const SUBCOMMANDS: &[&str] = &[
    "accept-program",
    "agents",
    "attach",
    "auth",
    "auto-mode",
    "config",
    "doctor",
    "gateway",
    "import",
    "install",
    "kill",
    "logs",
    "mcp",
    "plugin",
    "plugins",
    "project",
    "purge",
    "remote-control",
    "respawn",
    "rm",
    "setup-token",
    "stop",
    "ultrareview",
    "update",
    "upgrade",
];
/// Runs that are not an interactive session in this terminal.
const PASS_THROUGH: &[&str] = &[
    "-p",
    "--print",
    "-h",
    "--help",
    "-v",
    "--version",
    "--bg",
    "--background",
    "--cloud",
    "--teleport",
    "--environment",
    "--desktop",
    "--tmux",
    "--no-session-persistence",
];
/// Flags that take one value.
const VALUE: &[&str] = &[
    "--agent",
    "--agents",
    "--append-system-prompt",
    "--append-system-prompt-file",
    "--autocompact",
    "--debug-file",
    "--effort",
    "--fallback-model",
    "--input-format",
    "--json-schema",
    "--max-budget-usd",
    "--max-turns",
    "--model",
    "-n",
    "--name",
    "--output-format",
    "--permission-mode",
    "--permission-prompt-tool",
    "--permission-prompts",
    "--plugin-dir",
    "--plugin-url",
    "--remote-control-session-name-prefix",
    "--session-id",
    "--setting-sources",
    "--settings",
    "--system-prompt",
    "--system-prompt-file",
    "--system-prompt-snapshot",
];
/// Flags that take every following word up to the next flag.
const VARIADIC: &[&str] = &[
    "--add-dir",
    "--allowedTools",
    "--allowed-tools",
    "--betas",
    "--disallowedTools",
    "--disallowed-tools",
    "--file",
    "--mcp-config",
    "--tools",
];
/// Flags whose value may be left out.
const OPTIONAL: &[&str] =
    &["-d", "--debug", "--from-pr", "-r", "--resume", "--remote-control", "-w", "--worktree"];
/// Flags that only make sense for the first start.
const FIRST_START_ONLY: &[&str] = &[
    "--session-id",
    "--fork-session",
    "--from-pr",
    "-r",
    "--resume",
    "-c",
    "--continue",
    "-w",
    "--worktree",
    "-n",
    "--name",
    "--file",
];
/// Flags without a value. Others that are unknown may have one.
const SWITCHES: &[&str] = &[
    "--allow-account-switch",
    "--allow-dangerously-skip-permissions",
    "--ax-screen-reader",
    "--bare",
    "--brief",
    "--chrome",
    "-c",
    "--continue",
    "--dangerously-skip-permissions",
    "--disable-slash-commands",
    "--exclude-dynamic-system-prompt-sections",
    "--fork-session",
    "--forward-subagent-text",
    "--ide",
    "--include-hook-events",
    "--include-partial-messages",
    "--no-chrome",
    "--replay-user-messages",
    "--restricted",
    "--safe-mode",
    "--strict-mcp-config",
    "--verbose",
];

#[derive(Debug, Default, PartialEq)]
pub enum Session {
    /// A new conversation; sessionherd chooses the id.
    #[default]
    New,
    Known(String),
    /// Chosen by Claude (`--continue`, the picker); a hook reports it.
    Unknown,
}

#[derive(Debug, Default)]
pub struct Parsed {
    pub managed: bool,
    pub session: Session,
    pub replay: Vec<String>,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub permission_mode: Option<String>,
    pub name: Option<String>,
    pub has_prompt: bool,
}

pub fn is_uuid(s: &str) -> bool {
    s.len() == 36
        && s.bytes().enumerate().all(|(i, b)| match i {
            8 | 13 | 18 | 23 => b == b'-',
            _ => b.is_ascii_hexdigit(),
        })
}

/// `-cp` is `-c -p`, and `-nfix` is `-n fix`.
fn split_short(arg: &str) -> Option<Vec<String>> {
    let letters = arg.strip_prefix('-').filter(|l| !l.starts_with('-') && l.chars().count() > 1)?;
    let mut parts = Vec::new();
    for (at, c) in letters.char_indices() {
        parts.push(format!("-{c}"));
        match c {
            'c' | 'p' | 'h' | 'v' => {}
            'n' | 'r' | 'd' | 'w' => {
                let value = &letters[at + 1..];
                parts.extend((!value.is_empty()).then(|| value.to_string()));
                break;
            }
            _ => return None,
        }
    }
    Some(parts)
}

pub fn parse(args: &[String]) -> Parsed {
    let mut p = Parsed { managed: true, ..Default::default() };
    if args.first().is_some_and(|a| SUBCOMMANDS.contains(&a.as_str())) {
        p.managed = false;
        return p;
    }
    let mut args = args.to_vec();
    let is_flag = |s: &String| s.starts_with('-') && s.len() > 1;
    let mut fork = false;
    let mut i = 0;
    while i < args.len() {
        if let Some(parts) = split_short(&args[i]) {
            args.splice(i..=i, parts);
        }
        let arg = &args[i];
        i += 1;
        if arg == "--" {
            p.has_prompt = i < args.len();
            break;
        }
        if !is_flag(arg) {
            p.has_prompt = true;
            continue;
        }
        let (flag, inline) = match arg.split_once('=') {
            Some((f, v)) if f.starts_with("--") => (f, Some(v.to_string())),
            _ => (arg.as_str(), None),
        };
        if PASS_THROUGH.contains(&flag) {
            p.managed = false;
            return p;
        }
        let start = i - 1;
        if inline.is_none() {
            let next_is_value = args.get(i).is_some_and(|a| !is_flag(a));
            if VALUE.contains(&flag) {
                i = (i + 1).min(args.len());
            } else if VARIADIC.contains(&flag) {
                while args.get(i).is_some_and(|a| !is_flag(a)) {
                    i += 1;
                }
            } else if OPTIONAL.contains(&flag) {
                i += next_is_value as usize;
            } else if !SWITCHES.contains(&flag) && next_is_value && i + 1 < args.len() {
                // Unknown flag from a newer Claude Code: keep what looks like its value.
                i += 1;
            }
        }
        let value = inline.or_else(|| args[start + 1..i].first().cloned());
        match flag {
            "--model" => p.model = value,
            "--effort" => p.effort = value,
            "--permission-mode" => p.permission_mode = value,
            "-n" | "--name" => p.name = value,
            "--fork-session" => fork = true,
            "-r" | "--resume" | "--session-id" => {
                p.session = match value {
                    Some(id) if is_uuid(&id) => Session::Known(id),
                    _ => Session::Unknown,
                }
            }
            "-c" | "--continue" | "--from-pr" => p.session = Session::Unknown,
            f if !FIRST_START_ONLY.contains(&f) => p.replay.extend_from_slice(&args[start..i]),
            _ => {}
        }
    }
    if fork {
        p.session = Session::Unknown;
    }
    p
}

#[cfg(test)]
mod tests {
    use super::*;

    const ID: &str = "c27e5fd9-a7e1-4f3a-98ae-3cf00b24f575";

    fn p(line: &[&str]) -> Parsed {
        parse(&line.iter().map(|s| s.to_string()).collect::<Vec<_>>())
    }

    #[test]
    fn everyday_command_lines() {
        let a = p(&["--dangerously-skip-permissions", "--resume", ID]);
        assert!(a.managed && !a.has_prompt);
        assert_eq!(a.session, Session::Known(ID.into()));
        assert_eq!(a.replay, ["--dangerously-skip-permissions"]);

        let b = p(&["--model", "opus", "--effort=high", "fix the bug"]);
        assert!(b.managed && b.has_prompt && b.replay.is_empty());
        assert_eq!((b.model.as_deref(), b.effort.as_deref()), (Some("opus"), Some("high")));
        assert_eq!(b.session, Session::New);
    }

    #[test]
    fn not_a_session_in_this_terminal() {
        for line in [&["-p", "hi"][..], &["mcp", "list"], &["--model", "opus", "--bg", "x"], &["--version"]] {
            assert!(!p(line).managed, "{line:?}");
        }
        assert!(!p(&["-cp", "go on"]).managed);
        assert_eq!(p(&["-cnfix it"]).name.as_deref(), Some("fix it"));
        assert!(p(&["--append-system-prompt", "-cp"]).managed);
        assert!(p(&["explain mcp"]).managed);
        assert!(p(&["--name", "mcp"]).managed);
    }

    #[test]
    fn values_are_not_taken_for_flags_or_prompts() {
        let a = p(&["--append-system-prompt", "-p is a flag", "--add-dir", "a b", "c", "--verbose", "go"]);
        assert!(a.managed && a.has_prompt);
        assert_eq!(
            a.replay,
            ["--append-system-prompt", "-p is a flag", "--add-dir", "a b", "c", "--verbose"]
        );
    }

    #[test]
    fn sessions_claude_chooses() {
        for line in
            [&["-c"][..], &["--resume"], &["--resume", "my name"], &["--resume", ID, "--fork-session"]]
        {
            assert_eq!(p(line).session, Session::Unknown, "{line:?}");
        }
    }

    #[test]
    fn first_start_only_flags_are_not_repeated() {
        let a = p(&["-w", "feature", "-n", "x", "--brand-new", "v", "--settings", "s.json"]);
        assert_eq!(a.name.as_deref(), Some("x"));
        assert_eq!(a.replay, ["--brand-new", "v", "--settings", "s.json"]);
    }
}
