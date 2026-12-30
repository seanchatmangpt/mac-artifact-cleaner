//! Receipt CLI noun implementation.

use std::path::PathBuf;

use anyhow::Context as _;
use clap::Subcommand;

use crate::domain::{
    affidavit_integration as affidavit, plan::DeletionPlan, receipt::DeletionReceipt,
};

#[derive(Subcommand, Debug)]
pub enum ReceiptAction {
    /// Verify the contents, integrity, and filesystem consistency of a deletion receipt
    Verify {
        /// Path to the deletion receipt
        #[arg(short, long)]
        receipt: PathBuf,
        /// Optional path to the original deletion plan to check correlation
        #[arg(short, long)]
        plan: Option<PathBuf>,
        /// Tolerant delta reconciliation (Fork B): when a snapshot sidecar
        /// (`<stem>-snapshot-receipt.jsonocel` or `<stem>.thin.json`)
        /// exists beside the receipt, the measured df delta must witness
        /// either the freed claim or freed + snapshot reclaim within this
        /// tolerance, or verify fails. No sidecar -> legacy behavior.
        #[arg(long, default_value_t = 0.10)]
        reconcile_tolerance: f64,
    },
    /// Summarize the outcomes recorded in a deletion receipt
    Summarize {
        /// Path to the deletion receipt
        #[arg(short, long)]
        receipt: PathBuf,
    },
    /// Build (and optionally persist) an affidavit `core/v1` provenance receipt
    /// from a deletion receipt, then run the 7-stage certify pipeline over it.
    Certify {
        /// Path to the deletion receipt
        #[arg(short, long)]
        receipt: PathBuf,
        /// Optional path to write the sealed affidavit receipt (canonical JSON)
        #[arg(short, long)]
        out: Option<PathBuf>,
    },
}

pub fn handle(action: ReceiptAction) -> anyhow::Result<()> {
    match action {
        ReceiptAction::Verify { receipt, plan, reconcile_tolerance } => {
            let content = std::fs::read_to_string(&receipt)?;
            let receipt_data: DeletionReceipt = serde_json::from_str(&content)?;

            let plan_data = if let Some(plan_path) = plan {
                let plan_content = std::fs::read_to_string(plan_path)?;
                let p: DeletionPlan = serde_json::from_str(&plan_content)?;
                Some(p)
            } else {
                None
            };

            println!("Verifying deletion receipt: {}", receipt.display());
            let report = crate::integration::fs::verify_receipt_on_disk_snapshot_aware(
                &receipt_data,
                plan_data.as_ref(),
            );

            // Affidavit provenance: build the sealed core/v1 chain from this
            // receipt and certify it through the 7-stage pipeline. This is a
            // structural witness (the receipt was not forged or hand-edited),
            // complementary to the filesystem-consistency report above.
            let affidavit_receipt = affidavit::build_deletion_affidavit(&receipt_data)?;
            let verdict = affidavit::certify(&affidavit_receipt);

            // If a sealed affidavit file was persisted alongside this receipt
            // (by `receipt certify`), compare its stored chain_hash against
            // the one we just recomputed. A prior hand-edit of that file
            // (or the receipt it was sealed from) must surface as a
            // chain_integrity failure rather than being silently ignored.
            let affidavit_path = receipt.with_extension("affidavit.json");
            let stored = read_stored_chain_hash(&affidavit_path)?;
            let verdict = affidavit::verify_chain_hash(
                verdict,
                affidavit_receipt.chain_hash.as_hex(),
                Some(stored.as_str()),
            );
            print_verdict(&verdict);

            if report.is_consistent && verdict.accepted {
                println!(
                    "✅ Receipt verification passed: all records are consistent with disk state."
                );
                for issue in &report.issues {
                    println!(
                        " ℹ️ [{:?}] {}: {}",
                        issue.issue_type,
                        issue.path.display(),
                        issue.message
                    );
                }
                // Fork B: tolerant delta reconciliation against snapshot
                // sidecars — byte-identical legacy behavior when no sidecar
                // exists beside this receipt.
                reconcile_verify(&receipt, &receipt_data, reconcile_tolerance)?;
                Ok(())
            } else {
                println!("\n==================================================");
                println!(" RECEIPT VERIFICATION ISSUES ");
                println!("==================================================");
                for issue in &report.issues {
                    let mark = if issue.issue_type.is_informational() { "ℹ️ " } else { "❌" };
                    println!(
                        " {mark} [{:?}] {}: {}",
                        issue.issue_type,
                        issue.path.display(),
                        issue.message
                    );
                }
                println!("==================================================");
                if !verdict.accepted {
                    anyhow::bail!(
                        "Receipt verification failed: affidavit chain_integrity rejected — {}\n\nSuggestions:\n - Review the issues listed above for details\n - Do not treat this receipt as certified\n - Re-run `oclnr delete execute` from a fresh plan if the receipt is unrecoverable",
                        verdict.reason
                    );
                }
                anyhow::bail!(
                    "Receipt verification failed with {} consistency issues.\n\nSuggestions:\n - Review the issues listed above for details\n - Verify no external process modified the filesystem during deletion\n - Re-run `oclnr delete execute` from a fresh plan if the receipt is unrecoverable",
                    report
                        .issues
                        .iter()
                        .filter(|i| !i.issue_type.is_informational())
                        .count()
                );
            }
        }
        ReceiptAction::Summarize { receipt } => {
            let content = std::fs::read_to_string(&receipt)?;
            let receipt_data: DeletionReceipt = serde_json::from_str(&content)?;
            println!("\n==================================================");
            println!(" DELETION RECEIPT SUMMARY ");
            println!("==================================================");
            println!(" Receipt Version: {}", receipt_data.execution_record.version);
            println!(
                " Plan Created: {}",
                chrono::DateTime::from_timestamp(
                    receipt_data.execution_record.plan_created_unix as i64,
                    0
                )
                .map(|dt| dt.to_rfc3339())
                .unwrap_or_else(|| receipt_data.execution_record.plan_created_unix.to_string())
            );
            println!(
                " Execution Started: {}",
                chrono::DateTime::from_timestamp(
                    receipt_data.execution_record.execution_started_unix as i64,
                    0
                )
                .map(|dt| dt.to_rfc3339())
                .unwrap_or_else(|| receipt_data
                    .execution_record
                    .execution_started_unix
                    .to_string())
            );
            println!(
                " Execution Ended: {}",
                chrono::DateTime::from_timestamp(
                    receipt_data.execution_record.execution_completed_unix as i64,
                    0
                )
                .map(|dt| dt.to_rfc3339())
                .unwrap_or_else(|| receipt_data
                    .execution_record
                    .execution_completed_unix
                    .to_string())
            );
            println!(
                " Elapsed Time: {} seconds",
                receipt_data
                    .execution_record
                    .execution_completed_unix
                    .saturating_sub(receipt_data.execution_record.execution_started_unix)
            );
            println!(" Total Items: {}", receipt_data.execution_record.results.len());

            let mut deleted = 0;
            let mut skipped = 0;
            let mut failed = 0;
            let mut refused = 0;

            for r in &receipt_data.execution_record.results {
                match r.status {
                    crate::domain::receipt::DeletionStatus::Deleted => deleted += 1,
                    crate::domain::receipt::DeletionStatus::SkippedMissing => skipped += 1,
                    crate::domain::receipt::DeletionStatus::Failed => failed += 1,
                    crate::domain::receipt::DeletionStatus::Refused => refused += 1,
                }
            }

            println!(" • Deleted: {}", deleted);
            println!(" • Skipped: {}", skipped);
            println!(" • Failed: {}", failed);
            println!(" • Refused: {}", refused);
            println!("==================================================");
            Ok(())
        }
        ReceiptAction::Certify { receipt, out } => {
            let content = std::fs::read_to_string(&receipt)?;
            let receipt_data: DeletionReceipt = serde_json::from_str(&content)?;

            let affidavit_receipt = affidavit::build_deletion_affidavit(&receipt_data)?;
            let verdict = affidavit::certify(&affidavit_receipt);

            // If a sealed affidavit file already exists at the canonical
            // location (from a prior `receipt certify` run), treat its
            // chain_hash as the provenance claim and compare it against what
            // we just recomputed. A mismatch means the receipt or the
            // affidavit file was hand-edited after the original seal, and
            // must reject rather than silently re-certifying the tamper.
            let canonical_affidavit_path = receipt.with_extension("affidavit.json");
            let stored_chain_hash: Option<String> = if out.is_some() {
                match std::fs::read_to_string(&canonical_affidavit_path) {
                    Ok(raw) => Some(parse_stored_chain_hash(&raw, &canonical_affidavit_path)?),
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
                    Err(e) => {
                        return Err(e).with_context(|| {
                            format!(
                                "failed to read affidavit sidecar {}",
                                canonical_affidavit_path.display()
                            )
                        });
                    }
                }
            } else {
                Some(read_stored_chain_hash(&canonical_affidavit_path)?)
            };
            let verdict = match stored_chain_hash.as_deref() {
                Some(stored) => affidavit::verify_chain_hash(
                    verdict,
                    affidavit_receipt.chain_hash.as_hex(),
                    Some(stored),
                ),
                // Initial bootstrap minting (`out.is_some()` and no canonical
                // sidecar exists yet): skip chain-hash comparison while still
                // enforcing the base `verdict.accepted` from `certify`.
                None => verdict,
            };

            println!("Certifying affidavit provenance for: {}", receipt.display());
            println!(" Chain hash (core/v1): {}", affidavit_receipt.chain_hash);
            println!(" Content address: {}", affidavit::content_address(&affidavit_receipt)?);
            println!(" Events: {}", affidavit_receipt.events.len());
            print_verdict(&verdict);

            if verdict.accepted {
                if let Some(out_path) = out {
                    // Persist canonical (sorted-key) JSON so the receipt is
                    // byte-stable and re-verifiable by upstream `affi verify`.
                    let bytes = affidavit::serialize_receipt(&affidavit_receipt)?;
                    std::fs::write(&out_path, &bytes)?;
                    println!("\nAffidavit receipt written to: {}", out_path.display());
                }
                Ok(())
            } else {
                anyhow::bail!(
                    "Affidavit certification REJECTED: {}\n\nSuggestions:\n - Review the rejection reason above\n - Re-run `oclnr receipt verify` to check receipt consistency\n - Do not treat the deletion as certified until this is resolved",
                    verdict.reason
                );
            }
        }
    }
}

/// Parse and extract the stored `chain_hash` string from a JSON affidavit sidecar.
fn parse_stored_chain_hash(raw: &str, path: &std::path::Path) -> anyhow::Result<String> {
    let val: serde_json::Value = serde_json::from_str(raw)
        .with_context(|| format!("corrupt JSON in affidavit sidecar {}", path.display()))?;
    match val.get("chain_hash") {
        Some(serde_json::Value::String(s)) => Ok(s.clone()),
        Some(other) => anyhow::bail!("non-string chain_hash in {} (got {})", path.display(), other),
        None => anyhow::bail!("missing chain_hash in {}", path.display()),
    }
}

/// Read and extract the stored `chain_hash` from an affidavit sidecar file.
fn read_stored_chain_hash(path: &std::path::Path) -> anyhow::Result<String> {
    let raw = std::fs::read_to_string(path)
        .with_context(|| format!("failed to read affidavit sidecar {}", path.display()))?;
    parse_stored_chain_hash(&raw, path)
}

/// Render an affidavit [`Verdict`](crate::domain::affidavit::Verdict) as a
/// per-stage table plus the final ACCEPT/REJECT line.
fn print_verdict(verdict: &affidavit::Verdict) {
    println!("\n==================================================");
    println!(" AFFIDAVIT CERTIFICATION ({}) ", verdict.profile.as_str());
    println!("==================================================");
    for outcome in &verdict.outcomes {
        let mark = if outcome.passed { "✅" } else { "❌" };
        println!(" {} {:<18} {}", mark, outcome.stage, outcome.detail);
    }
    println!("--------------------------------------------------");
    if verdict.accepted {
        println!(" VERDICT: ✅ ACCEPTED — {}", verdict.reason);
    } else {
        println!(" VERDICT: ❌ REJECTED — {}", verdict.reason);
    }
    println!("==================================================");
}

/// Fork B: tolerant delta reconciliation for `receipt verify --reconcile-tolerance`.
/// Reads the snapshot sidecar beside the receipt (`<stem>-snapshot-receipt.jsonocel`
/// first, then `<stem>.thin.json`), sums the thin iterations' free-byte pairs,
/// and requires the measured df delta to witness the freed claim (or freed +
/// snapshot reclaim) within tolerance. No sidecar -> legacy behavior (Ok, no line).
/// `Unexplained` bails — an unexplained delta fails verify.
fn reconcile_verify(
    receipt: &std::path::Path,
    r: &DeletionReceipt,
    tolerance: f64,
) -> anyhow::Result<()> {
    use crate::domain::{
        receipt::{reconcile_delta, ReconcileVerdict},
        time::SnapshotThinReceipt,
    };
    let claimed: u64 = r
        .execution_record
        .results
        .iter()
        .filter(|x| matches!(x.status, crate::domain::receipt::DeletionStatus::Deleted))
        .map(|x| x.bytes_freed)
        .sum();
    if claimed == 0 {
        return Ok(());
    }
    let stem = receipt.file_stem().and_then(|s| s.to_str()).unwrap_or("deletion");
    let snap_sidecar = receipt.with_file_name(format!("{stem}-snapshot-receipt.jsonocel"));
    let thin_sidecar = receipt.with_extension("thin.json");
    let sidecar = [snap_sidecar, thin_sidecar].into_iter().find(|p| p.exists());
    let Some(path) = sidecar else {
        return Ok(());
    };
    let content = std::fs::read_to_string(&path)?;
    let thin: SnapshotThinReceipt = serde_json::from_str(&content)
        .map_err(|e| anyhow::anyhow!("parsing snapshot sidecar {}: {e}", path.display()))?;
    let snap_reclaimed: u64 = thin
        .iterations
        .iter()
        .filter_map(|i| match (i.free_bytes_before, i.free_bytes_after) {
            (Some(a), Some(b)) => Some(b.saturating_sub(a)),
            _ => None,
        })
        .sum();
    let verdict = reconcile_delta(
        claimed,
        snap_reclaimed,
        r.execution_record.available_before,
        r.execution_record.available_after,
        tolerance,
    );
    match verdict {
        ReconcileVerdict::Explained { basis } => {
            let tag = if basis == "freed+snapshot" { "[Freed][SnapshotReleased]" } else { "[Freed]" };
            println!(
                "Reconciled: {tag} basis={basis} (claimed {claimed} B freed + {snap_reclaimed} B snapshot-reclaimed; sidecar {})",
                path.display()
            );
            Ok(())
        }
        ReconcileVerdict::Unexplained => anyhow::bail!(
            "Reconcile FAILED [Unexplained]: the measured free-space delta explains neither the freed claim ({claimed} B) nor freed + snapshot reclaim (+{snap_reclaimed} B) within tolerance {tolerance} — see the sidecar at {}",
            path.display()
        ),
        ReconcileVerdict::NotApplicable => Ok(()),
    }
}
