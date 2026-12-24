//! Drift CLI noun: the free-space SPC series (record / check / history).
//!
//! Exit-code contract (the repo's only `std::process::exit`, in `main.rs`):
//! 2 = drift signal (`DriftSignalError` in the error chain, launchd-gateable),
//! 1 = tool failure, 0 = in-control or insufficient series.

use std::path::Path;

use clap::Subcommand;

use crate::{
    domain::{
        affidavit_integration::{build_drift_affidavit, certify, serialize_receipt},
        ocel::{build_drift_record_ocel, DriftRecordFacts},
        r_projection::project_drift,
        spc::{evaluate_series, DriftSample, DriftSignalError, SpcVerdict},
    },
    integration::{
        drift_store,
        fs::{volume_space, write_or_dump_on_full, WriteOutcome},
        progress::human_bytes,
    },
};

#[derive(Subcommand, Debug)]
pub enum DriftAction {
    /// Record one free-space sample into the series (the tick's BASELINE
    /// step), writing OCEL + sealed affidavit + R-projection evidence.
    Record {
        /// Volume mount point (defaults to "/")
        #[arg(long, default_value = "/")]
        mount: String,
        /// Free-form note recorded with the sample
        #[arg(long)]
        note: Option<String>,
    },
    /// Evaluate the series against Western Electric run rules (exit 2 on a
    /// drift signal — launchd-gateable).
    Check {
        /// Volume mount point (defaults to "/")
        #[arg(long, default_value = "/")]
        mount: String,
    },
    /// Print the stored series and the computed I-MR limits.
    History {
        /// Volume mount point (defaults to "/")
        #[arg(long, default_value = "/")]
        mount: String,
        /// Print only the last N samples
        #[arg(long)]
        limit: Option<usize>,
    },
}

/// Reads the series for `mount` and evaluates the run rules. Shared with the
/// autoclean tick gate (WI 5) so the gate runs in-process — no subprocess
/// exit-code parsing.
pub fn check_series(mount: &str) -> anyhow::Result<SpcVerdict> {
    let (all, skipped) = drift_store::read_samples()?;
    if skipped > 0 {
        eprintln!("warning: {skipped} corrupt drift-sample line(s) skipped during read");
    }
    let series: Vec<DriftSample> = all.into_iter().filter(|s| s.mount == mount).collect();
    Ok(evaluate_series(&series))
}

pub fn handle(action: DriftAction) -> anyhow::Result<()> {
    match action {
        DriftAction::Record { mount, note } => record(&mount, note.as_deref()),
        DriftAction::Check { mount } => check(&mount),
        DriftAction::History { mount, limit } => history(&mount, limit),
    }
}

fn record(mount: &str, note: Option<&str>) -> anyhow::Result<()> {
    let vs = volume_space(Path::new(mount))?;
    let sample = DriftSample {
        ts_unix: chrono::Utc::now().timestamp(),
        available_bytes: vs.available,
        total_bytes: Some(vs.total),
        mount: mount.to_string(),
        note: note.map(str::to_string),
    };
    drift_store::append_sample(&sample)?;

    // Evidence chain: OCEL log, sealed affidavit, R-projection — every
    // native receipt writes its full evidence set, same as delete/thin.
    let (series, _) = drift_store::read_samples()?;
    let facts = DriftRecordFacts { sample: sample.clone(), series_len_after_append: series.len() };
    let log = build_drift_record_ocel(&facts);
    let json = serde_json::to_string_pretty(&log)?;
    let ocel_path =
        drift_store::drift_dir().join(format!("{}-drift-record.jsonocel", sample.ts_unix));
    match write_or_dump_on_full(&ocel_path, &json, "drift record OCEL")? {
        WriteOutcome::Written => {
            println!("Drift record OCEL evidence at: {}", ocel_path.display());
        }
        WriteOutcome::DumpedToStdout => {
            println!(
                "⚠️ Drift OCEL could NOT be written to disk — dumped to stdout above, no file at {}",
                ocel_path.display()
            );
        }
    }

    let affidavit_receipt = build_drift_affidavit(&sample)?;
    let verdict = certify(&affidavit_receipt);
    let affidavit_path = ocel_path.with_extension("affidavit.json");
    let affidavit_json =
        String::from_utf8(serialize_receipt(&affidavit_receipt)).unwrap_or_default();
    match write_or_dump_on_full(&affidavit_path, &affidavit_json, "drift affidavit receipt")? {
        WriteOutcome::Written => println!(
            "Affidavit receipt written to: {} (chain {}, certify: {})",
            affidavit_path.display(),
            affidavit_receipt.chain_hash,
            if verdict.accepted { "✅ ACCEPTED" } else { "❌ REJECTED" }
        ),
        WriteOutcome::DumpedToStdout => println!(
            "⚠️ Affidavit receipt could NOT be written to disk — dumped to stdout above (chain {}, certify: {})",
            affidavit_receipt.chain_hash,
            if verdict.accepted { "✅ ACCEPTED" } else { "❌ REJECTED" }
        ),
    }

    // R-projection pins the native OCEL file's exact bytes.
    if ocel_path.is_file() {
        let ctx = crate::integration::r_projection::context_for(
            &ocel_path,
            "oclnr-cli",
            "oclnr-drift:record",
            &format!("oclnr-drift:{mount}"),
            0,
        )?;
        let r = project_drift(&sample, &ctx);
        let out = crate::integration::r_projection::write_projection(&ocel_path, &r)?;
        println!("R-projection written to: {} (standing {})", out.display(), r.standing.value);
    }

    println!(
        "Recorded drift sample: {} available on {} (series now {} sample(s))",
        human_bytes(sample.available_bytes),
        mount,
        series.len()
    );
    Ok(())
}

fn check(mount: &str) -> anyhow::Result<()> {
    match check_series(mount)? {
        SpcVerdict::InsufficientSeries { have, need } => {
            println!(
                "No drift signal: series has {have} sample(s); {need} needed before run rules \
                 may fire. Keep recording."
            );
            Ok(())
        }
        SpcVerdict::InControl => {
            println!("No drift signal: series is in control (all Western Electric rules quiet).");
            Ok(())
        }
        SpcVerdict::Signal(signals) => {
            // Bare typed error — never .context()-wrapped — so main.rs can
            // downcast it and map to exit 2.
            Err(anyhow::Error::new(DriftSignalError { signals }))
        }
    }
}

fn history(mount: &str, limit: Option<usize>) -> anyhow::Result<()> {
    let (all, skipped) = drift_store::read_samples()?;
    if skipped > 0 {
        eprintln!("warning: {skipped} corrupt drift-sample line(s) skipped");
    }
    let mut series: Vec<DriftSample> = all.into_iter().filter(|s| s.mount == mount).collect();
    println!("Drift series for {}: {} sample(s)", mount, series.len());
    if let Some(n) = limit {
        let start = series.len().saturating_sub(n);
        series = series.split_off(start);
    }
    let values: Vec<f64> = series.iter().map(|s| s.available_bytes as f64).collect();
    match crate::domain::spc::imr_limits(&values) {
        Some(l) => println!(
            "I-MR limits: center {:.3}, sigma {:.3}, LCL {:.3}, UCL {:.3} (bytes)",
            l.center, l.sigma, l.lcl, l.ucl
        ),
        None => println!(
            "I-MR limits: not computable ({} sample(s); need >= 2 distinct for a moving range)",
            values.len()
        ),
    }
    for s in &series {
        println!(
            " {} {} available{}",
            chrono::DateTime::from_timestamp(s.ts_unix, 0)
                .map(|t| t.to_rfc3339())
                .unwrap_or_else(|| s.ts_unix.to_string()),
            human_bytes(s.available_bytes),
            s.note.as_ref().map(|n| format!(" (note: {n})")).unwrap_or_default()
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Falsifier: the shared series reader reports the young-series verdict —
    /// a mount with no stored samples can never fabricate a signal.
    #[test]
    fn missing_store_series_is_insufficient() {
        let verdict = check_series("/definitely-not-a-real-mount").unwrap();
        match verdict {
            SpcVerdict::InsufficientSeries { have, need } => {
                assert!(have == 0);
                assert!(need >= 8);
            }
            other => panic!("expected InsufficientSeries, got {other:?}"),
        }
    }
}
