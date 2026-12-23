//! Desktop notifications, sent through what each system already has.
use crate::{
    deputy, paths,
    paths::short,
    record::{Record, Status},
};
use std::process::{Command, Stdio};

/// Shorter turns finish while the user is still looking.
const LONG_TURN_MS: u64 = 30_000;

/// Turns status changes of one tab into notifications.
#[derive(Default)]
pub struct Watch {
    last: Option<(Status, u64)>,
}

impl Watch {
    pub fn see(&mut self, r: &Record) {
        let before = self.last.replace((r.status, r.status_at));
        let Some((status, since)) = before else {
            return;
        };
        if let Some(text) = message(status, since, r) {
            if !r.deputy && !deputy::covers(r) {
                show(&format!("{} · {}", r.folder(), r.title()), &text);
            }
        }
    }
}

fn message(before: Status, since: u64, r: &Record) -> Option<String> {
    if before == r.status {
        return None;
    }
    let question = r.question.clone().unwrap_or_default();
    match r.status {
        Status::Waiting => Some(short(&format!("Needs you: {question}"), 180)),
        Status::Idle | Status::Background
            if before == Status::Working && r.status_at.saturating_sub(since) >= LONG_TURN_MS =>
        {
            let kind = match (&r.error, r.asking) {
                (Some(_), _) => "Stopped with an error",
                (_, true) => "Asks",
                _ => "Finished",
            };
            let text = r.error.as_ref().unwrap_or(&r.last_message);
            Some(short(&format!("{kind}: {}", paths::tail(text, 160)), 180))
        }
        _ => None,
    }
}

fn enabled() -> bool {
    let config = paths::config();
    config["notify"] != false && std::env::var_os("SESSIONHERD_NO_NOTIFY").is_none()
}

/// Text reaches the helper through the environment, so nothing in it is ever run.
pub fn show(title: &str, text: &str) {
    if !enabled() {
        return;
    }
    let mut command;
    if cfg!(windows) {
        const SCRIPT: &str = "$ErrorActionPreference='Stop'
$null=[Windows.UI.Notifications.ToastNotificationManager,Windows.UI.Notifications,ContentType=WindowsRuntime]
$x=[Windows.UI.Notifications.ToastNotificationManager]::GetTemplateContent(1)
$t=$x.GetElementsByTagName('text')
$null=$t.Item(0).AppendChild($x.CreateTextNode($env:SHERD_TITLE))
$null=$t.Item(1).AppendChild($x.CreateTextNode($env:SHERD_TEXT))
$id='{1AC14E77-02E7-4E5D-B744-2EB1AE5198B7}\\WindowsPowerShell\\v1.0\\powershell.exe'
[Windows.UI.Notifications.ToastNotificationManager]::CreateToastNotifier($id).Show([Windows.UI.Notifications.ToastNotification]::new($x))";
        command = Command::new("powershell.exe");
        command.args(["-NoProfile", "-NonInteractive", "-Command", SCRIPT]);
        #[cfg(windows)]
        std::os::windows::process::CommandExt::creation_flags(&mut command, 0x0800_0000);
    } else if cfg!(target_os = "macos") {
        command = Command::new("osascript");
        command.args([
            "-e",
            "display notification (system attribute \"SHERD_TEXT\") with title (system attribute \"SHERD_TITLE\")",
        ]);
    } else {
        command = Command::new("notify-send");
        command.args(["--app-name=sessionherd", "--", title, text]);
    }
    let started = command
        .env("SHERD_TITLE", title)
        .env("SHERD_TEXT", text)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
    if let Ok(mut child) = started {
        std::thread::spawn(move || child.wait());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_changes_that_matter() {
        let mut r = Record { last_message: "All good.".into(), ..Default::default() };
        r.status_at = 100_000;
        assert_eq!(message(Status::Working, 0, &r).as_deref(), Some("Finished: All good."));
        assert_eq!(message(Status::Working, 90_000, &r), None, "short turn");
        assert_eq!(message(Status::Idle, 0, &r), None);
        r.asking = true;
        assert!(message(Status::Working, 0, &r).unwrap().starts_with("Asks"));
        r.status = Status::Waiting;
        r.question = Some("Tea?".into());
        assert_eq!(message(Status::Working, 99_999, &r).as_deref(), Some("Needs you: Tea?"));
    }
}
