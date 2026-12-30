//! sherd: restore, watch, change and answer many Claude Code sessions.
mod accounts;
mod asks;
mod bulk;
mod chat;
mod claude;
mod closed;
mod cmd;
mod deputy;
mod diff;
mod edits;
mod files;
mod find;
mod flags;
mod groups;
mod hook;
mod install;
mod jobs;
mod keep;
mod keys;
mod limits;
mod mcp;
mod names;
mod notes;
mod notify;
mod pages;
mod paths;
mod providers;
mod record;
mod redact;
mod remote;
mod repos;
mod sshkey;
mod statusline;
mod sys;
mod tasks;
mod terminal;
mod typed;
mod ui;
mod update;
mod usage;
mod vault;
mod view;
mod web;
mod wrapper;

use wrapper::Command;

const HELP: &str = "sherd: a session manager for Claude Code

Usage: sherd [command]

  (nothing)                    Screen with all sessions, and keys for most of what is below
  ui                           The same as a page in your browser
      --no-open                  only show the address, and stay in this terminal
  status [--json]              The same as text
  restore [names]              Open cut sessions again, each in its own tab; with a name, closed ones too
      --all                      also those that were done
      --continue                 tell them to continue where they were cut

  new <repo>                   Start a session in a repository, found by part of its name, or in a folder
      --last                     go on with its last conversation instead
      --with deepseek            let DeepSeek answer instead of Claude, paid with your own key

  model <model> [names]        Change the model
  effort <level> [names]       Change the effort level
  mode <mode> [names]          Change the permission mode: manual, acceptEdits, plan, auto
  restart [names]              Relaunch, for example after a Claude Code update
  send <text> [names]          Send the same message
      --force                    also end background commands and loops
      --yes                      do not ask
  rename <session> <new name>  Like /rename in Claude Code, without going there
  task <session> [text]        Put something on the list of a session. It starts when the rest is done
      --clear                    empty the list
  group <group> <names>        Put sessions in a group. @group then stands for all of them (--none: no group)
  apply [names]                Do what is queued now, without waiting for a quiet keyboard

  away [rules.md] [--model m]  This terminal answers for you while you are away
  back                         End away mode and show what was answered

  find <words>                 Find words in all conversations, also old ones
  usage [--week]               Which sessions used your limit, and why
  keep [days]                  How long Claude Code keeps conversations, and which go soon
  account                      Use another Claude account in some projects
      limit <what>               at a usage limit: leave, continue (after the reset), or switch <account> <account>
      move <account> [names]     go on with another account
  key                          Keys that commands use and Claude does not see: sherd key help

  share                        Let another computer in your network open this page, with a key
      off                        end that
      new-key                    make the old key useless
  connect <address>            Open the page of a computer that is shared. Asks for its key
      --remember                 save the key here (--forget: ask again)

  install [--at-login]         Set up hooks, the claude shell function, /sherd and the status line
      --statusline               also replace a status line of your own (uninstall brings it back)
  update [--check]             Install the newest version
  uninstall                    Remove them
  doctor                       Check the setup

Names are session names, folder names or @groups. Without names a command means all sessions.";

/// Splits arguments into known flags and the rest. Unknown flags are an error, not a name.
struct Args {
    rest: Vec<String>,
    given: Vec<String>,
}

impl Args {
    fn parse(args: &[String], known: &[&str]) -> Result<Args, String> {
        let mut out = Args { rest: Vec::new(), given: Vec::new() };
        let mut only_text = false;
        for a in args {
            if only_text || !a.starts_with("--") {
                out.rest.push(a.clone());
            } else if a == "--" {
                only_text = true;
            } else if known.contains(&a.as_str()) {
                out.given.push(a.clone());
            } else {
                return Err(format!("unknown option {a}"));
            }
        }
        Ok(out)
    }

    fn has(&self, flag: &str) -> bool {
        self.given.iter().any(|g| g == flag)
    }

    /// Takes the first word, which the command cannot do without.
    fn first(&mut self, what: &str) -> Result<String, String> {
        if self.rest.first().is_none_or(|v| v.trim().is_empty()) {
            return Err(format!("{what} is missing"));
        }
        Ok(self.rest.remove(0))
    }
}

fn dispatch(command: &str, args: &[String]) -> Result<i32, String> {
    let bulk = |build: fn(String) -> Command, what: &str| -> Result<i32, String> {
        let mut a = Args::parse(args, &["--force", "--yes"])?;
        let mut c = build(if what.is_empty() { String::new() } else { a.first(what)? });
        c.force = a.has("--force");
        Ok(bulk::send(&a.rest, c, a.has("--yes")))
    };
    match command {
        "status" | "ls" => Ok(bulk::status(Args::parse(args, &["--json"])?.has("--json"))),
        "restore" => {
            let a = Args::parse(args, &["--all", "--continue"])?;
            Ok(bulk::restore(&a.rest, a.has("--all"), a.has("--continue")))
        }
        "new" => {
            let mut args = args.to_vec();
            let with = match args.iter().position(|a| a == "--with") {
                Some(i) if i + 1 < args.len() => args.drain(i..i + 2).next_back(),
                Some(_) => return Err("the provider is missing, for example: --with deepseek".into()),
                None => None,
            };
            let mut a = Args::parse(&args, &["--last"])?;
            if with.is_some() && a.has("--last") {
                return Err(
                    "a conversation stays with whoever answered it, so --with is for a new one".into()
                );
            }
            let repo = a.first("the repository")?;
            match a.rest.first() {
                Some(more) => Err(format!("one repository at a time, not also {more}")),
                None => Ok(repos::open(&repo, a.has("--last"), with.as_deref())),
            }
        }
        "model" => bulk(|v| Command { model: Some(v), ..Default::default() }, "the model"),
        "effort" => bulk(|v| Command { effort: Some(v), ..Default::default() }, "the effort level"),
        "send" => bulk(|v| Command { message: Some(v), ..Default::default() }, "the message"),
        "task" | "tasks" => {
            let mut a = Args::parse(args, &["--clear"])?;
            let which = a.first("the session")?;
            tasks::run(&which, &a.rest.join(" "), a.has("--clear"))
        }
        "find" => {
            let words = args.join(" ");
            match words.trim().chars().count() {
                0..=1 => Err("the words to look for are missing".into()),
                _ => Ok(find::run(&words)),
            }
        }
        "group" => {
            let mut a = Args::parse(args, &["--none"])?;
            let name = if a.has("--none") { String::new() } else { a.first("the name of the group")? };
            if a.rest.is_empty() {
                return Err("name the sessions, for example: sherd group client-a shop api".into());
            }
            println!("{}", groups::put(&bulk::sessions(&a.rest)?, &name)?);
            Ok(0)
        }
        "rename" => match args {
            [which, name @ ..] if !name.is_empty() => {
                let tab = bulk::find_one(which)?;
                println!("{}", names::rename(&tab, &name.join(" "))?);
                Ok(0)
            }
            _ => Err("usage: sherd rename <session> <new name>".into()),
        },
        "mode" => {
            // A session must not give itself or others more freedom than the person did.
            if std::env::var_os("CLAUDECODE").is_some() {
                return Err("only a person can change permission modes, in a terminal of their own".into());
            }
            if let Some(m) =
                args.iter().find(|a| !a.starts_with("--")).filter(|m| !jobs::MODES.contains(&m.as_str()))
            {
                return Err(format!(
                    "there is no permission mode {m}. Choose from: {}",
                    jobs::MODES.join(", ")
                ));
            }
            bulk(|v| Command { mode: Some(v), ..Default::default() }, "the permission mode")
        }
        "restart" | "refresh" => bulk(|_| Command::default(), ""),
        "apply" => Ok(bulk::apply(&Args::parse(args, &[])?.rest)),
        "away" => {
            let mut args = args.to_vec();
            let mut model = None;
            if let Some(i) = args.iter().position(|a| a == "--model") {
                args.remove(i);
                if i >= args.len() {
                    return Err("the model is missing".into());
                }
                model = Some(args.remove(i));
            }
            let a = Args::parse(&args, &[])?;
            Ok(deputy::away(a.rest.first().map(String::as_str), model.as_deref()))
        }
        "back" => Ok(deputy::back()),
        "ui" => {
            let a = Args::parse(args, &["--no-open", "--background", "--address"])?;
            Ok(match (a.has("--no-open"), a.has("--background")) {
                (true, _) => web::run(web::Start::Here),
                (_, true) => web::run(web::Start::Background { address: a.has("--address") }),
                _ => web::open(),
            })
        }
        "share" => remote::share(args),
        "connect" => remote::connect(args),
        "update" => Ok(update::run(Args::parse(args, &["--check"])?.has("--check"))),
        "usage" => Ok(usage::run(if Args::parse(args, &["--week"])?.has("--week") { 7 * 24 } else { 5 })),
        "keep" => {
            let a = Args::parse(args, &["--yes"])?;
            match a.rest.first().map(|d| d.parse()) {
                None => Ok(keep::show()),
                Some(Ok(days @ 1..=36_500)) => Ok(keep::set(days, a.has("--yes"))),
                Some(_) => Err("give a number of days from 1 to 36500".into()),
            }
        }
        "account" | "accounts" => accounts::main(args),
        "key" | "keys" => keys::main(args),
        "install" => {
            let a = Args::parse(args, &["--at-login", "--statusline"])?;
            Ok(install::install(a.has("--at-login"), a.has("--statusline")))
        }
        "uninstall" => Ok(install::uninstall()),
        "doctor" => Ok(install::doctor()),
        "resume" => {
            let mut a = Args::parse(args, &["--continue"])?;
            let tab = a.first("the session")?;
            Ok(wrapper::resume(&tab, a.has("--continue")))
        }
        // The list at login is only worth a window when something was cut.
        "at-login" if record::cut().iter().any(|r| r.unfinished()) => Ok(ui::run()),
        "at-login" => Ok(0),
        "help" | "--help" | "-h" => {
            println!("{HELP}");
            Ok(0)
        }
        "version" | "--version" | "-V" => {
            println!("sherd {}", env!("CARGO_PKG_VERSION"));
            Ok(0)
        }
        _ => Err(format!("unknown command {command}")),
    }
}

fn main() {
    // `sherd status | head` closes the pipe early: nobody is reading any more, which is no crash.
    let report = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        if info.payload().downcast_ref::<String>().is_some_and(|m| m.starts_with("failed printing to stdout"))
        {
            std::process::exit(0);
        }
        report(info);
    }));
    let args: Vec<String> = std::env::args_os().skip(1).map(|a| a.to_string_lossy().into_owned()).collect();
    let code = match args.split_first() {
        Some((question, []))
            if [keys::ASKPASS_VAR, keys::KEY_ONLY_VAR].iter().any(|v| std::env::var_os(v).is_some())
                && question.contains(' ') =>
        {
            keys::askpass(question)
        }
        None => ui::run(),
        Some((c, _)) if c == "hook" => {
            hook::run();
            0
        }
        Some((c, [tab])) if c == "type" => typed::run(tab),
        Some((c, rest)) if c == "run" => wrapper::run(rest),
        Some((c, _)) if c == "statusline" => {
            statusline::run();
            0
        }
        Some((c, _)) if c == "mcp" => {
            mcp::serve();
            0
        }
        Some((c, rest)) => dispatch(c, rest).unwrap_or_else(|error| {
            eprintln!("sherd: {error}. See sherd help");
            2
        }),
    };
    std::process::exit(code);
}
