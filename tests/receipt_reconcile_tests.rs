//! Falsifiers for the tolerant receipt reconciliation (Fork B): verify
//! fails only when the measured free-space delta explains neither the freed
//! claim nor freed+snapshot-reclaimed, within tolerance. Unit cases pin the
//! law; CLI cases run the real binary against real receipt + sidecar files
//! (Chicago style — real files, real exit codes; no doubles).

use std::{
    fs,
    path::{Path as StdPath, PathBuf},
    process::Command,
};

use osx_clnr::domain::{
    affidavit_integration::{build_deletion_affidavit, serialize_receipt},
    plan::{DeletionPlan, PlanItem, PlanItemKind},
    receipt::{
        reconcile_delta, DeletionReceipt, DeletionResult, DeletionStatus, IssueType,
        PathObservation, ReconcileVerdict,
    },
};
use tempfile::TempDir;

fn run(home: &StdPath, args: &[&str]) -> (i32, String, String) {
    let out = Command::new(env!("CARGO_BIN_EXE_oclnr"))
        .env("HOME", home)
        .args(args)
        .output()
        .expect("failed to run oclnr binary");
    (
        out.status.code().expect("normal exit"),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

/// Seeds `dir/receipt.jsonocel` (one Deleted item claiming `freed` bytes),
/// its matching `receipt.affidavit.json` sidecar, and, when `sidecar`, the
/// matching `-snapshot-receipt.jsonocel` sidecar (one thin iteration:
/// free_bytes_before=before, after=after). Returns the receipt path.
fn seed(
    dir: &StdPath,
    freed: u64,
    receipt_before: u64,
    receipt_after: u64,
    sidecar_before: u64,
    sidecar_after: u64,
    sidecar: bool,
) -> std::path::PathBuf {
    let dir_s = dir.display().to_string();
    let body = format!(
        r#"{{"execution_record": {{"version": 1,
"plan_created_unix": 1700000000, "execution_started_unix": 1700000000,
"execution_completed_unix": 1700000100,
"results": [{{"path": "{dir_s}/victim.bin", "status": "deleted",
"bytes_freed": {freed}, "sha512_hash": null, "error": null,
"reversibility": "reversible", "retention_class": "stale_regenerable"}}],
"available_before": {receipt_before}, "available_after": {receipt_after}}}}}"#
    );
    let p = dir.join("receipt.jsonocel");
    fs::write(&p, &body).unwrap();
    let parsed: DeletionReceipt = serde_json::from_str(&body).unwrap();
    let sealed = build_deletion_affidavit(&parsed).unwrap();
    let affidavit_bytes = serialize_receipt(&sealed).unwrap();
    assert!(!affidavit_bytes.is_empty(), "sealed affidavit serialization must not be empty");
    fs::write(p.with_extension("affidavit.json"), affidavit_bytes).unwrap();
    if sidecar {
        let sc = format!(
            r#"{{"volume": "/", "requested_bytes": 0, "timestamp_unix": 1700000100,
"snapshots_before": [], "snapshots_after": [], "snapshots_thinned": [],
"iterations": [{{"iteration": 1, "snapshots_before_count": 1,
"snapshots_after_count": 0, "free_bytes_before": {sidecar_before},
"free_bytes_after": {sidecar_after}}}]}}"#
        );
        fs::write(dir.join("receipt-snapshot-receipt.jsonocel"), sc).unwrap();
    }
    p
}

// Positive: the delta witnesses the freed basis within tolerance.
#[test]
fn freed_basis_explained() {
    assert_eq!(
        reconcile_delta(10e9 as u64, 0, Some(100e9 as u64), Some(109.5e9 as u64), 0.10),
        ReconcileVerdict::Explained { basis: "freed".into() }
    );
}

// Positive: misses the freed basis but witnesses the combined
// freed+snapshot claim (tolerance applies to the combined claim).
#[test]
fn freed_plus_snapshot_explained() {
    assert_eq!(
        reconcile_delta(10e9 as u64, 10e9 as u64, Some(100e9 as u64), Some(118.5e9 as u64), 0.10),
        ReconcileVerdict::Explained { basis: "freed+snapshot".into() }
    );
}

// Refusal: the delta explains neither basis, so Unexplained is the only
// verdict that fails verify.
#[test]
fn unexplained_fails() {
    assert_eq!(
        reconcile_delta(10e9 as u64, 10e9 as u64, Some(100e9 as u64), Some(100.5e9 as u64), 0.10),
        ReconcileVerdict::Unexplained
    );
}

// Negative: missing volume samples never fail this gate (legacy receipts).
#[test]
fn missing_samples_not_applicable() {
    assert_eq!(
        reconcile_delta(10e9 as u64, 0, None, Some(109.5e9 as u64), 0.10),
        ReconcileVerdict::NotApplicable
    );
}

// Negative: zero claim means nothing to reconcile.
#[test]
fn zero_claim_explained() {
    assert_eq!(
        reconcile_delta(0, 0, Some(100e9 as u64), Some(100e9 as u64), 0.10),
        ReconcileVerdict::Explained { basis: "nothing-claimed".into() }
    );
}

// Negative: tolerance outside [0,1] clamps (delta 0 with tol 5.0 explains).
#[test]
fn tolerance_clamped() {
    assert_eq!(
        reconcile_delta(10e9 as u64, 0, Some(100e9 as u64), Some(100e9 as u64), 5.0),
        ReconcileVerdict::Explained { basis: "freed".into() }
    );
}

// CLI Positive: samples + sidecar witnessing the combined claim: verify
// prints the accounting line naming the basis and exits 0.
#[test]
fn cli_explained_via_sidecar() {
    let home = TempDir::new().unwrap();
    let dir = home.path().join("work");
    fs::create_dir_all(&dir).unwrap();
    let p =
        seed(&dir, 10e9 as u64, 100e9 as u64, 138.5e9 as u64, 100e9 as u64, 128.5e9 as u64, true);
    let (code, stdout, stderr) =
        run(home.path(), &["receipt", "verify", "--receipt", p.to_str().unwrap()]);
    assert_eq!(code, 0, "explained delta passes: {stdout} {stderr}");
    assert!(stdout.contains("Reconciled"), "accounting line printed: {stdout}");
    assert!(stdout.contains("freed+snapshot"), "combined basis named: {stdout}");
}

// CLI Refusal: the delta explains neither basis: verify bails (nonzero).
#[test]
fn cli_unexplained_fails_verify() {
    let home = TempDir::new().unwrap();
    let dir = home.path().join("work");
    fs::create_dir_all(&dir).unwrap();
    let p = seed(&dir, 10e9 as u64, 100e9 as u64, 106e9 as u64, 100e9 as u64, 128.5e9 as u64, true);
    let (code, stdout, stderr) =
        run(home.path(), &["receipt", "verify", "--receipt", p.to_str().unwrap()]);
    assert_ne!(code, 0, "unexplained delta fails verify: {stdout} {stderr}");
    assert!(
        stdout.contains("Unexplained") || stderr.contains("Unexplained"),
        "refusal named in output: {stdout} {stderr}"
    );
}

// CLI Negative: no sidecar beside the receipt keeps the legacy behavior:
// no accounting line, and an explained delta passes.
#[test]
fn cli_no_sidecar_legacy_pass() {
    let home = TempDir::new().unwrap();
    let dir = home.path().join("work");
    fs::create_dir_all(&dir).unwrap();
    let p = seed(&dir, 10e9 as u64, 100e9 as u64, 109.5e9 as u64, 0, 0, false);
    let (code, stdout, stderr) =
        run(home.path(), &["receipt", "verify", "--receipt", p.to_str().unwrap()]);
    assert_eq!(code, 0, "legacy pass: {stdout} {stderr}");
    assert!(!stdout.contains("Reconciled"), "no line without a sidecar: {stdout}");
}

// CLI Negative: missing `.affidavit.json` sidecar must fail verify even when
// the receipt's own disk state and free-space delta are otherwise valid.
#[test]
fn verify_rejects_missing_affidavit_sidecar() {
    let home = TempDir::new().unwrap();
    let dir = home.path().join("work");
    fs::create_dir_all(&dir).unwrap();
    let p = seed(&dir, 10e9 as u64, 100e9 as u64, 109.5e9 as u64, 0, 0, false);
    fs::remove_file(p.with_extension("affidavit.json")).unwrap();
    let (code, stdout, stderr) =
        run(home.path(), &["receipt", "verify", "--receipt", p.to_str().unwrap()]);
    assert_ne!(code, 0, "missing affidavit sidecar must fail verify: {stdout} {stderr}");
}

// Regression: equal-length multiset skew ([A, A, B] in plan vs [A, B, B] in
// receipt) must fail verification and report both MissingPlanItem(A) and
// ExtraReceiptItem(B) instead of passing a naive membership check.
#[test]
fn verify_with_context_catches_equal_length_multiset_skew() {
    let path_a = PathBuf::from("/tmp/proj-a/target");
    let path_b = PathBuf::from("/tmp/proj-b/target");

    let mk_item = |path: &PathBuf| PlanItem {
        path: path.clone(),
        kind: PlanItemKind::Dir,
        reason: "stale rust target".to_string(),
        bytes: 0,
        reversibility: Default::default(),
        retention_class: Default::default(),
    };
    let mk_result = |path: &PathBuf| DeletionResult {
        path: path.clone(),
        status: DeletionStatus::Deleted,
        error: None,
        sha512_hash: None,
        bytes_freed: 0,
        reversibility: Default::default(),
        retention_class: Default::default(),
    };

    let plan = DeletionPlan::new(
        vec![PathBuf::from("/tmp")],
        false,
        false,
        vec![mk_item(&path_a), mk_item(&path_a), mk_item(&path_b)],
        vec![],
    );
    let receipt = DeletionReceipt::new(
        plan.created_unix,
        plan.created_unix,
        plan.created_unix + 5,
        vec![mk_result(&path_a), mk_result(&path_b), mk_result(&path_b)],
        None,
        None,
    );

    let report = receipt.verify_with_context(Some(&plan), &|_| PathObservation::Absent, false);
    assert!(!report.is_consistent, "multiset skew [A, A, B] vs [A, B, B] must be inconsistent");

    let observed_issues: Vec<(IssueType, &StdPath)> =
        report.issues.iter().map(|i| (i.issue_type, i.path.as_path())).collect();
    assert!(
        observed_issues.contains(&(IssueType::MissingPlanItem, path_a.as_path())),
        "expected MissingPlanItem for {path_a:?}, got {observed_issues:?}"
    );
    assert!(
        observed_issues.contains(&(IssueType::ExtraReceiptItem, path_b.as_path())),
        "expected ExtraReceiptItem for {path_b:?}, got {observed_issues:?}"
    );
    assert!(
        observed_issues
            .iter()
            .all(|(t, _)| matches!(t, IssueType::MissingPlanItem | IssueType::ExtraReceiptItem)),
        "unexpected non-multiset issues: {observed_issues:?}"
    );
}
