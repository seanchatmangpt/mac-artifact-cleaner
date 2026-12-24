//! CLI-level falsifiers for the `agents` noun, run against the real binary
//! with `HOME` isolated to a per-test tempdir. Nothing here touches the
//! operator's real agent residue or `~/.oclnr` state. All assertions are on
//! real process output and real file state (Chicago style; no-sleep law:
//! process exit + on-disk JSONL are the observables).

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
        .args(args)
        .output()
        .expect("failed to run oclnr binary");
    (
        out.status.code().expect("oclnr exited via signal, not a normal exit"),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

/// Backdates a file's mtime to 2023-11 so brain/ocel-hot walks land stale
/// (>48h old vs the scan's cutoff).
fn make_old(path: &Path) {
    let f = fs::OpenOptions::new().append(true).open(path).expect("open for backdating");
    f.set_times(
        std::fs::FileTimes::new()
            .set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000)),
    )
    .expect("backdate mtime");
}

/// The seeded residue-root paths a test asserts against (only the roots any
/// test reads; the other two seeded roots are exercised via the verdict table).
struct Seeded {
    brain: PathBuf,
    hot: PathBuf,
}

/// Seeds the four residue roots under the isolated home with the mtime
/// profile that produces each dispatch-law class.
fn seed_roots(home: &Path) -> Seeded {
    let brain_root = home.join(".gemini/antigravity-cli/brain");
    let f1 = brain_root.join("2026-01/sess.json");
    fs::create_dir_all(f1.parent().unwrap()).unwrap();
    fs::write(&f1, vec![0u8; 512]).unwrap();
    make_old(&f1);
    let db_root = home.join(".gemini/antigravity-cli/conversations");
    let f2 = db_root.join("chat.db");
    fs::create_dir_all(f2.parent().unwrap()).unwrap();
    fs::write(&f2, vec![0u8; 1024]).unwrap();
    let t1 = home.join(".claude/projects/-foo/conv.jsonl");
    fs::create_dir_all(t1.parent().unwrap()).unwrap();
    fs::write(&t1, vec![0u8; 512]).unwrap();
    let hot_root = home.join(".claude/dfcm/ocel-hot");
    let f4 = hot_root.join("x.jsonl");
    fs::create_dir_all(f4.parent().unwrap()).unwrap();
    fs::write(&f4, vec![0u8; 512]).unwrap();
    make_old(&f4);
    Seeded { brain: brain_root, hot: hot_root }
}

/// Empty isolated home: scan classifies nothing, appends one record, exit 0.
#[test]
fn scan_empty_home_is_zero_verdicts_and_one_record() {
    let tmp = TempDir::new().unwrap();
    let (code, stdout, _stderr) = run(tmp.path(), &["agents", "scan", "--json"]);
    assert_eq!(code, 0, "empty-home scan must be a clean no-op: {stdout}");
    let v: serde_json::Value =
        serde_json::from_str(stdout.trim()).expect("scan --json stdout is JSON");
    assert_eq!(v["verdicts"].as_array().unwrap().len(), 0);
    assert_eq!(v["candidates"].as_array().unwrap().len(), 0);
    let rec = tmp.path().join(".oclnr/agents/scans.jsonl");
    let body = fs::read_to_string(&rec).expect("scans.jsonl exists after scan");
    assert_eq!(body.lines().count(), 1, "exactly one record appended");
    serde_json::from_str::<serde_json::Value>(body.trim()).expect("record line is JSON");
}

/// The dispatch-law classification table, end to end: stale brain and stale
/// ocel-hot are the only tick candidates; conversations are human-decision;
/// chat transcripts are protected-never — all through the real binary.
#[test]
fn scan_classifies_per_dispatch_law_and_candidates_stay_stale_only() {
    let tmp = TempDir::new().unwrap();
    let s = seed_roots(tmp.path());
    let (code, stdout, _stderr) = run(tmp.path(), &["agents", "scan", "--json"]);
    assert_eq!(code, 0);
    let v: serde_json::Value =
        serde_json::from_str(stdout.trim()).expect("scan --json stdout is JSON");
    let verdicts = v["verdicts"].as_array().unwrap();
    assert_eq!(verdicts.len(), 4, "all four seeded roots scanned: {v}");
    let by_kind = |k: &str| verdicts.iter().find(|x| x["dir"]["kind"] == k).expect("kind present");
    assert_eq!(by_kind("brain")["class"], "stale_regenerable");
    assert_eq!(by_kind("brain")["bucket"], "tick_candidate");
    assert_eq!(by_kind("conversations")["class"], "human_decision");
    assert_eq!(by_kind("conversations")["bucket"], "report_only");
    assert_eq!(by_kind("chat_transcripts")["class"], "protected_never");
    assert_eq!(by_kind("ocel_hot")["class"], "stale_regenerable");
    assert_eq!(by_kind("ocel_hot")["bucket"], "tick_candidate");
    let candidates: Vec<&str> =
        v["candidates"].as_array().unwrap().iter().map(|x| x.as_str().unwrap()).collect();
    assert!(candidates.contains(&s.brain.to_str().unwrap()));
    assert!(candidates.contains(&s.hot.to_str().unwrap()));
    assert!(
        !candidates.iter().any(|p| p.contains("conversations")),
        "chat db root never a candidate"
    );
    assert!(
        !candidates.iter().any(|p| p.contains("projects")),
        "transcript root never a candidate"
    );
}

/// A prior scan record seeded two days back surfaces a positive growth rate
/// on the root whose file count grew, and each scan appends exactly one new
/// line (the baseline for the next measurement).
#[test]
fn prior_record_surfaces_growth_rate_and_series_grows() {
    let tmp = TempDir::new().unwrap();
    let s = seed_roots(tmp.path());
    let scans = tmp.path().join(".oclnr/agents/scans.jsonl");
    // Prior record two days back: brain had 1 file (sess.json); after the
    // extra file below the root holds 2 → rate = Δfiles/Δdays = 0.5.
    fs::create_dir_all(scans.parent().unwrap()).unwrap();
    let mut counts = serde_json::Map::new();
    counts.insert(s.brain.to_string_lossy().into_owned(), serde_json::json!(1u64));
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs()
        as i64;
    let prior = serde_json::json!({
        "ts_unix": now - 2 * 86_400,
        "counts": counts,
    });
    fs::write(&scans, format!("{prior}\n")).unwrap();
    // Grow the brain root by one file after the prior record.
    let extra = s.brain.join("extra.json");
    fs::write(&extra, vec![0u8; 256]).unwrap();
    let (code, stdout, _stderr) = run(tmp.path(), &["agents", "scan", "--json"]);
    assert_eq!(code, 0);
    let v: serde_json::Value =
        serde_json::from_str(stdout.trim()).expect("scan --json stdout is JSON");
    let brain = v["verdicts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|x| x["dir"]["kind"] == "brain")
        .expect("brain verdict present");
    let rate = brain["sessions_per_day"].as_f64().expect("rate surfaces when Δt >= 1 day");
    assert!(rate > 0.0, "growth must surface positive: {rate}");
    assert!((rate - 0.5).abs() < 0.01, "rate = 0.5 within clock-skew tolerance, got {rate}");
    let body = fs::read_to_string(&scans).unwrap();
    assert_eq!(body.lines().count(), 2, "series grew exactly one line");
}

/// `agents report`: chat trees are marked report-only, transcripts carry the
/// fence label, and no scan record is appended (observation, not baseline).
#[test]
fn report_marks_chat_trees_report_only() {
    let tmp = TempDir::new().unwrap();
    seed_roots(tmp.path());
    let (code, stdout, _stderr) = run(tmp.path(), &["agents", "report"]);
    assert_eq!(code, 0);
    assert!(stdout.contains("report-only"), "chat trees marked: {stdout}");
    assert!(stdout.contains("protected-never"), "fence label present: {stdout}");
    assert!(stdout.contains("chat-transcripts"), "kind label row present: {stdout}");
    assert!(stdout.contains("Tick candidates: 2"), "brain + ocel-hot stale = 2 nominees: {stdout}");
    let scans = tmp.path().join(".oclnr/agents/scans.jsonl");
    assert!(!scans.exists(), "report is observation only — never appends");
}
