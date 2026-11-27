//! What the end of a Claude session's transcript says about it, for the
//! goal-loop watchdog: a session its `/goal` (or any Stop hook) re-prompts
//! over and over with nothing done (`goal_loop`). Only the last part of a
//! transcript is read (`TAIL`), and only the lines that can matter are
//! parsed, so the hook stays a few milliseconds.

use std::path::Path;

use serde_json::Value;

/// What the hook reads of a transcript, on every command.
pub const TAIL: u64 = 256 << 10;
/// Re-prompts by a goal (or any Stop hook) that make a loop…
pub const LOOP_PROMPTS: usize = 5;
/// …within this long, with no file edited since the first of them.
pub const LOOP_SECS: u64 = 600;

/// The tools that change files: a goal session using them is getting on.
const EDITS: [&str; 4] = ["Edit", "Write", "NotebookEdit", "MultiEdit"];

/// One thing in a transcript, at `at` (Unix seconds).
#[derive(Clone, Debug, PartialEq)]
pub struct Entry {
    pub at: u64,
    pub ev: Ev,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Ev {
    /// A Stop hook (a `/goal`'s check) sent it back to work: "Stop hook feedback: …".
    Feedback,
    /// It edited or wrote a file.
    Edit,
}

/// "2026-01-31T05:42:50.835Z" as Unix seconds (UTC; an offset is taken too).
pub fn unix_of(ts: &str) -> Option<u64> {
    let b = ts.as_bytes();
    if b.len() < 19 || b[4] != b'-' || b[7] != b'-' || b[13] != b':' || b[16] != b':' {
        return None;
    }
    let num = |r: std::ops::Range<usize>| ts.get(r)?.parse::<i64>().ok();
    let (y, mo, d, h, mi, s) = (num(0..4)?, num(5..7)?, num(8..10)?, num(11..13)?, num(14..16)?, num(17..19)?);
    if !(1..=12).contains(&mo) || !(1..=31).contains(&d) {
        return None;
    }
    let days = crate::platform::days_from_civil(y, mo as u32, d as u32);
    let mut t = days * 86_400 + h * 3600 + mi * 60 + s;
    // An offset after the seconds (and any fraction): +hh:mm / -hh:mm.
    let rest = ts[19..].trim_start_matches(|c: char| c == '.' || c.is_ascii_digit());
    if let Some(sign @ ('+' | '-')) = rest.chars().next() {
        let oh: i64 = rest.get(1..3)?.parse().ok()?;
        let om: i64 = rest.get(4..6).and_then(|m| m.parse().ok()).unwrap_or(0);
        let off = oh * 3600 + om * 60;
        t += if sign == '+' { -off } else { off };
    }
    u64::try_from(t).ok()
}

/// The last `max` bytes of `path`, its first line dropped when cut.
pub fn tail_of(path: &Path, max: u64) -> Option<String> {
    use std::io::{Read, Seek, SeekFrom};
    let mut f = std::fs::File::open(path).ok()?;
    let len = f.metadata().ok()?.len();
    let from = len.saturating_sub(max);
    f.seek(SeekFrom::Start(from)).ok()?;
    let mut bytes = Vec::with_capacity((len - from) as usize);
    f.read_to_end(&mut bytes).ok()?;
    let text = String::from_utf8_lossy(&bytes).into_owned();
    Some(if from > 0 { text.split_once('\n').map_or(String::new(), |(_, r)| r.to_string()) } else { text })
}

/// A user record's text: its string content, or its first text block.
fn user_text(content: &Value) -> Option<&str> {
    match content {
        Value::String(s) => Some(s),
        Value::Array(a) => a.iter().find(|b| b.get("type").and_then(Value::as_str) == Some("text")).and_then(|b| b.get("text")?.as_str()),
        _ => None,
    }
}

/// The entries of a transcript's text that the watchdog needs, oldest
/// first. Lines that can't matter aren't parsed; a subagent's
/// (`isSidechain`) don't count.
pub fn entries(text: &str) -> Vec<Entry> {
    let mut out = Vec::new();
    for line in text.lines() {
        let user = line.contains(r#""type":"user""#);
        let assistant = !user && line.contains(r#""type":"assistant""#);
        if !(user || assistant) {
            continue;
        }
        let Ok(v) = serde_json::from_str::<Value>(line) else { continue };
        if v.get("isSidechain").and_then(Value::as_bool) == Some(true) {
            continue;
        }
        let Some(at) = v.get("timestamp").and_then(Value::as_str).and_then(unix_of) else { continue };
        match v.get("type").and_then(Value::as_str).unwrap_or("") {
            "user" => {
                let Some(content) = v.pointer("/message/content") else { continue };
                if content.as_array().is_some_and(|a| a.iter().any(|b| b.get("type").and_then(Value::as_str) == Some("tool_result"))) {
                    continue;
                }
                if user_text(content).is_some_and(|t| t.trim_start().starts_with("Stop hook feedback")) {
                    out.push(Entry { at, ev: Ev::Feedback });
                }
            }
            "assistant" => {
                for b in v.pointer("/message/content").and_then(Value::as_array).into_iter().flatten() {
                    if b.get("type").and_then(Value::as_str) == Some("tool_use") && b.get("name").and_then(Value::as_str).is_some_and(|n| EDITS.contains(&n)) {
                        out.push(Entry { at, ev: Ev::Edit });
                    }
                }
            }
            _ => {}
        }
    }
    out
}

/// A goal loop: `prompts` re-prompts in the last `LOOP_SECS`, the first at
/// `since`, and no file edited since then.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Loop {
    pub prompts: usize,
    pub since: u64,
}

/// Whether the session whose transcript entries are `es` is looping on a
/// goal it can't get on with, as of `now`: `LOOP_PROMPTS` or more Stop-hook
/// re-prompts ("Stop hook feedback", one a goal check that found it unmet;
/// its `stop_hook_summary` comes with each, and with every normal stop too,
/// so those aren't counted) in the last `LOOP_SECS`, with no Edit, Write
/// or NotebookEdit since the first of them.
pub fn goal_loop(es: &[Entry], now: u64) -> Option<Loop> {
    let from = now.saturating_sub(LOOP_SECS);
    let prompts: Vec<u64> = es.iter().filter(|e| e.ev == Ev::Feedback && e.at >= from && e.at <= now + 60).map(|e| e.at).collect();
    let since = *prompts.first()?;
    if prompts.len() < LOOP_PROMPTS || es.iter().any(|e| e.ev == Ev::Edit && e.at >= since) {
        return None;
    }
    Some(Loop { prompts: prompts.len(), since })
}

/// What the watchdog tells the looping session, in place of its command.
pub fn loop_reason(l: &Loop) -> String {
    format!(
        "memguard's goal watchdog: your /goal has re-prompted you {} times in the last {} minutes and no file has been edited since, so you are looping on a goal that is blocked. This command wasn't run. Do not run more checks: reply with ONE line saying what you need from the user, and make no tool calls. The goal pauses itself after a few such replies.",
        l.prompts,
        (LOOP_SECS / 60)
    )
}

#[cfg(test)]
pub mod tests {
    use super::*;

    /// Unix seconds as a transcript's timestamp.
    pub fn ts(t: u64) -> String {
        let (y, m, d) = crate::platform::civil_from_days((t / 86_400) as i64);
        let s = t % 86_400;
        format!("{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}.123Z", s / 3600, s / 60 % 60, s % 60)
    }

    // Synthetic transcript lines, shaped like Claude Code's.
    pub fn feedback(t: u64) -> String {
        format!(
            r#"{{"type":"user","isSidechain":false,"isMeta":true,"message":{{"role":"user","content":"Stop hook feedback:\n[tests pass]: not met"}},"timestamp":"{}"}}"#,
            ts(t)
        )
    }
    pub fn summary(t: u64) -> String {
        format!(r#"{{"type":"system","subtype":"stop_hook_summary","preventedContinuation":false,"timestamp":"{}"}}"#, ts(t))
    }
    pub fn said(t: u64, text: &str) -> String {
        format!(
            r#"{{"type":"assistant","isSidechain":false,"message":{{"role":"assistant","stop_reason":"end_turn","content":[{{"type":"text","text":"{text}"}}]}},"timestamp":"{}"}}"#,
            ts(t)
        )
    }
    pub fn tool(t: u64, name: &str, command: &str) -> String {
        format!(
            r#"{{"type":"assistant","isSidechain":false,"message":{{"role":"assistant","stop_reason":"tool_use","content":[{{"type":"tool_use","id":"x","name":"{name}","input":{{"command":"{command}","file_path":"/tmp/a"}}}}]}},"timestamp":"{}"}}"#,
            ts(t)
        )
    }
    pub fn result(t: u64) -> String {
        format!(
            r#"{{"type":"user","isSidechain":false,"message":{{"role":"user","content":[{{"type":"tool_result","tool_use_id":"x","content":"Stop hook feedback in a file"}}]}},"timestamp":"{}"}}"#,
            ts(t)
        )
    }

    const NOW: u64 = 1_790_000_000;

    fn es(lines: &[String]) -> Vec<Entry> {
        entries(&lines.join("\n"))
    }

    /// A session re-prompted every `every` seconds, one check each time,
    /// nothing edited.
    fn looping(n: usize, every: u64) -> Vec<String> {
        let mut lines = vec![tool(NOW - 7000, "Edit", "")];
        for i in 0..n as u64 {
            let t = NOW - (n as u64 - i) * every;
            lines.push(feedback(t));
            lines.push(summary(t));
            lines.push(tool(t + 1, "Bash", "curl -s https://example.com/api/items"));
            lines.push(result(t + 2));
            lines.push(said(t + 3, "Waiting on you: a sign-in."));
        }
        lines
    }

    #[test]
    fn timestamps_read_as_unix_seconds() {
        assert_eq!(unix_of("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(unix_of("2026-01-31T05:42:50.835Z"), Some(1_769_838_170));
        assert_eq!(unix_of("2026-01-31T00:42:50-05:00"), Some(1_769_838_170));
        assert_eq!(unix_of("2026-01-31T06:42:50+01:00"), Some(1_769_838_170));
        assert_eq!(unix_of(&ts(NOW)), Some(NOW));
        assert_eq!(unix_of("yesterday"), None);
        assert_eq!(unix_of("2026-13-01T00:00:00Z"), None);
    }

    #[test]
    fn five_re_prompts_in_ten_minutes_with_nothing_edited_is_a_loop() {
        let l = goal_loop(&es(&looping(6, 11)), NOW).expect("a loop");
        assert_eq!(l.prompts, 6, "summaries come with each re-prompt and aren't counted again; tool results aren't prompts");
        assert_eq!(l.since, NOW - 66);
        assert!(goal_loop(&es(&looping(4, 11)), NOW).is_none(), "four isn't a loop yet");
        assert!(goal_loop(&es(&looping(6, 150)), NOW).is_none(), "spread over 15 minutes: fewer than five in the last ten");
        assert!(goal_loop(&[], NOW).is_none());
        assert!(loop_reason(&l).contains("ONE line") && loop_reason(&l).contains("6 times in the last 10 minutes"));
    }

    #[test]
    fn an_edit_since_the_first_re_prompt_is_getting_on() {
        for edit in ["Write", "Edit", "NotebookEdit", "MultiEdit"] {
            let mut lines = looping(6, 11);
            lines.push(tool(NOW - 5, edit, ""));
            assert!(goal_loop(&es(&lines), NOW).is_none(), "{edit}");
        }
    }

    #[test]
    fn a_subagents_lines_and_noise_dont_count() {
        let mut lines = looping(4, 11);
        lines.push(feedback(NOW - 2).replace(r#""isSidechain":false"#, r#""isSidechain":true"#));
        lines.push("not json at all, \"type\":\"user\"".into());
        lines.push(String::new());
        assert!(goal_loop(&es(&lines), NOW).is_none(), "a subagent's re-prompt isn't the session's");
        let mut lines = looping(4, 11);
        lines.push(feedback(NOW - 2));
        assert!(goal_loop(&es(&lines), NOW).is_some(), "the fifth");
    }

    #[test]
    fn a_cut_tail_starts_at_a_whole_line() {
        let dir = std::env::temp_dir().join(format!("claude-memguard-tail-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("t.jsonl");
        let lines = looping(30, 11).join("\n");
        std::fs::write(&p, &lines).unwrap();
        let t = tail_of(&p, 4096).unwrap();
        assert!(t.len() <= 4096 && t.starts_with('{'), "{}", &t[..40.min(t.len())]);
        assert_eq!(tail_of(&p, 1 << 20).unwrap(), lines);
        assert!(tail_of(&dir.join("none.jsonl"), 10).is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_watchdog_reads_a_big_tail_in_a_few_milliseconds() {
        let mut lines = looping(200, 2);
        // Big tool results, as a real session has.
        let pad = "x".repeat(4000);
        for i in 0..60 {
            lines.push(format!(
                r#"{{"type":"user","message":{{"role":"user","content":[{{"type":"tool_result","content":"{pad}"}}]}},"timestamp":"{}"}}"#,
                ts(NOW - 60 + i)
            ));
        }
        let text = lines.join("\n");
        let start = std::time::Instant::now();
        let e = entries(&text[text.len().saturating_sub(TAIL as usize)..]);
        let l = goal_loop(&e, NOW);
        let took = start.elapsed();
        assert!(l.is_some());
        // Generous for a debug build on a loaded PC; a release build takes ~2 ms.
        assert!(took < std::time::Duration::from_millis(250), "took {took:?}");
    }
}
