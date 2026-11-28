//! The watcher started at sign-in: a systemd user service on Linux, a
//! LaunchAgent on macOS, the Run key on Windows. `live` false (a home that
//! isn't the account's own, `--no-start`, `CLAUDE_MEMGUARD_FILES_ONLY`):
//! the files only, nothing started, and on Windows the registry untouched.

use std::path::Path;

/// The Linux user service's name.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub const UNIT: &str = "claude-memguard.service";
/// The macOS LaunchAgent's label.
pub const AGENT_LABEL: &str = "io.github.claude-memguard";
/// The Windows Run key's value.
#[cfg_attr(not(windows), allow(dead_code))]
pub const RUN_VALUE: &str = "claude-memguard";

/// The user service's unit (`%` doubled, as systemd reads it).
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub fn unit_text(exe: &Path) -> String {
    let exe = exe.to_string_lossy().replace('%', "%%");
    format!(
        "[Unit]\n\
         Description=claude-memguard: keeps this PC from running out of memory under many Claude Code sessions\n\
         \n\
         [Service]\n\
         Type=simple\n\
         ExecStart=\"{exe}\" run\n\
         Restart=always\n\
         RestartSec=3\n\
         SyslogIdentifier=claude-memguard\n\
         \n\
         [Install]\n\
         WantedBy=default.target\n"
    )
}

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn xml(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

/// The LaunchAgent's property list.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub fn plist_text(exe: &Path) -> String {
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
         <!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n\
         <plist version=\"1.0\">\n<dict>\n\
         \t<key>Label</key><string>{AGENT_LABEL}</string>\n\
         \t<key>ProgramArguments</key><array><string>{}</string><string>run</string></array>\n\
         \t<key>RunAtLoad</key><true/>\n\
         \t<key>KeepAlive</key><true/>\n\
         \t<key>ProcessType</key><string>Interactive</string>\n\
         </dict>\n</plist>\n",
        xml(&exe.to_string_lossy())
    )
}

/// The Run key's line. Windows opens a console window for it at sign-in
/// (it's a console program); `run` lets go of a console that's its alone
/// (`platform::leave_own_console`), so none stays on the desktop.
#[cfg_attr(not(windows), allow(dead_code))]
pub fn run_line(exe: &Path) -> String {
    format!("\"{}\" run", exe.display())
}

#[cfg(target_os = "linux")]
pub use linux::{install, installed, remove, where_};
#[cfg(target_os = "macos")]
pub use macos::{install, installed, remove, where_};
#[cfg(windows)]
pub use win::{install, installed, remove, where_};

#[cfg(target_os = "linux")]
mod linux {
    use super::*;
    use crate::platform::{alive, now};
    use crate::state::{read_state, write_atomic};
    use std::path::PathBuf;
    use std::process::Command;
    use std::time::Duration;

    fn unit_file() -> Option<PathBuf> {
        Some(crate::platform::config_base()?.join("systemd").join("user").join(UNIT))
    }

    /// Where it's set up, in words.
    pub fn where_() -> String {
        unit_file().map_or_else(|| UNIT.to_string(), |p| p.display().to_string())
    }

    fn systemctl(args: &[&str]) -> Result<(), String> {
        let out = Command::new("systemctl")
            .arg("--user")
            .args(args)
            .stdin(std::process::Stdio::null())
            .output()
            .map_err(|e| format!("couldn't run systemctl: {e}"))?;
        if out.status.success() {
            return Ok(());
        }
        let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
        Err(if err.is_empty() { format!("systemctl --user {} ended with {}", args.join(" "), out.status) } else { err })
    }

    pub fn installed() -> bool {
        unit_file().and_then(|p| std::fs::read_to_string(p).ok()).is_some_and(|t| t.contains("\" run"))
    }

    pub fn install(exe: &Path, live: bool) -> Result<String, String> {
        let path = unit_file().ok_or("no config folder")?;
        let text = unit_text(exe);
        let changed = std::fs::read_to_string(&path).ok().as_deref() != Some(text.as_str());
        if changed {
            write_atomic(&path, text.as_bytes())?;
        }
        if !live {
            return Ok(format!("the watcher's unit written ({}), not started", path.display()));
        }
        systemctl(&["daemon-reload"])?;
        systemctl(&["enable", UNIT])?;
        let running = Command::new("systemctl").args(["--user", "is-active", "--quiet", UNIT]).status().is_ok_and(|s| s.success());
        systemctl(&[if changed || !running { "restart" } else { "start" }, UNIT])?;
        // Its first look written.
        for _ in 0..20 {
            if read_state().is_some_and(|s| s.fresh(now()) && alive(s.pid)) {
                return Ok(format!("watching (systemd user service {UNIT}, at every sign-in)"));
            }
            std::thread::sleep(Duration::from_millis(250));
        }
        Ok(format!("started (systemd user service {UNIT}); it hasn't written its first look yet"))
    }

    pub fn remove(live: bool) -> Result<bool, String> {
        let Some(path) = unit_file().filter(|p| p.exists()) else { return Ok(false) };
        if live {
            let _ = systemctl(&["disable", "--now", UNIT]);
        }
        std::fs::remove_file(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        if live {
            let _ = systemctl(&["daemon-reload"]);
        }
        Ok(true)
    }
}

#[cfg(target_os = "macos")]
mod macos {
    use super::*;
    use crate::state::write_atomic;
    use std::path::PathBuf;
    use std::process::Command;

    fn plist_file() -> Option<PathBuf> {
        Some(crate::platform::home()?.join("Library").join("LaunchAgents").join(format!("{AGENT_LABEL}.plist")))
    }

    pub fn where_() -> String {
        plist_file().map_or_else(|| AGENT_LABEL.to_string(), |p| p.display().to_string())
    }

    fn domain() -> String {
        // SAFETY: getuid takes nothing.
        format!("gui/{}", unsafe { libc::getuid() })
    }

    fn loaded() -> bool {
        Command::new("/bin/launchctl").args(["print", &format!("{}/{AGENT_LABEL}", domain())]).output().is_ok_and(|o| o.status.success())
    }

    pub fn installed() -> bool {
        plist_file().is_some_and(|p| p.is_file())
    }

    pub fn install(exe: &Path, live: bool) -> Result<String, String> {
        let path = plist_file().ok_or("no home folder")?;
        let text = plist_text(exe);
        let changed = std::fs::read_to_string(&path).ok().as_deref() != Some(text.as_str());
        if changed {
            write_atomic(&path, text.as_bytes())?;
        }
        if !live {
            return Ok(format!("the watcher's LaunchAgent written ({}), not started", path.display()));
        }
        if changed && loaded() {
            let _ = Command::new("/bin/launchctl").args(["bootout", &format!("{}/{AGENT_LABEL}", domain())]).output();
        }
        if !loaded() {
            let out = Command::new("/bin/launchctl")
                .args(["bootstrap", &domain(), &path.to_string_lossy()])
                .output()
                .map_err(|e| format!("couldn't run launchctl: {e}"))?;
            if !out.status.success() && !loaded() {
                return Err(format!("launchctl bootstrap: {}", String::from_utf8_lossy(&out.stderr).trim()));
            }
        }
        Ok(format!("watching (LaunchAgent {AGENT_LABEL}, at every sign-in)"))
    }

    pub fn remove(live: bool) -> Result<bool, String> {
        let Some(path) = plist_file().filter(|p| p.exists()) else { return Ok(false) };
        if live {
            let _ = Command::new("/bin/launchctl").args(["bootout", &format!("{}/{AGENT_LABEL}", domain())]).output();
        }
        std::fs::remove_file(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        Ok(true)
    }
}

#[cfg(windows)]
mod win {
    use super::*;
    use crate::platform::registry::{delete_value, set_string, string};
    use crate::platform::{alive, now, stop_all};
    use crate::state::read_state;

    const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";

    pub fn where_() -> String {
        format!(r"HKCU\{RUN_KEY}\{RUN_VALUE}")
    }

    /// On a home that isn't the account's own (a test's), the registry
    /// isn't that home's: nothing is read of it.
    pub fn installed() -> bool {
        crate::platform::live_here() && string(RUN_KEY, RUN_VALUE).is_some_and(|v| v.contains("\" run"))
    }

    pub fn install(exe: &Path, live: bool) -> Result<String, String> {
        if !live {
            return Ok("the watcher not set to start at sign-in (files only: the registry is left alone)".into());
        }
        let line = run_line(exe);
        if string(RUN_KEY, RUN_VALUE).as_deref() != Some(line.as_str()) {
            set_string(RUN_KEY, RUN_VALUE, &line)?;
        }
        let running = read_state().filter(|s| s.fresh(now()) && alive(s.pid));
        if let Some(st) = &running {
            // Another copy's watcher (an older one, elsewhere): this one's instead.
            if !st.exe.eq_ignore_ascii_case(&exe.to_string_lossy()) {
                stop_all(&[st.pid]);
                std::thread::sleep(std::time::Duration::from_millis(500));
            } else {
                return Ok("watching (at every sign-in)".into());
            }
        }
        crate::watcher::spawn(exe)?;
        Ok("watching (started now and at every sign-in)".into())
    }

    pub fn remove(live: bool) -> Result<bool, String> {
        if !live || string(RUN_KEY, RUN_VALUE).is_none() {
            return Ok(false);
        }
        delete_value(RUN_KEY, RUN_VALUE)?;
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_unit_runs_this_program() {
        let u = unit_text(Path::new("/home/user/.cargo/bin/claude-memguard"));
        assert!(
            u.contains("ExecStart=\"/home/user/.cargo/bin/claude-memguard\" run")
                && u.contains("Restart=always")
                && u.contains("SyslogIdentifier=claude-memguard")
        );
        assert!(unit_text(Path::new("/x/50%/claude-memguard")).contains("/x/50%%/claude-memguard"));
    }

    #[test]
    fn the_launch_agent_and_run_line_say_run() {
        let p = plist_text(Path::new("/Applications/A & <B>/claude-memguard"));
        assert!(p.contains("<string>/Applications/A &amp; &lt;B&gt;/claude-memguard</string><string>run</string>"), "{p}");
        assert!(p.contains(&format!("<key>Label</key><string>{AGENT_LABEL}</string>")));
        assert_eq!(run_line(Path::new("C:/bin/claude-memguard.exe")), "\"C:/bin/claude-memguard.exe\" run");
    }

    /// macOS: the LaunchAgent is a property list launchd takes, whatever the
    /// program's path has in it (plutil only reads the test's own file).
    #[cfg(target_os = "macos")]
    #[test]
    fn the_launch_agent_is_a_property_list_macos_takes() {
        use std::process::Command;
        let p = std::env::temp_dir().join(format!("claude-memguard-agent-{}.plist", std::process::id()));
        std::fs::write(&p, plist_text(Path::new("/Applications/A & <B>.app/Contents/MacOS/claude-memguard"))).unwrap();
        let out = Command::new("/usr/bin/plutil").arg("-lint").arg(&p).output();
        let _ = std::fs::remove_file(&p);
        let out = out.expect("plutil runs on macOS");
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stdout));
    }
}
