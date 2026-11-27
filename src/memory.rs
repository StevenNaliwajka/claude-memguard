//! How much memory is left: one look (`sample`), the level it makes
//! (`level_of`), and the settings that say where each level starts.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

/// "full" pressure (percent of the last 10 s every task waited for memory)
/// that counts as running low.
pub const FULL_PRESSURE: f64 = 10.0;
/// Heavy pressure counts only with less than this left (percent of all):
/// with more, the stall is inside a cgroup with a cap of its own (a build
/// under `systemd-run -p MemoryMax=…` stalls every task in it, and the
/// system's "full" counts them), not the PC running out.
pub const PRESSED_BELOW_PERCENT: u64 = 25;

/// How much memory is left.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Level {
    #[default]
    Ok,
    Tight,
    Low,
    Out,
}

impl Level {
    pub fn word(self) -> &'static str {
        match self {
            Level::Ok => "plenty",
            Level::Tight => "tight",
            Level::Low => "low",
            Level::Out => "out",
        }
    }

    /// Its line in `status`.
    pub fn line(self) -> &'static str {
        match self {
            Level::Ok => "Memory OK",
            Level::Tight => "Memory tight",
            Level::Low => "Memory low: Claude's new heavy commands wait",
            Level::Out => "Out of memory: the biggest command is stopped",
        }
    }
}

/// config.json: what counts as tight, low and out (percent of memory
/// free), whether to stop anything, how long a new command waits, the
/// least a thing must use to be stopped, and more programs to count as
/// heavy.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub tight: f64,
    pub low: f64,
    pub out: f64,
    pub stop: bool,
    pub wait_secs: u64,
    pub stop_at_least_mb: u64,
    /// More programs to count as heavy (`heavy::heavy_command`), by name.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub heavy: Vec<String>,
}

impl Default for Config {
    fn default() -> Self {
        Config { tight: 20.0, low: 10.0, out: 5.0, stop: true, wait_secs: 120, stop_at_least_mb: 1024, heavy: Vec::new() }
    }
}

impl Config {
    /// Kept sensible whatever the file says: out < low < tight, within
    /// 0.5–99.5 %, a wait of at most 9 minutes (Claude's hook timeout is 10).
    pub fn sane(mut self) -> Config {
        let d = Config::default();
        let ok = |v: f64| v.is_finite() && (0.5..=99.5).contains(&v);
        if !(ok(self.out) && ok(self.low) && ok(self.tight) && self.out < self.low && self.low < self.tight) {
            (self.tight, self.low, self.out) = (d.tight, d.low, d.out);
        }
        self.wait_secs = self.wait_secs.min(540);
        self
    }

    /// From a config file's text: anything it doesn't say (or a file that
    /// isn't JSON) is the default.
    pub fn parse(text: &str) -> Config {
        serde_json::from_str::<Config>(text).unwrap_or_default().sane()
    }
}

/// `<config dir>/claude-memguard/config.json`.
pub fn config_file() -> Option<PathBuf> {
    crate::platform::config_base().map(|d| d.join("claude-memguard").join("config.json"))
}

pub fn config() -> Config {
    config_file().and_then(|p| std::fs::read_to_string(p).ok()).map_or_else(|| Config::default().sane(), |t| Config::parse(&t))
}

/// One look at memory.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Sample {
    pub total_mb: u64,
    pub free_mb: u64,
    /// Linux: memory pressure, "full" avg10 (percent of the last 10 s every
    /// task waited for memory).
    pub stall: Option<f64>,
    /// What the system itself says, when it says more than the numbers:
    /// macOS's pressure level, Windows' commit limit nearly reached.
    pub os: Option<Level>,
}

impl Sample {
    pub fn percent(&self) -> f64 {
        if self.total_mb == 0 {
            return 100.0;
        }
        self.free_mb.min(self.total_mb) as f64 * 100.0 / self.total_mb as f64
    }

    /// "8 % free (7.4 of 92 GB)".
    pub fn words(&self) -> String {
        format!("{:.0} % free ({} of {})", self.percent(), gb(self.free_mb).trim_end_matches(" GB"), gb(self.total_mb))
    }
}

/// The level for `s`, `was` the last one: a level is left only 2 points
/// above where it starts, so it doesn't flicker.
pub fn level_of(s: &Sample, c: &Config, was: Level) -> Level {
    let pct = s.percent();
    let under = |l: Level, at: f64| pct < at + if was >= l { 2.0 } else { 0.0 };
    let mut l = if under(Level::Out, c.out) {
        Level::Out
    } else if under(Level::Low, c.low) {
        Level::Low
    } else if under(Level::Tight, c.tight) {
        Level::Tight
    } else {
        Level::Ok
    };
    // Every task stalling for memory with under a quarter left: the PC,
    // not a capped cgroup (`PRESSED_BELOW_PERCENT`).
    if let Some(f) = s.stall {
        if pct < PRESSED_BELOW_PERCENT as f64 {
            if f >= 40.0 {
                l = l.max(Level::Out);
            } else if f >= FULL_PRESSURE {
                l = l.max(Level::Low);
            }
        }
    }
    if let Some(o) = s.os {
        l = l.max(o);
    }
    l
}

/// "full avg10" from /proc/pressure/memory's text.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub fn parse_pressure(text: &str) -> Option<f64> {
    let line = text.lines().find(|l| l.starts_with("full "))?;
    line.split_whitespace().find_map(|f| f.strip_prefix("avg10=")?.parse().ok())
}

/// A field (kB) from /proc/meminfo's text.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub fn parse_meminfo(text: &str, field: &str) -> Option<u64> {
    text.lines().find_map(|l| l.strip_prefix(field)?.strip_prefix(':')?.split_whitespace().next()?.parse().ok())
}

/// Memory free for programs, in MB, from `vm_stat`'s output: the free,
/// inactive and speculative pages (what macOS hands out without swapping),
/// at the page size its first line gives.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub fn parse_vm_stat(text: &str) -> Option<u64> {
    let page: u64 = text.split("page size of ").nth(1)?.split_whitespace().next()?.parse().ok()?;
    let pages = |name: &str| -> Option<u64> {
        text.lines().find_map(|l| l.trim().strip_prefix(name)?.strip_prefix(':')).and_then(|v| v.trim().trim_end_matches('.').parse().ok())
    };
    let free = pages("Pages free")? + pages("Pages inactive").unwrap_or(0) + pages("Pages speculative").unwrap_or(0);
    Some((free * page) >> 20)
}

#[cfg(target_os = "linux")]
pub fn sample() -> Option<Sample> {
    let meminfo = std::fs::read_to_string("/proc/meminfo").ok()?;
    let stall = std::fs::read_to_string("/proc/pressure/memory").ok().as_deref().and_then(parse_pressure);
    Some(Sample { total_mb: parse_meminfo(&meminfo, "MemTotal")? >> 10, free_mb: parse_meminfo(&meminfo, "MemAvailable")? >> 10, stall, os: None })
}

#[cfg(target_os = "macos")]
pub fn sample() -> Option<Sample> {
    let total = sysctl_u64("hw.memsize")? >> 20;
    let out = std::process::Command::new("/usr/bin/vm_stat").output().ok().filter(|o| o.status.success())?;
    let free = parse_vm_stat(&String::from_utf8_lossy(&out.stdout))?;
    // 1 normal, 2 warning, 4 critical.
    let os = match sysctl_u64("kern.memorystatus_vm_pressure_level") {
        Some(4) => Some(Level::Low),
        Some(2) => Some(Level::Tight),
        _ => None,
    };
    Some(Sample { total_mb: total, free_mb: free.min(total), stall: None, os })
}

#[cfg(target_os = "macos")]
fn sysctl_u64(name: &str) -> Option<u64> {
    let c = std::ffi::CString::new(name).ok()?;
    let mut v: u64 = 0;
    let mut len = std::mem::size_of::<u64>();
    // SAFETY: an 8-byte buffer and its length; sysctl writes at most that
    // (an int is 4 of them, the rest stays 0).
    let r = unsafe { libc::sysctlbyname(c.as_ptr(), (&mut v as *mut u64).cast(), &mut len, std::ptr::null_mut(), 0) };
    (r == 0).then_some(if len == 4 { v & 0xFFFF_FFFF } else { v })
}

#[cfg(windows)]
pub fn sample() -> Option<Sample> {
    use windows::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    let mut m = MEMORYSTATUSEX { dwLength: std::mem::size_of::<MEMORYSTATUSEX>() as u32, ..Default::default() };
    // SAFETY: the struct outlives the call, its length set as Windows asks.
    unsafe { GlobalMemoryStatusEx(&mut m) }.ok()?;
    // The commit limit (memory plus page file) reached: allocations fail
    // even with memory free.
    let commit = if m.ullTotalPageFile > 0 { m.ullAvailPageFile as f64 * 100.0 / m.ullTotalPageFile as f64 } else { 100.0 };
    let os = if commit < 3.0 {
        Some(Level::Out)
    } else if commit < 8.0 {
        Some(Level::Low)
    } else {
        None
    };
    Some(Sample { total_mb: m.ullTotalPhys >> 20, free_mb: m.ullAvailPhys >> 20, stall: None, os })
}

/// "7.4 GB", "92 GB".
pub fn gb(mb: u64) -> String {
    let g = mb as f64 / 1024.0;
    if g >= 10.0 {
        format!("{g:.0} GB")
    } else {
        format!("{g:.1} GB")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(free: u64) -> Sample {
        Sample { total_mb: 100_000, free_mb: free, stall: None, os: None }
    }

    #[test]
    fn levels_go_down_at_their_lines_and_back_up_above_them() {
        let c = Config::default();
        assert_eq!(level_of(&s(50_000), &c, Level::Ok), Level::Ok);
        assert_eq!(level_of(&s(19_000), &c, Level::Ok), Level::Tight);
        assert_eq!(level_of(&s(9_000), &c, Level::Ok), Level::Low);
        assert_eq!(level_of(&s(4_000), &c, Level::Ok), Level::Out);
        assert_eq!(level_of(&s(5_500), &c, Level::Out), Level::Out, "out until 7 %");
        assert_eq!(level_of(&s(7_500), &c, Level::Out), Level::Low);
        assert_eq!(level_of(&s(11_000), &c, Level::Low), Level::Low, "low until 12 %");
        assert_eq!(level_of(&s(12_500), &c, Level::Low), Level::Tight);
        assert_eq!(level_of(&s(21_000), &c, Level::Tight), Level::Tight);
        assert_eq!(level_of(&s(23_000), &c, Level::Tight), Level::Ok);
    }

    #[test]
    fn stalling_counts_only_when_the_pc_is_short() {
        let c = Config::default();
        let stalled = |free, f| Sample { stall: Some(f), ..s(free) };
        assert_eq!(level_of(&stalled(15_000, 50.0), &c, Level::Ok), Level::Out, "every task stalling with 15 % left");
        assert_eq!(level_of(&stalled(15_000, 15.0), &c, Level::Ok), Level::Low);
        assert_eq!(level_of(&stalled(60_000, 90.0), &c, Level::Ok), Level::Ok, "a capped build stalling, not the PC");
        assert_eq!(level_of(&Sample { os: Some(Level::Low), ..s(60_000) }, &c, Level::Ok), Level::Low, "the system says so");
        assert_eq!(level_of(&Sample { total_mb: 0, ..s(0) }, &c, Level::Ok), Level::Ok, "nothing known: plenty");
    }

    #[test]
    fn the_defaults_are_the_documented_ones() {
        let c = Config::default();
        assert_eq!((c.tight, c.low, c.out, c.stop, c.wait_secs, c.stop_at_least_mb), (20.0, 10.0, 5.0, true, 120, 1024));
        assert!(c.heavy.is_empty());
        assert_eq!(Config::parse(""), c, "an empty file");
        assert_eq!(Config::parse("{ not json"), c, "a file that isn't JSON");
        assert_eq!(Config::parse("{}"), c);
        let text = serde_json::to_string(&c).unwrap();
        assert!(!text.contains("heavy"), "an empty heavy list isn't written: {text}");
    }

    #[test]
    fn a_config_reads_and_a_nonsense_one_is_the_default() {
        let c = Config::parse(r#"{"tight": 5, "low": 10, "wait_secs": 99999}"#);
        assert_eq!((c.tight, c.low, c.out, c.wait_secs), (20.0, 10.0, 5.0, 540));
        let c: Config = serde_json::from_str(r#"{"tight": 30, "low": 15, "out": 8, "stop": false}"#).unwrap();
        assert_eq!(c.clone().sane(), c);
        let c = Config::parse(r#"{"heavy": ["big-build"], "stop_at_least_mb": 2048}"#);
        assert_eq!((c.heavy.clone(), c.stop_at_least_mb, c.tight), (vec!["big-build".to_string()], 2048, 20.0));
        assert_eq!(Config::parse(r#"{"tight": 99.9, "low": 50, "out": 1}"#).tight, 20.0, "over 99.5 %");
        assert_eq!(Config::parse(r#"{"tight": 99.5, "low": 99, "out": 2}"#).low, 99.0, "the edge is fine");
    }

    #[test]
    fn words_read_well() {
        assert_eq!(gb(7_577), "7.4 GB");
        assert_eq!(gb(94_208), "92 GB");
        assert_eq!(Sample { total_mb: 94_208, free_mb: 7_577, stall: None, os: None }.words(), "8 % free (7.4 of 92 GB)");
        assert_eq!(Level::Low.word(), "low");
        assert_eq!(serde_json::to_string(&Level::Ok).unwrap(), "\"ok\"");
    }

    #[test]
    fn the_system_files_read() {
        let p = "some avg10=0.00 avg60=0.11 avg300=0.25 total=10802631\nfull avg10=37.50 avg60=0.09 avg300=0.21 total=9410550\n";
        assert_eq!(parse_pressure(p), Some(37.5));
        let mem = "MemTotal:       96495964 kB\nMemFree: 1 kB\nMemAvailable:   77310500 kB\n";
        assert_eq!((parse_meminfo(mem, "MemTotal"), parse_meminfo(mem, "MemAvailable")), (Some(96_495_964), Some(77_310_500)));
        assert_eq!(parse_meminfo(mem, "Mem"), None);
        let vm = "Mach Virtual Memory Statistics: (page size of 16384 bytes)\nPages free:                               10000.\nPages active:                            99999.\nPages inactive:                           6000.\nPages speculative:                         384.\n";
        assert_eq!(parse_vm_stat(vm), Some(256));
        assert_eq!(parse_vm_stat("nothing"), None);
    }

    #[test]
    fn this_pc_reads() {
        let s = sample().unwrap();
        assert!(s.total_mb > 0 && s.free_mb <= s.total_mb);
    }
}
