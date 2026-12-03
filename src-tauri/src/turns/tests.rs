use super::*;

fn git_ok(dir: &Path, args: &[&str]) -> String {
    let out = std::process::Command::new("git").arg("-C").arg(dir).args(args).output().expect("git runs");
    assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn repo() -> (tempfile::TempDir, PathBuf) {
    let t = tempfile::tempdir().unwrap();
    let r = t.path().join("app");
    std::fs::create_dir_all(r.join("src")).unwrap();
    git_ok(&r, &["init", "-q", "-b", "main"]);
    git_ok(&r, &["config", "core.autocrlf", "false"]);
    git_ok(&r, &["config", "user.email", "a@b"]);
    git_ok(&r, &["config", "user.name", "a"]);
    std::fs::write(r.join(".gitignore"), "ignored.txt\n").unwrap();
    std::fs::write(r.join("src/keep.ts"), "keep\n").unwrap();
    std::fs::write(r.join("src/edit.ts"), "one\n").unwrap();
    std::fs::write(r.join("src/gone.ts"), "gone\n").unwrap();
    std::fs::write(r.join("crlf.txt"), b"a\r\nb\r\n").unwrap();
    std::fs::write(r.join("package.json"), r#"{"dependencies":{"react":"19"}}"#).unwrap();
    git_ok(&r, &["add", "."]);
    git_ok(&r, &["commit", "-qm", "one"]);
    (t, r)
}

#[test]
fn review_and_three_way_undo() {
    let (_t, r) = repo();
    // Before the turn: something staged, an ignored file, a big untracked file.
    std::fs::write(r.join("src/keep.ts"), "staged\n").unwrap();
    git_ok(&r, &["add", "src/keep.ts"]);
    std::fs::write(r.join("ignored.txt"), "mine").unwrap();
    std::fs::write(r.join("big.bin"), vec![7u8; (MAX_UNTRACKED_FILE + 10) as usize]).unwrap();
    let staged_before = git_ok(&r, &["diff", "--cached"]);

    let from = snapshot(&r).unwrap();
    assert_eq!(from.skipped, 1, "the big untracked file is left out");
    std::thread::sleep(Duration::from_millis(1100));

    // The turn: modify, create, delete, CRLF edit, a dependency and a key.
    std::fs::write(r.join("src/edit.ts"), "two\n").unwrap();
    std::fs::write(r.join("src/new.ts"), "const apiKey = \"q8Zk2LmN4pR7sT1vX9wY\";\n").unwrap();
    std::fs::remove_file(r.join("src/gone.ts")).unwrap();
    std::fs::write(r.join("crlf.txt"), b"a\r\nB\r\n").unwrap();
    std::fs::write(r.join("package.json"), r#"{"dependencies":{"react":"19","left-pad":"1"}}"#).unwrap();
    std::fs::write(r.join("src/later.ts"), "x\n").unwrap();
    let to = snapshot(&r).unwrap();

    let rev = review(&from, &to).unwrap();
    let mut paths: Vec<_> = rev.files.iter().map(|f| format!("{} {}", f.status, f.path)).collect();
    paths.sort();
    assert_eq!(paths, vec!["A src/later.ts", "A src/new.ts", "D src/gone.ts", "M crlf.txt", "M package.json", "M src/edit.ts"]);
    assert_eq!(rev.deps_added, vec!["left-pad (package.json)"]);
    assert_eq!(rev.secrets.len(), 1);
    assert_eq!((rev.secrets[0].path.as_str(), rev.secrets[0].line, rev.secrets[0].kind.as_str()), ("src/new.ts", 1, "assigned"));

    // After the turn the user edits one of its files: undo must leave that one alone.
    std::fs::write(r.join("src/later.ts"), "mine now\n").unwrap();

    let res = undo(&r, &from, &to).unwrap();
    assert_eq!(res.skipped, vec!["src/later.ts"]);
    assert!(res.failed.is_empty(), "{:?}", res.failed);
    assert_eq!((res.restored, res.removed), (4, 1));
    assert_eq!(std::fs::read_to_string(r.join("src/edit.ts")).unwrap(), "one\n");
    assert_eq!(std::fs::read_to_string(r.join("src/gone.ts")).unwrap(), "gone\n");
    assert!(!r.join("src/new.ts").exists());
    assert_eq!(std::fs::read(r.join("crlf.txt")).unwrap(), b"a\r\nb\r\n", "CRLF round-trips byte for byte");
    assert_eq!(std::fs::read_to_string(r.join("src/later.ts")).unwrap(), "mine now\n");
    assert_eq!(std::fs::read_to_string(r.join("ignored.txt")).unwrap(), "mine");
    assert!(r.join("big.bin").exists(), "never in a snapshot, never touched");
    assert_eq!(git_ok(&r, &["diff", "--cached"]), staged_before, "the real index is untouched");

    // The undo can be undone with its backup.
    let again = undo(&r, &res.backup, &snapshot(&r).unwrap());
    assert!(again.is_ok());
}

#[test]
fn undo_refuses_after_a_branch_switch() {
    let (_t, r) = repo();
    let from = snapshot(&r).unwrap();
    std::fs::write(r.join("src/edit.ts"), "two\n").unwrap();
    let to = snapshot(&r).unwrap();
    git_ok(&r, &["stash", "-q"]);
    git_ok(&r, &["checkout", "-qb", "other"]);
    assert!(matches!(undo(&r, &from, &to), Err(AppError::Conflict(_))));
}

#[test]
fn secret_kinds_and_placeholders() {
    assert_eq!(secret_kind("key = \"sk-ant-api03-abcdefghijklmnopqrstuvwx\""), Some("anthropic"));
    assert_eq!(secret_kind("AWS_ACCESS_KEY_ID=AKIAIOSFODNN7EXAMPLE"), Some("aws"));
    assert_eq!(secret_kind("-----BEGIN OPENSSH PRIVATE KEY-----"), Some("key"));
    assert_eq!(secret_kind("token: 'q8Zk2LmN4pR7sT1vX9wY'"), Some("assigned"));
    assert_eq!(secret_kind("apiKey: process.env.API_KEY_FOR_SERVICE"), None);
    assert_eq!(secret_kind("password = \"your-password-goes-here\""), None);
    assert_eq!(secret_kind("token = \"aaaaaaaaaaaaaaaaaaaa\""), None, "low variety: not a key");
    assert_eq!(secret_kind("integrity sha512-abcdefghijklmnopqrstuvwxyz0123456789"), None);
    assert_eq!(secret_kind("const id = '3f2504e0-4f89-11d3-9a0c-0305e82c3301'"), None);
}

#[test]
fn manifests() {
    assert_eq!(deps_of("pip", "Django>=4\n# x\nrequests[socks]==2\n-r base.txt\n"), ["django", "requests"].map(String::from).into());
    assert_eq!(deps_of("go", "module x\nrequire (\n\tgithub.com/a/b v1\n)\nrequire golang.org/x/y v2\n"), ["github.com/a/b", "golang.org/x/y"].map(String::from).into());
    assert_eq!(
        deps_of("cargo", "[package]\nname = \"x\"\n[dependencies]\nserde = \"1\"\n[dev-dependencies]\ntempfile = \"3\"\n[dependencies.tokio]\nversion = \"1\"\n"),
        ["serde", "tempfile", "tokio"].map(String::from).into()
    );
}

#[test]
fn crlf_round_trips_with_autocrlf() {
    let (_t, r) = repo();
    git_ok(&r, &["config", "core.autocrlf", "true"]);
    std::fs::write(r.join("win.txt"), b"x\r\ny\r\n").unwrap();
    git_ok(&r, &["add", "win.txt"]);
    git_ok(&r, &["commit", "-qm", "win"]);
    let before = std::fs::read(r.join("win.txt")).unwrap();
    let from = snapshot(&r).unwrap();
    std::fs::write(r.join("win.txt"), b"x\r\nchanged\r\n").unwrap();
    let to = snapshot(&r).unwrap();
    let res = undo(&r, &from, &to).unwrap();
    assert_eq!(res.restored, 1);
    assert_eq!(std::fs::read(r.join("win.txt")).unwrap(), before);
}

/// Manual: what one snapshot costs on a real folder. `GK_TURN_DIR=<repo> cargo test --lib -- --ignored turns::tests::snapshot_cost --nocapture`
#[test]
#[ignore]
fn snapshot_cost() {
    let dir = PathBuf::from(std::env::var("GK_TURN_DIR").expect("GK_TURN_DIR"));
    for i in 0..3 {
        let t = std::time::Instant::now();
        let s = snapshot(&dir).unwrap();
        eprintln!("snapshot {i}: {:?} (tree {}, skipped {})", t.elapsed(), &s.tree[..10], s.skipped);
    }
}

#[test]
fn works_in_a_linked_worktree() {
    let (t, r) = repo();
    let wt = t.path().join("wt");
    git_ok(&r, &["worktree", "add", "-q", "-b", "feat", &wt.to_string_lossy()]);
    let main = snapshot(&r).unwrap();
    let from = snapshot(&wt).unwrap();
    assert_eq!(main.common, from.common, "one repository");
    assert_ne!(main.root, from.root, "two checkouts");
    assert_eq!(from.branch.as_deref(), Some("feat"));
    std::fs::write(wt.join("src/edit.ts"), "worktree\n").unwrap();
    let to = snapshot(&wt).unwrap();
    let res = undo(&wt, &from, &to).unwrap();
    assert_eq!(res.restored, 1);
    assert_eq!(std::fs::read_to_string(wt.join("src/edit.ts")).unwrap(), "one\n");
    assert_eq!(std::fs::read_to_string(r.join("src/edit.ts")).unwrap(), "one\n", "the main checkout is not touched");
}

/// Manual: false positives of the secret check on a real diff. `git diff main -U0 > d.diff`, then
/// `GK_DIFF=d.diff cargo test --lib -- --ignored turns::tests::secret_scan_of_a_diff --nocapture`
#[test]
#[ignore]
fn secret_scan_of_a_diff() {
    let diff = std::fs::read_to_string(std::env::var("GK_DIFF").expect("GK_DIFF")).unwrap();
    let hits = scan_diff(&diff);
    eprintln!("lines: {}, hits: {}", diff.lines().count(), hits.len());
    for h in &hits {
        eprintln!("  {}:{} {}", h.path, h.line, h.kind);
    }
}
