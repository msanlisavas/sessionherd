# Changelog

This project follows [Semantic Versioning](https://semver.org).

## 0.7.0 - 2026-12-30

- A session can be answered by DeepSeek instead of Claude, side by side with your other sessions. Choose it on the page when you start one, or use `sherd new <repo> --with deepseek`. It needs an API key of DeepSeek, which sherd keeps encrypted. The session stays with DeepSeek when it is restarted, restored or reopened, and never changes to Claude or back by itself

## 0.6.3 - 2026-12-29

- The page no longer needs more and more memory when it stays open for days. It keeps the last 20 messages of the conversation you look at, with the steps between them. **Show earlier messages** reads the rest again, and nothing is taken away while you read further up
- A new message could stay away from the page until the next one came, when two arrived at almost the same time

## 0.6.2 - 2026-12-25

- Choose on the page Keys who may use a key: every project, or the ones you tick. When you save it or later, and for all keys of a `.env` file at once. Chosen projects no longer ask

## 0.6.1 - 2026-12-25

- `sherd connect` gives the terminal back. It can be closed, and the connection goes on until the page is closed
- After an update, `sherd share` renews a page that is still shared by the old version. It used to go on with the old one

## 0.6.0 - 2026-12-25

- The page of one computer can be opened on another one in the same network: `sherd share` here, `sherd connect <address>` there. It asks for a key, everything is encrypted, and other networks are refused
- Building sherd needs Rust 1.87 or newer
- SSH keys can be saved like other keys: drop the file on the page Keys, or use `sherd key import ~/.ssh/id_ed25519`. `sherd key run --ssh NAME -- ssh ...` logs in with it. The file for `ssh` exists only while the command runs
- `.env` files and files with a single key can be dropped there too, also several at once

## 0.5.2 - 2026-12-25

- A message no longer waits for a background command because another effort or model was chosen before it. Claude gets the message at once, and the change follows when the command has ended
- The page says why a message waits, instead of "in a moment"

## 0.5.1 - 2026-12-25

- On Windows, a message reaches a session at once also while a background command runs, and the command goes on. sherd types it into the prompt of the session instead of restarting it. If you have left something half written there, it waits until the prompt is empty
- Sessions that are ready are no longer restarted for a message on Windows, so it arrives faster and a `/loop` goes on
- What was pasted into a terminal is shown in the chat
- Closing a session no longer closes a tab whose script was just about to go on with its next program

## 0.5.0 - 2026-12-24

- Speak instead of typing: a microphone beside the message box, the queue and the notes. What you say becomes text that you can still change, and is sent when you send it. The browser turns it into text, which in Chrome and Edge is done by Google and Microsoft. sherd says so before the first use

## 0.4.7 - 2026-12-24

- Messages, queues and changes no longer wait forever in a session in which Claude has scheduled something for later. Scheduled prompts come back when sherd restarts a session, so there was nothing to wait for
- A message also reaches a session between the turns of a `/loop`. Its next wakeup is lost by that, so Claude is told to set it again
- Below a message that waits, the page says what for, also when that is a background command

## 0.4.6 - 2026-12-24

- Notes for each project, beside the queue and on a page of their own. One click gives a note to Claude, puts it in the queue, or starts a session with it

## 0.4.5 - 2026-12-24

- A message to a session that is working reaches Claude after the step it is on, as in the terminal. It used to wait until everything was done. Files that come with it are read without asking
- The page has a queue beside each conversation, for what Claude should do next: add, change, drag, remove, or send one right away
- A queue goes on about two seconds after Claude is done while you use the page. It used to wait until nobody had typed for 20 seconds

## 0.4.4 - 2026-12-24

- Closing or reopening a session on the page also closes its terminal tab, which used to stay open with an empty prompt. A tab in which something else is still running stays

## 0.4.3 - 2026-12-24

- Sessions that were opened with an older sherd can be reopened with one click on the page, with their conversation, settings and queued messages. Until now the page only said that they have to be closed

## 0.4.2 - 2026-12-23

- Files that are given to the page are not copied any more if sherd finds them on the computer. Claude works with the file itself, of any size. Copies are only made of screenshots and of files that are not found, once for the same content, and go after 7 days instead of 30
- A path from "Copy as path" in Windows, pasted into a message, becomes a file too

## 0.4.1 - 2026-12-23

- Files and pictures on the page: drop them on a session, paste a screenshot, or use the paper clip. Claude reads them without asking for permission

## 0.4.0 - 2026-12-23

- At a usage limit, sessions can go on by themselves after the reset, or go on with another account of yours, conversation included. Both are off until you choose them: on the page under Accounts, or with `sherd account limit`
- `sherd account move`, and "Move to another account" on the page
- Changes: the page shows which files a session has changed, line by line
- Task lists: a session does one thing after the other and stops at a question. On the page, or with `sherd task`
- Search in all conversations, also old ones: `Ctrl+K` on the page, or `sherd find`
- Saved messages, sent with one click to one or more sessions
- Groups of sessions, to message or change together. In a terminal, `@name` stands for a group

Sessions that are open during the update have to be closed and reopened once before they can have a task list, go on after a limit or change their account.

## 0.3.5 - 2026-12-23

- The page shows the model, with its version, and the effort level of every session, also when they were not chosen with sherd

## 0.3.4 - 2026-12-23

- Fixed: a session that had moved to another folder could look empty on the page, and could not be restarted or get messages, because Claude Code had named a file that does not exist. The conversation itself was never touched

## 0.3.3 - 2026-12-23

- Rename sessions on the page: with the pencil in the list of chats and next to the name, in the menu of a session, or by writing `/rename new name`. Also as `sherd rename`. The session is not restarted

## 0.3.2 - 2026-12-23

- The browser tab names the sessions that need you or are done. While you are somewhere else, the names move through the tab and its icon blinks

## 0.3.1 - 2026-12-23

- `sherd ui` no longer keeps its terminal busy: it goes on in the background and ends when you close the page
- `sherd update` installs the newest version. The page shows its version, and says when there is a new one

## 0.3.0 - 2026-12-23

- `sherd ui` is new from the ground up: an overview of all sessions, and a chat with each of them
- Permission prompts, questions and plans can be answered on the page, while they stay open in the terminal too
- Permission modes, auto mode included, for one session or many: on the page, or with `sherd mode`
- On the page: interrupt and close sessions, write to closed ones, take back a message that was not sent yet, start a session with its first message, away mode, and how much of your limits is left

Run `sherd install` after updating, so that prompts can be answered on the page. Sessions that are open during the update have to be closed and reopened once before their permission mode can be changed or they can be interrupted.

## 0.2.0 - 2026-12-23

- `sherd key`: commands use API keys, `.env` values and SSH passphrases that Claude asks for by name and does not see
- `sherd usage`: which sessions used the limit, and why
- `sherd keep`: how long Claude Code keeps conversations, with a warning in the list before it deletes some
- `sherd account`: another Claude account for the projects in some folders, each paying with its subscription, `ANTHROPIC_API_KEY` or a saved key of its own
- A warning when two open sessions change the same file
- `sherd ui`: all of it as a page in your browser, for as long as the page is open
- `sherd` has pages for usage, accounts, keys and history, where you can also change them

Run `sherd install` after updating, so that Claude Code reports edits.

## 0.1.0 - 2026-12-22

First version.

- Restore cut sessions, each in its own tab, with model, effort, flags and permission mode
- Recently closed conversations open again from the same list, even if they never ran through sherd
- Find a repository by typing and start a session there
- Screen that needs only the arrows and Enter and says what they do, text status, desktop notifications
- Status line with context, git, limits and the sessions that need you
- `/sherd` inside Claude Code: ask in plain words
- The first `claude` after a cut offers to bring the sessions back
- Change model or effort, restart, or message many sessions at once
- Deputy that answers or holds questions while you are away
- Windows and Linux; macOS experimental
