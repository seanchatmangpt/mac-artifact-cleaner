//! Dev CLI noun implementation for emergency local cleanup.
//!
//! Provides an emergency lever to clean all builds and deps in a specific
//! directory (defaults to current directory) by disabling recency protections
//! and enabling aggressive/deps cleanup.

use std::path::PathBuf;

use colored::*;
use dialoguer::Confirm;

use crate::nouns::{delete, plan};

/// Converts an interactive confirmation prompt outcome into a fail-closed result.
fn resolve_confirm_outcome<E: std::fmt::Display>(
    outcome: Result<bool, E>,
    context_msg: &str,
) -> anyhow::Result<bool> {
    outcome.map_err(|e| anyhow::anyhow!("{context_msg}: {e}"))
}

pub fn handle(path: Option<PathBuf>) -> anyhow::Result<()> {
    println!("{}", "=====================================================".red().bold());
    println!("{}", "     osx-clnr DEV: Emergency Local Cleanup Lever     ".red().bold());
    println!("{}", "=====================================================".red().bold());
    if let Some(ref p) = path {
        println!("Target directory: {}", p.display());
    } else {
        println!("Target directory: ~ (Whole Computer Deep Scan)");
    }

    let plan_file = PathBuf::from("dev-cleanup-plan.json");
    let receipt_file = PathBuf::from("dev-deletion-receipt.json");

    println!("\n{}", "[1/2] Scanning for ALL deps and builds (ignoring recency)...".blue());
    plan::handle(plan::PlanAction::Build {
        root: path.map(|p| vec![p]).unwrap_or_default(),
        no_tmp_dirs: false,
        include_tmp_dirs: false,
        tmp_min_idle_hours: 4,
        deps: true,
        aggressive: true,
        ignore_recent_hours: 0, // EMERGENCY LEVER: Disable recency protection
        output: plan_file.clone(),
        include_global_caches: false,
        verbose: false,
        redact: false,
        verify_file_age: false,
    })?;

    // Read plan to show count
    let content = std::fs::read_to_string(&plan_file)?;
    let plan_data: crate::domain::plan::DeletionPlan = serde_json::from_str(&content)?;

    if plan_data.items.is_empty() {
        println!("\n{}", "🎉 No items to clean in this directory.".green());
        if let Err(e) = std::fs::remove_file(&plan_file) {
            eprintln!("warning: failed to remove {}: {}", plan_file.display(), e);
        }
        return Ok(());
    }

    println!(
        "\nFound {} items scheduled for emergency deletion.",
        plan_data.items.len().to_string().yellow()
    );

    let proceed = resolve_confirm_outcome(
        Confirm::new()
            .with_prompt("Do you want to proceed with emergency deletion?")
            .default(false)
            .interact(),
        "confirmation prompt failed; aborting emergency deletion",
    )?;

    if !proceed {
        println!(
            "{}",
            "Emergency cleanup aborted by user. Plan saved to dev-cleanup-plan.json".yellow()
        );
        return Ok(());
    }

    println!("\n{}", "[2/2] Executing strictly from authorized plan...".blue());
    delete::handle(delete::DeleteAction::Execute {
        plan: plan_file.clone(),
        receipt: receipt_file.clone(),
        yes: true,
        max_concurrent: None,
        thin_after: false,
        thin_urgency: 1,
        release_snapshots: false,
    })?;

    println!("\n{}", "=====================================================".green().bold());
    println!("{}", "🎉 Emergency cleanup complete!                        ".green().bold());
    println!("{}", "=====================================================".green().bold());

    let cleanup_artifacts = resolve_confirm_outcome(
        Confirm::new()
            .with_prompt("Clean up temporary dev artifact files (plan, receipt)?")
            .default(false)
            .interact(),
        "cleanup prompt failed; preserving dev artifacts",
    )?;

    if cleanup_artifacts {
        let _ = std::fs::remove_file(&plan_file);
        let _ = std::fs::remove_file(&receipt_file);
        println!("Cleaned up dev artifacts.");
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::resolve_confirm_outcome;

    #[test]
    fn resolve_confirm_outcome_accepts_explicit_yes() {
        let outcome = resolve_confirm_outcome::<std::io::Error>(Ok(true), "ctx");
        assert!(matches!(outcome, Ok(true)));
    }

    #[test]
    fn resolve_confirm_outcome_respects_explicit_no() {
        let outcome = resolve_confirm_outcome::<std::io::Error>(Ok(false), "ctx");
        assert!(matches!(outcome, Ok(false)));
    }

    #[test]
    fn resolve_confirm_outcome_fails_closed_on_prompt_error() {
        let err = std::io::Error::new(std::io::ErrorKind::UnexpectedEof, "eof");
        let outcome =
            resolve_confirm_outcome(Err(err), "cleanup prompt failed; preserving dev artifacts");
        assert!(outcome.is_err());
    }
}
