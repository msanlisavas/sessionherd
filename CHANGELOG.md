# Changelog

This project follows [Semantic Versioning](https://semver.org).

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
