# Contributing

Thanks for helping. For anything larger than a small fix, please open an issue first.

## Build and test

You need [Rust](https://rustup.rs) 1.85 or newer.

```
cargo test
cargo clippy --all-targets -- -D warnings
cargo fmt --check
```

The tests never start the real Claude Code. `tests/sessions.rs` runs the real `sherd` against `examples/fake-claude.rs`, in a temporary home folder.

To try a build without touching your own setup, point it at another folder: set `SESSIONHERD_HOME`, and set `CLAUDE_CONFIG_DIR` before `sherd install`.

## What matters here

1. **Never lose or repeat work.** An open question, a running command or a conversation must survive whatever sessionherd does.
2. **`claude` must always start**, even when sessionherd is broken.
3. **Stay small.** No daemon, and no new dependency without a good reason.
4. **Say what is happening.** If a command skips or delays something, it tells the user why.

## Why it works this way

These were found out by trying. Please do not undo them without checking again.

- **Sessions with an open question are never relaunched.** The question does not come back with `--resume`.
- **The last model, effort and permission mode are always passed on.** `--resume` alone returns to the defaults.
- **The whole process tree is stopped.** If only `claude` ends, its running command goes on and the relaunched session runs it a second time.
- **A message is a relaunch with the text as prompt.** Text returned from a `Stop` hook is shown as a hook problem and not acted on.
- **Busy sessions wait** until they are idle and nobody has typed for two minutes, because text typed but not sent is lost and cannot be seen from outside.
- **Closing the window is not finishing.** Only leaving from the prompt (`/exit`, Ctrl+C, Ctrl+D) ends a session for good.
- **Claude Code's files in `~/.claude/sessions` are only a hint.** They are undocumented. Hooks are the main source.
- **A session remembers the folder of its account.** A session passes `CLAUDE_CONFIG_DIR` on to what it starts, so the environment alone cannot tell which account another project uses.
- **A conversation is copied to another account, never moved.** The old copy is the way back if something goes wrong. The newer one counts.
- **Claude Code's question about another account is turned off only for conversations the user let sherd move.** With `--resume` it would stop there, in a tab that nobody watches.
- **The transcript has to end with the limit before sherd goes on.** Claude Code may have continued by itself, and the work must not be done twice.
- **`sherd key run` ends its command when it is ended itself, but not when the command finishes.** Claude Code ends only the program it started after a timeout; a server that was started on purpose has to stay.
- **The environment file of a session gets the name of a kept API key, never its value.** The file stays on the disk. PowerShell commands need plain values, so they go without.
- **The key window ignores typing until it has paused.** It comes to the front by itself, and a `y` meant for another window must not allow a key.
- **Only a key press counts in the key window.** Letting go of Enter is an event too, and once made sherd wait for more lines.
- **`ssh` gets an answer to password and passphrase questions only.** It asks about unknown servers and one-time codes in the same way.
- **The other computer runs sherd too, and not only a browser.** A browser would have to trust a certificate nobody vouches for, and whoever is in between could show a forged page that asks for the key.
- **In the tunnel, the first message of the caller proves nothing.** It can be a recording. Nothing is done before a message arrives that belongs to this very handshake.
- **A project's `.sessionherd.md` can only tighten the deputy's rules,** because a cloned repository could carry one.

## Where things are

| File | Responsibility |
|---|---|
| `src/paths.rs` | State folder (`SESSIONHERD_HOME`), Claude folder, atomic JSON files |
| `src/record.rs` | Tab record, locked updates, derived state (working, waiting, idle, background, cut, finished) |
| `src/flags.rs` | Claude arguments: managed or pass-through, relaunch arguments |
| `src/sys.rs` | Process identity, tree kill, terminal modes, user idle time |
| `src/wrapper.rs` | `run` and `resume`: child process, command files, relaunch, notifications |
| `src/hook.rs` | Hook events to record updates; holds questions in away mode |
| `src/bulk.rs` | `model`, `effort`, `mode`, `restart`, `send`, `apply` |
| `src/terminal.rs` | Opening tabs per terminal program |
| `src/ui.rs` | Interactive screen: rows, keys and actions |
| `src/view.rs` | What the screen looks like |
| `src/pages.rs` | The pages for usage, accounts, keys and history: what is on them and what Enter does |
| `src/jobs.rs` | What can be changed from the screen and from the browser page |
| `src/web.rs`, `src/web/` | `sherd ui`: a small server and its page, see below |
| `src/remote.rs` | `sherd share` and `sherd connect`: an encrypted tunnel to the page for another computer in the network |
| `src/asks.rs` | Permission prompts and questions that wait for an answer from the page |
| `src/names.rs` | Renames sessions |
| `src/update.rs` | Finds and installs new versions. Nothing else uses the network |
| `src/chat.rs` | Reads conversations for the page |
| `src/deputy.rs`, `src/mcp.rs` | Away mode, report, MCP tools for the deputy |
| `src/install.rs` | Settings hooks, shell functions, login start, uninstall, doctor |
| `src/claude.rs` | Finding claude, its live status files, reading conversations |
| `src/closed.rs` | Closed conversations, read from Claude Code's own files |
| `src/repos.rs` | Finding repositories and starting sessions in them |
| `src/cmd.rs` | Macros for cmd.exe |
| `src/keys.rs` | `sherd key`: asking the person, running commands with keys, answering ssh |
| `src/sshkey.rs` | SSH keys: what is one, and the file that `ssh` gets for a moment |
| `src/vault.rs` | Saved keys, encrypted by the operating system |
| `src/redact.rs` | Taking keys out of output |
| `src/accounts.rs` | Which account, meaning which Claude folder, a project uses |
| `src/limits.rs` | What happens when an account has used up its limit |
| `src/tasks.rs` | Task lists |
| `src/groups.rs` | Groups of sessions, saved messages |
| `src/find.rs` | Search in all conversations |
| `src/diff.rs` | What a session has changed, from git |
| `src/usage.rs` | Which sessions used the limit |
| `src/keep.rs` | How long conversations are kept |
| `src/edits.rs` | Two sessions that change the same file |
| `src/statusline.rs` | The two lines under the prompt, and the limits, model and effort that Claude Code reports there |
| `src/notify.rs` | Desktop notifications |

## The page

`src/web/app.js` runs as it is, with Preact and htm from `preact.js`. Nothing is loaded from the internet. The styles are Tailwind classes. After using a new one, build `app.css` again and commit it:

```sh
npm install --no-save tailwindcss@4 @tailwindcss/cli@4
npx @tailwindcss/cli -i src/web/style.css -o src/web/app.css --minify
```

`cargo build` needs neither Node nor Tailwind.

## Pull requests

- Add a test that fails without your change.
- Say which systems you tried it on, and with which Claude Code version.
- Add a line to `CHANGELOG.md` under "Unreleased".
