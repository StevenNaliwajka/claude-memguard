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

/// `memguard.log`, kept under half a megabyte (the old half beside it).
fn append_log(line: &str, rotate: bool) {
    let Some(dir) = data_dir() else { return };
    let _ = std::fs::create_dir_all(&dir);
    let path = dir.join("memguard.log");
    if rotate && std::fs::metadata(&path).is_ok_and(|m| m.len() > 512 * 1024) {
        let _ = std::fs::rename(&path, dir.join("memguard.log.old"));
    }
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&path) {
        let _ = writeln!(f, "{} {line}", crate::platform::clock(now()));
    }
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
