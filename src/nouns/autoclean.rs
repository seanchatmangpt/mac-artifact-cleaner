//! Autoclean: unattended, safe, recurring cleanup pipeline for the launchd
//! `daemon install --mode autoclean` job (see `daemon.rs`). Orchestrates the
//! existing, individually-tested CLI subcommands as subprocesses of the
//! currently-running binary — the same trusted pattern the MCP server uses
//! (`src/mcp/subprocess.rs`) — rather than duplicating their logic in a new
//! code path.
//!
//! Safety posture, strictly more conservative than an interactive session:
//! - Every stage is a real, unmodified `oclnr` subcommand: `plan build`,
//!   `plan approve`, `delete execute`, `receipt verify`.
//! - `plan build` never nominates a wholesale `~/Library/Caches` (see
//!   `domain::artifact::global_cache_candidates`) and never touches
//!   Docker/Colima (no detector exists for either, and the project's own
//!   safety hook independently blocks raw `colima`/`docker prune` commands
//!   for any interactive session — this job has no path to them at all).
//! - A hard `--max-reclaim-gb` cap bounds how much any single run may delete:
//!   a plan larger than the cap is trimmed largest-first to fit (the remainder
//!   defers to the next scheduled run), and a plan whose *single largest item*
//!   exceeds the cap is refused outright — the backstop against a detection
//!   bug nominating something huge.
//! - Unknown/Irreversible items are deferred and left on disk. They do not
//!   cancel the run. Rust `target` directories are always admitted: a build
//!   can be rerun. Interactive `plan approve` still requires
//!   `--acknowledge-unknown-reversibility` before a human can delete those
//!   deferred items.
//! - `--ignore-recent-hours` defaults to 24h for lane build roots. Plain
//!   rust `target` directories are not recency-shielded.
//! - Every run's plan/receipt files and a one-line summary are appended to
//!   `~/Library/Logs/oclnr/autoclean.log`, so a run nobody watched is still
//!   auditable afterward.

use std::{path::PathBuf, process::Command};

use clap::Subcommand;

use crate::{
    domain::{
        ocel::{build_autoclean_run_ocel, build_disk_tick_ocel, AutocleanRunFacts, DiskTickFacts},
        tick::{cap_tighten_gb, TickGate, TickLedgerRecord, TickStanding},
    },
    integration::tick_store,
};

#[derive(Subcommand, Debug)]
pub enum AutocleanAction {
    /// Run one safe cleanup pass: build a plan, approve it if (and only if)
    /// it passes the safety cap and reversibility check, execute, verify.
    Run {
        /// Hard cap in GB — a plan claiming more than this is refused
        /// (logged, not deleted) rather than approved.
        #[arg(long, default_value_t = 50.0)]
        max_reclaim_gb: f64,
        /// Ignore projects modified within the specified number of hours
        /// (default: 24h — never touch anything from today's active work).
        #[arg(long, default_value_t = 24)]
        ignore_recent_hours: u64,
        /// Required: this command can delete files.
        #[arg(long)]
        yes: bool,
        /// Restrict the plan to regenerable build dirs only (rust `target`,
        /// elixir `_build`/`deps`, `node_modules`, python `.venv`); global
        /// caches are never nominated. Used by `monitor --reclaim builds`.
        #[arg(long)]
        builds_only: bool,
        /// Skip any candidate that is an ancestor of, or inside, a live
        /// process cwd (`lsof -a -d cwd -Fn`), and any candidate whose own
        /// tree (2 levels deep) was modified within `--ignore-recent-hours`.
        /// If live cwds cannot be read, the run refuses rather than proceed
        /// without the exclusion.
        #[arg(long)]
        exclude_live_cwds: bool,
        /// Do not scan recognised temp directories (/private/tmp, /private/var/tmp, $TMPDIR,
        /// ~/tmp, ~/.tmp) during `plan build`.
        #[arg(long)]
        no_tmp_dirs: bool,
        /// Minimum idle age in hours for a temp-root build dir to be nominated (default: 4; minimum 1).
        #[arg(
            long,
            default_value_t = crate::domain::tmp_roots::DEFAULT_TMP_MIN_IDLE_HOURS,
            value_parser = clap::value_parser!(u64).range(1..)
        )]
        tmp_min_idle_hours: u64,
        /// Run under a drift gate (the disk tick): record a free-space
        /// sample, evaluate the SPC series in-process, tighten the cap on a
        /// signal, filter the plan to tick-eligible (stale-regenerable)
        /// items, and write the tick ledger + OCEL evidence. Unknown values
        /// refuse the run.
        #[arg(long)]
        gate: Option<String>,
        /// Minimum stale-regenerable bytes for the gated tick to act
        /// (below this the tick is a NOOP). Gated runs only.
        #[arg(long, default_value_t = 5.0)]
        min_stale_gb: f64,
    },
    /// Show the standing of unattended runs, parsed from
    /// `~/Library/Logs/oclnr/autoclean.log`: last outcome, freed bytes,
    /// consecutive failures, and run counts. Read-only.
    Status,
}

pub fn handle(action: AutocleanAction) -> anyhow::Result<()> {
    match action {
        AutocleanAction::Run {
            max_reclaim_gb,
            ignore_recent_hours,
            yes,
            builds_only,
            exclude_live_cwds,
            no_tmp_dirs,
            tmp_min_idle_hours,
            gate,
            min_stale_gb,
        } => {
            let gate = match gate {
                Some(g) => Some(TickGate::parse(&g)?),
                None => None,
            };
            run(RunOptions {
                max_reclaim_gb,
                ignore_recent_hours,
                yes,
                builds_only,
                exclude_live_cwds,
                no_tmp_dirs,
                tmp_min_idle_hours,
                gate,
                min_stale_gb,
            })
        }
        AutocleanAction::Status => print_status(),
    }
}

/// Pure safety-cap check: does `total_bytes` exceed the `max_reclaim_gb`
/// cap? Extracted as a standalone function so the cap boundary is
/// unit-testable without a real filesystem scan or subprocess.
///
/// # Examples
///
/// ```
/// use osx_clnr::nouns::autoclean::exceeds_cap;
///
/// // Positive case: comfortably under the cap.
/// assert!(!exceeds_cap(10 * 1024 * 1024 * 1024, 50.0));
///
/// // Refusal case: exactly at the cap is NOT a refusal (`>`, not `>=`) —
/// // an exact-cap plan is still within budget.
/// assert!(!exceeds_cap(50 * 1024 * 1024 * 1024, 50.0));
///
/// // Positive case: one byte over the cap is refused.
/// assert!(exceeds_cap(50 * 1024 * 1024 * 1024 + 1, 50.0));
/// ```
pub fn exceeds_cap(total_bytes: u64, max_reclaim_gb: f64) -> bool {
    let cap_bytes = (max_reclaim_gb * 1024.0 * 1024.0 * 1024.0) as u64;
    total_bytes > cap_bytes
}

/// Splits plan items into `(kept, deferred)` so the kept set's total never
/// exceeds `cap_bytes` — the cap as a *per-run budget*, not a veto.
///
/// Items are considered largest-first (defensively re-sorted; `plan build`
/// already emits them that way) so each run removes the biggest wins and
/// defers the remainder to the next run. An item that alone exceeds the cap
/// is always deferred, never partially kept — so a runaway nomination
/// (the detection-bug scenario the cap exists to backstop) still results in
/// an empty `kept` set and the caller's refuse-and-log path, never in a
/// silently-truncated deletion of something huge.
///
/// Pure: no filesystem access.
///
/// # Examples
///
/// ```
/// use osx_clnr::nouns::autoclean::trim_plan_items_to_cap;
/// use osx_clnr::domain::plan::{PlanItem, PlanItemKind};
/// use osx_clnr::domain::dcm::Reversibility;
/// use std::path::PathBuf;
///
/// let item = |gb: u64| PlanItem {
///     path: PathBuf::from(format!("/tmp/item-{gb}")),
///     kind: PlanItemKind::Dir,
///     reason: "rust target".to_string(),
///     bytes: gb * 1024 * 1024 * 1024,
///     reversibility: Reversibility::Reversible,
///     retention_class: Default::default(),
/// };
///
/// // 25+25+25 GB against a 50 GB budget: the first two fill it exactly, the
/// // third defers.
/// let (kept, deferred) = trim_plan_items_to_cap(vec![item(25), item(25), item(25)], 50.0);
/// assert_eq!(kept.len(), 2);
/// assert_eq!(deferred.len(), 1);
/// assert_eq!(deferred[0].bytes, 25 * 1024 * 1024 * 1024);
///
/// // A single item larger than the whole cap defers everything — the caller
/// // must refuse the run (empty kept set), never truncate the item.
/// let (kept, deferred) = trim_plan_items_to_cap(vec![item(80)], 50.0);
/// assert!(kept.is_empty());
/// assert_eq!(deferred.len(), 1);
///
/// // Largest-first even if the input arrives unsorted: 40+10 fill the 50 GB
/// // budget exactly (exact fit is within budget), 30 defers.
/// let (kept, deferred) = trim_plan_items_to_cap(vec![item(10), item(40), item(30)], 50.0);
/// assert_eq!(kept.iter().map(|i| i.bytes).sum::<u64>(), 50 * 1024 * 1024 * 1024);
/// assert_eq!(deferred.len(), 1);
/// ```
pub fn trim_plan_items_to_cap(
    items: Vec<crate::domain::plan::PlanItem>,
    max_reclaim_gb: f64,
) -> (Vec<crate::domain::plan::PlanItem>, Vec<crate::domain::plan::PlanItem>) {
    let cap_bytes = (max_reclaim_gb * 1024.0 * 1024.0 * 1024.0) as u64;
    let mut sorted = items;
    sorted.sort_by_key(|i| std::cmp::Reverse(i.bytes));

    let mut kept: Vec<crate::domain::plan::PlanItem> = Vec::new();
    let mut deferred: Vec<crate::domain::plan::PlanItem> = Vec::new();
    let mut budget = cap_bytes;

    for item in sorted {
        if item.bytes <= budget {
            budget -= item.bytes;
            kept.push(item);
        } else {
            deferred.push(item);
        }
    }

    (kept, deferred)
}

fn log_dir() -> anyhow::Result<PathBuf> {
    let dir = dirs::home_dir()
        .ok_or_else(|| anyhow::anyhow!("no home directory"))?
        .join("Library/Logs/oclnr");
    std::fs::create_dir_all(&dir)?;
    Ok(dir)
}

fn append_log(line: &str) -> anyhow::Result<()> {
    use std::io::Write;
    let dir = log_dir()?;
    let mut f =
        std::fs::OpenOptions::new().create(true).append(true).open(dir.join("autoclean.log"))?;
    writeln!(f, "{}", line)?;
    Ok(())
}

// ── Standing: parsing autoclean.log into an inspectable outcome history ───────

/// Terminal outcome of one unattended run, as classified from its log lines.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AutocleanOutcome {
    /// Ran through all pipeline stages (terminal summary line present)
    /// and deleted something.
    Ok,
    /// Ran, plan was empty — nothing to clean.
    NothingToDo,
    /// Deliberately did not proceed (unknown/irreversible reversibility).
    Skipped,
    /// Deliberately refused (single item over the safety cap).
    Refused,
    /// A stage failed (plan build / approve / execute nonzero exit).
    Failed,
}

impl std::fmt::Display for AutocleanOutcome {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let s = match self {
            AutocleanOutcome::Ok => "ok",
            AutocleanOutcome::NothingToDo => "nothing-to-do",
            AutocleanOutcome::Skipped => "skipped",
            AutocleanOutcome::Refused => "refused",
            AutocleanOutcome::Failed => "FAILED",
        };
        write!(f, "{s}")
    }
}

/// One run's record, grouped from all log lines sharing its `[autoclean {ts}]`
/// tag. `detail` is the terminal line that decided the outcome.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AutocleanRunRecord {
    pub started_unix: i64,
    pub outcome: AutocleanOutcome,
    pub detail: String,
    /// Human reclaim figure captured from the `freed:` line, if the run
    /// reached (and reported) a measured deletion.
    pub freed: Option<String>,
}

/// The inspectable history of unattended runs.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct AutocleanStanding {
    pub runs_total: usize,
    pub last_run_unix: Option<i64>,
    pub last_outcome: Option<AutocleanOutcome>,
    pub last_detail: String,
    pub last_freed: Option<String>,
    /// Consecutive `Failed` runs counted back from the most recent run —
    /// the "this job is broken and nobody noticed" signal.
    pub consecutive_failures: usize,
    pub runs_last_7d: usize,
}

/// Parses one log timestamp tag (`20260918T041500Z`) to Unix seconds.
///
/// ```
/// use osx_clnr::nouns::autoclean::parse_log_ts;
///
/// assert_eq!(parse_log_ts("19700101T000000Z"), Some(0));
/// // Refusal: not a timestamp.
/// assert_eq!(parse_log_ts("nonsense"), None);
/// ```
pub fn parse_log_ts(tag: &str) -> Option<i64> {
    chrono::NaiveDateTime::parse_from_str(tag, "%Y%m%dT%H%M%SZ")
        .ok()
        .map(|dt| dt.and_utc().timestamp())
}

/// Severity rank used to pick a run's terminal outcome when several
/// classified lines exist (a failed run has no terminal summary marker,
/// but a successful one has exactly one; rank guards against reordering
/// anyway).
fn outcome_rank(line: &str) -> Option<(u8, AutocleanOutcome)> {
    // Snapshot-thin failures are explicitly non-fatal — the file cleanup
    // already succeeded — so they must not classify a run as Failed.
    if line.contains("FAILED") && !line.contains("non-fatal") {
        return Some((4, AutocleanOutcome::Failed));
    }
    if line.contains("REFUSED:") {
        return Some((3, AutocleanOutcome::Refused));
    }
    if line.contains("SKIPPED:") {
        return Some((2, AutocleanOutcome::Skipped));
    }
    if line.trim_start().starts_with("done.") {
        return Some((1, AutocleanOutcome::Ok));
    }
    if line.contains("nothing to clean") {
        return Some((1, AutocleanOutcome::NothingToDo));
    }
    None
}

/// Extracts the human reclaim figure from a `freed:` log line's text.
///
/// ```
/// use osx_clnr::nouns::autoclean::parse_freed;
///
/// assert_eq!(parse_freed("freed: 3.20 GB"), Some("3.20 GB".to_string()));
/// assert_eq!(parse_freed("freed: nothing"), Some("nothing".to_string()));
/// // Refusal: a line that carries no freed figure.
/// assert_eq!(parse_freed("done. plan=x receipt=y verify_exit=Some(0)"), None);
/// ```
pub fn parse_freed(line: &str) -> Option<String> {
    let rest = line.split("freed:").nth(1)?.trim();
    if rest.is_empty() {
        None
    } else {
        Some(rest.to_string())
    }
}

/// Folds `autoclean.log` lines (each record line shaped
/// `[autoclean {ts}] message`, embedded stderr/stdout continuation lines
/// without the prefix ignored) into the run history. Lines must be in
/// chronological order — the log is append-only, so they are.
///
/// ```
/// use osx_clnr::nouns::autoclean::{summarize_log, AutocleanOutcome};
///
/// let lines = [
///     "[autoclean 20260917T041500Z] done. plan=/l/1-plan.json receipt=/l/1-r.jsonocel verify_exit=Some(0)",
///     "[autoclean 20260917T041500Z] freed: 3.20 GB",
///     "[autoclean 20260918T041500Z] plan build FAILED: exit code 1",
///     "oclnr: error: something (unprefixed continuation line, ignored)",
/// ];
/// let now = osx_clnr::nouns::autoclean::parse_log_ts("20260918T041500Z").unwrap() + 86_400;
///
/// let s = summarize_log(&lines, now);
///
/// // Positive: both runs found, freed figure captured, failure streak = 1.
/// assert_eq!(s.runs_total, 2);
/// assert_eq!(s.last_outcome, Some(AutocleanOutcome::Failed));
/// assert_eq!(s.consecutive_failures, 1);
/// // The most recent *reported* reclaim survives even though the newest run
/// // failed before deleting anything.
/// assert_eq!(s.last_freed, Some("3.20 GB".to_string()));
/// assert_eq!(s.runs_last_7d, 2);
///
/// // Refusal: no history at all.
/// assert_eq!(summarize_log(&[], now).runs_total, 0);
/// ```
pub fn summarize_log(lines: &[&str], now_unix: i64) -> AutocleanStanding {
    let mut records: Vec<AutocleanRunRecord> = Vec::new();

    for line in lines {
        let Some(rest) = line.strip_prefix("[autoclean ") else { continue };
        let Some((tag, message)) = rest.split_once("] ") else { continue };
        let Some(started_unix) = parse_log_ts(tag) else { continue };

        let freed = parse_freed(message);
        let classified = outcome_rank(message);

        // Group by tag: the current record if the tag matches, else a new one.
        if records.last().map(|r| r.started_unix) == Some(started_unix) && freed.is_some() {
            records.last_mut().unwrap().freed = freed;
            continue;
        }
        match classified {
            Some((rank, outcome)) => {
                let replace_last = records.last().map(|r| r.started_unix) == Some(started_unix)
                    && outcome_rank(&records.last().unwrap().detail).map(|(r, _)| r) < Some(rank);
                if replace_last {
                    let r = records.last_mut().unwrap();
                    r.outcome = outcome;
                    r.detail = message.to_string();
                } else if !replace_last
                    && records.last().map(|r| r.started_unix) != Some(started_unix)
                {
                    records.push(AutocleanRunRecord {
                        started_unix,
                        outcome,
                        detail: message.to_string(),
                        freed,
                    });
                }
            }
            None => {
                // Non-terminal line (progress chatter, freed figure for a
                // fresh tag) — only open a record for it if this tag is new,
                // so a run whose terminal line is somehow missing still
                // appears in the count.
                if records.last().map(|r| r.started_unix) != Some(started_unix) {
                    records.push(AutocleanRunRecord {
                        started_unix,
                        outcome: AutocleanOutcome::Ok,
                        detail: message.to_string(),
                        freed,
                    });
                } else if freed.is_some() {
                    records.last_mut().unwrap().freed = freed;
                }
            }
        }
    }

    let mut standing = AutocleanStanding { runs_total: records.len(), ..Default::default() };
    let week_ago = now_unix.saturating_sub(7 * 86_400);
    standing.runs_last_7d = records.iter().filter(|r| r.started_unix >= week_ago).count();

    if let Some(last) = records.last() {
        standing.last_run_unix = Some(last.started_unix);
        standing.last_outcome = Some(last.outcome);
        standing.last_detail = last.detail.clone();
    }
    // Most recent *reported* reclaim, not necessarily the newest run's: a
    // failed run deleted nothing, and hiding the last known figure behind a
    // `None` would make the standing strictly less informative.
    standing.last_freed = records.iter().rev().find_map(|r| r.freed.clone());
    standing.consecutive_failures =
        records.iter().rev().take_while(|r| r.outcome == AutocleanOutcome::Failed).count();

    standing
}

/// Renders and prints `autoclean status` (read-only).
fn print_status() -> anyhow::Result<()> {
    let log = log_dir()?.join("autoclean.log");
    println!("Autoclean log: {}", log.display());

    let lines: Vec<String> = match std::fs::read_to_string(&log) {
        Ok(content) => content.lines().map(|l| l.to_string()).collect(),
        Err(_) => {
            println!("No runs recorded yet (no log file).");
            return Ok(());
        }
    };
    let borrowed: Vec<&str> = lines.iter().map(|s| s.as_str()).collect();
    let now = chrono::Utc::now().timestamp();
    let s = summarize_log(&borrowed, now);

    if s.runs_total == 0 {
        println!("No runs recorded yet (log exists but is empty or unparsable).");
        return Ok(());
    }

    let last_when = s
        .last_run_unix
        .and_then(|t| chrono::DateTime::from_timestamp(t, 0))
        .map(|dt| dt.to_rfc3339())
        .unwrap_or_else(|| "?".to_string());
    println!("Runs recorded: {} ({} in the last 7 days)", s.runs_total, s.runs_last_7d);
    println!(
        "Last run: {} — {}",
        last_when,
        s.last_outcome.map(|o| o.to_string()).unwrap_or_else(|| "?".to_string())
    );
    if let Some(freed) = &s.last_freed {
        println!("Last reclaim: {freed}");
    }
    println!(" detail: {}", s.last_detail);
    match read_last_trigger_unix() {
        Some(t) => println!(
            "Last pressure-trigger: {}",
            chrono::DateTime::from_timestamp(t, 0)
                .map(|dt| dt.to_rfc3339())
                .unwrap_or_else(|| t.to_string())
        ),
        None => println!("Last pressure-trigger: never"),
    }
    if s.consecutive_failures >= 2 {
        println!(
            "⚠ {} consecutive failures — the unattended pipeline is broken; \
             run the stages manually to see the error",
            s.consecutive_failures
        );
    }
    Ok(())
}

/// Run outcomes are recorded in `autoclean.log`. No desktop banner.
fn notify_nonfatal(title: &str, body: &str) {
    let _ = (title, body);
}

const NOTIFY_TITLE: &str = "osx-clnr autoclean";

/// Options for one `autoclean run` pass. The daily job uses the defaults
/// (full plan, no live-cwd exclusion); `monitor --reclaim builds` sets
/// `builds_only` + `exclude_live_cwds` with a 2 h recency window.
#[derive(Debug, Clone, Copy)]
pub struct RunOptions {
    pub max_reclaim_gb: f64,
    pub ignore_recent_hours: u64,
    pub yes: bool,
    pub builds_only: bool,
    pub exclude_live_cwds: bool,
    pub no_tmp_dirs: bool,
    pub tmp_min_idle_hours: u64,
    /// Drift gate (the disk tick); None = plain run.
    pub gate: Option<TickGate>,
    /// Min stale-regenerable bytes for the gated tick to act.
    pub min_stale_gb: f64,
}

/// Narrows a freshly built plan for the pressure path: keep only regenerable
/// build dirs, including Cargo fan-out leases (`target-*`, `doctor-target`,
/// `_t-*`), then drop anything touching a live process cwd. Plain rust
/// `target` dirs are put back even when that cwd is live. An idle fan-out
/// lease is put back when the cwd is only the project root; a cwd inside the
/// lease keeps it. Then drop anything whose own tree is younger than
/// `ignore_recent_hours`. Rust `target` dirs are restored after that recency
/// cut too. Leases are not: a fresh directory mtime means a compile is using
/// them. Returns a human summary of what was dropped, for the log.
fn narrow_plan_items(
    items: Vec<crate::domain::plan::PlanItem>,
    opts: &RunOptions,
) -> anyhow::Result<(Vec<crate::domain::plan::PlanItem>, String)> {
    use crate::domain::pressure::{
        exclude_live_cwds, exclude_recent, restore_unbusy_fanout_leases,
        retain_regenerable_build_dirs_with_tmp, significant_cwds,
    };
    let mut notes = Vec::new();
    let mut items = items;
    if opts.builds_only {
        let temp_roots = crate::integration::tmp_roots::resolve_temp_roots().unwrap_or_default();
        let (kept, dropped) = retain_regenerable_build_dirs_with_tmp(items, &temp_roots);
        let lease = |items: &[crate::domain::plan::PlanItem]| {
            items.iter().filter(|i| crate::domain::pressure::is_fanout_lease_item(i)).count()
        };
        // #region agent log
        crate::integration::fs::agent_debug_log(
            "B",
            "nouns/autoclean.rs:narrow_plan_items",
            "builds-only lease admission",
            serde_json::json!({
                "leases_kept": lease(&kept),
                "leases_dropped": lease(&dropped),
                "kept": kept.len(),
                "dropped": dropped.len(),
            }),
        );
        // #endregion
        notes.push(format!("{} non-build item(s) dropped", dropped.len()));
        items = kept;
    }
    if opts.exclude_live_cwds {
        let home = dirs::home_dir().ok_or_else(|| anyhow::anyhow!("no home directory"))?;
        let cwds = significant_cwds(crate::integration::pressure::live_process_cwds()?, &home);
        let (kept, excluded) = exclude_live_cwds(items, &cwds);
        let (kept, excluded) = crate::domain::pressure::reclaim_rust_targets(kept, excluded);
        let (kept, excluded) = restore_unbusy_fanout_leases(kept, excluded, &cwds);
        // #region agent log
        crate::integration::fs::agent_debug_log(
            "C",
            "nouns/autoclean.rs:narrow_plan_items",
            "idle fan-out leases restored after live-cwd exclusion",
            serde_json::json!({
                "leases_kept": kept.iter().filter(|i| crate::domain::pressure::is_fanout_lease_item(i)).count(),
                "leases_still_excluded": excluded.iter().filter(|i| crate::domain::pressure::is_fanout_lease_item(i)).count(),
                "significant_cwds": cwds.len(),
            }),
        );
        // #endregion
        notes.push(format!(
            "{} item(s) excluded as live-cwd related ({} significant cwds); rust target dirs kept, idle fan-out leases restored",
            excluded.len(),
            cwds.len()
        ));
        let mtimes: Vec<Option<i64>> = kept
            .iter()
            .map(|i| crate::integration::pressure::newest_mtime_shallow(&i.path, 2))
            .collect();
        let now = chrono::Utc::now().timestamp();
        let (kept, recent) =
            exclude_recent(kept, &mtimes, now, opts.ignore_recent_hours.saturating_mul(3600));
        let (kept, recent) = crate::domain::pressure::reclaim_rust_targets(kept, recent);
        notes.push(format!(
            "{} item(s) excluded as modified within {}h; rust target dirs kept",
            recent.len(),
            opts.ignore_recent_hours
        ));
        items = kept;
    }
    Ok((items, notes.join(", ")))
}

fn run(opts: RunOptions) -> anyhow::Result<()> {
    use crate::domain::pressure::{is_rust_target_item, split_unattended_items};

    let RunOptions { max_reclaim_gb, ignore_recent_hours, yes, .. } = opts;
    if !yes {
        anyhow::bail!(
            "Refusing to run without --yes (this can delete files). The launchd job always \
             passes --yes; pass it explicitly to test manually."
        );
    }

    let ts = chrono::Utc::now().format("%Y%m%dT%H%M%SZ").to_string();
    let dir = log_dir()?;
    let plan_file = dir.join(format!("{ts}-plan.json"));
    let receipt_file = dir.join(format!("{ts}-receipt.jsonocel"));
    // Resolve the binary's own stable path once, up front — every stage
    // below re-execs *this* binary, so it must be installed somewhere
    // outside any path it might scan/delete (e.g. `/usr/local/bin`, never
    // a project `target/` dir it could nominate for cleanup itself).
    let exe = std::env::current_exe()?;
    // launchd runs LaunchAgents with cwd=/ (unwritable, and no scan cache
    // could ever live at the filesystem root). Anchor every subprocess to
    // the home directory so workspace-relative state — the `.oclnr-cache`
    // scan cache `plan build` maintains — lands somewhere usable, exactly
    // as it does for interactive runs.
    let home = dirs::home_dir().ok_or_else(|| anyhow::anyhow!("no home directory"))?;
    let home_ref: &std::path::Path = home.as_path();

    // Orchestration evidence: the run-level OCEL log relating this run to
    // the plan/receipt/snapshot artifacts it produced (or refused to
    // produce). Written at every terminal outcome — a refused or failed run
    // is exactly when the evidence matters most. Non-fatal to write: the
    // per-stage artifacts are the primary receipts; this is the run-level
    // index over them.
    let mut facts = AutocleanRunFacts {
        run_id: ts.clone(),
        // Fail honest on NotUnicode: a mangled trigger must not silently
        // claim "scheduled" in the evidence trail.
        trigger: match std::env::var("OCLNR_AUTOCLEAN_TRIGGER") {
            Ok(v) => v,
            Err(std::env::VarError::NotPresent) => "scheduled".into(),
            Err(e) => format!("not-unicode ({e})"),
        },
        max_reclaim_gb,
        ..Default::default()
    };
    let emit_run_ocel = |facts: &AutocleanRunFacts| {
        let log = build_autoclean_run_ocel(facts);
        let path = dir.join(format!("{}-autoclean-run.jsonocel", facts.run_id));
        match serde_json::to_string_pretty(&log)
            .map_err(anyhow::Error::from)
            .and_then(|s| std::fs::write(&path, s).map_err(anyhow::Error::from))
        {
            Ok(()) => println!("[autoclean {ts}] run OCEL written: {}", path.display()),
            Err(e) => eprintln!("[autoclean {ts}] warning: could not write run OCEL: {e}"),
        }
    };

    // Tick-gate state: only gated runs carry the tick ledger record. The
    // record is committed at every terminal outcome (commit_tick_evidence
    // below), so a failed or refused tick still lands its evidence line.
    let mut tick: Option<TickLedgerRecord> = opts.gate.map(|gate| TickLedgerRecord {
        ts_unix: chrono::Utc::now().timestamp(),
        run_id: ts.clone(),
        gate: gate.as_str().to_string(),
        standing: TickStanding::Noop,
        escalated: false,
        signals: Vec::new(),
        min_stale_bytes: (opts.min_stale_gb * 1024.0 * 1024.0 * 1024.0).round() as u64,
        stale_bytes: 0,
        max_reclaim_gb,
        cap_tightened_gb: None,
        planned_bytes: 0,
        freed_bytes: None,
        deferred_items: 0,
        outcome: String::new(),
        plan_path: None,
        receipt_path: None,
        errors: Vec::new(),
    });
    // Drift escalation writes rec.cap_tightened_gb directly (the ledger
    // record carries it); ungated runs keep the configured cap unchanged.
    println!("[autoclean {ts}] building plan (ignore_recent_hours={ignore_recent_hours})...");
    let mut build_cmd = Command::new(&exe);
    build_cmd.current_dir(home_ref).args([
        "plan",
        "build",
        "--deps",
        "--aggressive",
        "--ignore-recent-hours",
        &ignore_recent_hours.to_string(),
        "--tmp-min-idle-hours",
        &opts.tmp_min_idle_hours.to_string(),
    ]);
    // Fork A: a gated run passes the file-level age gate unconditionally
    // (the argv construction below inserts the flag) — the dir-level gate
    // cannot see a fresh file inside an old tree.
    if opts.gate.is_some() {
        build_cmd.arg("--verify-file-age");
    }
    if opts.no_tmp_dirs {
        build_cmd.arg("--no-tmp-dirs");
    }
    if !opts.builds_only {
        build_cmd.arg("--include-global-caches");
    }
    let build = build_cmd.arg("--output").arg(&plan_file).output()?;
    if !build.status.success() {
        facts.outcome = "failed".into();
        facts.stage_failed = "plan_build".into();
        emit_run_ocel(&facts);
        let msg = format!(
            "[autoclean {ts}] plan build FAILED: {}",
            String::from_utf8_lossy(&build.stderr)
        );
        eprintln!("{msg}");
        append_log(&msg)?;
        notify_nonfatal(NOTIFY_TITLE, "unattended run FAILED at plan build — see autoclean.log");
        if let Some(rec) = tick.as_mut() {
            rec.standing = TickStanding::Blocked;
            rec.outcome = "failed".into();
            rec.errors.push("plan_build_failed".into());
            commit_tick_evidence(rec, &dir);
        }
        anyhow::bail!("plan build failed");
    }

    let plan_content = std::fs::read_to_string(&plan_file)?;
    let mut plan: crate::domain::plan::DeletionPlan = serde_json::from_str(&plan_content)?;
    if opts.builds_only || opts.exclude_live_cwds {
        match narrow_plan_items(std::mem::take(&mut plan.items), &opts) {
            Ok((kept, notes)) => {
                plan.items = kept;
                std::fs::write(&plan_file, serde_json::to_string_pretty(&plan)?)?;
                let msg = format!("[autoclean {ts}] narrowed plan: {notes}");
                println!("{msg}");
                append_log(&msg)?;
            }
            Err(e) => {
                facts.outcome = "refused".into();
                emit_run_ocel(&facts);
                let msg = format!(
                    "[autoclean {ts}] REFUSED: could not establish live-cwd exclusion ({e}) — \
                     not deleting build dirs blind"
                );
                eprintln!("{msg}");
                append_log(&msg)?;
                if let Some(rec) = tick.as_mut() {
                    rec.standing = TickStanding::Blocked;
                    rec.outcome = "refused".into();
                    rec.errors.push("live_cwd_refused".into());
                    commit_tick_evidence(rec, &dir);
                }
                return Ok(());
            }
        }
    }
    // Unknown/Irreversible items stay on disk. They used to veto the whole
    // run, so two erlang crash dumps (17 MB) blocked every reversible
    // `target/` on the machine (2026-10-13..22). Rust target dirs are
    // admitted even if mislabeled: deleting one costs a rebuild.
    let (mut admitted, fenced) = split_unattended_items(std::mem::take(&mut plan.items));
    if !fenced.is_empty() {
        let msg = format!(
            "[autoclean {ts}] deferred {} unknown/irreversible item(s) (left in place; they do \
             not block reversible cleanup): {}",
            fenced.len(),
            fenced.iter().map(|i| i.path.display().to_string()).collect::<Vec<_>>().join(", ")
        );
        println!("{msg}");
        append_log(&msg)?;
    }
    // Nomination wall: the retention fence applies to ALL unattended runs
    // (builds-only, pressure, tick, plain daily): only stale-regenerable
    // items survive; protected-never / human-decision items are dropped
    // here, named with their classes, and a gated run credits them to the
    // tick ledger's deferred_items. The approve-time fence remains the
    // fail-safe second wall — it burns the run and deletes nothing past a
    // classification gap.
    let (kept, ret_fenced) = crate::domain::retention::retain_tick_eligible(admitted);
    admitted = kept;
    if !ret_fenced.is_empty() {
        let msg = format!(
            "[autoclean {ts}] deferred {} retention-fenced item(s) (only stale-regenerable is deletable by an unattended run): {}",
            ret_fenced.len(),
            ret_fenced
                .iter()
                .map(|i| format!("{} [{}]", i.path.display(), i.retention_class.label()))
                .collect::<Vec<_>>()
                .join(", ")
        );
        println!("{msg}");
        append_log(&msg)?;
        if let Some(rec) = tick.as_mut() {
            rec.deferred_items += ret_fenced.len() as u64;
        }
    }

    // Tick gates (drift + retention), before the targets/rest partition:
    // the retention fence keeps only tick-eligible (stale-regenerable)
    // items — the tick never signs a plan carrying protected or
    // human-decision items; the drift sample is recorded even on a NOOP so
    // the free-space series keeps growing every tick.
    if let Some(rec) = tick.as_mut() {
        let (kept, ret_deferred) = crate::domain::retention::retain_tick_eligible(admitted);
        rec.deferred_items += ret_deferred.len() as u64;
        if !ret_deferred.is_empty() {
            let msg = format!(
                "[autoclean {ts}] tick deferred {} retention-fenced item(s) (tick-eligible = stale-regenerable only): {}",
                ret_deferred.len(),
                ret_deferred.iter().map(|i| i.path.display().to_string()).collect::<Vec<_>>().join(", ")
            );
            println!("{msg}");
            append_log(&msg)?;
        }
        admitted = kept;

        // BASELINE: append this tick's free-space sample so the series the
        // SPC gate reads keeps growing even on a NOOP tick.
        match crate::integration::fs::volume_space(std::path::Path::new("/")) {
            Ok(v) => {
                let sample = crate::domain::spc::DriftSample {
                    ts_unix: chrono::Utc::now().timestamp(),
                    available_bytes: v.available,
                    total_bytes: Some(v.total),
                    mount: "/".into(),
                    note: Some("tick".into()),
                };
                if let Err(e) = crate::integration::drift_store::append_sample(&sample) {
                    eprintln!("[tick] warning: could not append drift sample: {e}");
                }
            }
            Err(e) => eprintln!("[tick] warning: could not sample free space: {e}"),
        }
        // OBSERVE: in-process I-MR + Western Electric evaluation over the
        // recorded series; a signal tightens the cap toward the overshoot
        // (escalate, never silently absorb).
        let values: Vec<f64> = crate::integration::drift_store::read_samples()
            .map(|(s, _skipped)| {
                s.iter().filter(|x| x.mount == "/").map(|x| x.available_bytes as f64).collect()
            })
            .unwrap_or_default();
        if let Some(limits) = crate::domain::spc::imr_limits(&values) {
            if let Some(latest) = values.last().copied() {
                let overshoot = crate::domain::spc::drift_overshoot_bytes(&limits, latest);
                if overshoot > 0 {
                    let tightened = cap_tighten_gb(rec.max_reclaim_gb, overshoot);
                    rec.cap_tightened_gb = Some(tightened);
                    println!(
                        "[autoclean {ts}] tick escalated: cap tightened {} GB -> {:.1} GB (drift overshoot {})",
                        rec.max_reclaim_gb,
                        tightened,
                        crate::integration::progress::human_bytes(overshoot)
                    );
                }
            }
        }
        if let crate::domain::spc::SpcVerdict::Signal(signals) =
            crate::nouns::drift::check_series("/")?
        {
            rec.escalated = true;
            rec.signals = signals.iter().map(|s| s.rule.label().to_string()).collect();
        }
    }
    let (targets, rest): (Vec<_>, Vec<_>) = admitted.into_iter().partition(is_rust_target_item);
    facts.plan_path = Some(plan_file.display().to_string());

    // Min-stale dispatch law: measured on kept items after the retention
    // filter, before cap trim (plan risk 8). Below the floor the tick is a
    // NOOP — sub-floor housekeeping is not worth an execute cycle.
    let stale_bytes: u64 = targets.iter().chain(rest.iter()).map(|i| i.bytes).sum();
    if let Some(rec) = tick.as_mut() {
        rec.stale_bytes = stale_bytes;
        rec.plan_path = Some(plan_file.display().to_string());
        if stale_bytes < rec.min_stale_bytes {
            rec.standing = TickStanding::Noop;
            rec.outcome = "noop".into();
            rec.deferred_items += fenced.len() as u64;
            commit_tick_evidence(rec, &dir);
            let msg = format!(
                "[autoclean {ts}] tick NOOP: {} stale-regenerable is below the {:.1} GB floor — nothing worth an execute cycle",
                crate::integration::progress::human_bytes(stale_bytes),
                opts.min_stale_gb
            );
            println!("{msg}");
            append_log(&msg)?;
            return Ok(());
        }
    }

    if targets.is_empty() && rest.is_empty() {
        if fenced.is_empty() {
            facts.outcome = "nothing_to_do".into();
            emit_run_ocel(&facts);
            let msg = format!("[autoclean {ts}] nothing to clean this run.");
            println!("{msg}");
            append_log(&msg)?;
        } else {
            facts.outcome = "skipped".into();
            emit_run_ocel(&facts);
            let msg = format!(
                "[autoclean {ts}] SKIPPED: deferred {} unknown/irreversible item(s) and no \
                 reversible items remained. Review manually: oclnr plan inspect --plan {}",
                fenced.len(),
                plan_file.display()
            );
            eprintln!("{msg}");
            append_log(&msg)?;
            notify_nonfatal(
                NOTIFY_TITLE,
                "run SKIPPED: only unknown-reversibility items remained — see autoclean.log",
            );
        }
        return Ok(());
    }

    let rest_bytes: u64 = rest.iter().map(|i| i.bytes).sum();
    // Drift escalation tightens the cap; ungated runs keep the configured
    // cap unchanged (monitor/autoclean interaction risk 2).
    let effective_cap_gb = tick.as_ref().and_then(|r| r.cap_tightened_gb).unwrap_or(max_reclaim_gb);
    let (kept_rest, deferred) = if exceeds_cap(rest_bytes, effective_cap_gb) {
        // Cap as budget for everything that is not a rust target. A rust
        // target is outside that budget: it is one rebuildable directory,
        // and a single target larger than the cap used to refuse the run
        // that would have deleted it.
        trim_plan_items_to_cap(rest, effective_cap_gb)
    } else {
        (rest, Vec::new())
    };

    if kept_rest.is_empty() && targets.is_empty() {
        facts.outcome = "refused".into();
        emit_run_ocel(&facts);
        let msg = format!(
            "[autoclean {ts}] REFUSED: single plan item exceeds the {} GB safety cap — not \
             approving. Review manually: oclnr plan inspect --plan {}",
            max_reclaim_gb,
            plan_file.display()
        );
        eprintln!("{msg}");
        append_log(&msg)?;
        notify_nonfatal(
            NOTIFY_TITLE,
            "run REFUSED: single plan item exceeds the safety cap — review needed",
        );
        if let Some(rec) = tick.as_mut() {
            rec.standing = TickStanding::Blocked;
            rec.outcome = "refused".into();
            rec.errors.push("cap_refused".into());
            commit_tick_evidence(rec, &dir);
        }
        return Ok(());
    }

    let target_bytes: u64 = targets.iter().map(|i| i.bytes).sum();
    if !targets.is_empty() {
        let msg = format!(
            "[autoclean {ts}] admitting {} rust target dir(s) ({}) outside the {} GB cap",
            targets.len(),
            crate::integration::progress::human_bytes(target_bytes),
            max_reclaim_gb,
        );
        println!("{msg}");
        append_log(&msg)?;
    }
    if !deferred.is_empty() {
        let deferred_bytes: u64 = deferred.iter().map(|i| i.bytes).sum();
        let kept_bytes: u64 = kept_rest.iter().map(|i| i.bytes).sum();
        let msg = format!(
            "[autoclean {ts}] non-target plan claims {} which exceeds the {} GB cap — executing \
             largest-first {} ({} items) this run, deferring {} items ({}) to future runs",
            crate::integration::progress::human_bytes(rest_bytes),
            max_reclaim_gb,
            crate::integration::progress::human_bytes(kept_bytes),
            kept_rest.len(),
            deferred.len(),
            crate::integration::progress::human_bytes(deferred_bytes),
        );
        println!("{msg}");
        append_log(&msg)?;
    }

    plan.items = targets;
    plan.items.extend(kept_rest);
    let approved_bytes: u64 = plan.items.iter().map(|i| i.bytes).sum();
    facts.items_approved = plan.items.len() as i64;
    facts.deferred_items = deferred.len() as i64;
    facts.planned_bytes = approved_bytes as i64;
    std::fs::write(&plan_file, serde_json::to_string_pretty(&plan)?)?;

    println!(
        "[autoclean {ts}] approving plan ({} items, {})...",
        plan.items.len(),
        crate::integration::progress::human_bytes(approved_bytes)
    );
    let mut approve_cmd = Command::new(&exe);
    approve_cmd.current_dir(home_ref).args(["plan", "approve", "--plan"]).arg(&plan_file).args([
        "--approver",
        "oclnr-autoclean",
        "--reason",
        "recurring unattended cleanup: rust target dirs always admitted, other unknown/irreversible items deferred",
        "--yes",
    ]);
    // After the split, an Unknown/Irreversible item that is still here is a
    // rust target the policy admitted on purpose.
    if plan.items.iter().any(|i| {
        matches!(
            i.reversibility,
            crate::domain::dcm::Reversibility::Unknown
                | crate::domain::dcm::Reversibility::Irreversible
        )
    }) {
        approve_cmd.arg("--acknowledge-unknown-reversibility");
    }
    let approve = approve_cmd.output()?;
    if !approve.status.success() {
        facts.outcome = "failed".into();
        facts.stage_failed = "plan_approve".into();
        emit_run_ocel(&facts);
        let msg = format!(
            "[autoclean {ts}] plan approve FAILED: {}",
            String::from_utf8_lossy(&approve.stderr)
        );
        eprintln!("{msg}");
        append_log(&msg)?;
        notify_nonfatal(NOTIFY_TITLE, "unattended run FAILED at plan approve — see autoclean.log");
        if let Some(rec) = tick.as_mut() {
            rec.standing = TickStanding::Blocked;
            rec.outcome = "failed".into();
            rec.errors.push("plan_approve_failed".into());
            commit_tick_evidence(rec, &dir);
        }
        anyhow::bail!("plan approve failed");
    }

    println!("[autoclean {ts}] executing...");
    let execute = Command::new(&exe)
        .current_dir(home_ref)
        .args(["delete", "execute", "--plan"])
        .arg(&plan_file)
        .args(["--receipt"])
        .arg(&receipt_file)
        .args(["--yes", "--release-snapshots"])
        .output()?;
    // `delete execute`'s exit code now reflects this session's
    // space-verification-shortfall fix (see `nouns::delete`): it exits 0
    // even when local APFS/Time Machine snapshots are retaining freed
    // blocks. A nonzero exit here is therefore a *real* failure worth
    // treating as one, not that prior false negative.
    let exec_stdout = String::from_utf8_lossy(&execute.stdout).to_string();
    if !execute.status.success() {
        facts.outcome = "failed".into();
        facts.stage_failed = "delete_execute".into();
        emit_run_ocel(&facts);
        let msg = format!(
            "[autoclean {ts}] delete execute FAILED (exit {:?}): {}\n{}",
            execute.status.code(),
            String::from_utf8_lossy(&execute.stderr),
            exec_stdout
        );
        eprintln!("{msg}");
        append_log(&msg)?;
        notify_nonfatal(
            NOTIFY_TITLE,
            "unattended run FAILED at delete execute — see autoclean.log",
        );
        if let Some(rec) = tick.as_mut() {
            rec.standing = TickStanding::Blocked;
            rec.outcome = "failed".into();
            rec.errors.push("delete_execute_failed".into());
            commit_tick_evidence(rec, &dir);
        }
        anyhow::bail!("delete execute failed");
    }

    // Record the measured reclaim in the log so `autoclean status` can show
    // it without parsing the receipt: `delete execute` prints a
    // `Freed:  X (measured)` line on success.
    if let Some(freed_line) = exec_stdout.lines().find(|l| l.contains("Freed:")) {
        let figure = freed_line.split("Freed:").nth(1).unwrap_or("").trim();
        let figure = figure.trim_end_matches("(measured)").trim();
        if !figure.is_empty() {
            append_log(&format!("[autoclean {ts}] freed: {figure}"))?;
        }
    }

    let verify = Command::new(&exe)
        .current_dir(home_ref)
        .args(["receipt", "verify", "--receipt"])
        .arg(&receipt_file)
        .args(["--plan"])
        .arg(&plan_file)
        .output()?;

    facts.receipt_path = Some(receipt_file.display().to_string());
    facts.outcome = "completed".into();
    if let Some(rec) = tick.as_mut() {
        rec.plan_path = Some(plan_file.display().to_string());
        rec.receipt_path = Some(receipt_file.display().to_string());
        rec.planned_bytes = approved_bytes;
        rec.outcome = "completed".into();
        // Standing from the verify verdict: the Alive variant requires
        // verify to pass
        // (including the tolerant reconcile); anything else is PARTIAL and
        // the next tick fixes forward.
        rec.standing = if verify.status.code() == Some(0) {
            TickStanding::Alive
        } else {
            TickStanding::Partial
        };
        rec.freed_bytes = std::fs::read_to_string(&receipt_file)
            .ok()
            .and_then(|c| serde_json::from_str::<crate::domain::receipt::DeletionReceipt>(&c).ok())
            .map(|r| {
                r.execution_record
                    .results
                    .iter()
                    .filter(|x| x.status == crate::domain::receipt::DeletionStatus::Deleted)
                    .map(|x| x.bytes_freed)
                    .sum()
            });
        commit_tick_evidence(rec, &dir);
    }
    let msg = format!(
        "[autoclean {ts}] done. plan={} receipt={} verify_exit={:?}",
        plan_file.display(),
        receipt_file.display(),
        verify.status.code()
    );
    println!("{msg}");
    append_log(&msg)?;
    notify_nonfatal(NOTIFY_TITLE, "unattended cleanup completed — details in autoclean.log");

    // Dated snapshots are released inside `delete execute --release-snapshots`,
    // before free space is sampled, so the receipt delta is real. Record the
    // summary line that command prints.
    let summary_line = first_deleted_line(&exec_stdout);
    if summary_line.starts_with("Deleted ") {
        let msg = format!("[autoclean {ts}] snapshot release: {summary_line}");
        println!("{msg}");
        append_log(&msg)?;
    }
    let snapshot_receipt = dir.join(format!(
        "{}-snapshot-receipt.jsonocel",
        receipt_file.file_stem().and_then(|s| s.to_str()).unwrap_or(ts.as_str())
    ));
    if snapshot_receipt.exists() {
        facts.snapshot_receipt_path = Some(snapshot_receipt.display().to_string());
    }
    emit_run_ocel(&facts);
    Ok(())
}

/// Writes the gated tick's ledger line + tick OCEL evidence file
/// (`{run_id}-disk-tick.jsonocel` in the autoclean log dir). Non-fatal: the
/// per-stage artifacts are the primary receipts; this is the run-level tick
/// evidence, committed at every terminal outcome — a failed or refused tick
/// is exactly when the evidence matters most.
fn commit_tick_evidence(rec: &TickLedgerRecord, dir: &std::path::Path) {
    if let Err(e) = tick_store::append_record(rec) {
        eprintln!("[tick] warning: could not append tick-ledger line: {e}");
    }
    let facts = DiskTickFacts {
        run_id: rec.run_id.clone(),
        gate: rec.gate.clone(),
        standing: rec.standing.as_str().to_string(),
        escalated: rec.escalated,
        signals: rec.signals.join(","),
        min_stale_bytes: rec.min_stale_bytes,
        stale_bytes: rec.stale_bytes,
        max_reclaim_gb: rec.max_reclaim_gb,
        cap_tightened_gb: rec.cap_tightened_gb,
        planned_bytes: rec.planned_bytes,
        freed_bytes: rec.freed_bytes,
        deferred_items: rec.deferred_items,
        outcome: rec.outcome.clone(),
        plan_path: rec.plan_path.clone(),
        receipt_path: rec.receipt_path.clone(),
    };
    let log = build_disk_tick_ocel(&facts);
    let path = dir.join(format!("{}-disk-tick.jsonocel", rec.run_id));
    match serde_json::to_string_pretty(&log)
        .map_err(anyhow::Error::from)
        .and_then(|s| std::fs::write(&path, s).map_err(anyhow::Error::from))
    {
        Ok(()) => println!("[tick] OCEL written: {}", path.display()),
        Err(e) => eprintln!("[tick] warning: could not write tick OCEL: {e}"),
    }
}

/// First stdout line beginning with `Deleted `, else the fallback marker so a
/// genuinely silent `snapshot delete` child stays visible in the run log. The
/// no-op path of the delete handler emits `Deleted 0 snapshot(s) successfully
/// (no matching snapshots ...)` precisely so this parser reports it instead of
/// the fallback (a no-op is a routine condition, not a skipped step).
fn first_deleted_line(stdout: &str) -> &str {
    stdout.lines().find(|l| l.starts_with("Deleted ")).unwrap_or("snapshot thin: no summary line")
}

// ── Pressure-trigger coordination (used by `monitor --trigger-autoclean`) ─────
//
// The monitor may fire the same lawful autoclean pipeline on demand when the
// disk is under pressure, bounded by a cooldown so a slow cleanup can never
// be stacked on itself. The state file records when the last trigger fired;
// it is written *before* the run starts, so a crashed or hung run still
// holds the cooldown open instead of letting every monitor fire re-trigger.

/// State file recording the last pressure-trigger time (Unix seconds):
/// `~/.oclnr/last-autoclean-trigger`.
fn trigger_state_path() -> anyhow::Result<PathBuf> {
    let home = dirs::home_dir().ok_or_else(|| anyhow::anyhow!("no home directory"))?;
    Ok(home.join(".oclnr").join("last-autoclean-trigger"))
}

/// Unix seconds of the last monitor pressure-trigger, if any.
pub fn read_last_trigger_unix() -> Option<i64> {
    let path = trigger_state_path().ok()?;
    std::fs::read_to_string(path).ok()?.trim().parse::<i64>().ok()
}

/// Records `now_unix` as the last pressure-trigger time.
pub fn write_trigger_stamp(now_unix: i64) -> anyhow::Result<()> {
    let path = trigger_state_path()?;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(&path, format!("{now_unix}\n"))?;
    Ok(())
}

#[cfg(test)]
mod snapshot_summary_tests {
    use super::first_deleted_line;

    #[test]
    fn no_op_summary_line_is_used_not_fallback() {
        let stdout =
            "Deleted 0 snapshot(s) successfully (no matching snapshots for --which keep-latest).\n";
        assert_eq!(
            first_deleted_line(stdout),
            "Deleted 0 snapshot(s) successfully (no matching snapshots for --which keep-latest)."
        );
    }

    #[test]
    fn real_delete_summary_line_is_used() {
        let stdout = "Free space after:\nDeleted 3 snapshot(s) successfully.\n";
        assert_eq!(first_deleted_line(stdout), "Deleted 3 snapshot(s) successfully.");
    }

    #[test]
    fn garbage_stdout_still_falls_back() {
        assert_eq!(
            first_deleted_line("nothing here\nmove along\n"),
            "snapshot thin: no summary line"
        );
    }
}
