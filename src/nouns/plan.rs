//! Plan CLI noun implementation.

use std::{collections::HashSet, os::unix::fs::MetadataExt, path::PathBuf, sync::Arc};

use clap::Subcommand;
use dashmap::DashMap;
use rayon::prelude::*;

use crate::{
    domain::{
        artifact::{ArgsSnapshot, Candidate},
        audit::Stats,
        dcm::{classify_reversibility_at, Reversibility},
        plan::{DeletionPlan, PlanItem, PlanItemKind},
        retention::{classify_retention, RetentionClass},
        tool_roots::build_tool_root_defs,
    },
    integration::{
        fs::{physical_dir_size, scan_root, write_output_file, WriteOutcome},
        progress::ProgressReporter,
        scan_cache::ScanCache,
    },
};

#[derive(Subcommand, Debug)]
pub enum PlanAction {
    /// Build a new dry-run deletion plan
    Build {
        /// Roots to scan (defaults to the home directory plus recognised temp directories)
        #[arg(long)]
        root: Vec<PathBuf>,
        /// Do not scan recognised temp directories (/private/tmp, /private/var/tmp, $TMPDIR,
        /// ~/tmp, ~/.tmp). They are scanned when --root is omitted.
        #[arg(long)]
        no_tmp_dirs: bool,
        /// Also scan recognised temp directories when --root is given (off by default:
        /// a scoped build stays scoped)
        #[arg(long)]
        include_tmp_dirs: bool,
        /// A build dir under a temp directory is nominated only when its newest file is at
        /// least this many hours old and no live process is using it (default: 4; minimum 1)
        #[arg(
            long,
            default_value_t = crate::domain::tmp_roots::DEFAULT_TMP_MIN_IDLE_HOURS,
            value_parser = clap::value_parser!(u64).range(1..)
        )]
        tmp_min_idle_hours: u64,
        /// Include dependencies (e.g. node_modules)
        #[arg(long)]
        deps: bool,
        /// Include aggressive build files
        #[arg(long)]
        aggressive: bool,
        /// Ignore projects modified within the specified number of hours
        #[arg(long, default_value_t = 168)]
        ignore_recent_hours: u64,
        /// Plan file output destination
        #[arg(short, long)]
        output: PathBuf,
        /// Also nominate large user-level caches (~/Library/Caches, Xcode
        /// DerivedData, ~/.cache, cargo registry, npm/go caches) — off by default
        #[arg(long)]
        include_global_caches: bool,
        /// Verbose trace output
        #[arg(long)]
        verbose: bool,
        /// Redact local usernames and credential-shaped values from the
        /// written plan file before it hits disk.
        #[arg(long)]
        redact: bool,
        /// File-level age gate (opt-in): every File/Dir item must prove its
        /// newest inner-file mtime sits outside the `--ignore-recent-hours`
        /// window, else it is dropped from the plan with a printed reason
        /// (None = unprovable → dropped, fail-closed). The dir-level gate
        /// cannot see a fresh file inside an old tree; this one can. The
        /// unattended tick always passes this flag.
        #[arg(long)]
        verify_file_age: bool,
    },
    /// Inspect a built deletion plan
    Inspect {
        /// Path to the deletion plan
        #[arg(short, long)]
        plan: PathBuf,
    },
    /// Sign a plan for deletion (CLI-only path — mirrors the MCP `plan_approve`
    /// tool's HMAC-signing logic exactly, so an unattended script/launchd job
    /// can complete the full audit->plan->approve->delete pipeline without an
    /// MCP/Claude session in the loop). `delete execute` refuses any plan
    /// lacking a signature this command (or the MCP tool) produced.
    Approve {
        /// Path to the deletion plan to sign
        #[arg(short, long)]
        plan: PathBuf,
        /// Recorded approver identity (free text, goes into the receipt)
        #[arg(long, default_value = "oclnr-cli")]
        approver: String,
        /// Recorded reason for this approval (free text, goes into the receipt)
        #[arg(long)]
        reason: String,
        /// Required to approve a plan containing any item whose reversibility
        /// classification is Unknown or Irreversible (see `plan inspect`) —
        /// forces the caller to have actually looked before signing.
        #[arg(long)]
        acknowledge_unknown_reversibility: bool,
        /// Required to approve a plan containing any human-decision or
        /// protected-never retention item (the never-nominate law's signature
        /// fence, mirroring the reversibility fence above and the MCP
        /// `plan_approve` tool). `plan inspect` lists exactly these items.
        #[arg(long)]
        acknowledge_retention: bool,
        /// Required: this command signs the plan for real deletion.
        #[arg(long)]
        yes: bool,
    },
}

use std::sync::atomic::Ordering;

use crate::integration::progress::human_bytes;

pub fn handle(action: PlanAction) -> anyhow::Result<()> {
    match action {
        PlanAction::Build {
            root,
            no_tmp_dirs,
            include_tmp_dirs,
            tmp_min_idle_hours,
            deps,
            aggressive,
            ignore_recent_hours,
            output,
            include_global_caches,
            verbose,
            redact,
            verify_file_age,
        } => {
            let include_tmp =
                if root.is_empty() { !no_tmp_dirs } else { include_tmp_dirs && !no_tmp_dirs };
            let temp_roots = if include_tmp {
                crate::integration::tmp_roots::resolve_temp_roots()?
            } else {
                vec![]
            };
            let mut roots =
                if root.is_empty() { crate::nouns::default_scan_roots()? } else { root };
            if include_tmp {
                roots.retain(|r| {
                    let canon = std::fs::canonicalize(r).unwrap_or_else(|_| r.clone());
                    !temp_roots.contains(&canon)
                });
            }

            let args = ArgsSnapshot {
                deps,
                aggressive,
                verbose,
                tool_roots: false,
                ignore_recent_hours,
                all_filesystems: false,
            };

            let candidates: Arc<DashMap<PathBuf, Candidate>> = Arc::new(DashMap::new());
            let stats = Arc::new(Stats::default());
            *stats.phase.lock().unwrap() = "scanning files".to_string();

            let reporter = ProgressReporter::start("Scanning for plan".to_string(), stats.clone());

            let tool_defs = build_tool_root_defs();
            let tool_accs = Arc::new(DashMap::new());

            // Share the workspace-relative scan cache `audit run` maintains
            // (per-directory mtime + child-listing early cutoff): a repeat
            // `plan build` on a mostly-unchanged home folds cached subtree
            // totals instead of re-walking every byte. A cache-open failure
            // must never fail the build — degrade to a full uncached walk.
            // Cached candidates are only *replayed* here; every plan item is
            // still sized live below, so a stale byte count can never reach
            // the plan.
            let scan_cache = match ScanCache::open(
                std::path::Path::new("."),
                &crate::domain::artifact::scan_cache_fingerprint(&args),
            ) {
                Ok(cache) => Some(Arc::new(cache)),
                Err(e) => {
                    eprintln!("warning: could not open scan cache, scanning without it: {e}");
                    None
                }
            };

            for r in &roots {
                scan_root(
                    r,
                    &args,
                    candidates.clone(),
                    stats.clone(),
                    &tool_defs,
                    tool_accs.clone(),
                    scan_cache.clone(),
                )?;
            }

            let mut tmp_nominated = 0usize;
            if include_tmp && !temp_roots.is_empty() {
                let now_unix = chrono::Utc::now().timestamp();
                let tmp_candidates = crate::integration::tmp_roots::scan_tmp_build_roots(
                    &temp_roots,
                    tmp_min_idle_hours.saturating_mul(3600),
                    now_unix,
                )?;
                for c in tmp_candidates {
                    if !candidates.contains_key(&c.path) {
                        candidates.insert(c.path.clone(), c);
                        tmp_nominated += 1;
                    }
                }
            }

            reporter.finish("✅ Scan complete!");

            let files = stats.files_seen.load(Ordering::Relaxed);
            let dirs = stats.dirs_seen.load(Ordering::Relaxed);
            let bytes = stats.bytes_seen.load(Ordering::Relaxed);
            let projects = stats.projects_seen.load(Ordering::Relaxed);
            let skipped = stats.pruned_dirs.load(Ordering::Relaxed);
            let errors = stats.errors.load(Ordering::Relaxed);

            println!("\n==================================================");
            println!("               SCAN SUMMARY               ");
            println!("==================================================");
            println!("  Files analyzed:      {}", files);
            println!("  Directories walked:  {}", dirs);
            println!("  Total size scanned:  {}", human_bytes(bytes));
            println!("  Projects detected:   {}", projects);
            println!("  Skipped paths:       {} (OS/caches/barriers)", skipped);
            println!("  Errors encountered:  {}", errors);
            println!("==================================================");
            println!(
                "Temp roots scanned: {} (idle build dirs nominated: {})",
                temp_roots.len(),
                tmp_nominated
            );

            let phase_start = std::time::Instant::now();
            let mut candidate_vec: Vec<Candidate> =
                candidates.iter().map(|e| e.value().clone()).collect();

            // Never let the plan nominate the directory containing the binary
            // that is running this very `plan build` — see
            // `exclude_self_binary_ancestors` doc comment for the concrete
            // incident this guards against (deleting `oclnr-mcp`'s own
            // `target/` mid-session via the MCP server it was serving).
            let exe_path = std::env::current_exe().ok();
            candidate_vec = crate::domain::artifact::exclude_self_binary_ancestors(
                candidate_vec,
                exe_path.as_deref(),
            );

            // Never admit a candidate `plan validate` would reject as an OS/TCC
            // fence (e.g. `~/Library/Containers/<bundle>/Data/tmp`): a plan
            // that fails its own validator on build is unusable, and replayed
            // cache entries from before a fence was added can carry them.
            candidate_vec.retain(|c| {
                !crate::domain::artifact::is_macos_os_dir(&c.path)
                    && !crate::domain::artifact::is_inside_package_store(&c.path)
            });

            // Directory names can't distinguish regenerable output from
            // committed content (`~/.cache/act/<action>/dist`, checked-in
            // `.agents/`); a candidate holding any git-tracked file is not a
            // cache. See `integration::git_tracked`.
            candidate_vec = candidate_vec
                .into_par_iter()
                .filter(|c| !crate::integration::git_tracked::contains_git_tracked_files(&c.path))
                .collect();

            if verbose {
                eprintln!(
                    "[timing] git-tracked filter: {} candidates kept, {:.2}s since candidates collected",
                    candidate_vec.len(),
                    phase_start.elapsed().as_secs_f64()
                );
            }
            candidate_vec.sort();

            // Optionally nominate large user-level caches the per-project scanner
            // never reaches. Guarded by `is_macos_os_dir` and existence; the curated
            // allowlist itself is the safety boundary.
            if include_global_caches {
                if let Some(home) = dirs::home_dir() {
                    // Merge curated global-cache nominations into the scanned set
                    // with ancestor preference (`merge_global_cache_candidates`):
                    // a curated cache dir that contains scanned candidates keeps
                    // the WHOLE cache dir and drops the sub-items (the historical
                    // either-direction overlap veto here let a 0-byte scanned
                    // `…/crate/lz4/build` item suppress the multi-GB
                    // `~/.cargo/registry/src` nomination). Only candidates that
                    // exist and are not macOS OS dirs are nominated; existence is
                    // filtered below alongside the sizing pass.
                    let global: Vec<(std::path::PathBuf, String)> =
                        crate::domain::artifact::global_cache_candidates(&home)
                            .into_iter()
                            .filter(|(path, _)| {
                                path.exists() && !crate::domain::artifact::is_macos_os_dir(path)
                            })
                            .collect();
                    candidate_vec = crate::domain::artifact::merge_global_cache_candidates(
                        candidate_vec,
                        global,
                    );
                }
            }

            // Size each candidate in parallel using physical allocation (blocks × 512),
            // so the plan shows reclaim impact and the receipt can prove bytes freed.
            // `physical_dir_size` (jwalk) is fast enough to run once per candidate here.
            let mut items: Vec<PlanItem> = candidate_vec
                .par_iter()
                .map(|c| {
                    let kind =
                        if c.path.is_file() { PlanItemKind::File } else { PlanItemKind::Dir };
                    let bytes = match kind {
                        PlanItemKind::File => std::fs::symlink_metadata(&c.path)
                            .map(|m| m.blocks() * 512)
                            .unwrap_or(0),
                        PlanItemKind::Dir => physical_dir_size(&c.path),
                        PlanItemKind::GithubRepo
                        | PlanItemKind::GithubBranch
                        | PlanItemKind::GithubRun
                        | PlanItemKind::GithubRelease
                        | PlanItemKind::GithubCache
                        | PlanItemKind::GithubIssue
                        | PlanItemKind::GithubPr
                        | PlanItemKind::GithubReleaseAsset => 0,
                    };

                    let reversibility = classify_reversibility_at(kind, &c.reason, &c.path);
                    PlanItem {
                        path: c.path.clone(),
                        kind,
                        reason: c.reason.clone(),
                        bytes,
                        reversibility,
                        retention_class: classify_retention(
                            kind,
                            &c.reason,
                            &c.path,
                            &HashSet::new(),
                        ),
                    }
                })
                .collect();

            if verbose {
                eprintln!(
                    "[timing] sizing done: {} candidates, {:.2}s since candidates collected",
                    items.len(),
                    phase_start.elapsed().as_secs_f64()
                );
            }

            // Drop zero-byte file/dir candidates (mostly near-empty AI-tool temp
            // folders like `.claude/tmp`) — they aren't worth reasoning about or
            // deleting individually, and left unfiltered they can dominate the
            // item count and drown out real reclaim opportunities. GitHub-kind
            // items intentionally carry `bytes: 0` here (their size isn't known
            // at plan-build time) and are kept regardless.
            items.retain(|i| {
                i.bytes > 0 || !matches!(i.kind, PlanItemKind::File | PlanItemKind::Dir)
            });

            // Opt-in file-level age gate (the tick always passes this flag):
            // the dir-level `--ignore-recent-hours` gate sees only the tree's
            // own mtime, so a stale-named dir hiding a fresh file would pass
            // it. When `--verify-file-age` is set, each File/Dir item must
            // prove its newest inner-file mtime sits strictly outside the
            // recent window; unreadable mtimes fail closed (dropped).
            if verify_file_age {
                let now_unix = chrono::Utc::now().timestamp();
                let cutoff = now_unix - (ignore_recent_hours as i64).saturating_mul(3600);
                let (fs_items, github_items): (Vec<PlanItem>, Vec<PlanItem>) = items
                    .into_iter()
                    .partition(|i| matches!(i.kind, PlanItemKind::File | PlanItemKind::Dir));
                let mtimes: Vec<Option<i64>> = fs_items
                    .par_iter()
                    .map(|i| {
                        crate::integration::tmp_roots::newest_mtime_recursive(&i.path, Some(cutoff))
                    })
                    .collect();
                let (kept, excluded) = crate::domain::pressure::exclude_recent(
                    fs_items,
                    &mtimes,
                    now_unix,
                    ignore_recent_hours.saturating_mul(3600),
                );
                for (item, newest) in excluded
                    .iter()
                    .zip(mtimes.iter().copied().filter(|m| !matches!(m, Some(mv) if *mv < cutoff)))
                {
                    match newest {
                        Some(m) => println!(
                            "dropped: {} — newest file modified {} ({} h ago), inside \
                             --ignore-recent-hours={} window",
                            item.path.display(),
                            chrono::DateTime::from_timestamp(m, 0)
                                .map(|t| t.to_rfc3339())
                                .unwrap_or_else(|| m.to_string()),
                            (now_unix - m) / 3600,
                            ignore_recent_hours
                        ),
                        None => println!(
                            "dropped: {} — newest inner mtime unreadable; unprovable \
                             freshness is not deletable (fail-closed)",
                            item.path.display()
                        ),
                    }
                }
                items = kept.into_iter().chain(github_items).collect();
            }

            // Largest reclaim first — both for the printed preview and so deletion
            // tackles the biggest wins before any I/O errors can interrupt it.
            items.sort_by_key(|b| std::cmp::Reverse(b.bytes));

            let plan_total: u64 = items.iter().map(|i| i.bytes).sum();

            let mut plan_roots = roots;
            for tr in temp_roots {
                if !plan_roots.contains(&tr) {
                    plan_roots.push(tr);
                }
            }
            let plan = DeletionPlan::new(plan_roots, deps, aggressive, items, vec![]);
            let serialized = serde_json::to_string_pretty(&plan)?;
            let (plan_write, ledger) =
                write_output_file(&output, &serialized, redact, "deletion plan")?;

            match plan_write {
                WriteOutcome::Written => {
                    println!("\n✨ Success: Wrote deletion plan to: {}", output.display());
                }
                WriteOutcome::DumpedToStdout => {
                    println!(
                        "\n⚠️  Deletion plan could NOT be written to disk — dumped to stdout above, no file exists at {}",
                        output.display()
                    );
                }
            }
            if let Some(ledger) = ledger {
                eprintln!("redacted {} item(s) in {}", ledger.entries.len(), output.display());
            }
            println!("   Total deletion items: {}", plan.items.len());
            println!("   Estimated reclaim:    {}", human_bytes(plan_total));
            let top_n = 10.min(plan.items.len());
            if top_n > 0 {
                println!("   Top {} items by size:", top_n);
                for item in plan.items.iter().take(top_n) {
                    println!("     {:>10}  {}", human_bytes(item.bytes), item.path.display());
                }
            }

            let err_lock = stats.error_details.lock().unwrap();
            if !err_lock.is_empty() {
                println!("\n==================================================");
                println!("               TRAVERSAL ERRORS                   ");
                println!("==================================================");
                let display_limit = 10;
                for (path, err_msg) in err_lock.iter().take(display_limit) {
                    println!("  ❌ {}: {}", path.display(), err_msg);
                }
                if err_lock.len() > display_limit {
                    println!("  ... and {} more errors.", err_lock.len() - display_limit);
                }
                println!("==================================================");
            }
        }
        PlanAction::Inspect { plan } => {
            let content = std::fs::read_to_string(&plan)?;
            let plan_data: DeletionPlan = serde_json::from_str(&content)?;
            println!("\n==================================================");
            println!("            DELETION PLAN INSPECTION              ");
            println!("==================================================");
            println!("  Plan File:   {}", plan.display());
            println!("  Version:     {}", plan_data.version);
            println!(
                "  Created:     {}",
                chrono::DateTime::from_timestamp(plan_data.created_unix as i64, 0)
                    .map(|dt| dt.to_rfc3339())
                    .unwrap_or_else(|| plan_data.created_unix.to_string())
            );
            println!("  Roots:       {:?}", plan_data.roots);
            println!("  Flags:       deps={}, aggressive={}", plan_data.deps, plan_data.aggressive);
            println!("  Total Items: {}", plan_data.items.len());
            println!("==================================================");
            println!("\nScheduled Deletions:");
            if plan_data.items.is_empty() {
                println!("  (No items scheduled)");
            } else {
                for item in &plan_data.items {
                    println!(
                        "  • [{:?}] {:>10}  ({}/{}) {} - {}",
                        item.kind,
                        human_bytes(item.bytes),
                        item.reversibility.label(),
                        item.retention_class.label(),
                        item.path.display(),
                        item.reason
                    );
                }
                let total: u64 = plan_data.items.iter().map(|i| i.bytes).sum();
                println!("  ── Estimated reclaim: {}", human_bytes(total));

                // DCM §5 ("silent pruning is forbidden"): unknown/irreversible
                // items are never dropped from the plan, but they are surfaced
                // explicitly here so a reviewer sees them before approving —
                // per DCM §3, `Unknown` is a fence, not evidence of safety.
                let irreversible = plan_data
                    .items
                    .iter()
                    .filter(|i| i.reversibility == Reversibility::Irreversible)
                    .count();
                let unknown = plan_data
                    .items
                    .iter()
                    .filter(|i| i.reversibility == Reversibility::Unknown)
                    .count();
                if irreversible > 0 || unknown > 0 {
                    println!(
                        "  ⚠ Reversibility review: {} irreversible, {} unknown (unclassifiable) — verify before approving",
                        irreversible, unknown
                    );
                }

                // Retention review (same posture as DCM §5: silent pruning is
                // forbidden): human-decision/protected-never items are never
                // dropped from the plan, but they are surfaced explicitly so a
                // reviewer sees the never-nominate-law hits before approving.
                let human_decision = plan_data
                    .items
                    .iter()
                    .filter(|i| i.retention_class == RetentionClass::HumanDecision)
                    .count();
                let protected = plan_data
                    .items
                    .iter()
                    .filter(|i| i.retention_class == RetentionClass::ProtectedNever)
                    .count();
                if human_decision > 0 || protected > 0 {
                    println!(
                        "  ⚠ Retention review: {} human-decision, {} protected-never — the tick may never delete these; approval demands --acknowledge-retention",
                        human_decision, protected
                );
                }
            }
            println!("==================================================");
        }
        PlanAction::Approve {
            plan,
            approver,
            reason,
            acknowledge_unknown_reversibility,
            acknowledge_retention,
            yes,
        } => {
            if !yes {
                anyhow::bail!(
                    "Refusing to approve without --yes — this signs the plan for real deletion. \
                     Review it first with `oclnr plan inspect --plan {}`.",
                    plan.display()
                );
            }
            let content = std::fs::read_to_string(&plan)?;
            let mut plan_data: DeletionPlan = serde_json::from_str(&content)?;

            // Same fence as the MCP `plan_approve` tool: a plan with any
            // Unknown/Irreversible item requires an explicit acknowledgement,
            // not just `--yes`, so an unattended caller can't sign past a
            // classification gap it never looked at.
            let non_reversible: Vec<String> = plan_data
                .items
                .iter()
                .filter(|i| {
                    matches!(i.reversibility, Reversibility::Unknown | Reversibility::Irreversible)
                })
                .map(|i| format!("{} [{}]", i.path.display(), i.reversibility.label()))
                .collect();
            if !non_reversible.is_empty() && !acknowledge_unknown_reversibility {
                anyhow::bail!(
                    "plan contains {} item(s) classified unknown or irreversible reversibility; \
                     review with `oclnr plan inspect --plan {}`, then re-run with \
                     --acknowledge-unknown-reversibility to proceed. Items: {}",
                    non_reversible.len(),
                    plan.display(),
                    non_reversible.join(", ")
                );
            }

            // Same fence, retention edition: a plan with any HumanDecision/
            // ProtectedNever item requires an explicit acknowledgement so an
            // unattended caller cannot sign past the never-nominate law.
            // The tick never trips this fence: WI 5's tick gate filters
            // retention classes BEFORE approval.
            let retention_gated: Vec<String> = plan_data
                .items
                .iter()
                .filter(|i| i.retention_class.requires_acknowledgement())
                .map(|i| format!("{} [{}]", i.path.display(), i.retention_class.label()))
                .collect();
            if !retention_gated.is_empty() && !acknowledge_retention {
                anyhow::bail!(
                    "plan contains {} item(s) classified human-decision or protected-never; \
                     review with `oclnr plan inspect --plan {}`, then re-run with \
                     --acknowledge-retention to proceed. Items: {}",
                    retention_gated.len(),
                    plan.display(),
                    retention_gated.join(", ")
                );
            }

            let secret = crate::integration::config::approval_secret()?;
            plan_data.approval = Some(
                plan_data
                    .sign_approval(&secret, &approver, &reason)
                    .map_err(|e| anyhow::anyhow!("{e}"))?,
            );
            let signed = serde_json::to_string_pretty(&plan_data)?;
            std::fs::write(&plan, signed)?;
            println!(
                "✅ Plan approved: {} (approver: {}, reason: {})",
                plan.display(),
                approver,
                reason
            );
        }
    }
    Ok(())
}
