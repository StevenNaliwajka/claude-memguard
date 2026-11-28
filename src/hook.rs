//! `claude-memguard hook`: what Claude Code runs on SessionStart,
//! PreToolUse and PostToolUse, its JSON on stdin. It reads memory (and the
//! watcher's state), and answers with JSON on stdout, or nothing. It always
//! exits 0: memguard never stands in Claude's way by failing.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::heavy::heavy_call;
use crate::memory::{config, gb, level_of, sample, Config, Level, Sample};
use crate::platform::{notify, now};
use crate::procs::short;
use crate::state::{data_dir, hm, log_only, read_state, write_atomic, State, Stop};
use crate::transcript;

/// For how long a session is told of a stop (seconds).
const TELL_FOR: u64 = 15 * 60;
/// A session is reminded that memory is tight at most this often (seconds).
const REMIND_EVERY: u64 = 15 * 60;
/// Held commands go one at a time, this far apart (seconds).
const RELEASE_GAP: u64 = 4;
/// Denied this many times in a row, within `FAST_WITHIN` seconds, a
/// session's next heavy command is denied at once (no hold).
const FAST_AFTER: u32 = 2;
const FAST_WITHIN: u64 = 10 * 60;
/// How long a denied session is told to stay away (minutes).
const COME_BACK_MINS: u64 = 15;
/// The goal watchdog's desktop notification: once a session this often (seconds).
const LOOP_NOTIFY_EVERY: u64 = 3600;

/// What a session is told, and when it was last told.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Told {
    pub reminded: u64,
    pub stop: u64,
    /// The last heavy command denied, and how many in a row.
    pub denied_at: u64,
    pub denied_run: u32,
    /// The goal watchdog's last notification for this session.
    pub loop_notified: u64,
}

impl Told {
    /// Turned down `FAST_AFTER` times in a row, the last within
    /// `FAST_WITHIN`: the next heavy command is turned down at once.
    pub fn deny_at_once(&self, now: u64) -> bool {
        self.denied_run >= FAST_AFTER && self.denied_at + FAST_WITHIN >= now
    }

    /// One more turned down at `now` (a run starts again after `FAST_WITHIN`).
    pub fn denied(&mut self, now: u64) {
        self.denied_run = if self.denied_run > 0 && self.denied_at + FAST_WITHIN >= now { self.denied_run + 1 } else { 1 };
        self.denied_at = now;
    }
}

/// A session's file: its id, only letters, digits and dashes, at most 64.
fn told_file(session: &str) -> Option<PathBuf> {
    let id = session_file_name(session)?;
    data_dir().map(|d| d.join("told").join(format!("{id}.json")))
}

fn session_file_name(session: &str) -> Option<String> {
    let id: String = session.chars().filter(|c| c.is_ascii_alphanumeric() || *c == '-').take(64).collect();
    (!id.is_empty()).then_some(id)
}

fn told(session: &str) -> Told {
    told_file(session).and_then(|p| std::fs::read_to_string(p).ok()).and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default()
}

fn tell(session: &str, t: &Told) {
    if let (Some(p), Ok(text)) = (told_file(session), serde_json::to_string(t)) {
        let _ = write_atomic(&p, text.as_bytes());
    }
}

/// The watcher's count of sessions, if it's running: "; 9 Claude sessions use 5.1 GB".
fn sessions_words(st: Option<&State>) -> String {
    match st.filter(|s| s.fresh(now()) && s.sessions > 0) {
        Some(s) => format!("; {} Claude session{} use {}", s.sessions, if s.sessions == 1 { "" } else { "s" }, gb(s.sessions_mb)),
        None => String::new(),
    }
}

/// What Claude is told about memory at `level`.
pub fn flag_words(level: Level, s: &Sample, st: Option<&State>) -> String {
    let head = format!("memguard: memory on this PC is {} ({}{})", level.word(), s.words(), sessions_words(st));
    match level {
        Level::Ok => head,
        Level::Tight => format!(
            "{head}. Keep what you start modest: one build or test run at a time with limited parallelism (cargo -j 4, --test-threads 4, make -j4), don't fan out subagents, and stop background jobs you no longer need."
        ),
        Level::Low | Level::Out => format!(
            "{head}. Builds, tests and other heavy commands wait until memory is back (light ones, such as reading files or a status check, go); start nothing big, and run builds and tests one at a time."
        ),
    }
}

/// Held commands go one at a time: whether it's this one's turn (no other
/// went in the last few seconds).
fn my_turn() -> bool {
    let Some(p) = data_dir().map(|d| d.join("released")) else { return true };
    turn_at(&p, now())
}

/// `my_turn` at `t`, the last one's time in `p`; this one's noted there.
/// A time ahead of `t` (the clock went back) doesn't hold anything up.
fn turn_at(p: &Path, t: u64) -> bool {
    let last = std::fs::read_to_string(p).ok().and_then(|t| t.trim().parse::<u64>().ok()).unwrap_or(0);
    if last + RELEASE_GAP > t && last <= t {
        return false;
    }
    let _ = write_atomic(p, t.to_string().as_bytes());
    true
}

/// Something for Claude to read, on `event`.
pub fn context(event: &str, text: &str) -> Value {
    json!({ "hookSpecificOutput": { "hookEventName": event, "additionalContext": text } })
}

/// A PreToolUse call turned down, with why (for Claude), and what the user
/// sees, if anything.
pub fn deny(reason: &str, user: Option<String>) -> Value {
    let mut v = json!({ "hookSpecificOutput": { "hookEventName": "PreToolUse", "permissionDecision": "deny", "permissionDecisionReason": reason } });
    if let Some(u) = user {
        v["systemMessage"] = Value::String(u);
    }
    v
}

/// What a session whose heavy command was turned down is told: not to try
/// again in a loop (a session that retries every couple of minutes spends
/// hours held for nothing), but to end its turn and come back later.
pub fn denied_words(head: &str, tool: &str, waited: Option<u64>) -> String {
    let held = match waited {
        Some(w) => format!("Memory didn't come back within {w} s, so this {tool} call wasn't run."),
        None => format!("This session's last heavy commands were turned down too, so this {tool} call wasn't run (not held this time)."),
    };
    format!(
        "{head} {held} Do NOT retry it and don't poll memory (no `free`, no re-runs): end your turn now and come back in {COME_BACK_MINS} minutes or more (at most one background wakeup), then run it once, with less parallelism (cargo -j 2, --test-threads 2). If this is part of a /goal, say in one line that memory is low and stop."
    )
}

/// A new command while memory is low: a heavy one waits for it to come
/// back (up to `wait_secs`), then goes, or is turned down with why;
/// turned down twice in a row lately, at once. Light ones go. Tight: a
/// reminder, now and then. Before that, the goal watchdog. Nothing is ever
/// allowed past Claude's own permissions: the answer is a deny, a note, or
/// nothing.
fn before_tool(cfg: &Config, input: &Input) -> Option<Value> {
    if let Some(d) = goal_watch(input) {
        return Some(d);
    }
    let (session, tool) = (input.session.as_str(), input.tool.as_str());
    let heavy = heavy_call(tool, input.tool_input.as_ref(), &cfg.heavy);
    let s = sample()?;
    let level = level_of(&s, cfg, Level::Ok);
    let st = read_state();
    if level >= Level::Low && heavy {
        let mut t = told(session);
        if t.deny_at_once(now()) {
            t.denied(now());
            tell(session, &t);
            return Some(deny(&denied_words(&flag_words(level, &s, st.as_ref()), tool, None), None));
        }
        let start = Instant::now();
        let wait = Duration::from_secs(cfg.wait_secs);
        // Not all on the same beat.
        let beat = Duration::from_millis(1500 + u64::from(std::process::id() % 1000));
        let mut now_s = s;
        let mut back = false;
        while start.elapsed() < wait {
            std::thread::sleep(beat);
            let Some(x) = sample() else { break };
            now_s = x;
            // Read again: settings changed meanwhile apply to what's held.
            let c = config();
            if level_of(&x, &c, Level::Low) < Level::Low && my_turn() {
                back = true;
                break;
            }
        }
        let waited = start.elapsed().as_secs();
        let mut t = told(session);
        if back {
            if t.denied_run > 0 {
                t.denied_run = 0;
                tell(session, &t);
            }
            let text = format!(
                "memguard held this {tool} call {waited} s while memory was low; it's back ({}). Keep what you start modest: one build or test run at a time.",
                now_s.words()
            );
            return Some(context("PreToolUse", &text));
        }
        t.denied(now());
        tell(session, &t);
        let lv = level_of(&now_s, &config(), Level::Low);
        return Some(deny(&denied_words(&flag_words(lv.max(Level::Low), &now_s, st.as_ref()), tool, Some(waited)), None));
    }
    if level >= Level::Tight {
        let mut t = told(session);
        if t.reminded + REMIND_EVERY <= now() {
            t.reminded = now();
            tell(session, &t);
            return Some(context("PreToolUse", &flag_words(level, &s, st.as_ref())));
        }
    }
    None
}

/// "shop (a1b2c3d4)": the session's folder and the start of its id.
fn who(input: &Input) -> String {
    let folder = input.cwd.as_deref().map(|c| Path::new(c).file_name().map_or(c.to_string(), |f| f.to_string_lossy().into_owned())).unwrap_or_default();
    format!("{} ({})", if folder.is_empty() { "a session" } else { folder.as_str() }, short(&input.session, 8))
}

/// The goal-loop watchdog (`transcript::goal_loop`): a session looping on
/// a goal it can't get on with has its command turned down and is told to
/// say what it needs and stop (Claude Code's cap on Stop-hook blocks in a
/// row then ends the loop); you're told by a desktop notification, once a
/// session an hour. Off with `CLAUDE_MEMGUARD_GOAL_WATCH=off`. Reads only
/// the transcript's last 256 KB, and parses nothing unless it has 5
/// re-prompts in it.
fn goal_watch(input: &Input) -> Option<Value> {
    if std::env::var("CLAUDE_MEMGUARD_GOAL_WATCH").is_ok_and(|v| v == "off") {
        return None;
    }
    let path = input.transcript_path.as_deref().filter(|p| !p.is_empty())?;
    let text = transcript::tail_of(Path::new(path), transcript::TAIL)?;
    if text.matches("Stop hook feedback").count() < transcript::LOOP_PROMPTS {
        return None;
    }
    let l = transcript::goal_loop(&transcript::entries(&text), now())?;
    let who = who(input);
    let mut t = told(&input.session);
    if t.loop_notified + LOOP_NOTIFY_EVERY <= now() {
        t.loop_notified = now();
        tell(&input.session, &t);
        log_only(&format!("goal watchdog: {who} re-prompted {} times in 10 min with nothing edited: told to say what it needs and stop", l.prompts));
        notify(
            "A Claude session is looping on its goal",
            &format!(
                "{who}: its /goal re-prompted it {} times in 10 minutes with nothing edited. It was told to say what it needs from you and stop.",
                l.prompts
            ),
            false,
        );
    }
    Some(deny(
        &transcript::loop_reason(&l),
        Some(format!("memguard's goal watchdog: this goal is looping ({} re-prompts in 10 min, nothing edited); the command was turned down", l.prompts)),
    ))
}

/// The processes this one runs under (its parent, theirs…).
fn ancestors() -> Vec<u32> {
    let mut out = Vec::new();
    let mut pid = std::process::id();
    for _ in 0..12 {
        match crate::platform::parent_of(pid) {
            Some(p) if p != pid && p > 1 => {
                out.push(p);
                pid = p;
            }
            _ => break,
        }
    }
    out
}

/// The stops a session (its processes `mine`) hasn't been told of: its
/// own, after `told_at`, and recent.
pub fn untold<'a>(stops: &'a [Stop], mine: &[u32], told_at: u64, now: u64) -> Vec<&'a Stop> {
    stops.iter().filter(|s| s.claude != 0 && mine.contains(&s.claude) && s.at > told_at && s.at + TELL_FOR >= now).collect()
}

/// What a session is told of `stops` (newest last), for Claude and the user.
pub fn stopped_words(stops: &[&Stop]) -> Value {
    let list: Vec<String> = stops.iter().map(|s| format!("`{}` ({}, at {})", short(&s.what, 120), gb(s.mb), hm(s.at))).collect();
    let text = format!(
        "memguard stopped {} because this PC ran out of memory ({:.0} % free). Don't just run it again: use less parallelism (cargo -j 2, --test-threads 2, a smaller input), or wait until other sessions' builds finish.",
        list.join(", "),
        stops.last().map_or(0.0, |s| s.free)
    );
    let mut v = context("PostToolUse", &text);
    v["systemMessage"] = Value::String(format!("memguard stopped {}: out of memory", list.join(", ")));
    v
}

/// After a command: what memguard stopped of this session's since it was
/// last told. A stop's session is the Claude process the hook runs under.
fn after_tool(session: &str) -> Option<Value> {
    let st = read_state()?;
    let mut t = told(session);
    let t_now = now();
    let fresh = untold(&st.stops, &ancestors(), t.stop, t_now);
    if fresh.is_empty() {
        return None;
    }
    t.stop = fresh.iter().map(|s| s.at).max().unwrap_or(t_now);
    tell(session, &t);
    Some(stopped_words(&fresh))
}

/// A session starting while memory is tight or worse is told.
fn session_start(cfg: &Config) -> Option<Value> {
    let s = sample()?;
    let level = level_of(&s, cfg, Level::Ok);
    (level >= Level::Tight).then(|| context("SessionStart", &flag_words(level, &s, read_state().as_ref())))
}

/// What the hook reads of Claude Code's JSON.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Input {
    pub event: String,
    pub session: String,
    /// The tool's name ("command" when it isn't given).
    pub tool: String,
    pub tool_input: Option<Value>,
    pub transcript_path: Option<String>,
    pub cwd: Option<String>,
}

impl Input {
    /// From the hook's stdin; anything that isn't JSON is no event at all.
    pub fn parse(text: &str) -> Input {
        let v: Value = serde_json::from_str(text).unwrap_or(Value::Null);
        let s = |k: &str| v.get(k).and_then(Value::as_str).map(str::to_string);
        Input {
            event: s("hook_event_name").unwrap_or_default(),
            session: s("session_id").unwrap_or_default(),
            tool: s("tool_name").unwrap_or_else(|| "command".into()),
            tool_input: v.get("tool_input").cloned(),
            transcript_path: s("transcript_path"),
            cwd: s("cwd"),
        }
    }
}

/// The answer to one hook call, if any.
pub fn answer(input: &Input, cfg: &Config) -> Option<Value> {
    match input.event.as_str() {
        "SessionStart" => session_start(cfg),
        "PreToolUse" => before_tool(cfg, input),
        "PostToolUse" => after_tool(&input.session),
        _ => None,
    }
}

/// `claude-memguard hook`. Always 0.
pub fn hook() -> i32 {
    let mut text = String::new();
    let _ = std::io::stdin().take(4 << 20).read_to_string(&mut text);
    let input = Input::parse(&text);
    if let Some(o) = answer(&input, &config()) {
        println!("{o}");
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(free: u64) -> Sample {
        Sample { total_mb: 100_000, free_mb: free, stall: None, os: None }
    }

    #[test]
    fn turned_down_twice_in_ten_minutes_is_turned_down_at_once() {
        let mut t = Told::default();
        assert!(!t.deny_at_once(1000));
        t.denied(1000);
        assert!(!t.deny_at_once(1100), "once: held again");
        t.denied(1130);
        assert!(t.deny_at_once(1200), "twice in a row: at once");
        assert!(t.deny_at_once(1130 + FAST_WITHIN));
        assert!(!t.deny_at_once(1131 + FAST_WITHIN), "ten minutes on: held again");
        t.denied(5000);
        assert_eq!(t.denied_run, 1, "a new run after a quiet ten minutes");
    }

    #[test]
    fn a_denied_command_says_dont_retry_end_the_turn_come_back_later() {
        let w = denied_words("memguard: memory on this PC is low (3 % free)", "Bash", Some(120));
        assert!(w.contains("Do NOT retry"), "{w}");
        assert!(w.contains("end your turn"), "{w}");
        assert!(w.contains("15 minutes or more"), "{w}");
        assert!(w.contains("within 120 s") && w.contains("this Bash call wasn't run"));
        assert!(denied_words("x", "Agent", None).contains("this Agent call wasn't run (not held this time)"));
    }

    #[test]
    fn flags_say_what_to_do() {
        let w = flag_words(Level::Tight, &s(15_000), None);
        assert!(w.starts_with("memguard: memory on this PC is tight (15 % free") && w.contains("one build or test run at a time"), "{w}");
        let st = State { at: now(), sessions: 9, sessions_mb: 5_222, ..Default::default() };
        assert!(flag_words(Level::Low, &s(8_000), Some(&st)).contains("; 9 Claude sessions use 5.1 GB). Builds, tests and other heavy commands wait"));
        let one = State { at: now(), sessions: 1, sessions_mb: 700, ..Default::default() };
        assert!(flag_words(Level::Out, &s(3_000), Some(&one)).contains("; 1 Claude session use 0.7 GB)"));
        let stale = State { at: 5, sessions: 9, ..Default::default() };
        assert_eq!(
            flag_words(Level::Ok, &s(50_000), Some(&stale)),
            "memguard: memory on this PC is plenty (50 % free (49 of 98 GB))",
            "a stale count isn't said"
        );
    }

    #[test]
    fn the_hooks_json_in_reads() {
        let i = Input::parse(
            r#"{"hook_event_name": "PreToolUse", "tool_name": "Bash", "session_id": "abc-123", "cwd": "/work/shop", "transcript_path": "/tmp/t.jsonl", "tool_input": {"command": "cargo test"}}"#,
        );
        assert_eq!((i.event.as_str(), i.tool.as_str(), i.session.as_str()), ("PreToolUse", "Bash", "abc-123"));
        assert_eq!(i.tool_input, Some(json!({"command": "cargo test"})));
        assert_eq!((i.transcript_path.as_deref(), i.cwd.as_deref()), (Some("/tmp/t.jsonl"), Some("/work/shop")));
        assert_eq!(who(&i), "shop (abc-123)");
        let none = Input::parse("not json");
        assert_eq!((none.event.as_str(), none.tool.as_str()), ("", "command"));
        assert_eq!(answer(&none, &Config::default()), None, "no event: nothing said");
        assert_eq!(answer(&Input { event: "Stop".into(), ..Input::default() }, &Config::default()), None, "an event that isn't ours");
        assert_eq!(who(&Input { session: "0123456789abcdef".into(), ..Input::default() }), "a session (0123456…)");
    }

    #[test]
    fn the_json_out_is_what_claude_code_reads() {
        let d = deny("why", None);
        assert_eq!(d, json!({"hookSpecificOutput": {"hookEventName": "PreToolUse", "permissionDecision": "deny", "permissionDecisionReason": "why"}}));
        assert_eq!(deny("why", Some("you".into()))["systemMessage"], "you");
        assert_eq!(context("SessionStart", "hi"), json!({"hookSpecificOutput": {"hookEventName": "SessionStart", "additionalContext": "hi"}}));
        let text = serde_json::to_string(&context("PreToolUse", "x")).unwrap();
        assert!(!text.contains("permissionDecision"), "never an allow past Claude's permissions");
    }

    #[test]
    fn a_session_is_told_only_of_its_own_recent_stops() {
        let stop = |at, claude, what: &str| Stop { at, claude, what: what.into(), mb: 31_000, free: 3.0, ..Default::default() };
        let stops = vec![stop(1000, 7, "cargo test --workspace"), stop(1000, 8, "theirs"), stop(1000, 0, "big-build.service"), stop(10, 7, "old")];
        let mine = untold(&stops, &[5, 7], 0, 1100);
        assert_eq!(
            mine.iter().map(|s| s.what.as_str()).collect::<Vec<_>>(),
            vec!["cargo test --workspace"],
            "not another session's, not a service's, not an old one"
        );
        assert!(untold(&stops, &[7], 1000, 1100).is_empty(), "told already");
        assert!(untold(&stops, &[7], 0, 1000 + TELL_FOR + 1).is_empty(), "too long ago");
        let v = stopped_words(&mine);
        let text = v["hookSpecificOutput"]["additionalContext"].as_str().unwrap();
        assert!(text.starts_with("memguard stopped `cargo test --workspace` (30 GB, at ") && text.contains("(3 % free)"), "{text}");
        assert_eq!(v["hookSpecificOutput"]["hookEventName"], "PostToolUse");
        assert!(v["systemMessage"].as_str().unwrap().ends_with(": out of memory"));
    }

    #[test]
    fn held_commands_go_one_at_a_time() {
        let dir = std::env::temp_dir().join(format!("claude-memguard-turn-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let p = dir.join("released");
        assert!(turn_at(&p, 1000), "none went before: this one goes");
        assert_eq!(std::fs::read_to_string(&p).unwrap(), "1000", "and says so");
        assert!(!turn_at(&p, 1000), "another at the same second waits");
        assert!(!turn_at(&p, 1000 + RELEASE_GAP - 1), "and until the gap's gone");
        assert!(turn_at(&p, 1000 + RELEASE_GAP), "then it goes");
        assert!(turn_at(&p, 10), "a time ahead (the clock went back) holds nothing up");
        std::fs::write(&p, "not a time").unwrap();
        assert!(turn_at(&p, 2000), "nonsense in the file holds nothing up");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_sessions_file_name_is_safe() {
        assert_eq!(session_file_name("abc-123").as_deref(), Some("abc-123"));
        assert_eq!(session_file_name("../../etc/passwd").as_deref(), Some("etcpasswd"));
        assert_eq!(session_file_name("").as_deref(), None);
        assert_eq!(session_file_name("/./").as_deref(), None);
        assert_eq!(session_file_name(&"a".repeat(100)).map(|s| s.len()), Some(64));
    }
}
