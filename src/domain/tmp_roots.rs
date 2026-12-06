//! Pure classification for recognised temp directories.
//!
//! `plan build` — and therefore autoclean, which runs `plan build` unscoped —
//! scans recognised temp roots (`/private/tmp`, `/private/var/tmp`,
//! `$TMPDIR`, `~/tmp`, `~/.tmp`) and nominates cargo target directories it
//! recognises by CONTENT, not by name, when they are idle and not in use.
//! Everything here is a pure predicate or constructor over paths, strings,
//! and integers: no `std::fs`, no `std::process`, no environment access
//! (domain purity). The integration layer resolves the real root list and
//! gathers liveness/mtime evidence; the delete path re-checks through
//! [`is_tmp_build_item`] / [`has_safe_plan_path`] so a plan can never widen
//! its own authority past what was recorded at build time.

use std::path::{Component, Path, PathBuf};

/// Reason string carried by every temp-root cargo target candidate. One
/// constant so `delete execute`, `extract_exclusion_candidates`, and the
/// adjudicator all match on exactly what the scanner wrote.
pub const TMP_BUILD_REASON: &str = "tmp build dir (cargo target, content-verified)";

/// Default minimum idle age, in hours, for a temp-root build dir (`--tmp-min-idle-hours`).
pub const DEFAULT_TMP_MIN_IDLE_HOURS: u64 = 4;

/// Returns the recognised temp roots in canonical order: `/private/tmp`,
/// `/private/var/tmp`, `<tmpdir>`, `<home>/tmp`, `<home>/.tmp`. The two
/// `/private` roots are always present; the others only when their input is
/// `Some`. Later duplicates of an earlier entry are dropped (first
/// occurrence wins). No filesystem access: the integration layer keeps only
/// roots that exist and canonicalises them (`/tmp` → `/private/tmp`).
///
/// # Examples
///
/// ```
/// use std::path::{Path, PathBuf};
/// use osx_clnr::domain::tmp_roots::recognized_temp_roots;
///
/// // Positive: fixed macOS roots lead, then $TMPDIR, ~/tmp, ~/.tmp.
/// assert_eq!(
///     recognized_temp_roots(Some(Path::new("/Users/user")), Some(Path::new("/Users/user/.cache/T"))),
///     vec![
///         PathBuf::from("/private/tmp"),
///         PathBuf::from("/private/var/tmp"),
///         PathBuf::from("/Users/user/.cache/T"),
///         PathBuf::from("/Users/user/tmp"),
///         PathBuf::from("/Users/user/.tmp"),
///     ]
/// );
///
/// // Negative: `None` inputs simply drop their entries.
/// assert_eq!(
///     recognized_temp_roots(None, None),
///     vec![PathBuf::from("/private/tmp"), PathBuf::from("/private/var/tmp")]
/// );
///
/// // Refusal (dedup): a $TMPDIR that IS /private/tmp is not scanned twice.
/// assert_eq!(
///     recognized_temp_roots(None, Some(Path::new("/private/tmp"))),
///     vec![PathBuf::from("/private/tmp"), PathBuf::from("/private/var/tmp")]
/// );
/// ```
pub fn recognized_temp_roots(home: Option<&Path>, tmpdir: Option<&Path>) -> Vec<PathBuf> {
    let mut roots: Vec<PathBuf> =
        vec![PathBuf::from("/private/tmp"), PathBuf::from("/private/var/tmp")];
    if let Some(t) = tmpdir {
        roots.push(t.to_path_buf());
    }
    if let Some(h) = home {
        roots.push(h.join("tmp"));
        roots.push(h.join(".tmp"));
    }
    // Drop later duplicates; first occurrence wins (component-wise compare).
    let mut seen: Vec<PathBuf> = Vec::with_capacity(roots.len());
    roots.retain(|r| match seen.iter().any(|s| s == r) {
        true => false,
        false => {
            seen.push(r.clone());
            true
        }
    });
    roots
}

/// Returns the first recognised temp root that strictly contains `path`:
/// `path != root && path.starts_with(root)`. `Path::starts_with` is
/// component-wise, so `/private/tmp/pl-b12` is inside `/private/tmp` while
/// `/private/tmp/pl-b12x` is not inside `/private/tmp/pl-b12`, and the
/// root itself is never inside anything.
///
/// # Examples
///
/// ```
/// use std::path::{Path, PathBuf};
/// use osx_clnr::domain::tmp_roots::tmp_root_of;
///
/// let roots = [PathBuf::from("/private/tmp"), PathBuf::from("/Users/user/tmp")];
///
/// // Positive: a dir under a recognised root maps to that root.
/// assert_eq!(
///     tmp_root_of(Path::new("/private/tmp/pl-b12"), &roots),
///     Some(Path::new("/private/tmp"))
/// );
///
/// // Negative: the root itself is not an item inside it.
/// assert_eq!(tmp_root_of(Path::new("/private/tmp"), &roots), None);
///
/// // Refusal: outside every recognised root.
/// assert_eq!(tmp_root_of(Path::new("/Users/user/dev/target"), &roots), None);
/// ```
pub fn tmp_root_of<'a>(path: &Path, temp_roots: &'a [PathBuf]) -> Option<&'a Path> {
    for root in temp_roots {
        let root = root.as_path();
        if path != root && path.starts_with(root) {
            return Some(root);
        }
    }
    None
}

/// True when a plan item carries the temp-build reason AND lives strictly
/// under one of `temp_roots`. Both signals must agree: the reason alone
/// never admits an arbitrary path, and a path under a temp root with an
/// ordinary reason stays an ordinary item.
///
/// # Examples
///
/// ```
/// use std::path::{Path, PathBuf};
/// use osx_clnr::domain::tmp_roots::{is_tmp_build_item, TMP_BUILD_REASON};
///
/// let roots = [PathBuf::from("/private/tmp")];
///
/// // Positive: reason + recognised root.
/// assert!(is_tmp_build_item(Path::new("/private/tmp/pl-b12"), TMP_BUILD_REASON, &roots));
///
/// // Refusal: the reason alone is not enough — outside every root.
/// assert!(!is_tmp_build_item(Path::new("/Users/user/dev/target"), TMP_BUILD_REASON, &roots));
///
/// // Refusal: under a root but a different reason is an ordinary item.
/// assert!(!is_tmp_build_item(Path::new("/private/tmp/pl-b12"), "rust target", &roots));
/// ```
pub fn is_tmp_build_item(path: &Path, reason: &str, temp_roots: &[PathBuf]) -> bool {
    reason == TMP_BUILD_REASON && tmp_root_of(path, temp_roots).is_some()
}

/// True when `CACHEDIR.TAG` contents identify a cargo-created cache
/// directory: the canonical `Signature:` line first AND `created by cargo`
/// in the body. Bazel/uv/sccache emit the same standard signature with a
/// different creator line, so the signature alone would admit every tool's
/// tag — the creator text is what scopes this to cargo.
///
/// # Examples
///
/// ```
/// use osx_clnr::domain::tmp_roots::is_cargo_cachedir_tag;
///
/// const CARGO_TAG: &str = "Signature: 8a477f597d28d172789f06886806bc55\n\
/// # This file is a cache directory tag created by cargo.\n\
/// # For information about cache directory tags, see:\n\
/// #       http://www.brynosaurus.com/cachedir/\n";
///
/// // Positive: the real cargo text.
/// assert!(is_cargo_cachedir_tag(CARGO_TAG));
///
/// // Refusal: same signature, different creator (bazel).
/// assert!(!is_cargo_cachedir_tag(
///     "Signature: 8a477f597d28d172789f06886806bc55\n# created by bazel\n"
/// ));
///
/// // Refusal: creator text but the signature is not the first line.
/// assert!(!is_cargo_cachedir_tag("# created by cargo\nno signature here\n"));
/// ```
pub fn is_cargo_cachedir_tag(contents: &str) -> bool {
    contents.lines().next() == Some("Signature: 8a477f597d28d172789f06886806bc55")
        && contents.contains("created by cargo")
}

/// Content vote for "this directory is a cargo target dir". Signals:
/// (a) a cargo `CACHEDIR.TAG`, (b) `.rustc_info.json`, (c) a
/// `debug`/`release` profile dir. Two independent signals must agree — a
/// lone `CACHEDIR.TAG` is not enough (any tool can emit one), and a
/// `debug`/`release` pair is not enough (non-cargo build trees have them).
///
/// # Examples
///
/// ```
/// use osx_clnr::domain::tmp_roots::is_cargo_target_dir;
///
/// // All 8 truth-table rows (cargo tag, rustc info, profile dir) -> verdict.
/// // Refusals: fewer than two independent signals.
/// assert!(!is_cargo_target_dir(false, false, false)); // no evidence at all
/// assert!(!is_cargo_target_dir(true, false, false)); // lone tag
/// assert!(!is_cargo_target_dir(false, true, false)); // lone rustc info
/// assert!(!is_cargo_target_dir(false, false, true)); // lone profile dir
/// // Positives: any two signals agree.
/// assert!(is_cargo_target_dir(true, true, false)); // tag + rustc info
/// assert!(is_cargo_target_dir(true, false, true)); // tag + profile dir
/// assert!(is_cargo_target_dir(false, true, true)); // rustc info + profile dir
/// assert!(is_cargo_target_dir(true, true, true)); // full cargo tree
/// ```
pub fn is_cargo_target_dir(
    has_cargo_tag: bool,
    has_rustc_info: bool,
    has_debug_or_release: bool,
) -> bool {
    (has_cargo_tag && (has_rustc_info || has_debug_or_release))
        || (has_rustc_info && has_debug_or_release)
}

/// True when `path` is safe to carry in a deletion plan: absolute, every
/// component a plain `Normal` component (no `.`/`..`/prefix tricks), and at
/// least one component. Refuses relative paths and any `..` traversal, so
/// the delete executor can never widen beyond the recorded roots through a
/// malformed path.
///
/// # Examples
///
/// ```
/// use std::path::Path;
/// use osx_clnr::domain::tmp_roots::has_safe_plan_path;
///
/// // Positive: absolute, plain components.
/// assert!(has_safe_plan_path(Path::new("/private/tmp/pl-b12")));
///
/// // Refusal: relative path.
/// assert!(!has_safe_plan_path(Path::new("relative/x")));
///
/// // Refusal: `..` traversal, even inside an absolute path.
/// assert!(!has_safe_plan_path(Path::new("/private/tmp/../Users/user/x")));
/// ```
pub fn has_safe_plan_path(path: &Path) -> bool {
    if !path.is_absolute() {
        return false;
    }
    let mut normals = 0usize;
    for component in path.components() {
        match component {
            Component::Normal(_) => normals += 1,
            Component::RootDir => {}
            _ => return false,
        }
    }
    normals > 0
}

/// Why a temp-root build dir was skipped. Carried by
/// [`evaluate_tmp_build`]'s `Err` so callers record the exact gate that
/// refused the item, never a generic "skipped".
///
/// # Examples
///
/// ```
/// use osx_clnr::domain::tmp_roots::{evaluate_tmp_build, TmpBuildSkip};
///
/// // Positive dispatch: each refusal names its own gate.
/// let skip = evaluate_tmp_build(Some(0), 10, 5, None).unwrap_err();
/// assert!(matches!(skip, TmpBuildSkip::LivenessUnknown));
///
/// // Refusal detail: `TooRecent` carries the saturating age so the caller
/// // can log it; no other variant ever carries data.
/// let skip = evaluate_tmp_build(Some(9), 10, 5, Some(false)).unwrap_err();
/// assert_eq!(skip, TmpBuildSkip::TooRecent { age_secs: 1 });
/// assert_ne!(skip, TmpBuildSkip::Busy);
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TmpBuildSkip {
    /// A live process is using the directory (cwd at/inside it, a command
    /// line naming it, or cargo holding its `.cargo-lock`).
    Busy,
    /// Liveness could not be established — fail closed, never delete.
    LivenessUnknown,
    /// The newest mtime inside the directory could not be established.
    MtimeUnknown,
    /// The newest file is younger than the idle window, or has a future
    /// mtime (clock skew). `age_secs` is the saturating `now - mtime`
    /// (0 on skew).
    TooRecent {
        /// Saturating age of the newest file, in seconds.
        age_secs: u64,
    },
}

/// Decides whether an idle, unused temp-root build dir may be nominated.
/// Gate order is fixed: liveness first (unknown liveness fails closed),
/// then busy, then mtime evidence, then the idle window. `Ok(())` means
/// every gate passed and the caller may nominate the directory.
///
/// * `busy` `None` — liveness could not be established → refuse.
/// * `Some(true)` — a live process is using the directory → refuse.
/// * `newest_mtime_unix` `None` — recency unknown → refuse.
/// * mtime in the future (clock skew) or `now - mtime < min_idle_secs` →
///   refuse with the saturating age.
///
/// # Examples
///
/// ```
/// use osx_clnr::domain::tmp_roots::{evaluate_tmp_build, TmpBuildSkip};
///
/// let now = 1_000_000;
///
/// // Positive: idle for 5 h, provably not busy.
/// assert_eq!(
///     evaluate_tmp_build(Some(now - 5 * 3600), now, 4 * 3600, Some(false)),
///     Ok(())
/// );
///
/// // LivenessUnknown: the probe failed — fail closed.
/// assert_eq!(
///     evaluate_tmp_build(Some(now - 5 * 3600), now, 4 * 3600, None),
///     Err(TmpBuildSkip::LivenessUnknown)
/// );
///
/// // Busy: a process holds the dir even though it is old.
/// assert_eq!(
///     evaluate_tmp_build(Some(now - 5 * 3600), now, 4 * 3600, Some(true)),
///     Err(TmpBuildSkip::Busy)
/// );
///
/// // MtimeUnknown: the walk failed — recency cannot be established.
/// assert_eq!(
///     evaluate_tmp_build(None, now, 4 * 3600, Some(false)),
///     Err(TmpBuildSkip::MtimeUnknown)
/// );
///
/// // TooRecent: written 10 minutes ago, window is 4 h; age is reported.
/// assert_eq!(
///     evaluate_tmp_build(Some(now - 600), now, 4 * 3600, Some(false)),
///     Err(TmpBuildSkip::TooRecent { age_secs: 600 })
/// );
///
/// // TooRecent via clock skew: a future mtime reports age 0 (saturating).
/// assert_eq!(
///     evaluate_tmp_build(Some(now + 50), now, 4 * 3600, Some(false)),
///     Err(TmpBuildSkip::TooRecent { age_secs: 0 })
/// );
/// ```
pub fn evaluate_tmp_build(
    newest_mtime_unix: Option<i64>,
    now_unix: i64,
    min_idle_secs: u64,
    busy: Option<bool>,
) -> Result<(), TmpBuildSkip> {
    let busy = busy.ok_or(TmpBuildSkip::LivenessUnknown)?;
    if busy {
        return Err(TmpBuildSkip::Busy);
    }
    let mtime = newest_mtime_unix.ok_or(TmpBuildSkip::MtimeUnknown)?;
    let age_secs = now_unix.saturating_sub(mtime).max(0) as u64;
    if mtime > now_unix || age_secs < min_idle_secs {
        return Err(TmpBuildSkip::TooRecent { age_secs });
    }
    Ok(())
}
