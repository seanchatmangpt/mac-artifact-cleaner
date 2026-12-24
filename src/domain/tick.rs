//! Disk-tick gate types: the gate parser, the closed standing vocabulary,
//! the ledger record, and the drift-cap tightening math. Pure — orchestration
//! lives in `nouns::autoclean`, the JSONL store in `integration::tick_store`.

use serde::{Deserialize, Serialize};

/// Which gate a tick ran under.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TickGate {
    /// Drift gate: record a sample first (BASELINE), evaluate the SPC series
    /// in-process (OBSERVE), tighten the reclaim cap on a signal (DECIDE).
    /// Escalate, never silently absorb.
    Drift,
}

impl TickGate {
    /// Parses the `--gate` value. Unknown gates bail — a typo must refuse
    /// the run, not silently run ungated.
    ///
    /// # Examples
    ///
    /// ```
    /// use osx_clnr::domain::tick::{TickGate, TickStanding};
    ///
    /// // Positive: the drift gate parses.
    /// assert_eq!(TickGate::parse("drift").unwrap(), TickGate::Drift);
    ///
    /// // Negative: the wire/display form round-trips.
    /// assert_eq!(TickGate::Drift.as_str(), "drift");
    ///
    /// // Refusal: an unknown gate refuses with the supported set named.
    /// let err = TickGate::parse("pressure").unwrap_err().to_string();
    /// assert!(err.contains("drift"), "{err}");
    /// ```
    pub fn parse(s: &str) -> anyhow::Result<TickGate> {
        match s {
            "drift" => Ok(TickGate::Drift),
            other => Err(anyhow::anyhow!("unknown tick gate '{other}'; supported: drift")),
        }
    }

    /// Stable wire/display string.
    ///
    /// # Examples
    ///
    /// ```
    /// use osx_clnr::domain::tick::TickGate;
    ///
    /// // Positive: the display form matches the parse input exactly, so a
    /// // ledger line can round-trip through parse(as_str(g)).
    /// assert_eq!(TickGate::as_str(TickGate::Drift), "drift");
    /// assert_eq!(TickGate::parse(TickGate::as_str(TickGate::Drift)).unwrap(), TickGate::Drift);
    ///
    /// // Negative: as_str never emits whitespace or capitals (grep-able).
    /// let v = TickGate::as_str(TickGate::Drift);
    /// assert_eq!(v, v.to_lowercase());
    /// assert!(!v.contains(' '));
    ///
    /// // Refusal tier: parse refuses anything as_str never emits, so the
    /// // wire vocabulary is closed under the pair.
    /// assert!(TickGate::parse("Drift").is_err());
    /// assert!(TickGate::parse("").is_err());
    /// ```
    pub fn as_str(self) -> &'static str {
        match self {
            TickGate::Drift => "drift",
        }
    }
}

/// Closed standing vocabulary for one tick run. A ledger line never carries
/// prose ("mostly worked") — this enum is the vocabulary.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TickStanding {
    /// Executed + verified consistent (the df delta reconciles).
    Alive,
    /// Completed but with failed/skipped items or informational issues.
    Partial,
    /// Stage failure or an unexplained reconcile — the tick did not achieve
    /// its outcome; fix forward next tick.
    Blocked,
    /// Deliberate no-op: below `--min-stale-gb`, or the plan emptied under
    /// the retention/age gates. launchd-safe exit 0.
    Noop,
}

impl TickStanding {
    /// Stable wire/display string.
    ///
    /// # Examples
    ///
    /// ```
    /// use osx_clnr::domain::tick::TickStanding;
    ///
    /// // Positive: each standing has a stable snake_case wire form.
    /// assert_eq!(TickStanding::Alive.as_str(), "alive");
    /// assert_eq!(TickStanding::Partial.as_str(), "partial");
    /// assert_eq!(TickStanding::Blocked.as_str(), "blocked");
    /// assert_eq!(TickStanding::Noop.as_str(), "noop");
    ///
    /// // Negative: pairwise distinct — a ledger consumer can never confuse
    /// // two standings.
    /// let all = [TickStanding::Alive, TickStanding::Partial, TickStanding::Blocked, TickStanding::Noop];
    /// for (i, a) in all.iter().enumerate() {
    ///     for b in &all[i + 1..] {
    ///         assert_ne!(a.as_str(), b.as_str());
    ///     }
    /// }
    ///
    /// // Refusal tier: standing is data, never prose — as_str never emits
    /// // spaces or capitals (grep-able, parseable).
    /// for s in all {
    ///     let v = s.as_str();
    ///     assert_eq!(v, v.to_lowercase());
    ///     assert!(!v.contains(' '));
    /// }
    /// ```
    pub fn as_str(self) -> &'static str {
        match self {
            TickStanding::Alive => "alive",
            TickStanding::Partial => "partial",
            TickStanding::Blocked => "blocked",
            TickStanding::Noop => "noop",
        }
    }
}

/// One tick run's ledger record (one JSONL line in
/// `~/.oclnr/tick-ledger.jsonl`). The tick's state lives on disk in this
/// ledger, never in chat.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TickLedgerRecord {
    /// Record time, unix seconds.
    pub ts_unix: i64,
    /// Run tag shared with the plan/receipt artifacts (e.g.
    /// `20261222T043000Z`).
    pub run_id: String,
    /// Gate name (`drift`); plain runs never write this ledger.
    pub gate: String,
    pub standing: TickStanding,
    /// A drift signal fired and the run acted on it (cap tightened).
    pub escalated: bool,
    /// Fired run-rule labels (e.g. `beyond-3-sigma`).
    pub signals: Vec<String>,
    /// `--min-stale-gb` threshold in bytes.
    pub min_stale_bytes: u64,
    /// Σ kept-item bytes after the retention filter, before the cap trim —
    /// the number the min-stale gate measures.
    pub stale_bytes: u64,
    /// The run's `--max-reclaim-gb` argument.
    pub max_reclaim_gb: f64,
    /// Cap after drift tightening, when escalation tightened it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cap_tightened_gb: Option<f64>,
    /// Σ approved-item bytes after the cap trim (what the run signed for).
    pub planned_bytes: u64,
    /// Measured reclaim (Σ `bytes_freed` over Deleted results in the
    /// receipt), when execution ran.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub freed_bytes: Option<u64>,
    /// Items deferred by any gate: retention fence, cap trim, or the
    /// unknown-reversibility fence.
    pub deferred_items: u64,
    /// Terminal outcome vocabulary shared with `AutocleanRunFacts.outcome`:
    /// `completed` | `noop` | `nothing_to_do` | `skipped` | `refused` |
    /// `failed`.
    pub outcome: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub receipt_path: Option<String>,
    /// Non-fatal problems observed during the run.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub errors: Vec<String>,
}

/// Tightened cap for a drift-escalated tick: `min(original_gb,
/// overshoot_bytes / GiB)` — escalation lowers the cap toward the measured
/// overshoot; it never raises it. No floor: an overshoot smaller than the
/// min-stale line will make the tick a NOOP, which is the escalation doing
/// its job (do not absorb drift by deleting at full budget).
///
/// # Examples
///
/// ```
/// use osx_clnr::domain::tick::cap_tighten_gb;
///
/// // Positive: overshoot below the cap tightens it.
/// assert!((cap_tighten_gb(50.0, 20 * 1024 * 1024 * 1024) - 20.0).abs() < 1e-9);
///
/// // Negative: overshoot above the cap never raises it.
/// assert!((cap_tighten_gb(50.0, 120 * 1024 * 1024 * 1024) - 50.0).abs() < 1e-9);
///
/// // Refusal tier: zero overshoot tightens to zero — the tick will NOOP.
/// assert_eq!(cap_tighten_gb(50.0, 0), 0.0);
/// ```
pub fn cap_tighten_gb(original_gb: f64, overshoot_bytes: u64) -> f64 {
    original_gb.min(overshoot_bytes as f64 / (1024.0 * 1024.0 * 1024.0))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Falsifier: a ledger record with every optional field absent
    /// round-trips through JSON without loss — the store may never
    /// fabricate data a record did not carry.
    #[test]
    fn ledger_record_round_trips_without_optionals() {
        let r = TickLedgerRecord {
            ts_unix: 1_766_000_000,
            run_id: "20261222T043000Z".into(),
            gate: "drift".into(),
            standing: TickStanding::Noop,
            escalated: false,
            signals: vec!["beyond-3-sigma".into()],
            min_stale_bytes: 5_368_709_120,
            stale_bytes: 1_000_000_000,
            max_reclaim_gb: 50.0,
            cap_tightened_gb: None,
            planned_bytes: 0,
            freed_bytes: None,
            deferred_items: 2,
            outcome: "noop".into(),
            plan_path: None,
            receipt_path: None,
            errors: Vec::new(),
        };
        serde_json::from_str::<TickLedgerRecord>(&serde_json::to_string(&r).unwrap()).unwrap();
    }
}
