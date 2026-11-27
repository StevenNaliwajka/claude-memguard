//! Workflow tests: the real program run as a user or Claude Code runs it,
//! on a throwaway home (HOME, XDG_*, APPDATA, CLAUDE_CONFIG_DIR all in a
//! temp folder), with its thresholds set so this PC's memory counts as
//! plenty, tight or low whatever it has. Claude Code's hook gets its JSON
//! on stdin; install and uninstall write files only: no service is
//! started, no registry or root touched, nothing on the desktop, and the
//! only processes ended are the ones a test started.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const BIN: &str = env!("CARGO_BIN_EXE_claude-memguard");

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs()
}

/// The program as the hooks run it: absolute, canonical on Unix, forward
/// slashes on Windows.
fn program() -> String {
    let p = PathBuf::from(BIN);
    let p = if cfg!(unix) { std::fs::canonicalize(&p).unwrap() } else { p };
    p.to_string_lossy().replace('\\', "/")
}

/// Unix seconds as a transcript's timestamp (UTC).
fn ts(t: u64) -> String {
    let z = (t / 86_400) as i64 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    let s = t % 86_400;
    format!("{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}.000Z", s / 3600, s / 60 % 60, s % 60)
}

/// A throwaway home for one test.
struct Sandbox {
    root: PathBuf,
    home: PathBuf,
    config: PathBuf,
    data: PathBuf,
    claude: PathBuf,
    /// CLAUDE_CONFIG_DIR set (else Claude's folder is `$HOME/.claude`).
    claude_dir_env: bool,
    /// CLAUDE_MEMGUARD_FILES_ONLY set (else the throwaway home alone says so).
    files_only: bool,
}

impl Sandbox {
    fn new(name: &str) -> Sandbox {
        let root = std::env::temp_dir().join(format!("claude-memguard-wf-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let home = root.join("home");
        let s = Sandbox {
            config: home.join(".config"),
            data: home.join(".local").join("state"),
            claude: root.join("claude-config"),
            home,
            root,
            claude_dir_env: true,
            files_only: true,
        };
        for d in [&s.home, &s.config, &s.data, &s.claude] {
            std::fs::create_dir_all(d).unwrap();
        }
        s
    }

    fn settings(&self) -> PathBuf {
        if self.claude_dir_env {
            self.claude.join("settings.json")
        } else {
            self.home.join(".claude").join("settings.json")
        }
    }

    fn ours(&self) -> PathBuf {
        self.data.join("claude-memguard")
    }

    fn config_file(&self) -> PathBuf {
        self.config.join("claude-memguard").join("config.json")
    }

    fn cmd(&self, args: &[&str]) -> Command {
        let mut c = Command::new(BIN);
        c.args(args)
            .env("HOME", &self.home)
            .env("USERPROFILE", &self.home)
            .env("XDG_CONFIG_HOME", &self.config)
            .env("XDG_STATE_HOME", &self.data)
            .env("APPDATA", &self.config)
            .env("LOCALAPPDATA", &self.data)
            .env("CLAUDE_MEMGUARD_NO_ROOT", "1")
            // A desktop notification never reaches this desktop.
            .env("DBUS_SESSION_BUS_ADDRESS", "unix:path=/nonexistent")
            .env_remove("INVOCATION_ID")
            .env_remove("XPC_SERVICE_NAME")
            .env_remove("CLAUDE_MEMGUARD_GOAL_WATCH");
        if self.claude_dir_env {
            c.env("CLAUDE_CONFIG_DIR", &self.claude);
        } else {
            c.env_remove("CLAUDE_CONFIG_DIR");
        }
        if self.files_only {
            c.env("CLAUDE_MEMGUARD_FILES_ONLY", "1");
        } else {
            c.env_remove("CLAUDE_MEMGUARD_FILES_ONLY");
        }
        c
    }

    fn run(&self, args: &[&str]) -> (String, i32) {
        let o = self.cmd(args).stdin(Stdio::null()).output().unwrap();
        (format!("{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr)), o.status.code().unwrap_or(-1))
    }

    /// Thresholds (percent free) and how long a heavy command waits; it
    /// never stops anything, whatever memory does.
    fn conf(&self, tight: f64, low: f64, wait: u64) {
        let p = self.config_file();
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(&p, format!(r#"{{"tight": {tight}, "low": {low}, "out": 1, "wait_secs": {wait}, "stop": false}}"#)).unwrap();
    }

    fn plenty(&self) {
        self.conf(2.0, 1.5, 3);
    }

    fn tight(&self) {
        self.conf(99.0, 1.5, 3);
    }

    fn low(&self) {
        self.conf(99.5, 99.0, 2);
    }

    /// Claude Code's hook call: its JSON on stdin; what it printed, and how
    /// long it took.
    fn hook_raw(&self, stdin: &str, env: &[(&str, &str)]) -> (Output, Duration) {
        let mut c = self.cmd(&["hook"]);
        for (k, v) in env {
            c.env(k, v);
        }
        let start = Instant::now();
        let mut child = c.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
        child.stdin.take().unwrap().write_all(stdin.as_bytes()).unwrap();
        let out = child.wait_with_output().unwrap();
        (out, start.elapsed())
    }

    fn hook_with(&self, event: &str, tool: &str, session: &str, command: Option<&str>, transcript: Option<&Path>, env: &[(&str, &str)]) -> (String, Duration) {
        let mut v = serde_json::json!({
            "hook_event_name": event,
            "tool_name": tool,
            "session_id": session,
            "cwd": "/work/shop",
            "transcript_path": transcript.map(|p| p.to_string_lossy().into_owned()).unwrap_or_default(),
        });
        if let Some(c) = command {
            v["tool_input"] = serde_json::json!({ "command": c });
        }
        let (out, took) = self.hook_raw(&v.to_string(), env);
        assert!(out.status.success(), "the hook always exits 0: {:?}", out.status);
        (String::from_utf8_lossy(&out.stdout).trim().to_string(), took)
    }

    fn hook(&self, event: &str, tool: &str, session: &str, command: Option<&str>) -> (String, Duration) {
        self.hook_with(event, tool, session, command, None, &[])
    }

    fn write_state(&self, json: &str) {
        std::fs::create_dir_all(self.ours()).unwrap();
        std::fs::write(self.ours().join("state.json"), json).unwrap();
    }
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn json(text: &str) -> serde_json::Value {
    serde_json::from_str(text).unwrap_or_else(|e| panic!("not JSON ({e}): {text}"))
}

#[test]
fn plenty_a_command_goes_and_nothing_is_said() {
    let s = Sandbox::new("plenty");
    s.plenty();
    assert_eq!(s.hook("PreToolUse", "Bash", "s1", None).0, "", "a command goes, nothing said");
    assert_eq!(s.hook("PreToolUse", "Bash", "s1", Some("cargo test")).0, "", "a heavy one too");
    assert_eq!(s.hook("PreToolUse", "Agent", "s1", None).0, "", "a subagent too");
    assert_eq!(s.hook("SessionStart", "", "s1", None).0, "", "a new session isn't told anything");
    assert_eq!(s.hook("PostToolUse", "Bash", "s1", None).0, "", "nothing stopped, nothing to say");
}

#[test]
fn tight_a_new_session_is_told_and_commands_get_one_reminder() {
    let s = Sandbox::new("tight");
    s.tight();
    let (out, _) = s.hook("SessionStart", "", "s2", None);
    let v = json(&out);
    assert_eq!(v["hookSpecificOutput"]["hookEventName"], "SessionStart");
    assert!(v["hookSpecificOutput"]["additionalContext"].as_str().unwrap().starts_with("memguard: memory on this PC is tight"), "{out}");
    let (out, _) = s.hook("PreToolUse", "Bash", "s2", Some("cargo build"));
    assert!(out.contains("one build or test run at a time"), "a command goes, with a reminder: {out}");
    assert!(!out.contains("permissionDecision"), "never an allow past Claude's permissions: {out}");
    assert_eq!(s.hook("PreToolUse", "Bash", "s2", Some("cargo build")).0, "", "reminded once, not on every command");
    assert!(s.hook("PreToolUse", "Bash", "s2b", Some("ls")).0.contains("tight"), "another session is reminded on its own");
    assert!(s.ours().join("told").join("s2.json").is_file());
}

#[test]
fn low_a_heavy_command_waits_then_is_turned_down() {
    let s = Sandbox::new("low");
    s.low();
    let (out, took) = s.hook("PreToolUse", "Bash", "s3", None);
    assert!(took >= Duration::from_secs(2), "the command waits ({took:?})");
    let v = json(&out);
    assert_eq!(v["hookSpecificOutput"]["permissionDecision"], "deny", "still low, it isn't run: {out}");
    let why = v["hookSpecificOutput"]["permissionDecisionReason"].as_str().unwrap();
    assert!(why.contains("come back in 15 minutes or more"), "the reason says what to do: {why}");
    assert!(why.contains("Do NOT retry it"), "told not to retry but to end the turn: {why}");
    assert!(why.starts_with("memguard: memory on this PC is low"), "{why}");
    let (out, _) = s.hook("PreToolUse", "Agent", "s3b", None);
    assert!(out.contains("this Agent call wasn't run"), "the hook speaks for the tool it's given: {out}");
    let (out, _) = s.hook("PreToolUse", "Read", "s3c", None);
    assert!(!out.contains("permissionDecision"), "a tool that isn't a command isn't held: {out}");
}

#[test]
fn low_light_commands_go_and_a_session_turned_down_twice_is_turned_down_at_once() {
    let s = Sandbox::new("heavy");
    s.low();
    let (out, took) = s.hook("PreToolUse", "Bash", "s6", Some("free -g | head -2"));
    assert!(took < Duration::from_millis(1500), "a light command goes at once ({took:?})");
    assert!(!out.contains("permissionDecision"), "a light command isn't turned down: {out}");
    let (out, _) = s.hook("PreToolUse", "Bash", "s6", Some("git status --short"));
    assert!(!out.contains("permissionDecision"), "git status isn't turned down: {out}");
    let (out, took) = s.hook("PreToolUse", "Bash", "s6", Some("flock /tmp/b.lock nice -n 10 cargo test -j 4"));
    assert!(took >= Duration::from_secs(2) && out.contains(r#""permissionDecision":"deny""#), "cargo test is held ({took:?}) and turned down: {out}");
    let (out, _) = s.hook("PreToolUse", "Bash", "s6", Some("make -j4"));
    assert!(out.contains("didn't come back within"), "the second heavy one is held and turned down: {out}");
    let (out, took) = s.hook("PreToolUse", "Bash", "s6", Some("npm run build"));
    assert!(took < Duration::from_millis(1500), "turned down twice in a row, the third goes down at once ({took:?})");
    assert!(out.contains("not held this time"), "and says it wasn't held: {out}");
    let (out, _) = s.hook("PreToolUse", "Bash", "s6", Some("cat README.md"));
    assert!(!out.contains("permissionDecision"), "light ones still go: {out}");
}

#[test]
fn a_command_memguard_stopped_is_explained_to_its_session_once() {
    let s = Sandbox::new("stopped");
    s.plenty();
    // The stop's session is this test: the hook's parent, as Claude is to its hook.
    let t = now();
    let me = std::process::id();
    s.write_state(&format!(
        r#"{{"version":1,"pid":1,"at":{t},"level":"out","free_mb":1,"total_mb":100,"stops":[{{"at":{t},"pid":9,"claude":{me},"what":"cargo test --workspace","top":"rustc","mb":31000,"free":3.0}}]}}"#
    ));
    let (out, _) = s.hook("PostToolUse", "Bash", "s4", None);
    assert!(out.contains("memguard stopped `cargo test --workspace` (30 GB"), "explained: {out}");
    let v = json(&out);
    assert!(v["systemMessage"].as_str().is_some_and(|m| m.ends_with("out of memory")), "and the user sees it: {out}");
    assert_eq!(v["hookSpecificOutput"]["hookEventName"], "PostToolUse");
    assert_eq!(s.hook("PostToolUse", "Bash", "s4", None).0, "", "told once");
    s.write_state(&format!(r#"{{"version":1,"pid":1,"at":{t},"stops":[{{"at":{t},"pid":9,"claude":2,"what":"x","mb":2000}}]}}"#));
    assert_eq!(s.hook("PostToolUse", "Bash", "s5", None).0, "", "another session's stop isn't this one's");
    let old = t - 3600;
    s.write_state(&format!(r#"{{"version":1,"pid":1,"at":{t},"stops":[{{"at":{old},"pid":9,"claude":{me},"what":"x","mb":2000}}]}}"#));
    assert_eq!(s.hook("PostToolUse", "Bash", "s7", None).0, "", "an hour ago is too long ago to tell");
}

#[test]
fn nonsense_in_nothing_out_exit_0() {
    let s = Sandbox::new("nonsense");
    s.low();
    for input in ["not json", "", "{}", "[1,2]", r#"{"hook_event_name": "Stop"}"#] {
        let (out, took) = s.hook_raw(input, &[]);
        assert!(out.status.success(), "{input}: {:?}", out.status);
        assert!(out.stdout.is_empty(), "{input}: {}", String::from_utf8_lossy(&out.stdout));
        assert!(took < Duration::from_millis(1500), "{input}: nothing held ({took:?})");
    }
}

/// A transcript its goal re-prompted 6 times in the last minutes, with
/// nothing edited (synthetic lines, shaped like Claude Code's).
fn looping_transcript(path: &Path) {
    let t = now();
    let line = |ago: u64, body: &str| format!("{{{body},\"timestamp\":\"{}\"}}\n", ts(t - ago));
    let mut text = line(
        3000,
        r#""type":"assistant","isSidechain":false,"message":{"role":"assistant","content":[{"type":"tool_use","id":"a","name":"Edit","input":{}}]}"#,
    );
    for ago in [300, 250, 200, 150, 100, 50] {
        text +=
            &line(ago, r#""type":"user","isSidechain":false,"isMeta":true,"message":{"role":"user","content":"Stop hook feedback:\n[tests pass]: not met"}"#);
        text += &line(ago, r#""type":"system","subtype":"stop_hook_summary","preventedContinuation":false"#);
        text += &line(
            ago - 2,
            r#""type":"assistant","isSidechain":false,"message":{"role":"assistant","stop_reason":"end_turn","content":[{"type":"text","text":"Waiting on you: a sign-in."}]}"#,
        );
    }
    std::fs::write(path, text).unwrap();
}

#[test]
fn the_goal_loop_watchdog_turns_down_a_looping_session() {
    let s = Sandbox::new("goal");
    s.plenty();
    let tp = s.root.join("loop.jsonl");
    looping_transcript(&tp);
    let (out, took) = s.hook_with("PreToolUse", "Bash", "g1", Some("curl -s https://example.com/api/items"), Some(&tp), &[]);
    let v = json(&out);
    assert_eq!(v["hookSpecificOutput"]["permissionDecision"], "deny", "the check is turned down: {out}");
    assert!(out.contains("reply with ONE line"), "told to say in one line what it needs, no tool calls: {out}");
    assert!(v["systemMessage"].as_str().unwrap().contains("goal watchdog"), "the user sees why: {out}");
    assert!(took < Duration::from_millis(1000), "the hook took {took:?}");
    let told = std::fs::read_to_string(s.ours().join("told").join("g1.json")).unwrap();
    assert!(told.contains("\"loop_notified\":"), "one notification an hour, noted: {told}");
    let log = std::fs::read_to_string(s.ours().join("memguard.log")).unwrap();
    assert!(log.contains("goal watchdog: shop (g1)"), "in the log: {log}");
    let (out, _) = s.hook_with("PreToolUse", "Bash", "g1", Some("ls"), Some(&tp), &[]);
    assert!(out.contains("deny"), "still looping: still turned down: {out}");
    assert_eq!(std::fs::read_to_string(s.ours().join("memguard.log")).unwrap().matches("goal watchdog").count(), 1, "logged (and notified) once an hour");
    let (out, _) = s.hook_with("PreToolUse", "Bash", "g1", Some("ls"), Some(&tp), &[("CLAUDE_MEMGUARD_GOAL_WATCH", "off")]);
    assert_eq!(out, "", "CLAUDE_MEMGUARD_GOAL_WATCH=off lets it be");
    let mut f = std::fs::OpenOptions::new().append(true).open(&tp).unwrap();
    writeln!(f, r#"{{"type":"assistant","isSidechain":false,"message":{{"role":"assistant","content":[{{"type":"tool_use","id":"b","name":"Write","input":{{}}}}]}},"timestamp":"{}"}}"#, ts(now() - 20))
        .unwrap();
    let (out, _) = s.hook_with("PreToolUse", "Bash", "g1", Some("cargo test"), Some(&tp), &[]);
    assert_eq!(out, "", "a file written since, it's getting on: goes");
    let (out, _) = s.hook_with("PreToolUse", "Bash", "g2", Some("ls"), Some(&s.root.join("none.jsonl")), &[]);
    assert_eq!(out, "", "no transcript, nothing said");
}

#[test]
fn install_then_uninstall_writes_files_only_and_keeps_anyone_elses_hooks() {
    let s = Sandbox::new("install");
    std::fs::write(s.settings(), r#"{"model": "m", "hooks": {"Stop": [{"hooks": [{"type": "command", "command": "say done"}]}]}}"#).unwrap();
    let (out, code) = s.run(&["install"]);
    assert_eq!(code, 0, "{out}");
    assert!(out.contains("Claude's hooks put in"), "{out}");
    assert!(out.contains("nothing started"), "files only: {out}");
    let text = std::fs::read_to_string(s.settings()).unwrap();
    let v = json(&text);
    let ours = format!("\"{}\" hook", program());
    for event in ["SessionStart", "PreToolUse", "PostToolUse"] {
        assert_eq!(v["hooks"][event][0]["hooks"][0]["command"], ours.as_str(), "{event} runs this program: {text}");
    }
    assert_eq!(v["hooks"]["PreToolUse"][0]["matcher"], "Bash|PowerShell|Agent|Task|Workflow");
    assert_eq!(v["hooks"]["PreToolUse"][0]["hooks"][0]["timeout"], 150);
    assert_eq!(v["hooks"]["Stop"][0]["hooks"][0]["command"], "say done", "anyone else's hooks kept");
    assert_eq!(v["model"], "m");
    let cfg = json(&std::fs::read_to_string(s.config_file()).unwrap());
    assert_eq!(
        (cfg["tight"].as_f64(), cfg["low"].as_f64(), cfg["out"].as_f64(), cfg["wait_secs"].as_u64()),
        (Some(20.0), Some(10.0), Some(5.0), Some(120)),
        "its settings written"
    );
    #[cfg(target_os = "linux")]
    {
        let unit = std::fs::read_to_string(s.config.join("systemd").join("user").join("claude-memguard.service")).unwrap();
        assert!(unit.contains(&format!("ExecStart=\"{}\" run", program())), "the user service's unit: {unit}");
    }
    #[cfg(target_os = "macos")]
    {
        let plist = std::fs::read_to_string(s.home.join("Library").join("LaunchAgents").join("io.github.claude-memguard.plist")).unwrap();
        assert!(plist.contains(&format!("<string>{}</string><string>run</string>", program())), "the LaunchAgent: {plist}");
    }
    let (out, code) = s.run(&["install"]);
    assert_eq!(code, 0, "{out}");
    assert!(out.contains("were in already"), "{out}");
    assert_eq!(std::fs::read_to_string(s.settings()).unwrap().matches(&ours.replace('"', "\\\"")).count(), 3, "installed twice: the hooks aren't doubled");
    let (out, _) = s.run(&["status"]);
    assert!(out.contains("Claude's hooks   in"), "status says the hooks are in: {out}");
    let (out, code) = s.run(&["uninstall"]);
    assert_eq!(code, 0, "{out}");
    assert!(out.contains("Claude's hooks taken out"), "{out}");
    let text = std::fs::read_to_string(s.settings()).unwrap();
    assert!(!text.contains("claude-memguard"), "ours out: {text}");
    let v = json(&text);
    assert_eq!(v["hooks"], json(r#"{"Stop": [{"hooks": [{"type": "command", "command": "say done"}]}]}"#), "theirs kept as they were");
    assert_eq!(v["model"], "m");
    assert!(!s.config.join("systemd").join("user").join("claude-memguard.service").exists(), "the unit file went");
    assert!(!s.home.join("Library").join("LaunchAgents").join("io.github.claude-memguard.plist").exists(), "the LaunchAgent went");
    assert!(s.config_file().is_file(), "your settings stay");
    let (out, code) = s.run(&["uninstall"]);
    assert_eq!((code, out.trim()), (0, "claude-memguard wasn't set up here"));
}

#[test]
fn install_no_start_and_claudes_folder_in_home() {
    let mut s = Sandbox::new("nostart");
    s.claude_dir_env = false;
    let (out, code) = s.run(&["install", "--no-start"]);
    assert_eq!(code, 0, "{out}");
    assert!(!out.contains("nothing started: not this"), "--no-start asked for it: {out}");
    let text = std::fs::read_to_string(s.settings()).unwrap();
    assert!(text.contains(&format!("\\\"{}\\\" hook", program())), "without CLAUDE_CONFIG_DIR: $HOME/.claude/settings.json: {text}");
    assert!(!s.claude.join("settings.json").exists());
    let (out, code) = s.run(&["uninstall"]);
    assert_eq!(code, 0, "{out}");
    assert!(!s.settings().exists() || !std::fs::read_to_string(s.settings()).unwrap().contains("hooks"), "nothing but ours: the hooks key goes");
    let (out, code) = s.run(&["install", "--now"]);
    assert_eq!(code, 2, "an unknown flag: {out}");
}

/// Unix: a home that isn't the account's own starts nothing and asks no
/// root, even without CLAUDE_MEMGUARD_FILES_ONLY.
#[cfg(unix)]
#[test]
fn a_throwaway_home_starts_nothing_on_its_own() {
    let mut s = Sandbox::new("throwaway");
    s.files_only = false;
    let (out, code) = s.run(&["install"]);
    assert_eq!(code, 0, "{out}");
    assert!(out.contains("not this account's own home"), "{out}");
    let (out, code) = s.run(&["rescue", "install"]);
    if cfg!(target_os = "linux") {
        assert_eq!(code, 1, "{out}");
        assert!(out.contains("nothing done as root"), "{out}");
    } else {
        assert_eq!(code, 2, "Linux's only: {out}");
    }
    let (out, code) = s.run(&["uninstall"]);
    assert_eq!(code, 0, "{out}");
}

#[test]
fn a_settings_file_that_isnt_json_is_left_alone() {
    let s = Sandbox::new("badjson");
    std::fs::write(s.settings(), "{ not json").unwrap();
    let (out, code) = s.run(&["install"]);
    assert_eq!(code, 1, "{out}");
    assert!(out.contains("isn't a JSON object"), "{out}");
    assert_eq!(std::fs::read_to_string(s.settings()).unwrap(), "{ not json");
}

#[test]
fn status_says_whats_set_up_and_where_memory_stands() {
    let s = Sandbox::new("status");
    s.plenty();
    let (out, code) = s.run(&["status"]);
    assert_eq!(code, 1, "not set up: something to do: {out}");
    let first = out.lines().next().unwrap();
    assert!(first.starts_with("Not set up · claude-memguard install") && first.contains("% free ("), "{out}");
    assert!(out.contains("  levels           tight < 2 % free · low < 2 % (new heavy commands wait up to 3 s) · out < 1 % (stops nothing)"), "{out}");
    assert!(out.contains(&format!("  settings         {}", s.config_file().display())), "{out}");
    assert!(out.contains("  Claude's hooks   not in"), "{out}");
    assert!(out.contains("  watcher          not set up"), "{out}");
    s.run(&["install"]);
    // A watcher's fresh state, as `run` writes it; its pid one that runs (this test's).
    let t = now();
    let me = std::process::id();
    s.write_state(&format!(
        r#"{{"version":1,"pid":{me},"at":{t},"level":"tight","free_mb":15000,"total_mb":100000,"sessions":3,"sessions_mb":2048,"stops":[{{"at":{t},"pid":9,"claude":5,"what":"cargo test --workspace","top":"rustc","mb":9000,"free":4.0}}]}}"#
    ));
    let (out, _) = s.run(&["status"]);
    let first = out.lines().next().unwrap();
    assert!(first.starts_with("Memory tight: 15 % free (15 of 98 GB) · 3 Claude sessions (2.0 GB) · stopped cargo test --workspace at "), "{out}");
    assert!(out.contains(&format!("  watcher          running (pid {me}, state 1)")), "{out}");
    assert!(out.contains("  Claude's hooks   in"), "{out}");
    assert!(out.contains("  stopped          ") && out.contains(" rustc (8.8 GB): cargo test --workspace"), "{out}");
    // Gone stale: not running.
    s.write_state(&format!(r#"{{"version":1,"pid":{me},"at":{}}}"#, t - 600));
    let (out, code) = s.run(&["status"]);
    assert!(out.contains("Not watching"), "{out}");
    assert_eq!(code, 1, "{out}");
}

#[test]
fn the_watcher_writes_its_state_and_a_second_one_leaves_it_be() {
    let s = Sandbox::new("watcher");
    s.plenty();
    let mut child = s.cmd(&["run"]).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn().unwrap();
    let pid = child.id();
    let start = Instant::now();
    let mut state = None;
    while start.elapsed() < Duration::from_secs(15) {
        if let Ok(t) = std::fs::read_to_string(s.ours().join("state.json")) {
            if let Ok(v) = serde_json::from_str::<serde_json::Value>(&t) {
                if v["pid"] == pid {
                    state = Some(v);
                    break;
                }
            }
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let v = state.expect("the watcher wrote its state");
        assert_eq!(v["version"], 1);
        assert_eq!(v["level"], "ok", "plenty: {v}");
        assert!(v["total_mb"].as_u64().unwrap() > 0);
        let (out, _) = s.run(&["status"]);
        assert!(out.contains(&format!("running (pid {pid}")), "{out}");
        let (out, code) = s.run(&["run"]);
        assert_eq!(code, 0, "a second watcher leaves it to the first: {out}");
        let log = std::fs::read_to_string(s.ours().join("memguard.log")).unwrap();
        assert!(log.contains("watching (claude-memguard ") && log.contains("nothing is stopped"), "{log}");
        assert!(log.contains("already watching"), "{log}");
    }));
    // Only ever the watcher this test started.
    let _ = child.kill();
    let _ = child.wait();
    if let Err(e) = result {
        std::panic::resume_unwind(e);
    }
}

#[test]
fn help_version_and_unknown_commands() {
    let s = Sandbox::new("help");
    let (out, code) = s.run(&["--help"]);
    assert_eq!(code, 0);
    assert!(out.contains("Usage: claude-memguard <command>") && out.contains("install [--no-start]") && out.contains("rescue install"), "{out}");
    let (out, code) = s.run(&["--version"]);
    assert_eq!((code, out.trim().to_string()), (0, format!("claude-memguard {}", env!("CARGO_PKG_VERSION"))));
    let (out, code) = s.run(&["frobnicate"]);
    assert_eq!(code, 2, "{out}");
    assert!(out.contains("unknown command: frobnicate"));
    let (_, code) = s.run(&["rescue", "sideways"]);
    assert_eq!(code, 2);
}
