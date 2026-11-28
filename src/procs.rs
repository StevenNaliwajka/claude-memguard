//! Your processes, and what Claude's sessions run among them: what the
//! watcher stops when memory is out (`work_of`, `pick`), never a session
//! itself.

use std::collections::{BTreeMap, HashMap, HashSet};
#[cfg(target_os = "linux")]
use std::path::PathBuf;

/// A process of yours.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Proc {
    pub pid: u32,
    pub ppid: u32,
    /// What it holds in memory (resident; Windows: its working set), kB.
    pub kb: u64,
    /// Its program's name ("claude", "cargo", "bash.exe").
    pub name: String,
    /// Its command line (Windows: only for Claude's own children).
    pub cmd: String,
    /// Linux: the `systemd-run --user` service it runs in, if any.
    pub unit: Option<String>,
}

/// Claude Code itself: the native program, or an npm install's node
/// running its `cli.js` (`node …/@anthropic-ai/claude-code/cli.js`;
/// Windows: `"C:\Program Files\nodejs\node.exe" C:\Users\…\npm\node_modules\@anthropic-ai\claude-code\cli.js`).
pub fn is_claude(p: &Proc) -> bool {
    let n = p.name.to_ascii_lowercase();
    n == "claude" || n == "claude.exe" || is_claude_cli(&p.cmd)
}

/// A command line running Claude Code's npm package.
pub fn is_claude_cli(cmd: &str) -> bool {
    cmd.replace('\\', "/").contains("@anthropic-ai/claude-code/cli")
}

/// Windows: whether a process of this name may be an npm install's Claude
/// (`is_claude_cli`), worth reading its command line for.
#[cfg_attr(not(windows), allow(dead_code))]
pub fn may_run_claude_cli(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    matches!(n.as_str(), "node.exe" | "node" | "bun.exe" | "bun")
}

/// Whether a process Claude Code started (`command`, its command line) is
/// one of its shells: its Bash tool's, which sources its shell snapshot
/// first (`…/shell-snapshots/snapshot-bash-….sh`), or its PowerShell
/// tool's, started through `CLAUDE_CODE_SHELL_LAUNCHER_SCRIPT`. Not an MCP
/// server it runs, nor anything else it started.
pub fn is_claude_shell(command: &str) -> bool {
    command.contains("shell-snapshots") || command.contains("CLAUDE_CODE_SHELL")
}

/// Something a session runs, to be stopped as one.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Work {
    /// The session's process (0: a background service's).
    pub claude: u32,
    pub root: u32,
    pub pids: Vec<u32>,
    pub kb: u64,
    pub what: String,
    pub top: String,
}

/// What Claude's Bash tool ran, from its shell's command line (`… eval
/// '<command>' < /dev/null …`).
pub fn command_of(shell: &str) -> Option<String> {
    let at = shell.find("eval '")? + "eval '".len();
    let rest = &shell[at..];
    let end = ["' < /dev/null", "' \\< /dev/null"].iter().filter_map(|m| rest.find(m)).min().unwrap_or(rest.len());
    let c = rest[..end].replace("'\"'\"'", "'");
    let c = c.trim();
    (!c.is_empty()).then(|| c.to_string())
}

/// One line, at most `n` characters.
pub fn short(s: &str, n: usize) -> String {
    let one: String = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if one.chars().count() <= n {
        return one;
    }
    let mut out: String = one.chars().take(n.saturating_sub(1)).collect();
    out.push('…');
    out
}

/// What Claude's sessions are running, each with everything under it: a
/// shell of Claude's own (`is_claude_shell`; not an MCP server), and on
/// Linux each `systemd-run --user` service. A Claude inside (a `claude -p`
/// a session runs) is a session of its own: not counted in, and never
/// stopped. Nor is this program.
pub fn work_of(table: &[Proc]) -> Vec<Work> {
    let mut kids: HashMap<u32, Vec<usize>> = HashMap::new();
    for (i, p) in table.iter().enumerate() {
        kids.entry(p.ppid).or_default().push(i);
    }
    let me = std::process::id();
    let mut taken: HashSet<u32> = HashSet::new();
    let mut out = Vec::new();
    for c in table.iter().filter(|p| is_claude(p)) {
        for &i in kids.get(&c.pid).map(Vec::as_slice).unwrap_or(&[]) {
            let shell = &table[i];
            if !is_claude_shell(&shell.cmd) {
                continue;
            }
            let mut pids = Vec::new();
            let mut todo = vec![i];
            let (mut kb, mut top) = (0u64, (0u64, String::new()));
            while let Some(j) = todo.pop() {
                let p = &table[j];
                if is_claude(p) || p.pid == me || !taken.insert(p.pid) {
                    continue;
                }
                pids.push(p.pid);
                kb += p.kb;
                if p.kb > top.0 {
                    top = (p.kb, p.name.clone());
                }
                todo.extend(kids.get(&p.pid).map(Vec::as_slice).unwrap_or(&[]));
            }
            let what = command_of(&shell.cmd).map_or_else(|| top.1.clone(), |c| short(&c, 90));
            out.push(Work { claude: c.pid, root: shell.pid, pids, kb, what, top: top.1 });
        }
    }
    let mut units: BTreeMap<&str, Vec<&Proc>> = BTreeMap::new();
    for p in table.iter().filter(|p| !taken.contains(&p.pid) && !is_claude(p) && p.pid != me) {
        if let Some(u) = &p.unit {
            units.entry(u.as_str()).or_default().push(p);
        }
    }
    for (u, ps) in units {
        let top = ps.iter().max_by_key(|p| p.kb).map(|p| p.name.clone()).unwrap_or_default();
        out.push(Work { claude: 0, root: ps[0].pid, pids: ps.iter().map(|p| p.pid).collect(), kb: ps.iter().map(|p| p.kb).sum(), what: u.to_string(), top });
    }
    out
}

/// The one to stop: the biggest, if it uses at least `least_kb`.
pub fn pick(work: &[Work], least_kb: u64) -> Option<&Work> {
    work.iter().filter(|w| w.kb >= least_kb && !w.pids.is_empty()).max_by_key(|w| w.kb)
}

/// Claude's sessions and what they use themselves (MB).
pub fn sessions_in(table: &[Proc]) -> (u32, u64) {
    let c: Vec<&Proc> = table.iter().filter(|p| is_claude(p)).collect();
    (c.len() as u32, c.iter().map(|p| p.kb).sum::<u64>() >> 10)
}

/// The `systemd-run --user` service a process runs in, from its
/// /proc/<pid>/cgroup: a `.service` right in your user manager's app.slice
/// (where `systemd-run --user` puts one). Not a desktop app the launcher
/// started (`app-firefox@….service`, the XDG `app-` names: a browser or an
/// editor is never what to stop for a build's sake), nor the desktop's own
/// services (session.slice, background.slice).
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub fn unit_of(cgroup: &str) -> Option<String> {
    let path = cgroup.lines().find_map(|l| l.strip_prefix("0::"))?;
    let mut parts = path.split('/').skip_while(|s| !(s.starts_with("user@") && s.ends_with(".service")));
    parts.next()?;
    if parts.next()? != "app.slice" {
        return None;
    }
    let unit = parts.next()?;
    (unit.ends_with(".service") && !unit.starts_with("app-")).then(|| unit.to_string())
}

/// Your processes, as `ps -x -o pid=,ppid=,rss=,args=` prints them (macOS).
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub fn parse_ps(text: &str) -> Vec<Proc> {
    text.lines()
        .filter_map(|l| {
            let f: Vec<&str> = l.split_whitespace().collect();
            let (pid, ppid, kb) = (f.first()?.parse().ok()?, f.get(1)?.parse().ok()?, f.get(2)?.parse().ok()?);
            let cmd = f.get(3..).unwrap_or(&[]).join(" ");
            let name = f.get(3).map(|a| a.rsplit('/').next().unwrap_or(a).to_string()).unwrap_or_default();
            Some(Proc { pid, ppid, kb, name, cmd, unit: None })
        })
        .collect()
}

#[cfg(target_os = "linux")]
pub fn table() -> Vec<Proc> {
    use std::os::unix::fs::MetadataExt;
    // SAFETY: getuid and sysconf take nothing that can be wrong.
    let uid = unsafe { libc::getuid() };
    let page_kb = (unsafe { libc::sysconf(libc::_SC_PAGESIZE) }.max(4096) as u64) / 1024;
    let transient = PathBuf::from(format!("/run/user/{uid}/systemd/transient"));
    let mut out = Vec::new();
    for e in std::fs::read_dir("/proc").into_iter().flatten().flatten() {
        let Some(pid) = e.file_name().to_str().and_then(|s| s.parse::<u32>().ok()) else { continue };
        if e.metadata().ok().map(|m| m.uid()) != Some(uid) {
            continue;
        }
        let dir = e.path();
        let Ok(stat) = std::fs::read_to_string(dir.join("stat")) else { continue };
        let (Some(open), Some(close)) = (stat.find('('), stat.rfind(')')) else { continue };
        let name = stat[open + 1..close].to_string();
        let Some(ppid) = stat[close + 1..].split_whitespace().nth(1).and_then(|p| p.parse().ok()) else { continue };
        let pages: u64 = std::fs::read_to_string(dir.join("statm")).ok().and_then(|s| s.split_whitespace().nth(1)?.parse().ok()).unwrap_or(0);
        let cmd = String::from_utf8_lossy(&std::fs::read(dir.join("cmdline")).unwrap_or_default())
            .split('\0')
            .filter(|a| !a.is_empty())
            .collect::<Vec<_>>()
            .join(" ");
        let unit = std::fs::read_to_string(dir.join("cgroup")).ok().and_then(|c| unit_of(&c)).filter(|u| transient.join(u).exists());
        out.push(Proc { pid, ppid, kb: pages * page_kb, name, cmd, unit });
    }
    out
}

#[cfg(target_os = "macos")]
pub fn table() -> Vec<Proc> {
    match std::process::Command::new("/bin/ps").args(["-x", "-o", "pid=,ppid=,rss=,args="]).output() {
        Ok(o) => parse_ps(&String::from_utf8_lossy(&o.stdout)),
        Err(_) => Vec::new(),
    }
}

#[cfg(windows)]
pub fn table() -> Vec<Proc> {
    use windows::Win32::Foundation::{CloseHandle, HANDLE};
    use windows::Win32::System::Diagnostics::ToolHelp::{CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS};
    use windows::Win32::System::Threading::{OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_VM_READ};
    /// PROCESS_MEMORY_COUNTERS.
    #[repr(C)]
    #[derive(Default)]
    #[allow(dead_code)]
    struct Counters {
        cb: u32,
        page_faults: u32,
        peak_working_set: usize,
        working_set: usize,
        quota_peak_paged: usize,
        quota_paged: usize,
        quota_peak_nonpaged: usize,
        quota_nonpaged: usize,
        pagefile: usize,
        peak_pagefile: usize,
    }
    #[link(name = "kernel32", kind = "raw-dylib")]
    extern "system" {
        fn K32GetProcessMemoryInfo(process: HANDLE, counters: *mut Counters, cb: u32) -> i32;
    }
    let mut rows: Vec<(u32, u32, String)> = Vec::new();
    // SAFETY: a plain ToolHelp snapshot walk; the handle is closed.
    unsafe {
        let Ok(snap) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else { return Vec::new() };
        let mut e = PROCESSENTRY32W { dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
        let mut more = Process32FirstW(snap, &mut e).is_ok();
        while more {
            let len = e.szExeFile.iter().position(|&c| c == 0).unwrap_or(e.szExeFile.len());
            rows.push((e.th32ProcessID, e.th32ParentProcessID, String::from_utf16_lossy(&e.szExeFile[..len])));
            more = Process32NextW(snap, &mut e).is_ok();
        }
        let _ = CloseHandle(snap);
    }
    let kb = |pid: u32| -> u64 {
        // SAFETY: the handle is closed before returning; the counters
        // outlive the call, their size given.
        unsafe {
            let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_VM_READ, false, pid)
                .or_else(|_| OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid));
            let Ok(h) = h else { return 0 };
            let mut c = Counters { cb: std::mem::size_of::<Counters>() as u32, ..Default::default() };
            let ok = K32GetProcessMemoryInfo(h, &mut c, c.cb) != 0;
            let _ = CloseHandle(h);
            if ok {
                c.working_set as u64 / 1024
            } else {
                0
            }
        }
    };
    // Claude: claude.exe, or node.exe running its npm package (whose command
    // line says so).
    let mut cmds: HashMap<u32, String> = HashMap::new();
    for (pid, _, _) in rows.iter().filter(|(_, _, n)| may_run_claude_cli(n)) {
        if let Some(c) = crate::platform::command_line(*pid).filter(|c| is_claude_cli(c)) {
            cmds.insert(*pid, c);
        }
    }
    let claude: Vec<u32> = rows.iter().filter(|(p, _, n)| n.eq_ignore_ascii_case("claude.exe") || cmds.contains_key(p)).map(|(p, _, _)| *p).collect();
    cmds.extend(crate::platform::children_of(&claude).into_iter().map(|(_, c, cmd)| (c, cmd)));
    rows.into_iter()
        .filter(|(pid, _, _)| *pid != 0)
        .map(|(pid, ppid, name)| Proc { pid, ppid, kb: kb(pid), cmd: cmds.get(&pid).cloned().unwrap_or_default(), name, unit: None })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const SHELL: &str = "/bin/bash -c source /home/user/.claude/shell-snapshots/snapshot-bash-1-x.sh 2>/dev/null || true && eval 'cargo test --workspace -- --test-threads 64' < /dev/null && pwd -P >| /tmp/claude-1-cwd";

    #[test]
    fn the_command_is_read_from_claudes_shell() {
        assert_eq!(command_of(SHELL).as_deref(), Some("cargo test --workspace -- --test-threads 64"));
        let quoted = "bash -c source x/shell-snapshots/s.sh && eval 'echo '\"'\"'hi'\"'\"'' \\< /dev/null && pwd";
        assert_eq!(command_of(quoted).as_deref(), Some("echo 'hi'"));
        assert_eq!(command_of("bash -c ls"), None);
        assert!(is_claude_shell(SHELL) && !is_claude_shell("node mcp-server.js"));
    }

    #[test]
    fn short_keeps_to_one_line() {
        assert_eq!(short("cargo   test\n --workspace", 80), "cargo test --workspace");
        assert_eq!(short("abcdefghij", 5), "abcd…");
    }

    fn p(pid: u32, ppid: u32, mb: u64, name: &str, cmd: &str) -> Proc {
        Proc { pid, ppid, kb: mb * 1024, name: name.into(), cmd: cmd.into(), unit: None }
    }

    #[test]
    fn the_biggest_thing_a_session_runs_is_picked_never_a_session() {
        let table = vec![
            p(10, 1, 600, "claude", "claude"),
            p(11, 10, 5, "bash", SHELL),
            p(12, 11, 300, "cargo", "cargo test"),
            p(13, 12, 9_000, "rustc", "rustc --crate-name big"),
            p(14, 10, 2_000, "node", "node mcp-server.js"),
            p(20, 1, 700, "claude", "claude"),
            p(21, 20, 5, "bash", "/bin/bash -c source /h/.claude/shell-snapshots/s.sh && eval 'claude -p hi' < /dev/null"),
            p(22, 21, 4_000, "claude", "claude -p hi"),
            p(23, 22, 5, "bash", "/bin/bash -c source /h/.claude/shell-snapshots/t.sh && eval 'make -j' < /dev/null"),
            p(24, 23, 3_000, "cc1", "cc1 x.c"),
            Proc { unit: Some("big-build.service".into()), ..p(30, 2, 12_000, "ninja", "ninja") },
            Proc { unit: Some("big-build.service".into()), ..p(31, 30, 1_000, "c++", "c++ y.cpp") },
        ];
        let w = work_of(&table);
        let first = w.iter().find(|w| w.root == 11).unwrap();
        assert_eq!(
            (first.claude, first.kb >> 10, first.what.as_str(), first.top.as_str()),
            (10, 9_305, "cargo test --workspace -- --test-threads 64", "rustc")
        );
        assert!(!w.iter().any(|w| w.pids.contains(&14)), "an MCP server isn't a command");
        let outer = w.iter().find(|w| w.root == 21).unwrap();
        assert_eq!(outer.pids, vec![21], "a claude -p inside is a session of its own, never stopped");
        let inner = w.iter().find(|w| w.root == 23).unwrap();
        assert_eq!((inner.claude, inner.kb >> 10), (22, 3_005));
        let unit = w.iter().find(|w| w.claude == 0).unwrap();
        assert_eq!((unit.what.as_str(), unit.kb >> 10, unit.top.as_str()), ("big-build.service", 13_000, "ninja"));
        assert!(!w.iter().any(|w| w.pids.contains(&10) || w.pids.contains(&20) || w.pids.contains(&22)), "never a session");
        assert_eq!(pick(&w, 1024 * 1024).map(|w| w.root), Some(30), "the biggest");
        assert_eq!(pick(&w, 20_000 * 1024), None, "nothing big enough");
        assert_eq!(pick(&[], 0), None);
        assert_eq!(sessions_in(&table), (3, 5_300));
    }

    #[test]
    fn this_program_is_never_picked() {
        let me = std::process::id();
        let table = vec![p(10, 1, 600, "claude", "claude"), p(11, 10, 5, "bash", SHELL), p(me, 11, 50_000, "claude-memguard", "claude-memguard hook")];
        let w = work_of(&table);
        assert_eq!(w[0].pids, vec![11]);
    }

    /// A process's /proc/<pid>/cgroup line under the user manager of `uid`
    /// (`user@<uid>.service`), at `rest`.
    fn cgroup(uid: u32, rest: &str) -> String {
        format!("0::/user.slice/user-{uid}.slice/user@{uid}.service/{rest}")
    }

    #[test]
    fn a_service_is_read_from_its_cgroup() {
        let u = |rest: &str| unit_of(&cgroup(1000, rest));
        assert_eq!(unit_of(&(cgroup(1000, "app.slice/big-build.service") + "\n")).as_deref(), Some("big-build.service"));
        assert_eq!(u("app.slice/run-u12.service/payload").as_deref(), Some("run-u12.service"));
        assert_eq!(unit_of(&cgroup(501, "app.slice/run-u7.service")).as_deref(), Some("run-u7.service"), "any account's");
        assert_eq!(u("app.slice/app-konsole-1-2.scope"), None, "a terminal's scope");
        assert_eq!(unit_of("0::/system.slice/sshd.service"), None, "the system's");
        assert_eq!(u("app.slice/app-org.mozilla.firefox-0123456789abcdef.service"), None, "a desktop app");
        assert_eq!(u("app.slice/app-kde-dolphin-1234.service"), None, "a launched app");
        assert_eq!(u("session.slice/plasma-plasmashell.service"), None, "the desktop's own");
        assert_eq!(u("background.slice/plasma-baloorunner.service"), None, "the desktop's background");
        assert_eq!(u("app.slice/application.slice/x.service"), None, "not one systemd-run made");
        assert_eq!(unit_of("garbage"), None);
    }

    #[test]
    fn ps_reads() {
        let t = parse_ps("  501     1  612340 /Users/user/.local/bin/claude --resume x\n  777   501   1200 /bin/zsh -c source /Users/user/.claude/shell-snapshots/s.sh\nbad line\n");
        assert_eq!(t.len(), 2);
        assert_eq!((t[0].pid, t[0].ppid, t[0].kb, t[0].name.as_str()), (501, 1, 612_340, "claude"));
        assert!(is_claude(&t[0]) && !is_claude(&t[1]));
        assert!(t[1].cmd.contains("shell-snapshots"));
        assert!(is_claude(&Proc { name: "node".into(), cmd: "node /usr/lib/node_modules/@anthropic-ai/claude-code/cli.js".into(), ..Default::default() }));
        assert!(parse_ps("").is_empty());
    }

    /// Claude Code from npm on Windows: node.exe running its cli.js, with a
    /// PowerShell under it (as `table` reads them there: every name, the
    /// command lines of node and of Claude's children).
    #[test]
    fn npm_claude_on_windows_is_a_session() {
        let ps = r#"C:\Program Files\PowerShell\7\pwsh.exe -NoProfile -Command $env:CLAUDE_CODE_SHELL_LAUNCHER_SCRIPT; cargo test"#;
        let table = vec![
            p(4, 0, 1, "System", ""),
            p(900, 4, 50, "explorer.exe", ""),
            p(1000, 900, 20, "WindowsTerminal.exe", ""),
            p(1010, 1000, 5, "cmd.exe", ""),
            p(
                1020,
                1010,
                700,
                "node.exe",
                r#""C:\Program Files\nodejs\node.exe" "C:\Users\user\AppData\Roaming\npm\node_modules\@anthropic-ai\claude-code\cli.js" --resume"#,
            ),
            p(1030, 1020, 30, "pwsh.exe", ps),
            p(1040, 1030, 6_000, "cargo.exe", ""),
            p(1041, 1040, 9_000, "rustc.exe", ""),
            p(1050, 1020, 400, "node.exe", r#""C:\Program Files\nodejs\node.exe" C:\Users\user\mcp\server.js"#),
            p(2000, 900, 300, "node.exe", r#"node C:\work\app\server.js"#),
        ];
        assert!(is_claude(&table[4]), "node.exe running claude-code's cli.js is Claude");
        assert!(!is_claude(&table[8]) && !is_claude(&table[9]), "other node programs aren't");
        assert!(may_run_claude_cli("node.exe") && may_run_claude_cli("NODE.EXE") && !may_run_claude_cli("cmd.exe"));
        assert_eq!(sessions_in(&table), (1, 700));
        let w = work_of(&table);
        assert_eq!(w.len(), 1, "its PowerShell, not the MCP server: {w:?}");
        assert_eq!((w[0].claude, w[0].root, w[0].kb >> 10, w[0].top.as_str()), (1020, 1030, 15_030, "rustc.exe"));
        assert!(!w[0].pids.contains(&1020), "never the session itself");
        assert_eq!(pick(&w, 1024 * 1024).map(|w| w.root), Some(1030));
    }

    /// The same npm install on Linux and macOS: `node …/cli.js` (Linux
    /// names it `node` in /proc, macOS's ps the program's path).
    #[test]
    fn npm_claude_on_unix_is_a_session() {
        let table = vec![
            p(10, 1, 650, "node", "node /home/user/.npm-global/lib/node_modules/@anthropic-ai/claude-code/cli.js"),
            p(11, 10, 5, "bash", SHELL),
            p(12, 11, 9_000, "rustc", "rustc"),
            p(20, 1, 650, "node", "/opt/homebrew/bin/node /opt/homebrew/lib/node_modules/@anthropic-ai/claude-code/cli.js -c"),
        ];
        assert_eq!(sessions_in(&table), (2, 1_300));
        let w = work_of(&table);
        assert_eq!((w.len(), w[0].claude, w[0].pids.clone()), (1, 10, vec![11, 12]));
    }

    #[test]
    fn this_pc_reads() {
        let t = table();
        assert!(t.iter().any(|p| p.pid == std::process::id()), "this test is one of your processes");
    }
}
