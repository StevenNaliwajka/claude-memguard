//! What the watcher writes (`state.json`) and the hook reads, and the log.

use std::io::Write;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::memory::{Level, Sample};
use crate::platform::now;

/// The state's format (in its state; `status` says it).
pub const VERSION: u32 = 1;
/// A state older than this (seconds): the watcher isn't running.
const STALE: u64 = 20;

/// What the watcher wrote last.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct State {
    pub version: u32,
    pub pid: u32,
    /// The watcher's program file.
    pub exe: String,
    /// When (Unix seconds).
    pub at: u64,
    pub level: Level,
    /// Since when it's been at this level.
    pub since: u64,
    pub free_mb: u64,
    pub total_mb: u64,
    pub stall: Option<f64>,
    /// Claude Code's sessions running, and what they use themselves.
    pub sessions: u32,
    pub sessions_mb: u64,
    /// What it stopped, newest last.
    pub stops: Vec<Stop>,
}

/// One thing memguard stopped.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Stop {
    pub at: u64,
    /// Its first process (a Claude shell, or a service's first).
    pub pid: u32,
    /// The Claude session it ran under (0: a background service's).
    pub claude: u32,
    /// What it was: the command, or the service's name.
    pub what: String,
    /// Its biggest process's name.
    pub top: String,
    pub mb: u64,
    /// Memory free when it was stopped (percent).
    pub free: f64,
}

impl State {
    pub fn fresh(&self, now: u64) -> bool {
        self.at + STALE >= now && self.at <= now + STALE
    }

    pub fn sample(&self) -> Sample {
        Sample { total_mb: self.total_mb, free_mb: self.free_mb, stall: self.stall, os: None }
    }
}

/// `<local data>/claude-memguard`: the state, the log, what each session
/// was told.
pub fn data_dir() -> Option<PathBuf> {
    crate::platform::local_data().map(|d| d.join("claude-memguard"))
}

pub fn read_state() -> Option<State> {
    serde_json::from_str(&std::fs::read_to_string(data_dir()?.join("state.json")).ok()?).ok()
}

/// Whole, beside it then renamed in: a hook never reads half of one.
pub fn write_atomic(path: &Path, bytes: &[u8]) -> Result<(), String> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    }
    let tmp = path.with_extension(format!("tmp{}", std::process::id()));
    std::fs::write(&tmp, bytes).map_err(|e| format!("{}: {e}", tmp.display()))?;
    std::fs::rename(&tmp, path).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        format!("{}: {e}", path.display())
    })
}

pub fn write_state(s: &State) {
    if let (Some(dir), Ok(text)) = (data_dir(), serde_json::to_string(s)) {
        let _ = write_atomic(&dir.join("state.json"), text.as_bytes());
    }
}

/// "16:40", this PC's time.
pub fn hm(t: u64) -> String {
    let c = crate::platform::clock(t);
    c.get(11..16).unwrap_or(&c).to_string()
}

/// The log is kept under this (bytes), the older half beside it
/// (`memguard.log.old`).
const LOG_MAX: u64 = 512 * 1024;

/// `memguard.log`, kept under half a megabyte (`append_to`).
fn append_log(line: &str, rotate: bool) {
    let Some(dir) = data_dir() else { return };
    let _ = std::fs::create_dir_all(&dir);
    append_to(&dir.join("memguard.log"), &format!("{} {line}", crate::platform::clock(now())), rotate);
}

/// A line at the end of the log at `path`; `rotate`: one over `LOG_MAX`
/// is moved aside first (`<path>.old`, replacing the one there).
fn append_to(path: &Path, line: &str, rotate: bool) {
    if rotate && std::fs::metadata(path).is_ok_and(|m| m.len() > LOG_MAX) {
        let _ = std::fs::rename(path, path.with_extension("log.old"));
    }
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
        let _ = writeln!(f, "{line}");
    }
}

/// `<local data>/claude-memguard/notify-failed`: why the last desktop
/// notification couldn't be shown, until one is.
fn notify_failed_file() -> Option<PathBuf> {
    data_dir().map(|d| d.join("notify-failed"))
}

/// A notification's outcome (`platform::notify`): one that couldn't be
/// shown is logged, once for as long as it's for the same reason (the file
/// says when and why), and `status` says so; one shown clears it.
#[cfg_attr(windows, allow(dead_code))]
pub fn notified(outcome: Result<(), String>) {
    let Some(p) = notify_failed_file() else { return };
    match outcome {
        Ok(()) => {
            if p.exists() {
                let _ = std::fs::remove_file(&p);
                log_only("desktop notifications are shown again");
            }
        }
        Err(why) => {
            if notify_problem().is_some_and(|(_, was)| was == why) {
                return;
            }
            log_only(&format!("desktop notifications can't be shown: {why} (the log has what they'd say)"));
            let _ = write_atomic(&p, format!("{} {why}", now()).as_bytes());
        }
    }
}

/// Since when, and why, desktop notifications can't be shown, if they can't.
pub fn notify_problem() -> Option<(u64, String)> {
    let text = std::fs::read_to_string(notify_failed_file()?).ok()?;
    let (at, why) = text.trim().split_once(' ')?;
    Some((at.parse().ok()?, why.to_string()))
}

/// A line in the log (and, on Linux, the journal: the service's output,
/// tagged `claude-memguard`).
pub fn say(line: &str) {
    if cfg!(target_os = "linux") {
        println!("{line}");
        let _ = std::io::stdout().flush();
    }
    append_log(line, true);
}

/// A line in the log only: the hook's output is Claude's to read.
pub fn log_only(line: &str) {
    append_log(line, false);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_state_reads_back() {
        let st = State {
            version: VERSION,
            pid: 7,
            at: 100,
            level: Level::Low,
            free_mb: 9,
            total_mb: 100,
            stops: vec![Stop { at: 90, what: "x".into(), ..Default::default() }],
            ..Default::default()
        };
        let back: State = serde_json::from_str(&serde_json::to_string(&st).unwrap()).unwrap();
        assert_eq!(back, st);
        assert!(st.fresh(110) && st.fresh(81) && !st.fresh(79) && !st.fresh(121), "fresh within 20 s either way");
        assert!(serde_json::to_string(&st).unwrap().contains("\"level\":\"low\""));
        let partial: State = serde_json::from_str(r#"{"pid": 1, "stops": [{"what": "x"}]}"#).unwrap();
        assert_eq!((partial.pid, partial.level, partial.stops[0].mb), (1, Level::Ok, 0), "what it doesn't say is the default");
    }

    #[test]
    fn the_log_is_moved_aside_when_it_grows_too_big() {
        let dir = std::env::temp_dir().join(format!("claude-memguard-log-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let log = dir.join("memguard.log");
        let old = dir.join("memguard.log.old");
        append_to(&log, "first", true);
        append_to(&log, "second", true);
        assert_eq!(std::fs::read_to_string(&log).unwrap(), "first\nsecond\n");
        assert!(!old.exists(), "small: kept where it is");
        std::fs::write(&old, "older still").unwrap();
        std::fs::write(&log, "x".repeat(LOG_MAX as usize + 1)).unwrap();
        append_to(&log, "not rotated by the hook", false);
        assert!(std::fs::metadata(&log).unwrap().len() > LOG_MAX, "the hook's lines (rotate false) never move it");
        append_to(&log, "after", true);
        assert_eq!(std::fs::read_to_string(&log).unwrap(), "after\n", "a new log begins");
        let moved = std::fs::read_to_string(&old).unwrap();
        assert!(moved.starts_with("xxx") && moved.ends_with("not rotated by the hook\n"), "the big one beside it, the older one replaced");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_write_is_whole() {
        let dir = std::env::temp_dir().join(format!("claude-memguard-atomic-{}", std::process::id()));
        let p = dir.join("a").join("b.json");
        write_atomic(&p, b"{}").unwrap();
        write_atomic(&p, b"[1]").unwrap();
        assert_eq!(std::fs::read_to_string(&p).unwrap(), "[1]");
        assert_eq!(std::fs::read_dir(p.parent().unwrap()).unwrap().count(), 1, "nothing left beside it");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
