//! `claude-memguard run`: the watcher. It looks at memory every few
//! seconds, writes the level to the state file, and when memory is out
//! stops the biggest thing a Claude session runs.

use std::path::Path;
use std::process::Command;
use std::time::{Duration, Instant, SystemTime};

use crate::memory::{config, config_file, gb, level_of, sample, Level, Sample};
use crate::platform::{alive, notify, now, stop_all};
use crate::procs::{pick, sessions_in, short, table, work_of, Proc, Work};
use crate::state::{data_dir, read_state, say, write_state, Stop, VERSION};

/// Look this often; while memory is low, every second.
const EVERY: Duration = Duration::from_secs(3);
const EVERY_PRESSED: Duration = Duration::from_secs(1);
/// Between two stops (seconds): what was stopped needs a moment to go.
const STOP_GAP: u64 = 15;
/// Count Claude's sessions this often (seconds).
const COUNT_EVERY: u64 = 15;
/// Stops remembered.
const KEEP_STOPS: usize = 20;
/// The config file is read again when it changes, and this often anyway.
const RELOAD_EVERY: Duration = Duration::from_secs(30);

/// A desktop notification: its title, body, and whether it's urgent.
pub type Notice = (&'static str, String, bool);

/// What's said on the desktop when memory goes from one level to another
/// (`warned`: low was said and back wasn't yet; `sessions`: how many Claude
/// sessions, and what they use, MB), and whether low is said now.
pub fn level_notice(new: Level, warned: bool, s: &Sample, sessions: impl FnOnce() -> (u32, u64)) -> (Option<Notice>, bool) {
    if new >= Level::Low && !warned {
        let (n, mb) = sessions();
        let body = format!("{}; {} Claude sessions use {}. Their new heavy commands wait until it's back.", s.words(), n, gb(mb));
        (Some((if new == Level::Out { "Out of memory" } else { "Memory is low" }, body, new == Level::Out)), true)
    } else if new <= Level::Tight && warned {
        (Some(("Memory is back", s.words(), false)), false)
    } else {
        (None, warned)
    }
}

/// What's said on the desktop when `w` is stopped.
pub fn stop_notice(w: &Work, s: &Sample) -> Notice {
    let whose = if w.claude == 0 { "a background service".to_string() } else { format!("Claude session {}", w.claude) };
    ("memguard stopped a command", format!("{} ({}) of {whose}: the PC was out of memory ({})", short(&w.what, 80), gb(w.kb >> 10), s.words()), true)
}

/// Whether to start again on an update: the program file isn't what it was
/// at the start (`started`), and it's the same as a look ago (`last`), so
/// it isn't still being written.
pub fn updated(started: Option<(u64, SystemTime)>, last: Option<(u64, SystemTime)>, now: Option<(u64, SystemTime)>) -> bool {
    now.is_some() && now != started && now == last
}

/// The program file's size and time: a new one (an update) is noticed.
fn stamp(p: &Path) -> Option<(u64, SystemTime)> {
    let m = std::fs::metadata(p).ok()?;
    Some((m.len(), m.modified().ok()?))
}

/// Started by the system's own service manager (which starts it again when
/// it ends).
fn managed() -> bool {
    std::env::var_os("INVOCATION_ID").is_some() || std::env::var("XPC_SERVICE_NAME").is_ok_and(|n| n == crate::service::AGENT_LABEL)
}

/// Watch until stopped. Exits (to be started again on the new one) when
/// the program file is replaced by an update.
pub fn run() -> i32 {
    // Windows: the Run key's console window goes (one in a shell stays).
    crate::platform::leave_own_console();
    if data_dir().is_none() {
        eprintln!("claude-memguard: no local data folder");
        return 1;
    }
    let me = std::process::id();
    let mut st = read_state().unwrap_or_default();
    if st.pid != me && st.fresh(now()) && alive(st.pid) {
        say(&format!("another memguard is already watching (pid {}): leaving it to that one", st.pid));
        if managed() {
            // Started again a few seconds on, until that one ends.
            std::thread::sleep(Duration::from_secs(30));
        }
        return 0;
    }
    let exe = std::env::current_exe().ok();
    let started = exe.as_deref().and_then(stamp);
    let mut last_look = started;
    let conf_stamp = || config_file().as_deref().and_then(stamp);
    let mut cfg_was = conf_stamp();
    let mut cfg = config();
    st.version = VERSION;
    st.pid = me;
    st.exe = exe.as_deref().map(|p| p.to_string_lossy().into_owned()).unwrap_or_default();
    st.stops.retain(|s| s.at + 86_400 >= now());
    let mut level = Level::Ok;
    let mut last_stop = 0u64;
    let mut last_count = 0u64;
    let mut last_config = Instant::now();
    let mut said_nothing = false;
    let mut warned = false;
    say(&format!(
        "watching (claude-memguard {}): tight under {:.0} % free, low under {:.0} % (Claude's new heavy commands wait), out under {:.0} % ({})",
        env!("CARGO_PKG_VERSION"),
        cfg.tight,
        cfg.low,
        cfg.out,
        if cfg.stop {
            format!("the biggest command a Claude session runs is stopped, if it uses {} or more", gb(cfg.stop_at_least_mb))
        } else {
            "nothing is stopped".to_string()
        }
    ));
    loop {
        let t = now();
        let cfg_now = conf_stamp();
        if cfg_now != cfg_was || last_config.elapsed() >= RELOAD_EVERY {
            let new = config();
            if new != cfg {
                say(&format!(
                    "settings read again: tight under {:.0} % free, low under {:.0} %, out under {:.0} % ({})",
                    new.tight,
                    new.low,
                    new.out,
                    if new.stop { format!("stops the biggest command of {} or more", gb(new.stop_at_least_mb)) } else { "stops nothing".into() }
                ));
            }
            (cfg, cfg_was, last_config) = (new, cfg_now, Instant::now());
        }
        if let Some(s) = sample() {
            let new = level_of(&s, &cfg, level);
            let mut procs: Option<Vec<Proc>> = None;
            if new != level {
                st.since = t;
                say(&format!("memory {}: {}", new.word(), s.words()));
                let (notice, w) = level_notice(new, warned, &s, || sessions_in(procs.get_or_insert_with(table)));
                if let Some((title, body, urgent)) = notice {
                    notify(title, &body, urgent);
                }
                warned = w;
                level = new;
            }
            st.level = level;
            (st.free_mb, st.total_mb, st.stall) = (s.free_mb, s.total_mb, s.stall);
            if level == Level::Out && cfg.stop && t >= last_stop + STOP_GAP {
                let all = procs.get_or_insert_with(table);
                let work = work_of(all);
                match pick(&work, cfg.stop_at_least_mb * 1024) {
                    Some(w) => {
                        let gone = stop_all(&w.pids);
                        let mb = w.kb >> 10;
                        let whose = if w.claude == 0 { "a background service".to_string() } else { format!("Claude session {}", w.claude) };
                        say(&format!(
                            "out of memory ({}): stopped {} of {whose}: {} ({gone} of {} processes, {}, mostly {})",
                            s.words(),
                            w.root,
                            w.what,
                            w.pids.len(),
                            gb(mb),
                            w.top
                        ));
                        let (title, body, urgent) = stop_notice(w, &s);
                        notify(title, &body, urgent);
                        st.stops.push(Stop { at: t, pid: w.root, claude: w.claude, what: w.what.clone(), top: w.top.clone(), mb, free: s.percent() });
                        if st.stops.len() > KEEP_STOPS {
                            st.stops.remove(0);
                        }
                        last_stop = t;
                        said_nothing = false;
                    }
                    None if !said_nothing => {
                        say(&format!(
                            "out of memory ({}), and nothing a Claude session runs uses {} or more: left to the system (systemd-oomd, the kernel{})",
                            s.words(),
                            gb(cfg.stop_at_least_mb),
                            if cfg!(target_os = "linux") { ", claude-memguard-rescue" } else { "" }
                        ));
                        said_nothing = true;
                    }
                    None => {}
                }
            }
            if level < Level::Out {
                said_nothing = false;
            }
            if let Some(all) = &procs {
                (st.sessions, st.sessions_mb) = sessions_in(all);
                last_count = t;
            } else if t >= last_count + COUNT_EVERY {
                (st.sessions, st.sessions_mb) = sessions_in(&table());
                last_count = t;
            }
        }
        st.at = t;
        write_state(&st);
        if let Some(p) = &exe {
            let look = stamp(p);
            let new = updated(started, last_look, look);
            last_look = look;
            if new {
                say("claude-memguard was updated: the watcher starts again on the new one");
                if !managed() {
                    let _ = spawn(p);
                }
                return 0;
            }
        }
        std::thread::sleep(if level >= Level::Low { EVERY_PRESSED } else { EVERY });
    }
}

/// Start `exe run` on its own (no window, not a child of this).
pub fn spawn(exe: &Path) -> Result<(), String> {
    let mut cmd = Command::new(exe);
    cmd.arg("run").stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null());
    crate::platform::no_window(&mut cmd);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP | CREATE_NO_WINDOW.
        cmd.creation_flags(0x0000_0008 | 0x0000_0200 | 0x0800_0000);
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    cmd.spawn().map(|_| ()).map_err(|e| format!("couldn't start the watcher: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(free: u64) -> Sample {
        Sample { total_mb: 100_000, free_mb: free, stall: None, os: None }
    }

    #[test]
    fn low_out_and_back_are_each_said_once() {
        let none = || -> (u32, u64) { panic!("sessions are counted only when low is said") };
        let (n, warned) = level_notice(Level::Tight, false, &s(15_000), none);
        assert_eq!((n, warned), (None, false), "tight: nothing on the desktop");
        let (n, warned) = level_notice(Level::Low, false, &s(8_000), || (4, 3_072));
        let (title, body, urgent) = n.unwrap();
        assert_eq!((title, urgent, warned), ("Memory is low", false, true));
        assert_eq!(body, "8 % free (7.8 of 98 GB); 4 Claude sessions use 3.0 GB. Their new heavy commands wait until it's back.");
        assert_eq!(level_notice(Level::Out, true, &s(3_000), none), (None, true), "low was said: out isn't said again");
        let (n, warned) = level_notice(Level::Out, false, &s(3_000), || (1, 512));
        assert_eq!((n.as_ref().map(|n| (n.0, n.2)), warned), (Some(("Out of memory", true)), true), "straight to out: urgent");
        assert_eq!(level_notice(Level::Low, true, &s(9_000), none), (None, true));
        let (n, warned) = level_notice(Level::Tight, true, &s(14_000), none);
        assert_eq!((n, warned), (Some(("Memory is back", "14 % free (14 of 98 GB)".to_string(), false)), false));
        assert_eq!(level_notice(Level::Ok, false, &s(50_000), none), (None, false), "back was said already");
    }

    #[test]
    fn a_stop_is_said_with_whose_it_was() {
        let w = Work { claude: 4242, root: 7, pids: vec![7, 8], kb: 9 << 20, what: "cargo test --workspace".into(), top: "rustc".into() };
        let (title, body, urgent) = stop_notice(&w, &s(3_000));
        assert_eq!((title, urgent), ("memguard stopped a command", true));
        assert_eq!(body, "cargo test --workspace (9.0 GB) of Claude session 4242: the PC was out of memory (3 % free (2.9 of 98 GB))");
        let svc = Work { claude: 0, what: "big-build.service".into(), ..w };
        assert!(stop_notice(&svc, &s(3_000)).1.starts_with("big-build.service (9.0 GB) of a background service:"));
    }

    #[test]
    fn an_update_restarts_it_once_the_file_is_written() {
        let t0 = SystemTime::UNIX_EPOCH;
        let t1 = t0 + Duration::from_secs(60);
        let old = Some((100, t0));
        let new = Some((200, t1));
        assert!(!updated(old, old, old), "the same file");
        assert!(!updated(old, old, new), "just changed: maybe still being written");
        assert!(updated(old, new, new), "changed and the same a look on");
        assert!(!updated(old, Some((150, t1)), new), "still growing");
        assert!(!updated(old, None, None), "gone for now: kept watching");
        assert!(updated(None, new, new), "no stamp at the start: a file there now is new");
    }

    /// The watcher's stop, on a made-up process table whose only command is
    /// a child process this test started: it's picked and stopped (and
    /// nothing else: no real process is in the table but the child).
    #[test]
    fn the_biggest_command_is_stopped() {
        #[cfg(unix)]
        let mut child = Command::new("sleep").arg("60").spawn().unwrap();
        #[cfg(windows)]
        let mut child = Command::new("ping").args(["-n", "60", "127.0.0.1"]).stdout(std::process::Stdio::null()).spawn().unwrap();
        let pid = child.id();
        let shell = "/bin/bash -c source /h/.claude/shell-snapshots/s.sh && eval 'sleep 60' < /dev/null";
        // The session's pid is no process's (the table is made up); only
        // what's under its shell is ever stopped.
        let table = vec![
            Proc { pid: u32::MAX - 1, ppid: 1, kb: 600 << 10, name: "claude".into(), cmd: "claude".into(), unit: None },
            Proc { pid, ppid: u32::MAX - 1, kb: 2 << 20, name: "bash".into(), cmd: shell.into(), unit: None },
        ];
        let work = work_of(&table);
        let w = pick(&work, 1024 * 1024).expect("2 GB under a Claude shell is picked");
        assert_eq!((w.pids.clone(), w.claude, w.what.as_str()), (vec![pid], u32::MAX - 1, "sleep 60"), "only the test's child");
        assert!(alive(pid));
        assert_eq!(stop_all(&w.pids), 1, "stopped");
        let start = Instant::now();
        let status = loop {
            if let Some(st) = child.try_wait().unwrap() {
                break st;
            }
            assert!(start.elapsed() < Duration::from_secs(10), "it went");
            std::thread::sleep(Duration::from_millis(50));
        };
        assert!(!status.success(), "killed, not ended on its own: {status:?}");
        #[cfg(unix)]
        {
            use std::os::unix::process::ExitStatusExt;
            assert_eq!(status.signal(), Some(libc::SIGKILL));
        }
        assert_eq!(pick(&work, 3 << 20), None, "smaller than the least to stop: left be");
    }
}
