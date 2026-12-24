//! CLI-level falsifiers for `plan build --verify-file-age` (WI 2): the
//! dir-level `--ignore-recent-hours` gate cannot see a fresh file inside an
//! old tree; the opt-in file-level gate drops any File/Dir item whose newest
//! inner mtime sits inside the recent window (None = unprovable → dropped,
//! fail-closed). Run against the real binary with `HOME` isolated to a
//! tempdir so nothing touches the operator's home or repo state.

use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
    time::{Duration, SystemTime},
};

use tempfile::TempDir;

/// Runs the real binary with `HOME` pointed at `home`; returns
/// (exit code, stdout, stderr).
fn run(home: &Path, args: &[&str]) -> (i32, String, String) {
    let out = Command::new(env!("CARGO_BIN_EXE_oclnr"))
        .env("HOME", home)
        .env("OCLNR_TMP_ROOTS", home.join("tmp-roots"))
        .args(args)
        .output()
        .expect("failed to run oclnr binary");
    (
        out.status.code().expect("oclnr exited via signal, not a normal exit"),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

/// Parses the written plan file and returns the item paths.
fn plan_paths(plan_file: &Path) -> Vec<String> {
    let v: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(plan_file).unwrap()).unwrap();
    v["items"].as_array().unwrap().iter().map(|i| i["path"].as_str().unwrap().to_string()).collect()
}

/// Fresh target (files touched now): without the flag it is nominated
/// (proves the candidate reaches sizing), with the flag it is dropped with
/// a printed reason naming the newest mtime — the opt-in contract.
#[test]
fn fresh_target_dropped_when_flag_set_and_kept_without_flag() {
    let tmp = TempDir::new().unwrap();
    let home = TempDir::new().unwrap();
    let _target = seed_target(tmp.path(), None);
    let plan_file = tmp.path().join("plan.json");

    let (code, _stdout, _stderr) = run(
        home.path(),
        &[
            "plan",
            "build",
            "--root",
            tmp.path().to_str().unwrap(),
            "--ignore-recent-hours",
            "48",
            "--no-tmp-dirs",
            "--output",
            plan_file.to_str().unwrap(),
        ],
    );
    assert_eq!(code, 0, "baseline build succeeds: {}", _stderr);
    let paths = plan_paths(&plan_file);
    assert!(
        paths.iter().any(|p| p.ends_with("proj/target")),
        "without the flag the fresh target IS nominated: {paths:?}"
    );

    let plan_file2 = tmp.path().join("plan2.json");
    let (code2, stdout2, _stderr2) = run(
        home.path(),
        &[
            "plan",
            "build",
            "--root",
            tmp.path().to_str().unwrap(),
            "--ignore-recent-hours",
            "48",
            "--no-tmp-dirs",
            "--verify-file-age",
            "--output",
            plan_file2.to_str().unwrap(),
        ],
    );
    assert_eq!(code2, 0);
    let paths2 = plan_paths(&plan_file2);
    assert!(
        !paths2.iter().any(|p| p.ends_with("proj/target")),
        "with --verify-file-age the fresh target is dropped: {paths2:?}"
    );
    assert!(
        stdout2.contains("dropped:") && stdout2.contains("newest file modified"),
        "drop reason printed with the mtime evidence: {stdout2}"
    );
}

/// Stale target (file backdated 3 days): even with the flag it stays in the
/// plan — the gate drops only items that cannot prove staleness.
#[test]
fn stale_target_kept_when_flag_set() {
    let tmp = TempDir::new().unwrap();
    let home = TempDir::new().unwrap();
    let _target = seed_target(tmp.path(), Some(Duration::from_secs(3 * 86_400)));
    let plan_file = tmp.path().join("plan.json");
    let (code, _stdout, stderr) = run(
        home.path(),
        &[
            "plan",
            "build",
            "--root",
            tmp.path().to_str().unwrap(),
            "--ignore-recent-hours",
            "48",
            "--no-tmp-dirs",
            "--verify-file-age",
            "--output",
            plan_file.to_str().unwrap(),
        ],
    );
    assert_eq!(code, 0, "stale build succeeds: {stderr}");
    let paths = plan_paths(&plan_file);
    assert!(
        paths.iter().any(|p| p.ends_with("proj/target")),
        "stale target stays nominated under the file-level gate: {paths:?}"
    );
}

/// Unprovable freshness fails closed: an unreadable subtree (chmod 000) — the
/// walk cannot prove staleness, so the item is dropped with the
/// unprovable-freshness reason rather than silently kept.
#[test]
fn unprovable_mtimes_fail_closed() {
    let tmp = TempDir::new().unwrap();
    let home = TempDir::new().unwrap();
    let target = seed_target(tmp.path(), Some(Duration::from_secs(3 * 86_400)));
    // Make the inner dir unreadable so newest_mtime_recursive hits an
    // unreadable entry and returns None (unprovable → dropped).
    let sub = target.join("locked");
    fs::create_dir_all(&sub).unwrap();
    fs::write(sub.join("f.bin"), vec![0u8; 512]).unwrap();
    // Backdate the locked subtree too, so the walk actually descends into it
    // (a fresh dir mtime would short-circuit the probe before the unreadable
    // entry is ever reached) and the only remaining answer is "unprovable".
    backdate_tree(&sub, Duration::from_secs(3 * 86_400));
    // create_dir_all above added an entry to `target/`, bumping the parent
    // dir's own mtime to now — re-backdate it so the probe descends past the
    // root into the locked subtree instead of short-circuiting fresh.
    let old = SystemTime::now() - Duration::from_secs(3 * 86_400);
    let parent = fs::File::open(&target).unwrap();
    parent.set_times(std::fs::FileTimes::new().set_modified(old)).unwrap();
    let mut perms = fs::metadata(&sub).unwrap().permissions();
    use std::os::unix::fs::PermissionsExt as _;
    perms.set_mode(0o000);
    fs::set_permissions(&sub, perms).unwrap();
    // Restore permissions before the TempDir drop so cleanup can recurse.
    struct Restorer(PathBuf);
    impl Drop for Restorer {
        fn drop(&mut self) {
            if let Ok(m) = fs::metadata(&self.0) {
                let mut p = m.permissions();
                use std::os::unix::fs::PermissionsExt as _;
                p.set_mode(0o755);
                let _ = fs::set_permissions(&self.0, p);
            }
        }
    }
    let _restore = Restorer(sub.clone());
    let plan_file = tmp.path().join("plan.json");
    let (code, stdout, _stderr) = run(
        home.path(),
        &[
            "plan",
            "build",
            "--root",
            tmp.path().to_str().unwrap(),
            "--ignore-recent-hours",
            "48",
            "--no-tmp-dirs",
            "--verify-file-age",
            "--output",
            plan_file.to_str().unwrap(),
        ],
    );
    assert_eq!(code, 0);
    let paths = plan_paths(&plan_file);
    assert!(
        !paths.iter().any(|p| p.ends_with("proj/target")),
        "unprovable target dropped fail-closed: {paths:?}"
    );
    assert!(
        stdout.contains("unprovable"),
        "unprovable-freshness reason printed; stdout was: {stdout}"
    );
}
/// Seeds `<root>/proj/target/dummy.rlib` (4096 B) with mtime `ago` ago.
fn seed_target(root: &Path, ago: Option<Duration>) -> std::path::PathBuf {
    let target = root.join("proj/target");
    fs::create_dir_all(&target).unwrap();
    fs::write(root.join("proj/Cargo.toml"), "[package]\nname = \"x\"\nversion = \"0.1.0\"\n")
        .unwrap();
    fs::create_dir_all(root.join("proj/src")).unwrap();
    fs::write(root.join("proj/src/main.rs"), "fn main() {}\n").unwrap();
    let blob = target.join("dummy.rlib");
    fs::write(&blob, vec![0u8; 4096]).unwrap();
    if let Some(d) = ago {
        backdate_tree(&target, d);
    }
    target
}

/// Backdates every file and directory under `path` (children first, then the
/// dir itself, so parent mtimes end up older than every child — the shape a
/// real 3-day-old build tree has).
fn backdate_tree(path: &Path, ago: Duration) {
    let old = SystemTime::now() - ago;
    for entry in fs::read_dir(path).unwrap() {
        let p = entry.unwrap().path();
        if p.is_dir() {
            backdate_tree(&p, ago);
        } else {
            let f = fs::OpenOptions::new().append(true).open(&p).unwrap();
            f.set_times(std::fs::FileTimes::new().set_modified(old)).unwrap();
        }
    }
    let dir = fs::File::open(path).unwrap();
    dir.set_times(std::fs::FileTimes::new().set_modified(old)).unwrap();
}
