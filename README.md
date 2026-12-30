# sessionherd

**A session manager for Claude Code.** Run many sessions at once without visiting every tab: bring them all back after a reboot, see which ones need you, change the model everywhere at once, and let a deputy answer while you are away.

Use it in the terminal or as a page in your browser. One small program, `sherd`: a download of less than 1 MB, no background service unless you share it, no telemetry, no account. Windows, Linux and macOS.

[![CI](https://github.com/msanlisavas/sessionherd/actions/workflows/ci.yml/badge.svg)](https://github.com/msanlisavas/sessionherd/actions/workflows/ci.yml)
[![Release](https://img.shields.io/github/v/release/msanlisavas/sessionherd)](https://github.com/msanlisavas/sessionherd/releases/latest)
[![License: MIT](https://img.shields.io/badge/license-MIT-blue.svg)](LICENSE)

![After a power cut, sherd lists the interrupted sessions and reopens them with one key. One of them asks a question and is answered from the list. Then all sessions change to another model at once, and a repo is found by typing.](docs/demo.gif)

## With buttons, if you prefer

`sherd ui` opens a page in your browser with all your sessions on it.

- **See everything at once**: who needs you, who is working and on what, what was interrupted
- **Chat with any session**: read the whole conversation, send messages, also while Claude works, interrupt it, or write to a closed one to reopen it
- **Give it files**: drop them on a session, paste a screenshot, or use the paper clip. sherd looks for the file on your computer and tells Claude where it is, so nothing is stored twice. Only what it does not find, or what is no file yet, such as a screenshot, is kept as a copy in `~/.sessionherd/files` for 7 days
- **Answer without looking for the tab**: allow or deny a command, choose an answer, approve a plan. The same prompt stays open in the terminal, and the first answer counts
- **See and change the permission mode, model and effort** of one session or many, auto mode included
- **See what changed**: the files a session has changed, line by line, without opening an editor
- **Queue up what comes next.** Beside each conversation is a queue. Claude starts the next one when the last is done, and stops at a question
- **Speak instead of typing**, in your language, with the microphone beside the message box. Your browser turns it into text: Chrome has that done by Google, Edge by Microsoft. Not in Firefox
- **Keep notes for each project**: ideas, bugs, things for later. Every session of the project shows them, and one click gives a note to Claude, now or in the queue
- **Search all conversations**, also old ones: "in which session did we fix that payment error?"
- **Save messages** you send often, and put sessions in **groups**, for example by client, to message or change them together
- **Rename a session** with the pencil next to its name
- **Do something else meanwhile**: the browser tab names the sessions that need you or are done, and blinks
- **`Ctrl+K`** goes to any session and does most of this from the keyboard

<a href="https://github.com/msanlisavas/sessionherd/blob/main/docs/demo.mp4">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/ui-dark.png">
    <img src="docs/ui.png" alt="Cards for five sessions. One asks whether it may run a command and has buttons to allow or deny it, one asks a question with two answers to choose from, the others can be replied to. Below each are its permission mode, model and effort.">
  </picture>
</a>

**[Watch the demo](docs/demo.mp4)** (one minute, no sound, with sample sessions): the power goes out, one click brings five sessions back, and they are answered, given more to do and changed to another model from the page.

| Chat with a session | Queue up what comes next | Change many at once |
|---|---|---|
| [![A conversation: Claude has changed three prices, shows them in a table and asks whether to deploy](docs/ui-chat.png)](docs/ui-chat.png) | [![A session at work with three tasks in its queue, and a message that Claude gets after the step it is on](docs/ui-queue.png)](docs/ui-queue.png) | [![Five selected sessions, with a bar to message them or change their mode, model and effort](docs/ui-many.png)](docs/ui-many.png) |

There is no app to install. The page is part of the same small program, needs no internet connection, and goes on when you close the terminal it was started from. It ends when you close the page. Your sessions stay in their terminal tabs.

## One word to remember

Type `sherd`. The arrows and `Enter` are enough for everything, and the line at the bottom always says what `Enter` does where you are:

- on an **open** session: change model or effort, send a message, restart
- on one that **needs you**: read the whole question, and answer it if it was asked in plain text
- on an **interrupted** or **closed** one: open it again in a new tab, with the same conversation
- on **Start a new session**: find a repository by typing a few letters

`Space` selects several at once. The left and right arrows go to the other pages:

- **Usage**: which sessions used your limit
- **Accounts**: which Claude account each project uses, and what pays for it
- **Keys**: what you saved, and which projects may use it
- **History**: how long conversations are kept
- **Help**: the shortcuts, away mode, the browser page and the setup check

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
| Do all of this with buttons, in the browser | `sherd ui` |
| Let all sessions go on by themselves | `sherd mode auto` |
| Have a session do several things, one after the other | `sherd task shop "Update the changelog"` |
| Find a conversation by what was said in it | `sherd find payment error` |
| Put sessions in a group, and use it like a name | `sherd group client-a shop api`, then `sherd model opus @client-a` |
| Go on by themselves after a usage limit | `sherd account limit continue`, see [At a usage limit](#at-a-usage-limit) |
| Rename a session | `sherd rename shop "Checkout redesign"` |
| Have questions answered while you are away | `sherd away`, then `sherd back` |
| See which sessions used your limit, and why | `sherd usage`, or `--week` |
| Use another Claude account in some projects | `sherd account`, see [Accounts](#two-accounts) |
| Keep conversations longer than 30 days | `sherd keep 365` |
| Install the newest version | `sherd update` |
| Let commands use a key that Claude does not see | `sherd key`, see [Keys](#keys) |

Most of this is also in `sherd` itself, without typing commands.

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
- adds two skills to `~/.claude/skills`: `/sherd`, and `sherd-keys`, which tells Claude how to use [keys](#keys)

Add `--at-login` to see interrupted sessions when you log in. `sherd doctor` checks the setup.

To update, type `sherd update`, or press **Update** in `sherd ui` when it says that there is a new version. Your sessions keep running. An installation from source is updated the same way it was installed. `sherd uninstall` removes the hooks, the status line, the shell function, the skills and the login entry; delete `~/.sessionherd` afterwards to remove the program and its records too.

## Changing many sessions at once

`sherd model`, `effort`, `mode`, `restart` and `send` stop Claude Code and start it again **in the same tab with the same conversation**. This takes a second or two per session.

- **Idle** sessions change right away.
- **Working** sessions are queued. They change once they are idle and you have not typed for two minutes. `sherd apply` skips that wait.
- Sessions with an **open question** are never touched, because the question would be lost.
- Changes such as another model also wait for a **background command** (a dev server, say) or a **`/loop`**, because they need a restart. `--force` ends the command or the loop. Messages do not wait on Windows, where sherd types them into the prompt if that is empty. On Linux and macOS a message waits for the command. Prompts that Claude has scheduled for a time are kept.

Two things to know. Text you typed in a tab but did not send is lost when that tab changes. And the first message afterwards may re-read the whole conversation uncached, which uses more of your limit.

## Where the limit went

```
> sherd usage
What used your limit in the last 5 hours:

 60%  website · Pricing page
      open now, opus-5-6, long conversation: 241k tokens at each step
 23%  billing-api · Invoice rounding fix
      open now, opus-5-6, read from the start again after breaks
 12%  shop · Search
      sonnet-5-6, 86% by its subagents
```

`/usage` in Claude Code shows how much of the limit is left and splits it by skill and plugin; this splits it by session. It is an estimate from the conversations on your computer and list prices.

## At a usage limit

A session that reaches your limit says so in the list, with the time of the reset. What happens next is your choice, under **Accounts** on the page or in a terminal:

| Command | Effect |
|---|---|
| `sherd account limit leave` | The default: Claude Code decides. It can wait in the open session and go on after the reset |
| `sherd account limit continue` | sherd makes sure that the work goes on after the reset, also if the computer slept or the session was restored in the meantime |
| `sherd account limit switch default work` | The session goes on with the other account at once. With more than two, the one with the most left. If none has anything left, it goes on after its reset |

To switch, sherd copies the conversation to the folder of the other account and opens it there in the same tab. Claude Code has a warning for this moment, which sherd turns off for conversations you let it move. So know what it says: **the other account can then read the whole conversation, and so can its administrators if it belongs to an organization.** An organization can also forbid it, and that still applies.

Only accounts that you name take part, and each needs its own sign-in with a subscription. sherd never sees or stores a login. `sherd account move work shop` moves one session by hand, also back.

> [!NOTE]
> Anthropic's terms neither allow nor forbid switching between your own accounts at a limit in clear words. That is why this is off until you turn it on.

## Two accounts

For a work and a personal Claude account on one computer. Add the second one, then say which folder it is for:

```
sherd account add work
sherd account use work ~/code/firm
```

From then on `claude` uses the work account in `~/code/firm` and everything below it, and your usual account elsewhere. Sessions come back with the account they were started with. The list, `sherd usage` and the status line say which account a session belongs to when it is not the usual one.

Claude Code keeps each account in a folder of its own, here `~/.claude-work`. Settings, skills and conversations are not shared between accounts, unless you [move one](#at-a-usage-limit). It works for `claude` in a terminal, not in IDEs or the desktop app. If you set `CLAUDE_CONFIG_DIR` yourself, that wins.

### Subscription or API key

If `ANTHROPIC_API_KEY` is set on your computer, Claude Code may use that key instead of your subscription, and `claude -p` always does. Choose per account:

```
sherd account pays default subscription
sherd account add api --api-key
```

To give an account an API key of its own, name one of your [saved keys](#keys). You are asked for it if it is not saved yet:

```
sherd account pays api api-key CLIENT_KEY
```

Claude Code gets that key, but the Bash commands it runs do not. PowerShell commands can see it.

An account you add pays with its subscription unless you say `--api-key`. With a subscription, Claude Code itself does not get the key, but the Bash commands it runs still do, so your scripts keep working. PowerShell commands do not get it, nor variables that other hooks set through `CLAUDE_ENV_FILE`; use [`sherd key run`](#keys) for them. This works where `claude` goes through sherd: in your terminals, not in scheduled tasks.

### Away mode

The [deputy](#the-deputy) reads and answers only sessions of the account it runs in: the one of the folder where you type `sherd away`.

## A session with DeepSeek

Claude Code stays the program, but DeepSeek answers. Choose it on the page under **New session**, or in a terminal:

```
sherd new shop --with deepseek
```

The first time sherd asks for your [DeepSeek API key](https://platform.deepseek.com/api_keys) and keeps it encrypted like your other [keys](#keys). DeepSeek is paid by use, from the balance you have there. All other sessions go on with Claude.

- **Your code and the conversation of that session go to DeepSeek.** Nothing changes to it by itself: only sessions that you start with it use it.
- The session stays with DeepSeek when it is restarted, restored or reopened. Without the key it does not start, rather than go on with Claude.
- It begins with `deepseek-flash`. `deepseek-v4-pro` is in the menu for the model. Changing all sessions to a model of Claude leaves it out, and the other way round.
- Your login for Claude is not sent to DeepSeek. Bash commands that the session runs, such as `claude -p`, use Claude as usual and do not get the key. PowerShell commands and MCP servers can see it.
- It has no usage limit, cannot move to a Claude account, and `sherd usage` lists it apart.
- `claude --continue` does not know who answered. Use `sherd new <repo> --last`, the page, or `claude --resume <id>`.

Anthropic does not support other models in Claude Code, DeepSeek [does](https://api-docs.deepseek.com/quick_start/agent_integrations/claude_code/). An update of Claude Code could break it.

## Two sessions, one file

When a session changes a file that another open session changed within the last hour, sherd tells you once, and tells Claude to check that nothing was undone. It sees edits made with Claude's edit tools, not those made by shell commands. Sessions in separate [worktrees](https://code.claude.com/docs/en/worktrees) do not get in each other's way in the first place.

## Keys

Claude can use your API keys, `.env` values, SSH keys and passphrases without having them in the chat. There is nothing to learn: say what you want done. When a key is missing, Claude asks for it by name and a small window opens:

```
  A key is needed

      STRIPE_KEY

  Project   ~/repos/shop
  Command   curl -s https://api.stripe.com/v1/balance -H "Authorization: Bearer $STRIPE_KEY"

  Paste it here and press Enter. It is encrypted on this computer and stays out of the chat.
  Esc refuses.
```

Your operating system encrypts it: DPAPI on Windows, the Keychain on macOS, the Secret Service (GNOME Keyring, KWallet) on Linux. The command gets the key as an environment variable. If the command prints it, Claude sees `[key STRIPE_KEY]` instead. Another project that wants the same key has to ask you first, unless you allowed it on the page Keys of `sherd ui`, where you choose the projects of each key, or all of them.

| You want to | Command |
|---|---|
| See your keys and which projects may use them | `sherd key` |
| Move a `.env` file into sherd | `sherd key import .env` |
| Save an SSH key | Drop the file on the page Keys of `sherd ui`, or `sherd key import ~/.ssh/id_ed25519` |
| Run something with a key yourself | `sherd key run STRIPE_KEY -- npm test` |
| Use a server whose SSH key, password or passphrase you saved | `sherd key run --ssh my-server -- ssh deploy@example.com` |
| Replace or delete a key | `sherd key add STRIPE_KEY`, `sherd key remove STRIPE_KEY` |
| See when a key was used, and by which command | `sherd key log` |

> [!WARNING]
> This keeps keys out of chats, logs and commits. **It does not stop a session that sets out to steal one.** The command that gets a key can send it anywhere, only the usual spellings of a key are hidden in output, and programs that run as you can reach what you saved. Allow a key only in projects you trust, and prefer keys with few rights.

An SSH key is encrypted like the others. Because `ssh` only reads keys from files, it is written to `~/.sessionherd/key-files` while a command uses it and deleted afterwards. If sherd itself is ended by force, the file is deleted the next time you use `sherd key` or open `sherd ui`. The file you dropped stays where it was: delete it yourself if you no longer want it there.

Linux needs `secret-tool` (package `libsecret-tools` or `libsecret`) and an unlocked keyring, so servers without a desktop are not supported yet. Without a window, over SSH for example, sherd says which command to run yourself.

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

- Continuing after a usage limit, switching accounts and queues need the terminal tab of the session to stay open.
- A queue goes on a moment after Claude is done if you are using the page, and otherwise once nobody has typed for 20 seconds. Text that you typed in that tab but did not send is lost then.
- A message to a working session reaches Claude after the step it is on, through a hook. Slash commands and very long messages wait until it is done.
- "Changes" shows what is different in the git repository. It cannot tell your own changes, or those of another session there, from those of Claude.
- **macOS is experimental.** It compiles and its tests run in CI, but nobody has used it on a real Mac yet. [Tell us](https://github.com/msanlisavas/sessionherd/issues) how it goes.
- Restore opens tabs in Windows Terminal, iTerm2, tmux and GNOME Terminal, and windows in Terminal.app. Elsewhere it prints the commands to run.
- Interrupted sessions are listed for 14 days. "Recently closed" shows the last 10 conversations of the past 7 days, also those that never ran through sherd. They open with the model and permission mode they last had, bypass included.
- A permission mode you switch to is known from your next message on. If a relaunch comes before that, the session returns in the mode it had before.
- PowerShell removes a bare `--` from the arguments of the `claude` function.
- In `cmd.exe`, `claude` and `sherd` work where you type them, not inside batch files.
- Live status comes partly from files Claude Code does not document. If they change, status gets less precise and `sherd doctor` says so.
- Sessions in IDEs, `claude -p` and background sessions are not managed.
- Claude Code deletes conversations 30 days after they were last used, unless you change that. `sherd` warns you three days before, and `sherd keep 365` sets `cleanupPeriodDays` in your Claude Code settings.
- `sherd ui` works on the computer where the sessions run. For another computer in your network there is [sherd share](#from-another-computer).

## From another computer

The page can also be opened on another computer in the same network. Install sherd on both, in the same version.

On the computer with the sessions:

```
sherd share
```

It shows an address and a key. On the other one:

```
sherd connect 192.168.1.10
```

It asks for the key and opens the page. You can close the terminal then; the connection ends with the page. Commands, files and terminals are those of the first computer.

- **Without the key nothing opens.** sherd makes it from 160 random bits. It is never sent: both sides prove that they have it, and everything between them is encrypted (Noise protocol, NNpsk0)
- **Only from the same network.** Computers outside your own private network are refused before they can try a key. On Windows, sherd asks once for a firewall rule that allows the local network only
- `sherd share new-key` makes the old key useless and closes every connection. `sherd share off` ends sharing, and so does a restart of the computer
- `sherd share` also shows the last connections and refused keys
- `sherd connect --remember` saves the key on the other computer, encrypted by its system. Without it, it asks each time

> [!WARNING]
> Whoever has the key can do everything on this computer that Claude Code and you can. Give it to nobody, and do not forward the port in your router. To remove the firewall rule, run as administrator: `netsh advfirewall firewall delete rule name="sherd share"`

## Settings

| Variable | Meaning |
|---|---|
| `SESSIONHERD_HOME` | Where records are kept. Default `~/.sessionherd` |
| `SESSIONHERD_TERMINAL` | `wt`, `console`, `iterm`, `terminal`, `tmux`, `gnome` or `none` |
| `SESSIONHERD_CLAUDE` | Path of the claude program |
| `SESSIONHERD_SHARE_PORT` | Port of `sherd share`. Default 47437 |
| `SESSIONHERD_QUIET_SECS` | How long to wait for a quiet keyboard. Default 120 |

`~/.sessionherd/config.json` turns things off: `{"notify": false, "offer_restore": false}` stops notifications and the question about interrupted sessions when you start `claude`. `"warn_same_files": false` stops the warning about files that two sessions change. `"check_updates": false` stops the daily look for a new version.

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
