# Security

Please report security problems through [GitHub's private reporting](https://github.com/msanlisavas/sessionherd/security/advisories/new), not in a public issue. You should get an answer within a week. Only the latest release gets fixes.

## What sessionherd does on your machine

- It makes no network connections. Claude Code, which it starts, does.
- Records in `~/.sessionherd` contain session names, folders, and the last message or question of each session. On Linux and macOS only your user can read them. On Windows they have the permissions of your user folder.
- Keys saved with `sherd key` are encrypted by the operating system for your user account. `~/.sessionherd/keys.log` contains the names of used keys and the commands, with the keys taken out.
- It starts programs without a shell where it can, and quotes folder names and titles where a terminal requires one.

## What it does not protect against

- **The deputy is not a security boundary.** Its rules are instructions to a language model. Text from another session could mislead it. It has no tools beyond answering, holding and skipping, but an answer can lead a session to act.
- **Keys are safe from accidents, not from attacks.** `sherd key` keeps them out of conversations, transcripts and output. A session that was misled can still run a command that gets an allowed key and sends it away, or writes it in a form that is not recognised. Other programs of the same user can decrypt saved keys, and the question which project asks relies on the folder the command runs in.
- sessionherd does not limit what your sessions may do. It relaunches them with the last permission mode Claude Code reported for them.
