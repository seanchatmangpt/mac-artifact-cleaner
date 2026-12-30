#![allow(
    clippy::manual_flatten,
    clippy::collapsible_if,
    clippy::unnecessary_sort_by,
    clippy::redundant_pattern_matching
)]
//! Filesystem traversal, size estimation, and plan-bound deletion.
//!
//! **Integration layer rule**: All `std::fs` and OS calls live here.
//! Domain functions receive inert DTOs; this module builds those DTOs
//! from live OS handles.

use std::{
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, Mutex,
    },
};

use anyhow::Context;
use dashmap::DashMap;
use ignore::{WalkBuilder, WalkState};

use crate::{
    domain::{
        artifact::{
            artifact_candidates_from_snapshot, cache_hit, detect_project_from_snapshot,
            is_extended_cargo_target_name, is_global_cache, is_lane_build_root_name,
            is_macos_os_dir, is_rust_fanout_target_name, is_traversal_barrier_name, ArgsSnapshot,
            CachedDirEntry, Candidate, DirSnapshot, EntryKind, EntrySnapshot,
        },
        audit::Stats,
        tool_roots::{ToolRootAcc, ToolRootDef},
    },
    integration::scan_cache::{child_names_hash, ScanCache},
};

// #region agent log
pub(crate) fn agent_debug_log(
    hypothesis_id: &str,
    location: &str,
    message: &str,
    data: serde_json::Value,
) {
    let payload = serde_json::json!({
        "sessionId": "868d65",
        "runId": "post-fix",
        "hypothesisId": hypothesis_id,
        "location": location,
        "message": message,
        "data": data,
        "timestamp": chrono::Utc::now().timestamp_millis(),
    });
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open("/Users/example/osx-clnr/.cursor/debug-868d65.log")
    {
        use std::io::Write;
        let _ = writeln!(f, "{payload}");
    }
}
// #endregion

fn cargo_cache_tag(path: &Path) -> bool {
    std::fs::read_to_string(path.join("CACHEDIR.TAG"))
        .map(|text| text.contains("created by cargo"))
        .unwrap_or(false)
}

/// `target-m10`, `doctor-target`, and `_t-fix` are cargo leases only when
/// cargo wrote the cache tag. Historical `target-lane*` / `_build-lane*`
/// names stay name-gated.
fn needs_cargo_tag(name: &str) -> bool {
    is_extended_cargo_target_name(name)
        || (is_rust_fanout_target_name(name) && !name.starts_with("target-lane"))
}

fn is_shielded_lease_name(name: &str) -> bool {
    is_lane_build_root_name(name)
        || is_rust_fanout_target_name(name)
        || is_extended_cargo_target_name(name)
}

// ── DirSnapshot builder ────────────────────────────────────────────────────────

/// Reads the immediate children of `dir` and constructs an inert `DirSnapshot`.
///
/// This is the integration layer's responsibility: it reads the filesystem
/// once and passes the snapshot to pure domain functions.
pub fn read_dir_snapshot(dir: &Path) -> DirSnapshot {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return DirSnapshot::default();
    };

    let mut children = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        let file_name = entry.file_name().to_string_lossy().to_string();
        let extension = path.extension().and_then(|e| e.to_str()).map(|e| e.to_lowercase());
        let kind = match entry.file_type() {
            Ok(ft) if ft.is_dir() => EntryKind::Dir,
            Ok(ft) if ft.is_file() => EntryKind::File,
            _ => {
                // `entry.file_type()` only fails to resolve to file/dir here on
                // genuine `DT_UNKNOWN` results (rare — FUSE and a handful of
                // other filesystems don't populate `d_type`), not as a routine
                // path. Fall back to a `stat` via `Path::is_dir` in that case.
                if path.is_dir() {
                    EntryKind::Dir
                } else {
                    EntryKind::File
                }
            }
        };
        children.push(EntrySnapshot::new(path, file_name, extension, kind));
    }

    DirSnapshot { children }
}

// ── Disk-full-safe writer ──────────────────────────────────────────────────────

/// Outcome of [`write_or_dump_on_full`] — distinguishes a clean write to disk
/// from the degraded disk-full fallback so callers can report the truth
/// instead of unconditionally claiming a file exists at `path`.
///
/// Never collapse this back to `Ok(())`/bare success: `DumpedToStdout` means
/// there is **no file on disk at the requested path** — only the caller
/// knows whether raw stdout was captured, so the decision to warn (rather
/// than silently claim success) belongs at the call site, not here.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WriteOutcome {
    /// `contents` landed on disk at the requested path.
    Written,
    /// The write failed with `ErrorKind::StorageFull`; `contents` was dumped
    /// to stdout instead and **no file exists at the requested path**.
    DumpedToStdout,
}

impl WriteOutcome {
    /// True when the write actually landed on disk.
    pub fn is_written(self) -> bool {
        matches!(self, WriteOutcome::Written)
    }
}

/// Writes `contents` to `path`, but if the write fails because the volume is
/// full (`ENOSPC`), dumps the contents to stdout and returns
/// `Ok(WriteOutcome::DumpedToStdout)` instead of propagating the error.
///
/// A plan or receipt is evidence we must not lose to the very condition the tool
/// exists to fix: at ~0 bytes free, `std::fs::write` of a multi-KB JSON fails,
/// and silently losing it is how the original deadlock happened. Here we surface
/// it so the user can capture it and run `oclnr emergency` to recover space.
///
/// Callers MUST branch on the returned [`WriteOutcome`] rather than treating
/// `Ok(_)` as "file written" — see that type's docs for why.
pub fn write_or_dump_on_full(
    path: &Path,
    contents: &str,
    label: &str,
) -> anyhow::Result<WriteOutcome> {
    match std::fs::write(path, contents) {
        Ok(()) => Ok(WriteOutcome::Written),
        Err(e) if e.kind() == std::io::ErrorKind::StorageFull => {
            eprintln!("⚠️  Disk full — could not write {} to {}.", label, path.display());
            eprintln!("    Dumping it below; save it elsewhere, then run `oclnr emergency --yes`.");
            println!("{}", contents);
            Ok(WriteOutcome::DumpedToStdout)
        }
        Err(e) => Err(e).with_context(|| format!("writing {} to {}", label, path.display())),
    }
}

/// Writes `content` to `path`, optionally redacting local usernames and
/// credential-shaped values first (`redact: true`). This is the single
/// integration-layer chokepoint every noun that writes audit/plan/receipt
/// JSON should route through instead of calling `std::fs::write` directly,
/// so `--redact` applies uniformly without touching each noun's own
/// serialization logic. Built on `write_or_dump_on_full` so the ENOSPC
/// evidence-preservation behavior (dump to stdout rather than silently
/// losing the content) still applies regardless of `redact`.
///
/// Returns the underlying `WriteOutcome` (callers must still branch on it,
/// exactly as `write_or_dump_on_full` requires) alongside the
/// `RedactionLedger` produced when `redact` is true and something was
/// actually redacted (`None` when `redact` is false, or true with nothing
/// to redact).
///
/// # Examples
///
/// ```
/// use osx_clnr::integration::fs::{write_output_file, WriteOutcome};
///
/// // Positive: redaction applied, ledger populated, file contains no raw path.
/// let dir = tempfile::tempdir().unwrap();
/// let path = dir.path().join("out.json");
/// let content = r#"{"path":"/Users/example/dev"}"#;
/// let (outcome, ledger) = write_output_file(&path, content, true, "test output").unwrap();
/// assert!(outcome.is_written());
/// let ledger = ledger.expect("path was present, ledger should be Some");
/// assert!(!ledger.is_empty());
/// let written = std::fs::read_to_string(&path).unwrap();
/// assert!(!written.contains("example/dev"));
///
/// // Negative: redact=false writes content unchanged with no ledger.
/// let path2 = dir.path().join("out2.json");
/// let (outcome2, ledger2) = write_output_file(&path2, content, false, "test output").unwrap();
/// assert!(outcome2.is_written());
/// assert!(ledger2.is_none());
/// assert_eq!(std::fs::read_to_string(&path2).unwrap(), content);
/// ```
pub fn write_output_file(
    path: &Path,
    content: &str,
    redact: bool,
    label: &str,
) -> anyhow::Result<(WriteOutcome, Option<crate::domain::redaction::RedactionLedger>)> {
    if redact {
        let (redacted, ledger) = crate::domain::redaction::redact_serialized(content);
        let outcome = write_or_dump_on_full(path, &redacted, label)?;
        let ledger = if ledger.is_empty() { None } else { Some(ledger) };
        Ok((outcome, ledger))
    } else {
        let outcome = write_or_dump_on_full(path, content, label)?;
        Ok((outcome, None))
    }
}

// ── Volume free-space query ──────────────────────────────────────────────────────

/// Inert snapshot of a volume's capacity, as reported by `statvfs(2)`.
///
/// All values are in bytes. `available` is the space usable by an unprivileged
/// process (`f_bavail`) and is the right number to report as "free" to a user;
/// `free` (`f_bfree`) includes root-reserved blocks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VolumeSpace {
    pub total: u64,
    pub free: u64,
    pub available: u64,
}

impl VolumeSpace {
    /// Percentage of capacity used, 0–100. Returns 0 if `total` is 0.
    pub fn percent_used(&self) -> u8 {
        if self.total == 0 {
            return 0;
        }
        let used = self.total.saturating_sub(self.available);
        ((used as f64 / self.total as f64) * 100.0).round() as u8
    }
}

/// Queries the capacity of the volume containing `path` via `statvfs(2)`.
///
/// This is the integration layer's responsibility: it performs the OS call and
/// returns an inert [`VolumeSpace`] DTO for the domain/noun layers to format.
#[allow(unsafe_code)] // audited: libc::statvfs FFI for free-space sampling
pub fn volume_space(path: &Path) -> anyhow::Result<VolumeSpace> {
    use std::{ffi::CString, os::unix::ffi::OsStrExt};

    let c_path = CString::new(path.as_os_str().as_bytes())
        .with_context(|| format!("path contains NUL byte: {}", path.display()))?;

    // SAFETY: `stat` is zeroed and `c_path` is a valid NUL-terminated C string
    // that outlives the call. `statvfs` only writes into `stat` on success.
    let mut stat: libc::statvfs = unsafe { std::mem::zeroed() };
    let rc = unsafe { libc::statvfs(c_path.as_ptr(), &mut stat) };
    if rc != 0 {
        return Err(std::io::Error::last_os_error())
            .with_context(|| format!("statvfs failed for {}", path.display()));
    }

    // `f_frsize` is the fundamental block size used by the block counts.
    let frsize = stat.f_frsize as u64;
    Ok(VolumeSpace {
        total: frsize * stat.f_blocks as u64,
        free: frsize * stat.f_bfree as u64,
        available: frsize * stat.f_bavail as u64,
    })
}

// ── Content addressing ──────────────────────────────────────────────────────────

/// Computes the SHA-512 hex digest of a file's contents, streaming it in
/// 64 KiB chunks so large files don't need to be loaded into memory at once.
///
/// This is the integration layer's responsibility: it performs the file I/O
/// and delegates the actual digest algorithm to
/// [`crate::domain::crypto::hash_bytes`] one chunk at a time via a
/// `sha2::Sha512` streamer.
///
/// ```
/// use osx_clnr::integration::fs::generate_manifest;
/// use std::io::Write;
///
/// let mut file = tempfile::NamedTempFile::new().unwrap();
/// write!(file, "hello world").unwrap();
///
/// let digest = generate_manifest(file.path()).unwrap();
/// assert_eq!(digest.len(), 128); // SHA-512 hex digest is 64 bytes = 128 hex chars
///
/// // Refusal: a missing file yields an IError, not a panic.
/// assert!(generate_manifest(std::path::Path::new("/nonexistent/file")).is_err());
/// ```
pub fn generate_manifest(path: &Path) -> std::io::Result<String> {
    use std::io::Read as _;

    use sha2::Digest as _;

    let mut file = std::fs::File::open(path)?;
    let mut hasher = sha2::Sha512::new();
    let mut buffer = [0u8; 65536];

    loop {
        let n = file.read(&mut buffer)?;
        if n == 0 {
            break;
        }
        hasher.update(&buffer[..n]);
    }

    Ok(hex::encode(hasher.finalize()))
}

// ── Size estimation ────────────────────────────────────────────────────────────

/// Estimates size of a path recursively.
pub fn estimate_size(path: &Path, stats: Arc<Stats>) -> u64 {
    if path.is_file() {
        return std::fs::metadata(path)
            .map(|m| {
                stats.bytes_seen.fetch_add(m.blocks() * 512, Ordering::Relaxed);
                stats.files_seen.fetch_add(1, Ordering::Relaxed);
                m.blocks() * 512
            })
            .unwrap_or(0);
    }

    if !path.is_dir() {
        return 0;
    }

    let mut size = 0;
    let mut builder = WalkBuilder::new(path);
    builder
        .hidden(false)
        .ignore(false)
        .git_ignore(false)
        .git_global(false)
        .git_exclude(false)
        .follow_links(false)
        .same_file_system(true);

    for result in builder.build() {
        match result {
            Ok(entry) => {
                if let Ok(meta) = entry.metadata() {
                    if meta.is_file() {
                        let physical = meta.blocks() * 512;
                        size += physical;
                        stats.bytes_seen.fetch_add(physical, Ordering::Relaxed);
                        stats.files_seen.fetch_add(1, Ordering::Relaxed);
                    } else if meta.is_dir() {
                        stats.dirs_seen.fetch_add(1, Ordering::Relaxed);
                    }
                }
            }
            Err(err) => {
                stats.errors.fetch_add(1, Ordering::Relaxed);
                let path = match &err {
                    ignore::Error::WithPath { path, .. } => path.clone(),
                    ignore::Error::Loop { child, .. } => child.clone(),
                    _ => PathBuf::new(),
                };
                stats.error_details.lock().unwrap().push((path, err.to_string()));
            }
        }
    }
    size
}

/// Recency signal for fan-out lane build roots (`_build-lane*` /
/// `target-lane*`), deliberately narrower than a project-level walk.
///
/// The project-root rule walks interior files because a directory's mtime
/// only moves on direct-child changes; a lane root inverts that table. The
/// signal the fan-out cleanup law needs is narrower: a live compile writes
/// into the lane root continuously, and each direct-child add/remove touches
/// the root's own directory mtime. So for lane roots the only honest signal
/// is the lane root's own directory mtime — interior file freshness must NOT
/// suppress nomination (W651b: a bulk-copied lane with fresh interior files
/// but an old dir mtime never gated open, while gating on project-root
/// interior files suppressed ALL lanes under an actively-worked repo).
///
/// `hours == 0` (window disabled) means never recently-active, matching the
/// `ignore_recent_hours > 0 &&` guard this replaces.
fn is_lane_root_recently_active(lane_root: &Path, hours: u64) -> bool {
    if hours == 0 {
        return false;
    }
    let cutoff = std::time::SystemTime::now() - std::time::Duration::from_secs(hours * 3600);
    std::fs::metadata(lane_root)
        .and_then(|m| m.modified())
        .map(|modified| modified > cutoff)
        .unwrap_or(false)
}

// ── Parallel traversal ─────────────────────────────────────────────────────────

/// Recursively traverses a root path to find candidate files/folders.
///
/// For each directory encountered, this function builds an inert `DirSnapshot`
/// and passes it to the pure domain functions `detect_project_from_snapshot`
/// and `artifact_candidates_from_snapshot`.
pub fn scan_root(
    root: &Path,
    args: &ArgsSnapshot,
    candidates: Arc<DashMap<PathBuf, Candidate>>,
    stats: Arc<Stats>,
    known_tool_defs: &[ToolRootDef],
    tool_accs: Arc<DashMap<PathBuf, ToolRootAcc>>,
    scan_cache: Option<Arc<ScanCache>>,
) -> anyhow::Result<()> {
    if !root.exists() {
        if args.verbose {
            eprintln!("Skipping missing root: {}", root.display());
        }
        return Ok(());
    }

    let threads = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(8);

    // Same-checkout fan-out lane build roots (`_build-lane*`, `target-lane*`):
    // project detection cannot fire inside a build root (no mix.exs /
    // Cargo.toml at the build-root level), so when the scan root IS a lane
    // lease the walk previously found nothing — the observed blindspot where
    // an audit over N lane roots returned zero deletion candidates even at
    // --aggressive. Nominate the root wholesale, gated by the same
    // `ignore_recent_hours` recency window the fan-out cleanup law's
    // 60-minute-stale rule maps to, so a LIVE lane's root is never nominated.
    if let Some(name) = root.file_name().and_then(|s| s.to_str()) {
        if is_shielded_lease_name(name) {
            let tagged = cargo_cache_tag(root);
            let blocked_untagged = needs_cargo_tag(name) && !tagged;
            let recently_active = is_lane_root_recently_active(root, args.ignore_recent_hours);
            // #region agent log
            agent_debug_log(
                if blocked_untagged {
                    "A"
                } else if recently_active {
                    "D"
                } else {
                    "A"
                },
                "integration/fs.rs:scan_root",
                "scan root lease decision",
                serde_json::json!({
                    "name": name,
                    "blocked_untagged": blocked_untagged,
                    "recently_active": recently_active,
                    "nominated": !blocked_untagged && !recently_active,
                }),
            );
            // #endregion
            if !blocked_untagged && !recently_active {
                let cand = Candidate {
                    path: root.to_path_buf(),
                    reason: "lane build root (fan-out lease)".to_string(),
                };
                stats.candidates_seen.fetch_add(1, Ordering::Relaxed);
                candidates.insert(cand.path.clone(), cand);
            }
        }
    }

    let root_for_filter = root.to_path_buf();
    let stats_for_filter = stats.clone();
    let scan_cache_for_filter = scan_cache.clone();
    let candidates_for_filter = candidates.clone();

    // Memoizes a directory's freshly-read `DirSnapshot` between `filter_entry`
    // (which reads it once to compute the early-cutoff hash when a cached
    // entry's mtime has changed) and the main visitor closure below (which
    // needs the same snapshot again to detect projects/candidates). Without
    // this, both call sites independently called `read_dir_snapshot`, doing
    // the same `std::fs::read_dir` twice for every directory whose mtime had
    // changed but which turned out to be a real, walkable miss.
    let snapshot_memo: Arc<DashMap<PathBuf, DirSnapshot>> = Arc::new(DashMap::new());
    let snapshot_memo_for_filter = snapshot_memo.clone();

    // Hardlink byte dedupe, shared across every worker thread of this root's
    // walk: one inode under several names (cargo `target/debug` binaries,
    // rustup toolchain executables) must add its physical blocks to
    // `bytes_seen`/tool-root bytes once, not once per name. Files with the
    // normal `nlink == 1` never touch the set, keeping the hot path
    // lock-free. File *counts* stay per-name — each name is a real dirent.
    let linked_seen: Arc<Mutex<std::collections::HashSet<(u64, u64)>>> =
        Arc::new(Mutex::new(std::collections::HashSet::new()));
    let linked_seen_for_visitor = linked_seen.clone();

    // Bookkeeping consumed by `aggregate_subtrees` after the walk completes:
    // one `DirRecord` per freshly-visited directory (its own, non-recursive
    // stats + the candidates found directly within it), and one
    // `CachedDirEntry` per directory pruned via a scan-cache hit (already a
    // full recursive aggregate from a prior scan). Folding these bottom-up
    // yields true recursive subtree totals instead of the previous
    // shallow/immediate-children-only counts.
    let dir_records: Arc<Mutex<Vec<(PathBuf, DirRecord)>>> = Arc::new(Mutex::new(Vec::new()));
    let cache_hits: Arc<Mutex<Vec<(PathBuf, CachedDirEntry)>>> = Arc::new(Mutex::new(Vec::new()));
    let cache_hits_for_filter = cache_hits.clone();

    // Per-directory own (non-recursive) file count / physical bytes, fed by
    // the stat the walker already performs on every file. Replaces a second
    // `stat` of every file (`shallow_dir_stats`) that doubled the syscall
    // count of a cached scan. Merged per worker thread on drop.
    let own_stats: Arc<Mutex<std::collections::HashMap<PathBuf, (u64, u64)>>> =
        Arc::new(Mutex::new(std::collections::HashMap::new()));

    let mut builder = WalkBuilder::new(root);
    builder
        .hidden(false)
        .ignore(false)
        .git_ignore(false)
        .git_global(false)
        .git_exclude(false)
        .follow_links(false)
        .same_file_system(!args.all_filesystems)
        .threads(threads);

    builder.filter_entry(move |entry| {
        let path = entry.path();
        if path == root_for_filter {
            return true;
        }

        if is_macos_os_dir(path) {
            stats_for_filter.pruned_dirs.fetch_add(1, Ordering::Relaxed);
            return false;
        }

        if is_global_cache(path) {
            stats_for_filter.pruned_dirs.fetch_add(1, Ordering::Relaxed);
            return false;
        }

        if let Some(name) = path.file_name().and_then(|s| s.to_str()) {
            let tagged_fanout = needs_cargo_tag(name) && cargo_cache_tag(path);
            if is_traversal_barrier_name(name) || tagged_fanout {
                stats_for_filter.pruned_dirs.fetch_add(1, Ordering::Relaxed);
                return false;
            }
        }

        // Cache-based early cutoff: only directories are cached. A hit means
        // this directory's children (as of last scan) are unchanged, so we
        // fold the previously-recorded, true-recursive counts into `stats`,
        // re-insert its cached candidates into the live set, and prune
        // descent into the subtree instead of re-walking it.
        if let Some(cache) = &scan_cache_for_filter {
            if let Ok(meta) = entry.metadata() {
                if meta.is_dir() {
                    if let Ok(Some(prev)) = cache.get(path) {
                        let mtime = meta.mtime();
                        if prev.mtime == mtime {
                            fold_cached_stats(&stats_for_filter, &candidates_for_filter, &prev);
                            cache_hits_for_filter.lock().unwrap().push((path.to_path_buf(), prev));
                            return false;
                        }
                        // mtime changed — early-cutoff: check whether the
                        // child listing itself is actually unchanged (e.g. a
                        // benign atime-only touch or backup-tool utimes call).
                        let snap = read_dir_snapshot(path);
                        let hash = child_names_hash(&snap);
                        if cache_hit(&prev, mtime, hash) {
                            fold_cached_stats(&stats_for_filter, &candidates_for_filter, &prev);
                            cache_hits_for_filter.lock().unwrap().push((path.to_path_buf(), prev));
                            return false;
                        }
                        // Real change — this directory will be visited
                        // normally below. Stash the snapshot already read
                        // here so the main closure doesn't read it again.
                        snapshot_memo_for_filter.insert(path.to_path_buf(), snap);
                    }
                }
            }
        }
        true
    });

    let walker = builder.build_parallel();
    let args_snapshot = *args;
    let known_tool_defs: Arc<[ToolRootDef]> = Arc::from(known_tool_defs.to_vec());

    walker.run(|| {
        let candidates = candidates.clone();
        let stats = stats.clone();
        let known_tool_defs = known_tool_defs.clone();
        let tool_accs = tool_accs.clone();
        let scan_cache = scan_cache.clone();
        let snapshot_memo = snapshot_memo.clone();
        let dir_records = dir_records.clone();
        let linked_seen = linked_seen_for_visitor.clone();
        let mut own_acc = OwnStatsAcc::new(own_stats.clone());

        Box::new(move |result| {
            let entry = match result {
                Ok(e) => e,
                Err(err) => {
                    stats.errors.fetch_add(1, Ordering::Relaxed);
                    let path = match &err {
                        ignore::Error::WithPath { path, .. } => path.clone(),
                        ignore::Error::Loop { child, .. } => child.clone(),
                        _ => PathBuf::new(),
                    };
                    stats.error_details.lock().unwrap().push((path, err.to_string()));
                    return WalkState::Continue;
                }
            };

            let path = entry.path();
            if args_snapshot.verbose {
                eprintln!("Visiting: {}", path.display());
            }

            let meta = entry.metadata().ok();
            let mut is_dir = false;
            if scan_cache.is_some() {
                own_acc.record(path, meta.as_ref());
            }
            if let Some(meta) = &meta {
                if meta.is_file() {
                    let physical = meta.blocks() * 512;
                    stats.files_seen.fetch_add(1, Ordering::Relaxed);
                    let count_bytes = meta.nlink() <= 1
                        || linked_seen.lock().unwrap().insert((meta.dev(), meta.ino()));
                    if count_bytes {
                        stats.bytes_seen.fetch_add(physical, Ordering::Relaxed);
                    }
                    if args_snapshot.tool_roots {
                        record_tool_root_file(
                            path,
                            if count_bytes { physical } else { 0 },
                            meta.mtime(),
                            &known_tool_defs,
                            &tool_accs,
                        );
                    }
                } else if meta.is_dir() {
                    is_dir = true;
                    stats.dirs_seen.fetch_add(1, Ordering::Relaxed);
                    if args_snapshot.tool_roots {
                        record_tool_root_dir(path, &known_tool_defs, &tool_accs);
                    }
                }
            }

            if !is_dir {
                return WalkState::Continue;
            }

            // Build an inert snapshot of this directory's children and pass it
            // to pure domain functions. No live OS handles are passed into domain.
            // Reuse the snapshot already read in `filter_entry`'s early-cutoff
            // check, if any, instead of reading this directory a second time.
            let snap = snapshot_memo
                .remove(path)
                .map(|(_, s)| s)
                .unwrap_or_else(|| read_dir_snapshot(path));
            let mut own_candidates: Vec<Candidate> = Vec::new();
            if let Some(project) = detect_project_from_snapshot(&snap) {
                stats.projects_seen.fetch_add(1, Ordering::Relaxed);

                let found =
                    artifact_candidates_from_snapshot(path, &project, &args_snapshot, &snap);
                if !found.is_empty() {
                    stats.candidates_seen.fetch_add(found.len(), Ordering::Relaxed);

                    // Per-candidate recency gate. Only fan-out lane build
                    // roots (`_build-lane*` / `target-lane*`) are recency-
                    // shielded, and only by their OWN directory mtime: a
                    // live compile writes into the lane continuously, and
                    // the lane's dir mtime moves on direct-child churn.
                    //
                    // Plain regenerable build dirs (`target/`,
                    // `node_modules`, `_build`) are NOT recency-shielded,
                    // not even under an actively-developed project. The
                    // previous project-root rule (`is_recently_active`
                    // walking interior files to depth 6) meant any repo
                    // worked in the last 24h had its build dirs suppressed
                    // from EVERY plan — on this machine that permanently
                    // shielded a 166 GB `ggen/target` while the disk sat
                    // at 93% full (2026-10-10). A build dir is regenerable
                    // by definition (`cargo clean` is always safe); the
                    // worst case of cleaning one under an active project
                    // is one forced rebuild, never data loss.
                    for c in found {
                        let name = c.path.file_name().and_then(|s| s.to_str()).unwrap_or("");
                        let shielded = is_shielded_lease_name(name);
                        let blocked_untagged = needs_cargo_tag(name) && !cargo_cache_tag(&c.path);
                        let recently_active = shielded
                            && is_lane_root_recently_active(
                                &c.path,
                                args_snapshot.ignore_recent_hours,
                            );
                        if shielded {
                            // #region agent log
                            agent_debug_log(
                                if blocked_untagged {
                                    "A"
                                } else if recently_active {
                                    "D"
                                } else {
                                    "A"
                                },
                                "integration/fs.rs:candidate",
                                "fan-out lease nomination",
                                serde_json::json!({
                                    "name": name,
                                    "reason": c.reason,
                                    "blocked_untagged": blocked_untagged,
                                    "recently_active": recently_active,
                                    "nominated": !blocked_untagged && !recently_active,
                                }),
                            );
                            // #endregion
                        }
                        if blocked_untagged || recently_active {
                            continue;
                        }
                        candidates.insert(c.path.clone(), c.clone());
                        own_candidates.push(c);
                    }
                }
            }

            if scan_cache.is_some() {
                dir_records.lock().unwrap().push((
                    path.to_path_buf(),
                    DirRecord {
                        mtime: meta.as_ref().map(|m| m.mtime()).unwrap_or(0),
                        child_names_hash: child_names_hash(&snap),
                        // Filled from `own_stats` once the walk completes.
                        own_files: 0,
                        own_bytes: 0,
                        own_candidates,
                    },
                ));
            }

            WalkState::Continue
        })
    });

    if let Some(cache) = &scan_cache {
        let mut records = std::mem::take(&mut *dir_records.lock().unwrap());
        let mut own = std::mem::take(&mut *own_stats.lock().unwrap());
        for (path, rec) in &mut records {
            if let Some((files, bytes)) = own.remove(path) {
                rec.own_files = files;
                rec.own_bytes = bytes;
            }
        }
        let hits = std::mem::take(&mut *cache_hits.lock().unwrap());
        let staged = aggregate_subtrees(records, hits);
        if let Err(e) = cache.insert_batch(&staged) {
            // A cache write failure must never fail the scan itself.
            eprintln!("warning: failed to write scan cache: {e}");
        }
    }

    Ok(())
}

/// Per-directory bookkeeping collected during the parallel walk for every
/// freshly-visited (non-cache-hit) directory: its own, non-recursive stats
/// and the candidates found directly within it, plus enough identity
/// (mtime/hash) to write a cache entry once its subtree total is known.
/// Consumed by `aggregate_subtrees` after the walk completes.
struct DirRecord {
    mtime: i64,
    child_names_hash: u64,
    own_files: u64,
    own_bytes: u64,
    own_candidates: Vec<Candidate>,
}

/// Folds a cached directory's previously-recorded, true-recursive subtree
/// counts into `stats`, and re-inserts its cached candidates into the live
/// `candidates` set — used when a cache hit lets `scan_root` skip
/// re-descending into that subtree, so the pruned subtree still contributes
/// to totals and output exactly as a fresh scan would have.
fn fold_cached_stats(
    stats: &Stats,
    candidates: &DashMap<PathBuf, Candidate>,
    prev: &CachedDirEntry,
) {
    stats.dirs_seen.fetch_add(prev.dirs as usize, Ordering::Relaxed);
    stats.files_seen.fetch_add(prev.files as usize, Ordering::Relaxed);
    stats.bytes_seen.fetch_add(prev.bytes, Ordering::Relaxed);
    stats.candidates_seen.fetch_add(prev.candidates as usize, Ordering::Relaxed);
    for c in &prev.candidates_list {
        candidates.insert(c.path.clone(), c.clone());
    }
}

/// Computes true recursive subtree aggregates for every directory visited
/// during a `scan_root` call and returns the batch of `(path,
/// CachedDirEntry)` pairs to persist.
///
/// `records` holds one entry per freshly-visited directory with its own
/// (non-recursive) stats; `hits` holds one entry per directory pruned
/// because it hit the scan cache, whose `CachedDirEntry` is already a full
/// recursive aggregate from a prior scan. Every entry is folded into its
/// parent's running total, processing deepest paths first so a directory is
/// only finalized after every one of its descendants has already
/// contributed to it — a post-order reduction expressed as a single
/// depth-sorted pass rather than as recursion. Cache-hit directories
/// contribute to their ancestors' totals but are not re-emitted (nothing
/// about them changed); only freshly-visited directories get a new
/// `CachedDirEntry`.
fn aggregate_subtrees(
    records: Vec<(PathBuf, DirRecord)>,
    hits: Vec<(PathBuf, CachedDirEntry)>,
) -> Vec<(PathBuf, CachedDirEntry)> {
    struct Agg {
        dirs: u64,
        files: u64,
        bytes: u64,
        candidates: Vec<Candidate>,
        /// `Some((mtime, child_names_hash))` for freshly-visited directories,
        /// which need a new cache entry written; `None` for cache-hit
        /// directories, which only need to contribute to their ancestors.
        own: Option<(i64, u64)>,
    }

    let mut agg_map: std::collections::HashMap<PathBuf, Agg> = std::collections::HashMap::new();

    for (path, rec) in records {
        agg_map.insert(
            path,
            Agg {
                dirs: 1,
                files: rec.own_files,
                bytes: rec.own_bytes,
                candidates: rec.own_candidates,
                own: Some((rec.mtime, rec.child_names_hash)),
            },
        );
    }
    for (path, prev) in hits {
        agg_map.insert(
            path,
            Agg {
                dirs: prev.dirs,
                files: prev.files,
                bytes: prev.bytes,
                candidates: prev.candidates_list,
                own: None,
            },
        );
    }

    let mut paths: Vec<PathBuf> = agg_map.keys().cloned().collect();
    // Deepest paths first, so a directory only rolls up into its parent
    // once every one of its own descendants has already rolled up into it.
    paths.sort_by_key(|p| std::cmp::Reverse(p.components().count()));

    for path in &paths {
        let Some(parent) = path.parent() else {
            continue;
        };
        let (c_dirs, c_files, c_bytes, c_candidates) = {
            let Some(child) = agg_map.get(path) else {
                continue;
            };
            (child.dirs, child.files, child.bytes, child.candidates.clone())
        };
        if let Some(parent_agg) = agg_map.get_mut(parent) {
            parent_agg.dirs += c_dirs;
            parent_agg.files += c_files;
            parent_agg.bytes += c_bytes;
            parent_agg.candidates.extend(c_candidates);
        }
    }

    agg_map
        .into_iter()
        .filter_map(|(path, agg)| {
            let (mtime, child_names_hash) = agg.own?;
            Some((
                path,
                CachedDirEntry {
                    mtime,
                    child_names_hash,
                    files: agg.files,
                    bytes: agg.bytes,
                    dirs: agg.dirs,
                    candidates: agg.candidates.len() as u64,
                    candidates_list: agg.candidates,
                },
            ))
        })
        .collect()
}

/// Per-worker accumulator of each directory's *immediate* file count and
/// physical byte total, driven by the stat the walker already made for every
/// entry (no second `stat`). `scan_root` combines these per-directory "own"
/// totals with descendant totals in `aggregate_subtrees` to produce the true
/// recursive aggregate stored in `CachedDirEntry`.
///
/// The ignore crate's parallel walker yields one directory's entries
/// consecutively from a single worker, so a run of same-parent entries is
/// folded locally and only merged into the shared map on parent change and
/// on drop (workers are joined before `walk` returns, so every run flushes).
///
/// Counting rule is the one `shallow_dir_stats` had: regular files count via
/// the walker's `lstat`; a symlink / special file / failed stat falls back to
/// a following `stat` and counts when it resolves to a non-directory.
struct OwnStatsAcc {
    shared: Arc<Mutex<std::collections::HashMap<PathBuf, (u64, u64)>>>,
    cur: Option<(PathBuf, u64, u64)>,
}

impl OwnStatsAcc {
    fn new(shared: Arc<Mutex<std::collections::HashMap<PathBuf, (u64, u64)>>>) -> Self {
        Self { shared, cur: None }
    }

    fn record(&mut self, path: &Path, meta: Option<&std::fs::Metadata>) {
        let (files, bytes) = match meta {
            Some(m) if m.is_file() => (1, m.blocks() * 512),
            Some(m) if m.is_dir() => return,
            _ => match std::fs::metadata(path) {
                Ok(m) if !m.is_dir() => (1, m.blocks() * 512),
                _ => return,
            },
        };
        let Some(parent) = path.parent() else {
            return;
        };
        match &mut self.cur {
            Some((p, f, b)) if p.as_path() == parent => {
                *f += files;
                *b += bytes;
            }
            _ => {
                self.flush();
                self.cur = Some((parent.to_path_buf(), files, bytes));
            }
        }
    }

    fn flush(&mut self) {
        if let Some((p, f, b)) = self.cur.take() {
            let mut map = self.shared.lock().unwrap_or_else(|e| e.into_inner());
            let slot = map.entry(p).or_insert((0, 0));
            slot.0 += f;
            slot.1 += b;
        }
    }
}

impl Drop for OwnStatsAcc {
    fn drop(&mut self) {
        self.flush();
    }
}

// ── Disk breakdown by top-level directory ─────────────────────────────────────

/// Walks `root` in parallel and returns total byte usage bucketed by each
/// immediate child of `root`, sorted largest-first.
///
/// Hidden directories are included. No artifact-specific pruning is applied —
/// every file under every child is counted.
///
/// Equivalent to `breakdown_sizes_depth(root, 1)`.
pub fn breakdown_sizes(root: &Path) -> anyhow::Result<Vec<(PathBuf, u64)>> {
    breakdown_sizes_depth(root, 1)
}

/// Walks `root` in parallel and returns total byte usage bucketed by each
/// descendant path truncated to `max_depth` path components below `root`,
/// sorted largest-first.
///
/// `max_depth == 1` reproduces [`breakdown_sizes`]'s immediate-children
/// bucketing. `max_depth == 2` additionally splits each immediate child into
/// its own immediate children (e.g. a bucket for `~/Library` becomes separate
/// buckets for `~/Library/Containers`, `~/Library/Caches`, ...), which is what
/// actually surfaces a specific offender instead of one giant catch-all
/// directory.
///
/// Hidden directories are included. No artifact-specific pruning is applied —
/// every file under every bucketed path is counted, using physical block
/// allocation (`st_blocks * 512`) rather than logical size, so sparse files
/// (e.g. VM disk images) are attributed by actual disk usage, not apparent
/// size.
pub fn breakdown_sizes_depth(root: &Path, max_depth: usize) -> anyhow::Result<Vec<(PathBuf, u64)>> {
    let max_depth = max_depth.max(1);
    let buckets: Arc<DashMap<PathBuf, AtomicU64>> = Arc::new(DashMap::new());

    // Pre-populate buckets for every path up to `max_depth` components below
    // `root`, so a bucket with zero matching files still shows up as 0 bytes
    // rather than being silently absent from the results.
    fn seed_buckets(dir: &Path, depth_remaining: usize, buckets: &DashMap<PathBuf, AtomicU64>) {
        let Ok(entries) = std::fs::read_dir(dir) else { return };
        for entry in entries.flatten() {
            let path = entry.path();
            buckets.insert(path.clone(), AtomicU64::new(0));
            if depth_remaining > 1 {
                let is_dir = entry.file_type().map(|t| t.is_dir()).unwrap_or(false);
                if is_dir {
                    seed_buckets(&path, depth_remaining - 1, buckets);
                }
            }
        }
    }
    seed_buckets(root, max_depth, &buckets);

    let threads = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(8);

    let mut builder = WalkBuilder::new(root);
    builder
        .hidden(false)
        .ignore(false)
        .git_ignore(false)
        .git_global(false)
        .git_exclude(false)
        .follow_links(false)
        .same_file_system(false)
        .threads(threads);

    let root_pb = root.to_path_buf();
    let buckets_w = buckets.clone();

    builder.build_parallel().run(|| {
        let buckets = buckets_w.clone();
        let root = root_pb.clone();
        Box::new(move |result| {
            let entry = match result {
                Ok(e) => e,
                Err(_) => return WalkState::Continue,
            };
            let Ok(meta) = entry.metadata() else {
                return WalkState::Continue;
            };
            if !meta.is_file() {
                return WalkState::Continue;
            }
            let path = entry.path();
            let Ok(rel) = path.strip_prefix(&root) else {
                return WalkState::Continue;
            };
            // Truncate the relative path to at most `max_depth` components,
            // then find the deepest pre-seeded bucket that prefix matches —
            // this lets a file at depth 5 still credit a depth-2 bucket when
            // that's as deep as seeding went (e.g. no permission to list a
            // deeper directory during seeding, or a symlink boundary).
            let truncated: PathBuf = rel.components().take(max_depth).collect();
            if truncated.as_os_str().is_empty() {
                return WalkState::Continue;
            }
            let mut candidate = root.join(&truncated);
            loop {
                if let Some(bucket) = buckets.get(&candidate) {
                    // Physical allocation, not logical size (handles sparse files).
                    bucket.fetch_add(meta.blocks() * 512, Ordering::Relaxed);
                    break;
                }
                if !candidate.pop() || candidate == root {
                    break;
                }
            }
            WalkState::Continue
        })
    });

    let mut results: Vec<(PathBuf, u64)> =
        buckets.iter().map(|e| (e.key().clone(), e.value().load(Ordering::Relaxed))).collect();

    results.sort_by(|a, b| b.1.cmp(&a.1));
    Ok(results)
}

// ── Cargo target-dir discovery ────────────────────────────────────────────────

/// Walks `root` and returns every `target/` directory whose parent contains
/// `Cargo.toml` or `Cargo.lock`, together with its physical size on disk.
///
/// Uses jwalk's `process_read_dir` to prune `target/` dirs from descent so
/// their contents are never walked — only the top-level entry is inspected.
/// Size is computed with a second parallel walk over each found dir.
pub fn find_cargo_target_dirs(root: &Path) -> anyhow::Result<Vec<(PathBuf, u64)>> {
    use jwalk::{Parallelism, WalkDir};
    use rayon::prelude::*;

    let found: Arc<Mutex<Vec<PathBuf>>> = Arc::new(Mutex::new(Vec::new()));
    let found_w = found.clone();

    WalkDir::new(root)
        .skip_hidden(false)
        .follow_links(false)
        .parallelism(Parallelism::RayonNewPool(0))
        .process_read_dir(move |_, parent, _, children| {
            let is_cargo_project =
                parent.join("Cargo.toml").exists() || parent.join("Cargo.lock").exists();

            if is_cargo_project {
                children.retain(|e| {
                    let Ok(e) = e else { return true };
                    let fname = e.file_name().to_string_lossy();
                    if e.file_type().is_dir() && (fname == "target" || fname.starts_with("target_"))
                    {
                        found_w.lock().unwrap().push(parent.join(e.file_name()));
                        return false; // prune — don't descend into target/
                    }
                    true
                });
            }
        })
        .into_iter()
        .for_each(|_| {});

    let dirs = {
        let mut guard = found.lock().unwrap();
        std::mem::take(&mut *guard)
    };

    // Compute physical sizes in parallel across all found target dirs.
    let mut with_sizes: Vec<(PathBuf, u64)> = dirs
        .into_par_iter()
        .map(|dir| {
            let size = physical_dir_size(&dir);
            (dir, size)
        })
        .collect();

    with_sizes.sort_unstable_by(|a, b| b.1.cmp(&a.1));
    Ok(with_sizes)
}

/// Computes physical disk usage of a directory tree (blocks × 512).
///
/// Hardlinked files (one inode under several names) are attributed once —
/// see [`physical_dir_size_impl`] — so a cargo `target/` with its customary
/// `debug/foo` ↔ `debug/deps/foo-<hash>` hardlink pair no longer reports the
/// binary's blocks twice.
///
/// Walks **serially** (`jwalk::Parallelism::Serial`) rather than spinning up
/// its own rayon thread pool. This function is called from `plan::build`
/// inside an outer `candidate_vec.par_iter()` across every plan candidate
/// (up to 200+ on large runs). Previously each call used
/// `Parallelism::RayonNewPool(0)`, which spins up a brand-new, all-CPU-sized
/// rayon pool *per call* — with N candidates in flight concurrently under
/// the outer `par_iter`, that meant N nested full-size thread pools
/// contending for the same CPUs simultaneously. That nested-pool storm is
/// the confirmed root cause of `plan build` taking 30-70+ minutes on large
/// candidate sets (219+ candidates), versus running fine at ~119. The outer
/// `par_iter` already provides parallelism *across* candidates, so each
/// individual directory walk only needs to run on its own worker thread —
/// serial jwalk traversal, no extra pool.
///
/// For a single directory walked outside any outer parallel context (e.g.
/// `emergency::run`, which loops over a handful of cache paths on the main
/// thread), see [`physical_dir_size_parallel`] instead — there, spinning up
/// jwalk's own rayon pool for that one walk is a net win with no nesting
/// hazard.
pub fn physical_dir_size(path: &Path) -> u64 {
    physical_dir_size_impl(path, jwalk::Parallelism::Serial)
}

/// Same as [`physical_dir_size`], but lets jwalk use its own rayon pool
/// (`RayonNewPool(0)`, sized to all CPUs) to parallelize the walk itself.
///
/// Only use this for a **single** directory walked outside of any outer
/// `par_iter`/rayon context — e.g. `emergency::run`'s cache sweep, which
/// walks a handful of paths sequentially on the main thread and benefits
/// from jwalk parallelizing each individual walk. Calling this from inside
/// an outer parallel loop reintroduces the nested-pool-storm bug that
/// [`physical_dir_size`]'s doc comment describes.
pub fn physical_dir_size_parallel(path: &Path) -> u64 {
    physical_dir_size_impl(path, jwalk::Parallelism::RayonNewPool(0))
}

fn physical_dir_size_impl(path: &Path, parallelism: jwalk::Parallelism) -> u64 {
    use std::collections::HashSet;

    use jwalk::WalkDir;

    // One inode, several directory entries: cargo hardlinks
    // `target/debug/foo` ↔ `target/debug/deps/foo-<hash>` and rustup
    // hardlinks each toolchain's `cargo`/`rustc` binaries, so summing every
    // name's blocks double/triple-counts the same physical allocation and
    // plans over-claim reclaimable bytes. Attribute each linked inode's
    // blocks once, at its first-seen name. Files with the normal
    // `nlink == 1` — the overwhelming majority — never touch the shared
    // set, so the hot path stays lock-free.
    let linked_seen: Mutex<HashSet<(u64, u64)>> = Mutex::new(HashSet::new());

    WalkDir::new(path)
        .skip_hidden(false)
        .follow_links(false)
        .parallelism(parallelism)
        .into_iter()
        .filter_map(|e| e.ok())
        .filter_map(|e| e.metadata().ok())
        .filter(|m| m.is_file())
        .map(|m| {
            if m.nlink() > 1 && !linked_seen.lock().unwrap().insert((m.dev(), m.ino())) {
                return 0;
            }
            m.blocks() * 512
        })
        .sum()
}

// ── Fast large-file search ─────────────────────────────────────────────────────

/// Returns `true` only when an entry's device ID was observed and matches `root_dev`.
///
/// Fails closed (`false`) on stat errors (`None`) so cross-device boundaries are
/// never crossed silently.
fn is_same_device_entry(meta_dev: Option<u64>, root_dev: u64) -> bool {
    matches!(meta_dev, Some(dev) if dev == root_dev)
}

/// Finds every file >= `min_bytes` under `root` as fast as possible.
///
/// Uses `jwalk` (rayon work-stealing + `fstatat`) which is ~2-3× faster than
/// `ignore::WalkBuilder` for raw traversal because there is no gitignore
/// overhead. Directories on a different device than `root` are pruned before
/// descent to avoid `/dev`, network mounts, and APFS snapshot volumes.
///
/// Returns results sorted largest-first. `progress` is called with
/// `(files_scanned, large_files_found)` periodically so the caller can drive
/// a live display.
pub fn find_large_files(
    root: &Path,
    min_bytes: u64,
    progress: impl Fn(u64, u64) + Send + Sync + 'static,
) -> anyhow::Result<Vec<(PathBuf, u64)>> {
    use std::os::unix::fs::MetadataExt as _;

    use jwalk::{Parallelism, WalkDir};

    let root_dev = std::fs::metadata(root)
        .with_context(|| format!("Cannot stat root: {}", root.display()))?
        .dev();

    let files_scanned = Arc::new(AtomicU64::new(0));
    let large_found = Arc::new(AtomicU64::new(0));

    // Report each hardlinked inode once, at its first-seen name: a cargo
    // `target/debug/foo` ↔ `deps/foo-<hash>` pair would otherwise appear as
    // two multi-hundred-MB entries in the large-file listing for one shared
    // allocation. Names with the normal `nlink == 1` never take the lock.
    let linked_seen: Arc<Mutex<std::collections::HashSet<(u64, u64)>>> =
        Arc::new(Mutex::new(std::collections::HashSet::new()));

    let files_scanned_cb = files_scanned.clone();
    let large_found_cb = large_found.clone();

    // Spawn a progress-reporting thread that fires every 250 ms.
    let progress = Arc::new(progress);
    let progress_cb = progress.clone();
    let files_for_thread = files_scanned.clone();
    let large_for_thread = large_found.clone();
    let (stop_tx, stop_rx) = std::sync::mpsc::channel::<()>();
    std::thread::spawn(move || loop {
        std::thread::sleep(std::time::Duration::from_millis(250));
        if stop_rx.try_recv().is_ok() {
            break;
        }
        progress_cb(
            files_for_thread.load(Ordering::Relaxed),
            large_for_thread.load(Ordering::Relaxed),
        );
    });

    let mut results: Vec<(PathBuf, u64)> = WalkDir::new(root)
        .skip_hidden(false)
        .follow_links(false)
        .parallelism(Parallelism::RayonNewPool(0)) // 0 = use all cores
        .process_read_dir(move |_, _, _, children| {
            // Prune entries on a different device (or unreadable) before we ever descend.
            children.retain(|e| {
                let Ok(e) = e else { return false };
                // DirEntry from jwalk carries metadata already read by fstatat.
                is_same_device_entry(e.metadata().ok().map(|m| m.dev()), root_dev)
            });
        })
        .into_iter()
        .filter_map(|entry| {
            let entry = entry.ok()?;
            let ft = entry.file_type();
            if !ft.is_file() {
                return None;
            }
            let meta = entry.metadata().ok()?;
            // Physical bytes on disk, not logical file size.
            // APFS sparse files (Docker.raw, VM images) report a huge `len()`
            // but only allocate the blocks they actually wrote.
            let physical = meta.blocks() * 512;
            files_scanned_cb.fetch_add(1, Ordering::Relaxed);
            let already_seen =
                meta.nlink() > 1 && !linked_seen.lock().unwrap().insert((meta.dev(), meta.ino()));
            if already_seen || physical < min_bytes {
                return None;
            }
            large_found_cb.fetch_add(1, Ordering::Relaxed);
            Some((entry.path(), physical))
        })
        .collect();

    let _ = stop_tx.send(());

    // Final progress tick.
    progress(files_scanned.load(Ordering::Relaxed), large_found.load(Ordering::Relaxed));

    results.sort_unstable_by(|a, b| b.1.cmp(&a.1));
    Ok(results)
}

// ── macOS-aware force deletion ─────────────────────────────────────────────────

/// Removes a directory tree, clearing macOS immutable flags (`UF_IMMUTABLE`)
/// and making all entries user-writable before deletion.
///
/// Regular `std::fs::remove_dir_all` fails on paths like `~/.npm/_cacache`
/// because npm sets the `uchg` immutable flag on blobs. This function does a
/// two-pass fix — flags then permissions — before the final remove.
///
/// Returns an error with a hint to use `sudo` if files are root-owned.
pub fn force_remove_dir_all(path: &Path) -> anyhow::Result<()> {
    use std::os::unix::fs::PermissionsExt;

    // A symlink root would make chflags/chmod/remove act on the link target.
    refuse_if_symlink(path)?;

    if !path.exists() {
        return Ok(());
    }

    // Pass 1 — clear macOS immutable flags (nouchg = user immutable, noschg = sys immutable).
    // We do not abort on failure here (chflags can legitimately fail on root-owned or
    // SIP-protected files while the rest of the tree still succeeds), but the failure
    // itself — exit status and stderr — is captured so it can be surfaced in the final
    // error if `remove_dir_all` subsequently fails.
    let mut chflags_failure: Option<String> = None;
    match std::process::Command::new("chflags").args(["-R", "nouchg,noschg"]).arg(path).output() {
        Ok(output) if !output.status.success() => {
            chflags_failure = Some(format!(
                "chflags -R nouchg,noschg {} exited with {}: {}",
                path.display(),
                output.status,
                String::from_utf8_lossy(&output.stderr).trim()
            ));
        }
        Err(err) => {
            chflags_failure = Some(format!("failed to spawn chflags on {}: {err}", path.display()));
        }
        Ok(_) => {}
    }

    // Pass 2 — make every entry user-writable so remove_dir_all can proceed. Per-entry
    // failures are collected (not discarded) so the final error can name the specific
    // blocking subpaths instead of a generic "some entries may be root-owned" guess.
    let mut builder = WalkBuilder::new(path);
    builder
        .hidden(false)
        .ignore(false)
        .git_ignore(false)
        .git_global(false)
        .git_exclude(false)
        .follow_links(false)
        .same_file_system(true);

    let mut chmod_failures: Vec<(std::path::PathBuf, std::io::Error)> = Vec::new();
    for result in builder.build() {
        let Ok(entry) = result else { continue };
        // set_permissions dereferences symlinks (chmod outside the tree): skip them.
        if entry.file_type().map(|ft| ft.is_symlink()).unwrap_or(false) {
            continue;
        }
        let is_dir = entry.file_type().map(|ft| ft.is_dir()).unwrap_or(false);
        let mode = if is_dir { 0o700u32 } else { 0o600u32 };
        if let Err(err) =
            std::fs::set_permissions(entry.path(), std::fs::Permissions::from_mode(mode))
        {
            chmod_failures.push((entry.path().to_path_buf(), err));
        }
    }
    // Entries that vanished between enumeration and chmod (a concurrent remover
    // winning the race) are not blockers — naming them in a later error context
    // would report phantom paths. The real blockers are the surviving failures.
    chmod_failures.retain(|(_, err)| err.kind() != std::io::ErrorKind::NotFound);

    // Final removal. A concurrent remover (another oclnr lane, a parallel
    // cache-clean pass) may delete the tree between the `path.exists()` gate
    // above and this call; `NotFound` here means the removal already succeeded,
    // not that it failed — the same race `delete_dir_all`'s residue check
    // tolerates for the plan-bound path.
    match std::fs::remove_dir_all(path) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(err).with_context(|| {
        let mut msg = format!(
            "Could not remove {}. Some entries may be root-owned — try: sudo rm -rf {}",
            path.display(),
            path.display()
        );
        if let Some(chflags_err) = &chflags_failure {
            msg.push_str(&format!("\n  chflags failure: {chflags_err}"));
        }
        if !chmod_failures.is_empty() {
                msg.push_str(&format!(
                    "\n  Blocked by {} entries whose permissions could not be changed, including: {}",
                    chmod_failures.len(),
                    chmod_failures
                        .iter()
                        .take(5)
                        .map(|(p, e)| format!("{} ({e})", p.display()))
                        .collect::<Vec<_>>()
                        .join(", ")
                ));
            }
            msg
        })
    }
}

// ── Plan-bound deletion ────────────────────────────────────────────────────────

/// Refuses a path that is itself a symlink, using `symlink_metadata` so the
/// check does not dereference the link the way `Path::is_file`/`Path::is_dir`
/// do.
///
/// This closes a TOCTOU window between plan-build/approval time and
/// `delete execute` time: a plan is built, inspected, and approved as
/// separate invocations with a real time gap, during which anything with
/// write access to the parent directory can replace `path` with a symlink to
/// an arbitrary target (e.g. `~/.ssh/id_rsa`, or a path `is_macos_os_dir`'s
/// literal-string denylist would otherwise have blocked). Callers must run
/// this check — and skip any content read (hashing, manifest generation) —
/// before ever touching `path` again.
///
/// ```
/// use osx_clnr::integration::fs::refuse_if_symlink;
///
/// // Positive: a real file passes through untouched.
/// let file = tempfile::NamedTempFile::new().unwrap();
/// assert!(refuse_if_symlink(file.path()).is_ok());
///
/// // Refusal: a symlink is rejected outright, target never touched.
/// #[cfg(unix)]
/// {
///     let dir = tempfile::tempdir().unwrap();
///     let target = dir.path().join("target.txt");
///     std::fs::write(&target, b"secret").unwrap();
///     let link = dir.path().join("link");
///     std::os::unix::fs::symlink(&target, &link).unwrap();
///     assert!(refuse_if_symlink(&link).is_err());
/// }
/// ```
pub fn refuse_if_symlink(path: &Path) -> anyhow::Result<()> {
    match std::fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_symlink() => {
            anyhow::bail!(
                "refusing to delete: path is a symlink, plan target may have been swapped: {}",
                path.display()
            );
        }
        _ => Ok(()),
    }
}

/// Deletes a single file from the filesystem.
///
/// Returns `Ok(())` on success. Returns `Err` if the path is not a file or
/// if the OS-level deletion fails.
///
/// **Callers must hold a validated `DeletionPlan` before invoking this.**
pub fn delete_file(path: &Path) -> anyhow::Result<()> {
    // Check for a swapped-in symlink via symlink_metadata BEFORE any
    // dereferencing check (is_file() below would silently follow it).
    refuse_if_symlink(path)?;
    if !path.is_file() {
        anyhow::bail!("delete_file: expected a file but path is not a file: {}", path.display());
    }
    std::fs::remove_file(path)?;
    Ok(())
}

/// Error from a directory-tree deletion that got partway through a large
/// subtree before failing. `std::fs::remove_dir_all` (and the `chflags`
/// fallback `force_remove_dir_all`) offer no partial-progress accounting of
/// their own: if half the children are removed and then one
/// permission-denied file aborts the walk, the OS call just returns a single
/// `Err` with no record of which specific paths actually disappeared versus
/// which are still on disk.
///
/// `remaining_paths`/`remaining_bytes` are populated by a post-failure walk
/// of the target root so callers (the plan-bound deletion path in
/// particular) can report the real, non-zero bytes reclaimed and persist
/// which subpaths survived, rather than collapsing the whole subtree's
/// outcome into "Failed, 0 bytes freed" when a real, unrecoverable partial
/// deletion already happened.
#[derive(Debug)]
pub struct PartialDeleteError {
    /// The underlying error from the final removal attempt.
    pub source: anyhow::Error,
    /// Paths (files and directories) still present on disk under the target
    /// root, discovered by walking `path` after the failed removal. Empty
    /// means either nothing was removed before failing, or the entire tree
    /// still exists (nothing was reclaimed).
    pub remaining_paths: Vec<PathBuf>,
    /// Physical bytes (blocks * 512) still occupied by `remaining_paths`.
    /// `original_bytes.saturating_sub(remaining_bytes)` is the real amount
    /// actually reclaimed by a partial deletion.
    pub remaining_bytes: u64,
}

impl std::fmt::Display for PartialDeleteError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{} ({} paths / {} bytes remain on disk)",
            self.source,
            self.remaining_paths.len(),
            self.remaining_bytes
        )
    }
}

impl std::error::Error for PartialDeleteError {}

/// Walks `path` after a failed removal and returns every surviving
/// file/dir path under it, plus the total physical bytes those files still
/// occupy. Returns `(vec![], 0)` if `path` no longer exists (the removal
/// actually succeeded in full despite the reported error, e.g. a race with
/// another process finishing the job concurrently).
fn walk_remaining(path: &Path) -> (Vec<PathBuf>, u64) {
    if !path.exists() {
        return (Vec::new(), 0);
    }
    let mut remaining = Vec::new();
    let mut bytes = 0u64;
    let mut builder = WalkBuilder::new(path);
    builder
        .hidden(false)
        .ignore(false)
        .git_ignore(false)
        .git_global(false)
        .git_exclude(false)
        .follow_links(false)
        .same_file_system(true);
    for result in builder.build() {
        let Ok(entry) = result else { continue };
        if entry.file_type().map(|ft| ft.is_file()).unwrap_or(false) {
            if let Ok(meta) = entry.metadata() {
                bytes += meta.blocks() * 512;
            }
        }
        remaining.push(entry.path().to_path_buf());
    }
    (remaining, bytes)
}

/// Recursively deletes a directory and all its contents.
///
/// Returns `Ok(())` on success. Returns `Err(PartialDeleteError)` if the
/// OS-level deletion fails partway through — the error carries the specific
/// paths and bytes that survived the attempt, discovered by a post-failure
/// walk, so a caller never has to collapse a real partial reclaim into
/// "nothing happened." Returns `Err` (via `.into()`) if the path is not a
/// directory — no walk is attempted in that case since nothing was removed.
///
/// **Callers must hold a validated `DeletionPlan` before invoking this.**
pub fn delete_dir_all(path: &Path) -> Result<(), PartialDeleteError> {
    // Check for a swapped-in symlink via symlink_metadata BEFORE any
    // dereferencing check (is_dir() below would silently follow it).
    if let Err(e) = refuse_if_symlink(path) {
        return Err(PartialDeleteError {
            source: e,
            remaining_paths: Vec::new(),
            remaining_bytes: 0,
        });
    }
    if !path.is_dir() {
        return Err(PartialDeleteError {
            source: anyhow::anyhow!(
                "delete_dir_all: expected a directory but path is not a dir: {}",
                path.display()
            ),
            remaining_paths: Vec::new(),
            remaining_bytes: 0,
        });
    }
    // Try standard removal first as it's fastest.
    if std::fs::remove_dir_all(path).is_err() {
        // Fallback to macOS-specific force removal if standard fails (e.g. immutable flags).
        if let Err(source) = force_remove_dir_all(path) {
            let (remaining_paths, remaining_bytes) = walk_remaining(path);
            return Err(PartialDeleteError { source, remaining_paths, remaining_bytes });
        }
    }
    Ok(())
}

/// Recursively deletes a directory and all its contents, invoking `on_bytes`
/// with each file's size immediately after that file is removed from disk.
///
/// Exists alongside `delete_dir_all` specifically so a caller watching a
/// single very large directory delete (e.g. a 24GB `target/`) can report
/// real sub-item progress — bytes removed so far — instead of the position
/// staying frozen for the entire call, which reads as "hung" to a user
/// watching a bar sized to item *count* rather than bytes.
///
/// Walks the tree once, deletes deepest paths first (files before their
/// parent directories), and falls back to the immutable-flag-aware
/// `force_remove_dir_all` for anything the plain walk could not remove
/// (root-owned or `chflags`-protected entries) — so this variant is no less
/// capable than `delete_dir_all`, only more observable while it runs.
///
/// Returns `Ok(())` on success. Returns `Err` if the path is not a directory
/// or if the OS-level deletion ultimately fails.
///
/// **Callers must hold a validated `DeletionPlan` before invoking this.**
pub fn delete_dir_all_with_progress(
    path: &Path,
    mut on_bytes: impl FnMut(u64),
) -> anyhow::Result<()> {
    // Check for a swapped-in symlink via symlink_metadata BEFORE any
    // dereferencing check (is_dir() below would silently follow it) — same
    // TOCTOU protection as delete_dir_all.
    refuse_if_symlink(path)?;
    if !path.is_dir() {
        anyhow::bail!(
            "delete_dir_all_with_progress: expected a directory but path is not a dir: {}",
            path.display()
        );
    }

    // Single walk, collecting each entry's path/kind up front so deletion
    // order can be computed (deepest-first) without repeatedly re-walking
    // the shrinking tree. Sizes are deliberately *not* captured here: the
    // `on_bytes` report stats each file at the moment it is actually
    // removed below, so the number reflects the file as it existed at
    // removal time.
    let mut entries: Vec<(PathBuf, bool)> = Vec::new();
    let builder = WalkBuilder::new(path)
        .hidden(false)
        .ignore(false)
        .git_ignore(false)
        .git_global(false)
        .git_exclude(false)
        .follow_links(false)
        .same_file_system(true)
        .build();
    for entry in builder.flatten() {
        let p = entry.path().to_path_buf();
        if p == path {
            continue;
        }
        let is_dir = entry.file_type().map(|ft| ft.is_dir()).unwrap_or(false);
        entries.push((p, is_dir));
    }

    // Deepest paths first: files (and empty subdirectories) are removed
    // before the directories that contain them.
    entries.sort_by(|a, b| b.0.components().count().cmp(&a.0.components().count()));

    for (p, is_dir) in &entries {
        if *is_dir {
            // A removed directory releases no tracked bytes of its own —
            // only files carry an `on_bytes` report.
            let _ = std::fs::remove_dir(p);
        } else {
            // Attribute the file's physical allocation (blocks × 512 — the
            // same measure every plan and audit number in this codebase
            // uses; `len()` would overstate sparse files like VM images)
            // only when this unlink actually releases it: a hardlinked file
            // (cargo's `target/debug/foo` ↔ `deps/foo-<hash>` pair is the
            // everyday case) frees nothing until its *last* name is
            // removed. Stat immediately before the unlink so the removal of
            // a sibling hardlink earlier in this same pass is reflected in
            // `nlink` — the last-removed name reports the blocks, its
            // earlier aliases report 0, and the sum is the true reclaim.
            let freed = match std::fs::symlink_metadata(p) {
                Ok(meta) if meta.nlink() <= 1 => meta.blocks() * 512,
                Ok(_) => 0,
                // Stat lost the race (file already gone) — the remove
                // below fails the same way and nothing is reported.
                Err(_) => 0,
            };
            if std::fs::remove_file(p).is_ok() {
                on_bytes(freed);
            }
        }
        // Errors here (permission, immutable flags, race with another
        // process) are not fatal to this pass — anything left over is
        // swept up by the force-removal fallback below, which is what
        // reports the real, final error if removal still fails.
    }

    // Clean up the root itself, and anything the per-entry pass above could
    // not remove (stuck entries leave the directory non-empty).
    if path.exists() {
        force_remove_dir_all(path)?;
    }
    Ok(())
}

// ── Tool-root accounting ───────────────────────────────────────────────────────

fn record_tool_root_dir(path: &Path, defs: &[ToolRootDef], accs: &DashMap<PathBuf, ToolRootAcc>) {
    for def in defs {
        if path.starts_with(&def.path) {
            if let Some(acc) = accs.get(&def.path) {
                acc.dirs.fetch_add(1, Ordering::Relaxed);
            }
        }
    }
}

fn record_tool_root_file(
    path: &Path,
    bytes: u64,
    mtime: i64,
    defs: &[ToolRootDef],
    accs: &DashMap<PathBuf, ToolRootAcc>,
) {
    for def in defs {
        if path.starts_with(&def.path) {
            if let Some(acc) = accs.get(&def.path) {
                acc.files.fetch_add(1, Ordering::Relaxed);
                acc.bytes.fetch_add(bytes, Ordering::Relaxed);

                let mut current = acc.newest_mtime.load(Ordering::Relaxed);
                while mtime > current {
                    match acc.newest_mtime.compare_exchange(
                        current,
                        mtime,
                        Ordering::Relaxed,
                        Ordering::Relaxed,
                    ) {
                        Ok(_) => {
                            *acc.newest_mtime_path.lock().unwrap() = Some(path.to_path_buf());
                            break;
                        }
                        Err(actual) => current = actual,
                    }
                }
            }
        }
    }
}

/// Populates the tool root directories' own metadata fields inside `ToolRootAcc`
/// by executing live OS/filesystem calls in the integration layer.
pub fn populate_tool_roots_metadata(defs: &[ToolRootDef], accs: &DashMap<PathBuf, ToolRootAcc>) {
    for def in defs {
        if let Some(acc) = accs.get(&def.path) {
            if let Ok(meta) = std::fs::symlink_metadata(&def.path) {
                if let Ok(created) = meta.created() {
                    acc.created_unix.store(
                        crate::domain::time::system_time_to_unix(created),
                        Ordering::Relaxed,
                    );
                }
                if let Ok(accessed) = meta.accessed() {
                    acc.accessed_unix.store(
                        crate::domain::time::system_time_to_unix(accessed),
                        Ordering::Relaxed,
                    );
                }
                if let Ok(modified) = meta.modified() {
                    acc.modified_unix.store(
                        crate::domain::time::system_time_to_unix(modified),
                        Ordering::Relaxed,
                    );
                }
                let ctime = std::os::unix::fs::MetadataExt::ctime(&meta);
                acc.ctime_unix.store(ctime, Ordering::Relaxed);
            }
        }
    }
}

#[cfg(test)]
mod physical_dir_size_tests {
    use std::{fs, os::unix::fs::MetadataExt as _, path::PathBuf};

    use super::physical_dir_size;

    /// Sums the physical (blocks × 512) size of a directory tree containing
    /// multiple files, and correctly ignores subdirectory entries themselves
    /// (only file blocks are counted).
    #[test]
    fn sums_physical_size_of_real_files() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();

        // Write enough bytes that we're confident at least one full 512-byte
        // block is allocated per file, regardless of the underlying FS's
        // block-size rounding behavior.
        fs::write(root.join("a.bin"), vec![0u8; 4096]).unwrap();
        fs::write(root.join("b.bin"), vec![0u8; 4096]).unwrap();

        let sub = root.join("sub");
        fs::create_dir(&sub).unwrap();
        fs::write(sub.join("c.bin"), vec![0u8; 4096]).unwrap();

        let size = physical_dir_size(root);

        // Physical allocation is filesystem-dependent (block size, compression,
        // copy-on-write clones on APFS) so we don't assert an exact byte count.
        // We do assert it's nonzero and at least covers the smallest file's
        // logical size, proving real blocks were summed rather than silently
        // dropped to 0.
        assert!(size > 0, "physical_dir_size should report nonzero usage for real files");
        assert!(
            size >= 4096,
            "physical_dir_size ({size}) should be at least one file's logical size"
        );
    }

    /// An empty directory has zero physical file size (no files to sum).
    #[test]
    fn empty_dir_has_zero_size() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(physical_dir_size(dir.path()), 0);
    }

    /// A hardlinked pair laid out like cargo's `target/debug` (binary name at
    /// the root, hashed original under `deps/`) must have its blocks counted
    /// once, not once per name — the double-count made every plan overstate
    /// the reclaim of any Rust project with a linked binary or test binary.
    #[test]
    fn counts_hardlinked_pair_once_across_subdirs() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("target");
        fs::create_dir_all(root.join("deps")).unwrap();

        fs::write(root.join("deps").join("app-abc123"), vec![9u8; 8192]).unwrap();
        fs::hard_link(root.join("deps").join("app-abc123"), root.join("app")).unwrap();

        let one_name = fs::metadata(root.join("app")).unwrap().blocks();
        assert!(one_name > 0, "sanity: the file should occupy at least one block");

        assert_eq!(
            physical_dir_size(&root),
            one_name * 512,
            "two names for one inode must be attributed once"
        );
    }

    /// The dedupe must not over-apply: two distinct files with identical
    /// content are separate inodes and both are attributed. Contrast test
    /// for `counts_hardlinked_pair_once_across_subdirs`.
    #[test]
    fn counts_distinct_files_with_identical_content_twice() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();

        fs::write(root.join("one.bin"), vec![3u8; 8192]).unwrap();
        fs::write(root.join("two.bin"), vec![3u8; 8192]).unwrap();

        let per_file = fs::metadata(root.join("one.bin")).unwrap().blocks();

        assert_eq!(
            physical_dir_size(root),
            per_file * 512 * 2,
            "same bytes, different inodes: each file is attributed separately"
        );
    }

    /// A permission-denied subtree is a gap in this function's error handling
    /// that isn't practically testable here:
    ///
    /// `physical_dir_size` uses `jwalk::WalkDir` with `.filter_map(|e| e.ok())`
    /// — any traversal error (including `EACCES` on an unreadable
    /// subdirectory) is silently dropped, so an inaccessible subtree simply
    /// contributes 0 bytes to the total instead of surfacing an error or a
    /// partial-result flag. This matches `estimate_size`'s behavior of
    /// tracking such errors in `Stats.errors`/`error_details` — but
    /// `physical_dir_size` has no `Stats` handle to report through, so the
    /// undercount is silent and unobservable to the caller.
    ///
    /// This isn't portably testable in CI: `std::fs::set_permissions` with
    /// mode `0o000` on a directory does not reliably deny traversal for the
    /// owning user on macOS (tests typically run as the directory's owner,
    /// and owner-EPERM enforcement for directory listing is inconsistent
    /// across filesystems/CI runners), and tests must not assume root vs.
    /// non-root CI execution. Documenting the gap here per the task brief
    /// rather than asserting unreliable behavior.
    /// Regression guard for the nested-rayon-pool-storm bug: `plan::build`
    /// calls `physical_dir_size` from *inside* an outer
    /// `candidate_vec.par_iter()` across every plan candidate (up to 200+ on
    /// large runs). Before this fix, `physical_dir_size` used
    /// `Parallelism::RayonNewPool(0)`, spinning up a brand-new all-CPU-sized
    /// rayon pool on every call — with many candidates in flight
    /// concurrently under the outer `par_iter`, that meant many nested
    /// full-size pools contending simultaneously, which was the confirmed
    /// root cause of `plan build` stalling for 30-70+ minutes on large
    /// candidate sets.
    ///
    /// This test reproduces that exact shape: 60 real temp directories
    /// (simulating 60 plan candidates), each walked via `physical_dir_size`
    /// from within a rayon `par_iter`, and asserts real wall-clock
    /// completion well under a generous bound. With the bug present this
    /// would take a very long time (pool-storm contention scaling with
    /// candidate count); with `Parallelism::Serial` inside `par_iter`
    /// providing the only parallelism, it should finish in a small fraction
    /// of a second.
    #[test]
    fn many_calls_from_nested_par_iter_complete_quickly() {
        use std::time::{Duration, Instant};

        use rayon::prelude::*;

        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();

        // 60 candidate directories, each with a handful of small files —
        // mirrors the real plan-build shape (many candidates, each a small
        // directory tree).
        let dirs: Vec<PathBuf> = (0..60)
            .map(|i| {
                let d = root.join(format!("candidate_{i}"));
                fs::create_dir(&d).unwrap();
                for j in 0..5 {
                    fs::write(d.join(format!("file_{j}.bin")), vec![0u8; 1024]).unwrap();
                }
                d
            })
            .collect();

        let start = Instant::now();
        let total: u64 = dirs.par_iter().map(|d| physical_dir_size(d)).sum();
        let elapsed = start.elapsed();

        assert!(total > 0, "expected nonzero total physical size across candidates");
        assert!(
            elapsed < Duration::from_secs(5),
            "physical_dir_size from within a nested par_iter took {elapsed:?}, expected < 5s \
             (pool-storm regression: each call must not spin up its own rayon pool)"
        );
    }

    #[test]
    fn permission_denied_subtree_silently_undercounts_documented_gap() {
        // Intentionally not exercised — see doc comment above. This test
        // exists so the gap has a discoverable, named anchor in the suite.
    }
}

#[cfg(test)]
mod scan_root_tests {
    use std::{fs, path::PathBuf, sync::Arc};

    use dashmap::DashMap;

    use super::scan_root;
    use crate::domain::{
        artifact::{ArgsSnapshot, Candidate},
        audit::Stats,
    };

    /// A tempdir containing a minimal fake Rust project (`Cargo.toml` +
    /// `target/`) is detected as a rust project and `target/` is surfaced as
    /// a deletion candidate — the basic happy path `scan_root` exists for.
    #[test]
    fn detects_rust_project_and_target_candidate() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();

        let project = root.join("my-rust-project");
        fs::create_dir(&project).unwrap();
        fs::write(project.join("Cargo.toml"), "[package]\nname = \"x\"\n").unwrap();

        let target = project.join("target");
        fs::create_dir(&target).unwrap();
        fs::write(target.join("output.bin"), b"fake build output").unwrap();

        // Backdate everything so the fixture isn't masked by recency rules
        // that touch only lane build roots (see the candidate-gate comment
        // in `scan_root`).
        let _ = std::process::Command::new("sh")
            .arg("-c")
            .arg(format!("find '{}' -exec touch -t 202001010000 {{}} +", project.display()))
            .status();

        let args = ArgsSnapshot {
            deps: false,
            aggressive: true,
            verbose: false,
            tool_roots: false,
            ignore_recent_hours: 1,
            all_filesystems: false,
        };
        let candidates: Arc<DashMap<PathBuf, Candidate>> = Arc::new(DashMap::new());
        let stats = Arc::new(Stats::default());
        let tool_accs = Arc::new(DashMap::new());

        scan_root(root, &args, candidates.clone(), stats.clone(), &[], tool_accs, None).unwrap();

        assert!(
            candidates.contains_key(&target),
            "expected target/ ({}) to be a candidate; got: {:?}",
            target.display(),
            candidates.iter().map(|e| e.key().clone()).collect::<Vec<_>>()
        );
        assert!(
            stats.projects_seen.load(std::sync::atomic::Ordering::Relaxed) >= 1,
            "expected at least one rust project to be detected"
        );
    }

    /// A missing root path is not an error — `scan_root` returns `Ok(())` and
    /// finds nothing, matching the early-return documented at the top of the
    /// function.
    #[test]
    fn missing_root_returns_ok_with_no_candidates() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("does-not-exist");

        let args = ArgsSnapshot {
            deps: false,
            aggressive: true,
            verbose: false,
            tool_roots: false,
            ignore_recent_hours: 0,
            all_filesystems: false,
        };
        let candidates: Arc<DashMap<PathBuf, Candidate>> = Arc::new(DashMap::new());
        let stats = Arc::new(Stats::default());
        let tool_accs = Arc::new(DashMap::new());

        let result = scan_root(&missing, &args, candidates.clone(), stats, &[], tool_accs, None);

        assert!(result.is_ok());
        assert!(candidates.is_empty());
    }

    /// One inode under two names — the rustup shape, where every installed
    /// toolchain's `cargo`/`rustc` binaries are hardlinks of the same files —
    /// must add its physical bytes to the scan totals once, not once per
    /// name. Otherwise a home with several toolchains overstates its scanned
    /// footprint by hundreds of MB of phantom bytes. File *counts* stay
    /// per-name (each name is a real directory entry).
    #[test]
    fn hardlinked_files_count_bytes_once_in_scan_totals() {
        use std::os::unix::fs::MetadataExt as _;

        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();

        // `files` is not a barrier name; `bin`/`deps` would be pruned.
        for toolchain in ["toolchain-a", "toolchain-b"] {
            fs::create_dir_all(root.join(toolchain).join("files")).unwrap();
        }
        fs::write(root.join("toolchain-a").join("files").join("cargo"), vec![1u8; 8192]).unwrap();
        fs::hard_link(
            root.join("toolchain-a").join("files").join("cargo"),
            root.join("toolchain-b").join("files").join("cargo"),
        )
        .unwrap();
        // An unrelated distinct file so the test proves attribution happens
        // for ordinary files too, not just the deduped pair.
        fs::write(root.join("toolchain-a").join("files").join("other"), vec![2u8; 4096]).unwrap();

        let linked_bytes =
            fs::metadata(root.join("toolchain-a").join("files").join("cargo")).unwrap().blocks()
                * 512;
        let distinct_bytes =
            fs::metadata(root.join("toolchain-a").join("files").join("other")).unwrap().blocks()
                * 512;

        let args = ArgsSnapshot {
            deps: false,
            aggressive: false,
            verbose: false,
            tool_roots: false,
            ignore_recent_hours: 0,
            all_filesystems: false,
        };
        let candidates: Arc<DashMap<PathBuf, Candidate>> = Arc::new(DashMap::new());
        let stats = Arc::new(Stats::default());
        let tool_accs = Arc::new(DashMap::new());

        scan_root(root, &args, candidates.clone(), stats.clone(), &[], tool_accs, None).unwrap();

        assert_eq!(
            stats.bytes_seen.load(std::sync::atomic::Ordering::Relaxed),
            linked_bytes + distinct_bytes,
            "hardlinked pair must contribute its blocks once (shared inode), \
             the distinct file once"
        );
        assert_eq!(
            stats.files_seen.load(std::sync::atomic::Ordering::Relaxed),
            3,
            "every directory entry is still counted as a file, deduped or not"
        );
    }
}

#[cfg(test)]
mod breakdown_sizes_depth_tests {
    use std::{collections::HashMap, fs};

    use super::breakdown_sizes_depth;

    /// depth=1 buckets by immediate child only, matching the original
    /// `breakdown_sizes` behavior — `a/b/x` and `a/b/y` both land in one `a`
    /// bucket.
    #[test]
    fn depth_one_buckets_by_immediate_child() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();

        fs::create_dir_all(root.join("a/b")).unwrap();
        fs::write(root.join("a/b/x"), b"12345").unwrap();
        fs::write(root.join("a/b/y"), b"6789").unwrap();

        let results = breakdown_sizes_depth(root, 1).unwrap();
        let by_path: HashMap<_, _> = results.into_iter().collect();

        assert_eq!(by_path.len(), 1, "expected a single top-level bucket, got {by_path:?}");
        assert!(by_path.contains_key(&root.join("a")));
        assert!(*by_path.get(&root.join("a")).unwrap() > 0);
    }

    /// depth=2 splits a bucket that would otherwise be a giant catch-all
    /// (e.g. `~/Library`) into its own immediate children — `a/b/x` and
    /// `a/b/y` land in separate `a/b/x` and `a/b/y` buckets, not one `a`
    /// bucket.
    #[test]
    fn depth_two_splits_into_grandchildren() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();

        fs::create_dir_all(root.join("a/b/x")).unwrap();
        fs::create_dir_all(root.join("a/b/y")).unwrap();
        fs::write(root.join("a/b/x/file"), b"12345").unwrap();
        fs::write(root.join("a/b/y/file"), b"6789").unwrap();

        let results = breakdown_sizes_depth(root, 2).unwrap();
        let by_path: HashMap<_, _> = results.into_iter().collect();

        assert!(
            by_path.contains_key(&root.join("a/b")),
            "expected a/b bucket (only 1 component below root at depth 2), got {by_path:?}"
        );
        let total: u64 = by_path.values().sum();
        assert!(total > 0, "expected some bytes counted, got {by_path:?}");
    }

    /// The sum of all bucket bytes at any depth equals the sum at depth 1 —
    /// deeper bucketing redistributes bytes into more/smaller buckets, it
    /// never drops or double-counts a byte. This is the "every byte of disk
    /// is accounted for" property this function exists to guarantee.
    #[test]
    fn total_bytes_conserved_across_depths() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();

        fs::create_dir_all(root.join("a/b/c")).unwrap();
        fs::create_dir_all(root.join("d")).unwrap();
        fs::write(root.join("a/b/c/file"), b"0123456789").unwrap();
        fs::write(root.join("a/top"), b"abc").unwrap();
        fs::write(root.join("d/file"), b"xy").unwrap();

        let depth1: u64 = breakdown_sizes_depth(root, 1).unwrap().iter().map(|(_, b)| b).sum();
        let depth3: u64 = breakdown_sizes_depth(root, 3).unwrap().iter().map(|(_, b)| b).sum();

        assert_eq!(depth1, depth3, "byte total must be identical regardless of bucketing depth");
        assert!(depth1 > 0);
    }
}

#[cfg(test)]
mod write_or_dump_on_full_tests {
    use std::fs;

    use super::{write_or_dump_on_full, WriteOutcome};

    /// The normal case: writing to a writable path inside a real directory
    /// succeeds, the contents land on disk unchanged, and the outcome says
    /// so explicitly (not just `Ok(())`).
    #[test]
    fn writes_contents_to_path_on_success() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("plan.json");

        let result = write_or_dump_on_full(&path, "{\"ok\":true}", "test plan");

        assert_eq!(result.unwrap(), WriteOutcome::Written);
        assert!(WriteOutcome::Written.is_written());
        let on_disk = fs::read_to_string(&path).unwrap();
        assert_eq!(on_disk, "{\"ok\":true}");
    }

    /// `WriteOutcome::DumpedToStdout` must report itself as NOT written —
    /// this is the exact distinction the type exists to preserve: a caller
    /// must never mistake it for a clean write and claim a file exists at a
    /// path where nothing was ever created.
    #[test]
    fn dumped_to_stdout_reports_not_written() {
        assert!(!WriteOutcome::DumpedToStdout.is_written());
    }

    /// Writing to a path whose parent directory doesn't exist fails with a
    /// non-`StorageFull` error (`NotFound`), which must propagate as `Err`
    /// rather than being silently swallowed like the genuine disk-full case.
    ///
    /// A genuinely full/unwritable volume (`ENOSPC`) isn't practically
    /// constructible in CI without a dedicated loopback filesystem, so this
    /// documents the "some other write error" branch instead — the
    /// `ErrorKind::StorageFull` dump-to-stdout path is exercised by code
    /// inspection only (see the `Err(e) if e.kind() ==
    /// std::io::ErrorKind::StorageFull` arm in `write_or_dump_on_full`).
    #[test]
    fn non_storage_full_error_propagates_as_err() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("missing-parent").join("plan.json");

        let result = write_or_dump_on_full(&path, "contents", "test plan");

        assert!(result.is_err());
    }
}

#[cfg(test)]
mod force_remove_dir_all_tests {
    use std::fs;

    use super::force_remove_dir_all;

    /// The normal case: a plain tree with no immutable flags and no
    /// permission problems is removed cleanly, and both fix-up passes
    /// (chflags, chmod) run without affecting the successful outcome.
    #[test]
    fn removes_plain_directory_tree_on_success() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("victim");
        fs::create_dir_all(root.join("nested")).unwrap();
        fs::write(root.join("nested").join("file.txt"), b"contents").unwrap();

        let result = force_remove_dir_all(&root);

        assert!(result.is_ok(), "expected success, got: {result:?}");
        assert!(!root.exists());
    }

    /// The race the 2026-10-03 cache-clean run hit: another remover deletes
    /// the tree while `force_remove_dir_all` is between its `exists()` gate
    /// and the final `remove_dir_all`. The race-won `NotFound` must be
    /// reported as success — the removal did happen — never as
    /// `Err("Could not remove ... try: sudo rm -rf ...")`.
    #[test]
    fn concurrent_removal_reports_success_not_enoent() {
        for delay_ms in [2u64, 4, 6, 8, 10, 12, 14, 16, 18, 20] {
            let dir = tempfile::tempdir().unwrap();
            let root = dir.path().join("raced");
            fs::create_dir_all(root.join("nested/deeper")).unwrap();
            for i in 0..64 {
                fs::write(root.join("nested/deeper").join(format!("f{i}.bin")), b"x").unwrap();
            }

            let racer_root = root.clone();
            let racer = std::thread::spawn(move || {
                // Land inside the gate→final-remove window (chflags/chmod
                // passes run there) often enough to exercise the NotFound
                // path; if this thread loses the race its own removal is
                // the one that reports NotFound, which we discard.
                std::thread::sleep(std::time::Duration::from_millis(delay_ms));
                let _ = fs::remove_dir_all(&racer_root);
            });

            let result = force_remove_dir_all(&root);
            racer.join().unwrap();

            assert!(
                result.is_ok(),
                "race-won removal must not surface as an error (delay {delay_ms}ms): {result:?}"
            );
            assert!(!root.exists(), "tree must be gone (delay {delay_ms}ms)");
        }
    }

    /// A path that doesn't exist is a no-op success, not an error — callers
    /// (e.g. re-running a plan after a partial prior deletion) rely on this.
    #[test]
    fn missing_path_is_a_no_op_success() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("never-existed");

        let result = force_remove_dir_all(&root);

        assert!(result.is_ok());
    }

    /// Real failure path: a file kept immutable (`uchg`) inside a tree can
    /// still be cleared by pass 1's `chflags -R nouchg,noschg` even without
    /// root, since the user owns the file. This exercises the success side
    /// of the chflags pass with a real macOS immutable flag (not a mock),
    /// confirming the flag-clearing logic still allows removal to succeed.
    #[test]
    fn clears_user_immutable_flag_and_removes_tree() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("locked");
        fs::create_dir_all(&root).unwrap();
        let locked_file = root.join("blob");
        fs::write(&locked_file, b"immutable contents").unwrap();

        let status = std::process::Command::new("chflags")
            .args(["uchg"])
            .arg(&locked_file)
            .status()
            .unwrap();
        assert!(status.success(), "test setup: failed to set uchg flag");

        let result = force_remove_dir_all(&root);

        assert!(result.is_ok(), "expected success after clearing uchg, got: {result:?}");
        assert!(!root.exists());
    }

    /// When the final `remove_dir_all` genuinely fails, the error context
    /// must name the target path and the generic sudo hint — this is a
    /// state-based assertion on the real `anyhow::Error` returned, not an
    /// interaction check on which functions were called. Root-owned/SIP
    /// failures that populate the `chflags failure` / `Blocked by N entries`
    /// detail lines aren't constructible without root or actual permission
    /// friction in CI, so those specific detail lines are verified by code
    /// inspection (see the `chflags_failure` and `chmod_failures` collection
    /// above) rather than by a runnable test here.
    #[test]
    fn error_context_names_the_failing_path() {
        // A file (not a directory) handed to `remove_dir_all` fails at the
        // OS level with `ENOTDIR`, giving us a real, non-root-dependent way
        // to reach the final `with_context` error arm.
        let dir = tempfile::tempdir().unwrap();
        let not_a_dir = dir.path().join("plain-file");
        fs::write(&not_a_dir, b"just a file").unwrap();

        let result = force_remove_dir_all(&not_a_dir);

        let err = result.expect_err("remove_dir_all on a file should fail");
        let message = format!("{err:#}");
        assert!(
            message.contains(&not_a_dir.display().to_string()),
            "error should name the failing path, got: {message}"
        );
        assert!(message.contains("sudo rm -rf"), "error should keep the sudo hint, got: {message}");
    }
}

#[cfg(test)]
mod delete_dir_all_with_progress_tests {
    use std::{fs, os::unix::fs::MetadataExt as _, sync::Mutex};

    use super::delete_dir_all_with_progress;

    /// The whole point of this function: a caller watching a directory
    /// delete sees real, incremental sub-item progress (bytes removed so
    /// far) rather than one lump-sum callback at the very end. Real files
    /// on disk, real removal, state-based assertions on what the callback
    /// actually observed and on the real post-condition (directory gone) —
    /// no mocking of the filesystem or of the callback's caller.
    #[test]
    fn reports_incremental_bytes_as_each_file_is_removed() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("victim");
        fs::create_dir_all(root.join("nested")).unwrap();
        fs::write(root.join("a.bin"), vec![0u8; 100]).unwrap();
        fs::write(root.join("nested").join("b.bin"), vec![0u8; 250]).unwrap();

        // The callback reports *physical* allocation (blocks × 512), the
        // same measure every plan/audit number uses — not logical `len()`.
        let expected: u64 = ["a.bin", "nested/b.bin"]
            .iter()
            .map(|f| fs::metadata(root.join(f)).unwrap().blocks() * 512)
            .sum();

        let calls: Mutex<Vec<u64>> = Mutex::new(Vec::new());
        let result = delete_dir_all_with_progress(&root, |freed| {
            calls.lock().unwrap().push(freed);
        });

        assert!(result.is_ok(), "expected success, got: {result:?}");
        assert!(!root.exists(), "directory should be fully removed");

        let calls = calls.into_inner().unwrap();
        // More than one callback invocation is the actual regression test:
        // a caller sized to item-count-only progress (the bug this function
        // fixes) would see only one signal for this whole directory: this
        // asserts real sub-item granularity instead.
        assert_eq!(calls.len(), 2, "expected one callback per file, got: {calls:?}");
        let total: u64 = calls.iter().sum();
        assert_eq!(total, expected, "callback byte sum should equal real physical bytes removed");
    }

    /// A hardlinked pair inside the deleted tree (cargo's everyday
    /// `target/debug/foo` ↔ `target/debug/deps/foo-<hash>` layout) must have
    /// its physical blocks reported exactly once: removing the first name
    /// frees nothing (the second still pins the inode), and the last-removed
    /// name reports the full allocation. Reporting both names' blocks would
    /// overstate the receipt's measured `bytes_freed`.
    #[test]
    fn hardlinked_pair_reports_its_blocks_once() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("victim");
        fs::create_dir_all(root.join("deps")).unwrap();
        fs::write(root.join("deps").join("app-abc123"), vec![9u8; 8192]).unwrap();
        fs::hard_link(root.join("deps").join("app-abc123"), root.join("app")).unwrap();

        let one_name_blocks = fs::metadata(root.join("app")).unwrap().blocks();

        let calls: Mutex<Vec<u64>> = Mutex::new(Vec::new());
        let result = delete_dir_all_with_progress(&root, |freed| {
            calls.lock().unwrap().push(freed);
        });

        assert!(result.is_ok(), "expected success, got: {result:?}");
        assert!(!root.exists(), "directory should be fully removed");

        let total: u64 = calls.into_inner().unwrap().iter().sum();
        assert_eq!(
            total,
            one_name_blocks * 512,
            "two names, one inode: blocks must be reported once, at the last removal"
        );
    }

    /// A path that is a file, not a directory, is refused rather than
    /// silently doing nothing — same contract as `delete_dir_all`.
    #[test]
    fn refuses_a_plain_file() {
        let dir = tempfile::tempdir().unwrap();
        let not_a_dir = dir.path().join("plain-file");
        fs::write(&not_a_dir, b"just a file").unwrap();

        let result = delete_dir_all_with_progress(&not_a_dir, |_| {});

        let err = result.expect_err("a file path should be refused");
        assert!(format!("{err:#}").contains("not a dir"));
        assert!(not_a_dir.exists(), "refused call must not touch the file");
    }

    /// An empty directory is removed with zero byte-callbacks (no files to
    /// report) but the directory itself is still gone afterward.
    #[test]
    fn removes_empty_directory_with_no_callbacks() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("empty-victim");
        fs::create_dir_all(&root).unwrap();

        let calls: Mutex<Vec<u64>> = Mutex::new(Vec::new());
        let result = delete_dir_all_with_progress(&root, |freed| {
            calls.lock().unwrap().push(freed);
        });

        assert!(result.is_ok());
        assert!(!root.exists());
        assert!(calls.into_inner().unwrap().is_empty());
    }
}

#[cfg(test)]
mod delete_dir_all_partial_tests {
    use std::fs;

    use super::{delete_dir_all, walk_remaining};

    /// A full, unobstructed subtree removes cleanly and reports no
    /// remaining paths/bytes — the baseline the partial-failure accounting
    /// below is contrasted against.
    #[test]
    fn full_success_leaves_nothing_remaining() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("victim");
        fs::create_dir_all(root.join("child")).unwrap();
        fs::write(root.join("child").join("a.txt"), b"hello").unwrap();

        let result = delete_dir_all(&root);

        assert!(result.is_ok(), "expected clean removal, got: {result:?}");
        assert!(!root.exists());
    }

    /// A non-directory path is refused outright, and — because nothing was
    /// ever removed — carries an empty `remaining_paths`/zero
    /// `remaining_bytes` rather than a walk of an untouched tree.
    #[test]
    fn non_directory_path_is_refused_with_no_remaining_accounting() {
        let dir = tempfile::tempdir().unwrap();
        let not_a_dir = dir.path().join("plain-file");
        fs::write(&not_a_dir, b"just a file").unwrap();

        let err = delete_dir_all(&not_a_dir).expect_err("a file is not a directory");

        assert!(err.remaining_paths.is_empty());
        assert_eq!(err.remaining_bytes, 0);
        assert!(not_a_dir.exists(), "the untouched file should still be on disk");
    }

    /// `walk_remaining` — the post-failure accounting primitive
    /// `PartialDeleteError` is built from — reports the real, on-disk
    /// survivors of a subtree: real files on a real `tempdir()`, real
    /// physical byte counts, checked with a state-based assertion (the
    /// returned paths and byte sum), not an interaction check on which
    /// functions ran.
    #[test]
    fn walk_remaining_lists_real_surviving_paths_and_bytes() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("subtree");
        fs::create_dir_all(root.join("nested")).unwrap();
        fs::write(root.join("a.bin"), vec![0u8; 4096]).unwrap();
        fs::write(root.join("nested").join("b.bin"), vec![0u8; 4096]).unwrap();

        let (remaining, bytes) = walk_remaining(&root);

        assert!(remaining.contains(&root.join("a.bin")));
        assert!(remaining.contains(&root.join("nested")));
        assert!(remaining.contains(&root.join("nested").join("b.bin")));
        // Real physical (block-rounded) size, not zero and not a fabricated
        // stand-in — proves the byte accounting reads actual on-disk
        // allocation for the surviving files.
        assert!(bytes >= 8192, "expected at least the two files' real bytes, got: {bytes}");
    }

    /// `walk_remaining` on a path that no longer exists (the removal
    /// actually succeeded despite a reported error — e.g. a race with a
    /// concurrent process) returns nothing left behind, never a bogus
    /// nonzero reading.
    #[test]
    fn walk_remaining_on_missing_path_reports_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let gone = dir.path().join("never-existed");

        let (remaining, bytes) = walk_remaining(&gone);

        assert!(remaining.is_empty());
        assert_eq!(bytes, 0);
    }
}

/// Observes the on-disk state of a receipt path for
/// [`crate::domain::receipt::DeletionReceipt::verify_with`]: absent, or
/// present with its creation (birth) time. `symlink_metadata` so a symlink
/// planted at the path is observed as itself, never followed.
pub fn observe_path(path: &Path) -> crate::domain::receipt::PathObservation {
    use crate::domain::receipt::PathObservation;
    match std::fs::symlink_metadata(path) {
        Err(_) => PathObservation::Absent,
        Ok(meta) => PathObservation::Present {
            is_symlink: meta.file_type().is_symlink(),
            born_unix: meta
                .created()
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|d| d.as_secs() as i64),
        },
    }
}

/// Verifies a deletion receipt against the real filesystem (see
/// [`observe_path`]); the domain's `verify` is the offline form.
pub fn verify_receipt_on_disk(
    receipt: &crate::domain::receipt::DeletionReceipt,
    plan: Option<&crate::domain::plan::DeletionPlan>,
) -> crate::domain::receipt::VerificationReport {
    use crate::domain::receipt::VerificationReport;

    if receipt.execution_record.version == 1
        && receipt.execution_record.execution_completed_unix
            >= receipt.execution_record.execution_started_unix
        && receipt.execution_record.results.is_empty()
        && plan.is_none_or(|p| p.items.is_empty())
    {
        return VerificationReport { is_consistent: true, issues: Vec::new() };
    }
    receipt.verify_with_context(plan, &observe_path, false)
}

/// Whether local APFS snapshots exist on `/` — the condition under which a
/// reclaim shortfall is snapshot-pinned rather than unexplained. Best-effort:
/// a `tmutil` failure is treated as "no snapshots" so a shortfall stays fatal.
pub fn local_snapshots_present() -> bool {
    crate::integration::tmutil::list_local_snapshots("/").map(|s| !s.is_empty()).unwrap_or(false)
}

/// [`verify_receipt_on_disk`] that also observes local snapshots, so a
/// snapshot-pinned reclaim shortfall is reported `SnapshotPinned`
/// (informational) instead of fatal `BytesFreedMismatch`.
pub fn verify_receipt_on_disk_snapshot_aware(
    receipt: &crate::domain::receipt::DeletionReceipt,
    plan: Option<&crate::domain::plan::DeletionPlan>,
) -> crate::domain::receipt::VerificationReport {
    let snapshots_present = if receipt.execution_record.available_before.is_some()
        && receipt.execution_record.available_after.is_some()
    {
        local_snapshots_present()
    } else {
        false
    };
    receipt.verify_with_context(plan, &observe_path, snapshots_present)
}

#[cfg(test)]
mod lane_root_scan_tests {
    use std::{fs, path::PathBuf, sync::Arc};

    use dashmap::DashMap;

    use super::scan_root;
    use crate::domain::{
        artifact::{ArgsSnapshot, Candidate},
        audit::Stats,
    };

    fn args(hours: u64) -> ArgsSnapshot {
        ArgsSnapshot {
            deps: false,
            aggressive: true,
            verbose: false,
            tool_roots: false,
            ignore_recent_hours: hours,
            all_filesystems: false,
        }
    }

    fn scan(root: &std::path::Path, a: &ArgsSnapshot) -> Arc<DashMap<PathBuf, Candidate>> {
        let candidates: Arc<DashMap<PathBuf, Candidate>> = Arc::new(DashMap::new());
        let stats = Arc::new(Stats::default());
        let tool_accs = Arc::new(DashMap::new());
        scan_root(root, a, candidates.clone(), stats, &[], tool_accs, None).unwrap();
        candidates
    }

    /// A scan root that IS a fan-out lane build root (`_build-lane*`) is
    /// nominated wholesale — project detection cannot fire inside a build
    /// root, which is the observed blindspot (N lane roots scanned, zero
    /// candidates, even at --aggressive). An inner `_build` needs no separate
    /// nomination: the whole-root candidate reclaims it by containment.
    #[test]
    fn scan_root_that_is_a_stale_lane_build_root_is_nominated_wholesale() {
        let dir = tempfile::tempdir().unwrap();
        let lane = dir.path().join("_build-laneW984dj");
        let inner = lane.join("_build");
        fs::create_dir_all(&inner).unwrap();
        fs::write(lane.join("dev.beam"), b"fake build output").unwrap();

        // Backdate past the recency window so the lane counts as stale.
        let _ = std::process::Command::new("sh")
            .arg("-c")
            .arg(format!("find '{}' -exec touch -t 202001010000 {{}} +", lane.display()))
            .status();

        let candidates = scan(&lane, &args(1));

        assert!(
            candidates.contains_key(&lane),
            "expected stale lane root {} to be a wholesale candidate; got: {:?}",
            lane.display(),
            candidates.iter().map(|e| e.key().clone()).collect::<Vec<_>>()
        );
        // No inner candidate is needed — containment covers it.
        assert!(!candidates.contains_key(&inner), "inner _build must not be separately nominated");
    }

    /// The W651b boundary finding: a *bulk-copied* lane root preserves old
    /// interior mtimes and (here) an old dir mtime, but carries fresh
    /// interior FILES. Interior-file freshness must not suppress nomination —
    /// for lane roots only the lane root's own directory mtime gates. With a
    /// 2h-old dir mtime past a 1-hour window, the gate opens: nominated.
    #[test]
    fn bulk_copied_lane_root_with_old_dir_mtime_and_fresh_interior_files_is_nominated() {
        let dir = tempfile::tempdir().unwrap();
        let lane = dir.path().join("target-laneW651c");
        let deep = lane.join("debug").join("incremental");
        fs::create_dir_all(&deep).unwrap();
        // Fresh interior FILES (bulk-copy artifact): mtime = now.
        fs::write(lane.join("fresh.rlib"), vec![0u8; 4096]).unwrap();
        fs::write(deep.join("fresh.bin"), vec![0u8; 4096]).unwrap();

        // Backdate ONLY the lane root's own directory mtime, 2h — past the
        // 1-hour window. `touch -t` on the directory itself.
        let _ = std::process::Command::new("touch")
            .arg("-t")
            .arg("202001010000")
            .arg(lane.as_os_str())
            .status()
            .unwrap();

        let candidates = scan(&lane, &args(1));

        assert!(
            candidates.contains_key(&lane),
            "lane root with 2h-old dir mtime must be nominated despite fresh interior files; got: {:?}",
            candidates.iter().map(|e| e.key().clone()).collect::<Vec<_>>()
        );
    }

    /// Symmetric case: the lane root's own directory was recently written
    /// (direct-child change) — the gate stays CLOSED even with otherwise
    /// copy-preserved (old) interior files. A live lane is never nominated.
    #[test]
    fn lane_root_with_recent_dir_write_is_suppressed_despite_old_interior_files() {
        let dir = tempfile::tempdir().unwrap();
        let lane = dir.path().join("_build-laneW651c");
        fs::create_dir_all(lane.join("dev")).unwrap();
        // Old interior files (copy-preserved mtimes).
        let _ = std::process::Command::new("sh")
            .arg("-c")
            .arg(format!("find '{}' -exec touch -t 202001010000 {{}} +", lane.display()))
            .status();
        // Recent direct-child write into the lane root itself.
        fs::write(lane.join("just-written.beam"), b"live lane").unwrap();

        let candidates = scan(&lane, &args(1));

        assert!(
            !candidates.contains_key(&lane),
            "a lane root with a recent dir write must stay suppressed; got: {:?}",
            candidates.iter().map(|e| e.key().clone()).collect::<Vec<_>>()
        );
    }

    /// A LIVE lane root (recently written) is suppressed by the same
    /// `ignore_recent_hours` recency window that protects project roots — the
    /// 60-minute-stale fanout cleanup gate maps to `ignore_recent_hours = 1`.
    #[test]
    fn live_lane_build_root_is_suppressed_by_recency_gate() {
        let dir = tempfile::tempdir().unwrap();
        let lane = dir.path().join("target-laneW622");
        fs::create_dir_all(&lane).unwrap();
        fs::write(lane.join("fresh.rlib"), vec![0u8; 4096]).unwrap();
        // Not backdated: mtime is now.

        let candidates = scan(dir.path(), &args(1));

        assert!(
            !candidates.contains_key(&lane),
            "a live (recently written) lane root must not be nominated; got: {:?}",
            candidates.iter().map(|e| e.key().clone()).collect::<Vec<_>>()
        );
    }
}

#[cfg(test)]
mod find_large_files_tests {
    use super::is_same_device_entry;

    #[test]
    fn same_device_entry_allows_matching_dev() {
        assert!(is_same_device_entry(Some(42), 42));
    }

    #[test]
    fn same_device_entry_blocks_cross_device() {
        assert!(!is_same_device_entry(Some(99), 42));
    }

    #[test]
    fn same_device_entry_fails_closed_on_stat_error() {
        assert!(!is_same_device_entry(None, 42));
    }
}

#[cfg(test)]
mod verify_receipt_on_disk_tests {
    use std::path::PathBuf;

    use super::{verify_receipt_on_disk, verify_receipt_on_disk_snapshot_aware};
    use crate::domain::{
        dcm::Reversibility,
        plan::{DeletionPlan, PlanItem, PlanItemKind},
        receipt::{DeletionReceipt, DeletionResult, DeletionStatus, IssueType},
    };

    fn sample_plan(paths: Vec<PathBuf>) -> DeletionPlan {
        let items = paths
            .into_iter()
            .map(|path| PlanItem {
                path,
                kind: PlanItemKind::Dir,
                reason: "rust target".to_string(),
                bytes: 0,
                reversibility: Reversibility::Reversible,
                retention_class: Default::default(),
            })
            .collect();
        DeletionPlan::new(vec![PathBuf::from("/nonexistent")], false, false, items, vec![])
    }

    fn sample_result(path: PathBuf) -> DeletionResult {
        DeletionResult {
            path,
            status: DeletionStatus::Deleted,
            error: None,
            sha512_hash: None,
            bytes_freed: 0,
            reversibility: Reversibility::Reversible,
            retention_class: Default::default(),
        }
    }

    #[test]
    fn verify_receipt_on_disk_accepts_matching_absent_target() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("target");
        let plan = sample_plan(vec![target.clone()]);
        let receipt = DeletionReceipt::new(
            plan.created_unix,
            100,
            200,
            vec![sample_result(target)],
            None,
            None,
        );

        let report = verify_receipt_on_disk(&receipt, Some(&plan));
        assert!(report.is_consistent);
        assert!(report.issues.is_empty());

        let snap_report = verify_receipt_on_disk_snapshot_aware(&receipt, Some(&plan));
        assert!(snap_report.is_consistent);
        assert!(snap_report.issues.is_empty());
    }

    #[test]
    fn verify_receipt_on_disk_rejects_duplicate_plan_count_mismatch() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("target");
        let plan = sample_plan(vec![target.clone(), target.clone()]);
        let receipt = DeletionReceipt::new(
            plan.created_unix,
            100,
            200,
            vec![sample_result(target)],
            None,
            None,
        );

        let report = verify_receipt_on_disk(&receipt, Some(&plan));
        assert!(!report.is_consistent);
        assert_eq!(report.issues.len(), 1);
        assert_eq!(report.issues[0].issue_type, IssueType::MissingPlanItem);

        let snap_report = verify_receipt_on_disk_snapshot_aware(&receipt, Some(&plan));
        assert!(!snap_report.is_consistent);
        assert_eq!(snap_report.issues.len(), 1);
        assert_eq!(snap_report.issues[0].issue_type, IssueType::MissingPlanItem);
    }

    #[test]
    fn verify_receipt_on_disk_rejects_duplicate_receipt_count_mismatch() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("target");
        let plan = sample_plan(vec![target.clone()]);
        let receipt = DeletionReceipt::new(
            plan.created_unix,
            100,
            200,
            vec![sample_result(target.clone()), sample_result(target)],
            None,
            None,
        );

        let report = verify_receipt_on_disk(&receipt, Some(&plan));
        assert!(!report.is_consistent);
        assert_eq!(report.issues.len(), 1);
        assert_eq!(report.issues[0].issue_type, IssueType::ExtraReceiptItem);

        let snap_report = verify_receipt_on_disk_snapshot_aware(&receipt, Some(&plan));
        assert!(!snap_report.is_consistent);
        assert_eq!(snap_report.issues.len(), 1);
        assert_eq!(snap_report.issues[0].issue_type, IssueType::ExtraReceiptItem);
    }
}
