//! Claude Code's `settings.json`: memguard's hooks put in beside anyone
//! else's, and taken out again, leaving theirs as they were. A hook entry
//! is ours when its command runs this program's `hook` (`is_ours`).

use std::path::{Path, PathBuf};

use serde_json::{json, Map, Value};

use crate::memory::Config;
use crate::state::write_atomic;

/// The tools whose new runs wait while memory is low: commands, and what
/// starts more sessions' worth of work (subagents, workflows).
pub const HOLD_TOOLS: &str = "Bash|PowerShell|Agent|Task|Workflow";
/// The tools whose end may need a word (a command memguard stopped).
pub const AFTER_TOOLS: &str = "Bash|PowerShell";
/// The events memguard hooks.
pub const EVENTS: [&str; 3] = ["SessionStart", "PreToolUse", "PostToolUse"];
/// What every hook command of ours starts its program's name with.
const NAME: &str = "claude-memguard";

/// Claude Code's own folder: `CLAUDE_CONFIG_DIR`, else `~/.claude`.
pub fn claude_dir() -> Option<PathBuf> {
    std::env::var_os("CLAUDE_CONFIG_DIR").filter(|v| !v.is_empty()).map(PathBuf::from).or_else(|| crate::platform::home().map(|h| h.join(".claude")))
}

pub fn settings_path() -> Option<PathBuf> {
    claude_dir().map(|d| d.join("settings.json"))
}

/// Our hook's command line, for `exe` (forward slashes: Claude runs hooks
/// in bash, Git Bash on Windows).
pub fn hook_command(exe: &Path) -> String {
    format!("\"{}\" hook", exe.to_string_lossy().replace('\\', "/"))
}

/// Whether a hook's command line is one of ours: `"<…/claude-memguard…>" hook`.
pub fn is_ours_command(c: &str) -> bool {
    let Some(rest) = c.trim().strip_prefix('"') else { return false };
    let Some((program, after)) = rest.split_once('"') else { return false };
    let name = program.rsplit(['/', '\\']).next().unwrap_or(program);
    after.trim() == "hook" && name.to_ascii_lowercase().starts_with(NAME)
}

/// Whether a hooks entry (`{"matcher": …, "hooks": [...]}`) is ours.
pub fn is_ours(entry: &Value) -> bool {
    entry.get("hooks").and_then(Value::as_array).is_some_and(|hs| hs.iter().any(|h| h.get("command").and_then(Value::as_str).is_some_and(is_ours_command)))
}

/// Claude's `hooks` setting without memguard's entries (an event left with
/// none goes too).
pub fn without_ours(hooks: &Value) -> Value {
    let Value::Object(m) = hooks else { return hooks.clone() };
    let mut out = Map::new();
    for (event, list) in m {
        match list {
            Value::Array(a) => {
                let kept: Vec<Value> = a.iter().filter(|e| !is_ours(e)).cloned().collect();
                if !kept.is_empty() {
                    out.insert(event.clone(), Value::Array(kept));
                }
            }
            other => {
                out.insert(event.clone(), other.clone());
            }
        }
    }
    Value::Object(out)
}

/// `theirs` (anyone's hooks but ours) with `ours`'s entries of ours added
/// after theirs, event by event.
pub fn with_ours(theirs: &Value, ours: Option<&Value>) -> Value {
    let mine: Vec<(String, Value)> = match ours {
        Some(Value::Object(m)) => m
            .iter()
            .filter_map(|(event, list)| {
                let mine: Vec<Value> = list.as_array()?.iter().filter(|e| is_ours(e)).cloned().collect();
                (!mine.is_empty()).then(|| (event.clone(), Value::Array(mine)))
            })
            .collect(),
        _ => Vec::new(),
    };
    if mine.is_empty() {
        return theirs.clone();
    }
    let mut out = match without_ours(theirs) {
        Value::Object(m) => m,
        _ => Map::new(),
    };
    for (event, m) in mine {
        let list = out.entry(event).or_insert_with(|| Value::Array(Vec::new()));
        if let (Value::Array(a), Value::Array(m)) = (list, m) {
            a.extend(m);
        }
    }
    Value::Object(out)
}

/// The hooks memguard wants, for `exe`.
pub fn wanted_hooks(exe: &Path, cfg: &Config) -> Value {
    let cmd = hook_command(exe);
    let entry = |matcher: Option<&str>, timeout: u64| {
        let mut e = json!({ "hooks": [{ "type": "command", "command": cmd, "timeout": timeout }] });
        if let Some(m) = matcher {
            e["matcher"] = Value::String(m.to_string());
        }
        e
    };
    json!({
        "SessionStart": [entry(None, 15)],
        "PreToolUse": [entry(Some(HOLD_TOOLS), cfg.wait_secs + 30)],
        "PostToolUse": [entry(Some(AFTER_TOOLS), 15)],
    })
}

/// A settings file as a JSON object: none (or an empty file) is an empty
/// one; one that isn't a JSON object is an error, and is left alone.
pub fn read_settings(path: &Path) -> Result<Map<String, Value>, String> {
    match std::fs::read_to_string(path) {
        Err(_) => Ok(Map::new()),
        Ok(t) if t.trim().is_empty() => Ok(Map::new()),
        Ok(t) => match serde_json::from_str(&t) {
            Ok(Value::Object(m)) => Ok(m),
            _ => Err(format!("{} isn't a JSON object: fix it, then install again", path.display())),
        },
    }
}

fn write_settings(path: &Path, m: &Map<String, Value>) -> Result<(), String> {
    let text = serde_json::to_string_pretty(&Value::Object(m.clone())).map_err(|e| e.to_string())? + "\n";
    write_atomic(path, text.as_bytes())
}

/// Put memguard's hooks in Claude's settings at `path` (anyone else's left
/// as they are; an older copy of ours replaced); true when that changed
/// anything.
pub fn put_hooks(path: &Path, exe: &Path, cfg: &Config) -> Result<bool, String> {
    let mut m = read_settings(path)?;
    let had = m.get("hooks").cloned();
    if had.as_ref().is_some_and(|h| !h.is_object()) {
        return Err(format!("{}: \"hooks\" isn't an object: fix it, then install again", path.display()));
    }
    let theirs = had.as_ref().map_or_else(|| json!({}), without_ours);
    let new = with_ours(&theirs, Some(&wanted_hooks(exe, cfg)));
    if had.as_ref() == Some(&new) {
        return Ok(false);
    }
    m.insert("hooks".into(), new);
    write_settings(path, &m)?;
    Ok(true)
}

/// Take memguard's hooks out of Claude's settings at `path`; true when
/// there were any.
pub fn remove_hooks(path: &Path) -> Result<bool, String> {
    let mut m = read_settings(path)?;
    let Some(had) = m.get("hooks").cloned() else { return Ok(false) };
    let theirs = without_ours(&had);
    if theirs == had {
        return Ok(false);
    }
    if theirs.as_object().is_some_and(Map::is_empty) {
        m.remove("hooks");
    } else {
        m.insert("hooks".into(), theirs);
    }
    write_settings(path, &m)?;
    Ok(true)
}

/// Our hooks' command in the settings at `path`, if they're there (all
/// three events).
pub fn hooks_in(path: &Path) -> Option<String> {
    let m = read_settings(path).ok()?;
    let hooks = m.get("hooks")?.as_object()?;
    let mut cmd = None;
    for event in EVENTS {
        let e = hooks.get(event)?.as_array()?.iter().find(|e| is_ours(e))?;
        cmd = e["hooks"].as_array()?.iter().find_map(|h| h.get("command")?.as_str().filter(|c| is_ours_command(c)).map(str::to_string));
    }
    cmd
}

#[cfg(test)]
mod tests {
    use super::*;

    fn exe() -> PathBuf {
        PathBuf::from("/home/user/.cargo/bin/claude-memguard")
    }

    fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("claude-memguard-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn our_commands_are_told_from_anyone_elses() {
        assert!(is_ours_command("\"/home/user/.cargo/bin/claude-memguard\" hook"));
        assert!(is_ours_command("\"C:/Users/user/bin/claude-memguard.exe\" hook"));
        assert!(is_ours_command("  \"/opt/claude-memguard-1.0/claude-memguard\" hook "));
        assert!(!is_ours_command("\"/usr/bin/other-tool\" hook"), "another program's hook");
        assert!(!is_ours_command("\"/home/user/bin/claude-memguard\" run"));
        assert!(!is_ours_command("claude-memguard hook"), "not as we write it: not ours to touch");
        assert!(!is_ours_command("echo \"claude-memguard\" hook"));
        assert!(!is_ours_command("\"/x/other-tool\" memguard hook"), "another tool with a memguard of its own");
        assert_eq!(hook_command(Path::new("C:\\Users\\user\\claude-memguard.exe")), "\"C:/Users/user/claude-memguard.exe\" hook");
    }

    #[test]
    fn hooks_go_in_beside_anyone_elses_and_come_out_again() {
        let dir = temp("hooks");
        let path = dir.join("settings.json");
        let theirs = json!({"PreToolUse": [{"matcher": "Edit", "hooks": [{"type": "command", "command": "lint"}]}]});
        std::fs::write(&path, serde_json::to_string(&json!({"model": "x", "hooks": theirs})).unwrap()).unwrap();
        let c = Config::default();
        assert!(put_hooks(&path, &exe(), &c).unwrap());
        assert!(!put_hooks(&path, &exe(), &c).unwrap(), "twice changes nothing");
        assert_eq!(hooks_in(&path).as_deref(), Some("\"/home/user/.cargo/bin/claude-memguard\" hook"));
        let m = read_settings(&path).unwrap();
        assert_eq!(m["model"], "x");
        assert_eq!(m["hooks"]["PreToolUse"].as_array().unwrap().len(), 2, "theirs kept, ours beside it");
        assert_eq!(m["hooks"]["PreToolUse"][0], theirs["PreToolUse"][0], "theirs first, as it was");
        assert_eq!(m["hooks"]["PreToolUse"][1]["matcher"], HOLD_TOOLS);
        assert_eq!(m["hooks"]["PreToolUse"][1]["hooks"][0]["timeout"], 150);
        assert_eq!(m["hooks"]["PostToolUse"][0]["matcher"], AFTER_TOOLS);
        assert!(m["hooks"]["SessionStart"][0].get("matcher").is_none());
        assert_eq!(without_ours(&m["hooks"]), theirs);
        // Another copy of this program: pointed here, not added again.
        assert!(put_hooks(&path, Path::new("C:\\Users\\user\\Desktop\\claude-memguard.exe"), &c).unwrap());
        assert_eq!(hooks_in(&path).as_deref(), Some("\"C:/Users/user/Desktop/claude-memguard.exe\" hook"));
        assert_eq!(read_settings(&path).unwrap()["hooks"]["PreToolUse"].as_array().unwrap().len(), 2, "replaced, not added again");
        // A longer wait: the timeout follows.
        let longer = Config { wait_secs: 300, ..Config::default() };
        assert!(put_hooks(&path, &exe(), &longer).unwrap());
        assert_eq!(read_settings(&path).unwrap()["hooks"]["PreToolUse"][1]["hooks"][0]["timeout"], 330);
        assert!(remove_hooks(&path).unwrap());
        assert_eq!(read_settings(&path).unwrap()["hooks"], theirs);
        assert_eq!(read_settings(&path).unwrap()["model"], "x");
        assert!(!remove_hooks(&path).unwrap(), "nothing of ours left");
        assert_eq!(hooks_in(&path), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn nothing_but_ours_the_key_goes_with_them() {
        let dir = temp("only");
        let path = dir.join("settings.json");
        assert!(put_hooks(&path, &exe(), &Config::default()).unwrap(), "no file yet: made");
        assert_eq!(read_settings(&path).unwrap()["hooks"], wanted_hooks(&exe(), &Config::default()));
        remove_hooks(&path).unwrap();
        assert!(!read_settings(&path).unwrap().contains_key("hooks"));
        std::fs::write(&path, "").unwrap();
        assert!(put_hooks(&path, &exe(), &Config::default()).unwrap(), "an empty file is an empty object");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_settings_file_that_isnt_json_is_left_alone() {
        let dir = temp("bad");
        let path = dir.join("settings.json");
        for text in ["{ not json", "[1, 2]", r#"{"hooks": "x"}"#] {
            std::fs::write(&path, text).unwrap();
            assert!(put_hooks(&path, &exe(), &Config::default()).is_err(), "{text}");
            assert_eq!(std::fs::read_to_string(&path).unwrap(), text, "unchanged");
        }
        std::fs::write(&path, "{ not json").unwrap();
        assert!(remove_hooks(&path).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn ours_added_to_theirs_and_taken_out_leave_theirs() {
        let ours = wanted_hooks(&exe(), &Config::default());
        let theirs = json!({"Stop": [{"hooks": [{"type": "command", "command": "say done"}]}], "PreToolUse": [{"matcher": "Bash", "hooks": [{"type": "command", "command": "guard"}]}]});
        let got = with_ours(&theirs, Some(&ours));
        assert_eq!(without_ours(&got), theirs);
        assert_eq!(got["SessionStart"], ours["SessionStart"]);
        assert_eq!(got["PreToolUse"].as_array().unwrap().len(), 2);
        assert_eq!(with_ours(&theirs, None), theirs);
        assert_eq!(with_ours(&json!({}), Some(&ours)), ours, "none of theirs: ours alone");
        assert_eq!(with_ours(&theirs, Some(&theirs)), theirs, "nothing of ours to add");
        assert_eq!(without_ours(&json!({"Odd": "not a list"})), json!({"Odd": "not a list"}), "what it doesn't know is kept");
        assert_eq!(without_ours(&json!(null)), json!(null));
    }
}
