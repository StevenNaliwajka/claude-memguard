//! Which commands are heavy: the ones that wait while memory is low. A
//! build, a test run, a container build, a subagent; not a look at a file
//! or a status check.

use serde_json::Value;

/// Programs that build, test or otherwise take a lot of memory: their runs
/// wait while memory is low. Some only with what follows (`go build`,
/// `podman build`, `python -m pytest`: `HEAVY_WITH`).
const HEAVY: [&str; 43] = [
    "cargo",
    "rustc",
    "cargo-nextest",
    "make",
    "gmake",
    "ninja",
    "cmake",
    "meson",
    "bazel",
    "bazelisk",
    "scons",
    "gradle",
    "gradlew",
    "mvn",
    "mvnw",
    "msbuild",
    "xcodebuild",
    "npm",
    "pnpm",
    "yarn",
    "npx",
    "bun",
    "deno",
    "tsc",
    "webpack",
    "vite",
    "jest",
    "vitest",
    "playwright",
    "pytest",
    "py.test",
    "tox",
    "nox",
    "gcc",
    "g++",
    "clang",
    "clang++",
    "cc",
    "c++",
    "wasm-pack",
    "trunk",
    "maturin",
    "blender",
];

/// Programs heavy only when followed by one of these (flags between skipped).
const HEAVY_WITH: [(&str, &[&str]); 9] = [
    ("go", &["build", "test", "run", "install", "vet", "generate"]),
    ("podman", &["build", "buildx", "compose", "bud"]),
    ("docker", &["build", "buildx", "compose"]),
    ("buildah", &["bud", "build"]),
    ("nerdctl", &["build", "compose"]),
    ("dotnet", &["build", "test", "publish", "run", "pack"]),
    ("swift", &["build", "test", "run"]),
    ("pip", &["install"]),
    ("pip3", &["install"]),
];

/// Programs that only look (or run elsewhere: ssh): a command led by one
/// is light whatever words follow (`git commit -m "make it so"`,
/// `grep -n cargo`, `ssh build-box cargo test`).
const LIGHT_LEAD: [&str; 46] = [
    "echo",
    "printf",
    "grep",
    "rg",
    "egrep",
    "fgrep",
    "git",
    "cat",
    "bat",
    "less",
    "more",
    "head",
    "tail",
    "ls",
    "sed",
    "awk",
    "jq",
    "find",
    "fd",
    "wc",
    "man",
    "which",
    "type",
    "file",
    "stat",
    "readlink",
    "realpath",
    "ssh",
    "scp",
    "curl",
    "wget",
    "journalctl",
    "systemctl",
    "ps",
    "pgrep",
    "pkill",
    "kill",
    "free",
    "df",
    "du",
    "uptime",
    "date",
    "test",
    "[",
    "true",
    "glab",
];

/// Wrappers a command can run under: what they run is looked at.
const WRAPPERS: [&str; 14] =
    ["sudo", "nice", "ionice", "flock", "timeout", "time", "nohup", "env", "exec", "command", "stdbuf", "taskset", "chrt", "systemd-run"];

/// A word as a program name: its quotes and folder off (`"/usr/bin/cargo` is `cargo`).
fn program_word(w: &str) -> &str {
    let w = w.trim_matches(|c: char| c == '"' || c == '\'' || c == '\\');
    w.rsplit(['/', '\\']).next().unwrap_or(w).trim_end_matches(".exe")
}

/// Whether shell `command` runs something heavy (`HEAVY`, `HEAVY_WITH`,
/// `extra`) here: any of its pipeline's or list's parts, not one led by a
/// program that only looks (`LIGHT_LEAD`).
pub fn heavy_command(command: &str, extra: &[String]) -> bool {
    let parts = command.replace("&&", "\n").replace("||", "\n").replace(['|', ';', '&', '(', ')', '`', '{', '}'], "\n").replace("$\n", "\n");
    parts.lines().any(|part| {
        let words: Vec<&str> = part.split_whitespace().map(program_word).filter(|w| !w.is_empty()).collect();
        // Its lead: past environment settings (A=b), wrappers, their flags
        // and numbers (`timeout 60`, `nice -n 10`) and flock's lock file.
        let mut i = 0;
        while let Some(w) = words.get(i) {
            i += 1;
            if w.starts_with('-') || (w.contains('=') && !w.starts_with('=')) || w.starts_with(|c: char| c.is_ascii_digit()) {
                continue;
            }
            if *w == "flock" {
                while words.get(i).is_some_and(|n| n.starts_with('-')) {
                    i += 1;
                }
                i += 1;
                continue;
            }
            if !WRAPPERS.contains(w) {
                i -= 1;
                break;
            }
        }
        let lead = words.get(i).copied();
        if lead.is_some_and(|l| LIGHT_LEAD.contains(&l)) {
            return false;
        }
        words.iter().enumerate().any(|(i, w)| {
            if HEAVY.contains(w) || extra.iter().any(|e| e == w) {
                return true;
            }
            if let Some((_, subs)) = HEAVY_WITH.iter().find(|(p, _)| p == w) {
                return words[i + 1..].iter().find(|n| !n.starts_with('-')).is_some_and(|n| subs.contains(n));
            }
            // python -m pytest / pip / unittest / tox.
            if w.starts_with("python") && words.get(i + 1) == Some(&"-m") {
                return words.get(i + 2).is_some_and(|m| ["pytest", "pip", "unittest", "tox", "nox", "build"].contains(m));
            }
            false
        })
    })
}

/// Whether a `tool` call with input `input` is heavy: a command that
/// builds or tests (`heavy_command`), or a subagent or workflow (more work
/// of a session's size). A command it can't read counts as heavy.
pub fn heavy_call(tool: &str, input: Option<&Value>, extra: &[String]) -> bool {
    match tool {
        "Bash" | "PowerShell" => input.and_then(|i| i.get("command")).and_then(Value::as_str).is_none_or(|c| heavy_command(c, extra)),
        "Agent" | "Task" | "Workflow" => true,
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn builds_and_tests_are_heavy() {
        for c in [
            "cargo test -j 4",
            "flock /tmp/claude-1000/build.lock nice -n 10 cargo build --release",
            "cd ~/src/app && CARGO_TARGET_DIR=t cargo clippy",
            "make -j4",
            "npm run build",
            "pnpm install",
            "python3 -m pytest -x tests/",
            "pytest -q",
            "podman build -t x .",
            "docker buildx build .",
            "go test ./...",
            "timeout 600 ninja -C build",
            "bash -c \"cargo build\"",
            "ls && /usr/bin/cmake --build .",
            "find . -name '*.rs' | xargs rustc",
            "/home/user/.cargo/bin/cargo nextest run",
            "sudo -E env RUST_LOG=1 cargo run",
            "(cd sub; make)",
            "echo start; cargo build",
            "dotnet test App.sln",
            "pip install -r requirements.txt",
            "C:\\tools\\cargo.exe build",
        ] {
            assert!(heavy_command(c, &[]), "{c}");
        }
    }

    #[test]
    fn looks_and_checks_are_light() {
        for c in [
            "free -g | head -2",
            "cat /proc/meminfo",
            "git status --short",
            "git commit -m \"make cargo happy\"",
            "ls -la target",
            "ssh build-box 'cargo test'",
            "timeout 30 ssh server1 uptime",
            "grep -n cargo Cargo.toml",
            "echo cargo build",
            "podman ps -a",
            "docker images",
            "go version",
            "journalctl --user -t claude-memguard | tail -n 40",
            "sed -n 1,80p src/main.rs",
            "pip list",
            "python3 script.py",
            "",
        ] {
            assert!(!heavy_command(c, &[]), "{c}");
        }
    }

    #[test]
    fn the_config_adds_programs_and_tools_are_classed() {
        assert!(heavy_command("blender -b x.blend -a", &[]));
        assert!(!heavy_command("big-build all", &[]));
        assert!(heavy_command("big-build all", &["big-build".into()]), "config.json's own heavy list");
        assert!(heavy_call("Agent", None, &[]), "a subagent is a session's worth of work");
        assert!(heavy_call("Task", None, &[]) && heavy_call("Workflow", None, &[]));
        assert!(heavy_call("Bash", None, &[]), "no command to read: heavy");
        assert!(heavy_call("Bash", Some(&json!({"command": 7})), &[]), "a command that isn't text: heavy");
        assert!(!heavy_call("Bash", Some(&json!({"command": "free -g"})), &[]));
        assert!(heavy_call("PowerShell", Some(&json!({"command": "dotnet build App.sln"})), &[]));
        assert!(!heavy_call("Read", None, &[]));
        assert!(!heavy_call("Edit", Some(&json!({"command": "cargo build"})), &[]));
    }
}
