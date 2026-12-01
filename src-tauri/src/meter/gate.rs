//! Heavy-command gate (Settings › Agents › "Wait before heavy commands", default on; Claude panes).
//!
//! The memory guard (ADR-024 / ADR-025) found the cause of the freezes: test runs, builds and type checks
//! that several agents start at the same moment, each taking gigabytes. This gate makes them take turns
//! before they start, so the machine never gets there.
//!
//! - **Hook.** One synchronous `PreToolUse` hook for the `Bash` tool in the `--settings` file Gridkeeper
//!   already gives Claude panes (`launch.rs`): `gridkeeper.exe --gk-gate`. Added even when the cost meter
//!   is off (then the file has only this hook). Claude Code merges hooks from every settings source, so
//!   the user's own hooks run as before.
//! - **Helper** ([`run`]). Reads the hook's stdin JSON and keeps only `tool_input.command`, which it checks
//!   against [`is_heavy`] and never stores. Light commands pass at once. A heavy one waits while free
//!   commit is under [`floor`] (3 GiB, or 1/16 of the limit on large machines) or another heavy command
//!   started less than [`SPACING`] ago, checking every 2 s. It then records its start and lets the
//!   command run.
//! - **Never blocks for good.** There is nothing to release, so a crashed agent or an interrupted command
//!   cannot leave a slot taken. After [`MAX_WAIT`] the command runs anyway. Any error (unreadable input,
//!   no reading, an unwritable folder) lets it run. The helper prints nothing and always exits 0: exit
//!   2 would block the tool call.

use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::{json, Value};

use super::shell::{self, StatusShell};

pub const FLAG: &str = "--gk-gate";
/// Another heavy command started less than this long ago: wait.
pub const SPACING: Duration = Duration::from_secs(20);
/// Longest wait before the command runs anyway.
pub const MAX_WAIT: Duration = Duration::from_secs(600);
const POLL: Duration = Duration::from_secs(2);
/// Hook timeout (seconds): longer than [`MAX_WAIT`], so the helper decides, not Claude Code.
pub const HOOK_TIMEOUT_S: u64 = 660;
const MAX_INPUT: u64 = 1024 * 1024;
const GIB: u64 = 1 << 30;
const LAST_FILE: &str = "gate.last";
const LOCK_FILE: &str = "gate.lock";
/// The tool use that last went (a duplicate helper for it goes at once).
const IDS_FILE: &str = "gate.tooluse";

/// Commands that build, test, type-check or bundle: the ones that take gigabytes (pure).
pub fn is_heavy(command: &str) -> bool {
    let c = format!(" {} ", command.to_ascii_lowercase().replace(['\n', '\t', ';', '&', '|', '(', ')'], " "));
    let words: Vec<&str> = c.split_whitespace().collect();
    let has = |w: &str| words.contains(&w);
    let pair = |a: &str, bs: &[&str]| words.windows(2).any(|p| p[0] == a && bs.contains(&p[1]));
    let triple = |a: &str, b: &str, cs: &[&str]| words.windows(3).any(|p| p[0] == a && p[1] == b && cs.contains(&p[2]));
    const SCRIPT_WORDS: &[&str] = &["test", "tests", "build", "typecheck", "type-check", "lint", "e2e", "check", "ci", "coverage"];
    for pm in ["npm", "pnpm", "yarn", "bun"] {
        if pair(pm, SCRIPT_WORDS) || triple(pm, "run", SCRIPT_WORDS) {
            return true;
        }
    }
    const TOOLS: &[&str] = &[
        "vitest", "jest", "mocha", "playwright", "cypress", "tsc", "vue-tsc", "eslint", "webpack", "turbo", "nx",
        "pytest", "tox", "mypy", "gradle", "gradlew", "./gradlew", "mvn", "./mvnw", "bazel", "msbuild", "xcodebuild",
    ];
    if TOOLS.iter().any(|t| has(t)) || words.iter().any(|w| w.ends_with("/tsc") || w.ends_with("/vitest") || w.ends_with("/jest")) {
        return true;
    }
    pair("cargo", &["build", "test", "check", "clippy", "nextest", "run", "bench"])
        || pair("go", &["build", "test", "vet"])
        || pair("dotnet", &["build", "test", "publish"])
        || pair("docker", &["build"])
        || triple("docker", "compose", &["build", "up"])
        || pair("next", &["build"])
        || pair("vite", &["build"])
        || pair("astro", &["build"])
        || pair("nuxt", &["build"])
        || pair("flutter", &["build", "test"])
        || pair("swift", &["build", "test"])
        || triple("python", "-m", &["pytest", "mypy", "unittest"])
        || triple("python3", "-m", &["pytest", "mypy", "unittest"])
        || triple("uv", "run", &["pytest", "mypy"])
        || has("make")
}

/// Free commit below which a heavy command waits: 3 GiB, or 1/16 of the limit when that is more (pure).
pub fn floor(limit: u64) -> u64 {
    (3 * GIB).max(limit / 16)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Gate {
    Go,
    Wait,
}

/// Pure decision. `reading` = (free, limit) of commit, `None` when it can't be read (then memory is not a
/// reason to wait). `last_ms` = when the last heavy command started.
pub fn decide(reading: Option<(u64, u64)>, last_ms: Option<u64>, now_ms: u64) -> Gate {
    if let Some((free, limit)) = reading {
        if free < floor(limit) {
            return Gate::Wait;
        }
    }
    match last_ms {
        Some(t) if now_ms >= t && now_ms - t < SPACING.as_millis() as u64 => Gate::Wait,
        _ => Gate::Go,
    }
}

/// `tool_input.command` of a Bash `PreToolUse` input; `None` for anything else.
pub fn command_of(input: &[u8]) -> Option<String> {
    let v: Value = serde_json::from_slice(input).ok()?;
    if v.get("tool_name").and_then(Value::as_str) != Some("Bash") {
        return None;
    }
    v.get("tool_input")?.get("command")?.as_str().map(str::to_string)
}

fn now_ms() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

fn read_last(dir: &Path) -> Option<u64> {
    std::fs::read_to_string(dir.join(LAST_FILE)).ok()?.trim().parse().ok()
}

/// `tool_use_id` of the hook input, when present.
fn tool_use_of(input: &[u8]) -> Option<String> {
    let v: Value = serde_json::from_slice(input).ok()?;
    v.get("tool_use_id")?.as_str().filter(|s| !s.is_empty() && s.len() <= 200).map(str::to_string)
}

/// Test-and-set under a short lock: true when this command may start now (and it is recorded). A second
/// helper for the same tool use (two `if` filters matched one command) goes at once.
fn try_claim(dir: &Path, reading: Option<(u64, u64)>, tool_use: Option<&str>) -> bool {
    if tool_use.is_some_and(|id| std::fs::read_to_string(dir.join(IDS_FILE)).is_ok_and(|s| s.trim() == id)) {
        return true;
    }
    let lock = dir.join(LOCK_FILE);
    // A lock older than 10 s belongs to a helper that died between create and remove.
    if let Ok(meta) = std::fs::metadata(&lock) {
        if meta.modified().ok().and_then(|m| m.elapsed().ok()).is_some_and(|age| age > Duration::from_secs(10)) {
            let _ = std::fs::remove_file(&lock);
        }
    }
    // Another helper is deciding right now (often the twin of this tool use: Claude Code starts one per
    // matching `if` filter, at the same moment). A decision takes milliseconds: wait briefly, not a poll.
    let mut tries = 0;
    while std::fs::OpenOptions::new().write(true).create_new(true).open(&lock).is_err() {
        tries += 1;
        if tries > 50 {
            return false;
        }
        std::thread::sleep(Duration::from_millis(10));
        if tool_use.is_some_and(|id| std::fs::read_to_string(dir.join(IDS_FILE)).is_ok_and(|s| s.trim() == id)) {
            return true;
        }
    }
    let now = now_ms();
    let go = decide(reading, read_last(dir), now) == Gate::Go;
    if go {
        let _ = std::fs::write(dir.join(LAST_FILE), now.to_string());
        if let Some(id) = tool_use {
            let _ = std::fs::write(dir.join(IDS_FILE), id);
        }
    }
    let _ = std::fs::remove_file(&lock);
    go
}

/// The helper: wait (bounded) when the command is heavy, then return 0. `reading` is called once per poll.
pub fn run(input: &mut dyn Read, dir: Option<&Path>, reading: &dyn Fn() -> Option<(u64, u64)>, sleep: &dyn Fn(Duration)) -> i32 {
    let mut bytes = Vec::new();
    let _ = Read::take(&mut *input, MAX_INPUT).read_to_end(&mut bytes);
    let _ = io::copy(&mut Read::take(&mut *input, u64::MAX), &mut io::sink());
    let Some(command) = command_of(&bytes) else { return 0 };
    if !is_heavy(&command) {
        return 0;
    }
    drop(command); // checked, never kept
    let tool_use = tool_use_of(&bytes);
    let Some(dir) = dir else { return 0 };
    if std::fs::create_dir_all(dir).is_err() {
        return 0;
    }
    let mut waited = Duration::ZERO;
    while waited < MAX_WAIT {
        if try_claim(dir, reading(), tool_use.as_deref()) {
            return 0;
        }
        sleep(POLL);
        waited += POLL;
    }
    let _ = std::fs::write(dir.join(LAST_FILE), now_ms().to_string());
    0
}

pub fn is_invocation(arg1: Option<&std::ffi::OsStr>) -> bool {
    arg1.is_some_and(|a| a == FLAG)
}

/// `main()` entry: runs the gate when argv[1] is [`FLAG`].
pub fn main_from_env() -> Option<i32> {
    let mut args = std::env::args_os();
    let _exe = args.next();
    if !is_invocation(args.next().as_deref()) {
        return None;
    }
    let dir: Option<PathBuf> = super::helper::allowed_base().map(|b| b.join("meter"));
    let stdin = io::stdin();
    Some(run(&mut stdin.lock(), dir.as_deref(), &|| crate::memguard::commit_reading(), &|d| std::thread::sleep(d)))
}

/// Claude Code's `if` filters for the hook (permission-rule syntax, checked by Claude Code on each
/// subcommand before anything starts), so ordinary commands like `ls` or `git status` never start the
/// helper. They are wider than [`is_heavy`], which still decides inside the helper; a Claude Code that
/// predates `if` ignores it and runs the helper for every command, as before.
pub fn heavy_patterns() -> Vec<String> {
    let mut p = Vec::new();
    for pm in ["npm", "pnpm", "yarn", "bun"] {
        for w in ["test", "build", "check", "lint", "e2e", "ci", "coverage"] {
            p.push(format!("Bash({pm} *{w}*)"));
        }
    }
    for t in [
        "vitest", "jest", "mocha", "playwright", "cypress", "tsc", "eslint", "webpack", "turbo", "nx", "pytest", "tox", "mypy",
        "unittest", "gradle", "mvn", "bazel", "msbuild", "xcodebuild",
    ] {
        p.push(format!("Bash(*{t}*)"));
    }
    for (tool, words) in [
        ("cargo", &["build", "test", "check", "clippy", "nextest", "run", "bench"][..]),
        ("go", &["build", "test", "vet"][..]),
        ("dotnet", &["build", "test", "publish"][..]),
        ("docker", &["build", "compose"][..]),
        ("flutter", &["build", "test"][..]),
        ("swift", &["build", "test"][..]),
    ] {
        for w in words {
            p.push(format!("Bash({tool} {w}*)"));
        }
    }
    for t in ["next", "vite", "astro", "nuxt"] {
        p.push(format!("Bash(*{t} build*)"));
    }
    p.push("Bash(make*)".into());
    p
}

/// The `hooks` value with the gate: a synchronous `PreToolUse` hook for `Bash`, one handler per
/// [`heavy_patterns`] filter (Claude Code runs identical commands once; the helper also ignores a second
/// call for the same tool use).
pub fn hooks_json(exe: &Path, sh: &StatusShell) -> Result<Value, String> {
    let command = shell::command_line(sh, &shell::command_path(exe), &[FLAG.to_string()])?;
    let handlers: Vec<Value> = heavy_patterns()
        .into_iter()
        .map(|rule| json!({ "type": "command", "if": rule, "command": command, "timeout": HOOK_TIMEOUT_S }))
        .collect();
    Ok(json!({ "PreToolUse": [ { "matcher": "Bash", "hooks": handlers } ] }))
}

/// Two `hooks` values together: per event, the groups of both.
pub fn merge_hooks(a: Option<Value>, b: Option<Value>) -> Option<Value> {
    match (a, b) {
        (None, x) | (x, None) => x,
        (Some(Value::Object(mut a)), Some(Value::Object(b))) => {
            for (event, groups) in b {
                match (a.get_mut(&event), groups) {
                    (Some(Value::Array(existing)), Value::Array(more)) => existing.extend(more),
                    (_, groups) => {
                        a.insert(event, groups);
                    }
                }
            }
            Some(Value::Object(a))
        }
        (Some(a), Some(_)) => Some(a),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    #[test]
    fn heavy_commands() {
        for c in [
            "npm test",
            "npm run build",
            "pnpm typecheck",
            "cd web && yarn build",
            "npx vitest run src",
            "npx tsc --noEmit -p .",
            "cargo test -p core",
            "python -m pytest -q",
            "pytest tests/",
            "go test ./...",
            "docker compose up -d",
            "next build",
            "./gradlew assembleDebug",
            "node_modules/.bin/tsc -b",
        ] {
            assert!(is_heavy(c), "{c}");
        }
        for c in ["ls -la", "git status", "npm install", "cat package.json", "echo test", "npm run dev", "rg build src", "cargo fmt"] {
            assert!(!is_heavy(c), "{c}");
        }
    }

    #[test]
    fn decision() {
        let limit = 40 * GIB;
        assert_eq!(floor(limit), 3 * GIB);
        assert_eq!(floor(128 * GIB), 8 * GIB);
        assert_eq!(decide(Some((10 * GIB, limit)), None, 1_000_000), Gate::Go);
        assert_eq!(decide(Some((2 * GIB, limit)), None, 1_000_000), Gate::Wait);
        assert_eq!(decide(Some((10 * GIB, limit)), Some(1_000_000 - 5_000), 1_000_000), Gate::Wait);
        assert_eq!(decide(Some((10 * GIB, limit)), Some(1_000_000 - 25_000), 1_000_000), Gate::Go);
        assert_eq!(decide(None, None, 1_000_000), Gate::Go, "no reading: memory is no reason to wait");
        assert_eq!(decide(None, Some(2_000_000), 1_000_000), Gate::Go, "a clock that went back never blocks");
    }

    #[test]
    fn input_parsing() {
        let i = br#"{"hook_event_name":"PreToolUse","tool_name":"Bash","tool_input":{"command":"npm test"}}"#;
        assert_eq!(command_of(i).as_deref(), Some("npm test"));
        assert_eq!(command_of(br#"{"tool_name":"Edit","tool_input":{"command":"npm test"}}"#), None);
        assert_eq!(command_of(b"not json"), None);
    }

    #[test]
    fn run_waits_then_spaces_heavy_commands_and_never_blocks_for_good() {
        let dir = std::env::temp_dir().join(format!("gk-gate-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let heavy = br#"{"tool_name":"Bash","tool_input":{"command":"npm test"}}"#;
        let slept = Cell::new(0u32);
        let sleep = |_d: Duration| slept.set(slept.get() + 1);
        let plenty = || Some((20 * GIB, 40 * GIB));
        // Light command: no wait, nothing written.
        assert_eq!(run(&mut &br#"{"tool_name":"Bash","tool_input":{"command":"ls"}}"#[..], Some(&dir), &plenty, &sleep), 0);
        assert!(!dir.join(LAST_FILE).exists());
        // First heavy command goes at once and records its start.
        assert_eq!(run(&mut &heavy[..], Some(&dir), &plenty, &sleep), 0);
        assert_eq!(slept.get(), 0);
        assert!(read_last(&dir).is_some());
        // Memory short the whole time: waits the full bound, then runs anyway.
        let short = || Some((GIB, 40 * GIB));
        assert_eq!(run(&mut &heavy[..], Some(&dir), &short, &sleep), 0);
        assert_eq!(slept.get(), (MAX_WAIT.as_secs() / POLL.as_secs()) as u32);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_second_helper_for_the_same_tool_use_goes_at_once() {
        let dir = std::env::temp_dir().join(format!("gk-gate-dup-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let slept = Cell::new(0u32);
        let sleep = |_d: Duration| slept.set(slept.get() + 1);
        let plenty = || Some((20 * GIB, 40 * GIB));
        let call = br#"{"tool_name":"Bash","tool_use_id":"toolu_1","tool_input":{"command":"npm test && tsc"}}"#;
        assert_eq!(run(&mut &call[..], Some(&dir), &plenty, &sleep), 0);
        // Same tool use (two `if` filters matched): no spacing wait.
        assert_eq!(run(&mut &call[..], Some(&dir), &plenty, &sleep), 0);
        assert_eq!(slept.get(), 0);
        // Another heavy command right after: spaced.
        let other = br#"{"tool_name":"Bash","tool_use_id":"toolu_2","tool_input":{"command":"npm test"}}"#;
        let _ = run(&mut &other[..], Some(&dir), &plenty, &sleep);
        assert!(slept.get() > 0);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn hook_runs_only_for_heavy_command_families() {
        let sh = StatusShell::Sh;
        let v = hooks_json(Path::new("/opt/gk/gridkeeper"), &sh).unwrap();
        let handlers = v["PreToolUse"][0]["hooks"].as_array().unwrap();
        assert_eq!(handlers.len(), heavy_patterns().len());
        let first = handlers[0]["command"].as_str().unwrap();
        for h in handlers {
            assert_eq!(h["command"].as_str().unwrap(), first, "identical commands: Claude Code runs one");
            let rule = h["if"].as_str().unwrap();
            assert!(rule.starts_with("Bash(") && rule.ends_with(')'), "{rule}");
        }
        assert!(heavy_patterns().contains(&"Bash(npm *test*)".to_string()));
    }

    #[test]
    fn hooks_merge_per_event() {
        let a = json!({ "PreToolUse": [ { "matcher": "*", "hooks": [] } ], "Stop": [ { "hooks": [] } ] });
        let b = json!({ "PreToolUse": [ { "matcher": "Bash", "hooks": [] } ] });
        let m = merge_hooks(Some(a), Some(b)).unwrap();
        assert_eq!(m["PreToolUse"].as_array().unwrap().len(), 2);
        assert_eq!(m["Stop"].as_array().unwrap().len(), 1);
        assert_eq!(merge_hooks(None, Some(json!({}))), Some(json!({})));
    }
}
