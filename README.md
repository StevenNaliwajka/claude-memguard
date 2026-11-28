# claude-memguard

claude-memguard keeps a PC that runs many Claude Code sessions at once from
running out of memory.

Each session starts builds, test runs and subagents on its own and knows
nothing about the others. Ten sessions that each start `cargo test` at the
same moment can use up memory quickly. The desktop then freezes, or
systemd-oomd ends the whole terminal and every session in it. claude-memguard
makes the sessions hold back while memory is short, and when memory runs out
anyway it stops the one job that is using the most of it.

It is a single program with no daemon framework and no network access. It
runs on Linux, macOS and Windows.

## How it works

**The watcher** (`claude-memguard run`) starts at sign-in. Every 3 seconds
(every second while memory is low) it checks how much memory is free and
writes a level to a state file:

| Level  | When (default)                                                        |
|--------|-----------------------------------------------------------------------|
| plenty | 20 % or more of memory free                                           |
| tight  | under 20 % free                                                       |
| low    | under 10 % free                                                       |
| out    | under 5 % free, or on Linux the kernel's pressure says every task is stalling |

"Free" means memory the system can hand out without swapping: `MemAvailable`
on Linux, free plus inactive plus speculative pages on macOS, and available
physical memory on Windows. The system's own signals can raise the level too:
Linux memory pressure (PSI) when under a quarter of memory is left, the macOS
memory-pressure level, and the Windows commit limit. A level is only left
once memory is 2 points above where that level starts, so it doesn't flicker.

**Claude Code's hooks** read the level. `claude-memguard install` adds one
command, `"<path to claude-memguard>" hook`, to Claude Code's `settings.json`
for three events:

- **SessionStart**: a session that starts while memory is tight or worse is
  told so, and is asked to keep builds and tests modest.
- **PreToolUse** (Bash, PowerShell, Agent, Task, Workflow): while memory is
  low, a new heavy command (a build, a test run, a container build, a
  subagent) waits for up to 2 minutes for memory to come back. Held
  commands are let go one at a time, a few seconds apart, so they don't all
  start together. If memory is still low after the wait, the command is
  denied, and Claude is told not to retry or poll, but to end its turn and
  come back in 15 minutes or more. A session denied twice in a row within 10
  minutes has its next heavy command denied at once, without the wait. Light
  commands (`cat`, `git status`, `free`, an `ssh` check) always run. While
  memory is tight, each session gets a reminder at most every 15 minutes.
- **PostToolUse** (Bash, PowerShell): if the watcher stopped a command of
  this session's, the session is told what was stopped and why.

The hook never allows anything that Claude Code's own permissions would not
allow. It answers with a deny, a note for Claude, or nothing. It always exits
0, so a failure in memguard never blocks Claude.

**The goal-loop watchdog** runs in the same PreToolUse hook. If a session's
`/goal` (or any Stop hook) has re-prompted it 5 times in 10 minutes and no
file has been edited since, its command is denied and it is told to reply
with one line saying what it needs from you, and to stop. You get one desktop
notification per session per hour. The hook reads only the last 256 KB of
the transcript, and parses it only when it contains at least 5 re-prompts.
Set `CLAUDE_MEMGUARD_GOAL_WATCH=off` to turn the watchdog off.

**When memory is out**, the watcher stops the biggest job a Claude session
is running, if that job uses at least 1 GB. A job is one of Claude's own
shells with everything under it (a `cargo test`, a runaway script), or on
Linux a `systemd-run --user` service, which is where sessions put long
builds. It never stops a Claude session itself, the desktop, desktop apps
(`app-….service`), MCP servers or claude-memguard. It reports each stop with
a desktop notification, a line in the log, and a note to the session. It
waits 15 seconds between stops.

### Heavy and light commands

A command is heavy when any part of its pipeline or list runs a build or test
tool: `cargo`, `rustc`, `make`, `ninja`, `cmake`, `gradle`, `mvn`,
`msbuild`, `xcodebuild`, `npm`, `pnpm`, `yarn`, `npx`, `bun`, `tsc`,
`webpack`, `vite`, `jest`, `vitest`, `pytest`, `tox`, `gcc`, `clang`,
`blender` and similar. Some tools count only with certain subcommands:
`go build`, `docker build`, `podman build`, `dotnet test`, `swift build`,
`pip install`, `python -m pytest`. Wrappers such as `sudo`, `nice`,
`timeout`, `flock`, `env` and `systemd-run` are looked through. A part led by
a program that only reads or runs elsewhere (`git`, `grep`, `cat`, `ls`,
`ssh`, `curl`, `journalctl`, `echo`) is light, whatever follows it. A
subagent or workflow is always heavy. Add your own heavy programs with the
`heavy` setting.

## Install

With Rust installed:

```sh
cargo install --git https://github.com/StevenNaliwajka/claude-memguard
claude-memguard install
```

Or download a binary for your system from the
[releases](https://github.com/StevenNaliwajka/claude-memguard/releases), put
it somewhere it can stay (the hooks and the service run it from that path),
and run `claude-memguard install`.

`install` does three things:

1. It writes `config.json` with the defaults, if you don't have one yet.
2. It adds the hooks to Claude Code's `settings.json`. That file is
   `$CLAUDE_CONFIG_DIR/settings.json` if `CLAUDE_CONFIG_DIR` is set, and
   `~/.claude/settings.json` otherwise. Your other hooks and settings are
   kept as they are. Running `install` again replaces only memguard's own
   entries, for example after you move the binary.
3. It starts the watcher now and at every sign-in.

`claude-memguard install --no-start` writes the files and starts nothing.

Check the result with:

```sh
claude-memguard status
```

`status` shows the level, the thresholds, where the files are, whether the
hooks and the watcher are set up, and the last few commands memguard stopped.
It exits with 1 when something still needs doing. Two more lines show up
when they have something to say:

```
  last rescue      2026-01-31 03:14:05 restarted this PC: rebooting: memory ran out (the whole system): …
  notifications    none shown since 2026-01-31 16:40:05: notify-send isn't installed (it comes with libnotify)
```

- `last rescue` (Linux): the last time the rescue unit restarted the PC,
  read from the system journal. For a day after, the first line says so too.
  Reading the system journal takes membership of a group such as
  `systemd-journal`, `adm` or `wheel` on most distributions; without it the
  line isn't shown.
- `notifications`: desktop notifications can't be shown, and why. The log
  says so once; the line goes as soon as one is shown again.

## Settings

The settings file is `<config dir>/claude-memguard/config.json`. The watcher
reads it again within a few seconds of a change (and every 30 seconds
anyway), and each hook call reads it, a command held waiting for memory
included.

| Key                | Default | Meaning                                                          |
|--------------------|---------|------------------------------------------------------------------|
| `tight`            | `20`    | Percent of memory free under which memory is tight               |
| `low`              | `10`    | Percent free under which new heavy commands wait                 |
| `out`              | `5`     | Percent free under which the watcher stops the biggest job       |
| `stop`             | `true`  | Whether the watcher stops anything at all                        |
| `wait_secs`        | `120`   | How long a heavy command waits for memory (at most 540)          |
| `stop_at_least_mb` | `1024`  | The least a job must use to be stopped                           |
| `heavy`            | `[]`    | More program names to count as heavy, such as `["my-build"]`     |

The thresholds must satisfy `out < low < tight`, each between 0.5 and 99.5.
If they don't, all three fall back to the defaults. A file that isn't valid
JSON counts as the defaults. The PreToolUse hook's timeout in
`settings.json` is `wait_secs + 30`, so run `install` again after you change
`wait_secs`.

## Files

| What            | Linux and macOS                                 | Windows                                   |
|-----------------|-------------------------------------------------|-------------------------------------------|
| Settings        | `$XDG_CONFIG_HOME/claude-memguard/config.json` (else `~/.config/…`) | `%APPDATA%\claude-memguard\config.json` |
| State           | `$XDG_STATE_HOME/claude-memguard/state.json` (else `~/.local/state/…`) | `%LOCALAPPDATA%\claude-memguard\state.json` |
| Log             | `…/claude-memguard/memguard.log`, beside the state | the same                               |
| Per-session notes | `…/claude-memguard/told/<session>.json`       | the same                                  |

The log is rotated at 512 KB: the older half is kept as `memguard.log.old`.
On Linux the watcher's lines also go to the
journal: `journalctl --user -t claude-memguard`.

## Each system

- **Linux**: the watcher is the systemd user service `claude-memguard.service`
  (`~/.config/systemd/user/`), restarted if it ends. Memory comes from
  `/proc/meminfo` and `/proc/pressure/memory`. Notifications go through
  `notify-send` (the `libnotify-bin` package on Debian and Ubuntu,
  `libnotify` on Fedora and Arch); without it they're logged, and `status`
  says they can't be shown.
- **macOS**: the watcher is the LaunchAgent `io.github.claude-memguard`
  (`~/Library/LaunchAgents/io.github.claude-memguard.plist`), kept alive by
  launchd. Memory comes from `vm_stat` and `sysctl`. Notifications go through
  `osascript`.
- **Windows**: the watcher starts from the `claude-memguard` value of the
  `HKCU\Software\Microsoft\Windows\CurrentVersion\Run` key, and `install`
  also starts it right away. claude-memguard is a console program, so
  Windows opens a console window for it at sign-in; the watcher lets go of
  a console that's its alone, and the window closes at once (one in a
  terminal you started it from stays). Memory comes from
  `GlobalMemoryStatusEx`. There are no desktop notifications; the log has
  everything.

Claude Code counts as a session whether it's the native `claude` program or
an npm install (`node …/@anthropic-ai/claude-code/cli.js`, `node.exe` on
Windows).

When the program file is replaced (an update), the watcher notices within a
few seconds, once the new file has stopped changing, and starts again on the
new one.

## The Linux rescue unit

The watcher runs as you, and it can only stop what your Claude sessions run.
If memory runs out because of something else, such as a VM or a CI job, the
PC can still freeze. The rescue unit is the last resort for that case:

```sh
claude-memguard rescue install
```

This installs `claude-memguard-rescue.service` (a system unit) and its
script at `/usr/local/libexec/claude-memguard-rescue`. It needs root once: it
uses `sudo -n` when that works without a password, and otherwise pkexec,
which shows a password prompt. The script is short bash that only reads
`/proc`. Memory counts as gone when less than 3 % is available and the PC is
stalling for it: "full" pressure of 30 or more (every task waiting), "some"
pressure of 50 or more (most tasks waiting; VMs whose vCPUs keep running keep
"full" low), or swap used up. When memory has been gone for 30 seconds, it
asks the kernel's OOM killer to end the process with the highest
`oom_score`, and asks again every 15 seconds. When memory has been gone for
90 seconds, it logs `rebooting: memory ran out …` to the journal (tag
`claude-memguard`) and restarts the PC before it freezes for good. `status`
shows the last time it did (`last rescue`).

`claude-memguard rescue uninstall` removes it. `status` says whether it is
installed. Set `CLAUDE_MEMGUARD_NO_ROOT=1` to make sure claude-memguard never
asks for root.

## Uninstall

```sh
claude-memguard uninstall
```

This takes memguard's hooks out of `settings.json` and leaves everyone
else's. It stops the watcher and removes it from sign-in, and on Linux it
removes the rescue unit too if it is installed. The settings file and the log
stay; delete the `claude-memguard` folders if you want them gone. Then
delete the binary (`cargo uninstall claude-memguard`).

## Environment variables

| Variable                          | Effect                                                         |
|-----------------------------------|----------------------------------------------------------------|
| `CLAUDE_CONFIG_DIR`               | Claude Code's folder (default `~/.claude`)                     |
| `CLAUDE_MEMGUARD_FILES_ONLY=1`    | Files only: no service started, no registry, no root, no notifications |
| `CLAUDE_MEMGUARD_NO_ROOT=1`       | Never use sudo or pkexec                                       |
| `CLAUDE_MEMGUARD_GOAL_WATCH=off`  | Turn the goal-loop watchdog off                                |
| `CLAUDE_MEMGUARD_NOTIFY=off`      | No desktop notifications (`on`: show them even in files-only mode) |

A home that isn't the account's own (a test's temporary one, for example)
also means files only: on Linux and macOS a `HOME` other than the account's
home directory, on Windows a `USERPROFILE` other than the account's profile
folder.

## Tests

```sh
cargo test --bins            # unit tests
cargo test --test workflow   # workflow tests: the real binary, end to end
```

Both run on Linux, macOS and Windows (CI runs them on all three).

The **unit tests** cover the levels and their thresholds, which commands are
heavy, the hook's JSON in and out, merging hooks into `settings.json` and
taking them out again, reading `ps` output and cgroups, made-up process
tables (the native `claude`, npm's `node …/cli.js` on Linux, macOS and
Windows) and choosing what to stop, the watcher stopping a process (a child
the test starts, in a made-up table where it's the only command), the
notifications for low, out, back and a stop, held commands going one at a
time, noticing an update, log rotation, telling a test's Windows home from
the account's own and when to let go of a console, the rescue's last
restart read from journal lines, the goal-loop detection on synthetic
transcript lines, the config defaults and parsing, and on Linux the rescue
script's decisions, run on fake `/proc` files.

The **workflow tests** run the built binary the way you and Claude Code run
it. Each test gets a temporary `HOME`, `USERPROFILE`, `XDG_*` folders,
`APPDATA`, `LOCALAPPDATA` and `CLAUDE_CONFIG_DIR`, and sets thresholds in its
config so this PC counts as plenty, tight or low, whatever memory it has.
They feed the hook JSON on stdin for each event: a heavy command held and
then denied, a held command let go once memory is back (and one held for
its turn after another went), a light command allowed, the fast deny after
two in a row, the SessionStart note, the PostToolUse note for a stopped
command, and the goal-loop watchdog. They also run install and uninstall
(files only), a temporary home that starts nothing on its own, `status`, and
the watcher itself with `stop` off: its state, its settings read again when
they change, and its restart when its program file is replaced. On Linux a
fake `notify-send` on `PATH` records the low, back and goal-watchdog
notifications, a `PATH` without one shows the log line and `status` line,
and a fake `journalctl` shows the rescue's last restart in `status`.

The tests never touch your real `~/.claude/settings.json`, systemd, launchd
or the registry, and show nothing on your desktop. The only processes they
end are ones they started themselves.

## License

MIT. See [LICENSE](LICENSE).
