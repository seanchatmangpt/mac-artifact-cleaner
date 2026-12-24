//! CLI-level regression tests for the retention fence (`--acknowledge-retention`)
//! and retention_class threading through delete → receipt.
//!
//! Law under test: a plan holding HumanDecision/ProtectedNever items is not
//! signable without an explicit acknowledgement (the retention fence-default
//! is ProtectedNever, so a hand-written or old plan whose items lack a class
//! is fenced, not silently deletable), and every executed item's retention
//! class survives into the receipt — the permanent audit record — rather
//! than living only on the (possibly since-deleted) plan file.

use std::{fs, path::PathBuf, process::Command};

use osx_clnr::domain::{
    dcm::Reversibility,
    delete::require_plan_approved,
    plan::DeletionPlan,
    receipt::{DeletionReceipt, DeletionStatus},
    retention::RetentionClass,
};

const TEST_SECRET: &str = "retention-fence-test-secret-does-not-leave-this-process";

fn oclnr_cmd() -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_oclnr"));
    cmd.env("OCLNR_APPROVAL_SECRET", TEST_SECRET);
    cmd
}

/// Hand-written minimal plan JSON (bypassing `plan build`'s real filesystem
/// scan, which these tests don't need) so each test starts from a known
/// retention state. Old-plans fail-closed back-compat is covered separately
/// by the serde-default falsifiers in `domain/retention.rs`.
fn write_plan(path: &PathBuf, items_json: &str) {
    let plan = format!(
        r#"{{
  "version": 1,
  "created_unix": 1700000000,
  "roots": ["/tmp/retention-fence-cli-test"],
  "deps": false,
  "aggressive": false,
  "tool_roots": [],
  "items": [{items_json}],
  "exclusions": [],
  "approval": null
}}"#
    );
    fs::write(path, plan).expect("write test plan");
}

fn item_json(path: &str, retention_class: &str) -> String {
    format!(
        r#"{{ "path": "{path}", "kind": "dir", "reason": "rust target", "bytes": 4096, "reversibility": "reversible", "retention_class": "{retention_class}" }}"#
    )
}

#[test]
fn approve_refuses_fenced_classes_without_ack_and_leaves_plan_unsigned() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let plan_path = tmp.path().join("plan.json");
    write_plan(
        &plan_path,
        &item_json("/tmp/retention-fence-cli-test/archive.d", "protected_never"),
    );

    let refused = oclnr_cmd()
        .args([
            "plan",
            "approve",
            "--plan",
            plan_path.to_str().unwrap(),
            "--reason",
            "test",
            "--yes",
        ])
        .output()
        .expect("run oclnr plan approve");
    assert!(
        !refused.status.success(),
        "approving a plan holding a protected-never item without acknowledgement must fail"
    );
    let stderr = String::from_utf8_lossy(&refused.stderr);
    assert!(
        stderr.contains("--acknowledge-retention"),
        "refusal must name the escape-hatch flag: {stderr}"
    );
    assert!(stderr.contains("protected-never"), "refusal must name the fencing class: {stderr}");

    let content = fs::read_to_string(&plan_path).unwrap();
    let plan: DeletionPlan = serde_json::from_str(&content).unwrap();
    assert!(plan.approval.is_none(), "a refused approval must leave the plan file unsigned");
}

#[test]
fn approve_with_ack_signs_fenced_plan() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let plan_path = tmp.path().join("plan.json");
    write_plan(
        &plan_path,
        &item_json("/tmp/retention-fence-cli-test/archive.d", "protected_never"),
    );

    let approved = oclnr_cmd()
        .args([
            "plan",
            "approve",
            "--plan",
            plan_path.to_str().unwrap(),
            "--reason",
            "test",
            "--yes",
            "--acknowledge-retention",
        ])
        .output()
        .expect("run oclnr plan approve");
    assert!(
        approved.status.success(),
        "approving with explicit retention acknowledgement must succeed: {}",
        String::from_utf8_lossy(&approved.stderr)
    );

    let content = fs::read_to_string(&plan_path).unwrap();
    let plan: DeletionPlan = serde_json::from_str(&content).unwrap();
    assert!(plan.approval.is_some(), "plan file must carry an approval block after approve");
    assert!(
        require_plan_approved(&plan, TEST_SECRET.as_bytes()).is_ok(),
        "a plan signed past the retention fence must still pass the real approval gate"
    );
}

#[test]
fn stale_regenerable_needs_no_ack_and_receipt_carries_class() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path().join("proj");
    fs::create_dir_all(root.join("target/debug")).expect("create target tree");
    fs::write(root.join("target/debug/blob.o"), vec![0u8; 4096]).expect("write blob");
    let target_dir = root.join("target");
    let plan_path = tmp.path().join("plan.json");
    let receipt_path = tmp.path().join("deletion-receipt.jsonocel");
    write_plan(&plan_path, &item_json(target_dir.to_str().unwrap(), "stale_regenerable"));

    let approved = oclnr_cmd()
        .args([
            "plan",
            "approve",
            "--plan",
            plan_path.to_str().unwrap(),
            "--reason",
            "test",
            "--yes",
        ])
        .output()
        .expect("run oclnr plan approve");
    assert!(
        approved.status.success(),
        "a stale-regenerable-only plan needs no acknowledgement: {}",
        String::from_utf8_lossy(&approved.stderr)
    );

    let executed = oclnr_cmd()
        .args([
            "delete",
            "execute",
            "--plan",
            plan_path.to_str().unwrap(),
            "--receipt",
            receipt_path.to_str().unwrap(),
            "--yes",
        ])
        .output()
        .expect("run oclnr delete execute");
    assert!(
        executed.status.success(),
        "delete execute of an approved stale-regenerable plan must succeed: {}",
        String::from_utf8_lossy(&executed.stderr)
    );

    assert!(!root.join("target").exists(), "the target tree must actually be gone from disk");

    let receipt: DeletionReceipt =
        serde_json::from_str(&fs::read_to_string(&receipt_path).unwrap()).unwrap();
    let result = receipt
        .execution_record
        .results
        .iter()
        .find(|r| r.path == target_dir)
        .expect("receipt records the deleted target");
    assert_eq!(result.status, DeletionStatus::Deleted);
    assert_eq!(result.retention_class, RetentionClass::StaleRegenerable);
    assert_eq!(result.reversibility, Reversibility::Reversible);
    assert!(result.bytes_freed >= 4096, "physical bytes freed must be recorded");
}

#[test]
fn ack_path_receipt_still_carries_fenced_class() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let plan_path = tmp.path().join("plan.json");
    let receipt_path = tmp.path().join("deletion-receipt.jsonocel");
    // HumanDecision item at a nonexistent path: approve-with-ack succeeds,
    // delete execute records it skipped-missing — the class still survives
    // into the receipt, proving the ack path threads classification too.
    let brain_path = PathBuf::from("/tmp/retention-fence-cli-test/brain/2026-01");
    write_plan(&plan_path, &item_json(brain_path.to_str().unwrap(), "human_decision"));

    let approved = oclnr_cmd()
        .args([
            "plan",
            "approve",
            "--plan",
            plan_path.to_str().unwrap(),
            "--reason",
            "test",
            "--yes",
            "--acknowledge-retention",
        ])
        .output()
        .expect("run oclnr plan approve");
    assert!(approved.status.success());

    let executed = oclnr_cmd()
        .args([
            "delete",
            "execute",
            "--plan",
            plan_path.to_str().unwrap(),
            "--receipt",
            receipt_path.to_str().unwrap(),
            "--yes",
        ])
        .output()
        .expect("run oclnr delete execute");
    assert!(
        executed.status.success(),
        "delete execute must succeed (missing path → skipped-missing): {}",
        String::from_utf8_lossy(&executed.stderr)
    );

    let receipt: DeletionReceipt =
        serde_json::from_str(&fs::read_to_string(&receipt_path).unwrap()).unwrap();
    let result = receipt
        .execution_record
        .results
        .iter()
        .find(|r| r.path == brain_path)
        .expect("receipt records the missing path");
    assert_eq!(result.status, DeletionStatus::SkippedMissing);
    assert_eq!(result.retention_class, RetentionClass::HumanDecision);
}
