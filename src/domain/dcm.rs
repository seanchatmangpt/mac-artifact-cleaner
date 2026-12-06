//! Design for Combinatorial Maximum (DCM) — reversibility classification.
//!
//! This module adopts one bounded, testable slice of the DCM architectural
//! doctrine (`~/gymact/docs/combinatorial-maximum.md`, written for a
//! different project) into osx-clnr's existing plan/delete/receipt
//! pipeline, rather than a literal transplant of DCM's full machinery
//! (public RDF/SHACL ontology, a BRCE broker, compiled cognition routes —
//! none of which have an osx-clnr analog and are explicitly out of scope
//! here).
//!
//! The correspondence adopted:
//!
//! - **SELECT / CONSTRUCT are powerless; DO is consequential** (DCM §8) —
//!   already osx-clnr's core invariant ("the scanner cannot delete; the
//!   deleter cannot scan"). `plan(build)`/`plan(inspect)`/`plan(validate)`
//!   are SELECT/CONSTRUCT; `delete(execute)` is the sole DO edge.
//! - **Reversibility is admission, not optimism** (DCM §3) — every
//!   [`PlanItem`](crate::domain::plan::PlanItem) now carries an explicit
//!   [`Reversibility`] classification. `UNKNOWN != REVERSIBLE`: an
//!   unclassifiable item is a fence, never silently treated as safe.
//! - **Irreversible frontier / explicit cut** (DCM §9) — the plan-approval
//!   HMAC (`DeletionPlan::sign_approval`) already binds an exact content
//!   hash of the plan; because `reversibility` is a field on `PlanItem`,
//!   it is now part of that bound content, so an approval cannot be
//!   silently re-used against a plan whose reversibility classification
//!   changed underneath it.
//! - **Silent pruning is forbidden** (DCM §5) — [`classify_reversibility`]
//!   never drops an item from consideration; callers are expected to
//!   surface `Irreversible`/`Unknown` items as visible plan entries (see
//!   `nouns::plan`), not exclude them without evidence.
//! - **Failed edge is topology** (DCM §4) — a `Reversibility::Irreversible`
//!   or `Unknown` item does not falsify the plan; it is retained with its
//!   typed disposition for the operator to review at `plan(inspect)`.
//!
//! What is deliberately *not* adopted: the public RDF/PROV-O/SHACL
//! ontology layer, the `CombinatorialBrokerRequest`/BRCE execution broker,
//! and "compiled cognition routes" — osx-clnr has no possibility-graph
//! runtime, no RDF admission layer, and no cached-route replay system, and
//! grafting those in would not be a real correspondence, just vocabulary.

use serde::{Deserialize, Serialize};

use crate::domain::plan::PlanItemKind;

/// A plan item's classified reversibility, per DCM §3 ("Reversibility is
/// admission, not optimism").
///
/// `COMPENSATABLE != REVERSIBLE`, `UNKNOWN != REVERSIBLE`,
/// `IRREVERSIBLE != REVERSIBLE` — each variant is distinct and the default
/// (`Unknown`) is a fence, never treated as safe-to-delete.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum Reversibility {
    /// Deleting this item is mechanically recoverable at negligible cost:
    /// the artifact is regenerable in place (a build/cache directory that
    /// the owning tool will recreate on next invocation).
    Reversible,
    /// Deleting this item is recoverable but not free: the data can be
    /// restored from an external, durable source (e.g. re-cloning a GitHub
    /// repository, re-fetching a release asset) at the cost of a network
    /// round trip and possibly losing local-only state (uncommitted work,
    /// draft comments).
    Compensatable,
    /// Not mechanically classifiable from the evidence available at
    /// plan-build time (kind + artifact-detection reason string alone).
    /// This is the fence: an unclassifiable item must never be treated as
    /// equivalent to `Reversible`.
    #[default]
    Unknown,
    /// Known to be non-recoverable by any means encoded in this
    /// classifier (no regeneration path, no external durable copy).
    Irreversible,
}

impl Reversibility {
    /// Human-readable label, used in `plan(inspect)` output and the
    /// deletion receipt so operators see the classification, not just the
    /// serialized enum tag.
    ///
    /// # Examples
    ///
    /// ```
    /// use osx_clnr::domain::dcm::Reversibility;
    ///
    /// // Positive: a regenerable artifact is labelled reversible.
    /// assert_eq!(Reversibility::Reversible.label(), "reversible");
    /// // Negative: the label is the classification, never a different tier's.
    /// assert_ne!(Reversibility::Reversible.label(), Reversibility::Irreversible.label());
    /// // Refusal tier: unknown reversibility keeps its own distinct label.
    /// assert_eq!(Reversibility::Unknown.label(), "unknown");
    /// ```
    pub fn label(self) -> &'static str {
        match self {
            Reversibility::Reversible => "reversible",
            Reversibility::Compensatable => "compensatable",
            Reversibility::Unknown => "unknown",
            Reversibility::Irreversible => "irreversible",
        }
    }
}

/// Classifies a plan item's reversibility from its kind and the
/// artifact-detection reason string already computed at plan-build time.
///
/// This is a coarse, evidence-labeled heuristic over data already present
/// on the candidate — not a formal proof of recoverability, and it does
/// not perform any filesystem or process I/O (domain purity: zero
/// `std::fs`/`std::process`). It is deliberately conservative: any
/// `reason` string it doesn't recognize as a known-regenerable pattern
/// classifies as `Unknown`, never `Reversible` — per DCM §3 the fence
/// direction is mandatory ("unknown reversibility is a fence").
///
/// # Examples
///
/// ```
/// use osx_clnr::domain::dcm::{classify_reversibility, Reversibility};
/// use osx_clnr::domain::plan::PlanItemKind;
///
/// // Positive: recognized regenerable-cache reasons classify Reversible.
/// assert_eq!(
///     classify_reversibility(PlanItemKind::Dir, "rust target"),
///     Reversibility::Reversible
/// );
/// assert_eq!(
///     classify_reversibility(PlanItemKind::Dir, "node_modules"),
///     Reversibility::Reversible
/// );
///
/// // Positive: the artifact detector's dependency reasons ("node
/// // dependencies", "elixir dependencies", …) are emitted only for
/// // tool-regenerable dependency trees — they must classify Reversible, or
/// // `autoclean` (which defers Unknown items and continues with the rest) can
/// // never clean a real machine: on the machine this was diagnosed on,
/// // 266 of 330 plan items were Unknown purely from this vocabulary gap.
/// assert_eq!(
///     classify_reversibility(PlanItemKind::Dir, "node dependencies"),
///     Reversibility::Reversible
/// );
/// assert_eq!(
///     classify_reversibility(PlanItemKind::Dir, "elixir dependencies"),
///     Reversibility::Reversible
/// );
/// assert_eq!(
///     classify_reversibility(PlanItemKind::Dir, "pnpm content-addressable store"),
///     Reversibility::Reversible
/// );
/// assert_eq!(
///     classify_reversibility(PlanItemKind::Dir, "cargo registry unpacked sources"),
///     Reversibility::Reversible
/// );
/// assert_eq!(
///     classify_reversibility(PlanItemKind::Dir, "Xcode derived data"),
///     Reversibility::Reversible
/// );
/// assert_eq!(
///     classify_reversibility(PlanItemKind::Dir, "Playwright downloaded browsers"),
///     Reversibility::Reversible
/// );
///
/// // Positive: GitHub-kind items (recoverable via network re-fetch, but
/// // not free/instant) classify Compensatable, not Reversible.
/// assert_eq!(
///     classify_reversibility(PlanItemKind::GithubRepo, "stale fork"),
///     Reversibility::Compensatable
/// );
///
/// // Negative (the fence): an unrecognized reason must NOT default to
/// // Reversible just because it's a Dir — that would falsify DCM §3.
/// assert_eq!(
///     classify_reversibility(PlanItemKind::Dir, "unrecognized artifact type"),
///     Reversibility::Unknown
/// );
///
/// // Negative (the fence, deliberately kept): AI session logs and agent
/// // scratch hold local-only history — regenerability is NOT established by
/// // the detector's evidence, so they stay Unknown and autoclean keeps
/// // skipping them unattended.
/// assert_eq!(
///     classify_reversibility(PlanItemKind::File, "massive ai session logs"),
///     Reversibility::Unknown
/// );
/// assert_eq!(
///     classify_reversibility(PlanItemKind::Dir, "ai agents dir"),
///     Reversibility::Unknown
/// );
///
/// // Negative: a bare file with no regenerable-cache signal in its reason
/// // is Unknown, not Reversible — deleting a file is not obviously
/// // cost-free just because the plan builder proposed it.
/// assert_eq!(
///     classify_reversibility(PlanItemKind::File, "large file"),
///     Reversibility::Unknown
/// );
/// ```
pub fn classify_reversibility(kind: PlanItemKind, reason: &str) -> Reversibility {
    match kind {
        PlanItemKind::GithubRepo
        | PlanItemKind::GithubBranch
        | PlanItemKind::GithubRun
        | PlanItemKind::GithubRelease
        | PlanItemKind::GithubCache
        | PlanItemKind::GithubIssue
        | PlanItemKind::GithubPr
        | PlanItemKind::GithubReleaseAsset => Reversibility::Compensatable,
        PlanItemKind::File | PlanItemKind::Dir => {
            let r = reason.to_ascii_lowercase();
            // Signals are matched as substrings against the CONTROLLED
            // reason vocabulary emitted by `artifact_candidates_from_snapshot`
            // and `global_cache_candidates` — every reason naming a
            // tool-regenerable dependency tree, build output, or download
            // cache belongs here. When a new detector reason is added, its
            // signal must be added in the same change or `autoclean`
            // (which defers Unknown items instead of deleting them) silently
            // loses the ability to clean it.
            const REGENERABLE_SIGNALS: &[&str] = &[
                "target",
                "node_modules",
                "cache",
                "build",
                "venv",
                "__pycache__",
                "dist",
                ".gradle",
                "pod",
                "vendor/bundle",
                "site-packages",
                // dependency trees (npm/elixir/erlang/composer/ruby):
                // re-created by the package manager on next install
                "dependencies",
                "vendor",
                "bundled gems",
                // virtualenvs ("virtualenv" does not contain "venv" as a
                // substring — it had to be listed separately)
                "virtualenv",
                // build outputs ("nuxt output", "… dist output", …)
                "output",
                // content-addressed package stores & registries
                "store",
                "registry",
                // Xcode build outputs
                "derived data",
                // tool-managed downloads
                "downloaded browsers",
                // test/coverage outputs
                "coverage",
                "egg-info",
                // cmake / dotnet / erlang build outputs
                "cmake",
                "dotnet",
                "beam",
                // go aggressive-scope local bin
                "go local bin",
                // unreal aggressive-scope compiled binaries
                "compiled binaries",
            ];
            if REGENERABLE_SIGNALS.iter().any(|sig| r.contains(sig)) {
                Reversibility::Reversible
            } else {
                Reversibility::Unknown
            }
        }
    }
}

/// Path segments that mark credential/key material. A path containing any
/// of these never receives a path-conditional `Reversible` upgrade.
const PROTECTED_PATH_SEGMENTS: &[&str] =
    &["rotated-signing-keys", "keys", ".ssh", ".gnupg", ".config", ".aws", "secrets"];

/// Whether `path` lies inside a known scratch root: a segment named
/// `scratch`/`scratch-*`/`scratch_*` below `.zcode/workspace`.
///
/// Evidence (2026-09-28): the scan-nominated `.agents` dirs under
/// `~/.zcode/workspace/default/<milestone>/<wave>/scratch*/…` sit inside
/// `git archive` extractions (no `.git`), i.e. disposable copies of a
/// committed SHA. Pure string/path-component logic; no filesystem access.
fn is_under_workspace_scratch(path: &std::path::Path) -> bool {
    let comps: Vec<String> =
        path.components().map(|c| c.as_os_str().to_string_lossy().into_owned()).collect();
    let Some(ws) = comps.windows(2).position(|w| w[0] == ".zcode" && w[1] == "workspace") else {
        return false;
    };
    // Segments strictly between `workspace` and the final component.
    let tail_end = comps.len().saturating_sub(1);
    comps
        .get(ws + 2..tail_end)
        .map(|mid| {
            mid.iter()
                .any(|s| s == "scratch" || s.starts_with("scratch-") || s.starts_with("scratch_"))
        })
        .unwrap_or(false)
}

/// Path-aware reversibility classification.
///
/// Starts from [`classify_reversibility`] and applies one path-conditional
/// upgrade: an `"ai agents dir"` (`.agents`) candidate is `Reversible` only
/// when its final component is exactly `.agents`, it sits inside a
/// workspace scratch root (see `is_under_workspace_scratch`), and no path
/// segment marks key/credential material. Everywhere else `.agents` stays
/// `Unknown`: real repos commit hand-authored skills/rules/agents there
/// (`xaas/.agents/skills`, `ggen-marketplace/.agents/rules`), so the reason
/// string alone proves nothing.
///
/// # Examples
///
/// ```
/// use std::path::Path;
/// use osx_clnr::domain::dcm::{classify_reversibility_at, Reversibility};
/// use osx_clnr::domain::plan::PlanItemKind;
///
/// // Positive: `.agents` inside a workspace scratch extraction.
/// assert_eq!(
///     classify_reversibility_at(
///         PlanItemKind::Dir,
///         "ai agents dir",
///         Path::new("/h/.zcode/workspace/default/v1/wave5/scratch/L4/base/.agents"),
///     ),
///     Reversibility::Reversible
/// );
/// assert_eq!(
///     classify_reversibility_at(
///         PlanItemKind::Dir,
///         "ai agents dir",
///         Path::new("/h/.zcode/workspace/default/v1/wave6/scratch-L9/head/.agents"),
///     ),
///     Reversibility::Reversible
/// );
///
/// // Negative: a repo's own `.agents` (may hold committed skills) stays Unknown.
/// assert_eq!(
///     classify_reversibility_at(
///         PlanItemKind::Dir,
///         "ai agents dir",
///         Path::new("/h/xaas/.agents"),
///     ),
///     Reversibility::Unknown
/// );
/// // Negative: under the workspace but outside any scratch segment.
/// assert_eq!(
///     classify_reversibility_at(
///         PlanItemKind::Dir,
///         "ai agents dir",
///         Path::new("/h/.zcode/workspace/default/v1/wave5/keep/.agents"),
///     ),
///     Reversibility::Unknown
/// );
/// // Negative: the scratch segment must be strictly above the `.agents` leaf.
/// assert_eq!(
///     classify_reversibility_at(
///         PlanItemKind::Dir,
///         "ai agents dir",
///         Path::new("/h/.zcode/workspace/default/scratch"),
///     ),
///     Reversibility::Unknown
/// );
///
/// // Refusal: rotated signing keys must NEVER become Reversible.
/// assert_eq!(
///     classify_reversibility_at(
///         PlanItemKind::Dir,
///         "ai agents dir",
///         Path::new("/h/.config/rotated-signing-keys/v26.9.24/rocket-craft/.agents"),
///     ),
///     Reversibility::Unknown
/// );
/// // Refusal: even inside a scratch root, a key-bearing path stays Unknown.
/// assert_eq!(
///     classify_reversibility_at(
///         PlanItemKind::Dir,
///         "ai agents dir",
///         Path::new("/h/.zcode/workspace/default/v1/scratch/x/.ggen/keys/.agents"),
///     ),
///     Reversibility::Unknown
/// );
/// assert_eq!(
///     classify_reversibility_at(
///         PlanItemKind::Dir,
///         "ai agents dir",
///         Path::new("/h/.zcode/workspace/default/v1/scratch/rotated-signing-keys/.agents"),
///     ),
///     Reversibility::Unknown
/// );
///
/// // The upgrade is specific to the `.agents` reason and to Dir items.
/// assert_eq!(
///     classify_reversibility_at(
///         PlanItemKind::File,
///         "massive ai session logs",
///         Path::new("/h/.zcode/workspace/default/v1/scratch/s.jsonl"),
///     ),
///     Reversibility::Unknown
/// );
/// assert_eq!(
///     classify_reversibility_at(
///         PlanItemKind::File,
///         "ai agents dir",
///         Path::new("/h/.zcode/workspace/default/v1/scratch/L4/.agents"),
///     ),
///     Reversibility::Unknown
/// );
///
/// // Non-`.agents` reasons defer to `classify_reversibility` unchanged.
/// assert_eq!(
///     classify_reversibility_at(
///         PlanItemKind::Dir,
///         "rust target",
///         Path::new("/h/.config/rotated-signing-keys/x/target"),
///     ),
///     Reversibility::Reversible
/// );
///
/// // Positive: a temp-root cargo build dir is regenerable build output —
/// // the tmp-build reason carries "target", so autoclean (which defers
/// // Unknown items) can reclaim it under its idle/liveness gates.
/// assert_eq!(
///     classify_reversibility_at(
///         PlanItemKind::Dir,
///         osx_clnr::domain::tmp_roots::TMP_BUILD_REASON,
///         Path::new("/private/tmp/pl-b12"),
///     ),
///     Reversibility::Reversible
/// );
/// ```
pub fn classify_reversibility_at(
    kind: PlanItemKind,
    reason: &str,
    path: &std::path::Path,
) -> Reversibility {
    let base = classify_reversibility(kind, reason);
    if base != Reversibility::Unknown
        || kind != PlanItemKind::Dir
        || !reason.eq_ignore_ascii_case("ai agents dir")
        || path.file_name().and_then(|n| n.to_str()) != Some(".agents")
    {
        return base;
    }
    let protected = path.components().any(|c| {
        let s = c.as_os_str().to_string_lossy();
        PROTECTED_PATH_SEGMENTS.iter().any(|p| s == *p)
    });
    if !protected && is_under_workspace_scratch(path) {
        Reversibility::Reversible
    } else {
        Reversibility::Unknown
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Falsifier (DCM §15.2): an `Unknown`/`Compensatable`/`Irreversible`
    /// item must never compare equal to `Reversible` — if this test ever
    /// fails to compile or fails at runtime because someone collapsed the
    /// enum to a boolean "safe/unsafe", the DCM correspondence is broken.
    #[test]
    fn reversibility_variants_are_pairwise_distinct() {
        let variants = [
            Reversibility::Reversible,
            Reversibility::Compensatable,
            Reversibility::Unknown,
            Reversibility::Irreversible,
        ];
        for (i, a) in variants.iter().enumerate() {
            for (j, b) in variants.iter().enumerate() {
                assert_eq!(i == j, a == b, "variant {a:?} vs {b:?} equality mismatch");
            }
        }
    }

    /// Falsifier: the default (used when deserializing plans written
    /// before this field existed) must be `Unknown`, never `Reversible` —
    /// an old plan file re-loaded must not silently gain a "safe to
    /// delete" classification it was never actually given.
    #[test]
    fn default_reversibility_is_unknown_not_reversible() {
        assert_eq!(Reversibility::default(), Reversibility::Unknown);
    }

    #[test]
    fn dotfile_style_reason_is_unknown_not_reversible() {
        assert_eq!(
            classify_reversibility(PlanItemKind::File, ".env backup"),
            Reversibility::Unknown
        );
    }
}
