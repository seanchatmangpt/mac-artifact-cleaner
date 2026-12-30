//! CLI Nouns module registering subcommands.

pub mod agents;
pub mod artifact;
pub mod audit;
pub mod autoclean;
pub mod backup;
pub mod brew;
pub mod completion;
pub mod daemon;
pub mod dedupe;
pub mod delete;
pub mod dev;
pub mod docker;
pub mod doctor;
pub mod drift;
pub mod emergency;
pub mod exclusion;
pub mod github;
pub mod monitor;
pub mod ocel;
pub mod plan;
pub mod privacy;
pub mod receipt;
pub mod snapshot;
pub mod tool_roots;
pub mod tools;
pub mod wizard;
pub mod wpm;
pub mod wpm_use_cases;
pub mod xcode;

use std::{path::PathBuf, sync::OnceLock};

use clap::{Parser, Subcommand};

use crate::domain::policy::OclnrPolicy;

pub static POLICY: OnceLock<OclnrPolicy> = OnceLock::new();

#[derive(Parser, Debug)]
#[command(
    name = "oclnr",
    version,
    about = "Pentecost: macOS developer disk auditor and cleanup utility"
)]
pub struct Cli {
    #[command(subcommand)]
    pub command: Command,
    /// Optional path to a custom OCLNR.yaml policy file
    #[arg(long)]
    pub policy: Option<PathBuf>,
}

#[derive(Subcommand, Debug)]
pub enum Command {
    // ... (rest of commands)
    /// Interactive maintenance wizard (Audit -> Plan -> Delete -> Thin)
    #[command(alias = "clean")]
    Wizard,
    /// Emergency local cleanup for the current directory
    Dev {
        /// Optional specific path to clean instead of current directory
        #[arg(value_name = "PATH")]
        path: Option<PathBuf>,
    },
    /// Generate shell completions
    Completion {
        #[command(subcommand)]
        action: completion::CompletionAction,
    },
    /// Audit actions
    Audit {
        #[command(subcommand)]
        action: audit::AuditAction,
    },
    /// Artifact actions
    Artifact {
        #[command(subcommand)]
        action: artifact::ArtifactAction,
    },
    /// Plan actions
    Plan {
        #[command(subcommand)]
        action: plan::PlanAction,
    },
    /// Delete actions
    Delete {
        #[command(subcommand)]
        action: delete::DeleteAction,
    },
    /// Receipt actions
    Receipt {
        #[command(subcommand)]
        action: receipt::ReceiptAction,
    },
    /// Doctor diagnostics
    Doctor {
        #[command(subcommand)]
        action: doctor::DoctorAction,
    },
    /// Snapshot actions
    Snapshot {
        #[command(subcommand)]
        action: snapshot::SnapshotAction,
    },
    /// Emergency low-disk reclaim (works when the volume is critically full)
    Emergency {
        /// Volume mount point (defaults to "/")
        #[arg(long, default_value = "/")]
        mount: String,
        /// Actually delete; default is a dry-run preview
        #[arg(long)]
        yes: bool,
        /// Optional receipt path (written only if space allows afterward)
        #[arg(long)]
        receipt: Option<PathBuf>,
    },
    /// Duplicate-file measurement for APFS clone dedupe (read-only)
    Dedupe {
        #[command(subcommand)]
        action: dedupe::DedupeAction,
    },
    /// Exclusion actions
    Exclusion {
        #[command(subcommand)]
        action: exclusion::ExclusionAction,
    },
    /// Tool roots actions
    #[command(name = "tool-roots")]
    ToolRoots {
        #[command(subcommand)]
        action: tool_roots::ToolRootsAction,
    },
    /// OCEL v2 actions
    Ocel {
        #[command(subcommand)]
        action: ocel::OcelAction,
    },
    /// Privacy actions
    Privacy {
        #[command(subcommand)]
        action: privacy::PrivacyAction,
    },
    /// wasm4pm process mining capabilities (Pillars 1-4)
    Wpm {
        #[command(subcommand)]
        action: wpm::WpmAction,
    },
    /// GitHub wrapper actions
    Github {
        #[command(subcommand)]
        action: github::GithubAction,
    },
    /// Docker container runtime scan
    Docker {
        #[command(subcommand)]
        action: docker::DockerAction,
    },
    /// Agent-residue observation (report / scan — chat trees report-only)
    Agents {
        #[command(subcommand)]
        action: agents::AgentsAction,
    },
    /// Free-space SPC drift series (record / check / history)
    Drift {
        #[command(subcommand)]
        action: drift::DriftAction,
    },
    /// Homebrew package manager scan
    Brew {
        #[command(subcommand)]
        action: brew::BrewAction,
    },
    /// Background monitor daemon management
    Daemon {
        #[command(subcommand)]
        action: daemon::DaemonAction,
    },
    /// Unattended, safe, capped cleanup pipeline for the `daemon install
    /// --mode autoclean` launchd job
    Autoclean {
        #[command(subcommand)]
        action: autoclean::AutocleanAction,
    },
    /// Xcode simulator and DerivedData scan
    Xcode {
        #[command(subcommand)]
        action: xcode::XcodeAction,
    },
    /// iOS device backup scan
    Backup {
        #[command(subcommand)]
        action: backup::BackupAction,
    },
    /// Developer toolchain and package manager scans
    Tools {
        #[command(subcommand)]
        action: tools::ToolsAction,
    },
    /// Check disk free space against a threshold and notify if under pressure.
    ///
    /// This is the command the `daemon install` launchd plist invokes on its
    /// `StartInterval`. By default it performs a single check-and-exit; pass
    /// `--watch` to poll continuously instead (for standalone, non-launchd use).
    Monitor {
        /// Disk free space threshold in GB; notify when below this
        #[arg(long)]
        threshold_gb: f64,
        /// Volume mount point to check
        #[arg(long, default_value = "/")]
        mount: String,
        /// Poll continuously instead of checking once and exiting
        #[arg(long)]
        watch: bool,
        /// Poll interval in seconds, only used with --watch
        #[arg(long, default_value = "300")]
        interval_secs: u64,
        /// When under pressure, run the same capped, receipted `autoclean
        /// run --yes` pipeline on demand (cooldown-bounded; opt-in)
        #[arg(long)]
        trigger_autoclean: bool,
        /// Minimum hours between pressure-triggered autoclean runs
        #[arg(long, default_value = "6")]
        autoclean_cooldown_hours: u64,
        /// Pressure-triggered reclaim strategies: `snapshots` (thin local
        /// APFS snapshots via the receipted `snapshot thin` path) and/or
        /// `builds` (plan-bound pipeline over regenerable build dirs).
        /// Rust `target` directories are deleted even when a compile is
        /// running or the directory is recent. Other build dirs still
        /// honor the live-cwd and recency exclusions. Comma-separated.
        #[arg(long, value_parser = parse_reclaim_arg)]
        reclaim: Option<crate::domain::pressure::ReclaimModes>,
        /// Headroom above the threshold to reclaim toward (hysteresis)
        #[arg(long, default_value = "5")]
        margin_gb: f64,
        /// Minimum seconds between pressure-triggered snapshot thins
        #[arg(long, default_value = "600")]
        snapshot_cooldown_secs: u64,
        /// Minimum seconds between pressure-triggered build reclaims
        #[arg(long, default_value = "3600")]
        builds_cooldown_secs: u64,
        /// `tmutil thinlocalsnapshots` urgency (1-4) for pressure thins
        #[arg(long, default_value = "4", value_parser = clap::value_parser!(u8).range(1..=4))]
        urgency: u8,
        /// Directory for pressure-reclaim receipts (default:
        /// ~/Library/Logs/oclnr/pressure)
        #[arg(long)]
        receipt_dir: Option<PathBuf>,
        /// Per-run cap (GB) for the builds reclaim
        #[arg(long, default_value = "50")]
        builds_max_reclaim_gb: f64,
        /// Skip build dirs modified within this many hours
        #[arg(long, default_value = "2")]
        builds_ignore_recent_hours: u64,
        /// Stop after this many samples (bounded --watch loop, for testing)
        #[arg(long)]
        max_iterations: Option<u64>,
    },
}

fn parse_reclaim_arg(value: &str) -> Result<crate::domain::pressure::ReclaimModes, String> {
    crate::domain::pressure::parse_reclaim_modes(value)
}

/// Returns the default list of roots to scan for developer artifacts.
/// Includes the user's home directory and the system temporary directory.
pub fn default_scan_roots() -> anyhow::Result<Vec<PathBuf>> {
    let mut roots = Vec::new();

    if let Some(home) = dirs::home_dir() {
        roots.push(home);
    } else {
        anyhow::bail!("Home directory not found");
    }

    // Always include /tmp for developer build artifacts and lock files
    roots.push(PathBuf::from("/tmp"));

    Ok(roots)
}

/// Parses CLI args, loads and admits policy, and dispatches to the matched noun's handler.
pub fn handle_cli() -> anyhow::Result<()> {
    let cli = Cli::parse();

    // Policy is admitted through star-toml (Raw → Validated → Admitted);
    // loading and all filesystem access live in the integration layer.
    let policy = crate::integration::config::load_policy(cli.policy.as_deref())?;

    POLICY.set(policy).map_err(|_| anyhow::anyhow!("Failed to set global policy"))?;

    match cli.command {
        Command::Wizard => wizard::handle(),
        Command::Dev { path } => dev::handle(path),
        Command::Completion { action } => completion::handle(action),
        Command::Audit { action } => audit::handle(action),
        Command::Artifact { action } => artifact::handle(action),
        Command::Plan { action } => plan::handle(action),
        Command::Delete { action } => delete::handle(action),
        Command::Receipt { action } => receipt::handle(action),
        Command::Doctor { action } => doctor::handle(action),
        Command::Snapshot { action } => snapshot::handle(action),
        Command::Emergency { mount, yes, receipt } => emergency::handle(mount, yes, receipt),
        Command::Dedupe { action } => dedupe::handle(action),
        Command::Exclusion { action } => exclusion::handle(action),
        Command::ToolRoots { action } => tool_roots::handle(action),
        Command::Ocel { action } => ocel::handle(action),
        Command::Privacy { action } => privacy::handle(action),
        Command::Wpm { action } => wpm::handle(action),
        Command::Github { action } => github::handle(action),
        Command::Docker { action } => docker::handle(action),
        Command::Drift { action } => drift::handle(action),
        Command::Agents { action } => agents::handle(action),
        Command::Brew { action } => brew::handle(action),
        Command::Daemon { action } => daemon::handle(action),
        Command::Autoclean { action } => autoclean::handle(action),
        Command::Xcode { action } => xcode::handle(action),
        Command::Backup { action } => backup::handle(action),
        Command::Tools { action } => tools::handle(action),
        Command::Monitor {
            threshold_gb,
            mount,
            watch,
            interval_secs,
            trigger_autoclean,
            autoclean_cooldown_hours,
            reclaim,
            margin_gb,
            snapshot_cooldown_secs,
            builds_cooldown_secs,
            urgency,
            receipt_dir,
            builds_max_reclaim_gb,
            builds_ignore_recent_hours,
            max_iterations,
        } => monitor::handle(
            threshold_gb,
            mount,
            watch,
            interval_secs,
            trigger_autoclean,
            autoclean_cooldown_hours,
            reclaim.map(|modes| monitor::ReclaimConfig {
                modes,
                margin_gb,
                snapshot_cooldown_secs,
                builds_cooldown_secs,
                urgency,
                receipt_dir: receipt_dir.unwrap_or_else(monitor::default_pressure_receipt_dir),
                builds_max_reclaim_gb,
                builds_ignore_recent_hours,
            }),
            max_iterations,
        ),
    }
}

#[cfg(test)]
mod tests {
    use clap::{error::ErrorKind, Parser};

    use super::Cli;

    #[test]
    fn cli_displays_package_version_on_version_flag() {
        let err = Cli::try_parse_from(["oclnr", "--version"]).unwrap_err();
        assert_eq!(err.kind(), ErrorKind::DisplayVersion);
        let rendered = err.to_string();
        assert!(
            rendered.contains(env!("CARGO_PKG_VERSION")),
            "expected --version output to contain CARGO_PKG_VERSION ({}), got: {rendered}",
            env!("CARGO_PKG_VERSION")
        );
    }
}
