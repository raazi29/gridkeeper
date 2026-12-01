//! Sessions on another machine over SSH (a VPS, a home server, an Oracle Cloud free VM).
//!
//! The pane runs this machine's `ssh` in its PTY; the agent runs on the remote machine inside `tmux`,
//! so it keeps working when the laptop sleeps, the connection drops or Gridkeeper restarts, and costs
//! this machine one small `ssh` process instead of an agent with its MCP servers, builds and tests.
//!
//! - **Launch** ([`resolve`], pure apart from finding `ssh`): `ssh -t … host 'exec bash -lc …'`. The
//!   remote script changes to the folder, then `tmux new-session -A -s gk-<id>`: attach when the
//!   session still runs on the server, start the agent otherwise. Without tmux the agent runs directly
//!   (and ends with the connection). The tmux status line is hidden and its mouse mode is on, so the
//!   wheel scrolls the agent's history.
//! - **Agents.** Claude: `--session-id <id>` for a new conversation, `--resume <id>` when that
//!   conversation's transcript exists on the server (checked there), `--continue` / `--resume` for
//!   the other modes. Codex: `codex`, `codex resume --last`, `codex resume`. Shell panes: the login
//!   shell. Commands: the command line as typed (shell text on the server). User arguments and
//!   environment go on the remote command.
//! - **What stays local.** Accounts, the cost meter, Claude hooks, git status and the changes view work
//!   on this machine's files, so they do not apply to remote panes.
//! - **Checks.** [`check`] runs a batch-mode `ssh` (no prompts) that reports what the server has:
//!   tmux, claude, codex, git. A first connection that needs a host-key or password answer fails
//!   there; the pane itself asks interactively.
//! - **Stop.** [`stop`] ends the tmux session on the server (best effort), since closing the pane
//!   only drops the connection.

use std::path::PathBuf;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tauri::State;

use crate::adapters::process;
use crate::state::AppCtx;
use crate::types::*;

const CONNECT_TIMEOUT_S: u32 = 15;
const CHECK_TIMEOUT: Duration = Duration::from_secs(25);

/// POSIX single-quoted word.
pub fn sq(s: &str) -> String {
    format!("'{}'", s.replace('\'', r"'\''"))
}

/// tmux session name for a Gridkeeper session: `gk-` + the id's first 8 alphanumerics.
pub fn tmux_name(session_id: &str) -> String {
    let short: String = session_id.chars().filter(|c| c.is_ascii_alphanumeric()).take(8).collect();
    format!("gk-{short}")
}

/// `cd` into a remote folder: `~` and `~/x` expand on the server, anything else is quoted.
fn cd_line(dir: &str) -> String {
    let dir = dir.trim();
    if dir.is_empty() || dir == "~" {
        "cd".into()
    } else if let Some(rest) = dir.strip_prefix("~/") {
        format!("cd ~/{} 2>/dev/null || cd", sq(rest))
    } else {
        format!("cd {} 2>/dev/null || cd", sq(dir))
    }
}

fn is_uuid_like(id: &str) -> bool {
    !id.is_empty() && id.len() <= 64 && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
}

/// The agent's shell command on the remote machine (before tmux).
pub fn agent_command(spec: &SessionSpec) -> AppResult<String> {
    let user_args: String = spec.args.iter().map(|a| format!(" {}", sq(a))).collect();
    let cmd = match spec.agent {
        AgentKind::Claude => {
            let base = spec.command.as_deref().map(str::trim).filter(|c| !c.is_empty()).map(sq).unwrap_or_else(|| "claude".into());
            // Resume the pinned conversation when its transcript is on the server, else start it under that
            // id (a restore after the tmux session ended, or a conversation that never got a turn).
            let pinned = |id: &str| {
                format!(
                    "if ls \"${{CLAUDE_CONFIG_DIR:-$HOME/.claude}}\"/projects/*/{id}.jsonl >/dev/null 2>&1; then {base} --resume {id}{user_args}; else {base} --session-id {id}{user_args}; fi"
                )
            };
            match (&spec.resume, spec.agent_session_id.as_deref()) {
                (ResumeMode::Session { id }, _) if is_uuid_like(id) => pinned(id),
                (ResumeMode::Continue, _) => format!("{base} --continue{user_args}"),
                (ResumeMode::Pick, _) => format!("{base} --resume{user_args}"),
                (_, Some(id)) if is_uuid_like(id) => pinned(id),
                _ => format!("{base}{user_args}"),
            }
        }
        AgentKind::Codex => {
            let base = spec.command.as_deref().map(str::trim).filter(|c| !c.is_empty()).map(sq).unwrap_or_else(|| "codex".into());
            match &spec.resume {
                ResumeMode::Continue => format!("{base} resume --last{user_args}"),
                ResumeMode::Pick => format!("{base} resume{user_args}"),
                ResumeMode::Session { id } if is_uuid_like(id) => format!("{base} resume {id}{user_args}"),
                _ => format!("{base}{user_args}"),
            }
        }
        AgentKind::Powershell => format!("exec \"${{SHELL:-/bin/bash}}\" -l{user_args}"),
        AgentKind::Generic => {
            let command = spec
                .command
                .as_deref()
                .map(str::trim)
                .filter(|c| !c.is_empty())
                .or(spec.preset.as_deref().filter(|p| !p.is_empty()))
                .ok_or_else(|| AppError::Invalid("A command is required for a remote command session".into()))?;
            // A command line for the user's own server, as typed ("npm run dev"): shell text, not one word.
            format!("{command}{user_args}")
        }
    };
    Ok(cmd)
}

/// The script `bash -lc` runs on the server.
pub fn remote_script(spec: &SessionSpec, dir: &str) -> AppResult<String> {
    let agent = agent_command(spec)?;
    let mut script = String::new();
    script.push_str(&cd_line(dir));
    script.push('\n');
    script.push_str("export COLORTERM=truecolor TERM_PROGRAM=Gridkeeper\n");
    for EnvVar { key, value } in &spec.env {
        if key.is_empty() || !key.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
            return Err(AppError::Invalid(format!("Invalid environment variable name: {key:?}")));
        }
        script.push_str(&format!("export {key}={}\n", sq(value)));
    }
    let name = tmux_name(&spec.id);
    script.push_str(&format!("command -v tmux >/dev/null 2>&1 || {{ {agent}; exit; }}\n"));
    script.push_str(&format!(
        "exec tmux new-session -A -s {name} {} \\; set-option status off \\; set-option mouse on\n",
        sq(&agent)
    ));
    Ok(script)
}

/// `ssh` on this machine: PATH, then Windows' own OpenSSH.
pub fn find_ssh() -> AppResult<PathBuf> {
    if let Ok(p) = which::which("ssh") {
        return Ok(p);
    }
    #[cfg(windows)]
    {
        let root = std::env::var_os("SystemRoot").map(PathBuf::from).unwrap_or_else(|| PathBuf::from(r"C:\Windows"));
        let p = root.join(r"System32\OpenSSH\ssh.exe");
        if p.is_file() {
            return Ok(p);
        }
    }
    Err(AppError::MissingExecutable(
        "ssh is not installed. On Windows: Settings > System > Optional features > OpenSSH Client".into(),
    ))
}

fn validate_host(h: &RemoteHost) -> AppResult<()> {
    let bad = |s: &str| s.is_empty() || s.starts_with('-') || s.chars().any(|c| c.is_whitespace() || c.is_control());
    if bad(h.host.trim()) {
        return Err(AppError::Invalid(format!("Invalid host name: {:?}", h.host)));
    }
    if !h.user.trim().is_empty() && bad(h.user.trim()) {
        return Err(AppError::Invalid(format!("Invalid user name: {:?}", h.user)));
    }
    Ok(())
}

/// `ssh` options and destination (everything before the remote command).
pub fn ssh_args(h: &RemoteHost, tty: bool, batch: bool) -> AppResult<Vec<String>> {
    validate_host(h)?;
    let mut a: Vec<String> = Vec::new();
    if tty {
        a.push("-t".into());
    }
    for opt in [
        format!("ConnectTimeout={CONNECT_TIMEOUT_S}"),
        "ServerAliveInterval=15".into(),
        "ServerAliveCountMax=4".into(),
    ] {
        a.push("-o".into());
        a.push(opt);
    }
    if batch {
        a.push("-o".into());
        a.push("BatchMode=yes".into());
    }
    if let Some(port) = h.port.filter(|p| *p != 0 && *p != 22) {
        a.push("-p".into());
        a.push(port.to_string());
    }
    if let Some(key) = h.identity_file.as_deref().map(str::trim).filter(|k| !k.is_empty()) {
        a.push("-i".into());
        a.push(key.to_string());
    }
    if !h.user.trim().is_empty() {
        a.push("-l".into());
        a.push(h.user.trim().to_string());
    }
    a.push(h.host.trim().to_string());
    Ok(a)
}

pub fn host_for<'s>(settings: &'s Settings, id: &str) -> AppResult<&'s RemoteHost> {
    settings
        .remote_hosts
        .iter()
        .find(|h| h.id == id)
        .ok_or_else(|| AppError::NotFound(format!("Remote host '{id}' is not in Settings > Remote hosts")))
}

/// The launch plan of a remote session.
pub fn resolve(spec: &SessionSpec, remote: &RemoteRef, settings: &Settings) -> AppResult<LaunchPlan> {
    let host = host_for(settings, &remote.host_id)?;
    let dir = if remote.dir.trim().is_empty() { host.default_dir.as_str() } else { remote.dir.as_str() };
    let script = remote_script(spec, dir)?;
    let mut args = ssh_args(host, true, false)?;
    args.push(format!("exec bash -lc {}", sq(&script)));
    let program = find_ssh()?;
    // The ssh process itself runs locally: the workspace folder when it exists, else home.
    let cwd = Some(PathBuf::from(spec.cwd.trim()))
        .filter(|p| !spec.cwd.trim().is_empty() && p.is_dir())
        .or_else(dirs::home_dir)
        .unwrap_or_else(|| PathBuf::from("."));
    let label = if host.name.trim().is_empty() { host.host.trim() } else { host.name.trim() };
    let display = format!("ssh {label} · {} · tmux {}", if dir.trim().is_empty() { "~" } else { dir.trim() }, tmux_name(&spec.id));
    Ok(LaunchPlan {
        program,
        args,
        env_set: vec![
            ("TERM".into(), "xterm-256color".into()),
            ("COLORTERM".into(), "truecolor".into()),
            ("TERM_PROGRAM".into(), "Gridkeeper".into()),
        ],
        env_remove: vec!["WT_SESSION".into(), "WT_PROFILE_ID".into()],
        cwd,
        display,
    })
}

/// What a server has, from [`check`].
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct RemoteCheck {
    pub ok: bool,
    /// `uname -sm`, e.g. "Linux aarch64".
    pub system: Option<String>,
    pub tmux: bool,
    pub claude: bool,
    pub codex: bool,
    pub git: bool,
    /// Free memory on the server in MiB (`/proc/meminfo` MemAvailable), when readable.
    pub mem_available_mib: Option<u64>,
    pub error: Option<String>,
}

const CHECK_SCRIPT: &str = "echo GK_OK; uname -sm; for t in tmux claude codex git; do command -v $t >/dev/null 2>&1 && echo HAS_$t; done; awk '/MemAvailable/ {print \"MEM_\" int($2/1024)}' /proc/meminfo 2>/dev/null";

/// Parse the check script's output (pure).
pub fn parse_check(stdout: &str) -> RemoteCheck {
    let mut c = RemoteCheck::default();
    let mut lines = stdout.lines().map(str::trim).filter(|l| !l.is_empty());
    if lines.next() != Some("GK_OK") {
        c.error = Some("The server did not answer the check".into());
        return c;
    }
    c.ok = true;
    for l in lines {
        match l {
            "HAS_tmux" => c.tmux = true,
            "HAS_claude" => c.claude = true,
            "HAS_codex" => c.codex = true,
            "HAS_git" => c.git = true,
            _ if l.starts_with("MEM_") => c.mem_available_mib = l[4..].parse().ok(),
            _ if c.system.is_none() => c.system = Some(l.to_string()),
            _ => {}
        }
    }
    c
}

fn run_batch(host: &RemoteHost, remote_cmd: &str, timeout: Duration) -> AppResult<std::process::Output> {
    let mut cmd = process::hidden_command(find_ssh()?);
    cmd.args(ssh_args(host, false, true)?);
    cmd.arg(format!("exec bash -lc {}", sq(remote_cmd)));
    process::run_with_timeout(cmd, timeout).map_err(AppError::Io)
}

/// Connect without prompts and report what the server has.
pub fn check(host: &RemoteHost) -> RemoteCheck {
    match run_batch(host, CHECK_SCRIPT, CHECK_TIMEOUT) {
        Ok(out) => {
            let mut c = parse_check(&String::from_utf8_lossy(&out.stdout));
            if !c.ok {
                let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
                c.error = Some(if err.is_empty() { format!("ssh exited with {}", out.status) } else { crate::redact::redact(&err) });
            }
            c
        }
        Err(e) => RemoteCheck { error: Some(e.to_string()), ..Default::default() },
    }
}

/// End a session's tmux session on the server (best effort).
pub fn stop(host: &RemoteHost, session_id: &str) -> AppResult<()> {
    let out = run_batch(host, &format!("tmux kill-session -t {} 2>/dev/null; true", tmux_name(session_id)), CHECK_TIMEOUT)?;
    if out.status.success() {
        Ok(())
    } else {
        Err(AppError::Other(String::from_utf8_lossy(&out.stderr).trim().to_string()))
    }
}

#[tauri::command]
pub async fn remote_check(host: RemoteHost) -> AppResult<RemoteCheck> {
    tauri::async_runtime::spawn_blocking(move || check(&host)).await.map_err(|e| AppError::Other(e.to_string()))
}

#[tauri::command]
pub async fn remote_stop(ctx: State<'_, AppCtx>, host_id: String, session_id: String) -> AppResult<()> {
    let host = host_for(&ctx.store.settings(), &host_id)?.clone();
    tauri::async_runtime::spawn_blocking(move || stop(&host, &session_id)).await.map_err(|e| AppError::Other(e.to_string()))?
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec(agent: AgentKind) -> SessionSpec {
        SessionSpec {
            id: "1b2c3d4e-5f60-7182-93a4-b5c6d7e8f901".into(),
            name: "remote".into(),
            agent,
            cwd: String::new(),
            profile_id: None,
            command: None,
            args: vec![],
            env: vec![],
            resume: ResumeMode::None,
            agent_session_id: None,
            preset: None,
            remote: None,
            cols: 80,
            rows: 24,
        }
    }

    fn host() -> RemoteHost {
        RemoteHost {
            id: "oci".into(),
            name: "Oracle".into(),
            host: "203.0.113.7".into(),
            user: "ubuntu".into(),
            port: Some(2222),
            identity_file: Some(r"C:\Users\me\.ssh\oci key".into()),
            default_dir: "~/code".into(),
        }
    }

    #[test]
    fn quoting_and_names() {
        assert_eq!(sq("it's"), r"'it'\''s'");
        assert_eq!(tmux_name("1b2c3d4e-5f60"), "gk-1b2c3d4e");
        assert_eq!(cd_line("~"), "cd");
        assert_eq!(cd_line("~/a b"), "cd ~/'a b' 2>/dev/null || cd");
        assert_eq!(cd_line("/srv/x"), "cd '/srv/x' 2>/dev/null || cd");
    }

    #[test]
    fn claude_resumes_on_the_server_when_the_transcript_is_there() {
        let mut s = spec(AgentKind::Claude);
        assert_eq!(agent_command(&s).unwrap(), "claude");
        s.agent_session_id = Some("abc-123".into());
        let c = agent_command(&s).unwrap();
        assert!(c.contains("projects/*/abc-123.jsonl") && c.contains("claude --resume abc-123") && c.contains("claude --session-id abc-123"));
        // A restore resumes the pane's own conversation, and still starts it when the server has no transcript.
        s.agent_session_id = None;
        s.resume = ResumeMode::Session { id: "abc-123".into() };
        let c = agent_command(&s).unwrap();
        assert!(c.contains("then claude --resume abc-123; else claude --session-id abc-123; fi"));
        s.resume = ResumeMode::Continue;
        s.args = vec!["--model".into(), "opus".into()];
        assert_eq!(agent_command(&s).unwrap(), "claude --continue '--model' 'opus'");
        s.resume = ResumeMode::Session { id: "x; rm -rf ~".into() };
        assert!(!agent_command(&s).unwrap().contains("rm -rf"), "ids are never spliced unquoted");
    }

    #[test]
    fn other_agents() {
        assert_eq!(agent_command(&spec(AgentKind::Codex)).unwrap(), "codex");
        assert!(agent_command(&spec(AgentKind::Powershell)).unwrap().contains("SHELL"));
        assert!(agent_command(&spec(AgentKind::Generic)).is_err());
        let mut g = spec(AgentKind::Generic);
        g.command = Some("npm run dev".into());
        g.args = vec!["--port".into(), "5173".into()];
        assert_eq!(agent_command(&g).unwrap(), "npm run dev '--port' '5173'");
    }

    #[test]
    fn script_attaches_or_starts_in_tmux() {
        let mut s = spec(AgentKind::Claude);
        s.env = vec![EnvVar { key: "FOO".into(), value: "a'b".into() }];
        let script = remote_script(&s, "~/code").unwrap();
        assert!(script.starts_with("cd ~/'code'"));
        assert!(script.contains(r"export FOO='a'\''b'"));
        assert!(script.contains("exec tmux new-session -A -s gk-1b2c3d4e 'claude'"));
        assert!(script.contains("command -v tmux"));
        s.env = vec![EnvVar { key: "BAD KEY".into(), value: String::new() }];
        assert!(remote_script(&s, "").is_err());
    }

    #[test]
    fn ssh_arguments() {
        let a = ssh_args(&host(), true, false).unwrap();
        assert_eq!(a.first().map(String::as_str), Some("-t"));
        assert!(a.windows(2).any(|w| w[0] == "-p" && w[1] == "2222"));
        assert!(a.windows(2).any(|w| w[0] == "-i" && w[1] == r"C:\Users\me\.ssh\oci key"));
        assert!(a.windows(2).any(|w| w[0] == "-l" && w[1] == "ubuntu"));
        assert_eq!(a.last().map(String::as_str), Some("203.0.113.7"));
        let b = ssh_args(&host(), false, true).unwrap();
        assert!(!b.contains(&"-t".to_string()) && b.contains(&"BatchMode=yes".to_string()));
        let mut bad = host();
        bad.host = "-oProxyCommand=calc".into();
        assert!(ssh_args(&bad, true, false).is_err(), "a host can never become an option");
        bad.host = "a b".into();
        assert!(ssh_args(&bad, true, false).is_err());
    }

    #[test]
    fn check_output() {
        let c = parse_check("GK_OK\nLinux aarch64\nHAS_tmux\nHAS_git\nMEM_20480\n");
        assert!(c.ok && c.tmux && c.git && !c.claude && !c.codex);
        assert_eq!(c.system.as_deref(), Some("Linux aarch64"));
        assert_eq!(c.mem_available_mib, Some(20480));
        assert!(!parse_check("Permission denied").ok);
    }
}
