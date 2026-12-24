//! Agent-residue observation: agent session trees are the largest unbounded
//! growth driver on this machine and were invisible to every noun. This is
//! the pure half: which residue families exist, how each maps to the
//! retention taxonomy (the dispatch law's never-nominate list), and the
//! session-growth math. The walk and its JSONL store live in the
//! integration layer. Zero OS-call access (the purity scanner matches
//! substrings, so even prose here avoids those tokens).

use std::{collections::BTreeMap, path::PathBuf};

use serde::{Deserialize, Serialize};

use crate::domain::retention::RetentionClass;

/// Which agent residue family a scanned directory belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentRootKind {
    /// Antigravity brain scratch (`~/.gemini/antigravity-cli/brain`) —
    /// stale-class regenerable per the dispatch law.
    Brain,
    /// Antigravity conversations (`~/.gemini/antigravity-cli/conversations`)
    /// — chat databases, user data, always human-decision.
    Conversations,
    /// Claude chat transcripts (`~/.claude/projects`) — chat history,
    /// protected, never nominate.
    ChatTranscripts,
    /// DFCM OCEL hot store (`~/.claude/dfcm/ocel-hot`) — stale-class
    /// regenerable per the dispatch law.
    OcelHot,
}

impl AgentRootKind {
    /// Stable kebab-case label for tables and JSON output.
    ///
    /// # Examples
    ///
    /// ```
    /// use osx_clnr::domain::agent_residue::AgentRootKind;
    ///
    /// // Positive: brain carries a stable label.
    /// assert_eq!(AgentRootKind::Brain.label(), "brain");
    /// // Negative: labels are pairwise distinct — a JSON consumer can
    /// // never confuse two families.
    /// assert_ne!(AgentRootKind::Brain.label(), AgentRootKind::OcelHot.label());
    /// // Refusal tier: every label is lowercase kebab-case so CLI and JSON
    /// // readers can grep without parsing.
    /// for k in [AgentRootKind::Brain, AgentRootKind::Conversations, AgentRootKind::ChatTranscripts, AgentRootKind::OcelHot] {
    ///     let l = k.label();
    ///     assert_eq!(l, l.to_lowercase());
    ///     assert!(!l.contains(' '));
    /// }
    /// ```
    pub fn label(self) -> &'static str {
        match self {
            AgentRootKind::Brain => "brain",
            AgentRootKind::Conversations => "conversations",
            AgentRootKind::ChatTranscripts => "chat-transcripts",
            AgentRootKind::OcelHot => "ocel-hot",
        }
    }
}

/// Observed facts for one residue directory (built by the integration walk).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct AgentResidueDir {
    /// Absolute residue-root path (an existing directory at scan time).
    pub path: PathBuf,
    pub kind: AgentRootKind,
    /// Regular files under the root (symlinks not counted, not followed).
    pub file_count: u64,
    /// Physical bytes (blocks × 512), matching the audit numbers.
    pub bytes: u64,
    /// Newest/oldest mtimes; `None` when the walk could not read any.
    pub newest_mtime_unix: Option<i64>,
    pub oldest_mtime_unix: Option<i64>,
}

/// One stored scan (one JSONL line in `~/.oclnr/agents/scans.jsonl`): the
/// per-directory file counts the next scan diffs against.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentScanRecord {
    pub ts_unix: i64,
    /// file_count by residue-dir path — the growth baseline.
    pub counts: BTreeMap<String, u64>,
}

/// What the unattended tick may do with this directory.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResidueBucket {
    /// Stale-regenerable: the tick may nominate via the receipted plan
    /// pipeline (never direct actuation).
    TickCandidate,
    /// Fresh residue or user-data/protected classes: report and queue.
    ReportOnly,
}

/// One classified residue directory: facts + class + bucket + growth rate.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct AgentResidueVerdict {
    pub dir: AgentResidueDir,
    pub class: RetentionClass,
    pub bucket: ResidueBucket,
    /// `(now_count − prior_count) / Δdays` against the prior stored scan.
    /// `None` when no prior record covers the path or Δdays < 1.
    pub sessions_per_day: Option<f64>,
}

/// Classifies one residue directory per the dispatch law:
///
/// - brain / ocel-hot: fresh (newest mtime inside the window) → FreshKeep;
///   stale → StaleRegenerable.
/// - chat databases (conversations) → HumanDecision always (user data).
/// - chat transcripts → ProtectedNever always (chat history, never
///   nominate).
/// - unknown mtimes (walk could not read any) → the fence: ProtectedNever —
///   staleness is an input to deletion authority, so an unprovable-stale
///   dir is never tick-eligible.
///
/// `stale_cutoff_unix` is `now − 48h` (the >48h age line, operator law).
///
/// # Examples
///
/// ```
/// use osx_clnr::domain::agent_residue::{classify_agent_residue, AgentRootKind};
/// use osx_clnr::domain::retention::RetentionClass;
/// # let cutoff = 1_766_000_000i64;
/// # let stale = cutoff - 86_400;
/// # let fresh = cutoff + 3_600;
///
/// // Positive: stale brain scratch is tick-eligible.
/// assert_eq!(classify_agent_residue(AgentRootKind::Brain, Some(stale), cutoff), RetentionClass::StaleRegenerable);
///
/// // Positive: stale ocel-hot too.
/// assert_eq!(classify_agent_residue(AgentRootKind::OcelHot, Some(stale), cutoff), RetentionClass::StaleRegenerable);
///
/// // Negative: fresh brain is report-only.
/// assert_eq!(classify_agent_residue(AgentRootKind::Brain, Some(fresh), cutoff), RetentionClass::FreshKeep);
///
/// // Refusal tier: chat databases are user data — always human-decision.
/// assert_eq!(classify_agent_residue(AgentRootKind::Conversations, Some(fresh), cutoff), RetentionClass::HumanDecision);
///
/// // Refusal tier: chat transcripts are never nominees.
/// assert_eq!(classify_agent_residue(AgentRootKind::ChatTranscripts, Some(stale), cutoff), RetentionClass::ProtectedNever);
///
/// // Refusal tier: unprovable staleness is the fence.
/// assert_eq!(classify_agent_residue(AgentRootKind::Brain, None, cutoff), RetentionClass::ProtectedNever);
/// ```
pub fn classify_agent_residue(
    kind: AgentRootKind,
    newest_mtime_unix: Option<i64>,
    stale_cutoff_unix: i64,
) -> RetentionClass {
    match kind {
        AgentRootKind::Brain | AgentRootKind::OcelHot => match newest_mtime_unix {
            Some(m) if m > stale_cutoff_unix => RetentionClass::FreshKeep,
            Some(_) => RetentionClass::StaleRegenerable,
            None => RetentionClass::ProtectedNever,
        },
        AgentRootKind::Conversations => RetentionClass::HumanDecision,
        AgentRootKind::ChatTranscripts => RetentionClass::ProtectedNever,
    }
}

/// The bucket is a pure function of the class: only tick-eligible classes
/// are tick candidates; everything else is report-only.
///
/// # Examples
///
/// ```
/// use osx_clnr::domain::agent_residue::{bucket_for, ResidueBucket};
/// use osx_clnr::domain::retention::RetentionClass;
///
/// // Positive: tick-eligible class maps to the tick candidate bucket.
/// assert_eq!(bucket_for(RetentionClass::StaleRegenerable), ResidueBucket::TickCandidate);
/// // Negative: fresh residue is report-only.
/// assert_eq!(bucket_for(RetentionClass::FreshKeep), ResidueBucket::ReportOnly);
/// // Refusal tier: the fence class is report-only — never a candidate.
/// assert_eq!(bucket_for(RetentionClass::ProtectedNever), ResidueBucket::ReportOnly);
/// ```
pub fn bucket_for(class: RetentionClass) -> ResidueBucket {
    if class.is_tick_eligible() {
        ResidueBucket::TickCandidate
    } else {
        ResidueBucket::ReportOnly
    }
}

/// Tick-nomination paths: stale-regenerable paths only. Chat classes are
/// never candidates — this is the dispatch law as a return value.
///
/// # Examples
///
/// ```
/// # use std::path::PathBuf;
/// use osx_clnr::domain::agent_residue::{plan_candidates, AgentResidueDir, AgentResidueVerdict, AgentRootKind, ResidueBucket};
/// use osx_clnr::domain::retention::RetentionClass;
///
/// # fn verdict(path: &str, kind: AgentRootKind, class: RetentionClass) -> AgentResidueVerdict {
/// # AgentResidueVerdict {
/// #     dir: AgentResidueDir {
/// #         path: PathBuf::from(path), kind,
/// #         file_count: 1, bytes: 1,
/// #         newest_mtime_unix: None, oldest_mtime_unix: None,
/// #     },
/// #     class,
/// #     bucket: if class.is_tick_eligible() { ResidueBucket::TickCandidate } else { ResidueBucket::ReportOnly },
/// #     sessions_per_day: None,
/// # }
/// # }
/// // Positive: stale-regenerable paths are the only candidates.
/// let vs = vec![
///     verdict("/h/.gemini/antigravity-cli/brain", AgentRootKind::Brain, RetentionClass::StaleRegenerable),
///     verdict("/h/.claude/projects", AgentRootKind::ChatTranscripts, RetentionClass::ProtectedNever),
/// ];
/// assert_eq!(plan_candidates(&vs), vec![PathBuf::from("/h/.gemini/antigravity-cli/brain")]);
///
/// // Negative: no candidates from an all-report-only set.
/// let vs = vec![
///     verdict("/h/brain", AgentRootKind::Brain, RetentionClass::FreshKeep),
///     verdict("/h/db", AgentRootKind::Conversations, RetentionClass::HumanDecision),
/// ];
/// assert!(plan_candidates(&vs).is_empty());
///
/// // Refusal tier: empty input, empty candidates — the fn invents nothing.
/// assert!(plan_candidates(&[]).is_empty());
/// ```
pub fn plan_candidates(verdicts: &[AgentResidueVerdict]) -> Vec<PathBuf> {
    verdicts.iter().filter(|v| v.class.is_tick_eligible()).map(|v| v.dir.path.clone()).collect()
}

/// `(now_count − prior_count) / Δdays` against the prior stored scan.
/// Returns `None` when there is no prior record, the prior record lacks the
/// path, or Δdays < 1 (back-to-back scans must not fabricate a rate).
///
/// # Examples
///
/// ```
/// # use std::collections::BTreeMap;
/// # use std::path::PathBuf;
/// use osx_clnr::domain::agent_residue::{sessions_per_day, AgentResidueDir, AgentScanRecord, AgentRootKind};
///
/// # fn dir(path: &str, count: u64) -> AgentResidueDir {
/// # AgentResidueDir {
/// #     path: PathBuf::from(path), kind: AgentRootKind::Brain,
/// #     file_count: count, bytes: 0,
/// #     newest_mtime_unix: None, oldest_mtime_unix: None,
/// # }
/// # }
/// let mut counts = BTreeMap::new();
/// counts.insert("/h/brain".to_string(), 10u64);
/// let prior = AgentScanRecord { ts_unix: 1_766_000_000, counts };
///
/// // Positive: 10 → 13 files over 2 days = 1.5 sessions/day.
/// let now = 1_766_000_000 + 2 * 86_400;
/// assert!((sessions_per_day(now, Some(&prior), &dir("/h/brain", 13)).unwrap() - 1.5).abs() < 1e-9);
///
/// // Negative: no prior record → no rate.
/// assert_eq!(sessions_per_day(now, None, &dir("/h/brain", 13)), None);
///
/// // Refusal tier: sub-day Δt must not fabricate a rate.
/// let too_soon = 1_766_000_000 + 3_600;
/// assert_eq!(sessions_per_day(too_soon, Some(&prior), &dir("/h/brain", 13)), None);
/// ```
pub fn sessions_per_day(
    now_unix: i64,
    prior: Option<&AgentScanRecord>,
    dir: &AgentResidueDir,
) -> Option<f64> {
    let prior = prior?;
    let prior_count = *prior.counts.get(dir.path.to_string_lossy().as_ref())?;
    let days = (now_unix - prior.ts_unix).max(0) as f64 / 86_400.0;
    if days < 1.0 {
        return None;
    }
    Some((dir.file_count as f64 - prior_count as f64) / days)
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;

    fn verdict_fixture(
        path: &str,
        kind: AgentRootKind,
        class: RetentionClass,
    ) -> AgentResidueVerdict {
        AgentResidueVerdict {
            dir: AgentResidueDir {
                path: PathBuf::from(path),
                kind,
                file_count: 3,
                bytes: 900,
                newest_mtime_unix: Some(1_766_000_000),
                oldest_mtime_unix: Some(1_766_000_000),
            },
            class,
            bucket: bucket_for(class),
            sessions_per_day: None,
        }
    }

    /// Falsifier: an all-stale brain scan with a prior record surfaces the
    /// measured growth rate instead of leaving it unset.
    #[test]
    fn verdict_growth_rate_surfaces_against_prior() {
        let mut counts = BTreeMap::new();
        counts.insert("/h/brain".to_string(), 10u64);
        let prior = AgentScanRecord { ts_unix: 1_766_000_000, counts };
        let mut d =
            verdict_fixture("/h/probes", AgentRootKind::Brain, RetentionClass::StaleRegenerable);
        d.dir.path = PathBuf::from("/h/brain");
        let rate = sessions_per_day(1_766_000_000 + 86_400, Some(&prior), &d.dir).unwrap();
        assert!((rate - (3.0 - 10.0)).abs() < 1e-9);
    }
}
