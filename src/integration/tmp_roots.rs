//! Integration layer for recognised temp directories: root resolution,
//! process-liveness probing, `.cargo-lock` detection, recursive mtime walks,
//! and depth-1/2 content-verified cargo target scanning.
//!
//! Pure classification and admission gates live in [`crate::domain::tmp_roots`].
//! Everything here gathers live OS evidence and fails closed when liveness or
//! recency cannot be established.

use std::{
    io::Read,
    os::unix::{fs::MetadataExt, io::AsRawFd},
    path::{Path, PathBuf},
    process::Command,
    time::UNIX_EPOCH,
};

use ignore::WalkBuilder;

use crate::{
    domain::{
        artifact::Candidate,
        tmp_roots::{
            evaluate_tmp_build, is_cargo_cachedir_tag, is_cargo_target_dir, recognized_temp_roots,
            TMP_BUILD_REASON,
        },
    },
    integration::pressure::live_process_cwds,
};

/// When set (non-empty), REPLACES the recognised temp-root list. `:`-separated path-list.
pub const TMP_ROOTS_ENV: &str = "OCLNR_TMP_ROOTS";

/// Maximum bytes read from `CACHEDIR.TAG` during content verification.
const CACHEDIR_TAG_MAX_BYTES: u64 = 4096;

/// Resolves the list of existing, canonicalised, deduplicated temp roots.
///
/// When `OCLNR_TMP_ROOTS` is set and non-empty, its `:`-separated paths replace
/// the default recognised roots (allowing tests and scoped callers to isolate
/// temp scanning completely). Otherwise delegates root enumeration to
/// [`recognized_temp_roots`] with the current `$HOME` and `$TMPDIR`.
/// Non-existent paths and non-directories are dropped; an empty result is
/// `Ok(vec![])`, never an error.
pub fn resolve_temp_roots() -> anyhow::Result<Vec<PathBuf>> {
    let raw: Vec<PathBuf> = match std::env::var_os(TMP_ROOTS_ENV) {
        Some(val) if !val.is_empty() => {
            std::env::split_paths(&val).filter(|p| !p.as_os_str().is_empty()).collect()
        }
        _ => {
            let home = dirs::home_dir();
            let tmpdir = std::env::var_os("TMPDIR").filter(|v| !v.is_empty()).map(PathBuf::from);
            recognized_temp_roots(home.as_deref(), tmpdir.as_deref())
        }
    };
    Ok(canonicalize_existing_dirs(raw))
}

fn canonicalize_existing_dirs(raw: Vec<PathBuf>) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = Vec::with_capacity(raw.len());
    for path in raw {
        let Ok(canon) = std::fs::canonicalize(&path) else {
            continue;
        };
        if !canon.is_dir() {
            continue;
        }
        if !out.contains(&canon) {
            out.push(canon);
        }
    }
    out
}

/// Snapshot of live process activity used to determine whether a temp-root
/// build directory is currently in use.
#[derive(Debug, Clone)]
pub struct LiveFootprint {
    /// Current working directories of visible processes (`lsof -a -d cwd -Fn`).
    pub cwds: Vec<PathBuf>,
    /// Command lines of running processes (`ps -axo command=`).
    pub command_lines: Vec<String>,
}

/// Captures a single live-process snapshot (cwds via `lsof -a -d cwd -Fn` and
/// command lines via `ps -axo command=`).
///
/// Fails closed on any spawn failure, an empty cwd probe with a non-zero exit,
/// or a non-zero `ps` exit so callers nominate nothing when liveness cannot be
/// established.
pub fn probe_live_footprint() -> anyhow::Result<LiveFootprint> {
    let cwds = live_process_cwds()?;
    let ps_out = Command::new("ps").args(["-axo", "command="]).output()?;
    if !ps_out.status.success() {
        anyhow::bail!(
            "ps -axo command= failed (exit {:?}): {}",
            ps_out.status.code(),
            String::from_utf8_lossy(&ps_out.stderr).trim()
        );
    }
    let command_lines: Vec<String> = String::from_utf8_lossy(&ps_out.stdout)
        .lines()
        .map(|l| l.trim().to_string())
        .filter(|l| !l.is_empty())
        .collect();
    Ok(LiveFootprint { cwds, command_lines })
}

/// On macOS, `/tmp` and `/var` are symlinks to `/private/tmp` and `/private/var`.
/// Maps between the canonical and non-canonical spellings so a process citing
/// `CARGO_TARGET_DIR=/tmp/pl-b1` still marks `/private/tmp/pl-b1` busy.
fn macos_private_alias(path: &Path) -> Option<PathBuf> {
    if let Ok(rest) = path.strip_prefix("/private/tmp") {
        Some(Path::new("/tmp").join(rest))
    } else if let Ok(rest) = path.strip_prefix("/private/var") {
        Some(Path::new("/var").join(rest))
    } else if let Ok(rest) = path.strip_prefix("/tmp") {
        Some(Path::new("/private/tmp").join(rest))
    } else if let Ok(rest) = path.strip_prefix("/var") {
        Some(Path::new("/private/var").join(rest))
    } else {
        None
    }
}

fn command_line_mentions_dir(line: &str, needle: &str, require_leading_boundary: bool) -> bool {
    if needle.is_empty() {
        return false;
    }
    for (idx, _) in line.match_indices(needle) {
        if require_leading_boundary && idx > 0 {
            let prev = line[..idx].chars().next_back();
            let boundary_before = match prev {
                None => true,
                Some('=' | ':' | '"' | '\'') => true,
                Some(c) => c.is_whitespace(),
            };
            if !boundary_before {
                continue;
            }
        }
        let rest = &line[idx + needle.len()..];
        let boundary_after = match rest.chars().next() {
            None => true,
            Some('/' | '"' | '\'') => true,
            Some(c) => c.is_whitespace(),
        };
        if boundary_after {
            return true;
        }
    }
    false
}

/// Returns `true` when any live process has its cwd at/inside `dir` or
/// mentions `dir` on its command line (with a path/token boundary so
/// `/private/tmp/pl-b1` does not match `/private/tmp/pl-b12`).
pub fn dir_is_busy(dir: &Path, live: &LiveFootprint) -> bool {
    let alias = macos_private_alias(dir);
    let cwd_hit = live.cwds.iter().any(|c| {
        c == dir
            || c.starts_with(dir)
            || alias.as_deref().is_some_and(|a| c == a || c.starts_with(a))
    });
    if cwd_hit {
        return true;
    }

    let primary = dir.to_string_lossy();
    let primary = primary.trim_end_matches('/');
    let alias_str = alias.as_ref().map(|a| {
        let s = a.to_string_lossy();
        s.trim_end_matches('/').to_string()
    });

    live.command_lines.iter().any(|line| {
        command_line_mentions_dir(line, primary, false)
            || alias_str.as_deref().is_some_and(|a| command_line_mentions_dir(line, a, true))
    })
}

/// Probes `<dir>/.cargo-lock` with a non-blocking exclusive `flock(2)`.
///
/// Returns `true` only when `flock` fails with `EWOULDBLOCK` (meaning another
/// open file description — such as a running `cargo` — currently holds the
/// lock). Any lock acquired during probing is immediately released on drop; a
/// missing lock file or any other outcome returns `false`.
#[allow(unsafe_code)] // audited: libc::flock FFI on an open File's RawFd for non-blocking lock probe
pub fn cargo_lock_held(dir: &Path) -> bool {
    let lock_path = dir.join(".cargo-lock");
    let Ok(file) = std::fs::File::open(&lock_path) else {
        return false;
    };
    let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
    if rc == -1 {
        let err = std::io::Error::last_os_error();
        return matches!(
            err.raw_os_error(),
            Some(code) if code == libc::EWOULDBLOCK || code == libc::EAGAIN
        );
    }
    drop(file);
    false
}

fn mtime_unix(meta: &std::fs::Metadata) -> Option<i64> {
    let t = meta.modified().ok()?;
    match t.duration_since(UNIX_EPOCH) {
        Ok(d) => i64::try_from(d.as_secs()).ok(),
        Err(e) => {
            let secs = i64::try_from(e.duration().as_secs()).ok()?;
            Some(-secs)
        }
    }
}

/// Recursively walks `dir` (no symlink following, same filesystem, hidden
/// entries included, ignore rules disabled) and returns the maximum `modified()`
/// timestamp in Unix seconds across every entry including `dir` itself.
///
/// When `newer_than` is `Some(t)`, short-circuits and returns `Some(m)` on the
/// first entry whose mtime is strictly greater than `t`. Any walk or metadata
/// error returns `None` (fail closed).
pub fn newest_mtime_recursive(dir: &Path, newer_than: Option<i64>) -> Option<i64> {
    let mut builder = WalkBuilder::new(dir);
    builder
        .hidden(false)
        .ignore(false)
        .git_ignore(false)
        .git_global(false)
        .git_exclude(false)
        .parents(false)
        .follow_links(false)
        .same_file_system(true);

    let mut newest: Option<i64> = None;
    for result in builder.build() {
        let Ok(entry) = result else {
            return None;
        };
        let Ok(meta) = entry.metadata() else {
            return None;
        };
        let m = mtime_unix(&meta)?;
        if let Some(threshold) = newer_than {
            if m > threshold {
                return Some(m);
            }
        }
        newest = Some(match newest {
            Some(prev) => prev.max(m),
            None => m,
        });
    }
    newest
}

fn read_cachedir_tag_capped(dir: &Path) -> Option<String> {
    let tag_path = dir.join("CACHEDIR.TAG");
    let meta = std::fs::symlink_metadata(&tag_path).ok()?;
    if meta.file_type().is_symlink() || !meta.is_file() {
        return None;
    }
    let file = std::fs::File::open(&tag_path).ok()?;
    let mut buf = Vec::new();
    file.take(CACHEDIR_TAG_MAX_BYTES).read_to_end(&mut buf).ok()?;
    Some(String::from_utf8_lossy(&buf).into_owned())
}

fn is_real_dir(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|m| !m.file_type().is_symlink() && m.is_dir())
}

fn is_regular_file(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|m| !m.file_type().is_symlink() && m.is_file())
}

fn inspect_cargo_content(dir: &Path) -> bool {
    let has_cargo_tag = read_cachedir_tag_capped(dir).is_some_and(|s| is_cargo_cachedir_tag(&s));
    let has_rustc_info = is_regular_file(&dir.join(".rustc_info.json"));
    let has_debug_or_release = is_real_dir(&dir.join("debug")) || is_real_dir(&dir.join("release"));
    is_cargo_target_dir(has_cargo_tag, has_rustc_info, has_debug_or_release)
}

fn should_skip_leaf_name(name: &std::ffi::OsStr) -> bool {
    let s = name.to_string_lossy();
    s.starts_with("com.apple.") || s.starts_with('.')
}

#[allow(unsafe_code)] // audited: libc::getuid is a pure read of the current process real UID
fn current_uid() -> u32 {
    unsafe { libc::getuid() }
}

/// Scans depth-1 and depth-2 directories under `temp_roots` and nominates
/// content-verified cargo target directories that belong to the current user,
/// are idle for at least `min_idle_secs`, and are not in use by any live
/// process or cargo lock.
///
/// Probes liveness once per call; if liveness cannot be established, prints a
/// warning and returns `Ok(vec![])` (fail closed). A recognised cargo target
/// directory is never descended into depth 2.
pub fn scan_tmp_build_roots(
    temp_roots: &[PathBuf],
    min_idle_secs: u64,
    now_unix: i64,
) -> anyhow::Result<Vec<Candidate>> {
    if temp_roots.is_empty() {
        return Ok(vec![]);
    }

    let live = match probe_live_footprint() {
        Ok(live) => live,
        Err(e) => {
            eprintln!(
                "warning: could not establish process liveness ({e}); skipping temp-root scan"
            );
            return Ok(vec![]);
        }
    };

    let uid = current_uid();
    let cutoff =
        now_unix.saturating_sub(i64::try_from(min_idle_secs).unwrap_or(i64::MAX)).saturating_add(1);
    let mut candidates = Vec::new();

    for root in temp_roots {
        let Ok(depth1_entries) = std::fs::read_dir(root) else {
            continue;
        };
        for entry in depth1_entries.flatten() {
            if should_skip_leaf_name(&entry.file_name()) {
                continue;
            }
            let d1_path = entry.path();
            let Ok(d1_meta) = std::fs::symlink_metadata(&d1_path) else {
                continue;
            };
            if d1_meta.file_type().is_symlink() || !d1_meta.is_dir() || d1_meta.uid() != uid {
                continue;
            }

            if inspect_cargo_content(&d1_path) {
                // Recognised dir is never descended, even when skipped as busy/recent.
                if let Some(cand) =
                    admit_tmp_candidate(&d1_path, &live, cutoff, now_unix, min_idle_secs)
                {
                    candidates.push(cand);
                }
                continue;
            }

            // Depth 1 was not a cargo target dir: check its immediate subdirectories (depth 2).
            let Ok(depth2_entries) = std::fs::read_dir(&d1_path) else {
                continue;
            };
            for sub in depth2_entries.flatten() {
                if should_skip_leaf_name(&sub.file_name()) {
                    continue;
                }
                let d2_path = sub.path();
                let Ok(d2_meta) = std::fs::symlink_metadata(&d2_path) else {
                    continue;
                };
                if d2_meta.file_type().is_symlink() || !d2_meta.is_dir() || d2_meta.uid() != uid {
                    continue;
                }
                if inspect_cargo_content(&d2_path) {
                    if let Some(cand) =
                        admit_tmp_candidate(&d2_path, &live, cutoff, now_unix, min_idle_secs)
                    {
                        candidates.push(cand);
                    }
                }
            }
        }
    }

    Ok(candidates)
}

fn admit_tmp_candidate(
    dir: &Path,
    live: &LiveFootprint,
    cutoff: i64,
    now_unix: i64,
    min_idle_secs: u64,
) -> Option<Candidate> {
    let is_busy = dir_is_busy(dir, live) || cargo_lock_held(dir);
    let newest = if is_busy { None } else { newest_mtime_recursive(dir, Some(cutoff)) };
    if evaluate_tmp_build(newest, now_unix, min_idle_secs, Some(is_busy)).is_ok() {
        Some(Candidate { path: dir.to_path_buf(), reason: TMP_BUILD_REASON.to_string() })
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CARGO_TAG: &str = "Signature: 8a477f597d28d172789f06886806bc55\n\
# This file is a cache directory tag created by cargo.\n\
# For information about cache directory tags, see:\n\
#       http://www.brynosaurus.com/cachedir/\n";

    fn create_cargo_target_dir(dir: &Path) {
        let deps = dir.join("debug").join("deps");
        std::fs::create_dir_all(&deps).unwrap();
        std::fs::write(dir.join("CACHEDIR.TAG"), CARGO_TAG).unwrap();
        std::fs::write(dir.join(".rustc_info.json"), "{}").unwrap();
        std::fs::write(deps.join("libfoo.rlib"), b"rlib").unwrap();
    }

    fn backdate_tree(root: &Path) {
        let paths: Vec<PathBuf> = WalkBuilder::new(root)
            .hidden(false)
            .ignore(false)
            .git_ignore(false)
            .git_global(false)
            .git_exclude(false)
            .parents(false)
            .follow_links(false)
            .build()
            .filter_map(|e| e.ok().map(|entry| entry.into_path()))
            .collect();
        let status = Command::new("/usr/bin/touch")
            .args(["-t", "202001010000"])
            .args(&paths)
            .status()
            .unwrap();
        assert!(status.success(), "touch -t failed");
    }

    fn now_unix() -> i64 {
        std::time::SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs() as i64
    }

    #[test]
    fn idle_cargo_dir_is_nominated() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let cargo_dir = root.join("pl-b12");
        create_cargo_target_dir(&cargo_dir);
        backdate_tree(&cargo_dir);

        let found = scan_tmp_build_roots(&[root], 4 * 3600, now_unix()).unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].path, cargo_dir);
        assert_eq!(found[0].reason, TMP_BUILD_REASON);
    }

    #[test]
    fn fresh_cargo_dir_is_skipped() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let cargo_dir = root.join("pl-fresh");
        create_cargo_target_dir(&cargo_dir);

        let found = scan_tmp_build_roots(&[root], 4 * 3600, now_unix()).unwrap();
        assert!(found.is_empty(), "expected fresh dir to be skipped, got {found:?}");
    }

    #[test]
    fn non_cargo_cachedir_tag_is_refused() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let bazel_dir = root.join("bazel-out");
        std::fs::create_dir_all(bazel_dir.join("debug")).unwrap();
        std::fs::write(
            bazel_dir.join("CACHEDIR.TAG"),
            "Signature: 8a477f597d28d172789f06886806bc55\n# created by bazel\n",
        )
        .unwrap();
        backdate_tree(&bazel_dir);

        let found = scan_tmp_build_roots(&[root], 4 * 3600, now_unix()).unwrap();
        assert!(found.is_empty(), "expected bazel dir to be refused, got {found:?}");
    }

    #[test]
    fn symlinked_dir_is_refused() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let real_cargo = outside.path().canonicalize().unwrap().join("real-target");
        create_cargo_target_dir(&real_cargo);
        backdate_tree(&real_cargo);

        let link = root.join("sym-target");
        std::os::unix::fs::symlink(&real_cargo, &link).unwrap();

        let found = scan_tmp_build_roots(&[root], 4 * 3600, now_unix()).unwrap();
        assert!(found.is_empty(), "expected symlinked dir to be refused, got {found:?}");
    }

    #[test]
    fn depth_2_cargo_dir_is_found() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let nested = root.join("workspace").join("custom-target");
        create_cargo_target_dir(&nested);
        backdate_tree(&nested);

        let found = scan_tmp_build_roots(&[root], 4 * 3600, now_unix()).unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].path, nested);
        assert_eq!(found[0].reason, TMP_BUILD_REASON);
    }

    #[test]
    #[allow(unsafe_code)] // audited: test holds libc::flock to verify cargo_lock_held
    fn cargo_lock_held_detects_active_flock() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().canonicalize().unwrap();
        assert!(!cargo_lock_held(&dir), "missing .cargo-lock must return false");

        let lock_path = dir.join(".cargo-lock");
        let holder = std::fs::File::create(&lock_path).unwrap();
        assert!(!cargo_lock_held(&dir), "unlocked .cargo-lock must return false");

        let rc = unsafe { libc::flock(holder.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
        assert_eq!(rc, 0, "test failed to acquire flock (errno {})", unsafe { *libc::__error() });
        assert!(cargo_lock_held(&dir), "held flock must be detected");

        let urc = unsafe { libc::flock(holder.as_raw_fd(), libc::LOCK_UN) };
        assert_eq!(urc, 0, "test failed to release flock (errno {})", unsafe { *libc::__error() });
        drop(holder);
        assert!(!cargo_lock_held(&dir), "released flock must return false");
    }

    #[test]
    fn dir_is_busy_detects_live_child_cwd() {
        if Command::new("lsof").arg("-v").output().is_err() {
            eprintln!("SKIP: lsof not available");
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().canonicalize().unwrap();
        let sub = dir.join("debug");
        std::fs::create_dir_all(&sub).unwrap();

        let mut child = Command::new("sleep").arg("30").current_dir(&sub).spawn().unwrap();
        let live = probe_live_footprint();
        let _ = child.kill();
        let _ = child.wait();

        let live = live.unwrap();
        assert!(
            dir_is_busy(&dir, &live),
            "expected {} to be busy while child cwd is {}",
            dir.display(),
            sub.display()
        );
    }

    #[test]
    fn dir_is_busy_respects_command_line_token_boundaries() {
        let live = LiveFootprint {
            cwds: vec![],
            command_lines: vec![
                "cargo build --target-dir /private/tmp/pl-b12".to_string(),
                "rustc --out-dir /private/tmp/pl-exact/debug".to_string(),
                "CARGO_TARGET_DIR=/private/tmp/pl-end".to_string(),
            ],
        };
        assert!(!dir_is_busy(Path::new("/private/tmp/pl-b1"), &live));
        assert!(dir_is_busy(Path::new("/private/tmp/pl-b12"), &live));
        assert!(dir_is_busy(Path::new("/private/tmp/pl-exact"), &live));
        assert!(dir_is_busy(Path::new("/private/tmp/pl-end"), &live));
    }

    #[test]
    fn newest_mtime_recursive_tracks_max_and_short_circuits() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().canonicalize().unwrap();
        create_cargo_target_dir(&dir);
        backdate_tree(&dir);

        let old_max = newest_mtime_recursive(&dir, None).unwrap();
        assert!(old_max < 1_600_000_000, "backdated tree should be in 2020, got {old_max}");
        assert_eq!(newest_mtime_recursive(&dir, Some(old_max)), Some(old_max));

        // Write a fresh file nested inside and confirm short-circuit returns it.
        let fresh = dir.join("debug").join("fresh.o");
        std::fs::write(&fresh, b"obj").unwrap();
        let hit = newest_mtime_recursive(&dir, Some(old_max)).unwrap();
        assert!(hit > old_max);

        // Missing directory fails closed with None.
        assert_eq!(newest_mtime_recursive(&dir.join("missing"), None), None);
    }
}
