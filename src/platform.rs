//! What differs between Linux, macOS and Windows: the folders, the time of
//! day, processes (alive, parent, stop), desktop notifications and, on
//! Windows, the registry.

use std::path::PathBuf;
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

/// The user's home folder: `%USERPROFILE%` on Windows, `$HOME` elsewhere.
pub fn home() -> Option<PathBuf> {
    #[cfg(windows)]
    {
        std::env::var_os("USERPROFILE").filter(|h| !h.is_empty()).map(PathBuf::from)
    }
    #[cfg(not(windows))]
    {
        std::env::var_os("HOME").filter(|h| !h.is_empty()).map(PathBuf::from)
    }
}

#[cfg(not(windows))]
fn xdg(var: &str, fallback: &str) -> Option<PathBuf> {
    std::env::var_os(var).filter(|v| !v.is_empty()).map(PathBuf::from).filter(|p| p.is_absolute()).or_else(|| home().map(|h| h.join(fallback)))
}

/// The config folder: `%APPDATA%` on Windows, `$XDG_CONFIG_HOME` (else
/// `~/.config`) elsewhere, macOS included.
pub fn config_base() -> Option<PathBuf> {
    #[cfg(windows)]
    {
        std::env::var_os("APPDATA").filter(|v| !v.is_empty()).map(PathBuf::from)
    }
    #[cfg(not(windows))]
    {
        xdg("XDG_CONFIG_HOME", ".config")
    }
}

/// The local (not roaming) data folder: `%LOCALAPPDATA%` on Windows,
/// `$XDG_STATE_HOME` (else `~/.local/state`) elsewhere.
pub fn local_data() -> Option<PathBuf> {
    #[cfg(windows)]
    {
        std::env::var_os("LOCALAPPDATA").filter(|v| !v.is_empty()).map(PathBuf::from)
    }
    #[cfg(not(windows))]
    {
        xdg("XDG_STATE_HOME", ".local/state")
    }
}

/// Whether this is the account's own home, where services may be started,
/// root asked for, the registry written and notifications shown: not a
/// test's throwaway one. The home (`$HOME`, Windows' `%USERPROFILE%`) is
/// held up against the account's own (the password database's, Windows'
/// profile folder). `CLAUDE_MEMGUARD_FILES_ONLY=1` says no outright.
pub fn live_here() -> bool {
    if std::env::var_os("CLAUDE_MEMGUARD_FILES_ONLY").is_some_and(|x| !x.is_empty() && x != "0") {
        return false;
    }
    #[cfg(unix)]
    {
        // SAFETY: getpwuid's record is read at once, before any other call.
        let own = unsafe {
            let pw = libc::getpwuid(libc::getuid());
            if pw.is_null() || (*pw).pw_dir.is_null() {
                return true;
            }
            std::ffi::CStr::from_ptr((*pw).pw_dir).to_string_lossy().into_owned()
        };
        home().is_some_and(|h| h == std::path::Path::new(&own))
    }
    #[cfg(windows)]
    {
        match win::profile_dir() {
            Some(own) => home().is_some_and(|h| same_windows_path(&h.to_string_lossy(), &own)),
            None => true,
        }
    }
}

/// Two Windows paths name the same folder: case, `/` or `\`, a trailing
/// `\` and the `\\?\` prefix aside.
#[cfg_attr(not(windows), allow(dead_code))]
pub fn same_windows_path(a: &str, b: &str) -> bool {
    let plain = |p: &str| {
        let p = p.replace('/', "\\");
        let p = p.strip_prefix(r"\\?\").unwrap_or(&p);
        p.trim_end_matches('\\').to_ascii_lowercase()
    };
    !a.is_empty() && plain(a) == plain(b)
}

/// Whether a console with `n` processes on it is this one's alone: Windows
/// made it for this program (started from the Run key, Explorer, Task
/// Scheduler), and nobody's at it. 0: no console at all; 2 or more: a
/// shell's (cmd, PowerShell, Windows Terminal), whose window is the
/// user's.
#[cfg_attr(not(windows), allow(dead_code))]
pub fn console_is_its_own(n: u32) -> bool {
    n == 1
}

/// Windows: let go of a console window Windows opened for this program
/// alone (`console_is_its_own`), so the watcher started at sign-in doesn't
/// leave one on the desktop; one in a shell's window stays where it is.
/// Whether it let one go. Nothing to do elsewhere.
pub fn leave_own_console() -> bool {
    #[cfg(windows)]
    {
        win::leave_own_console()
    }
    #[cfg(not(windows))]
    {
        false
    }
}

/// Keep a console program started in the background from flashing up a
/// window (CREATE_NO_WINDOW). Nothing to do elsewhere.
pub fn no_window(cmd: &mut Command) -> &mut Command {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
    }
    cmd
}

/// Unix seconds now.
pub fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// Days since 1970-01-01 to a date (Howard Hinnant's civil_from_days).
pub fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let month = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (yoe + era * 400 + i64::from(month <= 2), month, day)
}

/// The inverse: a date to days since 1970-01-01.
#[cfg_attr(not(windows), allow(dead_code))]
pub fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let y = if month <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let m = i64::from(month);
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + i64::from(day) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// This PC's time zone at `t`: seconds east of UTC (0 if it can't be had).
fn utc_offset_secs(t: u64) -> i64 {
    #[cfg(unix)]
    {
        let tt = t as libc::time_t;
        // SAFETY: localtime_r only writes into `tm`, which outlives the call.
        let mut tm: libc::tm = unsafe { std::mem::zeroed() };
        if unsafe { libc::localtime_r(&tt, &mut tm) }.is_null() {
            return 0;
        }
        tm.tm_gmtoff
    }
    #[cfg(windows)]
    {
        use windows::Win32::System::SystemInformation::GetLocalTime;
        let _ = t;
        // SAFETY: no arguments; it returns the local time.
        let st = unsafe { GetLocalTime() };
        let utc = now() as i64;
        let local = days_from_civil(i64::from(st.wYear), u32::from(st.wMonth), u32::from(st.wDay)) * 86_400
            + i64::from(st.wHour) * 3600
            + i64::from(st.wMinute) * 60
            + i64::from(st.wSecond);
        // Time zones are whole quarter hours.
        ((local - utc) as f64 / 900.0).round() as i64 * 900
    }
}

/// "2026-01-31 16:40:05", this PC's time.
pub fn clock(t: u64) -> String {
    clock_at(t, utc_offset_secs(t))
}

/// `clock` with the time zone given (seconds east of UTC).
pub fn clock_at(t: u64, offset: i64) -> String {
    let local = t as i64 + offset;
    let (y, mo, d) = civil_from_days(local.div_euclid(86_400));
    let s = local.rem_euclid(86_400);
    format!("{y:04}-{mo:02}-{d:02} {:02}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
}

// ------------------------------------------------------------------ processes

/// When process `pid` started (a tick that differs between systems), or
/// None if nothing runs as `pid` (or it's a zombie).
#[cfg(target_os = "linux")]
pub fn started_at(pid: u32) -> Option<u64> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let rest = &stat[stat.rfind(')')? + 1..];
    let fields: Vec<&str> = rest.split_whitespace().collect();
    // fields[0] is field 3 (state); starttime is field 22.
    if matches!(fields.first(), Some(&"Z") | Some(&"X") | None) {
        return None;
    }
    fields.get(19)?.parse().ok()
}

/// The process that started `pid`, if known.
#[cfg(target_os = "linux")]
pub fn parent_of(pid: u32) -> Option<u32> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    stat[stat.rfind(')')? + 1..].split_whitespace().nth(1)?.parse().ok().filter(|&p| p != 0)
}

#[cfg(target_os = "macos")]
mod mac {
    pub struct Info {
        pub parent: u32,
        /// Hundredths of a second since 1970.
        pub started: u64,
    }

    /// None when nothing runs as `pid`, or it's a zombie.
    pub fn info(pid: u32) -> Option<Info> {
        // SAFETY: a zeroed proc_bsdinfo is valid; PROC_PIDTBSDINFO fills one
        // of its size.
        let mut bi: libc::proc_bsdinfo = unsafe { std::mem::zeroed() };
        let size = std::mem::size_of::<libc::proc_bsdinfo>() as libc::c_int;
        let n = unsafe { libc::proc_pidinfo(pid as libc::c_int, libc::PROC_PIDTBSDINFO, 0, (&mut bi as *mut libc::proc_bsdinfo).cast(), size) };
        // SZOMB = 5.
        if n != size || bi.pbi_status == 5 {
            return None;
        }
        Some(Info { parent: bi.pbi_ppid, started: bi.pbi_start_tvsec * 100 + bi.pbi_start_tvusec / 10_000 })
    }
}

#[cfg(target_os = "macos")]
pub fn started_at(pid: u32) -> Option<u64> {
    mac::info(pid).map(|i| i.started)
}

#[cfg(target_os = "macos")]
pub fn parent_of(pid: u32) -> Option<u32> {
    mac::info(pid).map(|i| i.parent).filter(|&p| p != 0)
}

#[cfg(windows)]
pub use win::{children_of, command_line, parent_of, started_at, stop};

#[cfg(windows)]
mod win {
    use windows::Win32::Foundation::{CloseHandle, FILETIME, HANDLE};
    use windows::Win32::System::Diagnostics::ToolHelp::{CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS};
    use windows::Win32::System::Threading::{
        GetExitCodeProcess, GetProcessTimes, OpenProcess, TerminateProcess, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_TERMINATE,
    };

    /// Every process: (pid, parent).
    fn snapshot() -> Vec<(u32, u32)> {
        let mut out = Vec::new();
        // SAFETY: a plain ToolHelp snapshot walk; the handle is closed.
        unsafe {
            let Ok(snap) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else { return out };
            let mut e = PROCESSENTRY32W { dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
            let mut more = Process32FirstW(snap, &mut e).is_ok();
            while more {
                out.push((e.th32ProcessID, e.th32ParentProcessID));
                more = Process32NextW(snap, &mut e).is_ok();
            }
            let _ = CloseHandle(snap);
        }
        out
    }

    pub fn parent_of(pid: u32) -> Option<u32> {
        snapshot().into_iter().find(|(p, _)| *p == pid).map(|(_, parent)| parent).filter(|&p| p != 0)
    }

    /// When `pid` started (file-time ticks), None if it isn't running.
    pub fn started_at(pid: u32) -> Option<u64> {
        // What GetExitCodeProcess says while a process runs.
        const STILL_ACTIVE: u32 = 259;
        // SAFETY: the handle is closed before returning; the out-params live
        // on the stack for the calls.
        unsafe {
            let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
            let (mut created, mut exited, mut kernel, mut user) = (FILETIME::default(), FILETIME::default(), FILETIME::default(), FILETIME::default());
            let mut code = 0u32;
            let ok = GetProcessTimes(h, &mut created, &mut exited, &mut kernel, &mut user).is_ok()
                && GetExitCodeProcess(h, &mut code).is_ok()
                && code == STILL_ACTIVE;
            let _ = CloseHandle(h);
            ok.then_some((u64::from(created.dwHighDateTime) << 32) | u64::from(created.dwLowDateTime))
        }
    }

    /// The processes running now that `parents` started: (parent, child,
    /// its command line). One that started before its parent isn't its:
    /// Windows gave that parent's id to a new process after the real one
    /// ended.
    pub fn children_of(parents: &[u32]) -> Vec<(u32, u32, String)> {
        if parents.is_empty() {
            return Vec::new();
        }
        snapshot()
            .into_iter()
            .filter(|(child, parent)| *child != 0 && parents.contains(parent))
            .filter(|&(child, parent)| matches!((started_at(parent), started_at(child)), (Some(p), Some(c)) if c >= p))
            .map(|(child, parent)| (parent, child, command_line(child).unwrap_or_default()))
            .collect()
    }

    /// Process `pid`'s command line (None: it's gone, or not this user's to
    /// read), through `ProcessCommandLineInformation`: a UNICODE_STRING,
    /// its text after it.
    pub fn command_line(pid: u32) -> Option<String> {
        #[link(name = "ntdll", kind = "raw-dylib")]
        extern "system" {
            fn NtQueryInformationProcess(process: HANDLE, class: u32, info: *mut std::ffi::c_void, len: u32, returned: *mut u32) -> i32;
        }
        const COMMAND_LINE: u32 = 60;
        #[repr(C)]
        struct UnicodeString {
            length: u16,
            maximum: u16,
            buffer: *const u16,
        }
        // A command line is at most 32767 characters; 8-byte aligned.
        let mut buf = vec![0u64; (65536 + 64) / 8];
        // SAFETY: the handle is closed before returning; the buffer outlives
        // the call, and on success starts with the UNICODE_STRING, whose
        // text (`length` bytes) lies within it.
        unsafe {
            let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
            let mut returned = 0u32;
            let status = NtQueryInformationProcess(h, COMMAND_LINE, buf.as_mut_ptr().cast(), (buf.len() * 8) as u32, &mut returned);
            let _ = CloseHandle(h);
            if status < 0 {
                return None;
            }
            let s = &*(buf.as_ptr() as *const UnicodeString);
            if s.buffer.is_null() || s.length == 0 {
                return Some(String::new());
            }
            Some(String::from_utf16_lossy(std::slice::from_raw_parts(s.buffer, s.length as usize / 2)))
        }
    }

    #[link(name = "kernel32", kind = "raw-dylib")]
    extern "system" {
        fn GetConsoleProcessList(list: *mut u32, count: u32) -> u32;
        fn FreeConsole() -> i32;
        fn SetStdHandle(which: u32, handle: HANDLE) -> i32;
        fn GetCurrentProcess() -> HANDLE;
    }
    #[link(name = "advapi32", kind = "raw-dylib")]
    extern "system" {
        fn OpenProcessToken(process: HANDLE, access: u32, token: *mut HANDLE) -> i32;
    }
    #[link(name = "userenv", kind = "raw-dylib")]
    extern "system" {
        fn GetUserProfileDirectoryW(token: HANDLE, dir: *mut u16, size: *mut u32) -> i32;
    }

    /// The account's own profile folder (`C:\Users\<name>`), as Windows
    /// keeps it: not `%USERPROFILE%`, which anyone may set.
    pub fn profile_dir() -> Option<String> {
        const TOKEN_QUERY: u32 = 8;
        // SAFETY: the token is closed before returning; the buffer and its
        // size (in characters) outlive the calls.
        unsafe {
            let mut token = HANDLE::default();
            if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
                return None;
            }
            let mut buf = vec![0u16; 1024];
            let mut size = buf.len() as u32;
            let ok = GetUserProfileDirectoryW(token, buf.as_mut_ptr(), &mut size) != 0;
            let _ = CloseHandle(token);
            if !ok {
                return None;
            }
            let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
            Some(String::from_utf16_lossy(&buf[..len])).filter(|p| !p.is_empty())
        }
    }

    /// `super::leave_own_console`.
    pub fn leave_own_console() -> bool {
        // STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, STD_ERROR_HANDLE: -10, -11, -12.
        const STD: [u32; 3] = [0xFFFF_FFF6, 0xFFFF_FFF5, 0xFFFF_FFF4];
        let mut list = [0u32; 4];
        // SAFETY: the list and its length; FreeConsole and SetStdHandle take
        // no pointers. A null standard handle is what Rust writes nothing to.
        unsafe {
            if !super::console_is_its_own(GetConsoleProcessList(list.as_mut_ptr(), list.len() as u32)) {
                return false;
            }
            if FreeConsole() == 0 {
                return false;
            }
            for h in STD {
                SetStdHandle(h, HANDLE::default());
            }
        }
        true
    }

    /// End `pid` now.
    pub fn stop(pid: u32) -> bool {
        // SAFETY: the handle is closed before returning.
        unsafe {
            let Ok(h) = OpenProcess(PROCESS_TERMINATE, false, pid) else { return false };
            let ok = TerminateProcess(h, 1).is_ok();
            let _ = CloseHandle(h);
            ok
        }
    }
}

/// Whether `pid` is running.
pub fn alive(pid: u32) -> bool {
    pid != 0 && started_at(pid).is_some()
}

/// Stop them all now (frozen first, so none starts another meanwhile).
/// How many went.
pub fn stop_all(pids: &[u32]) -> usize {
    #[cfg(unix)]
    {
        for &p in pids {
            // SAFETY: kill with a pid and a signal number has no memory effects.
            unsafe { libc::kill(p as libc::pid_t, libc::SIGSTOP) };
        }
        // SAFETY: as above.
        pids.iter().filter(|&&p| unsafe { libc::kill(p as libc::pid_t, libc::SIGKILL) } == 0).count()
    }
    #[cfg(windows)]
    {
        pids.iter().filter(|&&p| stop(p)).count()
    }
}

// ------------------------------------------------------------------ notifications

/// Whether desktop notifications are shown: `CLAUDE_MEMGUARD_NOTIFY=off`
/// never, `=on` even on a home that isn't the account's own (a test's,
/// with a `notify-send` of its own), else on the account's own home only
/// (`live_here`).
pub fn notifications_on() -> bool {
    match std::env::var("CLAUDE_MEMGUARD_NOTIFY").as_deref() {
        Ok("off" | "0") => false,
        Ok("on" | "1") => true,
        _ => live_here(),
    }
}

/// A desktop notification: Linux through `notify-send` (freedesktop
/// notifications), macOS through `osascript`, Windows none (the log only).
/// One that can't be shown (no `notify-send`) is logged once and `status`
/// says so (`state::notified`), until one is.
pub fn notify(title: &str, body: &str, urgent: bool) {
    if !notifications_on() {
        return;
    }
    #[cfg(target_os = "linux")]
    {
        let out = Command::new("notify-send")
            .args(["--app-name=claude-memguard", "-u", if urgent { "critical" } else { "normal" }, title, body])
            .stdin(std::process::Stdio::null())
            .output();
        crate::state::notified(sent("notify-send", "isn't installed (it comes with libnotify)", out));
    }
    #[cfg(target_os = "macos")]
    {
        let _ = urgent;
        let script = format!("display notification {} with title {}", applescript_string(body), applescript_string(title));
        let out = Command::new("/usr/bin/osascript").args(["-e", &script]).stdin(std::process::Stdio::null()).output();
        crate::state::notified(sent("osascript", "isn't there", out));
    }
    #[cfg(windows)]
    {
        let _ = (title, body, urgent);
    }
}

/// Whether a notifier's run showed it; else why not, in words.
#[cfg_attr(windows, allow(dead_code))]
pub fn sent(program: &str, missing: &str, out: std::io::Result<std::process::Output>) -> Result<(), String> {
    match out {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Err(format!("{program} {missing}")),
        Err(e) => Err(format!("couldn't run {program}: {e}")),
        Ok(o) if !o.status.success() => {
            let err = String::from_utf8_lossy(&o.stderr);
            let first = err.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or_default();
            Err(if first.is_empty() {
                format!("{program} ended with {}", o.status)
            } else {
                format!("{program} ended with {}: {}", o.status, crate::procs::short(first, 120))
            })
        }
        Ok(_) => Ok(()),
    }
}

/// `s` as an AppleScript string literal: in double quotes, with `\` and `"`
/// escaped, and line breaks as `\n` / `\r` so the literal stays on one line.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub fn applescript_string(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
            '\\' => out.push_str(r"\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str(r"\n"),
            '\r' => out.push_str(r"\r"),
            _ => out.push(c),
        }
    }
    out.push('"');
    out
}

// ------------------------------------------------------------------ the registry

#[cfg(windows)]
pub mod registry {
    //! The current user's string values: the Run key.

    use windows::core::HSTRING;
    use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_PATH_NOT_FOUND, ERROR_SUCCESS};
    use windows::Win32::System::Registry::{RegDeleteKeyValueW, RegGetValueW, RegSetKeyValueW, HKEY_CURRENT_USER, REG_SZ, RRF_RT_REG_SZ};

    /// A string value under HKEY_CURRENT_USER, if it's there.
    pub fn string(path: &str, name: &str) -> Option<String> {
        let (path, name) = (HSTRING::from(path), HSTRING::from(name));
        let mut size = 0u32;
        // SAFETY: the first call only asks for the size; the second gets a
        // buffer of that size.
        unsafe {
            if RegGetValueW(HKEY_CURRENT_USER, &path, &name, RRF_RT_REG_SZ, None, None, Some(&mut size)) != ERROR_SUCCESS {
                return None;
            }
            let mut buf = vec![0u16; (size as usize).div_ceil(2)];
            let mut size = (buf.len() * 2) as u32;
            if RegGetValueW(HKEY_CURRENT_USER, &path, &name, RRF_RT_REG_SZ, None, Some(buf.as_mut_ptr().cast()), Some(&mut size)) != ERROR_SUCCESS {
                return None;
            }
            let len = buf.iter().position(|c| *c == 0).unwrap_or(buf.len());
            Some(String::from_utf16_lossy(&buf[..len]))
        }
    }

    /// Write a string value (REG_SZ), making the key if need be.
    pub fn set_string(path: &str, name: &str, value: &str) -> Result<(), String> {
        let data: Vec<u16> = value.encode_utf16().chain(Some(0)).collect();
        // SAFETY: `data` outlives the call; its size is given in bytes.
        let r = unsafe {
            RegSetKeyValueW(HKEY_CURRENT_USER, &HSTRING::from(path), &HSTRING::from(name), REG_SZ.0, Some(data.as_ptr().cast()), (data.len() * 2) as u32)
        };
        if r == ERROR_SUCCESS {
            Ok(())
        } else {
            Err(format!("couldn't write {path}\\{name} (error {})", r.0))
        }
    }

    /// Remove a value; fine if it isn't there.
    pub fn delete_value(path: &str, name: &str) -> Result<(), String> {
        // SAFETY: plain call with strings that outlive it.
        let r = unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, &HSTRING::from(path), &HSTRING::from(name)) };
        if r == ERROR_SUCCESS || r == ERROR_FILE_NOT_FOUND || r == ERROR_PATH_NOT_FOUND {
            Ok(())
        } else {
            Err(format!("couldn't remove {path}\\{name} (error {})", r.0))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dates_go_both_ways() {
        assert_eq!(civil_from_days(0), (1970, 1, 1));
        assert_eq!(days_from_civil(2024, 2, 29), 19_782);
        assert_eq!(civil_from_days(19_782), (2024, 2, 29));
        assert_eq!(clock_at(86_400 + 3_661, 0), "1970-01-02 01:01:01");
        assert_eq!(clock_at(0, -3_600), "1969-12-31 23:00:00");
    }

    #[test]
    fn applescript_strings_stay_one_line() {
        assert_eq!(applescript_string("a \"b\"\\\nc"), r#""a \"b\"\\\nc""#);
    }

    #[test]
    fn a_windows_home_is_told_from_the_accounts_own() {
        assert!(same_windows_path(r"C:\Users\Ann", r"C:\Users\Ann"));
        assert!(same_windows_path(r"c:\users\ann\", r"C:\Users\Ann"), "case and a trailing backslash aside");
        assert!(same_windows_path("C:/Users/Ann", r"\\?\C:\Users\Ann"), "slashes and the long-path prefix aside");
        assert!(!same_windows_path(r"C:\Users\Ann\AppData\Local\Temp\claude-memguard-wf-x\home", r"C:\Users\Ann"), "a test's home isn't");
        assert!(!same_windows_path(r"C:\Users\Annie", r"C:\Users\Ann"));
        assert!(!same_windows_path("", ""), "no home is nobody's");
    }

    /// Windows' sign-in console: let go only of one this program has alone.
    #[test]
    fn only_a_console_of_its_own_is_let_go() {
        assert!(console_is_its_own(1), "the Run key's: Windows made it for this program");
        assert!(!console_is_its_own(0), "no console at all (a service, a pipe)");
        assert!(!console_is_its_own(2), "a shell's window: `claude-memguard run` typed in cmd or PowerShell");
        assert!(!console_is_its_own(3));
        #[cfg(not(windows))]
        assert!(!leave_own_console(), "nothing to do elsewhere");
    }

    #[test]
    fn a_notifier_that_isnt_there_or_fails_says_why() {
        let missing = std::io::Error::from(std::io::ErrorKind::NotFound);
        assert_eq!(sent("notify-send", "isn't installed", Err(missing)), Err("notify-send isn't installed".to_string()));
        let denied = std::io::Error::from(std::io::ErrorKind::PermissionDenied);
        assert!(sent("notify-send", "isn't installed", Err(denied)).unwrap_err().starts_with("couldn't run notify-send: "));
        #[cfg(unix)]
        {
            let out = |args: &[&str]| Command::new("sh").arg("-c").args(args).output();
            assert_eq!(sent("x", "", out(&["exit 0"])), Ok(()));
            let failed = sent("notify-send", "", out(&["echo; echo '  Cannot autolaunch D-Bus  ' >&2; echo more >&2; exit 1"])).unwrap_err();
            assert!(failed.starts_with("notify-send ended with ") && failed.ends_with(": Cannot autolaunch D-Bus"), "{failed}");
            assert!(sent("notify-send", "", out(&["exit 3"])).unwrap_err().starts_with("notify-send ended with "));
        }
    }

    #[test]
    fn this_process_is_alive_and_has_a_parent() {
        let me = std::process::id();
        assert!(alive(me));
        assert!(parent_of(me).is_some());
        assert!(!alive(0));
    }
}
