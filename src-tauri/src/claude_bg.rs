//! Background mode for Claude panes: the agent keeps working after Gridkeeper closes (or crashes).
//!
//! Claude Code 2.1 can run a session under its own background service (`claude --bg`): the service
//! (`claude daemon run`) is not a child of whoever started it, so it is outside Gridkeeper's process
//! tree and its job objects. The pane then shows that session with `claude attach <id>`; closing
//! Gridkeeper only ends the attach client, and the next launch attaches again.
//!
//! - start: `claude --bg [--resume <conversation>] [user args]` in the pane's folder, with the pane's
//!   account (`CLAUDE_CONFIG_DIR`). It prints `backgrounded · <short id>`; `claude agents --json --all`
//!   then gives the full conversation id, which the pane keeps for resume.
//! - list: `claude agents --json --all` (one account per call). Listing does not start the service.
//! - The service runs only while a session does, and whichever `claude` call needs it starts it. So the
//!   pane attaches only to a running session; a stopped one is resumed with a hidden `claude --bg
//!   --resume`, which starts the service outside Gridkeeper's job objects.
//! - stop / remove: `claude stop <id>`, `claude rm <id>`.
//!
//! Limits (ADR-028): the memory guard's runaway search and per-pane memory share only see processes
//! under a pane, so a background agent's tools are not attributed to its pane; `--bg` needs a folder
//! Claude Code already trusts; the cost meter and heavy-command gate are not injected.

use std::path::PathBuf;
use std::process::Command;
use std::time::Duration;

use serde::Serialize;
use tauri::State;

use crate::adapters::process;
use crate::state::AppCtx;
use crate::types::{AgentKind, AppError, AppResult};

const START_TIMEOUT: Duration = Duration::from_secs(60);
const QUICK_TIMEOUT: Duration = Duration::from_secs(20);

/// One background session, as `claude agents --json --all` lists it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BgSession {
    /// Short id (`claude attach <id>`).
    pub id: String,
    /// Full conversation id, when listed.
    pub session_id: Option<String>,
    /// busy / idle / waiting, when running.
    pub status: Option<String>,
    pub cwd: Option<String>,
    /// Running now: it has a process and is not stopped. A stopped session resumes on `claude attach`,
    /// which would start Claude Code's background service from inside the pane's job object (and so end
    /// it with Gridkeeper); the frontend resumes those with a hidden `claude --bg --resume` instead.
    pub live: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BgStarted {
    pub id: String,
    pub session_id: Option<String>,
}

pub fn valid_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 64 && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
}

/// The short id in `claude --bg` output: the token after "backgrounded" and its separator.
pub fn parse_started(out: &str) -> Option<String> {
    let rest = &out[out.find("backgrounded")? + "backgrounded".len()..];
    rest.split(|c: char| c.is_whitespace() || c == '·' || c == ':')
        .find(|t| !t.is_empty())
        .filter(|t| t.len() >= 6 && valid_id(t))
        .map(str::to_string)
}

/// Background (non-interactive) sessions in `claude agents --json --all` output.
pub fn parse_list(json: &str) -> Vec<BgSession> {
    let Ok(serde_json::Value::Array(items)) = serde_json::from_str::<serde_json::Value>(json.trim()) else {
        return Vec::new();
    };
    let s = |v: &serde_json::Value, k: &str| v.get(k).and_then(|x| x.as_str()).map(str::to_string);
    items
        .iter()
        .filter(|v| s(v, "kind").as_deref() != Some("interactive"))
        .filter_map(|v| {
            let id = s(v, "id").filter(|i| valid_id(i))?;
            let live = v.get("pid").is_some_and(|p| !p.is_null()) && s(v, "state").as_deref() != Some("stopped");
            Some(BgSession { id, session_id: s(v, "sessionId"), status: s(v, "status"), cwd: s(v, "cwd"), live })
        })
        .collect()
}

/// How to run `claude` as one account (resolved up front: the runs happen off the async runtime).
struct Claude {
    program: PathBuf,
    prefix: Vec<String>,
    config_dir: Option<String>,
    root: Option<PathBuf>,
}

impl Claude {
    fn of(ctx: &AppCtx, profile_id: Option<&str>) -> AppResult<Self> {
        let settings = ctx.store.settings();
        let exe = crate::adapters::resolve_executable(AgentKind::Claude, &settings, None)?;
        let (program, prefix) = exe.program_and_prefix();
        let id = profile_id.map(str::trim).filter(|s| !s.is_empty()).unwrap_or("default");
        let profile = ctx.profiles.get(id).ok_or_else(|| AppError::NotFound(format!("Unknown Claude account '{id}'")))?;
        let config_dir = profile.config_dir.clone().filter(|d| !d.trim().is_empty());
        Ok(Self { program, prefix, config_dir, root: crate::profiles::config_root(&profile) })
    }

    /// A hidden `claude` run in `cwd` (a neutral folder when `None`).
    fn cmd(&self, cwd: Option<&str>) -> AppResult<Command> {
        let mut cmd = process::hidden_command(&self.program);
        cmd.args(&self.prefix);
        match &self.config_dir {
            Some(dir) => {
                cmd.env("CLAUDE_CONFIG_DIR", dir);
            }
            None => {
                cmd.env_remove("CLAUDE_CONFIG_DIR");
            }
        }
        for key in crate::adapters::CLAUDE_IDENTITY_ENV {
            cmd.env_remove(key);
        }
        for key in crate::adapters::inherited_agent_session_vars(std::env::vars().map(|(k, _)| k)) {
            cmd.env_remove(key);
        }
        match cwd.map(str::trim).filter(|c| !c.is_empty()) {
            Some(dir) => {
                if !std::path::Path::new(dir).is_dir() {
                    return Err(AppError::Invalid(format!("Folder not found: {dir}")));
                }
                cmd.current_dir(dir);
            }
            None => {
                cmd.current_dir(std::env::temp_dir());
            }
        }
        Ok(cmd)
    }
}

fn run(cmd: Command, timeout: Duration, what: &str) -> AppResult<String> {
    let out = process::run_with_timeout(cmd, timeout).map_err(|e| AppError::Other(format!("`claude {what}` failed: {e}")))?;
    let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        let msg = err.lines().chain(stdout.lines()).map(str::trim).find(|l| !l.is_empty()).unwrap_or("no output");
        return Err(AppError::Other(format!("`claude {what}` failed: {msg}")));
    }
    Ok(stdout)
}

fn list(c: &Claude) -> AppResult<Vec<BgSession>> {
    let mut cmd = c.cmd(None)?;
    cmd.args(["agents", "--json", "--all"]);
    Ok(parse_list(&run(cmd, QUICK_TIMEOUT, "agents")?))
}

fn start(c: &Claude, cwd: &str, resume: Option<&str>, args: &[String]) -> AppResult<BgStarted> {
    let mut cmd = c.cmd(Some(cwd))?;
    cmd.arg("--bg");
    // Resume only a conversation this account has a transcript for; otherwise a fresh one.
    if let Some(id) = resume.filter(|i| valid_id(i)) {
        if c.root.as_deref().is_some_and(|r| crate::adapters::claude_transcript_exists(r, id)) {
            cmd.arg("--resume").arg(id);
        }
    }
    cmd.args(args);
    let out = run(cmd, START_TIMEOUT, "--bg")?;
    let id = parse_started(&out).ok_or_else(|| AppError::Other("Claude Code did not report a background session id".into()))?;
    let session_id = list(c).ok().and_then(|l| l.into_iter().find(|s| s.id == id)).and_then(|s| s.session_id);
    Ok(BgStarted { id, session_id })
}

fn stop(c: &Claude, id: &str, remove: bool) -> AppResult<()> {
    if !valid_id(id) {
        return Err(AppError::Invalid("Invalid background session id".into()));
    }
    let mut cmd = c.cmd(None)?;
    cmd.arg("stop").arg(id);
    let stopped = run(cmd, QUICK_TIMEOUT, "stop");
    if remove {
        let mut cmd = c.cmd(None)?;
        cmd.arg("rm").arg(id);
        // Already gone is fine: rm is cleanup.
        let _ = run(cmd, QUICK_TIMEOUT, "rm");
        return Ok(());
    }
    stopped.map(|_| ())
}

async fn blocking<T: Send + 'static>(f: impl FnOnce() -> AppResult<T> + Send + 'static) -> AppResult<T> {
    tauri::async_runtime::spawn_blocking(f).await.map_err(|e| AppError::Other(e.to_string()))?
}

#[tauri::command]
pub async fn claude_bg_start(
    ctx: State<'_, AppCtx>,
    profile_id: Option<String>,
    cwd: String,
    resume: Option<String>,
    args: Vec<String>,
) -> AppResult<BgStarted> {
    let c = Claude::of(&ctx, profile_id.as_deref())?;
    let started = blocking(move || start(&c, &cwd, resume.as_deref(), &args)).await?;
    tracing::info!(id = %started.id, "started a Claude background session");
    Ok(started)
}

#[tauri::command]
pub async fn claude_bg_list(ctx: State<'_, AppCtx>, profile_id: Option<String>) -> AppResult<Vec<BgSession>> {
    let c = Claude::of(&ctx, profile_id.as_deref())?;
    blocking(move || list(&c)).await
}

#[tauri::command]
pub async fn claude_bg_stop(ctx: State<'_, AppCtx>, profile_id: Option<String>, id: String, remove: bool) -> AppResult<()> {
    let c = Claude::of(&ctx, profile_id.as_deref())?;
    blocking(move || stop(&c, &id, remove)).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_started_id() {
        let out = "Starting background service…\nbackgrounded · 16398b36 (idle — send a prompt to start)\n  claude agents  list sessions\n";
        assert_eq!(parse_started(out).as_deref(), Some("16398b36"));
        assert_eq!(parse_started("backgrounded: abcdef12\n").as_deref(), Some("abcdef12"));
        assert_eq!(parse_started("nothing here"), None);
        assert_eq!(parse_started("backgrounded · ../x"), None);
    }

    #[test]
    fn lists_background_sessions_only() {
        let json = r#"[
          {"pid":1,"id":"16398b36","cwd":"D:\\a","kind":"background","sessionId":"16398b36-2172-438b-8add-643bf2beefe3","status":"idle"},
          {"pid":2,"id":"aa","kind":"interactive","sessionId":"x","status":"busy"},
          {"pid":3,"kind":"background"},
          {"id":"8d743316","kind":"background","sessionId":"8d743316-1452","state":"stopped"}
        ]"#;
        let l = parse_list(json);
        assert_eq!(l.len(), 2);
        assert!(l[0].live);
        assert!(!l[1].live, "a stopped session has no process");
        assert_eq!(l[0].id, "16398b36");
        assert_eq!(l[0].session_id.as_deref(), Some("16398b36-2172-438b-8add-643bf2beefe3"));
        assert_eq!(l[0].status.as_deref(), Some("idle"));
        assert!(parse_list("not json").is_empty());
    }
}
