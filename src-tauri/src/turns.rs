//! Turn ledger: what an agent changed in one turn, with a review and an undo that works for every agent
//! (Claude Code, Codex, any CLI), not only the ones with their own rewind.
//!
//! - **Snapshot** (`turn_snapshot`): when a prompt is submitted and when the turn ends, the folder's state
//!   is written as a git *tree object* through a temporary index: no commit, no ref, no change to the
//!   working tree, the real index or HEAD. Tracked files as they are on disk, plus untracked (not
//!   ignored) files up to 1 MiB each, 500 files and 20 MiB in all. Bigger or more untracked files are
//!   left out of both snapshots, so undo never touches them. One snapshot at a time in the whole app.
//! - **Review** (`turn_review`): the files the turn changed, dependencies it added (package.json,
//!   requirements*.txt, Cargo.toml, go.mod) and lines that look like credentials (known token formats,
//!   or a secret-named key assigned a long literal). Only the place is reported, never the value.
//! - **Undo** (`turn_undo`), three-way: a path is restored (or a created file removed) only while its
//!   content is still what the turn left; anything changed since is skipped and listed. A file the turn
//!   created is removed only if it is newer than the turn's start. The real index stays untouched
//!   (restores go through a temporary index). The state before the undo is returned as a snapshot, so
//!   an undo can itself be undone.
//!
//! Trees are not referenced, so git may prune them after its usual two weeks; `turn_available` checks.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use once_cell::sync::Lazy;
use parking_lot::Mutex;
use regex::Regex;
use serde::{Deserialize, Serialize};

use crate::adapters::process;
use crate::types::{AppError, AppResult};

const TIMEOUT: Duration = Duration::from_secs(20);
const MAX_UNTRACKED_FILE: u64 = 1024 * 1024;
const MAX_UNTRACKED_FILES: usize = 500;
const MAX_UNTRACKED_TOTAL: u64 = 20 * 1024 * 1024;
const MAX_LIST: usize = 4 * 1024 * 1024;
const MAX_DIFF: usize = 1024 * 1024;
const MAX_FINDINGS: usize = 20;

static ONE_AT_A_TIME: Lazy<Mutex<()>> = Lazy::new(|| Mutex::new(()));
static SEQ: AtomicU64 = AtomicU64::new(0);

/// A folder's state at one moment.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Snapshot {
    /// Repository root (the checkout).
    pub root: String,
    /// The shared git directory (one per repository, across its worktrees).
    pub common: String,
    pub tree: String,
    pub head: Option<String>,
    pub branch: Option<String>,
    /// Untracked files left out (over the size or count caps).
    pub skipped: u32,
    /// ms since the epoch.
    pub at: u64,
    /// ms the snapshot itself took, not counting the wait for another one to finish.
    #[serde(default)]
    pub ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TurnFile {
    /// A (added), M (modified), D (deleted), T (type changed).
    pub status: String,
    pub path: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SecretHit {
    pub path: String,
    pub line: u32,
    pub kind: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TurnReview {
    pub files: Vec<TurnFile>,
    /// "name (manifest path)".
    pub deps_added: Vec<String>,
    pub secrets: Vec<SecretHit>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UndoResult {
    pub restored: u32,
    pub removed: u32,
    /// Changed again since the turn: left as they are.
    pub skipped: Vec<String>,
    pub failed: Vec<String>,
    /// The folder just before the undo (undo this undo with it).
    pub backup: Snapshot,
}

fn now_ms() -> u64 {
    crate::meter::now_ms()
}

// ---------------------------------------------------------------------------
// git
// ---------------------------------------------------------------------------

fn git(dir: &Path, args: &[&str], index: Option<&Path>, input: Option<Vec<u8>>, cap: usize) -> AppResult<process::CappedOutput> {
    let exe = crate::git::git_exe().ok_or_else(|| AppError::MissingExecutable("git".into()))?;
    let mut cmd = process::hidden_command(exe);
    cmd.arg("-C").arg(dir).args(args);
    cmd.env("GIT_TERMINAL_PROMPT", "0").env("GIT_PAGER", "cat").env("GIT_OPTIONAL_LOCKS", "0").env("GIT_LITERAL_PATHSPECS", "1");
    if let Some(i) = index {
        cmd.env("GIT_INDEX_FILE", i);
    }
    let out = match input {
        Some(bytes) => process::run_capped_with_input(cmd, TIMEOUT, cap, bytes),
        None => process::run_capped(cmd, TIMEOUT, cap),
    }
    .map_err(|e| AppError::Other(format!("git {}: {e}", args.first().unwrap_or(&""))))?;
    Ok(out)
}

fn ok(out: process::CappedOutput, what: &str) -> AppResult<String> {
    if out.status.is_some_and(|s| s.success()) && !out.truncated {
        return Ok(String::from_utf8_lossy(&out.stdout).into_owned());
    }
    let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
    Err(AppError::Other(format!("git {what} failed{}", if err.is_empty() { String::new() } else { format!(": {}", crate::redact::redact(&err)) })))
}

fn line(dir: &Path, args: &[&str]) -> AppResult<String> {
    Ok(ok(git(dir, args, None, None, 64 * 1024)?, args[0])?.trim().to_string())
}

fn opt_line(dir: &Path, args: &[&str]) -> Option<String> {
    line(dir, args).ok().filter(|s| !s.is_empty())
}

fn native(p: &str) -> PathBuf {
    PathBuf::from(crate::git::win_path(p.trim()))
}

/// A temporary index next to the real one; removed on drop.
struct TempIndex(PathBuf);

impl TempIndex {
    fn new(git_dir: &Path, seed: Option<&Path>) -> Self {
        let p = git_dir.join(format!("gk-turn-{}-{}.index", std::process::id(), SEQ.fetch_add(1, Ordering::Relaxed)));
        if let Some(s) = seed {
            // A copy of the real index: its stat cache spares re-reading unchanged files.
            let _ = std::fs::copy(s, &p);
        }
        Self(p)
    }
}

impl Drop for TempIndex {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
        let _ = std::fs::remove_file(self.0.with_extension("index.lock"));
    }
}

fn split_z(s: &str) -> impl Iterator<Item = &str> {
    s.split('\0').filter(|x| !x.is_empty())
}

fn snapshot_locked(cwd: &Path) -> AppResult<Snapshot> {
    // One process for the four paths (each git start costs tens of ms on Windows).
    let paths = line(cwd, &["rev-parse", "--path-format=absolute", "--show-toplevel", "--absolute-git-dir", "--git-common-dir", "--git-path", "index"])?;
    let mut lines = paths.lines().map(str::trim);
    let (Some(top), Some(gd)) = (lines.next(), lines.next()) else {
        return Err(AppError::Invalid("Not a git working folder".into()));
    };
    let root = native(top);
    let git_dir = native(gd);
    let common = lines.next().map(native).unwrap_or_else(|| git_dir.clone());
    let index = lines.next().map(native);
    let tmp = TempIndex::new(&git_dir, index.as_deref().filter(|i| i.is_file()));
    let at = now_ms();

    // Tracked files as they are on disk (modified and deleted ones included).
    ok(git(&root, &["add", "-u", "--", "."], Some(&tmp.0), None, 64 * 1024)?, "add")?;
    // Untracked, not ignored: small ones only.
    let listed = ok(git(&root, &["ls-files", "--others", "--exclude-standard", "-z"], None, None, MAX_LIST)?, "ls-files")?;
    let (mut take, mut total, mut skipped) = (Vec::new(), 0u64, 0u32);
    for rel in split_z(&listed) {
        let size = std::fs::metadata(root.join(rel)).map(|m| m.len()).unwrap_or(u64::MAX);
        if size <= MAX_UNTRACKED_FILE && take.len() < MAX_UNTRACKED_FILES && total + size <= MAX_UNTRACKED_TOTAL {
            total += size;
            take.push(rel.to_string());
        } else {
            skipped += 1;
        }
    }
    if !take.is_empty() {
        let input = take.join("\0").into_bytes();
        ok(git(&root, &["add", "--pathspec-from-file=-", "--pathspec-file-nul", "--"], Some(&tmp.0), Some(input), 64 * 1024)?, "add")?;
    }
    let tree = ok(git(&root, &["write-tree"], Some(&tmp.0), None, 1024)?, "write-tree")?.trim().to_string();
    Ok(Snapshot {
        root: root.to_string_lossy().into_owned(),
        common: common.to_string_lossy().into_owned(),
        tree,
        head: opt_line(&root, &["rev-parse", "--verify", "-q", "HEAD"]),
        branch: opt_line(&root, &["symbolic-ref", "--short", "-q", "HEAD"]),
        skipped,
        at,
        ms: 0,
    })
}

pub fn snapshot(cwd: &Path) -> AppResult<Snapshot> {
    let _one = ONE_AT_A_TIME.lock();
    let started = std::time::Instant::now();
    let mut s = snapshot_locked(cwd)?;
    s.ms = started.elapsed().as_millis() as u64;
    Ok(s)
}

fn changes(root: &Path, from: &str, to: &str) -> AppResult<Vec<TurnFile>> {
    let out = ok(git(root, &["diff-tree", "-r", "--no-renames", "--name-status", "-z", from, to], None, None, MAX_LIST)?, "diff-tree")?;
    let mut it = split_z(&out);
    let mut v = Vec::new();
    while let (Some(status), Some(path)) = (it.next(), it.next()) {
        v.push(TurnFile { status: status.chars().next().unwrap_or('M').to_string(), path: path.to_string() });
    }
    Ok(v)
}

// ---------------------------------------------------------------------------
// review (pure parts)
// ---------------------------------------------------------------------------

static TOKEN: Lazy<Regex> = Lazy::new(|| {
    Regex::new(concat!(
        r"(?P<anthropic>sk-ant-[A-Za-z0-9_\-]{20,})|(?P<openai>\bsk-(?:proj-)?[A-Za-z0-9_\-]{32,})|",
        r"(?P<github>\bgh[pousr]_[A-Za-z0-9]{30,}|github_pat_[A-Za-z0-9_]{40,})|(?P<aws>\b(?:AKIA|ASIA)[0-9A-Z]{16}\b)|",
        r"(?P<slack>\bxox[abpr]-[A-Za-z0-9\-]{10,})|(?P<google>\bAIza[0-9A-Za-z_\-]{35}\b)|(?P<stripe>\b[rs]k_live_[0-9A-Za-z]{20,})|",
        r"(?P<key>-----BEGIN [A-Z ]*PRIVATE KEY-----)"
    ))
    .expect("token regex")
});
static ASSIGN: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r#"(?i)(?:api[_-]?key|secret|token|passw(?:or)?d|private[_-]?key|client[_-]?secret|auth[_-]?key)["']?\s*[:=]\s*["']([^"'\s]{16,})["']"#).expect("assign regex")
});

/// What kind of credential a line seems to contain (pure). Placeholders and references are not.
pub fn secret_kind(line: &str) -> Option<&'static str> {
    if let Some(c) = TOKEN.captures(line) {
        for name in ["anthropic", "openai", "github", "aws", "slack", "google", "stripe", "key"] {
            if c.name(name).is_some() {
                return Some(name);
            }
        }
    }
    let value = ASSIGN.captures(line)?.get(1)?.as_str();
    let lower = value.to_ascii_lowercase();
    let placeholder = ["process.env", "${", "<", "your", "example", "xxxx", "placeholder", "changeme", "dummy", "test", "fake", "import.meta"]
        .iter()
        .any(|p| lower.contains(p));
    let distinct = value.chars().collect::<HashSet<_>>().len();
    (!placeholder && distinct >= 8).then_some("assigned")
}

fn no_secret_scan(path: &str) -> bool {
    let name = path.rsplit('/').next().unwrap_or(path);
    name.starts_with(".env")
        || name == ".dev.vars"
        || name.ends_with(".lock")
        || name.ends_with(".snap")
        || ["package-lock.json", "pnpm-lock.yaml", "go.sum", "yarn.lock"].contains(&name)
}

/// Possible credentials on added lines of a unified diff (`-U0`) (pure).
pub fn scan_diff(diff: &str) -> Vec<SecretHit> {
    static HUNK: Lazy<Regex> = Lazy::new(|| Regex::new(r"^@@ -\d+(?:,\d+)? \+(\d+)").expect("hunk regex"));
    let (mut path, mut ln, mut hits) = (String::new(), 0u32, Vec::new());
    for l in diff.lines() {
        if let Some(p) = l.strip_prefix("+++ ") {
            path = p.strip_prefix("b/").unwrap_or(p).to_string();
        } else if let Some(c) = HUNK.captures(l) {
            ln = c[1].parse().unwrap_or(0);
        } else if let Some(added) = l.strip_prefix('+') {
            if !no_secret_scan(&path) {
                if let Some(kind) = secret_kind(added) {
                    hits.push(SecretHit { path: path.clone(), line: ln, kind: kind.into() });
                    if hits.len() >= MAX_FINDINGS {
                        break;
                    }
                }
            }
            ln += 1;
        }
    }
    hits
}

fn manifest_kind(path: &str) -> Option<&'static str> {
    let name = path.rsplit('/').next().unwrap_or(path);
    match name {
        "package.json" => Some("npm"),
        "Cargo.toml" => Some("cargo"),
        "go.mod" => Some("go"),
        _ if name.starts_with("requirements") && name.ends_with(".txt") => Some("pip"),
        _ => None,
    }
}

/// Dependency names a manifest declares (pure).
pub fn deps_of(kind: &str, text: &str) -> HashSet<String> {
    let mut out = HashSet::new();
    match kind {
        "npm" => {
            if let Ok(v) = serde_json::from_str::<serde_json::Value>(text) {
                for k in ["dependencies", "devDependencies", "optionalDependencies", "peerDependencies"] {
                    if let Some(o) = v.get(k).and_then(|x| x.as_object()) {
                        out.extend(o.keys().cloned());
                    }
                }
            }
        }
        "pip" => {
            for l in text.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with('#') && !l.starts_with('-')) {
                let name: String = l.chars().take_while(|c| c.is_ascii_alphanumeric() || "-_.".contains(*c)).collect();
                if !name.is_empty() {
                    out.insert(name.to_ascii_lowercase());
                }
            }
        }
        "go" => {
            let mut block = false;
            for l in text.lines().map(str::trim) {
                if l.starts_with("require (") {
                    block = true;
                    continue;
                }
                if block && l == ")" {
                    block = false;
                    continue;
                }
                let entry = if block { Some(l) } else { l.strip_prefix("require ") };
                if let Some(e) = entry.filter(|e| !e.is_empty() && !e.starts_with("//")) {
                    if let Some(m) = e.split_whitespace().next() {
                        out.insert(m.to_string());
                    }
                }
            }
        }
        "cargo" => {
            let mut in_deps = false;
            for l in text.lines().map(str::trim) {
                if l.starts_with('[') {
                    let h = l.trim_matches(|c| c == '[' || c == ']');
                    in_deps = h.ends_with("dependencies");
                    if let Some(name) = h.rsplit_once("dependencies.").map(|(_, n)| n) {
                        out.insert(name.to_string());
                    }
                    continue;
                }
                if in_deps {
                    if let Some((name, _)) = l.split_once('=') {
                        let n = name.trim().trim_matches('"');
                        if !n.is_empty() && !n.starts_with('#') {
                            out.insert(n.to_string());
                        }
                    }
                }
            }
        }
        _ => {}
    }
    out
}

fn blob(root: &Path, tree: &str, path: &str) -> Option<String> {
    let spec = format!("{tree}:{path}");
    git(root, &["cat-file", "blob", &spec], None, None, MAX_DIFF).ok().and_then(|o| ok(o, "cat-file").ok())
}

pub fn review(from: &Snapshot, to: &Snapshot) -> AppResult<TurnReview> {
    if from.common != to.common {
        return Err(AppError::Invalid("The snapshots are of different repositories".into()));
    }
    let root = PathBuf::from(&to.root);
    let files = changes(&root, &from.tree, &to.tree)?;
    let diff_out = git(&root, &["diff", "--no-color", "--no-ext-diff", "--no-textconv", "-U0", &from.tree, &to.tree], None, None, MAX_DIFF)?;
    let secrets = scan_diff(&String::from_utf8_lossy(&diff_out.stdout));
    let mut deps_added = Vec::new();
    for f in files.iter().filter(|f| f.status != "D") {
        let Some(kind) = manifest_kind(&f.path) else { continue };
        let after = blob(&root, &to.tree, &f.path).map(|t| deps_of(kind, &t)).unwrap_or_default();
        let before = if f.status == "A" { HashSet::new() } else { blob(&root, &from.tree, &f.path).map(|t| deps_of(kind, &t)).unwrap_or_default() };
        let mut added: Vec<_> = after.difference(&before).cloned().collect();
        added.sort();
        deps_added.extend(added.into_iter().map(|n| format!("{n} ({})", f.path)));
    }
    deps_added.truncate(MAX_FINDINGS);
    Ok(TurnReview { files, deps_added, secrets })
}

// ---------------------------------------------------------------------------
// undo
// ---------------------------------------------------------------------------

pub fn exists(root: &Path, tree: &str) -> bool {
    let spec = format!("{tree}^{{tree}}");
    git(root, &["cat-file", "-e", &spec], None, None, 1024).is_ok_and(|o| o.status.is_some_and(|s| s.success()))
}

pub fn undo(cwd: &Path, from: &Snapshot, to: &Snapshot) -> AppResult<UndoResult> {
    let _one = ONE_AT_A_TIME.lock();
    let root = PathBuf::from(&to.root);
    if !exists(&root, &from.tree) || !exists(&root, &to.tree) {
        return Err(AppError::NotFound("The turn's snapshots are gone (git removed them); nothing to undo".into()));
    }
    let now = snapshot_locked(cwd)?;
    if now.common != to.common || now.root != to.root {
        return Err(AppError::Invalid("This pane is in another folder than the turn".into()));
    }
    if now.branch != to.branch {
        return Err(AppError::Conflict("The branch changed since this turn; undo would mix branches".into()));
    }
    let since: HashSet<String> = changes(&root, &to.tree, &now.tree)?.into_iter().map(|f| f.path).collect();
    let (mut skipped, mut failed, mut restore, mut removed) = (Vec::new(), Vec::new(), Vec::new(), 0u32);
    for f in changes(&root, &from.tree, &to.tree)? {
        if since.contains(&f.path) {
            skipped.push(f.path);
            continue;
        }
        if f.status == "A" {
            let p = root.join(&f.path);
            // Only a file the turn really created: one older than the turn may have been too big to snapshot.
            let created_in_turn = std::fs::metadata(&p)
                .and_then(|m| m.modified())
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .is_some_and(|d| d.as_millis() as u64 + 2_000 >= from.at);
            if !created_in_turn {
                skipped.push(f.path);
            } else if std::fs::remove_file(&p).is_ok() {
                removed += 1;
            } else {
                failed.push(f.path);
            }
        } else {
            restore.push(f.path);
        }
    }
    let mut restored = 0u32;
    if !restore.is_empty() {
        let git_dir = native(&line(&root, &["rev-parse", "--absolute-git-dir"])?);
        let tmp = TempIndex::new(&git_dir, None);
        ok(git(&root, &["read-tree", &from.tree], Some(&tmp.0), None, 1024)?, "read-tree")?;
        let input = restore.join("\0").into_bytes();
        let out = git(&root, &["checkout-index", "-f", "-z", "--stdin"], Some(&tmp.0), Some(input), 64 * 1024)?;
        if out.status.is_some_and(|s| s.success()) {
            restored = restore.len() as u32;
        } else {
            // Some files could not be written (a dev server holding them open on Windows, ...): which ones
            // still differ from the turn's start is what failed.
            let after = snapshot_locked(cwd)?;
            let differ: HashSet<String> = changes(&root, &from.tree, &after.tree)?.into_iter().map(|f| f.path).collect();
            for p in restore {
                if differ.contains(&p) {
                    failed.push(p);
                } else {
                    restored += 1;
                }
            }
        }
    }
    tracing::info!(restored, removed, skipped = skipped.len(), failed = failed.len(), "undid an agent turn");
    Ok(UndoResult { restored, removed, skipped, failed, backup: now })
}

// ---------------------------------------------------------------------------
// commands
// ---------------------------------------------------------------------------

async fn blocking<T: Send + 'static>(f: impl FnOnce() -> AppResult<T> + Send + 'static) -> AppResult<T> {
    tauri::async_runtime::spawn_blocking(f).await.map_err(|e| AppError::Other(e.to_string()))?
}

#[tauri::command]
pub async fn turn_snapshot(cwd: String) -> AppResult<Snapshot> {
    blocking(move || snapshot(Path::new(&cwd))).await
}

#[tauri::command]
pub async fn turn_review(from: Snapshot, to: Snapshot) -> AppResult<TurnReview> {
    blocking(move || review(&from, &to)).await
}

#[tauri::command]
pub async fn turn_undo(cwd: String, from: Snapshot, to: Snapshot) -> AppResult<UndoResult> {
    blocking(move || undo(Path::new(&cwd), &from, &to)).await
}

#[tauri::command]
pub async fn turn_available(root: String, trees: Vec<String>) -> AppResult<HashMap<String, bool>> {
    blocking(move || Ok(trees.into_iter().map(|t| (t.clone(), exists(Path::new(&root), &t))).collect())).await
}

#[cfg(test)]
mod tests;
