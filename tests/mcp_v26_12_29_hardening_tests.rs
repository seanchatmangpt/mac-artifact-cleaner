//! Black-box acceptance and regression tests for v26.12.29 MCP hardening (M1):
//!
//! - `receipt(action: "verify", seal: true, confirm: false)` must fail closed
//!   with confirmation required without creating `.affidavit.json`.
//! - `receipt(action: "verify", seal: true, confirm: true)` on a valid
//!   unsealed `DeletionReceipt` must bootstrap `.affidavit.json` and pass; a
//!   subsequent `receipt(action: "verify")` on a tampered `chain_hash` or
//!   non-string `chain_hash` must fail closed.
//! - JSON parameter type confusion (e.g. `workspace: 123`, `top_n: "bad"`,
//!   `filter_reason: 123`) must return a typed MCP/JSON-RPC error rather than
//!   silently collapsing to `None` or a default.
//!
//! All tests drive the real `oclnr-mcp` binary over newline-delimited stdio
//! JSON-RPC 2.0 (black-box, isolated `TempDir` per test).

use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

use serde_json::{json, Value};
use tempfile::TempDir;

/// Seed a valid unsealed `DeletionReceipt` (no `.affidavit.json` sidecar) whose
/// single `Deleted` target does not exist on disk and whose free-space delta
/// matches `bytes_freed`.
fn seed_unsealed_receipt(dir: &Path) -> PathBuf {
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
                "sha512_hash": Value::Null,
                "error": Value::Null,
                "reversibility": "reversible",
                "retention_class": "stale_regenerable"
            }],
            "available_before": 8_000_000_000u64,
            "available_after": 8_000_004_096u64
        }
    });
    let receipt_path = dir.join("deletion-receipt.jsonocel");
    fs::write(&receipt_path, serde_json::to_vec_pretty(&body).expect("serialize receipt"))
        .expect("write receipt fixture");
    receipt_path
}

/// Seed a minimal valid OCEL v2 audit log for `audit(action: "parse")` calls.
fn seed_minimal_audit_ocel(dir: &Path) -> PathBuf {
    let audit_path = dir.join("disk-audit.jsonocel");
    let body = json!({
        "eventTypes": [],
        "objectTypes": [],
        "objects": [{
            "id": "cand-1",
            "type": "artifact_candidate",
            "attributes": [
                { "name": "path", "value": dir.join("target").display().to_string() },
                { "name": "reason", "value": "rust target" },
                { "name": "bytes", "value": 1024 }
            ],
            "relationships": []
        }],
        "events": []
    });
    fs::write(&audit_path, serde_json::to_vec_pretty(&body).expect("serialize audit ocel"))
        .expect("write audit ocel fixture");
    audit_path
}

/// Send one or more JSON-RPC 2.0 requests to the real `oclnr-mcp` binary over
/// stdio and return the parsed JSON-RPC responses in order.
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
        let stdin = child.stdin.as_mut().expect("child stdin must be piped");
        for req in requests {
            let line = serde_json::to_string(req).expect("serialize JSON-RPC request");
            writeln!(stdin, "{line}").expect("write JSON-RPC request line");
        }
    }

    let output = child.wait_with_output().expect("wait for oclnr-mcp");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "oclnr-mcp exited non-zero ({:?})\nstdout:\n{stdout}\nstderr:\n{stderr}",
        output.status.code()
    );

    let responses: Vec<Value> = stdout
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| serde_json::from_str::<Value>(l).expect("valid JSON-RPC response line"))
        .collect();
    assert_eq!(
        responses.len(),
        requests.len(),
        "expected {} JSON-RPC responses, got {}\nstdout:\n{stdout}\nstderr:\n{stderr}",
        requests.len(),
        responses.len()
    );
    responses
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

/// Extract an error message whether the MCP server surfaced the rejection as a
/// top-level JSON-RPC `error` object or as a tool-level `result.isError: true`.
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
        other => panic!("tool result `isError` must be a boolean, got: {other:?}"),
    }
}

/// Parse the inner JSON text payload from a successful `tools/call` response.
fn unwrap_tool_success_json(resp: &Value) -> Value {
    assert!(resp.get("error").is_none(), "expected tool success, got JSON-RPC error: {resp}");
    let result = resp.get("result").expect("JSON-RPC response must carry `result`");
    match result.get("isError") {
        Some(Value::Bool(false)) => {}
        other => panic!("expected isError=false, got: {other:?} in {resp}"),
    }
    let content = match result.get("content") {
        Some(Value::Array(arr)) => arr,
        other => panic!("successful tool result must carry array `content`, got: {other:?}"),
    };
    let first = content.first().expect("successful tool result content must not be empty");
    let text = match first.get("text") {
        Some(Value::String(s)) => s.as_str(),
        other => panic!("successful tool result content[0].text must be a string, got: {other:?}"),
    };
    serde_json::from_str(text).expect("content[0].text must be valid JSON")
}

#[test]
fn receipt_verify_seal_without_confirm_requires_confirmation_and_writes_nothing() {
    let tmp = TempDir::new().expect("create tempdir");
    let workspace = tmp.path().join("workspace");
    fs::create_dir_all(&workspace).expect("create workspace");
    let receipt_path = seed_unsealed_receipt(&workspace);
    let affidavit_path = receipt_path.with_extension("affidavit.json");
    assert!(!affidavit_path.exists(), "precondition: receipt starts unsealed");

    let req = tools_call_req(
        1,
        "receipt",
        json!({
            "action": "verify",
            "workspace": workspace.display().to_string(),
            "receipt_file": receipt_path.display().to_string(),
            "seal": true,
            "confirm": false
        }),
    );
    let responses = call_mcp_stdio(&workspace, tmp.path(), &[req]);
    let err = extract_mcp_error(&responses[0])
        .expect("seal=true with confirm=false must return confirmation-required error");
    assert!(
        err.to_lowercase().contains("confirm"),
        "expected confirmation-required error message, got: {err}"
    );
    assert!(
        !affidavit_path.exists(),
        "confirm=false must not mint .affidavit.json on disk: {}",
        affidavit_path.display()
    );
}

#[test]
fn receipt_verify_seal_bootstraps_unsealed_receipt_and_rejects_tamper_or_non_string_chain_hash() {
    let tmp = TempDir::new().expect("create tempdir");
    let workspace = tmp.path().join("workspace");
    fs::create_dir_all(&workspace).expect("create workspace");
    let receipt_path = seed_unsealed_receipt(&workspace);
    let affidavit_path = receipt_path.with_extension("affidavit.json");
    assert!(!affidavit_path.exists(), "precondition: no .affidavit.json sidecar yet");

    // 1. Bootstrap seal via `receipt(action: "verify", seal: true, confirm: true)`.
    let seal_req = tools_call_req(
        1,
        "receipt",
        json!({
            "action": "verify",
            "workspace": workspace.display().to_string(),
            "receipt_file": receipt_path.display().to_string(),
            "seal": true,
            "confirm": true
        }),
    );
    let seal_resps = call_mcp_stdio(&workspace, tmp.path(), &[seal_req]);
    let seal_payload = unwrap_tool_success_json(&seal_resps[0]);
    assert_eq!(seal_payload["state"], "RECEIPT_VERIFIED");
    assert_eq!(seal_payload["verification_summary"]["all_targets_gone"], true);
    assert_eq!(seal_payload["verification_summary"]["affidavit_verified"], true);
    assert_eq!(seal_payload["seal"]["certified"], true);
    let minted_chain_hash =
        seal_payload["seal"]["chain_hash"].as_str().expect("seal.chain_hash must be a string");
    assert!(!minted_chain_hash.is_empty(), "minted chain_hash must be non-empty");
    assert!(affidavit_path.is_file(), "bootstrap must write .affidavit.json on disk");

    // 2. Subsequent `receipt(action: "verify")` without `seal` passes on the minted sidecar.
    let verify_req = tools_call_req(
        2,
        "receipt",
        json!({
            "action": "verify",
            "workspace": workspace.display().to_string(),
            "receipt_file": receipt_path.display().to_string()
        }),
    );
    let verify_resps = call_mcp_stdio(&workspace, tmp.path(), &[verify_req]);
    let verify_payload = unwrap_tool_success_json(&verify_resps[0]);
    assert_eq!(verify_payload["state"], "RECEIPT_VERIFIED");
    assert_eq!(verify_payload["verification_summary"]["all_targets_gone"], true);
    assert_eq!(verify_payload["verification_summary"]["affidavit_verified"], true);

    // 3. Tamper `.affidavit.json`'s `chain_hash` string -> must fail closed.
    let original_affidavit: Value = serde_json::from_str(
        &fs::read_to_string(&affidavit_path).expect("read minted .affidavit.json"),
    )
    .expect("parse minted .affidavit.json");
    let mut tampered_string = original_affidavit.clone();
    tampered_string["chain_hash"] = Value::String("deadbeef".repeat(16));
    fs::write(
        &affidavit_path,
        serde_json::to_vec_pretty(&tampered_string).expect("serialize tampered affidavit"),
    )
    .expect("write tampered affidavit");

    let tampered_req = tools_call_req(
        3,
        "receipt",
        json!({
            "action": "verify",
            "workspace": workspace.display().to_string(),
            "receipt_file": receipt_path.display().to_string()
        }),
    );
    let tampered_resps = call_mcp_stdio(&workspace, tmp.path(), &[tampered_req]);
    if extract_mcp_error(&tampered_resps[0]).is_none() {
        let tampered_payload = unwrap_tool_success_json(&tampered_resps[0]);
        assert_eq!(
            tampered_payload["state"], "RECEIPT_VERIFICATION_FAILED",
            "tampered chain_hash must fail verification: {tampered_payload}"
        );
        assert_eq!(tampered_payload["verification_summary"]["all_targets_gone"], false);
        assert_eq!(tampered_payload["verification_summary"]["affidavit_verified"], false);
    }

    // 4. Non-string `chain_hash` values -> must fail closed with explicit error.
    for bad_chain_hash in [json!(12345), json!(true), Value::Null, json!({"hex": "deadbeef"})] {
        let mut non_str = original_affidavit.clone();
        non_str["chain_hash"] = bad_chain_hash.clone();
        fs::write(
            &affidavit_path,
            serde_json::to_vec_pretty(&non_str).expect("serialize non-string chain_hash affidavit"),
        )
        .expect("write non-string chain_hash affidavit");

        let bad_req = tools_call_req(
            4,
            "receipt",
            json!({
                "action": "verify",
                "workspace": workspace.display().to_string(),
                "receipt_file": receipt_path.display().to_string()
            }),
        );
        let bad_resps = call_mcp_stdio(&workspace, tmp.path(), &[bad_req]);
        let err = extract_mcp_error(&bad_resps[0]).unwrap_or_else(|| {
            panic!(
                "non-string chain_hash ({bad_chain_hash}) must return an MCP error, got: {}",
                bad_resps[0]
            )
        });
        assert!(
            err.to_lowercase().contains("chain_hash"),
            "error for non-string chain_hash ({bad_chain_hash}) must mention chain_hash: {err}"
        );
    }
}

#[test]
fn mcp_tools_reject_json_parameter_type_confusion_and_accept_null_or_omitted() {
    let tmp = TempDir::new().expect("create tempdir");
    let workspace = tmp.path().join("workspace");
    fs::create_dir_all(&workspace).expect("create workspace");
    let receipt_path = seed_unsealed_receipt(&workspace);
    let audit_path = seed_minimal_audit_ocel(&workspace);

    // Positive controls: omitted and explicit `null` optional workspace succeed.
    let ok_omitted = tools_call_req(1, "workflow", json!({ "action": "query" }));
    let ok_null = tools_call_req(2, "workflow", json!({ "action": "query", "workspace": null }));
    let ok_resps = call_mcp_stdio(&workspace, tmp.path(), &[ok_omitted, ok_null]);
    for resp in &ok_resps {
        let payload = unwrap_tool_success_json(resp);
        assert_eq!(payload["state"], "UNSTARTED");
    }

    // Wrong-type parameter cases must fail rather than collapsing to None/default.
    let invalid_cases: Vec<(&str, &str, Value)> = vec![
        (
            "workflow(query) workspace=integer",
            "workflow",
            json!({ "action": "query", "workspace": 123 }),
        ),
        (
            "workflow(query) workspace=boolean",
            "workflow",
            json!({ "action": "query", "workspace": true }),
        ),
        (
            "workflow(query) workspace=array",
            "workflow",
            json!({ "action": "query", "workspace": ["/tmp"] }),
        ),
        (
            "receipt(verify) workspace=integer",
            "receipt",
            json!({
                "action": "verify",
                "workspace": 123,
                "receipt_file": receipt_path.display().to_string()
            }),
        ),
        (
            "receipt(parse) receipt_file=integer",
            "receipt",
            json!({ "action": "parse", "receipt_file": 123 }),
        ),
        (
            "receipt(parse) top_n=string",
            "receipt",
            json!({
                "action": "parse",
                "receipt_file": receipt_path.display().to_string(),
                "top_n": "not-an-integer"
            }),
        ),
        (
            "audit(parse) audit_file=integer",
            "audit",
            json!({ "action": "parse", "audit_file": 123 }),
        ),
        (
            "audit(parse) top_n=string",
            "audit",
            json!({
                "action": "parse",
                "audit_file": audit_path.display().to_string(),
                "top_n": "fifty"
            }),
        ),
        (
            "audit(parse) filter_reason=integer",
            "audit",
            json!({
                "action": "parse",
                "audit_file": audit_path.display().to_string(),
                "filter_reason": 123
            }),
        ),
    ];

    let requests: Vec<Value> = invalid_cases
        .iter()
        .enumerate()
        .map(|(idx, (_, tool, args))| tools_call_req((idx + 10) as u64, tool, args.clone()))
        .collect();
    let responses = call_mcp_stdio(&workspace, tmp.path(), &requests);

    for ((label, _, _), resp) in invalid_cases.iter().zip(responses.iter()) {
        let err = extract_mcp_error(resp).unwrap_or_else(|| {
            panic!("type-confused call `{label}` must be rejected, not silently accepted: {resp}")
        });
        assert!(
            !err.trim().is_empty(),
            "type-confused call `{label}` returned empty error message: {resp}"
        );
    }
}

#[test]
fn mcp_rejects_negative_top_n_malformed_ocel_negative_reclaim_and_admits_doctor_ocel() {
    let tmp = TempDir::new().expect("create tempdir");
    let workspace = tmp.path().join("workspace");
    let scan_root = workspace.join("scan-root");
    let doctor_ws = tmp.path().join("doctor-ws");
    fs::create_dir_all(&scan_root).expect("create scan_root");
    fs::create_dir_all(&doctor_ws).expect("create doctor_ws");

    let audit_path = seed_minimal_audit_ocel(&workspace);
    let receipt_path = seed_unsealed_receipt(&workspace);
    let plan_path = workspace.join("cleanup-plan.json");
    fs::write(
        &plan_path,
        json!({
            "version": 1,
            "created_unix": 1_700_000_000u64,
            "roots": [scan_root.display().to_string()],
            "deps": false,
            "aggressive": false,
            "items": [],
            "tool_roots": []
        })
        .to_string(),
    )
    .expect("write minimal plan fixture");

    let bad_objects_str = workspace.join("bad-objects-str.jsonocel");
    fs::write(&bad_objects_str, r#"{"objects": "not-an-array"}"#)
        .expect("write bad-objects-str fixture");

    let bad_objects_elem = workspace.join("bad-objects-elem.jsonocel");
    fs::write(&bad_objects_elem, r#"{"objects": [123]}"#).expect("write bad-objects-elem fixture");

    // (a) Negative top_n across audit(parse), plan(inspect), receipt(parse) +
    // (b) malformed OCEL objects shape in audit(parse) must return isError: true.
    let rejection_cases: Vec<(&str, &str, Value)> = vec![
        (
            "audit(parse, top_n: -1)",
            "audit",
            json!({
                "action": "parse",
                "audit_file": audit_path.display().to_string(),
                "top_n": -1
            }),
        ),
        (
            "plan(inspect, top_n: -1)",
            "plan",
            json!({
                "action": "inspect",
                "plan_file": plan_path.display().to_string(),
                "top_n": -1
            }),
        ),
        (
            "receipt(parse, top_n: -1)",
            "receipt",
            json!({
                "action": "parse",
                "receipt_file": receipt_path.display().to_string(),
                "top_n": -1
            }),
        ),
        (
            "audit(parse, objects='not-an-array')",
            "audit",
            json!({
                "action": "parse",
                "audit_file": bad_objects_str.display().to_string()
            }),
        ),
        (
            "audit(parse, objects=[123])",
            "audit",
            json!({
                "action": "parse",
                "audit_file": bad_objects_elem.display().to_string()
            }),
        ),
    ];

    let reqs: Vec<Value> = rejection_cases
        .iter()
        .enumerate()
        .map(|(idx, (_, tool, args))| tools_call_req((idx + 1) as u64, tool, args.clone()))
        .collect();
    let resps = call_mcp_stdio(&workspace, tmp.path(), &reqs);

    for ((label, _, _), resp) in rejection_cases.iter().zip(resps.iter()) {
        assert_eq!(
            resp["result"]["isError"],
            Value::Bool(true),
            "{label} must return tool result isError: true, got: {resp}"
        );
        let err = extract_mcp_error(resp)
            .unwrap_or_else(|| panic!("{label} must yield an error message: {resp}"));
        assert!(!err.trim().is_empty(), "{label} returned empty error text: {resp}");
    }

    // (c) Advance workflow to AUDIT_COMPLETE on an empty dir, then call
    // plan(build, max_reclaim_gb: -1.0) -> must return isError: true.
    let plan_reqs = vec![
        tools_call_req(
            100,
            "audit",
            json!({
                "action": "scan",
                "workspace": workspace.display().to_string(),
                "roots": [scan_root.display().to_string()]
            }),
        ),
        tools_call_req(
            101,
            "plan",
            json!({
                "action": "build",
                "workspace": workspace.display().to_string(),
                "max_reclaim_gb": -1.0
            }),
        ),
    ];
    let plan_resps = call_mcp_stdio(&workspace, tmp.path(), &plan_reqs);
    let _audit_ok = unwrap_tool_success_json(&plan_resps[0]);
    assert_eq!(
        plan_resps[1]["result"]["isError"],
        Value::Bool(true),
        "plan(build, max_reclaim_gb: -1.0) must return isError: true, got: {}",
        plan_resps[1]
    );
    let plan_err = extract_mcp_error(&plan_resps[1])
        .expect("plan(build, max_reclaim_gb: -1.0) must return an error");
    assert!(!plan_err.trim().is_empty());

    // (d) doctor(check: "ocel") is admitted and must not return "unknown action".
    let doc_req = tools_call_req(
        200,
        "doctor",
        json!({
            "workspace": doctor_ws.display().to_string(),
            "check": "ocel"
        }),
    );
    let doc_resps = call_mcp_stdio(&doctor_ws, tmp.path(), &[doc_req]);
    if let Some(err) = extract_mcp_error(&doc_resps[0]) {
        assert!(
            !err.to_lowercase().contains("unknown action"),
            "doctor(check: \"ocel\") must be recognized, got: {err}"
        );
    } else {
        let payload = unwrap_tool_success_json(&doc_resps[0]);
        assert_eq!(payload["state"], "DOCTOR_CHECK_COMPLETE");
        assert_eq!(payload["check"], "ocel");
    }
}
