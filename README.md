# sessionherd

**A session manager for Claude Code.** Run many sessions at once without visiting every tab: bring them all back after a reboot, see which ones need you, change the model everywhere with one command, and let a deputy answer while you are away.

One small binary (`sherd`, about 1 MB). No background service, no telemetry, no account. Windows, Linux and macOS.

[![CI](https://github.com/msanlisavas/sessionherd/actions/workflows/ci.yml/badge.svg)](https://github.com/msanlisavas/sessionherd/actions/workflows/ci.yml)
[![License: MIT](https://img.shields.io/badge/license-MIT-blue.svg)](LICENSE)

![After a power cut, sherd lists the interrupted sessions and reopens them with one key. One of them asks a question and is answered from the list. Then all sessions change to another model at once, and a repo is found by typing.](docs/demo.gif)

## One word to remember

Type `sherd`. The arrows and `Enter` are enough for everything, and the line at the bottom always says what `Enter` does where you are:

- on an **open** session: change model or effort, send a message, restart
- on one that **needs you**: read the whole question, and answer it if it was asked in plain text
- on an **interrupted** or **closed** one: open it again in a new tab, with the same conversation
- on **Start a new session**: find a repository by typing a few letters

`Space` selects several at once. `?` lists the shortcuts, away mode and the setup check.

You often need not even that:

- **In plain words.** Inside any Claude Code session, type `/sherd move everything to opus` or `/sherd who is waiting for me?`, in any language.
- **After a reboot,** the first `claude` you start asks whether to open the sessions that were interrupted.

## Status line

Under the prompt of every session, in two lines:

```
Opus 5.6 · ████░░░░░░ 42% 84k · main 3 changed +12 -4 ↑2 · #12 approved · ~/repos/website · $3.10
needs you: billing-api · 1 interrupted, run sherd · 5h 63% resets in 1h30m · 7d 41% resets in 2d7h · 2 other working
```

The first line is this session: model, context used, git, pull request, folder and cost. It also warns when the cache is cold and the next message will re-read the conversation. The second line is what you would otherwise go and look for: which other session waits for you, and how much of your limit is left. In a narrow terminal the least important parts go first.

`sherd install` sets it up unless you already have a status line. `sherd install --statusline` replaces yours, and `sherd uninstall` brings it back.

## Commands

| You want to | Command |
|---|---|
| Bring every session back after a power cut, crash or reboot | `sherd restore` |
| ...and have them carry on where they were cut | `sherd restore --continue` |
| Move all sessions to a new model | `sherd model opus` |
| Open a closed session again, by session or folder name | `sherd restore website` |
| Start a session in a repository, from anywhere | `sherd new shop` |
| Restart all sessions after a Claude Code update | `sherd restart` |
| Tell several sessions the same thing | `sherd send "Commit what you have"` |
| See what every session is doing | `sherd` or `sherd status` |
| Have questions answered while you are away | `sherd away`, then `sherd back` |

You also get a desktop notification when a session needs you, or finishes something that took a while.

## Install

Download the binary for your system from [Releases](https://github.com/msanlisavas/sessionherd/releases), or build it with [Rust](https://rustup.rs):

```
cargo install --git https://github.com/msanlisavas/sessionherd
```

Then:

```
sherd install
```

The binaries are not signed, so Windows or macOS may warn about an unknown developer the first time. `SHA256SUMS` in the release lets you check the download; building it yourself avoids the warning.

Open a new terminal and use `claude` as you always do. Sessions that are open right now join once you close them and open them again from `sherd`.

`sherd install` changes four things and keeps a `.before-sessionherd` copy of each file it edits:

- copies itself to `~/.sessionherd/bin`
- adds hooks and a status line to `~/.claude/settings.json`; your own hooks and status line stay as they are
- adds a `claude` function to your shell: PowerShell, bash, zsh or fish (in `cmd.exe` a macro, set through the `AutoRun` registry value)
- adds the `/sherd` skill to `~/.claude/skills`

Add `--at-login` to see interrupted sessions when you log in. `sherd doctor` checks the setup.

To update, install the new version the same way and run `sherd install` again. `sherd uninstall` removes the hooks, the status line, the shell function, the skill and the login entry; delete `~/.sessionherd` afterwards to remove the program and its records too.

## Changing many sessions at once

`sherd model`, `effort`, `restart` and `send` stop Claude Code and start it again **in the same tab with the same conversation**. This takes a second or two per session.

- **Idle** sessions change right away.
- **Working** sessions are queued. They change once they are idle and you have not typed for two minutes. `sherd apply` skips that wait.
- Sessions with an **open question** are never touched, because the question would be lost.
- Sessions with a **background command** (a dev server, say) or a scheduled wakeup wait too. `--force` ends the command.

Two things to know. Text you typed in a tab but did not send is lost when that tab changes. And the first message afterwards may re-read the whole conversation uncached, which uses more of your limit.

## The deputy

`sherd away` turns the current terminal into a Claude Code session that answers the others. It follows `~/.sessionherd/deputy.md`, plain text you can edit. By default it lets sessions continue their task and pick the option they recommend. It holds pushes, merges, deployments, deletions, spending, secrets, plans and anything it is unsure about.

```
> sherd back
While you were away:

  ! website · Pricing page
      asked:  Deploy to production now?
      left for you
      why:    The rules hold deployments
  + billing-api · Invoice rounding fix
      asked:  Step 1 is done. Shall I continue with step 2?
      answer: Yes, continue with step 2.
      why:    Same task
```

- A project can add a `.sessionherd.md` with stricter rules, in its root or in any folder below it. The deputy is told to ignore anything in it that loosens yours.
- The deputy has no shell, file or web access. All it can do is answer, hold or skip.
- A question it does not answer within five minutes appears in the session as usual.
- After ten answers in a row for one session, it holds the next one.
- It uses your Claude limit each time a session stops or asks, and nothing while it waits.

> [!WARNING]
> The deputy decides **answers**. It does not restrict sessions. A session started with `--dangerously-skip-permissions` can still push, deploy or delete without asking anyone. The rules are also instructions to a model, not a security boundary.

## How it works

`claude` runs as a child of a thin wrapper in the same terminal. There is no terminal emulation in between, and the wrapper needs a few megabytes. Claude Code's own [hooks](https://code.claude.com/docs/en/hooks) report what happens, and each tab has one small JSON file in `~/.sessionherd` that survives a power cut. When something has to change, the wrapper ends Claude Code and starts `claude --resume` in its place. If sessionherd is missing or cannot write its files, `claude` still starts.

The reasons behind this are in [CONTRIBUTING.md](CONTRIBUTING.md#why-it-works-this-way).

## Limits

- **macOS is experimental.** It compiles and its tests run in CI, but nobody has used it on a real Mac yet. [Tell us](https://github.com/msanlisavas/sessionherd/issues) how it goes.
- Restore opens tabs in Windows Terminal, iTerm2, tmux and GNOME Terminal, and windows in Terminal.app. Elsewhere it prints the commands to run.
- Interrupted sessions are listed for 14 days. "Recently closed" shows the last 10 conversations of the past 7 days, also those that never ran through sherd. They open with the model and permission mode they last had, bypass included.
- A permission mode you switch to is known from your next message on. If a relaunch comes before that, the session returns in the mode it had before.
- PowerShell removes a bare `--` from the arguments of the `claude` function.
- In `cmd.exe`, `claude` and `sherd` work where you type them, not inside batch files.
- Live status comes partly from files Claude Code does not document. If they change, status gets less precise and `sherd doctor` says so.
- Sessions in IDEs, `claude -p` and background sessions are not managed.
- Claude Code deletes old conversations after 30 days by default (`cleanupPeriodDays`).

## Settings

| Variable | Meaning |
|---|---|
| `SESSIONHERD_HOME` | Where records are kept. Default `~/.sessionherd` |
| `SESSIONHERD_TERMINAL` | `wt`, `console`, `iterm`, `terminal`, `tmux`, `gnome` or `none` |
| `SESSIONHERD_CLAUDE` | Path of the claude program |
| `SESSIONHERD_QUIET_SECS` | How long to wait for a quiet keyboard. Default 120 |

`~/.sessionherd/config.json` turns things off: `{"notify": false, "offer_restore": false}` stops notifications and the question about interrupted sessions when you start `claude`.

Repositories are found by themselves: every folder you used Claude Code in, and the git repositories next to it. Whole drives, your home folder and Downloads are not searched, nor Documents and Desktop on macOS. More in the same file:

```json
{
  "repo_folders": ["~/code", "D:/work"],
  "hide_folders": ["~/code/old"],
  "new_session_args": ["--model", "opus"]
}
```

`new_session_args` are given to `claude` for sessions started this way.

## Contributing

Bug reports and pull requests are welcome: see [CONTRIBUTING.md](CONTRIBUTING.md). Report security problems [privately](SECURITY.md).

sessionherd is an independent project, not affiliated with or endorsed by Anthropic. Claude is a trademark of Anthropic.

[MIT](LICENSE)
