//! Bridge between Pentecost's filesystem deletion record and affidavit's
//! provenance layer.
//!
//! Architecture: affidavit owns the provenance *seal* — the SHA-512 rolling
//! chain, the 7-stage structural verification, the content address. Pentecost
//! owns the *operational facts* (paths, statuses, bytes freed, volume deltas)
//! and the *physical* reality law ([`crate::domain::receipt::DeletionReceipt::verify`]).
//!
//! This module is the single seam where a `DeletionReceipt` is projected into a
//! sealed `affidavit::Receipt`. Object identities are SHA-512(path), never raw
//! paths, so the sealed provenance leaks no filesystem structure.

// Re-export the affidavit types Pentecost names at this seam, so callers depend
// on the integration module rather than reaching into the upstream crate.
use affidavit::{chain::ChainAssembler, ObjectRef, OperationEvent, Sha512Hash};
pub use affidavit::{types::AdmittedReceipt, Receipt, Verdict};

use crate::domain::{
    receipt::DeletionReceipt,
    sj_projection::{SjWorkOrderRecord, SJ_REFUSAL_REGISTRY_SEAM},
    spc::DriftSample,
    time::SnapshotThinReceipt,
};

/// Project a [`DeletionReceipt`] into a sealed affidavit [`Receipt`].
///
/// The chain is one `deletion_executed` header event (bound to the
/// `deletion_plan` object) followed by one event per result, each bound to a
/// `filesystem_object` identified by SHA-512(path). The sealed receipt therefore
/// carries `results.len() + 1` events.
///
/// Positive — a one-item receipt seals into header + one result event:
///
/// ```
/// use osx_clnr::domain::receipt::{DeletionReceipt, DeletionResult, DeletionStatus};
/// use osx_clnr::domain::affidavit_integration::build_deletion_affidavit;
/// use osx_clnr::domain::dcm::Reversibility;
///
/// let receipt = DeletionReceipt::new(
///     0, 1, 2,
///     vec![DeletionResult {
///         path: "/tmp/build-artifact".into(),
///         status: DeletionStatus::Deleted,
///         error: None,
///         sha512_hash: None,
///         bytes_freed: 4096,
///         reversibility: Reversibility::Reversible,
///         retention_class: Default::default(),
///     }],
///     None, None,
/// );
/// let sealed = build_deletion_affidavit(&receipt).unwrap();
/// assert_eq!(sealed.events.len(), 2); // header + 1 result
///
/// // Negative — an empty execution still seals into a lone header event.
/// let empty = DeletionReceipt::new(0, 1, 2, vec![], None, None);
/// assert_eq!(build_deletion_affidavit(&empty).unwrap().events.len(), 1);
/// ```
///
/// # Errors
///
/// Returns `Err` if `receipt.execution_record` fails to serialize to JSON.
/// This is possible in practice, not just theoretical: `serde`'s `PathBuf`
/// serialization fails on a non-UTF-8 path (permitted on real Unix
/// filesystems), and `DeletionResult.path` is a `PathBuf`. A failure here
/// used to be silently laundered into an empty-payload commitment via
/// `unwrap_or_default()` — sealing a cryptographic chain over nothing while
/// still reporting success. See `no-overclaiming-rust.md`.
pub fn build_deletion_affidavit(receipt: &DeletionReceipt) -> anyhow::Result<Receipt> {
    let mut assembler = ChainAssembler::new();

    // Licensor revocation seal (ABA-3.4A anti-spoliation law): every
    // deletion-typed event must reference an authorized-revocation seal
    // object. The plan's HMAC approval is the licensor authorization, so the
    // seal id is content-derived from the plan identity it approved.
    let seal = |i: usize| ObjectRef {
        id: format!(
            "authorized-revocation:plan-v{}-{}-{}",
            receipt.execution_record.version, receipt.execution_record.plan_created_unix, i
        ),
        obj_type: "licensor_revocation_seal".to_string(),
        qualifier: Some("authorized_revocation".to_string()),
    };

    // Header event: the deletion operation, bound to the plan it discharged.
    let execution_record_json = serde_json::to_string(&receipt.execution_record)
        .map_err(|e| anyhow::anyhow!("could not serialize execution_record for sealing: {e}"))?;
    let header_event = OperationEvent {
        id: "deletion-header".to_string(),
        seq: 0,
        event_type: "deletion_executed".to_string(),
        objects: vec![
            ObjectRef {
                id: format!("plan-v{}", receipt.execution_record.version),
                obj_type: "deletion_plan".to_string(),
                qualifier: None,
            },
            seal(0),
        ],
        payload_commitment: Sha512Hash::from_bytes(execution_record_json.as_bytes()),
    };
    // Propagate rather than assume: `append` enforces chain-order invariants
    // in the `affidavit` crate that this file does not itself verify.
    assembler.append(header_event)?;

    // Per-result events: one per deleted/skipped/failed/refused item.
    for (i, result) in receipt.execution_record.results.iter().enumerate() {
        let payload_commitment = match &result.sha512_hash {
            // Pre-deletion content hash captured for files — commit to it.
            Some(hex) => Sha512Hash::try_from_hex(hex).map_err(|e| {
                anyhow::anyhow!(
                    "invalid sha512_hash in deletion result[{i}] ({}): {e}",
                    result.path.display()
                )
            })?,
            // Directories / missing paths carry no content hash; commit to the
            // empty payload so the event is still well-formed.
            None => Sha512Hash::from_bytes(b""),
        };

        let event = OperationEvent {
            id: format!("deletion-{}", i),
            seq: (i + 1) as u64,
            event_type: format!("deletion_{:?}", result.status).to_lowercase(),
            objects: vec![
                ObjectRef {
                    id: Sha512Hash::from_bytes(result.path.to_string_lossy().as_bytes())
                        .as_hex()
                        .to_string(),
                    obj_type: "filesystem_object".to_string(),
                    qualifier: Some("deleted".to_string()),
                },
                seal(i + 1),
            ],
            payload_commitment,
        };
        assembler.append(event).expect("result event canonicalizes");
    }

    Ok(assembler.finalize())
}

/// Shared projection for [`SnapshotThinReceipt`], parameterized by the
/// truthful event/object-type vocabulary of the operation that produced it.
/// Thinning and selective deletion are distinct operations (byte-driven vs
/// name/date-driven — see [`crate::domain::ocel::build_snapshot_thin_ocel`]
/// and [`crate::domain::ocel::build_snapshot_delete_ocel`]) and must not be
/// conflated in the sealed provenance any more than in the OCEL log.
fn build_snapshot_affidavit(
    receipt: &SnapshotThinReceipt,
    event_type: &str,
    plan_obj_type: &str,
) -> anyhow::Result<Receipt> {
    let mut assembler = ChainAssembler::new();

    // Licensor revocation seal for deletion-typed events (ABA-3.4A): the
    // selective-delete vocabulary (`snapshot_delete_requested`) tokenizes to
    // the deletion verb, so its events carry the seal; the byte-driven thin
    // vocabulary (`snapshot_thin_requested`) is not deletion-typed and does
    // not.
    let needs_seal = event_type == "snapshot_delete_requested";
    let seal = |i: usize| ObjectRef {
        id: format!("authorized-revocation:{}-{}-{}", receipt.volume, receipt.timestamp_unix, i),
        obj_type: "licensor_revocation_seal".to_string(),
        qualifier: Some("authorized_revocation".to_string()),
    };

    let receipt_json = serde_json::to_string(receipt)
        .map_err(|e| anyhow::anyhow!("could not serialize snapshot receipt for sealing: {e}"))?;
    let mut header_objects = vec![ObjectRef {
        id: format!("{}-{}", receipt.volume, receipt.timestamp_unix),
        obj_type: plan_obj_type.to_string(),
        qualifier: None,
    }];
    if needs_seal {
        header_objects.push(seal(0));
    }
    let header_event = OperationEvent {
        id: format!("{}-header", event_type),
        seq: 0,
        event_type: event_type.to_string(),
        objects: header_objects,
        payload_commitment: Sha512Hash::from_bytes(receipt_json.as_bytes()),
    };
    assembler.append(header_event).expect("header event canonicalizes");

    for (i, name) in receipt.snapshots_thinned.iter().enumerate() {
        let mut objects = vec![ObjectRef {
            id: Sha512Hash::from_bytes(name.as_bytes()).as_hex().to_string(),
            obj_type: "snapshot_state".to_string(),
            qualifier: Some("removed".to_string()),
        }];
        if needs_seal {
            objects.push(seal(i + 1));
        }
        let event = OperationEvent {
            id: format!("{}-{}", event_type, i),
            seq: (i + 1) as u64,
            event_type: event_type.to_string(),
            objects,
            payload_commitment: Sha512Hash::from_bytes(name.as_bytes()),
        };
        assembler.append(event).expect("result event canonicalizes");
    }

    Ok(assembler.finalize())
}

/// Project a [`SnapshotThinReceipt`] produced by a byte-driven thin operation
/// into a sealed affidavit [`Receipt`].
///
/// ```
/// use osx_clnr::domain::time::SnapshotThinReceipt;
/// use osx_clnr::domain::affidavit_integration::build_snapshot_thin_affidavit;
///
/// let receipt = SnapshotThinReceipt::new(
///     "/".to_string(), 1_000_000, 1_716_768_000,
///     vec!["snap1".to_string(), "snap2".to_string()],
///     vec!["snap2".to_string()],
/// );
/// let sealed = build_snapshot_thin_affidavit(&receipt).unwrap();
/// assert_eq!(sealed.events.len(), 2); // header + 1 thinned snapshot
///
/// // Negative — nothing thinned still seals into a lone header event.
/// let empty = SnapshotThinReceipt::new(
///     "/".to_string(), 1_000_000, 1_716_768_000,
///     vec!["snap1".to_string()], vec!["snap1".to_string()],
/// );
/// assert_eq!(build_snapshot_thin_affidavit(&empty).unwrap().events.len(), 1);
/// ```
///
/// # Errors
///
/// Returns `Err` if `receipt` fails to serialize — see
/// [`build_deletion_affidavit`]'s `# Errors` section for why this is a real,
/// not theoretical, failure mode.
pub fn build_snapshot_thin_affidavit(receipt: &SnapshotThinReceipt) -> anyhow::Result<Receipt> {
    build_snapshot_affidavit(receipt, "snapshot_thin_requested", "snapshot_thin_plan")
}

/// Project a [`SnapshotThinReceipt`] produced by a name/date-driven selective
/// delete into a sealed affidavit [`Receipt`].
///
/// Uses the distinct `snapshot_delete_requested` event type so a delete is
/// never mistakable for a thin in the sealed provenance chain.
///
/// ```
/// use osx_clnr::domain::time::SnapshotThinReceipt;
/// use osx_clnr::domain::affidavit_integration::build_snapshot_delete_affidavit;
///
/// let receipt = SnapshotThinReceipt::new(
///     "/".to_string(), 0, 1_716_768_000,
///     vec!["snap1".to_string(), "snap2".to_string()],
///     vec!["snap2".to_string()],
/// );
/// let sealed = build_snapshot_delete_affidavit(&receipt).unwrap();
/// assert_eq!(sealed.events.len(), 2); // header + 1 deleted snapshot
/// assert_eq!(sealed.events[0].event_type, "snapshot_delete_requested");
/// ```
///
/// # Errors
///
/// Returns `Err` if `receipt` fails to serialize — see
/// [`build_deletion_affidavit`]'s `# Errors` section for why this is a real,
/// not theoretical, failure mode.
pub fn build_snapshot_delete_affidavit(receipt: &SnapshotThinReceipt) -> anyhow::Result<Receipt> {
    build_snapshot_affidavit(receipt, "snapshot_delete_requested", "snapshot_delete_plan")
}

/// Seal an [`SjWorkOrderRecord`] into an affidavit chain.
///
/// The record is emitted into the chain as a `sj_work_order_sealed` event
/// (payload commitment = SHA-512 over the record's canonical `sj:` Turtle
/// emission, which is deterministic and chain_hash-free, so the commitment is
/// circularity-free) and [`SjWorkOrderRecord::chain_hash`] — `None` until now
/// — is set to the resulting chain's rolling SHA-512 `chain_hash`. The returned
/// [`Receipt`] carries the full extended chain (base events + the record
/// event) and can be persisted/certified like any other sealed receipt.
///
/// Deterministic: the same record and base chain always produce the same
/// `chain_hash`.
///
/// ```
/// use osx_clnr::domain::affidavit_integration::{build_deletion_affidavit, seal_sj_record};
/// use osx_clnr::domain::r_projection::RReceipt;
/// use osx_clnr::domain::sj_projection::from_r_receipt;
///
/// // A minimal RReceipt fixture (see sj_projection tests for the full shape).
/// let sha40 = "a".repeat(40);
/// let authority = osx_clnr::domain::r_projection::RAuthority {
///     ceiling: "DO".into(), grant: "plan:approved".into(), actor: "oclnr-cli".into(),
/// };
/// let r = RReceipt {
///     identity: osx_clnr::domain::r_projection::RIdentity {
///         subject: "osx-clnr@aaaaaaa".into(), repo: "/src/osx-clnr".into(),
///         subject_sha: sha40.clone(), base_sha: sha40,
///     },
///     authority: authority.clone(),
///     consequence: osx_clnr::domain::r_projection::RConsequence {
///         commits: vec![], files_changed: vec![], remote_effects: vec![],
///     },
///     replay: osx_clnr::domain::r_projection::RReplay {
///         commands: vec![], durable_location: "/tmp/clean.r.json".into(),
///     },
///     standing: osx_clnr::domain::r_projection::RStanding {
///         value: "ALIVE".into(), derived_from: "test".into(), broken_term: None,
///     },
///     work_order_id: "oclnr-plan:abc123".into(),
///     origin_authority: authority,
///     provider: osx_clnr::domain::r_projection::RProvider {
///         name: "oclnr".into(), transport: "local-process".into(),
///         authority_ceiling: "DO".into(), receipt_protocol: "test".into(),
///     },
///     provider_execution_id: format!("oclnr:sha256:{}", "f".repeat(64)),
/// };
/// let mut record = from_r_receipt(&r);
/// assert_eq!(record.chain_hash, None);          // unsealed seam
///
/// // Base chain: a freshly sealed deletion affidavit (may also be empty via
/// // `ChainAssembler::new().finalize()`).
/// let base = build_deletion_affidavit(&osx_clnr::domain::receipt::DeletionReceipt::new(
///     0, 1, 2, vec![], None, None,
/// )).unwrap();
/// let sealed_chain = seal_sj_record(&mut record, &base).unwrap();
///
/// // The seam is closed: chain_hash is Some and recomputable from the chain.
/// assert_eq!(
///     record.chain_hash.as_deref(),
///     Some(sealed_chain.chain_hash.as_hex()),
/// );
/// // The record is itself chain-attested: last event carries its commitment.
/// let last = sealed_chain.events.last().unwrap();
/// assert_eq!(last.event_type, "sj_work_order_sealed");
/// assert_eq!(last.objects[0].obj_type, "sj_work_order_record");
/// ```
///
/// # Errors
///
/// Returns `Err` if the base chain's events fail to re-append (chain-order
/// invariant violation — never expected for a [`Receipt`] produced by
/// `finalize`) or if the record fails to serialize.
pub fn seal_sj_record(record: &mut SjWorkOrderRecord, base: &Receipt) -> anyhow::Result<Receipt> {
    let mut assembler = ChainAssembler::new();
    for event in &base.events {
        assembler
            .append(event.clone())
            .map_err(|e| anyhow::anyhow!("base chain event failed to re-append: {e}"))?;
    }

    let record_ttl = crate::domain::sj_projection::to_sj_ttl(std::slice::from_ref(record));
    let seq = base.events.len() as u64;
    let event = OperationEvent {
        id: format!("sj-work-order-{seq}"),
        seq,
        event_type: "sj_work_order_sealed".to_string(),
        objects: vec![ObjectRef {
            id: record.provider_execution_id.clone(),
            obj_type: "sj_work_order_record".to_string(),
            qualifier: Some(SJ_REFUSAL_REGISTRY_SEAM.to_string()),
        }],
        payload_commitment: Sha512Hash::from_bytes(record_ttl.as_bytes()),
    };
    assembler
        .append(event)
        .map_err(|e| anyhow::anyhow!("sj: record event failed to canonicalize: {e}"))?;

    let sealed = assembler.finalize();
    record.chain_hash = Some(sealed.chain_hash.as_hex().to_string());
    Ok(sealed)
}

/// Run affidavit's 7-stage structural certification over a sealed receipt.
///
/// A receipt produced by [`build_deletion_affidavit`] is internally consistent,
/// so it certifies as accepted with one outcome per pipeline stage.
///
/// ```
/// use osx_clnr::domain::receipt::DeletionReceipt;
/// use osx_clnr::domain::affidavit_integration::{build_deletion_affidavit, certify};
///
/// let sealed = build_deletion_affidavit(&DeletionReceipt::new(0, 1, 2, vec![], None, None)).unwrap();
/// let verdict = certify(&sealed);
/// assert!(verdict.accepted);              // freshly sealed → accepted
/// assert!(!verdict.outcomes.is_empty());  // per-stage outcomes recorded
/// ```
pub fn certify(receipt: &Receipt) -> Verdict {
    affidavit::verifier::verify(receipt)
}

/// Fold a `chain_integrity` stage into a [`Verdict`], comparing a freshly
/// recomputed `chain_hash` against a `stored_chain_hash` read back from a
/// previously persisted affidavit file.
///
/// [`certify`] only checks that a *freshly built* [`Receipt`] is internally
/// consistent — it has no notion of "the file on disk was hand-edited after
/// the fact". This function is the seam that closes that gap: callers in the
/// integration layer read the on-disk `chain_hash` (I/O) and pass it here so
/// the comparison itself stays pure and testable.
///
/// If `stored_chain_hash` is `None` (no prior affidavit file to compare
/// against), this fails closed with `accepted = false` and records a failed
/// `chain_integrity` outcome.
///
/// ```
/// use osx_clnr::domain::receipt::DeletionReceipt;
/// use osx_clnr::domain::affidavit_integration::{build_deletion_affidavit, certify, verify_chain_hash};
///
/// let sealed = build_deletion_affidavit(&DeletionReceipt::new(0, 1, 2, vec![], None, None)).unwrap();
/// let verdict = certify(&sealed);
///
/// // Positive — stored hash matches the recomputed one.
/// let matching = verify_chain_hash(verdict.clone(), sealed.chain_hash.as_hex(), Some(sealed.chain_hash.as_hex()));
/// assert!(matching.accepted);
///
/// // Negative — a tampered stored hash must reject, even though the
/// // freshly-recomputed receipt is internally consistent.
/// let tampered = verify_chain_hash(verdict.clone(), sealed.chain_hash.as_hex(), Some(&"deadbeef".repeat(16)));
/// assert!(!tampered.accepted);
/// assert!(tampered.outcomes.iter().any(|o| o.stage == "chain_integrity" && !o.passed));
///
/// // Negative — missing stored hash fails closed rather than passing through.
/// let missing = verify_chain_hash(verdict, sealed.chain_hash.as_hex(), None);
/// assert!(!missing.accepted);
/// assert!(missing.outcomes.iter().any(|o| o.stage == "chain_integrity" && !o.passed));
/// ```
pub fn verify_chain_hash(
    mut verdict: Verdict,
    recomputed_chain_hash: &str,
    stored_chain_hash: Option<&str>,
) -> Verdict {
    let Some(stored) = stored_chain_hash else {
        verdict.accepted = false;
        verdict.reason =
            "chain_integrity: no stored chain_hash available to verify against".to_string();
        verdict.outcomes.push(affidavit::CheckOutcome {
            stage: "chain_integrity".to_string(),
            passed: false,
            detail: verdict.reason.clone(),
        });
        return verdict;
    };

    if stored == recomputed_chain_hash {
        verdict.outcomes.push(affidavit::CheckOutcome {
            stage: "chain_integrity".to_string(),
            passed: true,
            detail: "recomputed chain hash matches stored chain_hash".to_string(),
        });
    } else {
        verdict.accepted = false;
        verdict.reason = format!(
            "chain_integrity: stored chain_hash '{stored}' does not match recomputed chain_hash '{recomputed_chain_hash}' — receipt or affidavit file was modified after sealing"
        );
        verdict.outcomes.push(affidavit::CheckOutcome {
            stage: "chain_integrity".to_string(),
            passed: false,
            detail: verdict.reason.clone(),
        });
    }

    verdict
}

/// Content address (SHA-512 over the canonical receipt bytes) of a sealed receipt.
///
/// The address is a 128-character lowercase hex digest and is stable across
/// repeated calls on the same receipt.
///
/// ```
/// use osx_clnr::domain::receipt::DeletionReceipt;
/// use osx_clnr::domain::affidavit_integration::{build_deletion_affidavit, content_address};
///
/// let sealed = build_deletion_affidavit(&DeletionReceipt::new(0, 1, 2, vec![], None, None)).unwrap();
/// let addr = content_address(&sealed).unwrap();
/// assert_eq!(addr.len(), 128);                       // SHA-512 hex digest, 128 lowercase hex chars
/// assert_eq!(addr, content_address(&sealed).unwrap()); // stable
/// ```
pub fn content_address(receipt: &Receipt) -> anyhow::Result<String> {
    Ok(affidavit::chain::content_address(receipt)?.as_hex().to_string())
}

/// Canonical (sorted-key) JSON bytes for a sealed receipt — byte-stable and
/// re-verifiable by upstream `affi verify`.
///
/// ```
/// use osx_clnr::domain::receipt::DeletionReceipt;
/// use osx_clnr::domain::affidavit_integration::{build_deletion_affidavit, serialize_receipt};
///
/// let sealed = build_deletion_affidavit(&DeletionReceipt::new(0, 1, 2, vec![], None, None)).unwrap();
/// let bytes = serialize_receipt(&sealed).unwrap();
/// assert!(!bytes.is_empty());
/// let json = String::from_utf8(bytes).unwrap();
/// assert!(json.contains("core/v1"));  // stamped format version
/// ```
pub fn serialize_receipt(receipt: &Receipt) -> anyhow::Result<Vec<u8>> {
    Ok(affidavit::chain::serialize_receipt(receipt)?)
}

/// Admit a receipt through affidavit's dual-court Layer 2 gate (OCEL structural
/// law + SHA-512 chain law). Mints `Admitted` only if both courts accept.
///
/// A receipt from [`build_deletion_affidavit`] carries non-empty event→object
/// links and a sound chain, so it passes both courts.
///
/// ```
/// use osx_clnr::domain::receipt::{DeletionReceipt, DeletionResult, DeletionStatus};
/// use osx_clnr::domain::affidavit_integration::{build_deletion_affidavit, admit};
/// use osx_clnr::domain::dcm::Reversibility;
///
/// let receipt = DeletionReceipt::new(
///     0, 1, 2,
///     vec![DeletionResult {
///         path: "/tmp/x".into(),
///         status: DeletionStatus::Deleted,
///         error: None,
///         sha512_hash: None,
///         bytes_freed: 1,
///         reversibility: Reversibility::Reversible,
///         retention_class: Default::default(),
///     }],
///     None, None,
/// );
/// let sealed = build_deletion_affidavit(&receipt).unwrap();
/// assert!(admit(sealed).is_ok());  // both courts accept
/// ```
pub fn admit(receipt: Receipt) -> Result<AdmittedReceipt, affidavit::admission::AffidavitRefusal> {
    affidavit::admission::admit(receipt)
}

/// Project a recorded drift [`DriftSample`] into a sealed affidavit
/// [`Receipt`]: one `drift_sample_recorded` header event whose payload
/// commitment covers the full serialized sample, bound to a
/// `free_space_series` object identified by a keyed digest of the mount —
/// the sealed provenance leaks no paths, same as deletion sealing.
///
/// The sample is an observation (append-only series write, zero deletion),
/// so the chain is a lone header event; there is nothing to enumerate.
///
/// ```
/// use osx_clnr::domain::spc::DriftSample;
/// use osx_clnr::domain::affidavit_integration::{build_drift_affidavit, certify};
///
/// let sample = DriftSample {
///     ts_unix: 1_766_000_000,
///     available_bytes: 172 * 1024 * 1024 * 1024,
///     total_bytes: None,
///     mount: "/".into(),
///     note: Some("tick baseline".into()),
/// };
///
/// // Positive: one observation seals into exactly one header event and
/// // certifies as accepted.
/// let sealed = build_drift_affidavit(&sample).unwrap();
/// assert_eq!(sealed.events.len(), 1);
/// assert_eq!(sealed.events[0].event_type, "drift_sample_recorded");
/// assert!(certify(&sealed).accepted);
///
/// // Negative: a different mount produces a different object identity —
/// // two samples on distinct mounts never share a chain.
/// let other = DriftSample { mount: "/Volumes/other".into(), ..sample.clone() };
/// let sealed2 = build_drift_affidavit(&other).unwrap();
/// assert_ne!(sealed.chain_hash, sealed2.chain_hash);
/// ```
///
/// # Errors
///
/// Returns `Err` if `sample` fails to serialize — real, not theoretical:
/// serde rejects non-UTF-8-convertible strings, and a failure here must
/// never be laundered into an empty-payload commitment.
pub fn build_drift_affidavit(sample: &DriftSample) -> anyhow::Result<Receipt> {
    let mut assembler = ChainAssembler::new();
    let sample_json = serde_json::to_string(sample)
        .map_err(|e| anyhow::anyhow!("could not serialize drift sample for sealing: {e}"))?;
    let header_event = OperationEvent {
        id: "drift-sample-recorded".to_string(),
        seq: 0,
        event_type: "drift_sample_recorded".to_string(),
        objects: vec![ObjectRef {
            id: Sha512Hash::from_bytes(sample.mount.as_bytes()).as_hex().to_string(),
            obj_type: "free_space_series".to_string(),
            qualifier: None,
        }],
        payload_commitment: Sha512Hash::from_bytes(sample_json.as_bytes()),
    };
    assembler.append(header_event).expect("header event canonicalizes");
    Ok(assembler.finalize())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::{
        dcm::Reversibility,
        receipt::{DeletionResult, DeletionStatus},
    };

    #[test]
    fn verify_chain_hash_fails_closed_on_none() {
        let sealed = build_deletion_affidavit(&DeletionReceipt::new(0, 1, 2, vec![], None, None))
            .expect("empty deletion receipt seals");
        let verdict = certify(&sealed);
        assert!(verdict.accepted);

        let failed = verify_chain_hash(verdict, sealed.chain_hash.as_hex(), None);
        assert!(!failed.accepted);
        assert!(failed.outcomes.iter().any(|o| o.stage == "chain_integrity" && !o.passed));
    }

    #[test]
    fn build_deletion_affidavit_rejects_malformed_sha512_hex() {
        for bad_hex in ["deadbeef", &"A".repeat(128)] {
            let receipt = DeletionReceipt::new(
                0,
                1,
                2,
                vec![DeletionResult {
                    path: "/tmp/malformed-hash".into(),
                    status: DeletionStatus::Deleted,
                    error: None,
                    sha512_hash: Some(bad_hex.to_string()),
                    bytes_freed: 128,
                    reversibility: Reversibility::Reversible,
                    retention_class: Default::default(),
                }],
                None,
                None,
            );
            let err = build_deletion_affidavit(&receipt)
                .expect_err("malformed sha512_hash must be rejected");
            let msg = format!("{err:#}");
            assert!(
                msg.contains("invalid sha512_hash in deletion result[0]"),
                "unexpected error: {msg}"
            );
        }
    }
}
