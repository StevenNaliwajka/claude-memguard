//! claude-memguard: keeps a PC running many Claude Code sessions from
//! running out of memory.
//!
//! **The flag.** A watcher (`claude-memguard run`, started at sign-in: a
//! systemd user service on Linux, a LaunchAgent on macOS, the Run key on
//! Windows) looks at memory every few seconds and writes where it stands to
//! `<local data>/claude-memguard/state.json`: plenty, **tight** (under 20 %
//! of memory free), **low** (under 10 %) or **out** (under 5 %, or on Linux
//! the kernel's memory pressure says every task is stalling). Free is what
//! the system can hand out without swapping: Linux's `MemAvailable`,
//! macOS's free, inactive and speculative pages (and its own pressure
//! level), Windows' available physical memory (and its commit limit).
//!
//! **Claude Code reads it** through hooks `claude-memguard install` puts in
//! Claude's `settings.json` (`"<this program>" hook`, one command for three
//! events), so the sessions themselves hold back:
//!
//! - *SessionStart*: a session that starts while memory is tight or worse is
//!   told so, and to keep builds and tests modest.
//! - *PreToolUse* (Bash, PowerShell, subagents, workflows): while memory is
//!   low, a new **heavy** command (a build, a test run, a container build,
//!   a subagent: `heavy::heavy_command`) **waits** (up to 2 minutes) until
//!   memory is back, then goes, one session every few seconds so they don't
//!   all start at once; still low after that, it isn't run and Claude is
//!   told not to try again but to end its turn and come back in 15 minutes
//!   or more. Denied twice in a row within 10 minutes, a session's next
//!   heavy command is denied at once, without the wait (otherwise a session
//!   that keeps retrying spends hours held). Light ones (`free`, `cat`,
//!   `git status`, an ssh check) always go. While tight, Claude is reminded
//!   (at most every 15 minutes a session).
//!
//!   The same hook is the **goal-loop watchdog**: a session its `/goal`
//!   has re-prompted 5 times in 10 minutes with no file edited since
//!   (`transcript::goal_loop`, from the end of its transcript) has its
//!   command turned down and is told to say in one line what it needs from
//!   you and stop; you get one desktop notification a session an hour.
//! - *PostToolUse*: a command memguard stopped (below) is explained to the
//!   session that ran it.
//!
//! The hooks never allow anything past Claude's own permissions: the
//! answer is a deny, a note for Claude, or nothing. Anyone else's hooks in
//! `settings.json` are left as they are (`settings::is_ours`).
//!
//! **Out of memory**: the watcher stops the biggest thing a Claude session
//! is running (at least 1 GB): one of Claude's own shells with everything
//! under it (a `cargo test`, a runaway script), or on Linux a background
//! job in a `systemd-run --user` service (where sessions put long builds),
//! never a Claude session itself, the desktop, its apps (`app-….service`)
//! or memguard. That's before systemd-oomd would end the whole terminal
//! with every session in it. It says so (a desktop notification, the log,
//! and the session's PostToolUse).
//!
//! **Linux's last resort** (root, `claude-memguard-rescue.service`, a short
//! bash script that only reads /proc): memory gone (under 3 %) while the PC
//! stalls for it (every task, "full" pressure 30; most, "some" 50: running
//! VM vCPUs hold "full" low; or swap used up) for 30 s asks the kernel's
//! OOM killer (the highest oom_score: background VMs and CI before the
//! desktop), again every 15 s; for 90 s it logs `rebooting: memory ran out
//! …` to the journal and restarts the PC before it freezes for good.
//! `claude-memguard rescue install` sets it up: root once, `sudo -n`, else
//! pkexec's password prompt.
//!
//! Settings (the thresholds, whether to stop anything, how long a command
//! waits) are in `<config>/claude-memguard/config.json`; the log is
//! `<local data>/claude-memguard/memguard.log` (Linux: the journal too,
//! `journalctl --user -t claude-memguard`).
//!
//! A home that isn't the account's own (a test's: `$HOME`, Windows'
//! `%USERPROFILE%`), or `CLAUDE_MEMGUARD_FILES_ONLY=1`, gets files only: no
//! service started, no registry, no root, no notification.
//! `CLAUDE_MEMGUARD_NO_ROOT=1` never asks for root;
//! `CLAUDE_MEMGUARD_GOAL_WATCH=off` turns the goal watchdog off;
//! `CLAUDE_MEMGUARD_NOTIFY=off` shows no notifications (`on`: even with
//! files only).

mod heavy;
mod hook;
mod install;
mod memory;
mod platform;
mod procs;
mod rescue;
mod service;
mod settings;
mod state;
mod transcript;
mod watcher;

const HELP: &str = "claude-memguard: keeps a PC running many Claude Code sessions from running out of memory

Usage: claude-memguard <command>

Commands:
  install [--no-start]   Put the hooks in Claude Code's settings.json and start the
                         watcher at sign-in (--no-start: write the files, start nothing)
  uninstall              Take the hooks out and stop the watcher (your other hooks stay)
  status                 What's set up and where memory stands (exit 1: something to do)
  run                    The watcher itself (the service runs this)
  hook                   Claude Code's hook: its JSON on stdin (the hooks run this)
  rescue install         Linux: install the root last-resort unit (asks for root)
  rescue uninstall       Linux: remove it
  -h, --help             This
  -V, --version          The version

Settings: <config dir>/claude-memguard/config.json (see the README).
Claude Code's folder: $CLAUDE_CONFIG_DIR, else ~/.claude.";

fn print_all(lines: &[String]) {
    for l in lines {
        println!("{l}");
    }
}

fn cli(args: &[String]) -> i32 {
    let words: Vec<&str> = args.iter().map(String::as_str).collect();
    match words.as_slice() {
        [] | ["-h"] | ["--help"] | ["help"] => {
            println!("{HELP}");
            0
        }
        ["-V"] | ["--version"] | ["version"] => {
            println!("claude-memguard {}", env!("CARGO_PKG_VERSION"));
            0
        }
        ["status"] => {
            let (lines, needs_you) = install::status_lines();
            print_all(&lines);
            i32::from(needs_you)
        }
        ["install", rest @ ..] if rest.iter().all(|a| *a == "--no-start") => match install::install(rest.is_empty()) {
            Ok(said) => {
                print_all(&said);
                println!("{}", install::look().words(&memory::config()));
                0
            }
            Err(e) => {
                eprintln!("claude-memguard: {e}");
                1
            }
        },
        ["uninstall"] => match install::uninstall() {
            Ok(said) => {
                print_all(&said);
                0
            }
            Err(e) => {
                eprintln!("claude-memguard: {e}");
                1
            }
        },
        ["run"] => watcher::run(),
        ["hook"] => hook::hook(),
        ["rescue", what @ ("install" | "uninstall")] if cfg!(target_os = "linux") => rescue_command(what),
        ["rescue", ..] => {
            eprintln!("claude-memguard: the rescue unit is Linux's only (claude-memguard rescue install | uninstall)");
            2
        }
        _ => {
            eprintln!("claude-memguard: unknown command: {}\n\n{HELP}", words.join(" "));
            2
        }
    }
}

fn rescue_command(what: &str) -> i32 {
    if !platform::live_here() {
        eprintln!("claude-memguard: not this account's own home (or CLAUDE_MEMGUARD_FILES_ONLY): nothing done as root");
        return 1;
    }
    let done = if what == "install" {
        println!("Installing {} (root: it may ask for your password)…", rescue::UNIT_NAME);
        rescue::install(true).map(|s| s.unwrap_or_else(|| format!("{} is installed and running already", rescue::UNIT_NAME)))
    } else {
        rescue::remove(true).map(|gone| if gone { format!("{} removed", rescue::UNIT_NAME) } else { format!("{} wasn't installed", rescue::UNIT_NAME) })
    };
    match done {
        Ok(s) => {
            println!("{s}");
            0
        }
        Err(e) => {
            eprintln!("claude-memguard: {e}");
            1
        }
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    std::process::exit(cli(&args));
}
