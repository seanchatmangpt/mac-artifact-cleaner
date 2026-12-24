//! Agents CLI noun: agent-residue observation (report / scan).
//!
//! Dispatch law, as code: chat-history classes (`.claude/projects`
//! transcripts, antigravity conversations) are observation surfaces —
//! report-only, never nomination candidates. Only stale-regenerable classes
//! (stale brain, stale ocel-hot) surface as candidates, and even those flow
//! through the receipted plan pipeline (plan build → approve → delete
//! execute), never direct actuation.

use std::collections::BTreeMap;

use clap::Subcommand;
use serde::Serialize;

use crate::{
    domain::agent_residue::{
        bucket_for, classify_agent_residue, plan_candidates, sessions_per_day, AgentResidueVerdict,
        AgentScanRecord, ResidueBucket,
    },
    integration::{
        agent_residue::{append_scan_record, latest_scan_record, scan_agent_residue},
        progress::human_bytes,
    },
};

/// The dispatch-law staleness line: residue newer than this window is
/// FreshKeep; older is StaleRegenerable (brain/ocel-hot only).
const STALE_WINDOW_HOURS: i64 = 48;

#[derive(Subcommand, Debug)]
pub enum AgentsAction {
    /// Human table of agent-residue roots (observation only — chat trees are
    /// marked report-only and are never candidates).
    Report,
    /// Walk residue roots, classify per the dispatch law, append one scan
    /// record to the growth series, and print verdicts + candidates.
    Scan {
        /// Machine-readable verdict JSON instead of the human summary.
        #[arg(long)]
        json: bool,
    },
}

pub fn handle(action: AgentsAction) -> anyhow::Result<()> {
    match action {
        AgentsAction::Report => report(),
        AgentsAction::Scan { json } => scan(json),
    }
}

/// Builds live verdicts: walk every existing residue root, classify at
/// `now − 48h`, and rate growth against the prior stored scan record.
fn build_verdicts(
    now_unix: i64,
    prior: Option<&AgentScanRecord>,
) -> anyhow::Result<Vec<AgentResidueVerdict>> {
    let dirs = scan_agent_residue()?;
    let cutoff = now_unix - STALE_WINDOW_HOURS * 3600;
    Ok(dirs
        .into_iter()
        .map(|dir| {
            let class = classify_agent_residue(dir.kind, dir.newest_mtime_unix, cutoff);
            AgentResidueVerdict {
                sessions_per_day: sessions_per_day(now_unix, prior, &dir),
                dir,
                class,
                bucket: bucket_for(class),
            }
        })
        .collect())
}

/// scan: walk + classify + append one growth record + print verdicts.
fn scan(json: bool) -> anyhow::Result<()> {
    let now = chrono::Utc::now().timestamp();
    let prior = latest_scan_record()?;
    let verdicts = build_verdicts(now, prior.as_ref())?;
    append_scan_record(&AgentScanRecord {
        ts_unix: now,
        counts: verdicts
            .iter()
            .map(|v| (v.dir.path.to_string_lossy().into_owned(), v.dir.file_count))
            .collect::<BTreeMap<String, u64>>(),
    })?;
    let candidates = plan_candidates(&verdicts);
    if json {
        let out = ScanOutput { now_unix: now, verdicts: &verdicts, candidates: &candidates };
        println!("{}", serde_json::to_string_pretty(&out)?);
    } else {
        print_summary(&verdicts, &candidates, true);
    }
    Ok(())
}

/// JSON payload for `agents scan --json`.
#[derive(Serialize)]
struct ScanOutput<'a> {
    now_unix: i64,
    verdicts: &'a [AgentResidueVerdict],
    /// Dispatch-law candidates: stale-regenerable paths only. Chat classes
    /// never appear here; downstream plan build decides anything.
    candidates: &'a [std::path::PathBuf],
}

/// Report-only vs candidate marking for the human tables.
fn bucket_word(bucket: ResidueBucket) -> &'static str {
    match bucket {
        ResidueBucket::TickCandidate => "tick-candidate",
        ResidueBucket::ReportOnly => "report-only",
    }
}

/// Human summary shared by `report` and `scan` (non-JSON mode).
fn print_summary(
    verdicts: &[AgentResidueVerdict],
    candidates: &[std::path::PathBuf],
    is_scan: bool,
) {
    println!(
        "Agent residue (staleness line: newest mtime older than {}h makes brain/ocel-hot stale)",
        STALE_WINDOW_HOURS
    );
    for v in verdicts {
        let growth = v.sessions_per_day.map(|r| format!(" {r:+.1} files/day")).unwrap_or_default();
        println!(
            " {:<16} {:>6} files {:>9} {:<18} {}{}",
            v.dir.kind.label(),
            v.dir.file_count,
            human_bytes(v.dir.bytes),
            v.class.label(),
            bucket_word(v.bucket),
            growth
        );
    }
    println!(
        "Tick candidates: {} (stale-regenerable only; chat classes never nominated)",
        candidates.len()
    );
    if is_scan {
        println!(
            "Scan record appended to {} (baseline for the next growth measurement)",
            crate::integration::agent_residue::scans_path().display()
        );
    }
}

/// report: live walk, human table, no store append.
fn report() -> anyhow::Result<()> {
    let now = chrono::Utc::now().timestamp();
    let prior = latest_scan_record()?;
    let verdicts = build_verdicts(now, prior.as_ref())?;
    print_summary(&verdicts, &plan_candidates(&verdicts), false);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Falsifier: the two bucket words are pairwise distinct so a human
    /// reading the table can never confuse a nominee with a protected tree.
    #[test]
    fn bucket_words_are_pairwise_distinct() {
        assert_ne!(
            bucket_word(ResidueBucket::TickCandidate),
            bucket_word(ResidueBucket::ReportOnly)
        );
        assert_eq!(bucket_word(ResidueBucket::TickCandidate), "tick-candidate");
    }
}
