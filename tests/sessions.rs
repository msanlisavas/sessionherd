//! The real program with a stand-in for claude: see examples/fake-claude.rs.
use serde_json::{json, Value};
use std::{
    fs,
    io::{BufRead, BufReader, Read, Write},
    net::TcpStream,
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
        // Tests do not ask GitHub.
        fs::create_dir_all(root.join("state")).unwrap();
        fs::write(root.join("state").join("config.json"), r#"{"check_updates": false}"#).unwrap();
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
            .env("SESSIONHERD_PLAIN_KEYS", "1")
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

fn json_of(path: &Path) -> Value {
    serde_json::from_str(&fs::read_to_string(path).unwrap()).unwrap()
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
        out.contains(pid) && out.starts_with("fake-claude")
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
    let keys = w.root.join("claude").join("skills").join("sherd-keys");
    let text = fs::read_to_string(keys.join("SKILL.md")).unwrap();
    assert!(text.contains(" key run STRIPE_KEY") && !text.contains("{{"), "{text}");
    assert_eq!(w.sherd(&["uninstall"]).0, 0);
    assert_eq!(fs::read_to_string(&settings).unwrap(), original);
    assert!(!skill.parent().unwrap().exists() && !keys.exists());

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

#[test]
fn commands_get_keys_that_are_not_shown() {
    let w = World::new("keys");
    let secret = "sk_test_51Habc/+xyz";
    fs::write(w.root.join("my work; ö").join(".env"), format!("API_KEY={secret}\nPORT=3000\nEMPTY=\n"))
        .unwrap();
    let (code, text) = w.sherd(&["key", "import", ".env", "--as", "shop"]);
    assert!(code == 0 && text.contains("secret: API_KEY") && !text.contains(secret), "{text}");

    // The command really gets the value: the shell counts it.
    let script = "echo \"${#API_KEY} $API_KEY $PORT\"; echo \"bad $API_KEY\" >&2; exit 7";
    let (code, text) = w.sherd(&["key", "run", "shop/", "--", script]);
    assert_eq!(
        (code, text.replace('\r', "").as_str()),
        (7, "19 [key shop/API_KEY] 3000\nbad [key shop/API_KEY]\n")
    );
    let (_, text) = w.sherd(&["key", "run", "OTHER=shop/API_KEY", "--", "echo \"${#OTHER} ${#API_KEY}\""]);
    assert_eq!(text.trim(), "19 0");

    // Nothing sherd wrote contains it in plain text, and neither does what it prints.
    assert!(!w.sherd(&["key"]).1.contains(secret));
    assert!(w.sherd(&["key", "log"]).1.contains("shop/API_KEY"));
    if cfg!(windows) {
        let saved = fs::read(w.root.join("state").join("keys").join("shop+API_KEY.key")).unwrap();
        assert!(!String::from_utf8_lossy(&saved).contains("sk_test"));
    }

    // A second value from a file does not replace the first.
    fs::write(w.root.join("my work; ö").join(".env"), "API_KEY=another_value\n").unwrap();
    assert!(w.sherd(&["key", "import", ".env", "--as", "shop"]).1.contains("not saved: API_KEY"));

    // Another project has to be allowed first, and an unknown key has to be given by the person.
    let elsewhere = w.root.join("elsewhere");
    fs::create_dir_all(&elsewhere).unwrap();
    for (key, todo) in [("shop/API_KEY", "key allow"), ("NEW_KEY", "key add")] {
        let mut command = w.command("cli", &["key", "run", key, "--", "echo ran $API_KEY"]);
        let out = command.current_dir(&elsewhere).output().unwrap();
        let text = String::from_utf8_lossy(&out.stderr);
        assert!(out.status.code() == Some(3) && out.stdout.is_empty() && text.contains(todo), "{text}");
    }

    assert_eq!(w.sherd(&["key", "remove", "shop/API_KEY"]).0, 0);
    assert!(!w.sherd(&["key"]).1.contains("API_KEY"));
}

#[test]
fn ssh_gets_a_password_but_no_other_answer() {
    let w = World::new("askpass");
    fs::write(w.root.join("my work; ö").join("env"), "BOX_PASSWORD=correct horse\n").unwrap();
    w.sherd(&["key", "import", "env", "--as", "ssh"]);
    let ask = |question: &str| w.sherd(&["key", "run", "--ssh", "ssh/BOX_PASSWORD", "--", SHERD, question]);
    let (code, text) = ask("me@box's password: ");
    assert_eq!((code, text.trim()), (0, "[key ssh/BOX_PASSWORD]"));
    let (code, text) = ask("The host key is new. Are you sure (yes/no/[fingerprint])? ");
    assert!(code == 1 && !text.contains("[key") && text.contains("server is new"), "{text}");
    assert_eq!(ask("Verification code: ").0, 1);
}

/// Made up, but it begins like a real one that has no passphrase.
const SSH_KEY: &str = "-----BEGIN OPENSSH PRIVATE KEY-----\r\nb3BlbnNzaC1rZXktdjEAAAAABG5vbmUAAAAEbm9uZQAAAAAAAAABAAAAMwAAAAtzc2g\r\nmadeupmadeupmadeupmadeup1234567890\r\n-----END OPENSSH PRIVATE KEY-----";

#[test]
fn ssh_gets_a_saved_key_only_while_it_runs() {
    let w = World::new("ssh-key");
    let files = w.root.join("state").join("key-files");
    fs::write(w.root.join("my work; ö").join("box.pem"), SSH_KEY).unwrap();
    let (code, text) = w.sherd(&["key", "import", "box.pem"]);
    assert!(code == 0 && text.contains("SSH key box") && !text.contains("madeup"), "{text}");
    assert!(w.sherd(&["key"]).1.contains("(SSH key)"));

    // The shell reads the file; what it prints of the key is hidden.
    fs::create_dir_all(&files).unwrap();
    fs::write(files.join("1-1"), "left behind").unwrap();
    let script = "grep -c . \"$SSH_KEY_FILE\"; cat \"$SSH_KEY_FILE\"; echo \"$GIT_SSH_COMMAND\"";
    let (code, text) = w.sherd(&["key", "run", "--ssh", "box", "--", script]);
    assert!(code == 0 && text.starts_with('4') && text.contains("[key box]"), "{text}");
    assert!(text.contains("ssh -i '") && !text.contains("madeup"), "{text}");
    assert_eq!(fs::read_dir(&files).unwrap().count(), 0, "a key was left on the disk");

    // A server that asks for a password gets none, least of all the passphrase of the key.
    let mut page = Page::new(&w);
    page.enter();
    let locked = SSH_KEY.replace("AAAABG5vbmU", "AAAACmFlczI");
    page.run(json!({"do": "save-key", "name": "locked", "value": locked, "passphrase": "correct horse"}));
    let keys = page.ask("GET /data?keys", Value::Null);
    assert_eq!(keys["keys"][1]["ssh"], true);
    assert!(!keys.to_string().contains("correct horse") && !keys.to_string().contains("madeup"));
    assert_eq!(w.sherd(&["key", "import", "box.pem", "--as", "locked"]).0, 2, "swapped by a program");
    fs::write(w.root.join("my work; ö").join("locked.pem"), locked).unwrap();
    assert_eq!(w.sherd(&["key", "import", "locked.pem"]).0, 0);
    let ask = |name: &str, question: &str| w.sherd(&["key", "run", "--ssh", name, "--", SHERD, question]);
    assert_eq!(ask("locked", "Enter passphrase for key 'x': ").1.trim(), "[key locked]");
    assert_eq!(ask("locked", "me@box's password: ").0, 1);
    assert_eq!(ask("box", "me@box's password: ").0, 1);
}

#[test]
fn the_page_takes_a_whole_env_file() {
    let w = World::new("page-env");
    let mut page = Page::new(&w);
    page.enter();
    let note =
        page.run(json!({"do": "import-keys", "group": "shop", "text": "API_KEY=made-up-123\nPORT=3000\n"}));
    assert!(note.contains("Saved 2") && !note.contains("made-up"), "{note}");
    let keys = page.ask("GET /data?keys", Value::Null);
    assert_eq!((&keys["keys"][0]["name"], &keys["keys"][0]["places"]), (&json!("shop/API_KEY"), &json!([])));
    let bad = page.ask("POST /do", json!({"do": "import-keys", "group": "shop", "text": "nothing"}));
    assert!(bad["error"].is_string());
}

#[test]
fn the_page_says_who_may_use_a_key() {
    let w = World::new("key-who");
    fs::create_dir_all(w.root.join("state").join("bin")).unwrap();
    let program = format!("sherd{}", std::env::consts::EXE_SUFFIX);
    fs::copy(SHERD, w.root.join("state").join("bin").join(program)).unwrap();
    let mut page = Page::new(&w);
    page.enter();
    let _open = page.connect("GET /events", &page.headers(), "");
    let work = w.root.join("my work; ö");
    let ask = |key: &str| w.sherd(&["key", "run", key, "--", "echo ran"]).0;
    page.run(json!({"do": "save-key", "name": "A", "value": "made-up-1", "projects": ["*"]}));
    page.run(json!({"do": "save-key", "name": "B", "value": "made-up-2", "projects": []}));
    page.run(
        json!({"do": "import-keys", "group": "shop", "text": "X=made-up-3\nY=made-up-4", "projects": [work]}),
    );
    assert_eq!([ask("A"), ask("B"), ask("shop/")], [0, 3, 0]);
    page.run(json!({"do": "key-projects", "names": ["A", "shop/X"], "projects": []}));
    page.run(json!({"do": "key-projects", "names": ["B"], "projects": [work]}));
    assert_eq!([ask("A"), ask("B"), ask("shop/X"), ask("shop/Y")], [3, 0, 3, 0]);
    // A new value does not change who may use it.
    page.run(json!({"do": "save-key", "name": "B", "value": "made-up-5"}));
    assert_eq!(ask("B"), 0);
    let bad = page.ask("POST /do", json!({"do": "key-projects", "names": ["B"], "projects": ["nowhere"]}));
    assert!(bad["error"].is_string() && ask("B") == 0);

    // Every project is not every account, and an account that pays goes on paying.
    page.run(json!({"do": "add-account", "name": "work", "apiKey": true}));
    page.run(json!({"do": "pays", "account": "work", "how": "api-key", "key": "B"}));
    page.run(json!({"do": "key-projects", "names": ["B"], "projects": ["*"]}));
    let keys = page.ask("GET /data?keys", Value::Null);
    let places = keys["keys"][1]["places"].as_array().unwrap();
    let names: Vec<&str> = places.iter().map(|p| p["name"].as_str().unwrap()).collect();
    assert_eq!(names, ["account work", "every project"]);
}

#[test]
fn a_command_left_in_the_background_does_not_block() {
    let w = World::new("background");
    fs::write(w.root.join("my work; ö").join("env"), "TOKEN=abcdefgh\n").unwrap();
    w.sherd(&["key", "import", "env", "--as", "x"]);
    let start = Instant::now();
    let (code, text) = w.sherd(&["key", "run", "x/TOKEN", "--", "sleep 15 & echo started"]);
    assert!(code == 0 && text.contains("started") && start.elapsed() < Duration::from_secs(10), "{text}");
}

#[test]
fn two_sessions_that_change_the_same_file_are_told() {
    let mut w = World::new("same-file");
    for name in ["a", "b"] {
        w.start(name, &["run"]);
        w.ready(name, 1);
        w.tell(name, &format!("prompt task {name}"));
    }
    let hooks = |w: &World, name: &str| {
        let log = w.log(name);
        log.lines().filter_map(|l| l.strip_prefix("hook PostToolUse ")).map(String::from).collect::<Vec<_>>()
    };
    w.tell("a", "edit /w/shop/cart.rs");
    w.tell("b", "edit /w/shop/other.rs");
    assert!(hooks(&w, "a").is_empty() && hooks(&w, "b").is_empty(), "different files");
    w.tell("b", "edit /w/shop/cart.rs");
    w.tell("b", "edit /w/shop/cart.rs");
    let told = hooks(&w, "b");
    assert_eq!(told.len(), 1, "once is enough: {told:?}");
    let told: Value = serde_json::from_str(&told[0]).unwrap();
    assert!(told["systemMessage"]
        .as_str()
        .unwrap()
        .contains("cart.rs was also changed by the session \"task a\""));
    // The second file is for Claude only.
    w.tell("a", "edit /w/shop/other.rs");
    w.tell("a", "edit /w/shop/cart.rs");
    let told = hooks(&w, "a");
    assert!(
        told.len() == 2 && told[0].contains("systemMessage") && !told[1].contains("systemMessage"),
        "{told:?}"
    );
}

#[test]
fn conversations_are_kept_longer_on_request() {
    let w = World::new("keep");
    let old = |id: &str, days: u64| {
        conversation(&w, id, &[json!({"type": "custom-title", "customTitle": format!("old {days}")})]);
        let name = format!("{id}.jsonl");
        for project in fs::read_dir(w.root.join("claude").join("projects")).unwrap().flatten() {
            if let Ok(file) = fs::OpenOptions::new().write(true).open(project.path().join(&name)) {
                file.set_modified(std::time::SystemTime::now() - Duration::from_secs(days * 86_400 + 60))
                    .unwrap();
            }
        }
    };
    old("11111111-1111-4111-8111-111111111111", 28);
    old("22222222-2222-4222-8222-222222222222", 10);
    let (code, text) = w.sherd(&["keep"]);
    assert!(
        code == 0 && text.contains("30 days") && text.contains("old 28") && !text.contains("old 10"),
        "{text}"
    );

    let settings = w.root.join("claude").join("settings.json");
    fs::write(&settings, "{\"model\": \"opus\"}").unwrap();
    assert_eq!(w.sherd(&["keep", "365"]).0, 0);
    let read = || serde_json::from_str::<Value>(&fs::read_to_string(&settings).unwrap()).unwrap();
    assert_eq!(read(), json!({"model": "opus", "cleanupPeriodDays": 365}));
    assert!(!w.sherd(&["keep"]).1.contains("old 28"));

    // Less than now would delete some, so that takes a yes.
    let (code, text) = w.sherd(&["keep", "20"]);
    assert!(code == 1 && text.contains("delete 1 conversations"), "{text}");
    assert_eq!(read()["cleanupPeriodDays"], 365);
    assert_ne!(w.sherd(&["keep", "0"]).0, 0);
    fs::write(&settings, "{ broken").unwrap();
    assert_ne!(w.sherd(&["keep", "90"]).0, 0);
    assert_eq!(fs::read_to_string(&settings).unwrap(), "{ broken");
}

#[test]
fn a_project_has_its_own_account() {
    let mut w = World::new("account");
    // As for a user who never set the variable: the default account is in the home folder.
    let sherd = |w: &World, folder: &str, args: &[&str]| {
        let mut c = w.command("cli", args);
        let out = c.env_remove("CLAUDE_CONFIG_DIR").current_dir(w.root.join(folder)).output().unwrap();
        let text = String::from_utf8_lossy(&out.stdout) + String::from_utf8_lossy(&out.stderr);
        (out.status.code().unwrap_or(-1), text.into_owned())
    };
    for folder in ["firm/shop", "own"] {
        fs::create_dir_all(w.root.join(folder)).unwrap();
    }
    fs::remove_file(w.root.join("state").join("config.json")).unwrap();
    assert!(sherd(&w, "firm", &["account", "add", "work"]).1.contains("sherd install first"));
    assert!(!w.root.join("state").join("config.json").exists());
    assert_eq!(sherd(&w, "firm", &["install"]).0, 0);
    fs::write(w.root.join("state").join("config.json"), "{\"notify\": false}").unwrap();
    let (code, text) = sherd(&w, "firm", &["account", "add", "work"]);
    assert_eq!(code, 0, "{text}");
    let (code, text) = sherd(&w, "firm", &["account", "use", "work"]);
    assert_eq!(code, 0, "{text}");
    let config: Value =
        serde_json::from_str(&fs::read_to_string(w.root.join("state").join("config.json")).unwrap()).unwrap();
    assert_eq!(config["notify"], false, "the rest of the file stays");
    assert!(sherd(&w, "firm", &["doctor"]).1.contains("ok   hooks for the account work"));

    // New sessions, by folder.
    let account = w.root.join("home").join(".claude-work");
    let used = |w: &World, fake: &str| {
        let log = w.log(fake);
        log.lines().filter_map(|l| l.strip_prefix("config ")).map(String::from).collect::<Vec<_>>()
    };
    for (fake, folder) in [("a", "firm/shop"), ("b", "own")] {
        let mut c = w.command(fake, &["run"]);
        let child =
            c.env_remove("CLAUDE_CONFIG_DIR").current_dir(w.root.join(folder)).stdout(Stdio::null()).spawn();
        w.started.push(child.unwrap());
        w.ready(fake, 1);
        w.tell(fake, "prompt go");
        w.tell(fake, "stop Done.");
    }
    let work = |dir: &String| Path::new(dir).file_name() == account.file_name();
    assert!(used(&w, "a").iter().all(work) && used(&w, "b") == ["default"]);
    // `claude -p` in the project too, and a chosen folder wins over the project's.
    let run = |w: &World, fake: &str, chosen: Option<&str>| {
        let mut c = w.command(fake, &["run", "-p", "x", "--session-id", "s", "--", "x"]);
        c.env_remove("CLAUDE_CONFIG_DIR").current_dir(w.root.join("firm"));
        chosen.map(|dir| c.env("CLAUDE_CONFIG_DIR", dir));
        let mut child = c.stdout(Stdio::null()).spawn().unwrap();
        w.ready(fake, 1);
        // Ends by itself: on Windows, killing sherd would leave it running.
        w.order(fake, "exit");
        let _ = child.wait();
        used(w, fake)
    };
    assert!(run(&w, "p", None).iter().all(work));
    assert_eq!(run(&w, "q", Some("elsewhere")), ["elsewhere"]);

    // A session keeps its account when it is relaunched, whatever the project uses by then.
    assert_eq!(sherd(&w, "firm", &["account", "use", "default"]).0, 0);
    let (code, text) = sherd(&w, "own", &["model", "opus", "--yes"]);
    assert_eq!(code, 0, "{text}");
    w.ready("a", 2);
    w.ready("b", 2);
    assert!(used(&w, "a").len() == 2 && used(&w, "a").iter().all(work));
    assert_eq!(used(&w, "b"), ["default", "default"]);

    let (code, text) = sherd(&w, "own", &["account", "remove", "work"]);
    assert!(code == 0 && account.is_dir() && !account.join("skills").join("sherd").exists(), "{text}");
    assert!(!fs::read_to_string(account.join("settings.json")).unwrap().contains("hook\""));
    assert!(sherd(&w, "own", &["account"]).1.contains("one Claude account"));
}

#[test]
#[cfg(windows)]
fn a_command_with_a_key_ends_with_sherd() {
    let w = World::new("tied");
    fs::write(w.root.join("my work; ö").join("env"), "TOKEN=abcdefgh\n").unwrap();
    w.sherd(&["key", "import", "env", "--as", "x"]);
    let fake = fake_claude().to_string_lossy().into_owned();
    let mut c = w.command("t", &["key", "run", "x/TOKEN", "--", &fake, "--session-id", "s"]);
    let mut child = c.stdout(Stdio::null()).stderr(Stdio::null()).spawn().unwrap();
    w.ready("t", 1);
    child.kill().unwrap();
    child.wait().unwrap();
    // Nobody is there any more to take an order.
    sleep(Duration::from_millis(500));
    w.order("t", "exit");
    sleep(Duration::from_millis(500));
    assert!(w.root.join("t").join("do").exists(), "the command still runs");
}

#[test]
fn the_deputy_stays_within_its_account() {
    let mut w = World::new("apart");
    w.start("a", &["run"]);
    w.ready("a", 1);
    w.tell("a", "prompt go");
    // The same session, but of another account.
    let tab = w.session()["tab"].as_str().unwrap().to_string();
    let file = w.root.join("state").join("tabs").join(format!("{tab}.json"));
    let set_account = |dir: Value| {
        let mut record: Value = serde_json::from_str(&fs::read_to_string(&file).unwrap()).unwrap();
        let old = record["config_dir"].take();
        record["config_dir"] = dir;
        fs::write(&file, record.to_string()).unwrap();
        old
    };
    let own = set_account(json!(w.root.join("other").to_string_lossy()));
    w.start("d", &["away"]);
    until("the deputy starts", || w.log("d").contains("deputy ready"));
    let folder = w.root.join("state").join("away").join("items");
    let items = || fs::read_dir(&folder).map_or(0, |d| d.count());
    w.tell("a", "stop Private. Continue?");
    assert_eq!(items(), 0, "nothing of another account may reach the deputy");
    set_account(own);
    w.tell("a", "prompt more");
    w.tell("a", "stop Continue?");
    assert_eq!(items(), 1);
}

#[test]
fn a_key_that_beats_the_accounts_is_mentioned() {
    let w = World::new("beats");
    fs::create_dir_all(w.root.join("state")).unwrap();
    let config = json!({"accounts": {"work": {"dir": w.root.join("work"), "projects": []}}});
    fs::write(w.root.join("state").join("config.json"), config.to_string()).unwrap();
    let list = |key: Option<&str>| {
        let mut c = w.command("cli", &["account"]);
        for name in ["ANTHROPIC_API_KEY", "ANTHROPIC_AUTH_TOKEN", "CLAUDE_CODE_OAUTH_TOKEN"] {
            c.env_remove(name);
        }
        key.map(|k| c.env("ANTHROPIC_API_KEY", k));
        String::from_utf8_lossy(&c.output().unwrap().stdout).into_owned()
    };
    assert!(!list(None).contains("ANTHROPIC"));
    let text = list(Some("secret-value"));
    assert!(text.contains("ANTHROPIC_API_KEY is set") && !text.contains("secret-value"), "{text}");

    // Once decided, there is nothing to warn about, and only the chosen accounts get the key.
    for (name, how) in [("default", "subscription"), ("work", "api-key")] {
        assert_eq!(w.sherd(&["account", "pays", name, how]).0, 0);
    }
    assert_ne!(w.sherd(&["account", "pays", "work", "cash"]).0, 0);
    assert!(!list(Some("secret-value")).contains("is set on"));
    let used = |fake: &str, dir: Option<&str>, name: &str| {
        let mut c = w.command(fake, &["run", "-p", "x", "--session-id", "s", "--", "x"]);
        c.env_remove("ANTHROPIC_API_KEY").env_remove("CLAUDE_CONFIG_DIR").env(name, "secret-value");
        c.env("CLAUDE_ENV_FILE", w.root.join(format!("{fake}.env")));
        dir.map(|d| c.env("CLAUDE_CONFIG_DIR", w.root.join(d)));
        let mut child = c.stdout(Stdio::null()).spawn().unwrap();
        w.ready(fake, 1);
        w.order(fake, "exit");
        let _ = child.wait();
        let log = w.log(fake);
        log.lines().find_map(|l| l.strip_prefix("key ")).unwrap().to_string()
    };
    assert_eq!(used("own", None, "ANTHROPIC_API_KEY"), "none");
    assert_eq!(used("api", Some("work"), "ANTHROPIC_API_KEY"), "secret-value");
    // Started by a session that had the key kept from it.
    assert_eq!(used("nested", Some("work"), "SESSIONHERD_KEPT_ANTHROPIC_API_KEY"), "secret-value");
    let handed = fs::read_to_string(w.root.join("own.env")).unwrap();
    assert_eq!(handed, "export ANTHROPIC_API_KEY=\"$SESSIONHERD_KEPT_ANTHROPIC_API_KEY\"\n");
    assert!(!w.root.join("api.env").exists());
}

#[test]
fn an_account_pays_with_a_saved_key_of_its_own() {
    let w = World::new("ownkey");
    let state = w.root.join("state");
    fs::create_dir_all(&state).unwrap();
    let config = json!({"accounts": {"api": {"dir": w.root.join("api"), "projects": []}}});
    fs::write(state.join("config.json"), config.to_string()).unwrap();
    fs::write(w.root.join("env"), "TOKEN=client-key-123\n").unwrap();
    let env = w.root.join("env").to_string_lossy().into_owned();
    assert_eq!(w.sherd(&["key", "import", &env, "--as", "x"]).0, 0);
    // A saved key is not enough: without the person nothing changes.
    let (code, text) = w.sherd(&["account", "pays", "api", "api-key", "x/TOKEN"]);
    assert!(code == 3 && text.contains("sherd account pays api api-key x/TOKEN"), "{code} {text}");
    assert_eq!(fs::read_to_string(state.join("config.json")).unwrap(), config.to_string());

    // Nor does writing it into the settings help, and no other key pays instead.
    let mut forged = config.clone();
    forged["accounts"]["api"]["pays"] = json!("api-key");
    forged["accounts"]["api"]["key"] = json!("x/TOKEN");
    fs::write(state.join("config.json"), forged.to_string()).unwrap();
    let used = |fake: &str, ordinary: Option<&str>| {
        let mut c = w.command(fake, &["run", "-p", "x", "--session-id", "s", "--", "x"]);
        c.env_remove("ANTHROPIC_API_KEY").env("CLAUDE_CONFIG_DIR", w.root.join("api"));
        c.env("CLAUDE_ENV_FILE", w.root.join(format!("{fake}.env")));
        ordinary.map(|k| c.env("ANTHROPIC_API_KEY", k));
        let mut child = c.stdout(Stdio::null()).stderr(Stdio::null()).spawn().unwrap();
        w.ready(fake, 1);
        w.order(fake, "exit");
        let _ = child.wait();
        w.log(fake).lines().find_map(|l| l.strip_prefix("key ")).unwrap().to_string()
    };
    assert_eq!(used("forged", Some("ordinary-key")), "none");

    // What the person's answer saves. Only here are test keys plain enough to write it.
    #[cfg(unix)]
    {
        let hex = |t: &str| t.bytes().map(|b| format!("{b:02x}")).collect::<String>();
        let key = json!({"value": "client-key-123", "projects": ["account:api"], "hide": true});
        fs::write(state.join("keys").join("x+TOKEN.key"), hex(&key.to_string())).unwrap();
        assert_eq!(used("own", Some("ordinary-key")), "client-key-123");
        let handed = |fake: &str| fs::read_to_string(w.root.join(format!("{fake}.env"))).unwrap();
        assert_eq!(handed("own"), "export ANTHROPIC_API_KEY=\"$SESSIONHERD_KEPT_ANTHROPIC_API_KEY\"\n");
        assert_eq!(used("alone", None), "client-key-123");
        assert_eq!(handed("alone"), "unset ANTHROPIC_API_KEY\n");
    }
}

/// `sherd ui` as a browser sees it.
struct Page {
    server: Child,
    port: u16,
    token: String,
    code: String,
}

impl Page {
    fn new(w: &World) -> Page {
        let mut command = w.command("cli", &["ui", "--no-open"]);
        command.env("SESSIONHERD_UI_SECS", "1").stdout(Stdio::piped());
        let mut server = command.spawn().unwrap();
        let mut lines = BufReader::new(server.stdout.take().unwrap()).lines();
        let url = lines.find_map(|l| Some(l.unwrap().trim().strip_prefix("http://127.0.0.1:")?.to_string()));
        let url = url.expect("an address");
        let (port, code) = url.split_once("/#").unwrap();
        // Goes on reading, so that the server can go on writing.
        std::thread::spawn(move || lines.for_each(drop));
        Page { server, port: port.parse().unwrap(), token: String::new(), code: code.into() }
    }

    fn connect(&self, request: &str, headers: &str, body: &str) -> TcpStream {
        let mut s = TcpStream::connect(("127.0.0.1", self.port)).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
        let length = body.len();
        let text = format!("{request} HTTP/1.1\r\n{headers}Content-Length: {length}\r\n\r\n{body}");
        s.write_all(text.as_bytes()).unwrap();
        s
    }

    fn raw(&self, request: &str, headers: &str, body: &str) -> (u16, String) {
        let mut text = String::new();
        self.connect(request, headers, body).read_to_string(&mut text).unwrap();
        let (head, body) = text.split_once("\r\n\r\n").unwrap();
        (head.split(' ').nth(1).unwrap().parse().unwrap(), body.into())
    }

    fn headers(&self) -> String {
        format!("Host: 127.0.0.1:{}\r\nX-Sherd: {}\r\n", self.port, self.token)
    }

    fn enter(&mut self) {
        let (code, body) = self.raw("POST /enter", &self.headers(), &self.code);
        assert_eq!(code, 200);
        self.token = serde_json::from_str::<Value>(&body).unwrap()["token"].as_str().unwrap().into();
    }

    fn ask(&self, request: &str, body: Value) -> Value {
        let body = if body.is_null() { String::new() } else { body.to_string() };
        let (code, text) = self.raw(request, &self.headers(), &body);
        assert_eq!(code, 200, "{request}");
        serde_json::from_str(&text).unwrap()
    }

    fn run(&self, job: Value) -> String {
        let answer = self.ask("POST /do", job);
        answer["note"].as_str().unwrap_or_else(|| panic!("{answer}")).to_string()
    }
}

impl Drop for Page {
    fn drop(&mut self) {
        let _ = self.server.kill();
        let _ = self.server.wait();
    }
}

/// Ends the shared page also when a test fails.
struct Shared<'a>(&'a World);

impl Drop for Shared<'_> {
    fn drop(&mut self) {
        self.0.sherd(&["share", "off"]);
    }
}

fn share(w: &World, args: &[&str]) -> (String, String) {
    let out = w.command("cli", args).env("SESSIONHERD_SHARE_PORT", "0").output().unwrap();
    let text = String::from_utf8_lossy(&out.stdout).into_owned() + &String::from_utf8_lossy(&out.stderr);
    let is_key = |l: &&str| l.len() == 39 && l.matches('-').count() == 7;
    let key = text.lines().map(str::trim).find(is_key).unwrap_or_else(|| panic!("{text}")).to_string();
    let state = fs::read_to_string(w.root.join("state").join("share.json")).unwrap();
    let port = serde_json::from_str::<Value>(&state).unwrap()["port"].to_string();
    (key, format!("127.0.0.1:{port}"))
}

fn connect(w: &World, address: &str, key: &str) -> Child {
    let mut command = w.command("far", &["connect", address]);
    command.env("SESSIONHERD_NO_BROWSER", "1").env("SESSIONHERD_UI_SECS", "3");
    let mut child =
        command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
    writeln!(child.stdin.take().unwrap(), "{key}").unwrap();
    child
}

fn far_page(mut server: Child) -> Page {
    let mut lines = BufReader::new(server.stdout.take().unwrap()).lines();
    let url = lines.find_map(|l| Some(l.ok()?.trim().strip_prefix("http://127.0.0.1:")?.to_string()));
    let url = url.expect("an address");
    let (port, code) = url.split_once("/#").unwrap();
    std::thread::spawn(move || lines.for_each(drop));
    Page { server, port: port.parse().unwrap(), token: String::new(), code: code.into() }
}

#[test]
fn another_computer_gets_in_with_the_key_only() {
    let w = World::new("share");
    let _off = Shared(&w);
    let (key, address) = share(&w, &["share"]);
    assert_eq!(share(&w, &["share"]), (key.clone(), address.clone()), "the same one goes on");

    let other = key
        .chars()
        .map(|c| {
            if c == '7' {
                '8'
            } else if c == '-' {
                c
            } else {
                '7'
            }
        })
        .collect::<String>();
    let out = connect(&w, &address, &other).wait_with_output().unwrap();
    let text = String::from_utf8_lossy(&out.stderr);
    assert!(!out.status.success() && out.stdout.is_empty() && text.contains("key is wrong"), "{text}");

    // Neither a browser nor somebody who knows how the page works gets an answer without the tunnel.
    for hello in ["GET / HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n", "\0\u{4}pass", "\0\0"] {
        let mut s = TcpStream::connect(&address).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(9))).unwrap();
        s.write_all(hello.as_bytes()).unwrap();
        let mut answer = Vec::new();
        let _ = s.read_to_end(&mut answer);
        assert!(answer.is_empty(), "{hello:?}");
    }

    let mut page = far_page(connect(&w, &address, &key.to_lowercase()));
    // It goes on without the terminal, and ends when nobody has the page open.
    until("connect gives the terminal back", || page.server.try_wait().unwrap().is_some());
    assert_eq!(page.raw("GET /data?keys", &page.headers(), "").0, 403, "before the code");
    page.enter();
    assert_eq!(page.raw("POST /enter", &page.headers(), &page.code).0, 403, "the code works once");
    let first = page.connect("GET /events", &page.headers(), "");
    let line = BufReader::new(first).lines().map(|l| l.unwrap()).find(|l| l.starts_with('{')).unwrap();
    let state: Value = serde_json::from_str(&line).unwrap();
    assert!(state["host"].is_string() && state["sessions"].is_array(), "{state}");
    // More than one piece in both directions.
    let long = "x".repeat(200_000);
    let kept = page.ask("POST /file?name=long.txt&id=1", json!(long));
    assert_eq!(fs::metadata(kept["path"].as_str().unwrap()).unwrap().len(), 200_002);
    let script = page.raw("GET /app.js", &page.headers(), "").1;
    assert!(
        script.len() > 100_000 && script.ends_with(include_str!("../src/web/app.js")),
        "{}",
        script.len()
    );
    assert!(page.ask("POST /do", json!({"do": "update"}))["error"].is_string());
    // Another website in the browser over there.
    let evil = format!("{}Origin: http://localhost:3000\r\n", page.headers());
    assert_eq!(page.raw("POST /do", &evil, "{}").0, 403);

    // One that an older sherd left running is replaced, with the same key.
    let file = w.root.join("state").join("share.json");
    let mut old: Value = serde_json::from_str(&fs::read_to_string(&file).unwrap()).unwrap();
    let pid = old["pid"].clone();
    old.as_object_mut().unwrap().remove("version");
    fs::write(&file, old.to_string()).unwrap();
    assert_eq!(share(&w, &["share"]).0, key);
    let now: Value = serde_json::from_str(&fs::read_to_string(&file).unwrap()).unwrap();
    assert!(now["pid"] != pid && now["version"].is_string(), "{now}");

    // A new key ends what the old one opened.
    let (new, address) = share(&w, &["share", "new-key"]);
    assert_ne!(new, key);
    assert!(!connect(&w, &address, &key).wait().unwrap().success(), "the old key");
    let mut last = far_page(connect(&w, &address, &new));
    last.enter();
    let (_, text) = w.sherd(&["share", "off"]);
    assert!(text.contains("No longer shared"), "{text}");
    assert!(TcpStream::connect(&address).is_err());
    // Looking counts as using it, so not too often.
    let gone = (0..4).any(|_| {
        sleep(Duration::from_secs(5));
        TcpStream::connect(("127.0.0.1", last.port)).is_err()
    });
    assert!(gone, "the near end goes on without a page");
    let log = fs::read_to_string(w.root.join("state").join("share.log")).unwrap();
    assert!(log.contains("wrong key") && log.contains("opened the page") && !log.contains(&key), "{log}");
}

#[test]
fn the_page_takes_files() {
    let mut w = World::new("page-files");
    start_quick(&mut w, "a");
    let mut page = Page::new(&w);
    let big = "x".repeat(300_000);
    let post = "POST /file?name=..%2Fshot%20%C3%B6.png";
    // Without the token not even a small one, and a large one is not read at all.
    let host = format!("Host: 127.0.0.1:{}\r\n", page.port);
    assert_eq!(page.raw(post, &host, "x").0, 403);
    assert!(!w.root.join("state").join("files").exists());
    page.enter();
    let (code, text) = page.raw(post, &page.headers(), &big);
    assert_eq!(code, 200);
    let answer: Value = serde_json::from_str(&text).unwrap();
    let path = answer["path"].as_str().unwrap();
    assert!(path.ends_with("/shot ö.png") && Path::new(path).starts_with(w.root.join("state").join("files")));
    assert_eq!(fs::read_to_string(path).unwrap(), big);

    // The same content is kept once.
    let named = "POST /file?name=a.txt&id=0123456789abcdef";
    assert_eq!(page.raw(named, &page.headers(), "x"), page.raw(named, &page.headers(), "x"));
    assert_eq!(fs::read_dir(w.root.join("state").join("files")).unwrap().count(), 2);

    // A file that is on the computer is not copied.
    let own = w.root.join("my work; ö").join("plan ü.md");
    fs::write(&own, "plan").unwrap();
    let at = fs::metadata(&own).unwrap().modified().unwrap().duration_since(std::time::UNIX_EPOCH).unwrap();
    let mut known = json!({"name": "plan ü.md", "size": 4, "at": at.as_millis() as u64});
    let found = page.ask("POST /find-file", known.clone());
    assert_eq!(fs::canonicalize(found["path"].as_str().unwrap()).unwrap(), fs::canonicalize(&own).unwrap());
    known["size"] = json!(5);
    assert!(page.ask("POST /find-file", known)["path"].is_null());

    // It reaches Claude Code in one piece.
    let _open = page.connect("GET /events", &page.headers(), "");
    let tab = w.session()["tab"].as_str().unwrap().to_string();
    let message = format!("look at this\n@\"{path}\"");
    page.run(json!({"do": "send", "tabs": [tab], "message": message, "now": true}));
    w.ready("a", 2);
    assert_eq!(w.launches("a")[1].last().unwrap(), &message);
}

#[test]
fn only_the_page_that_was_opened_gets_in() {
    let w = World::new("page-door");
    let mut page = Page::new(&w);
    let host = format!("Host: 127.0.0.1:{}\r\n", page.port);
    assert_eq!(page.raw("GET /", &host, "").0, 200, "nothing secret is in the page itself");
    for request in ["GET /events", "GET /data?keys", "POST /do"] {
        assert_eq!(page.raw(request, &host, "").0, 403, "{request}");
    }
    assert_eq!(page.raw("POST /enter", &host, &"0".repeat(64)).0, 403);
    page.enter();
    assert_eq!(page.raw("POST /enter", &host, &page.code).0, 403, "the address works once");
    let with = page.headers();
    assert_eq!(page.raw("GET /data?keys", &with, "").0, 200);
    let evil = with.clone() + "Origin: https://evil.example\r\n";
    assert_eq!(page.raw("GET /data?keys", &evil, "").0, 403);
    let renamed = with.replace("127.0.0.1", "evil.example");
    assert_eq!(page.raw("GET /data?keys", &renamed, "").0, 403);
    assert_eq!(page.raw("GET /../../secret", &with, "").0, 404);
}

#[test]
fn the_page_shows_and_changes_sessions() {
    let mut w = World::new("page");
    w.start("a", &["run", "--model", "opus"]);
    w.ready("a", 1);
    w.tell("a", "prompt Build <b>it</b>");
    w.tell("a", "stop Done. Shall I deploy?");
    let mut page = Page::new(&w);
    page.enter();

    let mut events = BufReader::new(page.connect("GET /events", &page.headers(), ""));
    let mut next = || loop {
        let mut line = String::new();
        assert!(events.read_line(&mut line).unwrap() > 0, "the stream ended");
        if let Ok(state) = serde_json::from_str::<Value>(&line) {
            return state;
        }
    };
    let state = next();
    let session = &state["sessions"][0];
    assert_eq!((session["group"].as_str(), session["model"].as_str()), (Some("needs"), Some("opus")));
    assert_eq!(session["message"], "Done. Shall I deploy?");

    let tab = session["tab"].clone();
    let note = page.run(json!({"do": "send", "tabs": [tab], "message": "No, wait"}));
    assert!(note.contains("getting your message now"), "{note}");
    w.ready("a", 2);
    assert!(w.launches("a")[1].iter().any(|a| a == "No, wait"));
    // The change arrives by itself.
    while next()["sessions"][0]["group"] != "open" {}

    let gone = page.ask("POST /do", json!({"do": "send", "tabs": ["nobody"]}));
    assert!(gone["error"].as_str().unwrap().contains("closed"), "{gone}");
    let strange = page.ask("POST /do", json!({"do": "format"}));
    assert!(strange["error"].is_string());

    // Without a page there is nothing to do.
    drop(events);
    until("the end of the server", || page.server.try_wait().unwrap().is_some());
}

/// Keys need the keyring of the system on macOS and Linux; tests use plain files there.
#[test]
fn the_page_never_tells_a_key() {
    let w = World::new("page-keys");
    fs::create_dir_all(w.root.join("state").join("bin")).unwrap();
    let program = format!("sherd{}", std::env::consts::EXE_SUFFIX);
    fs::copy(SHERD, w.root.join("state").join("bin").join(program)).unwrap();
    let mut page = Page::new(&w);
    page.enter();
    let _open = page.connect("GET /events", &page.headers(), "");
    page.run(json!({"do": "save-key", "name": "SHOP_KEY", "value": "made-up-1234567"}));
    page.run(json!({"do": "add-account", "name": "work", "apiKey": true}));
    page.run(json!({"do": "pays", "account": "work", "how": "api-key", "key": "SHOP_KEY"}));
    let folder = w.root.join("my work; ö");
    page.run(json!({"do": "use", "account": "work", "folder": folder}));

    let accounts = page.ask("GET /data?accounts", Value::Null);
    let work = &accounts["accounts"][1];
    assert_eq!((work["name"].as_str(), work["key"].as_str()), (Some("work"), Some("SHOP_KEY")));
    assert_eq!(work["folders"].as_array().unwrap().len(), 1);
    let keys = page.ask("GET /data?keys", Value::Null);
    assert_eq!(keys["keys"][0]["places"][0]["name"], "account work");
    assert!(!(accounts.to_string() + &keys.to_string()).contains("made-up"));

    page.run(json!({"do": "disallow", "name": "SHOP_KEY", "project": "account:work"}));
    page.run(json!({"do": "remove-key", "name": "SHOP_KEY"}));
    assert_eq!(page.ask("GET /data?keys", Value::Null)["keys"], json!([]));
    let outside = page.ask("POST /do", json!({"do": "remove-key", "name": r"..\..\x"}));
    assert!(outside["error"].is_string());
    page.run(json!({"do": "keep", "days": 365}));
    page.run(json!({"do": "remove-account", "name": "work"}));
    assert!(page.ask("GET /data?history", Value::Null)["options"].is_array());
    assert!(page.ask("GET /data?usage", Value::Null).is_array());
}

/// A permission prompt as Claude Code reports it. Its hook stays open until somebody answers.
fn permit(w: &World, fake: &str, tool: &str, input: Value) {
    let always = json!([{"type": "addRules", "rules": [{"toolName": tool}], "behavior": "allow"}]);
    let event = json!({"tool_name": tool, "tool_input": input, "permission_suggestions": always});
    w.tell(fake, &format!("permit {event}"));
}

/// The open prompt of the only session, once the page would show it.
fn open_ask(w: &World) -> Value {
    let dir = w.root.join("state").join("asks");
    let find =
        || fs::read_dir(&dir).ok()?.flatten().find(|e| e.path().extension().is_some_and(|x| x == "json"));
    until("the prompt", || {
        find().is_some_and(|e| fs::read_to_string(e.path()).is_ok_and(|t| t.trim_end().ends_with('}')))
    });
    serde_json::from_str(&fs::read_to_string(find().unwrap().path()).unwrap()).unwrap()
}

#[test]
fn prompts_are_answered_from_the_page() {
    let mut w = World::new("page-asks");
    w.start("a", &["run"]);
    w.ready("a", 1);
    w.tell("a", "prompt Build it");
    let mut page = Page::new(&w);
    page.enter();
    let _open = page.connect("GET /events", &page.headers(), "");

    permit(&w, "a", "Bash", json!({"command": "make"}));
    let id = open_ask(&w)["id"].clone();
    until("the session waits", || w.session()["status"] == "waiting");
    page.run(json!({"do": "answer", "id": id, "allow": true, "always": true, "mode": "auto"}));
    until("the answer", || w.log("a").contains("hook PermissionRequest"));
    let log = w.log("a");
    assert!(log.contains(r#""behavior":"allow","updatedInput":{"command":"make"}"#), "{log}");
    assert!(
        log.contains(r#""type":"addRules""#)
            && log.contains(r#"{"type":"setMode","mode":"auto","destination":"session"}"#)
    );
    assert_eq!(w.session()["status"], "working");
    let late = page.ask("POST /do", json!({"do": "answer", "id": id, "allow": true}));
    assert!(late["error"].as_str().unwrap().contains("already"));

    let input = json!({"questions": [{"question": "Tea?", "options": [{"label": "Yes"}]}]});
    permit(&w, "a", "AskUserQuestion", input);
    let id = open_ask(&w)["id"].clone();
    let empty = page.ask("POST /do", json!({"do": "answer", "id": id, "allow": true}));
    assert!(empty["error"].as_str().unwrap().contains("Tea?"), "{empty}");
    page.run(json!({"do": "answer", "id": id, "allow": true, "answers": {"Tea?": "Yes"}}));
    until("the choice", || w.log("a").contains(r#""answers":{"Tea?":"Yes"}"#));

    // Whoever goes on in the terminal has answered it there.
    permit(&w, "a", "Bash", json!({"command": "ls"}));
    open_ask(&w);
    sleep(Duration::from_millis(2200));
    w.tell("a", "stop Done.");
    until("the hook to end", || fs::read_dir(w.root.join("state").join("asks")).unwrap().count() == 0);
    assert!(!w.log("a").contains(r#"{"command":"ls"}"#));
}

#[test]
fn the_page_steers_sessions() {
    let mut w = World::new("page-steer");
    w.start("a", &["run", "--permission-mode", "plan"]);
    w.ready("a", 1);
    w.tell("a", "prompt Build it");
    let mut page = Page::new(&w);
    page.enter();
    let _open = page.connect("GET /events", &page.headers(), "");
    let tab = w.session()["tab"].clone();

    let wrong = page.ask("POST /do", json!({"do": "send", "tabs": [tab], "mode": "yolo"}));
    assert!(wrong["error"].as_str().unwrap().contains("yolo"));

    // A message for later can be taken back, or sent at once.
    page.run(json!({"do": "send", "tabs": [tab], "message": "Not this", "now": true}));
    page.run(json!({"do": "unsend", "tab": tab}));
    page.run(json!({"do": "send", "tabs": [tab], "message": "And test it", "mode": "auto", "now": true}));
    sleep(Duration::from_millis(700));
    assert_eq!(w.launches("a").len(), 1, "it is still working");
    page.run(json!({"do": "send", "tabs": [tab], "stop": true, "now": true}));
    w.ready("a", 2);
    let args = w.launches("a")[1].clone();
    assert!(has(&args, ["--permission-mode", "auto"]) && has(&args, ["--", "And test it"]), "{args:?}");
    assert!(!w.log("a").contains("Not this"));

    // What was said, from the file Claude Code keeps.
    let id = w.session()["session_id"].as_str().unwrap().to_string();
    conversation(&w, &id, &[json!({"type": "user", "message": {"content": "Build it"}})]);
    let chat = page.ask(&format!("GET /data?chat={}", tab.as_str().unwrap()), Value::Null);
    assert_eq!(chat["items"][1]["text"], "Build it", "{chat}");
    for other in ["../../x", "deadbeef", ""] {
        let chat = page.ask(&format!("GET /data?chat={other}"), Value::Null);
        assert_eq!(chat["items"], json!([]), "{other}");
    }

    page.run(json!({"do": "close", "tabs": [tab]}));
    until("the session to close", || w.sessions().iter().all(|s| s["state"] != "running"));
}

/// Starts a session from a shell, as a terminal does, which then waits for the user or runs `then`.
fn start_in_shell(w: &mut World, fake: &str, then: &str) {
    let like = w.command(fake, &[]);
    let mut c;
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        c = Command::new("powershell.exe");
        let run = format!("& '{SHERD}' run; {then}");
        // A console of its own that nobody sees. Without one the shell would end with its input.
        c.args(["-NoLogo", "-NoProfile", "-NoExit", "-Command", &run]).creation_flags(0x0800_0000);
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        c = Command::new("sh");
        c.args(["-c", &format!("'{SHERD}' run; {then}\nread x")]);
        unsafe {
            c.pre_exec(|| {
                libc::setsid();
                Ok(())
            })
        };
    }
    for (name, value) in like.get_envs() {
        match value {
            Some(value) => c.env(name, value),
            None => c.env_remove(name),
        };
    }
    c.current_dir(like.get_current_dir().unwrap()).stdin(Stdio::piped()).stdout(Stdio::null());
    w.started.push(c.spawn().unwrap());
}

#[test]
fn closing_a_session_closes_its_tab() {
    let mut w = World::new("page-tab");
    start_in_shell(&mut w, "a", "");
    w.ready("a", 1);
    start_in_shell(
        &mut w,
        "b",
        if cfg!(windows) { "[Threading.Thread]::Sleep(900); ping -n 15 127.0.0.1" } else { "sleep 15" },
    );
    w.ready("b", 1);
    let mut page = Page::new(&w);
    page.enter();
    let _open = page.connect("GET /events", &page.headers(), "");
    let tabs: Vec<Value> = records(&w.root).iter().map(|r| r["tab"].clone()).collect();
    page.run(json!({"do": "close", "tabs": tabs}));

    let mut code = None;
    until("the tab to close", || {
        code = w.started[0].try_wait().unwrap();
        code.is_some()
    });
    if cfg!(windows) {
        assert!(code.unwrap().success(), "a terminal would keep the tab");
    }
    sleep(Duration::from_secs(1));
    assert!(w.started[1].try_wait().unwrap().is_none(), "something else was running there");
}

#[test]
fn a_tab_of_an_older_version_is_opened_again() {
    let mut w = World::new("page-renew");
    start_in_shell(&mut w, "a", "");
    w.ready("a", 1);
    w.tell("a", "prompt long job");
    let old = w.session();
    let mut page = Page::new(&w);
    page.enter();
    let _open = page.connect("GET /events", &page.headers(), "");
    page.run(json!({"do": "send", "tabs": [old["tab"]], "message": "and then this", "now": true}));
    page.run(json!({"do": "renew", "tabs": [old["tab"]], "carryOn": true, "mode": "plan"}));

    // There is no terminal here that could open it.
    let all = records(&w.root);
    assert_eq!(all.len(), 1);
    let new = &all[0];
    assert_ne!(new["tab"], old["tab"]);
    for same in ["session_id", "cwd"] {
        assert_eq!(new[same], old[same], "{same}");
    }
    assert_eq!(new["permission_mode"], "plan");
    sleep(Duration::from_secs(1));
    assert!(w.started[0].try_wait().unwrap().is_none(), "the new tab is not there yet");
    w.start("b", &["resume", new["tab"].as_str().unwrap(), "--continue"]);
    w.ready("b", 1);
    let args = &w.launches("b")[0];
    assert!(args.last().unwrap().ends_with("and then this") && args.last().unwrap().len() > 20, "{args:?}");
    until("the old tab to close", || w.started[0].try_wait().unwrap().is_some());
}

#[test]
fn the_page_does_not_need_its_terminal() {
    let w = World::new("page-apart");
    let mut command = w.command("cli", &["ui", "--background", "--address"]);
    command.env("SESSIONHERD_NO_BROWSER", "1").env("SESSIONHERD_UI_SECS", "1");
    let mut server = command.stdout(Stdio::piped()).spawn().unwrap();
    let lines: Vec<String> =
        BufReader::new(server.stdout.take().unwrap()).lines().map_while(Result::ok).collect();
    assert_eq!(lines.last().unwrap(), "ready", "it closes what it was started with: {lines:?}");
    let url = lines.iter().find_map(|l| l.trim().strip_prefix("http://127.0.0.1:")).unwrap();
    let (port, code) = url.split_once("/#").unwrap();
    let mut page = Page { server, port: port.parse().unwrap(), token: String::new(), code: code.into() };
    page.enter();
    let open = page.connect("GET /events", &page.headers(), "");
    sleep(Duration::from_millis(1500));
    assert!(page.server.try_wait().unwrap().is_none(), "somebody has it open");
    drop(open);
    until("the end", || page.server.try_wait().unwrap().is_some());

    // The command itself is done at once.
    let mut command = w.command("cli", &["ui"]);
    command.env("SESSIONHERD_NO_BROWSER", "1").env("SESSIONHERD_UI_SECS", "0");
    let out = command.output().unwrap();
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success() && text.contains("open in your browser"), "{text}");
    assert!(!text.contains("http://"), "no terminal, so nobody who should see it: {text}");
}

#[test]
fn sessions_are_renamed_without_a_restart() {
    let mut w = World::new("rename");
    let id = |n: u32| format!("0615f301-e61e-4ae1-aace-00000000001{n}");
    conversation(&w, &id(1), &[json!({"customTitle": "Older"})]);
    sleep(Duration::from_millis(50));
    conversation(&w, &id(2), &[json!({"customTitle": "Newer"})]);
    let names = |w: &World| w.sessions().iter().map(|s| s["name"].clone()).collect::<Vec<_>>();
    assert_eq!(names(&w), ["Newer", "Older"]);
    let mut page = Page::new(&w);
    page.enter();
    let mut events = BufReader::new(page.connect("GET /events", &page.headers(), ""));
    let mut first = String::new();
    while !first.starts_with('{') {
        first.clear();
        assert!(events.read_line(&mut first).unwrap() > 0);
    }
    let (code, text) = w.sherd(&["rename", "older", "Shop", "\"two\""]);
    assert_eq!((code, text.contains("Renamed to Shop \"two\"")), (0, true), "{text}");
    assert_eq!(names(&w), ["Newer", "Shop \"two\""], "it keeps its place");
    // The page had read the conversation before.
    until("the page shows it", || {
        let mut line = String::new();
        events.read_line(&mut line).unwrap() > 0 && line.contains(r#"Shop \"two\""#)
    });
    assert_ne!(w.sherd(&["rename", "nobody", "x"]).0, 0);
    let empty = page.ask("POST /do", json!({"do": "rename", "tab": id(1), "name": " \n "}));
    assert!(empty["error"].is_string());

    // An open one, whose claude goes on telling its old name.
    let tab = records_after_start(&mut w, &id(2));
    let session = w.sessions().into_iter().find(|s| s["state"] == "running").unwrap();
    let pid = records(&w.root)[0]["claude_pid"].as_u64().unwrap();
    let file = w.root.join("claude").join("sessions").join(format!("{pid}.json"));
    let tells = |w: &World, name: &str| {
        w.live(&session, pid, "idle", 0);
        let mut live: Value = serde_json::from_str(&fs::read_to_string(&file).unwrap()).unwrap();
        live["name"] = name.into();
        fs::write(&file, live.to_string()).unwrap();
    };
    let shown = |w: &World| {
        let all = w.sessions();
        all.iter().find(|s| s["state"] == "running").unwrap()["name"].clone()
    };
    tells(&w, "Newer");
    page.run(json!({"do": "rename", "tab": tab, "name": "Second"}));
    page.run(json!({"do": "rename", "tab": tab, "name": "Third"}));
    sleep(Duration::from_secs(2));
    assert_eq!(shown(&w), "Third");
    assert_eq!(w.launches("a").len(), 1, "nothing restarts");
    tells(&w, "From the terminal");
    until("a later name counts", || shown(&w) == "From the terminal");
}

fn records_after_start(w: &mut World, id: &str) -> String {
    w.start("a", &["run", "--resume", id]);
    w.ready("a", 1);
    records(&w.root)[0]["tab"].as_str().unwrap().to_string()
}

#[test]
fn a_conversation_is_found_when_claude_names_the_wrong_file() {
    let mut w = World::new("moved");
    w.start("a", &["run"]);
    w.ready("a", 1);
    w.tell("a", "prompt go");
    w.tell("a", "stop Done.");
    let r = records(&w.root).remove(0);
    let (tab, id) = (r["tab"].as_str().unwrap().to_string(), r["session_id"].as_str().unwrap().to_string());
    conversation(
        &w,
        &id,
        &[json!({"type": "assistant", "message": {"content": [{"type": "text", "text": "Here"}]}})],
    );
    let path = w.root.join("state").join("tabs").join(format!("{tab}.json"));
    let wrong = w.root.join("claude").join("projects").join("elsewhere").join(format!("{id}.jsonl"));
    let mislead = || {
        let mut r: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        r["transcript"] = wrong.to_string_lossy().into();
        fs::write(&path, r.to_string()).unwrap();
    };
    mislead();
    let mut page = Page::new(&w);
    page.enter();
    let chat = page.ask(&format!("GET /data?chat={tab}"), Value::Null);
    assert_eq!(chat["items"][1]["text"], "Here", "{chat}");

    page.run(json!({"do": "send", "tabs": [tab], "message": "go on", "now": true}));
    w.ready("a", 2);
    assert_eq!(w.launches("a")[1][..2], ["--resume".to_string(), id], "the conversation goes on");

    mislead();
    w.tell("a", "stop Done.");
    let noted = records(&w.root)[0]["transcript"].as_str().unwrap().to_string();
    assert!(Path::new(&noted).is_file(), "the next event repairs it: {noted}");
}

#[test]
fn the_page_knows_the_model_and_effort_of_every_session() {
    let mut w = World::new("used");
    w.start("a", &["run"]);
    w.ready("a", 1);
    w.tell("a", "prompt go");
    let id = records(&w.root)[0]["session_id"].as_str().unwrap().to_string();
    let answer = |model: &str| json!({"type": "assistant", "effort": "xhigh", "message": {"model": model, "content": []}});
    conversation(&w, &id, &[answer("claude-opus-5-6"), answer("<synthetic>")]);
    let mut page = Page::new(&w);
    page.enter();
    let mut events = BufReader::new(page.connect("GET /events", &page.headers(), ""));
    let mut shows = |model: &str, effort: &str| {
        until(model, || {
            let mut line = String::new();
            events.read_line(&mut line).unwrap();
            let state: Value = serde_json::from_str(&line).unwrap_or_default();
            let s = &state["sessions"][0];
            s["model"] == model && s["effort"] == effort
        });
    };
    shows("claude-opus-5-6", "xhigh");

    // The status line knows it before the next answer.
    let mut line =
        w.command("cli", &["statusline"]).stdin(Stdio::piped()).stdout(Stdio::null()).spawn().unwrap();
    let input = json!({"session_id": id, "model": {"id": "claude-sonnet-5-6"}, "effort": {"level": "low"}});
    line.stdin.take().unwrap().write_all(input.to_string().as_bytes()).unwrap();
    line.wait().unwrap();
    shows("claude-sonnet-5-6", "low");
}

fn seconds_from_now(s: u64) -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs() + s
}

/// Starts a session that follows up on its own after a moment.
fn start_quick(w: &mut World, fake: &str) {
    let mut c = w.command(fake, &["run"]);
    c.env("SESSIONHERD_SETTLED_MS", "300").env("SESSIONHERD_GRACE_MS", "100").env_remove("CLAUDE_CONFIG_DIR");
    let child = c.stdout(Stdio::null()).spawn().unwrap();
    w.started.push(child);
    w.ready(fake, 1);
}

fn at_limit(w: &World, value: Value) {
    let file = w.root.join("state").join("config.json");
    let mut config: Value = serde_json::from_str(&fs::read_to_string(&file).unwrap()).unwrap();
    config["at_limit"] = value;
    fs::write(file, config.to_string()).unwrap();
}

#[test]
fn a_session_goes_on_after_the_reset_if_the_user_chose_that() {
    let mut w = World::new("reset");
    start_quick(&mut w, "a");
    w.tell("a", "prompt long job");
    let until_then = seconds_from_now(4);
    w.tell("a", &format!("limit {until_then}"));
    assert_eq!(w.session()["limit"]["until"], until_then);
    // Nobody has chosen anything: it stays, also after the reset.
    sleep(Duration::from_secs(6));
    assert_eq!(w.launches("a").len(), 1);
    at_limit(&w, json!({"do": "continue"}));
    w.ready("a", 2);
    let last = w.launches("a").pop().unwrap();
    assert!(
        last.contains(&"--resume".into()) && last.last().unwrap().contains("continue the unfinished work")
    );
    assert!(w.session()["limit"].is_null());
    sleep(Duration::from_secs(2));
    assert_eq!(w.launches("a").len(), 2, "once is enough");
}

#[test]
fn another_account_goes_on_with_the_conversation() {
    let mut w = World::new("switch");
    let home = w.root.join("home");
    let two = home.join(".claude-two");
    for (dir, about) in
        [(home.join(".claude"), home.join(".claude.json")), (two.clone(), two.join(".claude.json"))]
    {
        fs::create_dir_all(&dir).unwrap();
        fs::write(about, json!({"oauthAccount": {"emailAddress": "me@example.com"}}).to_string()).unwrap();
    }
    // As the session sees it: the temporary folder of a Mac is a link. The folder above is trusted.
    let root = if cfg!(windows) { w.root.clone() } else { fs::canonicalize(&w.root).unwrap() };
    let cwd = root.to_string_lossy().into_owned();
    let trusted = json!({"oauthAccount": {}, "projects": {cwd.clone(): {"hasTrustDialogAccepted": true}}});
    fs::write(home.join(".claude.json"), trusted.to_string()).unwrap();
    let config = json!({
        "check_updates": false,
        "accounts": {"two": {"dir": two, "projects": [], "pays": "subscription"}},
        "at_limit": {"do": "switch", "accounts": ["default", "two"]},
    });
    fs::write(w.root.join("state").join("config.json"), config.to_string()).unwrap();
    // A file in the way: it cannot be copied. The session stays, and does not try again and again.
    fs::write(two.join("projects"), "").unwrap();
    start_quick(&mut w, "b");
    w.tell("b", "prompt long job");
    w.tell("b", &format!("limit {}", seconds_from_now(3600)));
    w.ready("b", 2);
    sleep(Duration::from_secs(4));
    assert_eq!(w.launches("b").len(), 2);
    assert!(!w.session()["limit"].is_null() && w.log("b").matches("config default").count() == 2);
    w.order("b", "exit");
    until("it is gone", || records(&w.root).is_empty());
    fs::remove_file(two.join("projects")).unwrap();
    fs::remove_dir_all(w.root.join("state").join("reached")).unwrap();
    start_quick(&mut w, "a");
    w.tell("a", "prompt long job");
    let id = w.session()["session_id"].as_str().unwrap().to_string();
    let history = home.join(".claude").join("file-history").join(&id);
    fs::create_dir_all(&history).unwrap();
    fs::write(history.join("x@v1"), "before").unwrap();
    w.tell("a", &format!("limit {}", seconds_from_now(3600)));
    w.ready("a", 2);
    let configs: Vec<String> =
        w.log("a").lines().filter_map(|l| l.strip_prefix("config ")).map(String::from).collect();
    assert!(configs[0] == "default" && configs[1].ends_with(".claude-two"), "{configs:?}");
    assert_eq!(w.log("a").matches("no account dialog").count(), 1);
    assert!(has(&w.launches("a")[1], ["--resume", &id]));
    let copy = two.join("projects").join("fake-project").join(format!("{id}.jsonl"));
    assert!(
        copy.is_file() && home.join(".claude/projects/fake-project").join(format!("{id}.jsonl")).is_file()
    );
    assert_eq!(fs::read_to_string(two.join("file-history").join(&id).join("x@v1")).unwrap(), "before");
    let known: Value = serde_json::from_str(&fs::read_to_string(two.join(".claude.json")).unwrap()).unwrap();
    assert_eq!(known["projects"][&cwd]["hasTrustDialogAccepted"], true);
    assert_eq!(known["oauthAccount"]["emailAddress"], "me@example.com", "its login stays its own");

    // Now both have reached it: nothing is left but to wait, and no going back and forth.
    w.tell("a", &format!("limit {}", seconds_from_now(3600)));
    sleep(Duration::from_secs(3));
    assert_eq!(w.launches("a").len(), 2);
    assert_eq!(w.sessions().len(), 1);
}

#[test]
fn tasks_are_done_one_after_the_other_until_a_question() {
    let mut w = World::new("tasks");
    start_quick(&mut w, "a");
    w.tell("a", "prompt first");
    let tab = w.session()["tab"].as_str().unwrap().to_string();
    for text in ["second", "third"] {
        let (code, out) = w.sherd(&["task", "my work; ö", text]);
        assert_eq!(code, 0, "{out}");
    }
    sleep(Duration::from_secs(4));
    assert_eq!(w.launches("a").len(), 1, "it is still working");
    w.tell("a", "stop Which one do you want?");
    sleep(Duration::from_secs(4));
    assert_eq!(w.launches("a").len(), 1, "a question is for the user");
    w.tell("a", "prompt the blue one");
    w.tell("a", "stop Done.");
    // The stand-in is done with a message at once.
    w.ready("a", 3);
    let said: Vec<String> = w.launches("a").iter().skip(1).map(|a| a.last().unwrap().clone()).collect();
    assert_eq!(said, ["second", "third"]);
    let list = |name: &str| w.root.join("state").join("tasks").join(format!("{name}.json"));
    assert!(!list(&tab).exists());

    // Changed in its place.
    w.tell("a", "prompt more");
    assert_eq!(w.sherd(&["task", "my work; ö", "typo"]).0, 0);
    let mut page = Page::new(&w);
    page.enter();
    let _open = page.connect("GET /events", &page.headers(), "");
    let id = json_of(&list(&tab))[0]["id"].clone();
    page.run(json!({"do": "edit-task", "tab": tab, "id": id, "text": "fixed"}));
    assert_eq!(json_of(&list(&tab))[0]["text"], "fixed");
    page.run(json!({"do": "place-task", "tab": tab, "id": id, "to": null}));

    // Stopping it is not the same as being done, and closing it does not lose the list.
    w.tell("a", "prompt a mistake");
    assert_eq!(w.sherd(&["task", "my work; ö", "fourth"]).0, 0);
    page.run(json!({"do": "send", "tabs": [tab], "stop": true, "now": true}));
    w.ready("a", 4);
    sleep(Duration::from_secs(4));
    assert_eq!(w.launches("a").len(), 4);
    let id = w.session()["session_id"].as_str().unwrap().to_string();
    w.order("a", "exit");
    until("the list is kept", || list(&id).exists());
}

#[test]
fn a_working_session_is_told_a_message_after_its_step() {
    let mut w = World::new("steer");
    start_quick(&mut w, "a");
    w.tell("a", "prompt long job");
    let tab = w.session()["tab"].clone();
    let mut page = Page::new(&w);
    page.enter();
    let _open = page.connect("GET /events", &page.headers(), "");
    let send = |job: Value| {
        let mut all = json!({"do": "send", "tabs": [tab], "now": true});
        all.as_object_mut().unwrap().extend(job.as_object().unwrap().clone());
        page.run(all)
    };
    let command = w.root.join("state").join("commands").join(format!("{}.json", tab.as_str().unwrap()));
    let told = || w.log("a").lines().filter(|l| l.starts_with("hook PostToolUse")).count();
    w.tell("a", "edit x.rs");
    assert_eq!(told(), 0);

    send(json!({"message": "use @\"/x/plan b.md\""}));
    w.tell("a", "edit x.rs");
    assert!(w.log("a").contains(r#"use @\"/x/plan b.md\""#), "{}", w.log("a"));
    assert!(!command.exists(), "nothing is left to restart for");
    w.tell("a", "edit x.rs");
    assert_eq!(told(), 1, "told once");
    // The file came from the user, others still need a yes.
    w.tell("a", r#"permit {"tool_name": "Read", "tool_input": {"file_path": "/x/plan b.md"}}"#);
    until("the file to be allowed", || w.log("a").contains(r#""behavior":"allow""#));

    // A change waits for the end, and so does a slash command.
    send(json!({"model": "opus", "message": "and this"}));
    w.tell("a", "edit x.rs");
    assert_eq!(told(), 2);
    assert_eq!(w.launches("a").len(), 1);
    send(json!({"message": "/compact"}));
    w.tell("a", "edit x.rs");
    assert_eq!(told(), 2);
    // It may be closed before it can say that it is done.
    w.order("a", "stop Done.");
    w.ready("a", 2);
    let last = w.launches("a").pop().unwrap();
    assert!(last.contains(&"opus".into()) && last.last().unwrap() == "/compact", "{last:?}");
}

#[test]
fn a_scheduled_prompt_or_a_loop_does_not_hold_a_message() {
    let mut w = World::new("scheduled");
    start_quick(&mut w, "a");
    w.tell("a", "prompt check it tonight");
    let tab = w.session()["tab"].clone();
    let mut page = Page::new(&w);
    page.enter();
    let _open = page.connect("GET /events", &page.headers(), "");
    let late = 4_000_000_000_000u64;
    w.tell("a", &format!(r#"scheduled [{{"id": "x", "next_fire_at": {late}}}]"#));
    page.run(json!({"do": "send", "tabs": [tab], "message": "yes", "now": true}));
    w.ready("a", 2);
    assert_eq!(w.launches("a")[1].last().unwrap(), "yes");
    assert!(!w.log("a").contains("ScheduleWakeup"), "nothing was lost");

    w.tell("a", &format!(r#"scheduled [{{"id": "y", "loop": true, "next_fire_at": {late}}}]"#));
    page.run(json!({"do": "send", "tabs": [tab], "message": "also this", "now": true}));
    w.ready("a", 3);
    assert_eq!(w.launches("a")[2].last().unwrap(), "also this");
    assert_eq!(w.log("a").matches("ScheduleWakeup").count(), 1, "Claude knows that its wakeup is gone");
}

#[test]
fn notes_stay_with_their_project() {
    let w = World::new("notes");
    let mut page = Page::new(&w);
    page.enter();
    let _open = page.connect("GET /events", &page.headers(), "");
    let project = w.root.join("my work; ö");
    fs::create_dir_all(project.join(".git")).unwrap();
    fs::create_dir_all(project.join("src")).unwrap();
    let file = w.root.join("state").join("notes.json");
    let notes = || {
        let all = json_of(&file);
        assert_eq!(all.as_object().unwrap().len(), 1, "one project: {all}");
        all.as_object().unwrap().values().next().unwrap()["notes"].as_array().unwrap().clone()
    };
    let texts = || notes().iter().map(|n| n["text"].as_str().unwrap().to_string()).collect::<Vec<_>>();
    page.run(json!({"do": "add-note", "folder": project, "text": " first\nline "}));
    page.run(json!({"do": "add-note", "folder": project.join("src"), "text": "second"}));
    assert_eq!(texts(), ["first\nline", "second"]);
    let id = notes()[1]["id"].clone();
    page.run(json!({"do": "place-note", "folder": project, "id": id, "to": 0}));
    page.run(json!({"do": "edit-note", "folder": project, "id": id, "text": "changed"}));
    assert_eq!(texts(), ["changed", "first\nline"]);
    page.run(json!({"do": "note-used", "folder": project, "id": id}));
    assert!(notes()[0]["used"].as_u64().unwrap() > 0);
    let empty = page.ask("POST /do", json!({"do": "add-note", "folder": project, "text": "  "}));
    assert!(empty["error"].is_string());
    page.run(json!({"do": "place-note", "folder": project, "id": id, "to": null}));
    assert_eq!(texts(), ["first\nline"]);

    // The language for speaking is kept with the other settings.
    page.run(json!({"do": "voice", "lang": "tr-TR"}));
    let config = json_of(&w.root.join("state").join("config.json"));
    assert_eq!(config["voice"], "tr-TR");
    assert!(page.ask("POST /do", json!({"do": "voice", "lang": "a b\"c"}))["error"].is_string());

    // Notes that cannot be read are not replaced.
    fs::write(&file, "{ broken").unwrap();
    assert!(
        page.ask("POST /do", json!({"do": "add-note", "folder": project, "text": "x"}))["error"].is_string()
    );
    assert_eq!(fs::read_to_string(&file).unwrap(), "{ broken");
}

#[test]
fn a_group_stands_for_its_sessions() {
    let mut w = World::new("groups");
    w.start("a", &["run"]);
    w.start("b", &["run"]);
    w.ready("a", 1);
    w.ready("b", 1);
    for fake in ["a", "b"] {
        w.tell(fake, "prompt x");
        w.tell(fake, "stop Done.");
    }
    let mut page = Page::new(&w);
    page.enter();
    let one = w.sessions()[0].clone();
    let session = one["session_id"].as_str().unwrap();
    assert!(page.run(json!({"do": "group", "sessions": [session], "name": "Client A"})).contains("Client A"));
    assert!(w.sherd(&["restart", "@nobody", "--yes"]).1.contains("no session"));
    let (code, text) = w.sherd(&["model", "opus", "@client a", "--yes"]);
    assert_eq!(code, 0, "{text}");
    until("one of them restarts", || w.launches("a").len() + w.launches("b").len() == 3);
    sleep(Duration::from_secs(1));
    assert_eq!(w.launches("a").len() + w.launches("b").len(), 3);
}

#[test]
fn the_page_searches_and_shows_changes() {
    let mut w = World::new("changes");
    let folder = w.root.join("my work; ö");
    let git = |args: &[&str]| {
        let mut c = Command::new("git");
        c.args(["-c", "user.name=x", "-c", "user.email=x@example.com", "-c", "core.autocrlf=false"]);
        assert!(c.args(args).current_dir(&folder).stdout(Stdio::null()).status().unwrap().success());
    };
    git(&["init", "-q"]);
    fs::write(folder.join("a.txt"), "one\ntwo\n").unwrap();
    git(&["add", "."]);
    git(&["commit", "-qm", "first"]);
    w.start("a", &["run"]);
    w.ready("a", 1);
    w.tell("a", "prompt x");
    fs::write(folder.join("a.txt"), "one\n2\n").unwrap();
    fs::write(folder.join("ünew.txt"), "hello\n").unwrap();
    let tab = w.session()["tab"].as_str().unwrap().to_string();
    let id = "11111111-2222-4333-8444-555555555555";
    let project = w.root.join("claude").join("projects").join("p");
    fs::create_dir_all(&project).unwrap();
    let said = json!({"type": "user", "cwd": folder, "timestamp": "2026-12-01T00:00:00.000Z",
                      "message": {"content": "The payment error is back & 100% sure"}});
    fs::write(project.join(format!("{id}.jsonl")), format!("{said}\n")).unwrap();
    let mut page = Page::new(&w);
    page.enter();
    // The page ends without somebody who looks at it.
    let _open = page.connect("GET /events", &page.headers(), "");
    let changes = page.ask(&format!("GET /data?changes={tab}"), Value::Null);
    let files = changes["files"].as_array().unwrap();
    assert_eq!(files.len(), 2, "{changes}");
    assert_eq!(
        (&files[0]["path"], &files[0]["added"], &files[0]["removed"]),
        (&json!("a.txt"), &json!(1), &json!(1))
    );
    assert_eq!(files[0]["lines"].as_array().unwrap()[1..], [json!(" one"), json!("-two"), json!("+2")]);
    assert_eq!((&files[1]["path"], &files[1]["lines"][0]), (&json!("ünew.txt"), &json!("+hello")));
    let found = page.ask("GET /data?find=ERROR%20100%25", Value::Null);
    assert_eq!(found["found"][0]["session"], id, "{found}");
    assert_eq!(found["found"][0]["hit"], "error");
}

#[test]
fn a_session_is_answered_by_another_provider_and_stays_with_it() {
    let mut w = World::new("provider");
    let work = w.root.join("my work; ö");
    let of = |w: &World, fake: &str, name: &str| {
        let all: Vec<String> = w
            .log(fake)
            .lines()
            .filter_map(|l| l.strip_prefix(&format!("{name} ")).map(String::from))
            .collect();
        all.last().cloned().unwrap_or_default()
    };
    let mut page = Page::new(&w);
    page.enter();
    let _open = page.connect("GET /events", &page.headers(), "");
    let new = json!({"do": "new", "folder": work, "last": false, "provider": "deepseek"});
    assert_eq!(page.ask("GET /data?providers", Value::Null)["deepseek"], "none");
    let refused = page.ask("POST /do", new.clone());
    assert!(refused["error"].as_str().unwrap().contains("DEEPSEEK_API_KEY"), "{refused}");
    let (code, text) = w.sherd(&["new", ".", "--with", "deepseek"]);
    assert!(code != 0 && text.contains("sherd new <folder> --with deepseek"), "{text}");
    assert_eq!(records(&w.root).len(), 0);

    // A key that is saved for something else is not used without the person.
    page.run(
        json!({"do": "save-key", "name": "DEEPSEEK_API_KEY", "value": "made-up-key", "projects": ["*"]}),
    );
    assert_eq!(page.ask("GET /data?providers", Value::Null)["deepseek"], "ask");
    assert!(page.ask("POST /do", new.clone())["error"].is_string());
    page.run(json!({"do": "provider-key", "provider": "deepseek", "value": ""}));
    assert_eq!(page.ask("GET /data?providers", Value::Null)["deepseek"], "ready");
    let keys = page.ask("GET /data?keys", Value::Null).to_string();
    assert!(keys.contains("sessions with DeepSeek") && !keys.contains("made-up-key"), "{keys}");

    // An address in the settings of Claude Code would win, and get the key.
    let settings = w.root.join("claude").join("settings.json");
    fs::write(&settings, r#"{"env": {"ANTHROPIC_BASE_URL": "https://example.com"}}"#).unwrap();
    assert!(page.ask("POST /do", new.clone())["error"].as_str().unwrap().contains("ANTHROPIC_BASE_URL"));
    fs::remove_file(&settings).unwrap();

    page.ask("POST /do", new);
    let all = records(&w.root);
    assert_eq!((all.len(), &all[0]["provider"]), (1, &json!("deepseek")));
    let tab = all[0]["tab"].as_str().unwrap().to_string();
    let id = all[0]["session_id"].as_str().unwrap().to_string();
    let start = |w: &World, fake: &str, args: &[&str]| {
        let mut c = w.command(fake, args);
        c.env("ANTHROPIC_API_KEY", "for-claude").env("ANTHROPIC_BASE_URL", "https://gateway.example");
        c.env_remove("ANTHROPIC_AUTH_TOKEN").env("CLAUDE_ENV_FILE", w.root.join(format!("{fake}.env")));
        c.stdout(Stdio::null()).spawn().unwrap()
    };
    let child = start(&w, "a", &["resume", &tab]);
    w.started.push(child);
    w.ready("a", 1);
    let route = |w: &World, fake: &str| {
        ["ANTHROPIC_BASE_URL", "ANTHROPIC_AUTH_TOKEN", "key", "ANTHROPIC_MODEL"].map(|n| of(w, fake, n))
    };
    let deepseek = ["https://api.deepseek.com/anthropic", "made-up-key", "none", "deepseek-flash[1m]"];
    assert_eq!(route(&w, "a"), deepseek);
    // What the session runs gets neither the key nor the address, but what was there for Claude.
    let handed = fs::read_to_string(w.root.join("a.env")).unwrap();
    for line in [
        "export ANTHROPIC_BASE_URL=\"$SESSIONHERD_KEPT_ANTHROPIC_BASE_URL\"",
        "export ANTHROPIC_API_KEY=\"$SESSIONHERD_KEPT_ANTHROPIC_API_KEY\"",
        "unset ANTHROPIC_AUTH_TOKEN",
        "unset ANTHROPIC_MODEL",
    ] {
        assert!(handed.lines().any(|l| l == line), "{line} in {handed}");
    }
    assert!(!handed.contains("made-up-key") && !handed.contains("deepseek"), "{handed}");

    // A claude that inherits all of it goes to Claude again, with the credential that was kept.
    let mut c = w.command("nested", &["run", "-p", "x", "--session-id", "s", "--", "x"]);
    for (name, value) in [
        ("SESSIONHERD_PROVIDER", "deepseek"),
        ("ANTHROPIC_BASE_URL", deepseek[0]),
        ("ANTHROPIC_AUTH_TOKEN", deepseek[1]),
        ("ANTHROPIC_MODEL", deepseek[3]),
        ("SESSIONHERD_KEPT_ANTHROPIC_API_KEY", "for-claude"),
    ] {
        c.env(name, value);
    }
    c.env_remove("ANTHROPIC_API_KEY");
    w.started.push(c.stdout(Stdio::null()).stderr(Stdio::null()).spawn().unwrap());
    w.ready("nested", 1);
    assert_eq!(route(&w, "nested"), ["none", "none", "for-claude", "none"]);
    w.order("nested", "exit");

    // A model of Claude is not for it, and neither is an account.
    w.tell("a", "prompt fix it");
    w.tell("a", "stop Fixed.");
    assert!(w.sherd(&["model", "opus", "--yes"]).1.contains("not theirs"));
    let (_, list) = w.sherd(&["status"]);
    assert!(list.contains("DeepSeek: "), "{list}");
    assert_eq!(w.sherd(&["model", "deepseek-v4-pro[1m]", "--yes"]).0, 0);
    w.ready("a", 2);
    assert!(has(&w.launches("a")[1], ["--model", "deepseek-v4-pro[1m]"]));
    assert_eq!(route(&w, "a"), deepseek);

    // Closed and opened again from its conversation alone, it is still there.
    w.tell("a", "prompt more");
    w.power_cut();
    fs::remove_dir_all(w.root.join("state").join("tabs")).unwrap();
    let said = |kind: &str, model: &str| {
        json!({"type": kind, "cwd": work, "sessionId": id, "customTitle": "Shop",
        "message": {"role": kind, "model": model, "content": "hi"}})
    };
    conversation(&w, &id, &[said("user", ""), said("assistant", "deepseek-v4-pro")]);
    let child = start(&w, "again", &["run", "--resume", &id]);
    w.started.push(child);
    w.ready("again", 1);
    assert_eq!(route(&w, "again")[..2], deepseek[..2]);
    w.power_cut();
    fs::remove_dir_all(w.root.join("state").join("tabs")).unwrap();
    let state = w.sherd(&["new", ".", "--last"]);
    let again = records(&w.root);
    assert_eq!(again.len(), 1, "{state:?}");
    assert_eq!(
        (&again[0]["provider"], &again[0]["model"]),
        (&json!("deepseek"), &json!("deepseek-v4-pro[1m]"))
    );

    // Without the key it does not start at all. Claude must not go on with it instead.
    page.run(json!({"do": "remove-key", "name": "DEEPSEEK_API_KEY"}));
    let tab = again[0]["tab"].as_str().unwrap();
    let out = w.command("none", &["resume", tab]).output().unwrap();
    assert!(!out.status.success() && w.log("none").is_empty());
    assert!(String::from_utf8_lossy(&out.stderr).contains("DEEPSEEK_API_KEY"));
    assert_eq!(records(&w.root).len(), 1, "it can still be opened later");
}
