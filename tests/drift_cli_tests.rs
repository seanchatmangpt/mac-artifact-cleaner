//! CLI-level falsifiers for the `drift` noun: the exit-code contract and the
//! full evidence chain, run against the real binary (`CARGO_BIN_EXE_oclnr`)
//! with `HOME` isolated to a per-test tempdir so nothing here touches the
//! operator's `~/.oclnr/drift` series. Command-level env vars are per-child,
//! so there is no shared-state mutation in the test process (no-sleep law:
//! every assertion is on real process output / real file state).

use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
};

use tempfile::TempDir;

/// Runs the real binary with `HOME` pointed at `home`; returns
/// (exit code, stdout, stderr).
fn run(home: &Path, args: &[&str]) -> (i32, String, String) {
    let out = Command::new(env!("CARGO_BIN_EXE_oclnr"))
        .env("HOME", home)
        .args(args)
        .output()
        .expect("failed to run oclnr binary");
    (
        out.status.code().expect("oclnr exited via signal, not a normal exit"),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

/// The drift store dir under the isolated home.
fn drift_dir(home: &Path) -> PathBuf {
    home.join(".oclnr").join("drift")
}

/// Seeds `~/.oclnr/drift/samples.jsonl` with `gib` GiB values on mount `/`.
/// The file is the interface under test; raw JSONL keeps the test decoupled
/// from the Rust types.
fn seed(home: &Path, gib: &[u64]) {
    let dir = drift_dir(home);
    fs::create_dir_all(&dir).unwrap();
    let mut body = String::new();
    for (i, g) in gib.iter().enumerate() {
        body.push_str(&format!(
            "{{\"ts_unix\":{},\"available_bytes\":{},\"mount\":\"/\"}}\n",
            1_766_000_000 + i as i64,
            g * 1024 * 1024 * 1024
        ));
    }
    fs::write(dir.join("samples.jsonl"), body).unwrap();
}

/// Empty series: exit 0 with the young-series notice — never an error, the
/// series is young and must keep recording.
#[test]
fn empty_series_check_exits_zero_with_notice() {
    let tmp = TempDir::new().unwrap();
    let (code, stdout, _stderr) = run(tmp.path(), &["drift", "check"]);
    assert_eq!(code, 0);
    assert!(stdout.contains("No drift signal"), "stdout: {stdout}");
    assert!(stdout.contains("sample(s)"), "stdout: {stdout}");
}

/// 8 alternating in-control samples: exit 0, "in control" verdict.
#[test]
fn in_control_series_exits_zero() {
    let tmp = TempDir::new().unwrap();
    seed(tmp.path(), &[100, 101, 100, 101, 100, 101, 100, 101]);
    let (code, stdout, _stderr) = run(tmp.path(), &["drift", "check"]);
    assert_eq!(code, 0);
    assert!(stdout.contains("in control"), "stdout: {stdout}");
}

/// A 40 GiB-class drop after an in-control baseline: exit 2 and stderr names
/// the fired rule — the launchd-gateable contract.
#[test]
fn drift_signal_exits_two_and_names_rule() {
    let tmp = TempDir::new().unwrap();
    seed(tmp.path(), &[100, 101, 100, 101, 100, 101, 100, 101, 40]);
    let (code, _stdout, stderr) = run(tmp.path(), &["drift", "check"]);
    assert_eq!(code, 2);
    assert!(stderr.contains("DRIFT SIGNAL"), "stderr: {stderr}");
    assert!(stderr.contains("beyond-3-sigma"), "stderr: {stderr}");
}

/// `drift record` appends to the series AND writes the full evidence set
/// (OCEL + sealed affidavit + R-projection) into the drift dir.
#[test]
fn record_writes_series_and_full_evidence_set() {
    let tmp = TempDir::new().unwrap();
    let mount = tmp.path().join("vol");
    fs::create_dir_all(&mount).unwrap();
    let mount_str = mount.to_str().unwrap();

    let (code, stdout, stderr) =
        run(tmp.path(), &["drift", "record", "--mount", mount_str, "--note", "cli falsifier"]);
    assert_eq!(code, 0, "stderr: {stderr}");

    // Series state: exactly one line, parsed, correct mount.
    let samples_path = drift_dir(tmp.path()).join("samples.jsonl");
    let text = fs::read_to_string(&samples_path).unwrap();
    let line: serde_json::Value = text
        .lines()
        .next()
        .expect("samples.jsonl must hold one line")
        .parse()
        .expect("sample line must parse as JSON");
    assert_eq!(line["mount"].as_str(), Some(mount_str));

    // Evidence trio: one jsonocel + its .affidavit.json + .r.json siblings.
    let entries: Vec<PathBuf> = fs::read_dir(drift_dir(tmp.path()))
        .unwrap()
        .filter_map(|e| e.ok().map(|e| e.path()))
        .collect();
    let ocel: Vec<&PathBuf> =
        entries.iter().filter(|p| p.extension().is_some_and(|e| e == "jsonocel")).collect();
    let [native] = ocel.as_slice() else {
        panic!("expected exactly one jsonocel file, found {}", ocel.len());
    };
    // Structural: the OCEL filename must carry the record stem, not just be
    // the only jsonocel in the dir.
    let name = native.file_name().unwrap().to_string_lossy();
    assert!(name.ends_with("-drift-record.jsonocel"), "name: {name}");
    assert!(native.with_extension("affidavit.json").is_file());
    assert!(native.with_extension("r.json").is_file());
    assert!(stdout.contains("ACCEPTED"), "seal must be accepted: {stdout}");
    assert!(stdout.contains("series now 1 sample"), "stdout: {stdout}");
}

/// `drift history` prints the stored series and the computed I-MR limits.
#[test]
fn history_prints_series_and_limits() {
    let tmp = TempDir::new().unwrap();
    seed(tmp.path(), &[100, 101]);
    let (code, stdout, _stderr) = run(tmp.path(), &["drift", "history"]);
    assert_eq!(code, 0);
    assert!(stdout.contains("Drift series for /: 2 sample(s)"), "stdout: {stdout}");
    assert!(stdout.contains("I-MR limits"), "stdout: {stdout}");
    assert!(stdout.contains("available"), "stdout: {stdout}");
}
