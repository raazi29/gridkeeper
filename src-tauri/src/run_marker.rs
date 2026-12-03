//! Did the previous run end cleanly? A marker file is written when the app starts and removed on a normal
//! quit (`AppCtx::shutdown`). Finding it at startup means the last run ended without that: a crash, a
//! hang that Windows or the user killed, power loss, or a shutdown that killed the app. The frontend then
//! continues the agents that were working at that moment (`actions/autoContinue.ts`).

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

static PREVIOUS_UNCLEAN: OnceLock<bool> = OnceLock::new();
static MARKER: OnceLock<PathBuf> = OnceLock::new();

const FILE: &str = "running.marker";

/// Record this run (once). Returns whether the previous run ended uncleanly.
pub fn begin(data_dir: &Path) -> bool {
    let path = data_dir.join(FILE);
    let unclean = mark(&path);
    let _ = PREVIOUS_UNCLEAN.set(unclean);
    let _ = MARKER.set(path);
    if unclean {
        tracing::warn!("the previous run did not end normally (crash, kill or power loss)");
    }
    unclean
}

/// Whether `path` was left by an earlier run, then (re)write it for this one.
fn mark(path: &Path) -> bool {
    let unclean = path.exists();
    if let Err(e) = std::fs::write(path, std::process::id().to_string()) {
        tracing::warn!(error = %e, "could not write the run marker");
    }
    unclean
}

/// A normal quit: the next start is not a recovery.
pub fn end() {
    if let Some(p) = MARKER.get() {
        let _ = std::fs::remove_file(p);
    }
}

pub fn previous_run_unclean() -> bool {
    PREVIOUS_UNCLEAN.get().copied().unwrap_or(false)
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_marker_left_behind_means_an_unclean_exit() {
        let dir = std::env::temp_dir().join(format!("gk-run-marker-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join(super::FILE);
        let _ = std::fs::remove_file(&p);
        assert!(!super::mark(&p), "first run: clean");
        assert!(super::mark(&p), "the marker survived: the run before did not quit normally");
        std::fs::remove_file(&p).unwrap(); // what a normal quit does
        assert!(!super::mark(&p));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
