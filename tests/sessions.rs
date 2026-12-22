//! The real program with a stand-in for claude: see examples/fake-claude.rs.
use serde_json::{json, Value};
use std::{
    fs,
    io::{BufRead, BufReader, Write},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    thread::sleep,
    time::{Duration, Instant},
};

const SHERD: &str = env!("CARGO_BIN_EXE_sherd");

fn fake_claude() -> PathBuf {
    let mut p = PathBuf::from(SHERD);
    p.set_file_name("examples");
    p.join(format!("fake-claude{}", std::env::consts::EXE_SUFFIX))
}

/// A home of its own for one test. Ends whatever it started.
struct World {
    root: PathBuf,
    started: Vec<Child>,
}

impl World {
    fn new(name: &str) -> World {
        let root = std::env::temp_dir().join(format!("sherd-test-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        for d in ["home", "claude", "my work; ö"] {
            fs::create_dir_all(root.join(d)).unwrap();
        }
        World { root, started: Vec::new() }
    }

    fn command(&self, fake: &str, args: &[&str]) -> Command {
        let dir = self.root.join(fake);
        fs::create_dir_all(&dir).unwrap();
        let mut c = Command::new(SHERD);
        c.args(args)
            .current_dir(self.root.join("my work; ö"))
            .env("HOME", self.root.join("home"))
            .env("USERPROFILE", self.root.join("home"))
            .env("APPDATA", self.root.join("home"))
            .env("SESSIONHERD_HOME", self.root.join("state"))
            .env("SESSIONHERD_PROFILE", self.root.join("home").join("profile.ps1"))
            .env("SESSIONHERD_CMD_KEY", self.registry_key())
            .env("SESSIONHERD_CLAUDE", fake_claude())
            .env("SESSIONHERD_ASSUME_TERMINAL", "1")
            .env("SESSIONHERD_NO_NOTIFY", "1")
            .env("SESSIONHERD_TERMINAL", "none")
            .env("SESSIONHERD_HOLD_SECS", "8")
            .env("CLAUDE_CONFIG_DIR", self.root.join("claude"))
            .env("FAKE_SHERD", SHERD)
            .env("FAKE_DIR", dir)
            .env_remove("SESSIONHERD_TAB")
            .stdin(Stdio::null());
        c
    }

    /// Never the real settings of cmd.exe.
    fn registry_key(&self) -> String {
        format!(r"Software\{}", self.root.file_name().unwrap().to_string_lossy())
    }

    fn start(&mut self, fake: &str, args: &[&str]) {
        let child = self.command(fake, args).stdout(Stdio::null()).spawn().unwrap();
        self.started.push(child);
    }

    fn sherd(&self, args: &[&str]) -> (i32, String) {
        let out = self.command("cli", args).output().unwrap();
        let text = String::from_utf8_lossy(&out.stdout).into_owned() + &String::from_utf8_lossy(&out.stderr);
        (out.status.code().unwrap_or(-1), text)
    }

    fn log(&self, fake: &str) -> String {
        fs::read_to_string(self.root.join(fake).join("log")).unwrap_or_default()
    }

    fn launches(&self, fake: &str) -> Vec<Vec<String>> {
        self.log(fake)
            .lines()
            .filter_map(|l| l.strip_prefix("args "))
            .map(|l| serde_json::from_str(l).unwrap())
            .collect()
    }

    fn order(&self, fake: &str, text: &str) {
        let dir = self.root.join(fake);
        fs::write(dir.join("do.tmp"), text).unwrap();
        fs::rename(dir.join("do.tmp"), dir.join("do")).unwrap();
    }

    /// Gives an order and waits until it is done.
    fn tell(&self, fake: &str, text: &str) {
        let done = format!("done {}", text.split(' ').next().unwrap());
        let count = |w: &World| w.log(fake).matches(&done).count();
        let before = count(self);
        self.order(fake, text);
        until(&done, || count(self) > before);
    }

    fn sessions(&self) -> Vec<Value> {
        serde_json::from_str(&self.sherd(&["status", "--json"]).1).unwrap()
    }

    fn session(&self) -> Value {
        let all = self.sessions();
        assert_eq!(all.len(), 1, "{all:?}");
        all[0].clone()
    }

    fn ready(&self, fake: &str, times: usize) {
        until("ready", || self.log(fake).lines().filter(|l| *l == "ready").count() >= times);
    }

    /// What a power cut does: no hook runs, nothing is cleaned up.
    fn power_cut(&mut self) {
        for mut wrapper in self.started.drain(..) {
            for r in records(&self.root) {
                kill(r["claude_pid"].as_u64().unwrap());
            }
            let _ = wrapper.kill();
            let _ = wrapper.wait();
        }
    }
}

impl Drop for World {
    fn drop(&mut self) {
        self.power_cut();
        if cfg!(windows) {
            let mut c = Command::new("reg.exe");
            c.args(["delete", &format!(r"HKCU\{}", self.registry_key()), "/f"]);
            let _ = c.stdout(Stdio::null()).stderr(Stdio::null()).status();
        }
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn records(root: &Path) -> Vec<Value> {
    fs::read_dir(root.join("state").join("tabs"))
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.path().extension().is_some_and(|x| x == "json"))
        .filter_map(|e| serde_json::from_str(&fs::read_to_string(e.path()).ok()?).ok())
        .collect()
}

fn kill(pid: u64) {
    let pid = pid.to_string();
    let mut c = if cfg!(windows) {
        let mut c = Command::new("taskkill");
        c.args(["/F", "/PID", &pid]);
        c
    } else {
        let mut c = Command::new("kill");
        c.args(["-9", &pid]);
        c
    };
    let _ = c.stdout(Stdio::null()).stderr(Stdio::null()).status();
}

fn runs(pid: &str) -> bool {
    let out = if cfg!(windows) {
        Command::new("tasklist").args(["/NH", "/FI", &format!("PID eq {pid}")]).output()
    } else {
        Command::new("ps").args(["-o", "stat=", "-p", pid]).output()
    };
    let out = String::from_utf8_lossy(&out.unwrap().stdout).trim().to_string();
    if cfg!(windows) {
        out.contains(pid)
    } else {
        !out.is_empty() && !out.starts_with('Z')
    }
}

#[track_caller]
fn until(what: &str, mut done: impl FnMut() -> bool) {
    let start = Instant::now();
    while !done() {
        assert!(start.elapsed() < Duration::from_secs(15), "timed out: {what}");
        sleep(Duration::from_millis(40));
    }
}

fn has(args: &[String], pair: [&str; 2]) -> bool {
    args.windows(2).any(|w| w == pair)
}

#[test]
fn a_model_change_keeps_conversation_flags_and_tab() {
    let mut w = World::new("model");
    w.start("a", &["run", "--dangerously-skip-permissions", "--model", "haiku"]);
    w.ready("a", 1);
    w.tell("a", "prompt fix it");
    w.tell("a", "stop Fixed.");
    let before = w.session();
    let (code, text) = w.sherd(&["model", "opus", "--yes"]);
    assert_eq!(code, 0, "{text}");
    w.ready("a", 2);
    let id = before["session_id"].as_str().unwrap();
    let last = w.launches("a").pop().unwrap();
    assert!(has(&last, ["--resume", id]) && has(&last, ["--model", "opus"]), "{last:?}");
    assert!(last.contains(&"--allow-dangerously-skip-permissions".to_string()));
    assert!(has(&last, ["--permission-mode", "bypassPermissions"]), "{last:?}");
    assert_eq!(w.session()["tab"], before["tab"]);
}

#[test]
fn working_sessions_are_queued_and_waiting_ones_skipped() {
    let mut w = World::new("queue");
    w.start("a", &["run"]);
    w.ready("a", 1);
    w.tell("a", "prompt long job");
    assert!(w.sherd(&["send", "also this", "--yes"]).1.contains("later"));
    sleep(Duration::from_secs(1));
    assert_eq!(w.launches("a").len(), 1, "work was interrupted");
    w.tell("a", "stop Done.");
    assert_eq!(w.session()["queued"], true);
    w.sherd(&["apply"]);
    w.ready("a", 2);
    assert_eq!(w.launches("a")[1].last().unwrap(), "also this");

    w.tell("a", "ask Tea?");
    assert_eq!(w.session()["question"], "Tea?");
    assert!(w.sherd(&["refresh", "--force", "--yes"]).1.contains("skipped"));
    sleep(Duration::from_secs(1));
    assert_eq!(w.launches("a").len(), 2, "an open question was lost");
}

#[test]
fn a_forced_refresh_ends_what_the_session_left_running() {
    let mut w = World::new("tree");
    w.start("a", &["run"]);
    w.ready("a", 1);
    w.tell("a", "prompt serve");
    w.tell("a", "background");
    let log = w.log("a");
    let child = log.lines().find_map(|l| l.strip_prefix("child ")).unwrap().to_string();
    assert!(runs(&child));
    w.sherd(&["refresh", "--force", "--yes"]);
    w.ready("a", 2);
    until("the background command ends", || !runs(&child));
}

#[test]
fn a_power_cut_and_back() {
    let mut w = World::new("cut");
    w.start("a", &["run", "--effort", "high"]);
    w.ready("a", 1);
    w.tell("a", "prompt big change");
    w.power_cut();
    let cut = w.session();
    assert_eq!((&cut["state"], &cut["status"]), (&json!("cut"), &json!("working")));
    let (_, text) = w.sherd(&["restore"]);
    let tab = cut["tab"].as_str().unwrap();
    assert!(text.contains(&format!("resume {tab}")) && text.contains("my work; ö"), "{text}");

    // Two restores at the same moment: one tab wins.
    w.start("b", &["resume", tab, "--continue"]);
    w.start("c", &["resume", tab, "--continue"]);
    until("one of them starts", || w.launches("b").len() + w.launches("c").len() == 1);
    sleep(Duration::from_secs(1));
    let mut all = w.launches("b");
    all.extend(w.launches("c"));
    assert_eq!(all.len(), 1);
    assert!(has(&all[0], ["--effort", "high"]));
    assert!(all[0].last().unwrap().contains("continue the unfinished work"));
}

#[test]
fn leaving_from_the_prompt_forgets_the_session() {
    let mut w = World::new("exit");
    w.start("a", &["run"]);
    w.ready("a", 1);
    w.tell("a", "prompt hi");
    w.order("a", "exit");
    until("the wrapper ends", || w.started[0].try_wait().unwrap().is_some());
    assert!(w.sessions().is_empty());
}

/// Talks to `sherd mcp` the way the deputy's claude does.
struct Deputy {
    process: Child,
    out: BufReader<std::process::ChildStdout>,
}

impl Deputy {
    fn new(w: &World) -> Deputy {
        let mut process =
            w.command("cli", &["mcp"]).stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap();
        let out = BufReader::new(process.stdout.take().unwrap());
        Deputy { process, out }
    }

    fn call(&mut self, tool: &str, args: Value) -> String {
        let request = json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {"name": tool, "arguments": args}});
        writeln!(self.process.stdin.as_mut().unwrap(), "{request}").unwrap();
        let mut line = String::new();
        self.out.read_line(&mut line).unwrap();
        let response: Value = serde_json::from_str(&line).unwrap();
        response["result"]["content"][0]["text"].as_str().unwrap().to_string()
    }

    fn next(&mut self) -> Value {
        serde_json::from_str(&self.call("next", json!({}))).unwrap()
    }
}

impl Drop for Deputy {
    fn drop(&mut self) {
        let _ = self.process.kill();
        let _ = self.process.wait();
    }
}

#[test]
fn the_deputy_answers_holds_and_reports() {
    let mut w = World::new("deputy");
    w.start("a", &["run"]);
    w.ready("a", 1);
    w.tell("a", "prompt build it");
    w.start("d", &["away"]);
    until("the deputy starts", || w.log("d").contains("deputy ready"));
    let args = w.launches("d").remove(0);
    assert!(has(&args, ["--tools", ""]) && has(&args, ["--permission-mode", "dontAsk"]), "{args:?}");
    let mut deputy = Deputy::new(&w);

    // A multiple-choice question gets its answer inside the session.
    w.order("a", "ask Tea?");
    let item = deputy.next();
    assert_eq!(item["kind"], "question");
    assert!(item["rules"].as_str().unwrap().contains("Hold for me"));
    let wrong =
        deputy.call("answer", json!({"id": item["id"], "answers": {"Coffee?": "yes"}, "reason": "r"}));
    assert!(wrong.contains("Tea?"), "{wrong}");
    deputy.call("answer", json!({"id": item["id"], "answers": {"Tea?": "Green"}, "reason": "recommended"}));
    until("the answer arrives", || w.log("a").contains(r#""answers":{"Tea?":"Green"}"#));

    // A plain-text question gets a message.
    w.tell("a", "stop Step 1 done. Continue?");
    let item = deputy.next();
    assert_eq!(item["kind"], "stopped");
    deputy.call("answer", json!({"id": item["id"], "text": "Yes, continue.", "reason": "same task"}));
    w.ready("a", 2);
    assert_eq!(w.launches("a")[1].last().unwrap(), "Yes, continue.");

    // Its result only reports, so there is nothing to answer.
    let item = deputy.next();
    assert_eq!(item["from_the_session"]["question"], "Did it.");
    deputy.call("skip", json!({"id": item["id"]}));

    // A held question goes to the screen: the hook prints nothing.
    w.order("a", "ask Deploy?");
    let item = deputy.next();
    deputy.call("hold", json!({"id": item["id"], "reason": "deploys are yours"}));
    until("the hook lets go", || w.log("a").contains("done ask"));
    assert!(!w.log("a").contains("Deploy?\":"));
    assert_eq!(w.session_named("a")["status"], "waiting");

    let (_, report) = w.sherd(&["back"]);
    let at = |s: &str| report.find(s).unwrap_or_else(|| panic!("{s} missing in {report}"));
    assert!(at("deploys are yours") < at("Green") && at("Green") < at("Yes, continue."));
    until("the deputy ends", || w.started[1].try_wait().unwrap().is_some());

    // Away mode is off: questions pass straight through.
    let start = Instant::now();
    w.tell("a", "ask Again?");
    assert!(start.elapsed() < Duration::from_secs(4));
}

impl World {
    /// The one session that is not the deputy.
    fn session_named(&self, _: &str) -> Value {
        self.sessions().into_iter().find(|s| s["name"] != "sherd deputy").unwrap()
    }
}

#[test]
fn install_and_uninstall_leave_the_rest_alone() {
    let w = World::new("install");
    let settings = w.root.join("claude").join("settings.json");
    let original = "{\n  \"model\": \"opus\",\n  \"hooks\": {\n    \"Stop\": [\n      {\n        \"hooks\": [\n          {\n            \"type\": \"command\",\n            \"command\": \"beep\"\n          }\n        ]\n      }\n    ]\n  }\n}\n";
    fs::write(&settings, original).unwrap();
    for _ in 0..2 {
        let (code, text) = w.sherd(&["install", "--at-login"]);
        assert_eq!(code, 0, "{text}");
    }
    let (code, text) = w.sherd(&["doctor"]);
    assert_eq!(code, 0, "{text}");
    let installed: Value = serde_json::from_str(&fs::read_to_string(&settings).unwrap()).unwrap();
    assert_eq!(installed["hooks"]["Stop"].as_array().unwrap().len(), 2);
    let skill = w.root.join("claude").join("skills").join("sherd").join("SKILL.md");
    assert!(fs::read_to_string(&skill).unwrap().contains("sherd"));
    assert_eq!(w.sherd(&["uninstall"]).0, 0);
    assert_eq!(fs::read_to_string(&settings).unwrap(), original);
    assert!(!skill.parent().unwrap().exists());

    // A skill of the same name that the user wrote.
    fs::create_dir_all(skill.parent().unwrap()).unwrap();
    fs::write(&skill, "mine").unwrap();
    assert!(w.sherd(&["install"]).1.contains("left alone"));
    w.sherd(&["uninstall"]);
    assert_eq!(fs::read_to_string(&skill).unwrap(), "mine");

    fs::write(&settings, "{ broken").unwrap();
    assert_ne!(w.sherd(&["install"]).0, 0);
    assert_eq!(fs::read_to_string(&settings).unwrap(), "{ broken");
}

/// A conversation as claude leaves it behind.
fn conversation(w: &World, id: &str, entries: &[Value]) {
    let mut folder = w.root.join("my work; ö");
    if cfg!(unix) {
        folder = folder.canonicalize().unwrap(); // As claude does. The temporary folder of macOS is a link.
    }
    let project: String =
        folder.to_string_lossy().chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '-' }).collect();
    let dir = w.root.join("claude").join("projects").join(project);
    fs::create_dir_all(&dir).unwrap();
    let mut text =
        json!({"type": "user", "cwd": folder, "message": {"content": "Hi there"}}).to_string() + "\n";
    entries.iter().for_each(|e| text += &format!("{e}\n"));
    fs::write(dir.join(format!("{id}.jsonl")), text).unwrap();
}

#[test]
fn a_session_sherd_never_saw_is_opened_again() {
    let mut w = World::new("closed");
    let id = |n: u32| format!("0615f301-e61e-4ae1-aace-00000000000{n}");
    let said = |model: &str| json!({"type": "assistant", "message": {"model": model, "content": "Hi"}});
    conversation(
        &w,
        &id(1),
        &[
            said("claude-opus-5-6"),
            said("<synthetic>"),
            json!({"customTitle": "Shop"}),
            json!({"permissionMode": "bypassPermissions"}),
        ],
    );
    conversation(&w, &id(2), &[json!({"entrypoint": "sdk-cli"})]);
    let s = w.session();
    assert_eq!((s["state"].as_str(), s["name"].as_str()), (Some("closed"), Some("Shop")));
    assert!(w.sherd(&["status"]).1.contains("Recently closed:"));
    assert!(w.sherd(&["restore"]).1.contains("Nothing to restore"), "only when asked for");
    assert!(w.sherd(&["restore", "shopp"]).1.contains("no session or folder"));
    assert_eq!(records(&w.root).len(), 0);

    let out = w.sherd(&["new", ".", "--last"]).1;
    let tab = records(&w.root)[0]["tab"].as_str().unwrap().to_string();
    assert!(out.contains(&format!("resume {tab}")), "{out}");
    assert_eq!(w.session()["state"], "cut", "listed once, and not lost if the tab does not open");
    w.start("a", &["resume", &tab]);
    w.ready("a", 1);
    let args = &w.launches("a")[0];
    assert_eq!(args[..2], ["--resume".to_string(), id(1)]);
    assert!(args.windows(2).any(|a| a == ["--model", "claude-opus-5-6"]), "{args:?}");
    assert!(args.ends_with(&["--permission-mode".into(), "bypassPermissions".into()]), "{args:?}");
    assert_eq!(w.session()["state"], "running");
    assert!(w.sherd(&["new", ".", "--last"]).1.contains("already open"));

    // By name, and as a cut session the second time.
    w.power_cut();
    assert!(w.sherd(&["restore", "shop"]).1.contains(&format!("resume {tab}")));
    assert!(w.sherd(&["new", ".", "--last"]).1.contains(&format!("resume {tab}")));
}

#[test]
#[cfg(unix)]
fn a_linked_folder_has_the_conversations_of_the_real_one() {
    let w = World::new("link");
    conversation(&w, "0615f301-e61e-4ae1-aace-000000000001", &[json!({"customTitle": "Shop"})]);
    std::os::unix::fs::symlink(w.root.join("my work; ö"), w.root.join("link")).unwrap();
    let link = w.root.join("link");
    let out = w.sherd(&["new", link.to_str().unwrap(), "--last"]).1;
    assert!(out.contains("resume"), "{out}");
}

#[test]
fn a_session_starts_in_a_repository_found_by_name() {
    let mut w = World::new("new");
    for d in ["code/shop/.git", "code/shop-admin/.git", "code/notes", "more/blog/.git", "more/secret/.git"] {
        fs::create_dir_all(w.root.join(d)).unwrap();
    }
    // Known from Claude Code: shop, and through it what is next to it. From the settings: blog.
    let known = json!({"projects": {w.root.join("code/shop").to_string_lossy(): {}}});
    fs::write(w.root.join("claude/.claude.json"), known.to_string()).unwrap();
    let config = json!({
        "repo_folders": [w.root.join("more")], "hide_folders": [w.root.join("more/secret")],
        "new_session_args": ["--model", "opus"],
    });
    fs::create_dir_all(w.root.join("state")).unwrap();
    fs::write(w.root.join("state/config.json"), config.to_string()).unwrap();
    // Folders for temporary files are left out, and this test is in one.
    let new = |w: &World, args: &[&str]| {
        let other = w.root.join("home");
        let out = w
            .command("cli", args)
            .env("TMPDIR", &other)
            .env("TMP", &other)
            .env("TEMP", &other)
            .output()
            .unwrap();
        String::from_utf8_lossy(&out.stdout).into_owned() + &String::from_utf8_lossy(&out.stderr)
    };
    for (name, answer) in [
        ("notes", "no repository"),
        ("secret", "no repository"),
        ("sho", "fits several"),
        ("./nothing", "there is no folder"),
    ] {
        assert!(new(&w, &["new", name]).contains(answer), "{name}: {}", new(&w, &["new", name]));
    }
    assert!(new(&w, &["new", "shop", "--last"]).contains("no conversation yet"));
    assert_eq!(records(&w.root).len(), 0);

    assert!(new(&w, &["new", "admin"]).contains("resume"));
    assert!(new(&w, &["new", "blo"]).contains("resume"));
    assert!(w.sessions().is_empty(), "not cut: nothing was said there yet");
    for r in records(&w.root) {
        let (tab, cwd) = (r["tab"].as_str().unwrap(), r["cwd"].as_str().unwrap());
        let fake = if cwd.ends_with("blog") { "b" } else { "a" };
        assert!(fake == "b" || cwd.ends_with("shop-admin"), "{cwd}");
        w.start(fake, &["resume", tab]);
        w.ready(fake, 1);
        let args = &w.launches(fake)[0];
        assert_eq!(
            (args[0].as_str(), args[2..].to_vec()),
            ("--session-id", vec!["--model".into(), "opus".into()])
        );
    }
    assert_eq!(w.sessions().len(), 2);
}

#[test]
fn mistakes_are_refused() {
    let w = World::new("mistakes");
    for args in [&["modle", "opus"][..], &["model"], &["restart", "--al"], &["resume", "nope"]] {
        assert_ne!(w.sherd(args).0, 0, "{args:?}");
    }
}

impl World {
    /// Writes what claude itself reports about the session of a tab.
    fn live(&self, session: &Value, pid: u64, status: &str, started: u64) {
        let dir = self.root.join("claude").join("sessions");
        fs::create_dir_all(&dir).unwrap();
        let live = json!({
            "pid": pid, "sessionId": session["session_id"], "cwd": session["cwd"], "kind": "interactive",
            "status": status, "statusUpdatedAt": 1, "startedAt": started,
        });
        fs::write(dir.join(format!("{pid}.json")), live.to_string()).unwrap();
    }

    fn cut_while_asking(&mut self) -> Value {
        self.start("a", &["run"]);
        self.ready("a", 1);
        self.tell("a", "prompt go");
        self.tell("a", "ask Tea?");
        self.power_cut();
        self.session()
    }
}

#[test]
fn a_session_kept_busy_by_another_hook_is_not_interrupted() {
    let mut w = World::new("busy");
    w.start("a", &["run"]);
    w.ready("a", 1);
    w.tell("a", "prompt go");
    w.tell("a", "stop Done.");
    let pid = records(&w.root)[0]["claude_pid"].as_u64().unwrap();
    let session = w.session();
    w.live(&session, pid, "busy", 0);
    assert!(w.sherd(&["restart", "--yes"]).1.contains("later"));
    w.sherd(&["apply"]);
    sleep(Duration::from_secs(1));
    assert_eq!(w.launches("a").len(), 1, "a running turn was killed");
    w.live(&session, pid, "idle", 0);
    w.ready("a", 2);
}

#[test]
fn an_open_question_survives_a_second_cut() {
    let mut w = World::new("twice");
    let cut = w.cut_while_asking();
    let tab = cut["tab"].as_str().unwrap().to_string();
    w.start("b", &["resume", &tab]);
    w.ready("b", 1);
    assert_eq!(w.session()["state"], "running");
    w.power_cut();
    let again = w.session();
    assert_eq!((&again["status"], &again["question"]), (&json!("waiting"), &json!("Tea?")));
    assert!(w.sherd(&["restore"]).1.contains(&tab));
}

#[test]
fn a_failed_start_keeps_the_session() {
    let mut w = World::new("nostart");
    let cut = w.cut_while_asking();
    let tab = cut["tab"].as_str().unwrap();
    let out =
        w.command("b", &["resume", tab]).env("SESSIONHERD_CLAUDE", w.root.join("gone")).output().unwrap();
    assert_eq!(out.status.code(), Some(127));
    assert_eq!(w.session()["question"], "Tea?");
}

#[test]
fn what_was_queued_before_a_cut_is_done_after_it() {
    let mut w = World::new("queued");
    w.start("a", &["run"]);
    w.ready("a", 1);
    w.tell("a", "prompt long job");
    w.sherd(&["send", "first line\nsecond line", "--yes"]);
    w.sherd(&["model", "opus", "--yes"]);
    w.power_cut();
    let tab = w.session()["tab"].as_str().unwrap().to_string();
    w.start("b", &["resume", &tab]);
    w.ready("b", 1);
    let args = w.launches("b").remove(0);
    assert!(has(&args, ["--model", "opus"]));
    assert_eq!(args.last().unwrap(), "first line\nsecond line");
    sleep(Duration::from_secs(1));
    assert_eq!(w.launches("b").len(), 1, "done twice");
}

#[test]
fn a_reused_process_id_does_not_block_a_restore() {
    let mut w = World::new("reused");
    let cut = w.cut_while_asking();
    // This test's own process has the id of a session that started long before it.
    w.live(&cut, std::process::id() as u64, "idle", 1_000_000);
    w.start("b", &["resume", cut["tab"].as_str().unwrap()]);
    w.ready("b", 1);
}

#[test]
fn a_question_the_deputy_never_handled_is_reported() {
    let mut w = World::new("unhandled");
    w.start("a", &["run"]);
    w.ready("a", 1);
    w.tell("a", "prompt go");
    w.tell("a", "stop Shall I delete it?");
    w.start("d", &["away"]);
    until("the deputy starts", || w.log("d").contains("deputy ready"));
    let mut deputy = Deputy::new(&w);
    // A call that was given up on must not swallow the question that is already open.
    let input = deputy.process.stdin.as_mut().unwrap();
    writeln!(
        input,
        "{}",
        json!({"jsonrpc": "2.0", "method": "notifications/cancelled", "params": {"requestId": 7}})
    )
    .unwrap();
    writeln!(input, "{}", json!({"jsonrpc": "2.0", "id": 7, "method": "tools/call", "params": {"name": "next", "arguments": {}}})).unwrap();
    let item = deputy.next();
    assert_eq!(item["from_the_session"]["question"], "Shall I delete it?");
    let report = w.sherd(&["back"]).1;
    assert!(report.contains("Shall I delete it?") && report.contains("left for you"), "{report}");
}

#[test]
fn a_late_deputy_answer_does_not_reach_another_question() {
    let mut w = World::new("late");
    w.start("a", &["run"]);
    w.ready("a", 1);
    w.tell("a", "prompt go");
    w.tell("a", "stop First?");
    let tab = w.session()["tab"].as_str().unwrap().to_string();
    let commands = w.root.join("state").join("commands");
    fs::create_dir_all(&commands).unwrap();
    // An answer to something the session asked earlier.
    let file = commands.join(format!("{tab}.json"));
    fs::write(&file, json!({"deputy_message": "Yes.", "deputy_for": 1}).to_string()).unwrap();
    until("the answer is dropped", || !file.exists());
    sleep(Duration::from_millis(700));
    assert_eq!(w.launches("a").len(), 1);
}

#[test]
fn install_keeps_a_profile_in_an_old_encoding() {
    let w = World::new("ansi");
    let name = if cfg!(windows) { "profile.ps1" } else { ".bashrc" };
    let profile = w.root.join("home").join(name);
    let original = b"# \xf0\xfc\xfe\nset-alias a b\n";
    fs::write(&profile, original).unwrap();
    fs::write(w.root.join("home").join(".zshrc"), original).unwrap();
    assert_eq!(w.sherd(&["install"]).0, 0);
    let with = fs::read(&profile).unwrap_or_default();
    assert!(with.starts_with(original) && with.len() > original.len());
    assert_eq!(w.sherd(&["uninstall"]).0, 0);
    assert_eq!(fs::read(&profile).unwrap(), original);
    assert_eq!(fs::read(w.root.join("home").join(".zshrc")).unwrap(), original);
}

#[test]
fn starting_claude_offers_cut_sessions_once() {
    let mut w = World::new("offer");
    let cut = w.cut_while_asking();
    let tab = cut["tab"].as_str().unwrap();
    let answer = |w: &World, fake: &str, text: &str| -> String {
        let mut child =
            w.command(fake, &["run"]).stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap();
        child.stdin.take().unwrap().write_all(text.as_bytes()).unwrap();
        w.ready(fake, 1);
        w.order(fake, "exit");
        String::from_utf8_lossy(&child.wait_with_output().unwrap().stdout).into_owned()
    };
    let first = answer(&w, "b", "c\n");
    assert!(
        first.contains("was asking: Tea?") && first.contains(&format!("resume {tab} --continue")),
        "{first}"
    );
    assert!(!answer(&w, "c", "").contains("cut"), "asked twice");
    assert_eq!(w.session()["question"], "Tea?", "still in the list");

    // Cut again after a restore: worth asking again.
    w.start("d", &["resume", tab]);
    w.ready("d", 1);
    w.power_cut();
    let again = answer(&w, "e", "n\n");
    assert!(again.contains("Tea?") && !again.contains("resume"), "{again}");
}
