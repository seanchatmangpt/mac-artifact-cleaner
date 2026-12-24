//! Retention taxonomy for plan items (the never-nominate law, made type
//! state). Four classes, fence-default [`RetentionClass::ProtectedNever`]:
//!
//! - [`RetentionClass::StaleRegenerable`] — the only class a disk tick may
//!   delete: regenerable build/cache/dependency trees (via DCM's reversible
//!   vocabulary), so the unattended pipeline never signs past a
//!   classification gap.
//! - [`RetentionClass::FreshKeep`] — age-fresh residue the agents noun (WI 4)
//!   reports but the tick never touches. `classify_retention` has no age
//!   input and never produces this class.
//! - [`RetentionClass::HumanDecision`] — user-data-adjacent residue
//!   (antigravity brain/conversations, Library mail/messages): report and
//!   queue, never execute.
//! - [`RetentionClass::ProtectedNever`] — the dispatch law's never-nominate
//!   list: archives, `~/fmam` (N09 quarantine), chat-transcript trees, VM
//!   bundles, editor extensions, package stores, and any live-cwd tree.
//!
//! Classification is ordered, first match wins, protected triggers outrank
//! regenerable signals — deleting `myrepo/archive/target` deletes the
//! archive, not the target. Default is the fence: an unclassifiable item is
//! ProtectedNever, never silently deletable.
//!
//! Pure: zero OS-call access (the purity scanner matches substrings, so even
//! prose here avoids those tokens).

use std::{
    collections::HashSet,
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};

use crate::domain::{
    dcm::{classify_reversibility, Reversibility},
    plan::{PlanItem, PlanItemKind},
};

/// A plan item's retention class — the tick's delete authority, fence-default
/// [`RetentionClass::ProtectedNever`].
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum RetentionClass {
    /// Regenerable build/cache/dependency trees — the only class the
    /// unattended disk tick may delete.
    StaleRegenerable,
    /// Age-fresh residue (agents noun only; see module docs).
    FreshKeep,
    /// User-data-adjacent residue: report and queue, never execute.
    HumanDecision,
    /// The fence. Unattended runs never delete this class, and no plan
    /// carrying it is signable without explicit acknowledgement.
    #[default]
    ProtectedNever,
}

impl RetentionClass {
    /// Stable lowercase-kebab-case label for inspect output, dry-run lines,
    /// live deletion messages, and receipts.
    ///
    /// # Examples
    ///
    /// ```
    /// use osx_clnr::domain::retention::RetentionClass;
    ///
    /// // Positive: each class has a stable label.
    /// assert_eq!(RetentionClass::StaleRegenerable.label(), "stale-regenerable");
    /// // Negative: labels are pairwise distinct, so a receipt line is
    /// // unambiguous about which class an item carried.
    /// assert_ne!(RetentionClass::StaleRegenerable.label(), RetentionClass::HumanDecision.label());
    /// // Refusal tier: every label is lowercase kebab-case so launchd/cron
    /// // readers can grep without parsing.
    /// for class in [
    ///     RetentionClass::StaleRegenerable,
    ///     RetentionClass::FreshKeep,
    ///     RetentionClass::HumanDecision,
    ///     RetentionClass::ProtectedNever,
    /// ] {
    ///     let l = class.label();
    ///     assert_eq!(l, l.to_lowercase());
    ///     assert!(!l.contains(' '));
    /// }
    /// ```
    pub fn label(self) -> &'static str {
        match self {
            RetentionClass::StaleRegenerable => "stale-regenerable",
            RetentionClass::FreshKeep => "fresh-keep",
            RetentionClass::HumanDecision => "human-decision",
            RetentionClass::ProtectedNever => "protected-never",
        }
    }

    /// The tick may delete this class. True for StaleRegenerable only.
    ///
    /// # Examples
    ///
    /// ```
    /// use osx_clnr::domain::retention::RetentionClass;
    ///
    /// // Positive: regenerable trees are tick-eligible.
    /// assert!(RetentionClass::StaleRegenerable.is_tick_eligible());
    /// // Negative: fresh residue is reported, not deleted, by the tick.
    /// assert!(!RetentionClass::FreshKeep.is_tick_eligible());
    /// // Refusal tier: the fence default is never tick-eligible — an
    /// // unclassified item can never enter the unattended pipeline.
    /// assert!(!RetentionClass::ProtectedNever.is_tick_eligible());
    /// ```
    pub fn is_tick_eligible(self) -> bool {
        self == RetentionClass::StaleRegenerable
    }

    /// This class may not appear on a plan signed without an explicit
    /// acknowledgement flag: HumanDecision and ProtectedNever.
    ///
    /// # Examples
    ///
    /// ```
    /// use osx_clnr::domain::retention::RetentionClass;
    ///
    /// // Positive: user-data-adjacent residue demands a human decision.
    /// assert!(RetentionClass::HumanDecision.requires_acknowledgement());
    /// // Negative: stale regenerable trees need no acknowledgement.
    /// assert!(!RetentionClass::StaleRegenerable.requires_acknowledgement());
    /// // Refusal tier: the fence default demands acknowledgement — a plan
    /// // full of unclassified items is not silently signable.
    /// assert!(RetentionClass::ProtectedNever.requires_acknowledgement());
    /// ```
    pub fn requires_acknowledgement(self) -> bool {
        matches!(self, RetentionClass::HumanDecision | RetentionClass::ProtectedNever)
    }
}

/// Classifies a plan item's retention class from its kind, the
/// artifact-detection reason string, the candidate path, and the set of
/// live working directories (empty when the caller has none).
///
/// Ordered, first match wins; protected triggers outrank regenerable
/// signals. Like [`classify_reversibility`], this is a coarse,
/// evidence-labeled heuristic over data already present at plan-build time
/// — not a proof — and the default is the fence.
///
/// # Examples
///
/// ```
/// use osx_clnr::domain::retention::{classify_retention, RetentionClass};
/// use osx_clnr::domain::plan::PlanItemKind;
/// use std::collections::HashSet;
/// use std::path::Path;
///
/// let live = HashSet::new();
///
/// // Positive: a plain rust target tree is stale-regenerable.
/// assert_eq!(
///     classify_retention(PlanItemKind::Dir, "rust target", Path::new("/Users/example/myrepo/target"), &live),
///     RetentionClass::StaleRegenerable
/// );
///
/// // Positive: antigravity brain scratch is user-data-adjacent.
/// assert_eq!(
///     classify_retention(PlanItemKind::Dir, "ai agents dir", Path::new("/Users/example/.gemini/antigravity-cli/brain"), &live),
///     RetentionClass::HumanDecision
/// );
///
/// // Negative (protected beats regenerable): an archive segment wins over
/// // the target signal — deleting the item would delete the archive.
/// assert_eq!(
///     classify_retention(PlanItemKind::Dir, "rust target", Path::new("/Users/example/myrepo/archive/target"), &live),
///     RetentionClass::ProtectedNever
/// );
///
/// // Negative: chat-transcript trees (.claude + projects) are protected.
/// assert_eq!(
///     classify_retention(PlanItemKind::Dir, "ai agents dir", Path::new("/Users/example/.claude/projects/x"), &live),
///     RetentionClass::ProtectedNever
/// );
///
/// // Refusal (fence default): an unrecognized reason under no protected
/// // segment is ProtectedNever — never silently deletable.
/// assert_eq!(
///     classify_retention(PlanItemKind::File, "large file", Path::new("/Users/example/mystery.bin"), &live),
///     RetentionClass::ProtectedNever
/// );
/// ```
pub fn classify_retention(
    kind: PlanItemKind,
    reason: &str,
    path: &Path,
    live_cwds: &HashSet<PathBuf>,
) -> RetentionClass {
    let segs: HashSet<String> =
        path.components().map(|c| c.as_os_str().to_string_lossy().to_lowercase()).collect();

    // 1. Live-cwd membership — the candidate contains a live working
    //    directory or lives inside one — is protected regardless of any
    //    regenerable signal (deleting under a live shell's feet is exactly
    //    the failure the tick must never cause).
    for cwd in live_cwds {
        if path.starts_with(cwd) || cwd.starts_with(path) {
            return RetentionClass::ProtectedNever;
        }
    }

    // 2. The dispatch law's never-nominate list, by path segment.
    const PROTECTED_SEGMENTS: &[&str] = &[
        "fmam",
        "archive",
        "archives",
        "migration-archive",
        "preservation-bundles",
        ".colima",
        ".lima",
        ".orbstack",
        ".docker",
        ".virtualbox",
        "virtualbox vms",
        ".vscode",
        ".cursor",
        ".zed",
        ".antigravity",
        "vendor",
        "pods",
        "carthage",
        ".pnpm-store",
    ];
    let protected_hit = PROTECTED_SEGMENTS.iter().any(|s| segs.contains(*s))
        || (segs.contains(".claude") && segs.contains("projects"));
    if protected_hit {
        return RetentionClass::ProtectedNever;
    }

    // 3. User-data-adjacent residue: antigravity brain/conversations and
    //    Library mail/messages — report and queue for a human decision,
    //    never execute.
    let antigravity = segs.contains(".gemini") && segs.contains("antigravity-cli");
    let antigravity_residue =
        antigravity && (segs.contains("brain") || segs.contains("conversations"));
    let mail_or_messages =
        segs.contains("library") && (segs.contains("mail") || segs.contains("messages"));
    if antigravity_residue || mail_or_messages {
        return RetentionClass::HumanDecision;
    }

    // 4. DCM's reversible vocabulary = stale-regenerable.
    if classify_reversibility(kind, reason) == Reversibility::Reversible {
        return RetentionClass::StaleRegenerable;
    }

    // 5. Fence default.
    RetentionClass::ProtectedNever
}

/// Splits plan items into (tick-eligible, deferred) for the unattended
/// disk tick: only StaleRegenerable items may pass; every other class is
/// deferred with its class label so the tick ledger can account for it.
///
/// # Examples
///
/// ```
/// use osx_clnr::domain::retention::{retain_tick_eligible, RetentionClass};
/// use osx_clnr::domain::plan::{PlanItem, PlanItemKind};
/// use osx_clnr::domain::dcm::Reversibility;
/// use std::path::PathBuf;
///
/// let item = |path: &str, class: RetentionClass| PlanItem {
///     path: PathBuf::from(path),
///     kind: PlanItemKind::Dir,
///     reason: "rust target".to_string(),
///     bytes: 1000,
///     reversibility: Reversibility::Reversible,
///     retention_class: class,
/// };
///
/// let items = vec![
///     item("/Users/example/proj/target", RetentionClass::StaleRegenerable),
///     item("/Users/example/fmam", RetentionClass::ProtectedNever),
///     item("/Users/example/.gemini/antigravity-cli/brain", RetentionClass::HumanDecision),
/// ];
///
/// // Positive: only the stale-regenerable target survives the filter.
/// let (kept, deferred) = retain_tick_eligible(items);
/// assert_eq!(kept.len(), 1);
/// assert_eq!(kept[0].retention_class, RetentionClass::StaleRegenerable);
///
/// // Negative: the deferred side carries the classes the tick refused.
/// assert_eq!(deferred.len(), 2);
///
/// // Refusal tier: an empty input yields empty sides — the filter never
/// // invents items.
/// let (kept, deferred) = retain_tick_eligible(Vec::new());
/// assert!(kept.is_empty() && deferred.is_empty());
/// ```
pub fn retain_tick_eligible(items: Vec<PlanItem>) -> (Vec<PlanItem>, Vec<PlanItem>) {
    items.into_iter().partition(|i| i.retention_class.is_tick_eligible())
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;

    /// Falsifier: an old plan JSON without retention_class deserializes to
    /// the fence — fail-closed back-compat, never a silent upgrade to a
    /// deletable class.
    #[test]
    fn serde_default_resolves_to_protected_never() {
        let item: PlanItem = serde_json::from_str(
            r#"{"path":"/Users/example/x/target","kind":"dir","reason":"rust target","bytes":1,"reversibility":"reversible"}"#,
        )
        .unwrap();
        assert_eq!(item.retention_class, RetentionClass::ProtectedNever);
    }

    /// Falsifier: the wire format is snake_case and round-trips.
    #[test]
    fn retention_class_round_trips_snake_case() {
        let raw = r#"{"path":"/Users/example/x/target","kind":"dir","reason":"rust target","bytes":1,"reversibility":"reversible","retention_class":"stale_regenerable"}"#;
        let item: PlanItem = serde_json::from_str(raw).unwrap();
        assert_eq!(item.retention_class, RetentionClass::StaleRegenerable);
        assert_eq!(serde_json::to_string(&item.retention_class).unwrap(), "\"stale_regenerable\"");
    }

    /// Falsifier: live-cwd membership outranks the regenerable signal —
    /// even a rust target under a live cwd is protected.
    #[test]
    fn live_cwd_forces_protected_even_for_target() {
        let mut live = HashSet::new();
        live.insert(PathBuf::from("/Users/example/proj"));
        let class = classify_retention(
            PlanItemKind::Dir,
            "rust target",
            Path::new("/Users/example/proj/target"),
            &live,
        );
        assert_eq!(class, RetentionClass::ProtectedNever);
    }

    /// Falsifier: every protected segment trigger actually fires — one test
    /// per law family (archive, fmam, VM, editor, package store).
    #[test]
    fn protected_segments_fire_individually() {
        let cases: &[(&str, &str)] = &[
            ("/Users/example/fmam/scratch", "fmam"),
            ("/Users/example/repo/migration-archive", "migration-archive"),
            ("/Users/example/.colima/vm", "colima"),
            ("/Users/example/.cursor/extensions", ".cursor"),
            ("/Users/example/repo/vendor/gems", "vendor"),
            ("/Users/example/.pnpm-store/v3", ".pnpm-store"),
            ("/Users/example/.claude/projects/session-x", "chat transcripts"),
        ];
        for (path, family) in cases {
            let class = classify_retention(
                PlanItemKind::Dir,
                "rust target",
                Path::new(path),
                &HashSet::new(),
            );
            assert_eq!(class, RetentionClass::ProtectedNever, "family: {family}");
        }
    }

    /// Falsifier: antigravity residue and Library mail/messages are
    /// HumanDecision — reported and queued, never executed.
    #[test]
    fn human_decision_fires_for_residue_and_mail() {
        for path in [
            "/Users/example/.gemini/antigravity-cli/brain/2026-12",
            "/Users/example/.gemini/antigravity-cli/conversations/x.db",
            "/Users/example/Library/Mail",
            "/Users/example/Library/Messages",
        ] {
            let class = classify_retention(
                PlanItemKind::Dir,
                "unrecognized",
                Path::new(path),
                &HashSet::new(),
            );
            assert_eq!(class, RetentionClass::HumanDecision, "path: {path}");
        }
    }

    /// Falsifier: every GitHub-kind item classifies ProtectedNever under the
    /// shared classifier — pinning github.rs's hardcoded field to the
    /// classifier's provable output for all GitHub kinds.
    #[test]
    fn github_kinds_classify_protected_never() {
        for kind in [
            PlanItemKind::GithubRepo,
            PlanItemKind::GithubBranch,
            PlanItemKind::GithubRun,
            PlanItemKind::GithubRelease,
            PlanItemKind::GithubCache,
            PlanItemKind::GithubIssue,
            PlanItemKind::GithubPr,
            PlanItemKind::GithubReleaseAsset,
        ] {
            let class = classify_retention(
                kind,
                "Stale repository (inactive for > 90 days)",
                Path::new("github://owner/repo"),
                &HashSet::new(),
            );
            assert_eq!(class, RetentionClass::ProtectedNever, "kind: {kind:?}");
        }
    }
}
