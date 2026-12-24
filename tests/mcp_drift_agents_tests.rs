//! MCP-surface falsifiers for the WI 6 `drift` + `agents` tools.
//!
//! HOME-isolation hazard: the MCP handlers spawn the real `oclnr` subprocess
//! which inherits THIS test process's environment, so the isolated `HOME`
//! must be set on the process (`std::env::set_var`), not merely passed to a
//! `Command`. `set_var` is process-global, so tests sharing it must run
//! serially — the static `Mutex` below enforces that; do not parallelize
//! these tests (they also share the per-process cwd assumption of the
//! runner's `which`/co-located binary resolution).

use std::sync::Mutex;

use osx_clnr::mcp::OsxClnrMcpServer;
use serde_json::{json, Value};
use tempfile::TempDir;

static SERIAL: Mutex<()> = Mutex::new(());

/// `call_tool` wraps its JSON payload as MCP `content[0].text`. Unwrap the
/// envelope so assertions index the tool's actual output.
fn unwrap_tool_json(envelope: &Value) -> Value {
    let text =
        envelope["content"][0]["text"].as_str().expect("tool result should have content[0].text");
    serde_json::from_str(text).expect("content[0].text should be valid JSON")
}

/// Empty series: `drift check` returns the verdict as data —
/// `insufficient_series`, state complete, empty signals — never an MCP error.
#[test]
fn drift_check_on_empty_series_is_insufficient_payload() {
    let _g = SERIAL.lock().unwrap();
    let tmp = TempDir::new().unwrap();
    std::env::set_var("HOME", tmp.path());
    let mut server = OsxClnrMcpServer::new(tmp.path().to_path_buf()).unwrap();
    let out = server
        .call_tool("drift", Some(json!({"action": "check", "mount": "/"})))
        .expect("insufficient series is data, not an error");
    let v = unwrap_tool_json(&out);
    assert_eq!(v["state"], "DRIFT_CHECK_COMPLETE");
    assert_eq!(v["verdict"], "insufficient_series");
    assert_eq!(v["signals"], json!([]));
}

/// `drift record` then `history`: the sample lands in the isolated home's
/// samples.jsonl and history names the mount with the sample count.
#[test]
fn drift_record_then_history_shows_the_sample() {
    let _g = SERIAL.lock().unwrap();
    let tmp = TempDir::new().unwrap();
    std::env::set_var("HOME", tmp.path());
    let mut server = OsxClnrMcpServer::new(tmp.path().to_path_buf()).unwrap();
    let out = server
        .call_tool(
            "drift",
            Some(json!({"action": "record", "mount": tmp.path().display().to_string()})),
        )
        .expect("record on a real tempdir mount succeeds");
    let v = unwrap_tool_json(&out);
    assert_eq!(v["state"], "DRIFT_RECORD_COMPLETE");

    let samples = std::fs::read_to_string(tmp.path().join(".oclnr/drift/samples.jsonl"))
        .expect("sample appended under isolated HOME");
    assert_eq!(samples.lines().count(), 1, "exactly one sample line: {samples}");

    let out = server
        .call_tool(
            "drift",
            Some(json!({"action": "history", "mount": tmp.path().display().to_string()})),
        )
        .expect("history on a recorded series succeeds");
    let v = unwrap_tool_json(&out);
    assert_eq!(v["state"], "DRIFT_HISTORY_COMPLETE");
    assert!(v["raw"].as_str().unwrap().contains("Drift series for"), "history names mount: {v}");
}

/// `agents scan --json` through the MCP surface: seeded stale brain (3 days
/// old) classifies tick-candidate; seeded chat transcripts under
/// `.claude/projects` never surface as candidates.
#[test]
fn agents_scan_surfaces_classification_and_candidates_json() {
    let _g = SERIAL.lock().unwrap();
    let tmp = TempDir::new().unwrap();
    std::env::set_var("HOME", tmp.path());
    // Stale brain dir (stale-regenerable, tick-candidate).
    let brain = tmp.path().join(".gemini/antigravity-cli/brain/s1");
    std::fs::create_dir_all(&brain).unwrap();
    std::fs::write(brain.join("scratch.bin"), vec![0u8; 4096]).unwrap();

    // Chat transcripts (protected-never, report-only).
    let projects = tmp.path().join(".claude/projects/-Users-sac-proj");
    std::fs::create_dir_all(&projects).unwrap();
    std::fs::write(projects.join("session.jsonl"), b"transcript\n").unwrap();

    // Backdate the tree files so brain is provably stale (newest mtime
    // line) and chat stays protected regardless.
    let old = std::time::SystemTime::now() - std::time::Duration::from_secs(3 * 86_400);
    for f in [brain.join("scratch.bin"), projects.join("session.jsonl")] {
        let fh = std::fs::OpenOptions::new().append(true).open(&f).unwrap();
        fh.set_times(std::fs::FileTimes::new().set_modified(old)).unwrap();
    }

    let mut server = OsxClnrMcpServer::new(tmp.path().to_path_buf()).unwrap();
    let out = server
        .call_tool("agents", Some(json!({"action": "scan"})))
        .expect("agents scan over seeded roots succeeds");
    let v = unwrap_tool_json(&out);
    assert_eq!(v["state"], "AGENTS_SCAN_COMPLETE");

    // The CLI's --json payload passed through inside `raw`.
    let payload: Value =
        serde_json::from_str(v["raw"].as_str().expect("raw is the parsed JSON payload"))
            .expect("raw carries parseable scan JSON");
    let candidates: Vec<String> = payload["candidates"]
        .as_array()
        .expect("candidates array present")
        .iter()
        .map(|c| c.as_str().expect("candidate is a path string").to_string())
        .collect();
    assert!(
        candidates.iter().any(|c| c.contains(".gemini/antigravity-cli/brain")),
        "stale brain is a candidate: {candidates:?}"
    );
    assert!(
        !candidates.iter().any(|c| c.contains(".claude/projects")),
        "chat transcripts never candidates: {candidates:?}"
    );
    // Scans ledger grew under the isolated home.
    let scans = std::fs::read_to_string(tmp.path().join(".oclnr/agents/scans.jsonl"))
        .expect("scans.jsonl appended under isolated HOME");
    assert_eq!(scans.lines().count(), 1, "one scan record: {scans}");
}

/// Unknown action on either tool is a typed MCP error (InvalidInput class),
/// not a panic and not a silent pass.
#[test]
fn unknown_action_on_drift_is_a_typed_error() {
    let _g = SERIAL.lock().unwrap();
    let tmp = TempDir::new().unwrap();
    std::env::set_var("HOME", tmp.path());
    let mut server = OsxClnrMcpServer::new(tmp.path().to_path_buf()).unwrap();
    let out = server
        .call_tool("drift", Some(json!({"action": "nonsense"})))
        .expect("unknown action returns an envelope, not a transport error");
    // Unknown actions surface as `isError: true` in the tool-result envelope
    // with a message naming the tool + action — typed failure, never a panic.
    assert_eq!(out["isError"], json!(true), "envelope flags the failure: {out}");
    let text = out["content"][0]["text"].as_str().expect("error text present");
    assert!(
        text.contains("unknown action") && text.contains("drift"),
        "error names the tool and action: {text}"
    );
}
