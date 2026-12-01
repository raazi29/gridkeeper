//! Test runs on a remote machine (Settings › Remote machines › "Run test runs on"). The heaviest thing an
//! agent workflow does on this machine is usually the test suite or a build; on a small laptop several of
//! them at once are what exhausts memory. With a host chosen, `testrun` runs the same command there.
//!
//! The server tests a commit, not this folder: the run's commit must already be on `origin` (checked here
//! before connecting), and uncommitted changes are not included (the log says so; the merge gate already
//! refuses a run on a folder with uncommitted changes). On the server:
//! - one bare clone per repository and one worktree per local folder under
//!   `~/.cache/gridkeeper/test-runs/`, so installed dependencies (`node_modules`, `target`: ignored files)
//!   survive between runs (`git clean -fd`, never `-x`);
//! - `ssh -tt`, so cancelling (which ends the local ssh) hangs up the remote shell too, and `timeout` on
//!   the server as a backstop;
//! - setup failures exit 97 (commit not fetchable) or 98 (clone, fetch or checkout failed), reported as
//!   errors, never as failed tests. Git may not prompt (a missing credential fails at once), and one
//!   repository is set up by one run at a time (flock, else a lock directory);
//! - the shell is `bash -lc`: tools must be on the PATH that `~/.profile` sets, not only `.bashrc`.

use std::path::Path;
use std::process::Command;

use crate::remote::{find_ssh, sq, ssh_args};
use crate::types::{AppError, AppResult, RemoteHost, TestRunStatus};

pub const EXIT_NO_COMMIT: i32 = 97;
pub const EXIT_SETUP: i32 = 98;
const EXIT_SSH: i32 = 255;
/// `timeout`'s exit code when the limit was reached (137, killed after the grace, is also what an
/// out-of-memory kill of the tests gives, so it stays a test result).
const EXIT_TIMEOUT: i32 = 124;

/// Short, stable name part: FNV-1a of `s`, 12 hex digits.
pub fn hash12(s: &str) -> String {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in s.bytes() {
        h ^= b as u64;
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    format!("{:012x}", h & 0xffff_ffff_ffff)
}

/// `<name>-<hash>` for a repository URL: readable on the server, unique per URL.
pub fn repo_slug(url: &str) -> String {
    let last = url.trim_end_matches('/').rsplit(['/', ':', '\\']).next().unwrap_or("repo");
    let name: String = last.trim_end_matches(".git").chars().filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_').take(40).collect();
    format!("{}-{}", if name.is_empty() { "repo" } else { &name }, hash12(url))
}

pub struct Plan<'a> {
    pub url: &'a str,
    pub sha: &'a str,
    pub repo: String,
    pub folder: String,
    pub rel: String,
    pub command: &'a str,
    pub timeout_sec: u32,
}

/// The bash script run on the server (see the module docs).
pub fn script(p: &Plan<'_>) -> String {
    let (url, sha) = (sq(p.url), sq(p.sha));
    let short = &p.sha[..p.sha.len().min(10)];
    let cd = if p.rel.is_empty() { String::new() } else { format!("cd {} || exit {EXIT_SETUP}\n", sq(&p.rel)) };
    format!(
        r#"base="$HOME/.cache/gridkeeper/test-runs"
mkdir -p "$base" || exit {EXIT_SETUP}
m="$base/{repo}.git"
w="$base/{folder}"
# Nothing may wait for an answer: a password or host-key prompt fails the setup at once instead.
export GIT_TERMINAL_PROMPT=0 GCM_INTERACTIVE=never GIT_SSH_COMMAND="ssh -o BatchMode=yes -o StrictHostKeyChecking=accept-new"
setup() {{
  if [ ! -d "$m" ]; then git clone --quiet --bare -- {url} "$m" || return {EXIT_SETUP}; fi
  if ! git -C "$m" cat-file -e {sha}'^{{commit}}' 2>/dev/null; then
    git -C "$m" fetch --quiet -- {url} '+refs/heads/*:refs/remotes/origin/*' || return {EXIT_SETUP}
  fi
  if ! git -C "$m" cat-file -e {sha}'^{{commit}}' 2>/dev/null; then echo "gridkeeper: commit {short} is not on origin as the server sees it" >&2; return {EXIT_NO_COMMIT}; fi
  git -C "$m" worktree prune
  if [ -e "$w/.git" ]; then
    git -C "$w" checkout --quiet --force --detach {sha} || return {EXIT_SETUP}
    git -C "$w" clean -fdq || return {EXIT_SETUP}
  else
    rm -rf "$w"
    git -C "$m" worktree add --quiet --force --detach "$w" {sha} || return {EXIT_SETUP}
  fi
}}
# Runs of several folders of one repository share its clone: one setup at a time.
if command -v flock >/dev/null 2>&1; then
  ( flock 9 || exit {EXIT_SETUP}; setup ) 9>"$base/{repo}.lock"
  rc=$?
else
  # No flock: a lock directory, released on exit or hang-up, taken over after 10 minutes.
  lock="$base/{repo}.lock.d"
  n=0
  until mkdir "$lock" 2>/dev/null; do
    n=$((n + 1))
    if [ "$n" -ge 600 ]; then rmdir "$lock" 2>/dev/null; n=0; fi
    sleep 1
  done
  trap 'rmdir "$lock" 2>/dev/null' EXIT HUP INT TERM
  setup
  rc=$?
  rmdir "$lock" 2>/dev/null
  trap - EXIT HUP INT TERM
fi
[ "$rc" -eq 0 ] || exit "$rc"
cd "$w" || exit {EXIT_SETUP}
{cd}export CI="${{CI:-true}}"
if command -v timeout >/dev/null 2>&1; then exec timeout --kill-after=10 {secs} sh -c {cmd}; fi
exec sh -c {cmd}
"#,
        repo = p.repo,
        folder = p.folder,
        secs = p.timeout_sec,
        cmd = sq(p.command),
    )
}

/// A remote run's exit code that is not a test result: (status, message).
pub fn special_exit(code: i32) -> Option<(TestRunStatus, &'static str)> {
    match code {
        EXIT_SSH => Some((TestRunStatus::Error, "could not connect to the server (ssh exited with 255)")),
        EXIT_NO_COMMIT => Some((TestRunStatus::Error, "the server could not get this commit from origin: push it first")),
        EXIT_SETUP => Some((TestRunStatus::Error, "could not prepare the repository on the server (clone, fetch or checkout failed; see the log)")),
        EXIT_TIMEOUT => Some((TestRunStatus::TimedOut, "stopped by the time limit on the server")),
        _ => None,
    }
}

/// What the server needs from this folder, checked before connecting.
pub struct Local {
    pub url: String,
    pub sha: String,
    pub rel: String,
    pub folder: String,
}

pub fn local(root: &Path, cwd: &Path, head: Option<&str>) -> AppResult<Local> {
    let sha = head.filter(|s| !s.is_empty()).ok_or_else(|| AppError::Invalid("This folder has no commit to test".into()))?;
    let url = crate::git::git_stdout(root, &["remote", "get-url", "origin"])
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| AppError::Invalid("The repository has no 'origin' remote for the server to fetch from".into()))?;
    let contained = crate::git::git_stdout(root, &["branch", "-r", "--contains", sha]).is_some_and(|s| !s.trim().is_empty());
    if !contained {
        return Err(AppError::Invalid(format!("Commit {} is not pushed: the server fetches it from origin. Push it first.", &sha[..sha.len().min(10)])));
    }
    // The folder inside the repository ("pkg/web"), as git sees it: no path spelling differences.
    let rel = crate::git::git_stdout(cwd, &["rev-parse", "--show-prefix"])
        .ok_or_else(|| AppError::Invalid("The folder is not inside its repository".into()))?
        .trim_end_matches('/')
        .to_string();
    Ok(Local { url, sha: sha.to_string(), rel, folder: hash12(&crate::testrun::path_key(&cwd.to_string_lossy())) })
}

/// `ssh -tt <host> exec bash -lc '<script>'`, hidden, not started.
pub fn command(host: &RemoteHost, l: &Local, command: &str, timeout_sec: u32) -> AppResult<Command> {
    let plan = Plan { url: &l.url, sha: &l.sha, repo: repo_slug(&l.url), folder: l.folder.clone(), rel: l.rel.clone(), command, timeout_sec };
    let mut cmd = crate::adapters::process::hidden_command(find_ssh()?);
    cmd.arg("-tt");
    cmd.args(ssh_args(host, false, true)?);
    cmd.arg(format!("exec bash -lc {}", sq(&script(&plan))));
    Ok(cmd)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_stable_and_safe() {
        assert_eq!(hash12("abc"), hash12("abc"));
        assert_ne!(hash12("abc"), hash12("abd"));
        assert_eq!(hash12("x").len(), 12);
        assert!(repo_slug("git@github.com:me/My-App.git").starts_with("My-App-"));
        assert!(repo_slug("https://github.com/me/app/").starts_with("app-"));
        assert!(repo_slug("C:\\repos\\it's").starts_with("its-"));
    }

    #[test]
    fn script_quotes_and_pins_the_commit() {
        let s = script(&Plan {
            url: "git@host:me/app.git",
            sha: "0123456789abcdef0123456789abcdef01234567",
            repo: "app-1".into(),
            folder: "f-2".into(),
            rel: "pkg/it's".into(),
            command: "npm test -- --run 'a b'",
            timeout_sec: 900,
        });
        assert!(s.contains("git clone --quiet --bare -- 'git@host:me/app.git' \"$m\""));
        assert!(s.contains("--detach \"$w\" '0123456789abcdef0123456789abcdef01234567'"));
        assert!(s.contains(r"cd 'pkg/it'\''s' || exit 98"));
        assert!(s.contains(r"timeout --kill-after=10 900 sh -c 'npm test -- --run '\''a b'\'''"));
        assert!(s.contains("return 97"));
        assert!(!s.contains("clean -fdx"), "installed dependencies must survive");
        assert!(s.contains("export GIT_TERMINAL_PROMPT=0 GCM_INTERACTIVE=never"), "nothing may wait for a prompt");
        assert!(s.contains("flock 9") && s.contains(r#"mkdir "$lock""#), "one setup per repository at a time");
    }

    #[test]
    fn setup_exits_are_errors() {
        assert_eq!(special_exit(255).unwrap().0, TestRunStatus::Error);
        assert_eq!(special_exit(97).unwrap().0, TestRunStatus::Error);
        assert_eq!(special_exit(98).unwrap().0, TestRunStatus::Error);
        assert_eq!(special_exit(124).unwrap().0, TestRunStatus::TimedOut);
        assert!(special_exit(1).is_none());
        assert!(special_exit(0).is_none());
    }
}
