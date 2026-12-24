//! I-MR statistical-process-control run rules over a free-space series —
//! the pure brain of the `drift` noun.
//!
//! The series is individual measurements (one free-space sample per tick).
//! Control limits follow the standard I-MR chart: center = mean,
//! sigma-hat = MR-bar / 1.128, individuals limits center -/+ 3 sigma-hat,
//! MR UCL = 3.267 * MR-bar (D4, n=2). Run rules are the Western Electric
//! rules carried in the operator dispatch: any point beyond 3 sigma,
//! 2-of-3 beyond 2 sigma same side, 4-of-5 beyond 1 sigma same side,
//! 8 consecutive same side of center.
//!
//! A constant series (MR-bar = 0) admits no honest limits and evaluates
//! [`SpcVerdict::InControl`] — the documented no-signal edge:
//! information-free input carries no bits, and minting a signal from
//! nothing is a false alarm. This is a documented outcome, not a refusal:
//! the series is well-formed, it just carries zero information.
//!
//! Pure: zero OS-call access (the purity scanner matches substrings, so
//! even prose here avoids those tokens).

use std::fmt;

use serde::{Deserialize, Serialize};

/// Minimum samples before any Western Electric rule is allowed to fire.
/// WE handbook practice: rules need enough samples for stable limits.
pub const MIN_SERIES_LEN: usize = 8;

/// The Western Electric run rules this module evaluates.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WeRule {
    /// One point beyond 3 sigma from center.
    Beyond3Sigma,
    /// Two of three consecutive points beyond 2 sigma, same side.
    TwoOfThreeBeyond2Sigma,
    /// Four of five consecutive points beyond 1 sigma, same side.
    FourOfFiveBeyond1Sigma,
    /// Eight consecutive points on one side of center.
    EightSameSide,
}

impl WeRule {
    /// Stable, lowercase-kebab-case label used in stdout, stderr, and the
    /// exit-2 DRIFT SIGNAL report.
    ///
    /// # Examples
    ///
    /// ```
    /// use osx_clnr::domain::spc::WeRule;
    ///
    /// // Positive: each rule has a stable label.
    /// assert_eq!(WeRule::Beyond3Sigma.label(), "beyond-3-sigma");
    /// // Negative: the label is the rule's own, never a different rule's.
    /// assert_ne!(WeRule::Beyond3Sigma.label(), WeRule::EightSameSide.label());
    /// // Refusal tier: every rule label is lowercase kebab-case, so a
    /// // launchd job or cron reader can grep stderr without parsing.
    /// for rule in [
    ///     WeRule::Beyond3Sigma,
    ///     WeRule::TwoOfThreeBeyond2Sigma,
    ///     WeRule::FourOfFiveBeyond1Sigma,
    ///     WeRule::EightSameSide,
    /// ] {
    ///     let label = rule.label();
    ///     assert_eq!(label, label.to_lowercase());
    /// }
    /// ```
    pub fn label(self) -> &'static str {
        match self {
            WeRule::Beyond3Sigma => "beyond-3-sigma",
            WeRule::TwoOfThreeBeyond2Sigma => "2-of-3-beyond-2-sigma",
            WeRule::FourOfFiveBeyond1Sigma => "4-of-5-beyond-1-sigma",
            WeRule::EightSameSide => "8-same-side",
        }
    }
}

/// One Western Electric violation, located in the series.
#[derive(Debug, Clone, PartialEq)]
pub struct DriftSignal {
    /// Which run rule fired.
    pub rule: WeRule,
    /// Index of the first sample in the violating window.
    pub window_start: usize,
    /// Human-readable detail (values + limits, dot-formatted).
    pub detail: String,
}

/// Typed carrier for the exit-2 contract: `drift check` returns this bare
/// (never `.context()`-wrapped) so `main.rs` can downcast it in the anyhow
/// chain and map to exit code 2 — "drift signal", launchd-gateable.
/// Nothing outside `drift check` may construct it.
#[derive(Debug, Clone)]
pub struct DriftSignalError {
    pub signals: Vec<DriftSignal>,
}

impl fmt::Display for DriftSignalError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "drift signal(s): ")?;
        for (i, s) in self.signals.iter().enumerate() {
            if i > 0 {
                write!(f, "; ")?;
            }
            write!(f, "{} at sample {} ({})", s.rule.label(), s.window_start, s.detail)?;
        }
        write!(f, " (Western Electric run rules over I-MR limits)")
    }
}

impl std::error::Error for DriftSignalError {}

/// I-MR control limits over individual measurements.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ImrLimits {
    /// Series mean.
    pub center: f64,
    /// Estimated sigma (MR-bar / 1.128).
    pub sigma: f64,
    /// Lower control limit (center - 3 sigma).
    pub lcl: f64,
    /// Upper control limit (center + 3 sigma).
    pub ucl: f64,
    /// Mean moving range.
    pub mr_bar: f64,
    /// MR chart upper limit (3.267 * MR-bar, D4 for n=2).
    pub mr_ucl: f64,
}

/// The verdict of a run-rule evaluation over a free-space series.
#[derive(Debug, Clone, PartialEq)]
pub enum SpcVerdict {
    /// Fewer than [`MIN_SERIES_LEN`] samples: no rule is allowed to fire.
    /// Not a failure — the series is young; keep recording.
    InsufficientSeries { have: usize, need: usize },
    /// All rules quiet.
    InControl,
    /// At least one rule fired; carries every violated rule.
    Signal(Vec<DriftSignal>),
}

/// Computes I-MR control limits over `samples`.
///
/// Returns `None` when there are fewer than 2 samples (no moving range
/// exists) or when every sample is identical (MR-bar = 0 — no honest
/// sigma can be estimated; see the module docs for the no-signal edge).
///
/// # Examples
///
/// ```
/// use osx_clnr::domain::spc::imr_limits;
///
/// // Positive: exact limits over 8 samples.
/// let limits = imr_limits(&[10.0, 12.0, 11.0, 13.0, 12.0, 14.0, 13.0, 15.0]).unwrap();
/// assert!((limits.center - 12.5).abs() < 1e-9);
/// assert!((limits.mr_bar - 11.0 / 7.0).abs() < 1e-9);
/// assert!((limits.sigma - (11.0 / 7.0) / 1.128).abs() < 1e-9);
/// assert!((limits.lcl - (12.5 - 3.0 * (11.0 / 7.0) / 1.128)).abs() < 1e-9);
/// assert!((limits.ucl - (12.5 + 3.0 * (11.0 / 7.0) / 1.128)).abs() < 1e-9);
/// assert!((limits.mr_ucl - 3.267 * (11.0 / 7.0)).abs() < 1e-9);
///
/// // Negative: a single sample has no moving range.
/// assert!(imr_limits(&[42.0]).is_none());
///
/// // Refusal: a constant series admits no honest sigma — None, never
/// // limits with a zero sigma (a zero sigma would flag every point).
/// assert!(imr_limits(&[5.0; 8]).is_none());
/// ```
pub fn imr_limits(samples: &[f64]) -> Option<ImrLimits> {
    if samples.len() < 2 {
        return None;
    }
    let center: f64 = samples.iter().sum::<f64>() / samples.len() as f64;
    let mr_sum: f64 = samples.windows(2).map(|w| (w[1] - w[0]).abs()).sum();
    let mr_bar = mr_sum / (samples.len() - 1) as f64;
    if mr_bar == 0.0 {
        return None;
    }
    let sigma = mr_bar / 1.128;
    Some(ImrLimits {
        center,
        sigma,
        lcl: center - 3.0 * sigma,
        ucl: center + 3.0 * sigma,
        mr_bar,
        mr_ucl: 3.267 * mr_bar,
    })
}

/// Evaluates Western Electric run rules over a free-space series.
///
/// Reports one [`DriftSignal`] per violated rule (first violating window),
/// or [`SpcVerdict::InControl`] when all rules stay quiet.
///
/// # Examples
///
/// ```
/// use osx_clnr::domain::spc::{evaluate, SpcVerdict, WeRule, MIN_SERIES_LEN};
///
/// // Positive: 8 alternating samples stay in control.
/// let ok = [100.0, 101.0, 100.0, 101.0, 100.0, 101.0, 100.0, 101.0];
/// assert_eq!(evaluate(&ok), SpcVerdict::InControl);
///
/// // Negative: a 40 GB-class drop after an in-control baseline signals.
/// let drifted = [100.0, 101.0, 100.0, 101.0, 100.0, 101.0, 100.0, 101.0, 40.0];
/// let SpcVerdict::Signal(signals) = evaluate(&drifted) else {
///     panic!("expected a signal");
/// };
/// assert!(signals.iter().any(|s| s.rule == WeRule::Beyond3Sigma));
///
/// // Refusal: below MIN_SERIES_LEN no rule may fire.
/// assert_eq!(
///     evaluate(&[1.0, 2.0, 3.0]),
///     SpcVerdict::InsufficientSeries { have: 3, need: MIN_SERIES_LEN }
/// );
///
/// // Refusal edge: a constant series carries no information — InControl,
/// // never a fabricated signal.
/// assert_eq!(evaluate(&[5.0; 8]), SpcVerdict::InControl);
/// ```
pub fn evaluate(samples: &[f64]) -> SpcVerdict {
    if samples.len() < MIN_SERIES_LEN {
        return SpcVerdict::InsufficientSeries { have: samples.len(), need: MIN_SERIES_LEN };
    }
    let Some(limits) = imr_limits(samples) else {
        return SpcVerdict::InControl;
    };
    let mut signals = Vec::new();

    // Rule 1: any point beyond 3 sigma (outside [LCL, UCL]).
    if let Some(idx) = samples.iter().position(|&x| x < limits.lcl || x > limits.ucl) {
        let x = samples[idx];
        let side = if x < limits.lcl { "below LCL" } else { "above UCL" };
        signals.push(DriftSignal {
            rule: WeRule::Beyond3Sigma,
            window_start: idx,
            detail: format!(
                "sample {idx} ({x:.3}) {side} {:.3}",
                if x < limits.lcl { limits.lcl } else { limits.ucl }
            ),
        });
    }

    // Rule 2: 2 of 3 consecutive beyond 2 sigma, same side.
    let two = 2.0 * limits.sigma;
    let r2 = samples.windows(3).enumerate().find_map(|(i, w)| {
        let above = w.iter().filter(|&&x| x > limits.center + two).count();
        let below = w.iter().filter(|&&x| x < limits.center - two).count();
        (above >= 2).then_some((i, "above")).or_else(|| (below >= 2).then_some((i, "below")))
    });
    if let Some((i, side)) = r2 {
        signals.push(DriftSignal {
            rule: WeRule::TwoOfThreeBeyond2Sigma,
            window_start: i,
            detail: format!("2 of 3 consecutive samples beyond 2 sigma {side} center"),
        });
    }

    // Rule 3: 4 of 5 consecutive beyond 1 sigma, same side.
    let one = limits.sigma;
    let r3 = samples.windows(5).enumerate().find_map(|(i, w)| {
        let above = w.iter().filter(|&&x| x > limits.center + one).count();
        let below = w.iter().filter(|&&x| x < limits.center - one).count();
        (above >= 4).then_some((i, "above")).or_else(|| (below >= 4).then_some((i, "below")))
    });
    if let Some((i, side)) = r3 {
        signals.push(DriftSignal {
            rule: WeRule::FourOfFiveBeyond1Sigma,
            window_start: i,
            detail: format!("4 of 5 consecutive samples beyond 1 sigma {side} center"),
        });
    }

    // Rule 4: 8 consecutive on one side of center.
    let r4 = samples.windows(8).enumerate().find_map(|(i, w)| {
        (w.iter().all(|&x| x > limits.center))
            .then_some((i, "above"))
            .or_else(|| (w.iter().all(|&x| x < limits.center)).then_some((i, "below")))
    });
    if let Some((i, side)) = r4 {
        signals.push(DriftSignal {
            rule: WeRule::EightSameSide,
            window_start: i,
            detail: format!("8 consecutive samples {side} center ({:.3})", limits.center),
        });
    }

    if signals.is_empty() {
        SpcVerdict::InControl
    } else {
        SpcVerdict::Signal(signals)
    }
}

/// Evaluates the run rules over a stored [`DriftSample`] series (the
/// free-space bytes are the measurements).
///
/// # Examples
///
/// ```
/// use osx_clnr::domain::spc::{evaluate_series, DriftSample, SpcVerdict};
///
/// let sample = |bytes: u64| DriftSample {
///     ts_unix: 0,
///     available_bytes: bytes,
///     total_bytes: None,
///     mount: "/".into(),
///     note: None,
/// };
/// let ok: Vec<DriftSample> = [100u64, 101, 100, 101, 100, 101, 100, 101]
///     .into_iter()
///     .map(|gb| sample(gb * 1024 * 1024 * 1024))
///     .collect();
///
/// // Positive: a stable series stays in control.
/// assert_eq!(evaluate_series(&ok), SpcVerdict::InControl);
///
/// // Negative: bytes are the measurements — a big drop in bytes signals.
/// let mut drifted = ok.clone();
/// drifted.push(sample(40u64 * 1024 * 1024 * 1024));
/// assert!(matches!(evaluate_series(&drifted), SpcVerdict::Signal(_)));
///
/// // Refusal: an empty stored series is insufficient, not a signal.
/// assert_eq!(
///     evaluate_series(&[]),
///     SpcVerdict::InsufficientSeries { have: 0, need: 8 }
/// );
/// ```
pub fn evaluate_series(samples: &[DriftSample]) -> SpcVerdict {
    let values: Vec<f64> = samples.iter().map(|s| s.available_bytes as f64).collect();
    evaluate(&values)
}

/// Free-space overshoot below the center line, for cap tightening on a
/// drift signal: how many bytes the latest sample sits below center.
///
/// # Examples
///
/// ```
/// use osx_clnr::domain::spc::{drift_overshoot_bytes, imr_limits};
///
/// let limits = imr_limits(&[10.0, 12.0, 11.0, 13.0, 12.0, 14.0, 13.0, 15.0]).unwrap();
///
/// // Positive: latest below center yields a positive overshoot.
/// assert_eq!(drift_overshoot_bytes(&limits, 9.0), 3);
///
/// // Negative: latest at/above center yields zero (never negative).
/// assert_eq!(drift_overshoot_bytes(&limits, 12.5), 0);
/// assert_eq!(drift_overshoot_bytes(&limits, 20.0), 0);
/// ```
pub fn drift_overshoot_bytes(limits: &ImrLimits, latest_free: f64) -> u64 {
    (limits.center - latest_free).max(0.0) as u64
}

/// One recorded free-space observation (one JSONL line in
/// `~/.oclnr/drift/samples.jsonl`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DriftSample {
    /// Sample time, unix seconds.
    pub ts_unix: i64,
    /// Available bytes on the mount at sample time.
    pub available_bytes: u64,
    /// Total volume bytes, when the volume reports it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total_bytes: Option<u64>,
    /// Volume mount the sample was taken against.
    pub mount: String,
    /// Free-form note (e.g. "tick baseline").
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Falsifier: every rule's label is pairwise-distinct — a collision
    /// would make the exit-2 report ambiguous about which rule fired.
    #[test]
    fn we_rule_labels_are_pairwise_distinct() {
        let rules = [
            WeRule::Beyond3Sigma,
            WeRule::TwoOfThreeBeyond2Sigma,
            WeRule::FourOfFiveBeyond1Sigma,
            WeRule::EightSameSide,
        ];
        for (i, a) in rules.iter().enumerate() {
            for b in rules.iter().skip(i + 1) {
                assert_ne!(a.label(), b.label(), "{a:?} and {b:?} share a label");
            }
        }
    }

    /// Falsifier: DriftSignalError's Display names every fired rule label —
    /// a launchd supervisor greps stderr for these labels.
    #[test]
    fn error_display_names_every_rule_label() {
        let err = DriftSignalError {
            signals: vec![
                DriftSignal {
                    rule: WeRule::Beyond3Sigma,
                    window_start: 8,
                    detail: "sample 8 below LCL".into(),
                },
                DriftSignal {
                    rule: WeRule::EightSameSide,
                    window_start: 0,
                    detail: "8 consecutive below".into(),
                },
            ],
        };
        let text = err.to_string();
        assert!(text.contains("beyond-3-sigma"));
        assert!(text.contains("8-same-side"));
        assert!(text.contains("at sample 8"));
    }

    /// Falsifier: rule 4 needs a full 8-sample window — 7 consecutive on one
    /// side must never mint an EightSameSide signal. The co-firing R1 proves
    /// the series was evaluated at all, so the quiet R4 is not vacuous.
    #[test]
    fn eight_same_side_needs_eight_not_seven() {
        // 7 identical points above center, then 1 below. Limits: center
        // 100.75, mr-bar 2/7, sigma ~0.253 — the 99 lands below LCL, so R1
        // fires, but the only 8-sample window is mixed, so R4 stays quiet.
        let mut s = vec![101.0; 7];
        s.push(99.0);
        let SpcVerdict::Signal(signals) = evaluate(&s) else {
            panic!("expected the step change to signal");
        };
        assert!(!signals.iter().any(|sig| sig.rule == WeRule::EightSameSide));
        assert!(signals.iter().any(|sig| sig.rule == WeRule::Beyond3Sigma));
    }

    /// Falsifier: serde round-trip preserves every field of a sample,
    /// including the optional ones (skip_serializing_if must not lose data).
    #[test]
    fn drift_sample_round_trips() {
        let s = DriftSample {
            ts_unix: 1_766_000_000,
            available_bytes: 172 * 1024 * 1024 * 1024,
            total_bytes: Some(994 * 1024 * 1024 * 1024),
            mount: "/".into(),
            note: Some("tick baseline".into()),
        };
        let line = serde_json::to_string(&s).unwrap();
        let back: DriftSample = serde_json::from_str(&line).unwrap();
        assert_eq!(back, s);
    }
}
