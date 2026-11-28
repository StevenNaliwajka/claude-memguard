//! Linux's last resort: `claude-memguard-rescue.service`, a root service
//! running `SCRIPT`, a short bash script that only reads /proc. When memory
//! has run out and stays out, it asks the kernel's OOM killer to end its
//! biggest process, and if that doesn't bring memory back, it restarts the
//! PC before it freezes for good. Installed with `claude-memguard rescue
//! install` (root: `sudo -n`, else pkexec's password prompt).

#![cfg_attr(not(target_os = "linux"), allow(dead_code))]

#[cfg(target_os = "linux")]
use std::path::Path;
#[cfg(target_os = "linux")]
use std::process::Command;

pub const SCRIPT_PATH: &str = "/usr/local/libexec/claude-memguard-rescue";
pub const UNIT_PATH: &str = "/etc/systemd/system/claude-memguard-rescue.service";
pub const UNIT_NAME: &str = "claude-memguard-rescue.service";
/// How the script's last line before a restart starts (in the journal,
/// tagged `claude-memguard`): what `status` finds of the last restart
/// (`last_reboot`).
pub const MARK: &str = "rebooting: memory ran out";

/// The rescue itself: bash, reading only /proc, no forks while it watches
/// (`read -t` on a pipe nobody writes is its sleep). A test gives it files
/// of its own (`CLAUDE_MEMGUARD_RESCUE_DRY`), and then it never touches
/// sysrq or restarts anything.
pub const SCRIPT: &str = r#"#!/bin/bash
# claude-memguard-rescue: the last resort when memory has run out and stays
# out (`claude-memguard rescue install` puts it here, `claude-memguard rescue
# uninstall` takes it away).
# Out: MemAvailable under 3 % of MemTotal, and the PC stalling for it: every
# task ("full" pressure avg10 30 or more), or most ("some" avg10 50 or more:
# VMs whose vCPUs keep running hold "full" low while everything else waits),
# or swap used up (under 5 % of it left). For 30 s, the kernel's OOM killer is
# asked to end its biggest process (sysrq f: the highest oom_score, so
# background VMs and CI jobs before the desktop), and again every 15 s while it
# stays out; for 90 s, it says "rebooting: memory ran out ..." and restarts
# the PC. "full" alone isn't enough: a PC can sit out of memory for a long
# time with it low and swap gone.
set -u
MEMINFO=/proc/meminfo PRESSURE=/proc/pressure/memory SYSRQ=/proc/sysrq-trigger
EVERY=5 STEP=5 LOW=3 FULL=30 SOME=50 SWAP_LEFT=5 KILL_AFTER=30 ASK_EVERY=15 REBOOT_AFTER=90 ROUNDS=0
if [ -n "${CLAUDE_MEMGUARD_RESCUE_DRY:-}" ]; then
    MEMINFO=$CLAUDE_MEMGUARD_RESCUE_MEMINFO PRESSURE=$CLAUDE_MEMGUARD_RESCUE_PRESSURE SYSRQ=/dev/null
    EVERY=0 ROUNDS=${CLAUDE_MEMGUARD_RESCUE_ROUNDS:-1}
fi
exec 3<> <(:)
stuck=0 asked=0 n=0
echo "watching: under ${LOW} % of memory left while tasks stall for it (pressure full ${FULL} or some ${SOME}) or swap is gone: the kernel ends its biggest process after ${KILL_AFTER} s (again every ${ASK_EVERY} s), the PC restarts after ${REBOOT_AFTER} s"
while :; do
    total=0 avail=0 swap=0 swapfree=0 full=0 full60=0 some=0 some60=0
    while read -r k v _; do
        case $k in
            MemTotal:) total=$v ;;
            MemAvailable:) avail=$v ;;
            SwapTotal:) swap=$v ;;
            SwapFree:) swapfree=$v ;;
        esac
    done < "$MEMINFO"
    if [ -r "$PRESSURE" ]; then
        while read -r kind a b _; do
            case $kind in
                full) full=${a#avg10=}; full60=${b#avg60=} ;;
                some) some=${a#avg10=}; some60=${b#avg60=} ;;
            esac
        done < "$PRESSURE"
    fi
    full=${full%%.*} full60=${full60%%.*} some=${some%%.*} some60=${some60%%.*}
    stalled=0
    if [ "${full:-0}" -ge "$FULL" ] || [ "${some:-0}" -ge "$SOME" ]; then stalled=1; fi
    if [ "$swap" -gt 0 ] && [ $((swapfree * 100)) -lt $((swap * SWAP_LEFT)) ]; then stalled=1; fi
    if [ "$total" -gt 0 ] && [ $((avail * 100)) -lt $((total * LOW)) ] && [ "$stalled" = 1 ]; then
        stuck=$((stuck + STEP))
    else
        [ "$stuck" -gt 0 ] && echo "memory is back after ${stuck} s"
        stuck=0 asked=0
    fi
    if [ "$stuck" -ge "$KILL_AFTER" ] && [ "$stuck" -lt "$REBOOT_AFTER" ] && [ "$stuck" -ge $((KILL_AFTER + asked * ASK_EVERY)) ]; then
        if [ "$asked" = 0 ]; then
            echo "out of memory for ${stuck} s: asking the kernel to end its biggest process"
        else
            echo "still out of memory after ${stuck} s: asking the kernel again"
        fi
        echo f > "$SYSRQ"
        asked=$((asked + 1))
    fi
    if [ "$stuck" -ge "$REBOOT_AFTER" ]; then
        left=$((avail * 1000 / total)) swapleft=100
        [ "$swap" -gt 0 ] && swapleft=$((swapfree * 100 / swap))
        echo "rebooting: memory ran out (the whole system): MemAvailable $((left / 10)).$((left % 10)) % for ${stuck} s, PSI full avg60 ${full60:-0}, some avg60 ${some60:-0}, swap ${swapleft} % left"
        [ -n "${CLAUDE_MEMGUARD_RESCUE_DRY:-}" ] && exit 0
        sync &
        systemctl --no-block --no-wall -i reboot
        read -r -t 60 <&3
        echo "no clean restart within 60 s: forcing it"
        echo s > "$SYSRQ"; read -r -t 3 <&3
        echo u > "$SYSRQ"; read -r -t 2 <&3
        echo b > "$SYSRQ"
    fi
    n=$((n + 1))
    if [ "$ROUNDS" -gt 0 ] && [ "$n" -ge "$ROUNDS" ]; then exit 0; fi
    [ "$EVERY" -gt 0 ] && read -r -t "$EVERY" <&3
done
"#;

pub const UNIT: &str = "[Unit]\n\
    Description=claude-memguard rescue: restarts the PC when memory has run out and stays out\n\
    \n\
    [Service]\n\
    Type=simple\n\
    ExecStart=/bin/bash /usr/local/libexec/claude-memguard-rescue\n\
    Restart=always\n\
    RestartSec=5\n\
    SyslogIdentifier=claude-memguard\n\
    OOMScoreAdjust=-1000\n\
    Nice=-10\n\
    MemoryMin=16M\n\
    \n\
    [Install]\n\
    WantedBy=multi-user.target\n";

/// `CLAUDE_MEMGUARD_NO_ROOT=1`: never act as root (no sudo, no pkexec).
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub fn no_root() -> bool {
    std::env::var_os("CLAUDE_MEMGUARD_NO_ROOT").is_some_and(|v| !v.is_empty() && v != "0")
}

/// Installed as this program has it and running; None where there's no
/// rescue (not Linux, no systemd).
#[cfg(target_os = "linux")]
pub fn status() -> Option<bool> {
    if !Path::new("/run/systemd/system").exists() {
        return None;
    }
    let same = std::fs::read_to_string(SCRIPT_PATH).ok().as_deref() == Some(SCRIPT) && std::fs::read_to_string(UNIT_PATH).ok().as_deref() == Some(UNIT);
    Some(same && Command::new("systemctl").args(["is-active", "--quiet", UNIT_NAME]).status().is_ok_and(|s| s.success()))
}

#[cfg(not(target_os = "linux"))]
pub fn status() -> Option<bool> {
    None
}

/// The last time the rescue restarted this PC: when (Unix seconds) and
/// what it said, from the system journal (`journalctl -u
/// claude-memguard-rescue.service`). None if it never has, or this
/// account can't read the system journal (on most systems the
/// `systemd-journal`, `adm` or `wheel` group can).
#[cfg(target_os = "linux")]
pub fn last_reboot() -> Option<(u64, String)> {
    let out = Command::new("journalctl")
        .args(["--quiet", "--no-pager", "--unit", UNIT_NAME, "--grep", MARK, "--reverse", "--lines", "1", "--output", "short-unix"])
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .output()
        .ok()?;
    parse_last_reboot(&String::from_utf8_lossy(&out.stdout))
}

#[cfg(not(target_os = "linux"))]
pub fn last_reboot() -> Option<(u64, String)> {
    None
}

/// `last_reboot` from journalctl's `short-unix` lines (`1764000000.123456
/// host claude-memguard[42]: rebooting: memory ran out …`): the newest
/// with `MARK` in it.
pub fn parse_last_reboot(text: &str) -> Option<(u64, String)> {
    text.lines()
        .filter_map(|l| {
            let at = l.find(MARK)?;
            let t: f64 = l.split_whitespace().next()?.parse().ok()?;
            Some((t as u64, l[at..].trim().to_string()))
        })
        .max_by_key(|(t, _)| *t)
}

/// Whether any of it is on this PC (an older copy too).
#[cfg(target_os = "linux")]
pub fn present() -> bool {
    Path::new(UNIT_PATH).exists() || Path::new(SCRIPT_PATH).exists()
}

#[cfg(not(target_os = "linux"))]
pub fn present() -> bool {
    false
}

/// How root's side can be run from here without asking: already root, or
/// `sudo -n` works (never with `CLAUDE_MEMGUARD_NO_ROOT`).
#[cfg(target_os = "linux")]
fn root_without_asking() -> Option<Vec<String>> {
    if no_root() {
        return None;
    }
    // SAFETY: geteuid has no arguments and can't fail.
    if unsafe { libc::geteuid() } == 0 {
        return Some(Vec::new());
    }
    let ok = Command::new("sudo")
        .args(["-n", "true"])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|s| s.success());
    ok.then(|| vec!["sudo".to_string(), "-n".to_string()])
}

/// Run `sh -c <script> sh <args…>` as root: `sudo -n`, else (`may_ask`)
/// pkexec, whose prompt the desktop shows.
#[cfg(target_os = "linux")]
fn as_root(may_ask: bool, script: &str, args: &[&str]) -> Result<(), String> {
    let pre = root_without_asking()
        .or_else(|| (may_ask && !no_root() && Path::new("/usr/bin/pkexec").exists()).then(|| vec!["pkexec".to_string()]))
        .ok_or("it needs root: run it where sudo or pkexec can ask for your password (or: sudo claude-memguard rescue install)")?;
    let mut all = pre;
    all.extend(["/bin/sh".to_string(), "-c".to_string(), script.to_string(), "sh".to_string()]);
    all.extend(args.iter().map(|a| a.to_string()));
    let (prog, rest) = all.split_first().ok_or("nothing to run")?;
    let out = Command::new(prog).args(rest).stdin(std::process::Stdio::null()).output().map_err(|e| format!("couldn't start {prog}: {e}"))?;
    if out.status.success() {
        return Ok(());
    }
    let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
    Err(match out.status.code() {
        Some(126) if prog == "pkexec" => "the password prompt was dismissed".into(),
        Some(127) if prog == "pkexec" => "not allowed (no password prompt could be shown)".into(),
        _ if err.is_empty() => format!("it ended with {}", out.status),
        _ => err.lines().last().unwrap_or_default().to_string(),
    })
}

/// Install (or bring up to date) and start it. None: nothing to do.
#[cfg(target_os = "linux")]
pub fn install(may_ask: bool) -> Result<Option<String>, String> {
    match status() {
        None => return Err("this PC doesn't run systemd: there's no rescue for it".into()),
        Some(true) => return Ok(None),
        Some(false) => {}
    }
    let dir = crate::state::data_dir().ok_or("no local data folder")?.join(format!("rescue-{}", std::process::id()));
    std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let (script, unit) = (dir.join("claude-memguard-rescue"), dir.join(UNIT_NAME));
    let wrote = std::fs::write(&script, SCRIPT).and_then(|_| std::fs::write(&unit, UNIT));
    let done = wrote.map_err(|e| e.to_string()).and_then(|_| {
        as_root(
            may_ask,
            "install -D -m 0755 -o root -g root \"$1\" /usr/local/libexec/claude-memguard-rescue && \
             install -D -m 0644 -o root -g root \"$2\" /etc/systemd/system/claude-memguard-rescue.service && \
             { command -v restorecon >/dev/null 2>&1 && restorecon /usr/local/libexec/claude-memguard-rescue /etc/systemd/system/claude-memguard-rescue.service; true; } && \
             systemctl daemon-reload && systemctl enable claude-memguard-rescue.service && systemctl restart claude-memguard-rescue.service",
            &[&script.to_string_lossy(), &unit.to_string_lossy()],
        )
    });
    let _ = std::fs::remove_dir_all(&dir);
    done?;
    Ok(Some(format!("restarts the PC when memory has run out and stays out ({UNIT_NAME}, root)")))
}

#[cfg(not(target_os = "linux"))]
pub fn install(_may_ask: bool) -> Result<Option<String>, String> {
    Err("the rescue unit is Linux's only".into())
}

/// Take it off. False: it wasn't there.
#[cfg(target_os = "linux")]
pub fn remove(may_ask: bool) -> Result<bool, String> {
    if !present() {
        return Ok(false);
    }
    as_root(
        may_ask,
        "systemctl disable --now claude-memguard-rescue.service; rm -f /etc/systemd/system/claude-memguard-rescue.service /usr/local/libexec/claude-memguard-rescue && systemctl daemon-reload",
        &[],
    )?;
    Ok(true)
}

#[cfg(not(target_os = "linux"))]
pub fn remove(_may_ask: bool) -> Result<bool, String> {
    Ok(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_rescue_says_what_a_look_back_finds() {
        assert!(SCRIPT.contains(MARK));
        assert!(UNIT.contains("SyslogIdentifier=claude-memguard\n"));
        assert!(UNIT.contains(SCRIPT_PATH));
        assert!(UNIT_PATH.ends_with(UNIT_NAME));
    }

    #[test]
    fn the_last_restart_is_read_from_the_journal() {
        let text = "1764000000.123456 pc claude-memguard[42]: rebooting: memory ran out (the whole system): MemAvailable 1.2 % for 90 s, PSI full avg60 81, some avg60 77, swap 50 % left\n";
        assert_eq!(
            parse_last_reboot(text),
            Some((
                1_764_000_000,
                "rebooting: memory ran out (the whole system): MemAvailable 1.2 % for 90 s, PSI full avg60 81, some avg60 77, swap 50 % left".to_string()
            ))
        );
        let two = format!("1700000000.5 pc claude-memguard[9]: {MARK} (older)\n{text}");
        assert_eq!(parse_last_reboot(&two).map(|(t, _)| t), Some(1_764_000_000), "the newest");
        assert_eq!(parse_last_reboot("1764000000.1 pc claude-memguard[42]: watching: under 3 % …\n"), None, "no restart in it");
        assert_eq!(parse_last_reboot("-- No entries --\n"), None);
        assert_eq!(parse_last_reboot(""), None);
    }

    /// The rescue's own decisions, run by bash on files of the test's (dry:
    /// it never touches sysrq nor restarts anything).
    #[test]
    #[cfg(target_os = "linux")]
    fn the_rescue_kills_then_reboots_only_when_stuck() {
        let dir = std::env::temp_dir().join(format!("claude-memguard-rescue-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let script = dir.join("rescue");
        std::fs::write(&script, SCRIPT).unwrap();
        // MemTotal of 100000 kB, "some" and "full" avg10, swap free of 8000000 kB (None: no swap), rounds of 5 s.
        let run = |avail: u64, some: &str, full: &str, swap_free: Option<u64>, rounds: u32| -> String {
            let swap = swap_free.map_or(String::new(), |f| format!("SwapTotal:      8000000 kB\nSwapFree:       {f} kB\n"));
            std::fs::write(dir.join("meminfo"), format!("MemTotal:       100000 kB\nMemFree: 1 kB\nMemAvailable:   {avail} kB\n{swap}")).unwrap();
            std::fs::write(
                dir.join("pressure"),
                format!("some avg10={some} avg60=77.50 avg300=1.00 total=1\nfull avg10={full} avg60=81.25 avg300=1.00 total=1\n"),
            )
            .unwrap();
            let out = Command::new("bash")
                .arg(&script)
                .env("CLAUDE_MEMGUARD_RESCUE_DRY", "1")
                .env("CLAUDE_MEMGUARD_RESCUE_MEMINFO", dir.join("meminfo"))
                .env("CLAUDE_MEMGUARD_RESCUE_PRESSURE", dir.join("pressure"))
                .env("CLAUDE_MEMGUARD_RESCUE_ROUNDS", rounds.to_string())
                .output()
                .unwrap();
            assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
            String::from_utf8_lossy(&out.stdout).into_owned()
        };
        let asks = |out: &str| out.matches("asking the kernel").count();
        let calm = run(50_000, "95.00", "95.00", Some(0), 40);
        assert!(asks(&calm) == 0 && !calm.contains("rebooting"), "plenty left: {calm}");
        let short_of = run(1_200, "5.00", "5.00", Some(4_000_000), 40);
        assert!(asks(&short_of) == 0 && !short_of.contains("rebooting"), "little left, nothing stalling, swap to spare: {short_of}");
        let no_swap = run(1_200, "5.00", "5.00", None, 40);
        assert_eq!(asks(&no_swap), 0, "no swap at all is not swap used up: {no_swap}");
        let briefly = run(1_200, "95.00", "95.00", Some(0), 5);
        assert_eq!(asks(&briefly), 0, "25 s isn't stuck: {briefly}");
        let stuck = run(1_200, "95.00", "95.00", Some(4_000_000), 40);
        let kill = stuck.find("out of memory for 30 s: asking the kernel to end its biggest process").expect(&stuck);
        let again = stuck.find("still out of memory after 45 s: asking the kernel again").expect(&stuck);
        assert!(stuck.contains("still out of memory after 60 s") && stuck.contains("still out of memory after 75 s"), "{stuck}");
        let reboot = stuck
            .find("rebooting: memory ran out (the whole system): MemAvailable 1.2 % for 90 s, PSI full avg60 81, some avg60 77, swap 50 % left")
            .expect(&stuck);
        assert!(kill < again && again < reboot && asks(&stuck) == 4, "{stuck}");
        // VMs keeping "full" low while everything else waits.
        let most_wait = run(1_200, "70.00", "8.00", Some(4_000_000), 7);
        assert_eq!(asks(&most_wait), 1, "most tasks stalling: {most_wait}");
        // Little left, swap used up, pressure still low.
        let swap_gone = run(700, "3.00", "3.00", Some(100_000), 7);
        assert_eq!(asks(&swap_gone), 1, "swap gone: {swap_gone}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
