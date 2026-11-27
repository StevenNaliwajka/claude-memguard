//! `claude-memguard run`: the watcher. It looks at memory every few
//! seconds, writes the level to the state file, and when memory is out
//! stops the biggest thing a Claude session runs.

use std::path::Path;
use std::process::Command;
use std::time::{Duration, Instant, SystemTime};

use crate::memory::{config, gb, level_of, sample, Level};
use crate::platform::{alive, notify, now, stop_all};
use crate::procs::{pick, sessions_in, short, table, work_of, Proc};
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
        if last_config.elapsed() >= Duration::from_secs(30) {
            cfg = config();
            last_config = Instant::now();
        }
        if let Some(s) = sample() {
            let new = level_of(&s, &cfg, level);
            let mut procs: Option<Vec<Proc>> = None;
            if new != level {
                st.since = t;
                say(&format!("memory {}: {}", new.word(), s.words()));
                if new >= Level::Low && !warned {
                    let (n, mb) = sessions_in(procs.get_or_insert_with(table));
                    let body = format!("{}; {} Claude sessions use {}. Their new heavy commands wait until it's back.", s.words(), n, gb(mb));
                    notify(if new == Level::Out { "Out of memory" } else { "Memory is low" }, &body, new == Level::Out);
                    warned = true;
                } else if new <= Level::Tight && warned {
                    notify("Memory is back", &s.words(), false);
                    warned = false;
                }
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
                        notify(
                            "memguard stopped a command",
                            &format!("{} ({}) of {whose}: the PC was out of memory ({})", short(&w.what, 80), gb(mb), s.words()),
                            true,
                        );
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
            if t % 30 < 3 && stamp(p) != started && stamp(p).is_some() {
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
