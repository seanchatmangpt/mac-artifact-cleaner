//! CLI-level falsifiers for the gated disk tick (`autoclean run --gate
//! drift`), run against the real binary with `HOME` isolated to a tempdir.
//! The min-stale floor keeps every test on a NOOP/observe path — the gated
//! pipeline never reaches approve/execute here, so no test can delete
//! anything or release the operator's real Time Machine snapshots (the
//! full-pipeline execute path is exercised by the post-gate e2e on the real
//! machine, not by these tests).
//!
//! Ledger (`$HOME/.oclnr/tick-ledger.jsonl`) + on-disk file state are the
//! observables (Chicago style; no-sleep law: process exit + JSONL are the
//! checkable facts).

use std::{
    fs,
    path::Path,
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
        .env("OCLNR_APPROVAL_SECRET", "test-secret")
        .args(args)
        .output()
        .expect("failed to run oclnr binary");
    (
        out.status.code().expect("oclnr exited via signal, not a normal exit"),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

/// Backdates every file and directory under `path` (children first, then the
/// dir itself) so `--verify-file-age` sees a provably stale tree.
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

/// Seeds `<root>/<base>/proj/target/dummy.rlib` (4096 B) with a provably
/// stale tree (Cargo.toml + src/main.rs so the scanner nominates it).
fn seed_target(root: &Path, base: &str) -> std::path::PathBuf {
    let target = root.join(base).join("proj/target");
    fs::create_dir_all(&target).unwrap();
    fs::write(
        root.join(base).join("proj/Cargo.toml"),
        "[package]\nname = \"x\"\nversion = \"0.1.0\"\n",
    )
    .unwrap();
    fs::create_dir_all(root.join(base).join("proj/src")).unwrap();
    fs::write(root.join(base).join("proj/src/main.rs"), "fn main() {}\n").unwrap();
    fs::write(target.join("dummy.rlib"), vec![0u8; 4096]).unwrap();
    backdate_tree(&root.join(base), Duration::from_secs(3 * 86_400));
    target
}

/// Reads the (single-line) tick ledger; panics with context when absent.
fn ledger(home: &Path) -> serde_json::Value {
    let path = home.join(".oclnr/tick-ledger.jsonl");
    let body = fs::read_to_string(&path).expect("tick ledger exists after gated run");
    let line = body.lines().last().expect("ledger has at least one line");
    serde_json::from_str(line).expect("ledger line is valid JSON")
}

/// Huge min-stale floor: the tick observes (drift sample appended), then
/// no-ops below the floor — nothing is deleted, the target is intact, and the
/// ledger lands one standing=noop line.
#[test]
fn huge_min_stale_noops_and_target_intact() {
    let home = TempDir::new().unwrap();
    let target = seed_target(home.path(), "proj");
    let (code, stdout, stderr) = run(
        home.path(),
        &["autoclean", "run", "--gate", "drift", "--min-stale-gb", "1000", "--yes"],
    );
    assert_eq!(code, 0, "NOOP exit stays launchd-safe: {stdout} {stderr}");
    assert!(stdout.contains("tick NOOP"), "noop line printed: {stdout}");
    // The tick's baseline sample landed in the isolated home's series.
    let samples = fs::read_to_string(home.path().join(".oclnr/drift/samples.jsonl"))
        .expect("drift sample appended even on NOOP");
    assert!(samples.contains("\"note\":\"tick\""), "tick baseline recorded: {samples}");
    let rec = ledger(home.path());
    assert_eq!(rec["standing"], "noop");
    assert!(rec["stale_bytes"].as_u64().unwrap() < rec["min_stale_bytes"].as_u64().unwrap());
    assert!(target.exists(), "target untouched on the NOOP path");
    // Plan path is recorded so the skipped plan stays reviewable.
    let plan_path = rec["plan_path"].as_str().expect("plan_path recorded");
    assert!(Path::new(plan_path).exists(), "recorded plan file exists: {plan_path}");
}

/// Seeded drifting series (8 flat samples 50 GiB above real free space; the
/// tick's own sample lands far below the I-chart LCL): the tick escalates —
/// `escalated: true`, a signal label, and the cap tightened below the
/// configured cap — recorded in the ledger even though the run then no-ops on
/// the min-stale floor.
#[test]
fn drift_signal_escalates_and_tightens_cap() {
    let home = TempDir::new().unwrap();
    let _target = seed_target(home.path(), "proj");
    // Real current free space anchors the seeded series deterministically.
    let v = osx_clnr::integration::fs::volume_space(Path::new("/")).unwrap();
    let high = v.available + 50 * 1024 * 1024 * 1024;
    let now = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).unwrap().as_secs() as i64;
    let mut lines = Vec::new();
    for i in 0..8 {
        let s = serde_json::json!({
            "ts_unix": now - (8 - i) * 3600,
            "available_bytes": high,
            "mount": "/",
        });
        lines.push(s.to_string());
    }
    let dir = home.path().join(".oclnr/drift");
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("samples.jsonl"), lines.join("\n") + "\n").unwrap();

    let (code, stdout, stderr) = run(
        home.path(),
        &["autoclean", "run", "--gate", "drift", "--min-stale-gb", "1000", "--yes"],
    );
    assert_eq!(code, 0, "escalated NOOP stays launchd-safe: {stdout} {stderr}");
    assert!(stdout.contains("tick escalated"), "escalation printed: {stdout}");
    let rec = ledger(home.path());
    assert_eq!(rec["escalated"], true);
    assert!(
        rec["signals"].as_array().is_some_and(|s| !s.is_empty()),
        "signal labels recorded: {rec}"
    );
    let tightened = rec["cap_tightened_gb"].as_f64().expect("cap tightened present");
    assert!(
        tightened > 0.0 && tightened < rec["max_reclaim_gb"].as_f64().unwrap(),
        "tightened cap below configured cap: {rec}"
    );
    assert_eq!(rec["standing"], "noop", "min-stale floor still no-ops after escalation");
}

/// The retention fence holds inside a gated run: a stale target under
/// `fmam/` (protected-never, N09-class path) is dropped by the tick's
/// retention filter and printed as deferred, while an eligible sibling
/// remains planned — and neither path is touched (the floor no-ops the run).
#[test]
fn retention_fence_holds_in_gated_run() {
    let home = TempDir::new().unwrap();
    let fmam_target = seed_target(home.path(), "fmam");
    let sibling = seed_target(home.path(), "regular");
    let (code, stdout, stderr) = run(
        home.path(),
        &["autoclean", "run", "--gate", "drift", "--min-stale-gb", "1000", "--yes"],
    );
    assert_eq!(code, 0, "fence keeps the run launchd-safe: {stdout} {stderr}");
    assert!(
        stdout.contains("retention-fenced") && stdout.contains("fmam"),
        "fence dropped the fmam item with a printed reason: {stdout}"
    );
    assert!(
        !stdout.contains("regular/proj/target"),
        "eligible sibling is NOT retention-fenced: {stdout}"
    );
    assert!(fmam_target.exists(), "protected path untouched");
    assert!(sibling.exists(), "eligible sibling untouched (floor NOOP)");
    let rec = ledger(home.path());
    assert_eq!(rec["standing"], "noop");
    assert!(
        rec["deferred_items"].as_u64().unwrap() >= 1,
        "fence deferral counted in the ledger: {rec}"
    );
}
