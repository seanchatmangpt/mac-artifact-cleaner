//! Gate 2 empirical probes and regression tests for v26.12.29.

use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

use osx_clnr::{
    domain::{
        affidavit_integration::{build_deletion_affidavit, serialize_receipt},
        dcm::Reversibility,
        plan::{DeletionPlan, PlanItem, PlanItemKind},
        r_projection::{
            RAuthority, RCommand, RConsequence, RIdentity, RProvider, RReceipt, RReplay, RStanding,
        },
        receipt::{DeletionReceipt, DeletionResult, DeletionStatus, IssueType},
        sj_projection::{from_r_receipt, to_sj_ttl},
    },
    integration::{
        fabric::build_fabric,
        fs::{verify_receipt_on_disk, verify_receipt_on_disk_snapshot_aware},
    },
};
use serde_json::{json, Value};
use tempfile::TempDir;

fn seed_unsealed_receipt(dir: &Path, name: &str, sha512_hash: Option<&str>) -> PathBuf {
    let victim = dir.join("already-deleted-target");
    let body = json!({
        "execution_record": {
            "version": 1,
            "plan_created_unix": 1_700_000_000u64,
            "execution_started_unix": 1_700_000_000u64,
            "execution_completed_unix": 1_700_000_100u64,
            "results": [{
                "path": victim.display().to_string(),
                "status": "deleted",
                "bytes_freed": 4096u64,
                "sha512_hash": sha512_hash,
                "error": Value::Null,
                "reversibility": "reversible",
                "retention_class": "stale_regenerable"
            }],
            "available_before": 8_000_000_000u64,
            "available_after": 8_000_004_096u64
        }
    });
    let receipt_path = dir.join(name);
    fs::write(&receipt_path, serde_json::to_vec_pretty(&body).unwrap()).unwrap();
    receipt_path
}

fn call_mcp_stdio(workspace: &Path, home: &Path, requests: &[Value]) -> Vec<Value> {
    let mut child = Command::new(env!("CARGO_BIN_EXE_oclnr-mcp"))
        .env("HOME", home)
        .env("OCLNR_WORKSPACE", workspace)
        .env("OCLNR_BIN", env!("CARGO_BIN_EXE_oclnr"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn oclnr-mcp binary");

    {
        let stdin = child.stdin.as_mut().unwrap();
        for req in requests {
            writeln!(stdin, "{}", serde_json::to_string(req).unwrap()).unwrap();
        }
    }

    let output = child.wait_with_output().unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "oclnr-mcp exited non-zero ({:?})\nstdout:\n{stdout}\nstderr:\n{stderr}",
        output.status.code()
    );
    stdout
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| serde_json::from_str::<Value>(l).unwrap())
        .collect()
}

fn tools_call_req(id: u64, name: &str, arguments: Value) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "method": "tools/call",
        "params": {
            "name": name,
            "arguments": arguments
        }
    })
}

fn extract_mcp_error(resp: &Value) -> Option<String> {
    if let Some(err) = resp.get("error") {
        let msg = match err.get("message") {
            Some(Value::String(s)) => s.as_str(),
            other => panic!("JSON-RPC error must carry string `message`, got: {other:?}"),
        };
        return Some(format!("jsonrpc_error: {msg} ({err})"));
    }
    let result = resp.get("result")?;
    match result.get("isError") {
        Some(Value::Bool(true)) => {
            let content = match result.get("content") {
                Some(Value::Array(arr)) => arr,
                other => panic!("tool error result must carry array `content`, got: {other:?}"),
            };
            let first = content.first().expect("tool error content must not be empty");
            let text = match first.get("text") {
                Some(Value::String(s)) => s.as_str(),
                other => panic!("tool error content[0].text must be a string, got: {other:?}"),
            };
            Some(text.to_string())
        }
        Some(Value::Bool(false)) => None,
        other => panic!("unexpected isError: {other:?}"),
    }
}

fn unwrap_tool_success_json(resp: &Value) -> Value {
    assert!(resp.get("error").is_none(), "unexpected JSON-RPC error: {resp}");
    assert_eq!(resp["result"]["isError"], Value::Bool(false), "expected success, got: {resp}");
    let text = match resp["result"]["content"][0]["text"] {
        Value::String(ref s) => s.as_str(),
        ref other => panic!("content[0].text must be string, got: {other:?}"),
    };
    serde_json::from_str(text).unwrap()
}

#[test]
fn receipt_verify_seal_preserves_valid_and_refuses_tampered_or_corrupt_affidavit() {
    let tmp = TempDir::new().unwrap();
    let ws = tmp.path().join("ws");
    fs::create_dir_all(&ws).unwrap();

    // 1. Existing valid .affidavit.json with seal=true, confirm=true must succeed & preserve integrity.
    let valid_receipt = seed_unsealed_receipt(&ws, "valid.jsonocel", None);
    let parsed: DeletionReceipt =
        serde_json::from_str(&fs::read_to_string(&valid_receipt).unwrap()).unwrap();
    let sealed = build_deletion_affidavit(&parsed).unwrap();
    let canonical = serialize_receipt(&sealed).unwrap();
    let valid_aff = valid_receipt.with_extension("affidavit.json");
    fs::write(&valid_aff, &canonical).unwrap();

    let resps = call_mcp_stdio(
        &ws,
        tmp.path(),
        &[tools_call_req(
            1,
            "receipt",
            json!({
                "action": "verify",
                "workspace": ws.display().to_string(),
                "receipt_file": valid_receipt.display().to_string(),
                "seal": true,
                "confirm": true
            }),
        )],
    );
    let payload = unwrap_tool_success_json(&resps[0]);
    assert_eq!(payload["state"], "RECEIPT_VERIFIED");
    assert_eq!(payload["verification_summary"]["affidavit_verified"], true);
    assert_eq!(payload["seal"]["certified"], true);
    assert_eq!(payload["seal"]["chain_hash"], sealed.chain_hash.to_string());

    // 2. Existing tampered .affidavit.json (chain_hash mismatch) with seal=true, confirm=true
    //    must fail closed and MUST NOT overwrite the tampered file.
    let tampered_bytes = {
        let mut v: Value = serde_json::from_slice(&canonical).unwrap();
        v["chain_hash"] = Value::String("deadbeef".repeat(16));
        serde_json::to_vec_pretty(&v).unwrap()
    };
    fs::write(&valid_aff, &tampered_bytes).unwrap();
    let resps = call_mcp_stdio(
        &ws,
        tmp.path(),
        &[tools_call_req(
            2,
            "receipt",
            json!({
                "action": "verify",
                "workspace": ws.display().to_string(),
                "receipt_file": valid_receipt.display().to_string(),
                "seal": true,
                "confirm": true
            }),
        )],
    );
    let err = extract_mcp_error(&resps[0])
        .expect("seal=true on tampered .affidavit.json must fail closed, not re-seal");
    assert!(
        err.to_lowercase().contains("certify") || err.to_lowercase().contains("chain_integrity"),
        "unexpected error: {err}"
    );
    assert_eq!(
        fs::read(&valid_aff).unwrap(),
        tampered_bytes,
        "tampered .affidavit.json must NOT be overwritten"
    );

    // 3. Existing corrupt .affidavit.json with seal=true, confirm=true must fail closed and NOT overwrite.
    for corrupt in [b"{not valid json".as_slice(), br#"{"chain_hash": 999}"#.as_slice()] {
        fs::write(&valid_aff, corrupt).unwrap();
        let resps = call_mcp_stdio(
            &ws,
            tmp.path(),
            &[tools_call_req(
                3,
                "receipt",
                json!({
                    "action": "verify",
                    "workspace": ws.display().to_string(),
                    "receipt_file": valid_receipt.display().to_string(),
                    "seal": true,
                    "confirm": true
                }),
            )],
        );
        let err = extract_mcp_error(&resps[0])
            .expect("seal=true on corrupt .affidavit.json must fail closed");
        assert!(!err.trim().is_empty());
        assert_eq!(
            fs::read(&valid_aff).unwrap(),
            corrupt,
            "corrupt .affidavit.json must NOT be overwritten"
        );
    }
}

#[test]
fn receipt_verify_rejects_tampered_sha512_hash_formats() {
    let tmp = TempDir::new().unwrap();
    let ws = tmp.path().join("ws");
    fs::create_dir_all(&ws).unwrap();

    let short_hex = "a".repeat(64);
    let upper_hex = "A".repeat(128);

    for (idx, bad_hash) in [short_hex.as_str(), upper_hex.as_str()].into_iter().enumerate() {
        let rpath = seed_unsealed_receipt(&ws, &format!("bad-{idx}.jsonocel"), Some(bad_hash));
        let aff_path = rpath.with_extension("affidavit.json");

        // seal: true, confirm: true on unsealed receipt with bad sha512_hash must fail & write nothing.
        let resps = call_mcp_stdio(
            &ws,
            tmp.path(),
            &[tools_call_req(
                10 + idx as u64,
                "receipt",
                json!({
                    "action": "verify",
                    "workspace": ws.display().to_string(),
                    "receipt_file": rpath.display().to_string(),
                    "seal": true,
                    "confirm": true
                }),
            )],
        );
        let err =
            extract_mcp_error(&resps[0]).expect("bad sha512_hash with seal=true must fail closed");
        assert!(
            err.to_lowercase().contains("certify") || err.to_lowercase().contains("failed"),
            "unexpected error for {bad_hash}: {err}"
        );
        assert!(!aff_path.exists(), "must not mint .affidavit.json on bad sha512_hash");

        // Even if a sidecar exists, seal: false must also fail closed on bad sha512_hash.
        fs::write(&aff_path, json!({"chain_hash": "0".repeat(128)}).to_string()).unwrap();
        let resps2 = call_mcp_stdio(
            &ws,
            tmp.path(),
            &[tools_call_req(
                20 + idx as u64,
                "receipt",
                json!({
                    "action": "verify",
                    "workspace": ws.display().to_string(),
                    "receipt_file": rpath.display().to_string(),
                    "seal": false
                }),
            )],
        );
        let err2 = extract_mcp_error(&resps2[0])
            .expect("bad sha512_hash with seal=false must fail closed");
        assert!(
            err2.to_lowercase().contains("sha512") || err2.to_lowercase().contains("invalid"),
            "unexpected error for {bad_hash}: {err2}"
        );
    }
}

#[test]
fn mcp_type_confusion_and_legacy_ocel_compat() {
    let tmp = TempDir::new().unwrap();
    let ws = tmp.path().join("ws");
    fs::create_dir_all(&ws).unwrap();
    let receipt_path = seed_unsealed_receipt(&ws, "r.jsonocel", None);
    let plan_path = ws.join("p.json");
    fs::write(
        &plan_path,
        serde_json::to_vec(&DeletionPlan::new(vec![ws.clone()], false, false, vec![], vec![]))
            .unwrap(),
    )
    .unwrap();

    // Legacy OCEL without optional `bytes` attribute or `relationships` or `disk_audit` object.
    let legacy_audit = ws.join("legacy-audit.jsonocel");
    fs::write(
        &legacy_audit,
        serde_json::to_vec(&json!({
            "eventTypes": [],
            "objectTypes": [],
            "objects": [{
                "id": "cand-legacy",
                "type": "artifact_candidate",
                "attributes": [
                    { "name": "path", "value": ws.join("proj/target").display().to_string() },
                    { "name": "reason", "value": "rust target" }
                ]
            }],
            "events": []
        }))
        .unwrap(),
    )
    .unwrap();

    let legacy_req = tools_call_req(
        1,
        "audit",
        json!({
            "action": "parse",
            "audit_file": legacy_audit.display().to_string()
        }),
    );
    let legacy_resp = call_mcp_stdio(&ws, tmp.path(), &[legacy_req]);
    let legacy_payload = unwrap_tool_success_json(&legacy_resp[0]);
    assert_eq!(legacy_payload["totals"]["total_candidates"], 1);
    assert_eq!(legacy_payload["totals"]["total_bytes"], 0);
    assert_eq!(legacy_payload["candidates"][0]["bytes"], 0);

    // Type confusion probes across tools + non-object arguments.
    let bad_calls: Vec<(&str, &str, Value)> = vec![
        ("audit(parse) audit_file=bool", "audit", json!({ "action": "parse", "audit_file": true })),
        (
            "audit(parse) top_n=float",
            "audit",
            json!({ "action": "parse", "audit_file": legacy_audit.display().to_string(), "top_n": 3.5 }),
        ),
        (
            "audit(parse) filter_reason=bool",
            "audit",
            json!({ "action": "parse", "audit_file": legacy_audit.display().to_string(), "filter_reason": false }),
        ),
        ("audit(breakdown) root=bool", "audit", json!({ "action": "breakdown", "root": true })),
        ("audit(breakdown) depth=float", "audit", json!({ "action": "breakdown", "depth": 2.5 })),
        ("audit(breakdown) depth=negative", "audit", json!({ "action": "breakdown", "depth": -1 })),
        (
            "plan(inspect) plan_file=bool",
            "plan",
            json!({ "action": "inspect", "plan_file": false }),
        ),
        (
            "plan(inspect) top_n=float",
            "plan",
            json!({ "action": "inspect", "plan_file": plan_path.display().to_string(), "top_n": 1.5 }),
        ),
        (
            "plan(validate) plan_file=bool",
            "plan",
            json!({ "action": "validate", "plan_file": true }),
        ),
        (
            "workflow(rollback) confirm=str",
            "workflow",
            json!({ "action": "rollback", "confirm": "true", "receipt_file": receipt_path.display().to_string() }),
        ),
        (
            "workflow(rollback) receipt_file=bool",
            "workflow",
            json!({ "action": "rollback", "confirm": true, "receipt_file": false }),
        ),
        (
            "receipt(parse) receipt_file=bool",
            "receipt",
            json!({ "action": "parse", "receipt_file": true }),
        ),
        (
            "receipt(parse) top_n=float",
            "receipt",
            json!({ "action": "parse", "receipt_file": receipt_path.display().to_string(), "top_n": 2.5 }),
        ),
        (
            "emergency_reclaim mount=bool",
            "emergency_reclaim",
            json!({ "mount": true, "target_free_gb": 10.0, "confirm": false }),
        ),
        (
            "emergency_reclaim target_free_gb=str",
            "emergency_reclaim",
            json!({ "mount": "/", "target_free_gb": "10", "confirm": false }),
        ),
        ("audit array params", "audit", json!([])),
        ("plan string params", "plan", json!("bad")),
        ("emergency_reclaim array params", "emergency_reclaim", json!([])),
        ("emergency_reclaim string params", "emergency_reclaim", json!("bad")),
    ];

    let reqs: Vec<Value> = bad_calls
        .iter()
        .enumerate()
        .map(|(i, (_, tool, args))| tools_call_req((i + 10) as u64, tool, args.clone()))
        .collect();
    let resps = call_mcp_stdio(&ws, tmp.path(), &reqs);
    for ((label, _, _), resp) in bad_calls.iter().zip(resps.iter()) {
        let err = extract_mcp_error(resp)
            .unwrap_or_else(|| panic!("type-confused call `{label}` must error, got: {resp}"));
        assert!(!err.trim().is_empty(), "`{label}` returned empty error");
    }
}

#[test]
fn verify_receipt_on_disk_rejects_duplicate_count_mismatch_with_path_recreated() {
    let dir = TempDir::new().unwrap();
    let target = dir.path().join("recreated-target");
    // Write `target` NOW so its birthtime is after `execution_started_unix` (2024),
    // producing an informational `PathRecreated` issue.
    fs::create_dir_all(&target).unwrap();

    let item = PlanItem {
        path: target.clone(),
        kind: PlanItemKind::Dir,
        reason: "rust target".to_string(),
        bytes: 0,
        reversibility: Reversibility::Reversible,
        retention_class: Default::default(),
    };
    let result = DeletionResult {
        path: target.clone(),
        status: DeletionStatus::Deleted,
        error: None,
        sha512_hash: None,
        bytes_freed: 0,
        reversibility: Reversibility::Reversible,
        retention_class: Default::default(),
    };

    // Case A: duplicate plan items [target, target] vs receipt [target] when target is PathRecreated.
    let dup_plan = DeletionPlan::new(
        vec![dir.path().to_path_buf()],
        false,
        false,
        vec![item.clone(), item.clone()],
        vec![],
    );
    let single_receipt = DeletionReceipt::new(
        dup_plan.created_unix,
        1_716_768_000,
        1_716_768_100,
        vec![result.clone()],
        None,
        None,
    );

    let r1 = verify_receipt_on_disk(&single_receipt, Some(&dup_plan));
    let r2 = verify_receipt_on_disk_snapshot_aware(&single_receipt, Some(&dup_plan));
    assert!(
        !r1.is_consistent && r1.issues.iter().any(|i| i.issue_type == IssueType::MissingPlanItem),
        "verify_receipt_on_disk must reject duplicate plan count mismatch even when PathRecreated is present: {r1:?}"
    );
    assert!(
        !r2.is_consistent && r2.issues.iter().any(|i| i.issue_type == IssueType::MissingPlanItem),
        "verify_receipt_on_disk_snapshot_aware must reject duplicate plan count mismatch even when PathRecreated is present: {r2:?}"
    );

    // Case B: single plan item [target] vs duplicate receipt items [target, target] when target is PathRecreated.
    let single_plan =
        DeletionPlan::new(vec![dir.path().to_path_buf()], false, false, vec![item], vec![]);
    let dup_receipt = DeletionReceipt::new(
        single_plan.created_unix,
        1_716_768_000,
        1_716_768_100,
        vec![result.clone(), result],
        None,
        None,
    );

    let r3 = verify_receipt_on_disk(&dup_receipt, Some(&single_plan));
    let r4 = verify_receipt_on_disk_snapshot_aware(&dup_receipt, Some(&single_plan));
    assert!(
        !r3.is_consistent && r3.issues.iter().any(|i| i.issue_type == IssueType::ExtraReceiptItem),
        "verify_receipt_on_disk must reject duplicate receipt count mismatch even when PathRecreated is present: {r3:?}"
    );
    assert!(
        !r4.is_consistent && r4.issues.iter().any(|i| i.issue_type == IssueType::ExtraReceiptItem),
        "verify_receipt_on_disk_snapshot_aware must reject duplicate receipt count mismatch even when PathRecreated is present: {r4:?}"
    );
}

#[test]
fn monitor_rejects_non_finite_and_non_positive_threshold_gb() {
    let tmp = TempDir::new().unwrap();
    for args in [
        vec!["monitor", "--threshold-gb", "NaN"],
        vec!["monitor", "--threshold-gb=-1.0"],
        vec!["monitor", "--threshold-gb", "inf"],
    ] {
        let out = Command::new(env!("CARGO_BIN_EXE_oclnr"))
            .env("HOME", tmp.path())
            .args(&args)
            .output()
            .expect("run oclnr monitor");
        let stdout = String::from_utf8_lossy(&out.stdout);
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            !out.status.success(),
            "oclnr {args:?} must exit non-zero\nstdout:\n{stdout}\nstderr:\n{stderr}"
        );
        assert!(
            !stderr.trim().is_empty() || !stdout.trim().is_empty(),
            "oclnr {args:?} must emit an error message on failure"
        );
    }
}

#[test]
fn build_fabric_handles_github_root_equal_item_and_duplicate_items() {
    let tmp = TempDir::new().unwrap();
    let plan_path = tmp.path().join("plan.json");
    let receipt_path = tmp.path().join("receipt.json");
    let plan_path_str = plan_path.to_string_lossy();
    let receipt_path_str = receipt_path.to_string_lossy();
    let expected_plan_id = format!("plan:///{}", plan_path_str.trim_start_matches('/'));

    // (a) GitHub plan with `github://` root and GitHub item.
    let gh_plan = DeletionPlan::new(
        vec![PathBuf::from("github://")],
        false,
        false,
        vec![PlanItem {
            path: PathBuf::from("github://repo/my-org/empty-repo"),
            kind: PlanItemKind::GithubRepo,
            reason: "Empty repository".to_string(),
            bytes: 0,
            reversibility: Reversibility::Compensatable,
            retention_class: Default::default(),
        }],
        vec![],
    );
    let gh_fabric = build_fabric(&gh_plan, None, &plan_path_str, &receipt_path_str)
        .expect("build_fabric must succeed on github:// roots");
    let gh_path = gh_fabric
        .find_path("github://repo/my-org/empty-repo", &expected_plan_id)
        .expect("github item connects to plan node");
    let gh_ids: Vec<&str> = gh_path.iter().map(|s| s.id.as_str()).collect();
    assert_eq!(gh_ids, vec!["github://repo/my-org/empty-repo", expected_plan_id.as_str()]);

    // (b) Local root == item.path.
    let same_dir = tmp.path().join("same-root-and-item");
    fs::create_dir_all(&same_dir).unwrap();
    let same_url = url::Url::from_file_path(&same_dir).unwrap().to_string();
    let same_plan = DeletionPlan::new(
        vec![same_dir.clone()],
        false,
        false,
        vec![PlanItem {
            path: same_dir,
            kind: PlanItemKind::Dir,
            reason: "root equals item".to_string(),
            bytes: 0,
            reversibility: Reversibility::Reversible,
            retention_class: Default::default(),
        }],
        vec![],
    );
    let same_fabric = build_fabric(&same_plan, None, &plan_path_str, &receipt_path_str)
        .expect("build_fabric must succeed when root == item.path");
    let same_path = same_fabric
        .find_path(&same_url, &expected_plan_id)
        .expect("root/item node connects to plan node");
    let same_ids: Vec<&str> = same_path.iter().map(|s| s.id.as_str()).collect();
    assert_eq!(same_ids, vec![same_url.as_str(), expected_plan_id.as_str()]);

    // (c) Duplicate plan.items ([A, A]).
    let dup_target = tmp.path().join("dup-proj/target");
    fs::create_dir_all(&dup_target).unwrap();
    let dup_url = url::Url::from_file_path(&dup_target).unwrap().to_string();
    let dup_item = PlanItem {
        path: dup_target,
        kind: PlanItemKind::Dir,
        reason: "cargo target".to_string(),
        bytes: 4096,
        reversibility: Reversibility::Reversible,
        retention_class: Default::default(),
    };
    let dup_plan = DeletionPlan::new(
        vec![tmp.path().to_path_buf()],
        false,
        false,
        vec![dup_item.clone(), dup_item],
        vec![],
    );
    let dup_fabric = build_fabric(&dup_plan, None, &plan_path_str, &receipt_path_str)
        .expect("build_fabric must succeed on duplicate plan items");
    let dup_path = dup_fabric
        .find_path(&dup_url, &expected_plan_id)
        .expect("duplicate item connects cleanly to plan node");
    let dup_ids: Vec<&str> = dup_path.iter().map(|s| s.id.as_str()).collect();
    assert_eq!(dup_ids, vec![dup_url.as_str(), expected_plan_id.as_str()]);
}

#[test]
fn sj_ttl_subject_iri_escapes_spaces_quotes_and_backslashes() {
    let sha40 = "a".repeat(40);
    let authority = RAuthority {
        ceiling: "DO".into(),
        grant: "plan:approved".into(),
        actor: "oclnr-cli".into(),
    };
    let receipt = RReceipt {
        identity: RIdentity {
            subject: "osx-clnr@aaaaaaa".into(),
            repo: "/src/osx-clnr".into(),
            subject_sha: sha40.clone(),
            base_sha: sha40,
        },
        authority: authority.clone(),
        consequence: RConsequence {
            commits: vec![],
            files_changed: vec![],
            remote_effects: vec!["deleted 1/1".into()],
        },
        replay: RReplay {
            commands: vec![RCommand {
                cmd: "oclnr delete execute".into(),
                cwd: "/tmp".into(),
                exit: 0,
                summary: "ok".into(),
                output_sha256: "f".repeat(64),
            }],
            durable_location: "/tmp/r.jsonocel".into(),
        },
        standing: RStanding {
            value: "ALIVE".into(),
            derived_from: "replay[0] exit 0".into(),
            broken_term: None,
        },
        work_order_id: "oclnr-plan:abc".into(),
        origin_authority: authority,
        provider: RProvider {
            name: "oclnr".into(),
            transport: "local-process".into(),
            authority_ceiling: "DO".into(),
            receipt_protocol: "test".into(),
        },
        provider_execution_id: "oclnr:sha256:bad id\"with\\chars".into(),
    };

    let rec = from_r_receipt(&receipt);
    let ttl = to_sj_ttl(&[rec]);
    let subject_line = ttl
        .lines()
        .find(|line| line.contains(" a sj:WorkOrderRecord ;"))
        .expect("TTL output must contain a sj:WorkOrderRecord subject line");
    let subject_iri = subject_line
        .split(" a sj:WorkOrderRecord ;")
        .next()
        .expect("subject IRI precedes predicate");
    assert!(
        subject_iri.starts_with("sj:wo/"),
        "expected sj:wo/... subject IRI, got: {subject_iri}"
    );
    assert!(
        !subject_iri.contains(' ') && !subject_iri.contains('"') && !subject_iri.contains('\\'),
        "raw space, quote, or backslash leaked into subject IRI: {subject_iri}"
    );
}
