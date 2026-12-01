//! Continue a Claude conversation on another account (the usage-limit toast's "Switch account", the
//! session menu's "Continue on account"). Each account is its own `CLAUDE_CONFIG_DIR`, and `claude
//! --resume <id>` only finds a conversation in its own folder, so the conversation's files are copied
//! across first:
//! - `projects/<project>/<id>.jsonl`, the transcript;
//! - `projects/<project>/<id>/`, subagent transcripts and tool results, when present;
//! - `file-history/<id>/`, the checkpoints Claude Code's rewind uses, when present.
//!
//! Copies only: the source account keeps its copy. Files are copied, never read. The pane is stopped
//! before the copy (frontend), so the transcript is not being written meanwhile. A destination file is
//! replaced: the source is the conversation's latest state.

use std::path::{Path, PathBuf};

use tauri::State;

use crate::state::AppCtx;
use crate::types::{AppError, AppResult};

fn valid_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 64 && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
}

/// The project folder (under `<root>/projects`) holding `<id>.jsonl`.
pub fn find_project(root: &Path, id: &str) -> Option<PathBuf> {
    let file = format!("{id}.jsonl");
    std::fs::read_dir(root.join("projects"))
        .ok()?
        .flatten()
        .filter(|e| e.file_type().map(|t| t.is_dir()).unwrap_or(false))
        .map(|e| e.path())
        .find(|p| p.join(&file).is_file())
}

fn copy_dir(from: &Path, to: &Path) -> std::io::Result<usize> {
    let mut n = 0;
    std::fs::create_dir_all(to)?;
    for e in std::fs::read_dir(from)?.flatten() {
        let ty = e.file_type()?;
        let dest = to.join(e.file_name());
        if ty.is_dir() {
            n += copy_dir(&e.path(), &dest)?;
        } else if ty.is_file() {
            std::fs::copy(e.path(), &dest)?;
            n += 1;
        }
    }
    Ok(n)
}

/// Copy conversation `id` from one config folder to another. Returns the number of files copied.
pub fn copy_conversation(from_root: &Path, to_root: &Path, id: &str) -> AppResult<usize> {
    if !valid_id(id) {
        return Err(AppError::Invalid("Invalid conversation id".into()));
    }
    if from_root == to_root {
        return Ok(0);
    }
    let project = find_project(from_root, id).ok_or_else(|| AppError::NotFound("This conversation has no transcript on the current account yet".into()))?;
    let name = project.file_name().ok_or_else(|| AppError::Invalid("Unexpected project folder".into()))?;
    let dest_project = to_root.join("projects").join(name);
    std::fs::create_dir_all(&dest_project)?;
    std::fs::copy(project.join(format!("{id}.jsonl")), dest_project.join(format!("{id}.jsonl")))?;
    let mut n = 1;
    let sub = project.join(id);
    if sub.is_dir() {
        n += copy_dir(&sub, &dest_project.join(id))?;
    }
    let history = from_root.join("file-history").join(id);
    if history.is_dir() {
        n += copy_dir(&history, &to_root.join("file-history").join(id))?;
    }
    Ok(n)
}

fn root_of(ctx: &AppCtx, profile_id: Option<&str>) -> AppResult<PathBuf> {
    let id = profile_id.map(str::trim).filter(|s| !s.is_empty()).unwrap_or("default");
    let p = ctx.profiles.get(id).ok_or_else(|| AppError::NotFound(format!("Unknown Claude account '{id}'")))?;
    crate::profiles::config_root(&p).ok_or_else(|| AppError::NotFound("The account's folder could not be resolved".into()))
}

#[tauri::command]
pub async fn claude_copy_conversation(
    ctx: State<'_, AppCtx>,
    from_profile: Option<String>,
    to_profile: Option<String>,
    conversation_id: String,
) -> AppResult<usize> {
    let from = root_of(&ctx, from_profile.as_deref())?;
    let to = root_of(&ctx, to_profile.as_deref())?;
    let n = tauri::async_runtime::spawn_blocking(move || copy_conversation(&from, &to, &conversation_id))
        .await
        .map_err(|e| AppError::Other(e.to_string()))??;
    tracing::info!(files = n, "copied a Claude conversation to another account");
    Ok(n)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn copies_transcript_subagents_and_history() {
        let base = std::env::temp_dir().join(format!("gk-acct-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let a = base.join("a");
        let b = base.join("b");
        let id = "1b2c3d4e-0000-4000-8000-000000000001";
        let proj = a.join("projects").join("D--work-app");
        std::fs::create_dir_all(proj.join(id).join("subagents")).unwrap();
        std::fs::write(proj.join(format!("{id}.jsonl")), "{}\n").unwrap();
        std::fs::write(proj.join(id).join("subagents").join("x.jsonl"), "{}\n").unwrap();
        std::fs::create_dir_all(a.join("file-history").join(id)).unwrap();
        std::fs::write(a.join("file-history").join(id).join("f@v1"), "x").unwrap();

        assert_eq!(copy_conversation(&a, &b, id).unwrap(), 3);
        let bp = b.join("projects").join("D--work-app");
        assert!(bp.join(format!("{id}.jsonl")).is_file());
        assert!(bp.join(id).join("subagents").join("x.jsonl").is_file());
        assert!(b.join("file-history").join(id).join("f@v1").is_file());
        assert!(proj.join(format!("{id}.jsonl")).is_file(), "the source keeps its copy");
        // Again: replaced, not duplicated.
        assert_eq!(copy_conversation(&a, &b, id).unwrap(), 3);
        assert!(copy_conversation(&a, &b, "../etc").is_err());
        assert!(copy_conversation(&a, &b, "1b2c3d4e-0000-4000-8000-00000000ffff").is_err());
        assert_eq!(copy_conversation(&a, &a, id).unwrap(), 0);
        std::fs::remove_dir_all(&base).unwrap();
    }
}
