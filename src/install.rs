//! Putting it on this PC and taking it off: Claude's hooks, the watcher
//! started at sign-in, the config file; and `status`, what's set up and
//! where memory stands.

use std::path::PathBuf;

use crate::memory::{config, config_file, gb, level_of, sample, Config, Level, Sample};
use crate::platform::{alive, clock, live_here, now};
use crate::procs::short;
use crate::settings::{hook_command, hooks_in, put_hooks, remove_hooks, settings_path};
use crate::state::{hm, read_state, write_atomic, State};
use crate::{rescue, service};

/// The program the watcher and the hooks run: this one, where it is.
pub fn program() -> PathBuf {
    let me = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("claude-memguard"));
    // A program replaced while it runs (an update) reads "… (deleted)" on Linux.
    let me = PathBuf::from(me.to_string_lossy().trim_end_matches(" (deleted)"));
    // Windows' canonical form (`\\?\C:\…`) is no path for bash: as it is there.
    if cfg!(unix) {
        std::fs::canonicalize(&me).unwrap_or(me)
    } else {
        me
    }
}

/// memguard here: what's set up, and where memory stands.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Here {
    /// Claude's hooks are in, and run this program.
    pub hooks: bool,
    /// Its hooks are in but run another copy (moved, or installed twice).
    pub hooks_elsewhere: bool,
    /// Started at sign-in (the unit, agent or Run value is there).
    pub service: bool,
    /// The watcher's last word, if it's running.
    pub state: Option<State>,
    /// Linux: the root rescue installed and running (None elsewhere).
    pub rescue: Option<bool>,
    /// Memory now (when the watcher isn't running).
    pub now: Option<Sample>,
    /// Linux: the last time the rescue restarted this PC, and what it said.
    pub rescued: Option<(u64, String)>,
}

/// For how long the first line of `status` says the rescue restarted the
/// PC (seconds); its own line says so for good.
const RESCUED_NEWS: u64 = 24 * 3600;

impl Here {
    pub fn set_up(&self) -> bool {
        self.hooks && self.service && self.state.is_some()
    }

    pub fn level(&self, cfg: &Config) -> Level {
        match (&self.state, &self.now) {
            (Some(s), _) => s.level,
            (None, Some(s)) => level_of(s, cfg, Level::Ok),
            _ => Level::Ok,
        }
    }

    /// Its first line.
    pub fn words(&self, cfg: &Config) -> String {
        if !self.hooks && !self.service && !self.hooks_elsewhere {
            let now = self.now.map(|s| format!(" · {}", s.words())).unwrap_or_default();
            return format!("Not set up · claude-memguard install keeps Claude sessions from running this PC out of memory{now}");
        }
        let mut bits = Vec::new();
        match (&self.state, &self.now) {
            (Some(s), _) => {
                bits.push(format!("{}: {}", s.level.line(), s.sample().words()));
                if s.sessions > 0 {
                    bits.push(format!("{} Claude session{} ({})", s.sessions, if s.sessions == 1 { "" } else { "s" }, gb(s.sessions_mb)));
                }
                if let Some(x) = s.stops.last().filter(|x| x.at + 3600 >= now()) {
                    bits.push(format!("stopped {} at {}", short(&x.what, 40), hm(x.at)));
                }
            }
            (None, n) => {
                if let Some(s) = n {
                    bits.push(format!("{}: {}", self.level(cfg).line(), s.words()));
                }
                bits.push("Not watching: claude-memguard install starts it again".into());
            }
        }
        if self.hooks_elsewhere {
            bits.push("Claude's hooks run another copy: claude-memguard install points them here".into());
        } else if !self.hooks {
            bits.push("Claude's hooks are missing: claude-memguard install puts them back".into());
        }
        if let Some((at, _)) = self.rescued.as_ref().filter(|(at, _)| at + RESCUED_NEWS >= now()) {
            bits.push(format!("the rescue restarted this PC at {} (memory ran out)", clock(*at)));
        }
        if self.rescue == Some(false) {
            bits.push("restart-when-stuck not set up (claude-memguard rescue install)".into());
        }
        bits.join(" · ")
    }

    /// Something to do here.
    pub fn needs_you(&self) -> bool {
        !self.set_up() || self.hooks_elsewhere
    }
}

pub fn look() -> Here {
    let cmd = settings_path().and_then(|p| hooks_in(&p));
    let ours = hook_command(&program());
    let st = read_state().filter(|s| s.fresh(now()) && alive(s.pid));
    Here {
        hooks: cmd.as_deref() == Some(ours.as_str()),
        hooks_elsewhere: cmd.as_deref().is_some_and(|c| c != ours),
        service: service::installed(),
        now: if st.is_none() { sample() } else { None },
        state: st,
        rescue: rescue::status(),
        rescued: rescue::last_reboot(),
    }
}

/// Put it here: the config file (if there's none), Claude's hooks, and the
/// watcher started at sign-in and now (`start`, on the account's own home
/// only). What was done, in words; Err only when nothing of it could be.
pub fn install(start: bool) -> Result<Vec<String>, String> {
    let exe = program();
    let cfg = config();
    let mut said = Vec::new();
    if let Some(p) = config_file().filter(|p| !p.exists()) {
        if let Ok(text) = serde_json::to_string_pretty(&Config::default()) {
            write_atomic(&p, (text + "\n").as_bytes())?;
            said.push(format!("settings written ({})", p.display()));
        }
    }
    let settings = settings_path().ok_or("no Claude folder (set HOME or CLAUDE_CONFIG_DIR)")?;
    if put_hooks(&settings, &exe, &cfg)? {
        said.push(format!("Claude's hooks put in ({})", settings.display()));
    } else {
        said.push("Claude's hooks were in already".into());
    }
    let live = start && live_here();
    said.push(service::install(&exe, live)?);
    if start && !live {
        said.push("nothing started: not this account's own home (or CLAUDE_MEMGUARD_FILES_ONLY)".into());
    }
    if rescue::status() == Some(false) && live {
        said.push("Linux's last resort isn't set up: claude-memguard rescue install (root)".into());
    }
    Ok(said)
}

/// Take it off: Claude's hooks, the watcher (and on Linux the rescue, with
/// root's say, if it's there). The config file and log stay.
pub fn uninstall() -> Result<Vec<String>, String> {
    let live = live_here();
    let mut said = Vec::new();
    if let Some(p) = settings_path() {
        if remove_hooks(&p)? {
            said.push(format!("Claude's hooks taken out ({})", p.display()));
        }
    }
    if service::remove(live)? {
        said.push("the watcher stopped and taken off sign-in".into());
    }
    // Windows: the Run key's watcher runs on; stop it (macOS's and Linux's
    // went with their service). Only on the account's own home.
    if cfg!(windows) && live {
        if let Some(st) = read_state().filter(|s| s.pid > 1 && s.pid != std::process::id() && s.fresh(now()) && alive(s.pid)) {
            crate::platform::stop_all(&[st.pid]);
        }
    }
    if live && rescue::present() {
        match rescue::remove(true) {
            Ok(true) => said.push(format!("{} removed", rescue::UNIT_NAME)),
            Ok(false) => {}
            Err(e) => said.push(format!("{} is still installed: {e} (claude-memguard rescue uninstall)", rescue::UNIT_NAME)),
        }
    }
    if said.is_empty() {
        said.push("claude-memguard wasn't set up here".into());
    }
    Ok(said)
}

/// `status`'s lines, and whether something needs doing.
pub fn status_lines() -> (Vec<String>, bool) {
    let h = look();
    let cfg = config();
    let mut out = vec![h.words(&cfg)];
    out.push(format!(
        "  levels           tight < {:.0} % free · low < {:.0} % (new heavy commands wait up to {} s) · out < {:.0} % ({})",
        cfg.tight,
        cfg.low,
        cfg.wait_secs,
        cfg.out,
        if cfg.stop { format!("stops the biggest command of {} or more", gb(cfg.stop_at_least_mb)) } else { "stops nothing".into() }
    ));
    if let Some(p) = config_file() {
        out.push(format!("  settings         {}", p.display()));
    }
    if let Some(p) = settings_path() {
        out.push(format!("  Claude settings  {}", p.display()));
    }
    out.push(format!(
        "  Claude's hooks   {}",
        if h.hooks {
            "in"
        } else if h.hooks_elsewhere {
            "in, but running another copy"
        } else {
            "not in"
        }
    ));
    out.push(format!(
        "  watcher          {}",
        match (&h.state, h.service) {
            (Some(s), _) => format!("running (pid {}, state {})", s.pid, s.version),
            (None, true) => format!("set to start at sign-in ({}), not running", service::where_()),
            (None, false) => "not set up".into(),
        }
    ));
    if let Some(r) = h.rescue {
        out.push(format!(
            "  rescue (root)    {}",
            if r { format!("{} running", rescue::UNIT_NAME) } else { "not installed (claude-memguard rescue install)".into() }
        ));
    }
    if let Some((at, said)) = &h.rescued {
        out.push(format!("  last rescue      {} restarted this PC: {}", clock(*at), short(said, 160)));
    }
    if let Some((at, why)) = crate::state::notify_problem() {
        out.push(format!("  notifications    none shown since {}: {why}", clock(at)));
    }
    if let Some(d) = crate::state::data_dir() {
        out.push(format!("  log              {}", d.join("memguard.log").display()));
    }
    if let Some(s) = &h.state {
        for x in s.stops.iter().rev().take(5) {
            out.push(format!("  stopped          {} {} ({}): {}", clock(x.at), x.top, gb(x.mb), short(&x.what, 80)));
        }
    }
    (out, h.needs_you())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn its_first_line_says_whats_left_to_do() {
        let cfg = Config::default();
        assert!(Here::default().words(&cfg).starts_with("Not set up"));
        let st = State { at: now(), level: Level::Tight, free_mb: 15_000, total_mb: 100_000, sessions: 2, sessions_mb: 900, ..Default::default() };
        let h = Here { hooks: true, service: true, state: Some(st), rescue: Some(true), now: None, hooks_elsewhere: false, rescued: None };
        assert!(h.set_up() && !h.needs_you());
        assert_eq!(h.words(&cfg), "Memory tight: 15 % free (15 of 98 GB) · 2 Claude sessions (0.9 GB)");
        let h = Here { rescued: Some((now() - 3600, rescue::MARK.to_string())), ..h };
        assert!(h.words(&cfg).ends_with(&format!(" · the rescue restarted this PC at {} (memory ran out)", clock(now() - 3600))), "{}", h.words(&cfg));
        assert!(!h.needs_you(), "nothing to do about it");
        let h = Here { rescued: Some((now() - 2 * RESCUED_NEWS, rescue::MARK.to_string())), ..h };
        assert!(!h.words(&cfg).contains("rescue"), "two days on, only its own line says so: {}", h.words(&cfg));
        let h = Here { rescue: Some(false), ..h };
        assert!(!h.needs_you(), "the rescue is optional");
        assert!(h.words(&cfg).ends_with("restart-when-stuck not set up (claude-memguard rescue install)"));
        let h = Here { state: None, now: Some(Sample { total_mb: 100_000, free_mb: 50_000, stall: None, os: None }), ..h };
        assert!(h.needs_you());
        assert!(h.words(&cfg).starts_with("Memory OK: 50 % free") && h.words(&cfg).contains("Not watching"), "{}", h.words(&cfg));
        let h = Here { hooks: false, hooks_elsewhere: true, ..h };
        assert!(h.needs_you() && h.words(&cfg).contains("another copy"));
    }
}
