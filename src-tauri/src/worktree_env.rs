//! New worktrees get the repository's local setup files. A worktree is a fresh checkout: files git
//! ignores, like `.env.local` or a Worker's `.dev.vars`, are not in it, so an agent's copy of the app
//! fails to start until someone copies them by hand.
//!
//! After `git worktree add`, the source folder's ignored, untracked files whose name starts with `.env`
//! or is `.dev.vars` are copied to the same place in the new worktree (Settings › Agents › "Copy .env
//! files into new worktrees", on by default). It stays light:
//! - one `git ls-files --others --ignored --exclude-standard --directory` call (ignored folders such as
//!   `node_modules` are listed as one entry, never walked);
//! - at most 50 files of at most 256 KiB each; existing files are never replaced;
//! - files are copied, never read or logged (only the count is).

use std::path::{Component, Path};

const MAX_FILES: usize = 50;
const MAX_BYTES: u64 = 256 * 1024;

/// Whether a repository-relative path (`/` separators) is a setup file to copy (pure).
pub fn wanted(rel: &str) -> bool {
    if rel.is_empty() || rel.ends_with('/') {
        return false;
    }
    let name = rel.rsplit('/').next().unwrap_or(rel);
    (name.starts_with(".env") && name != ".envrc") || name == ".dev.vars"
}

fn safe(rel: &Path) -> bool {
    rel.components().all(|c| matches!(c, Component::Normal(_)))
}

/// Copy the setup files of `source` into `dest`. Returns how many were copied.
pub fn copy_env_files(source: &Path, dest: &Path) -> usize {
    // From the repository root: ls-files paths are relative to where it runs, and the worktree mirrors the root.
    let Some(top) = crate::git::git_stdout(source, &["rev-parse", "--show-toplevel"]).map(|t| std::path::PathBuf::from(crate::git::win_path(&t))) else {
        return 0;
    };
    let source = top.as_path();
    let Some(out) = crate::git::git_stdout(source, &["ls-files", "--others", "--ignored", "--exclude-standard", "--directory", "-z"]) else {
        return 0;
    };
    let mut n = 0;
    for rel in out.split('\0').filter(|r| wanted(r)).take(MAX_FILES) {
        let rel = Path::new(rel);
        if !safe(rel) {
            continue;
        }
        let (from, to) = (source.join(rel), dest.join(rel));
        let small = std::fs::metadata(&from).is_ok_and(|m| m.is_file() && m.len() <= MAX_BYTES);
        if !small || to.exists() {
            continue;
        }
        if let Some(parent) = to.parent() {
            if std::fs::create_dir_all(parent).is_err() {
                continue;
            }
        }
        if std::fs::copy(&from, &to).is_ok() {
            n += 1;
        }
    }
    n
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn picks_env_files_only() {
        assert!(wanted(".env"));
        assert!(wanted(".env.local"));
        assert!(wanted("apps/web/.env.development.local"));
        assert!(wanted("worker/.dev.vars"));
        assert!(!wanted(".envrc"), "direnv runs code: not copied");
        assert!(!wanted("node_modules/"));
        assert!(!wanted("dist/app.js"));
        assert!(!wanted("config.env"));
    }

    #[test]
    fn copies_ignored_env_files_into_a_new_worktree() {
        let t = tempfile::tempdir().unwrap();
        let repo = t.path().join("repo");
        std::fs::create_dir_all(repo.join("apps/web")).unwrap();
        let git = |dir: &Path, args: &[&str]| {
            let ok = std::process::Command::new("git").arg("-C").arg(dir).args(args).output().map(|o| o.status.success()).unwrap_or(false);
            assert!(ok, "git {args:?}");
        };
        git(&repo, &["init", "-q"]);
        std::fs::write(repo.join(".gitignore"), ".env*\nnode_modules/\n").unwrap();
        std::fs::write(repo.join("README.md"), "x").unwrap();
        git(&repo, &["add", "."]);
        git(&repo, &["-c", "user.email=a@b", "-c", "user.name=a", "commit", "-qm", "one"]);
        std::fs::write(repo.join(".env.local"), "A=1").unwrap();
        std::fs::write(repo.join("apps/web/.env"), "B=2").unwrap();
        std::fs::create_dir_all(repo.join("node_modules/x")).unwrap();
        std::fs::write(repo.join("node_modules/x/.env"), "no").unwrap();
        let wt = t.path().join("wt");
        git(&repo, &["worktree", "add", "-q", "-b", "f", &wt.to_string_lossy()]);
        std::fs::write(wt.join(".env.local"), "KEEP").unwrap();

        // Started from a subfolder: paths still land at the same place in the worktree.
        assert_eq!(copy_env_files(&repo.join("apps"), &wt), 1, "apps/web/.env; .env.local exists already");
        assert_eq!(std::fs::read_to_string(wt.join("apps/web/.env")).unwrap(), "B=2");
        assert_eq!(std::fs::read_to_string(wt.join(".env.local")).unwrap(), "KEEP");
        assert!(!wt.join("node_modules").exists(), "ignored folders are not walked");
    }
}
