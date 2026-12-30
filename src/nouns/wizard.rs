//! Wizard CLI noun implementation for interactive maintenance.

use std::path::PathBuf;

use colored::*;
use dialoguer::Confirm;

use crate::nouns::{delete, exclusion, plan, snapshot};

/// Converts an interactive confirmation prompt outcome into a fail-closed result.
fn resolve_confirm_outcome<E: std::fmt::Display>(
    outcome: Result<bool, E>,
    context_msg: &str,
) -> anyhow::Result<bool> {
    outcome.map_err(|e| anyhow::anyhow!("{context_msg}: {e}"))
}

pub fn handle() -> anyhow::Result<()> {
    println!("{}", "=====================================================".blue().bold());
    println!("{}", "     osx-clnr Interactive Maintenance Wizard         ".blue().bold());
    println!("{}", "=====================================================".blue().bold());

    let plan_file = PathBuf::from("wizard-plan.json");
    let exclusion_script = PathBuf::from("wizard-tm-exclusions.sh");
    let receipt_file = PathBuf::from("wizard-receipt.json");

    println!("\n{}", "[1/4] Scanning disk & building deletion plan...".blue());
    plan::handle(plan::PlanAction::Build {
        root: vec![], // home + recognised temp dirs
        no_tmp_dirs: false,
        include_tmp_dirs: false,
        tmp_min_idle_hours: 4,
        deps: true,
        aggressive: false,
        ignore_recent_hours: 168,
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
        println!("\n{}", "🎉 No items to clean. You are already optimized!".green());
        return Ok(());
    }

    println!(
        "\nFound {} items scheduled for deletion.",
        plan_data.items.len().to_string().yellow()
    );

    let proceed = resolve_confirm_outcome(
        Confirm::new()
            .with_prompt("Do you want to proceed with exclusions and deletion?")
            .default(false)
            .interact(),
        "confirmation prompt failed; aborting without deleting",
    )?;

    if !proceed {
        println!("{}", "Maintenance aborted by user.".red());
        return Ok(());
    }

    println!("\n{}", "[2/4] Generating & applying Time Machine exclusions...".blue());
    exclusion::handle(exclusion::ExclusionAction::Plan {
        from: plan_file.clone(),
        output: exclusion_script.clone(),
        ocel: None,
    })?;

    exclusion::handle(exclusion::ExclusionAction::Apply { from: exclusion_script.clone() })?;

    println!("\n{}", "[3/4] Executing strictly from authorized plan...".blue());
    delete::handle(delete::DeleteAction::Execute {
        plan: plan_file.clone(),
        receipt: receipt_file.clone(),
        yes: true,
        max_concurrent: None,
        thin_after: false,
        thin_urgency: 1,
        release_snapshots: false,
    })?;

    println!("\n{}", "[4/4] APFS Snapshot Check...".blue());
    println!("If space hasn't freed up, it may be pinned by Time Machine snapshots.");
    let thin_snapshots = resolve_confirm_outcome(
        Confirm::new()
            .with_prompt(
                "Would you like to immediately thin local APFS snapshots to reclaim space?",
            )
            .default(false)
            .interact(),
        "snapshot-thin confirmation prompt failed; skipping snapshot thin",
    )?;

    if thin_snapshots {
        snapshot::handle(snapshot::SnapshotAction::Thin {
            mount: "/".to_string(),
            bytes: "100GB".to_string(), // Request a large amount to clear old ones
            receipt: None,
            ocel: None,
            redact: false,
        })?;
    }

    println!("\n{}", "=====================================================".green().bold());
    println!("{}", "🎉 Maintenance complete! You are safely optimized.    ".green().bold());
    println!("{}", "=====================================================".green().bold());

    // Cleanup temp files if desired, but we can leave them as receipts
    let cleanup_artifacts = resolve_confirm_outcome(
        Confirm::new()
            .with_prompt("Clean up temporary wizard artifact files (plan, script)?")
            .default(false)
            .interact(),
        "cleanup prompt failed; preserving wizard artifacts",
    )?;

    if cleanup_artifacts {
        let _ = std::fs::remove_file(&plan_file);
        let _ = std::fs::remove_file(&exclusion_script);
        println!("Cleaned up wizard artifacts.");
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
        let outcome = resolve_confirm_outcome(
            Err(err),
            "confirmation prompt failed; aborting without deleting",
        );
        assert!(outcome.is_err());
    }
}
