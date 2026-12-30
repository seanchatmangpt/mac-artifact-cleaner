//! Fabric integration mapping for `osx-clnr` plans and receipts.
//!
//! This module converts deletion plans and execution receipts into the mathematical
//! `Fabric` category graph representation from `cfab-surface`.
//!
//! # Examples
//!
//! ```
//! use osx_clnr::domain::plan::{DeletionPlan, PlanItem, PlanItemKind};
//! use osx_clnr::domain::receipt::{DeletionReceipt, DeletionResult, DeletionStatus};
//! use osx_clnr::integration::fabric::build_fabric;
//! use std::path::PathBuf;
//!
//! let plan = DeletionPlan::new(
//!     vec![PathBuf::from("/Users/user/osx-clnr")],
//!     false,
//!     true,
//!     vec![PlanItem {
//!         path: PathBuf::from("/Users/user/osx-clnr/target"),
//!         kind: PlanItemKind::Dir,
//!         reason: "rebuildable cargo target".to_string(),
//!         bytes: 200,
//!         reversibility: Default::default(),
//!         retention_class: Default::default(),
//!     }],
//!     vec![],
//! );
//!
//! // Build a fabric with plan only
//! let fabric = build_fabric(&plan, None, "/Users/user/osx-clnr/plan.json", "/Users/user/osx-clnr/receipt.json").unwrap();
//! assert_eq!(fabric.len(), 3); // 1 plan node, 1 root node, 1 item node
//!
//! // Build a fabric with plan and receipt
//! let receipt = DeletionReceipt::new(
//!     plan.created_unix,
//!     plan.created_unix + 10,
//!     plan.created_unix + 20,
//!     vec![DeletionResult {
//!         path: PathBuf::from("/Users/user/osx-clnr/target"),
//!         status: DeletionStatus::Deleted,
//!         error: None,
//!         sha512_hash: None,
//!         bytes_freed: 200,
//!         reversibility: Default::default(),
//!         retention_class: Default::default(),
//!     }],
//!     Some(1_000_000_000),
//!     Some(1_000_000_000),
//! );
//!
//! let fabric_with_receipt = build_fabric(
//!     &plan,
//!     Some(&receipt),
//!     "/Users/user/osx-clnr/plan.json",
//!     "/Users/user/osx-clnr/receipt.json",
//! ).unwrap();
//! assert_eq!(fabric_with_receipt.len(), 4); // 1 plan node, 1 root node, 1 item node, 1 receipt node
//! ```

use std::collections::BTreeSet;

use cfab_surface::{Fabric, FabricError, Relation, RelationKind, Surface};
use url::Url;

use crate::domain::{plan::DeletionPlan, receipt::DeletionReceipt};

/// Maps a `DeletionPlan` and optional `DeletionReceipt` into a `cfab_surface::Fabric` graph.
///
/// # Errors
///
/// Returns a `FabricError` if any URL parsing, connection rule, or acyclicity check fails.
///
/// # Examples
///
/// ```
/// use osx_clnr::domain::plan::DeletionPlan;
/// use osx_clnr::integration::fabric::build_fabric;
///
/// let plan = DeletionPlan::new(vec![], false, false, vec![], vec![]);
/// let fabric = build_fabric(&plan, None, "/tmp/plan.json", "/tmp/receipt.json").unwrap();
/// assert_eq!(fabric.len(), 1); // Only the plan node
/// ```
pub fn build_fabric(
    plan: &DeletionPlan,
    receipt: Option<&DeletionReceipt>,
    plan_path: &str,
    receipt_path: &str,
) -> Result<Fabric, FabricError> {
    let mut fabric = Fabric::new();
    let mut seen_surfaces = BTreeSet::new();
    let mut seen_edges = BTreeSet::new();

    // 1. Parse plan URL and create plan surface
    let plan_url = Url::parse(&format!("plan:///{}", plan_path.trim_start_matches('/')))
        .map_err(|e| FabricError::InvalidUrl(e.to_string()))?;
    let plan_id = plan_url.to_string();
    let plan_surface = Surface::from_url(plan_id.clone(), plan_url, "Deletion Plan".to_string())?;
    fabric.add_surface(plan_surface)?;
    seen_surfaces.insert(plan_id.clone());

    // 2. Add roots as surfaces (supports both local paths and `github://` roots)
    for root in &plan.roots {
        let root_url = path_to_url(root)?;
        let root_id = root_url.to_string();
        if seen_surfaces.insert(root_id.clone()) {
            let root_surface =
                Surface::from_url(root_id.clone(), root_url, root.to_string_lossy().into_owned())?;
            fabric.add_surface(root_surface)?;
        }

        // Connect root_surface -> plan_surface via Transformation
        if root_id != plan_id && seen_edges.insert((root_id.clone(), plan_id.clone())) {
            let relation = Relation::try_new(
                RelationKind::Transformation { mapping_id: "audit-scan-root".to_string() },
                1.0,
            )?;
            fabric.connect(&root_id, &plan_id, relation)?;
        }
    }

    // 3. Process plan items (candidates)
    for item in &plan.items {
        let item_url = path_to_url(&item.path)?;
        let item_id = item_url.to_string();
        if seen_surfaces.insert(item_id.clone()) {
            let item_name = item.path.to_string_lossy().into_owned();
            let item_surface = Surface::from_url(item_id.clone(), item_url, item_name)?;
            fabric.add_surface(item_surface)?;
        }

        // Connect item_surface -> plan_surface via Transformation
        if item_id != plan_id && seen_edges.insert((item_id.clone(), plan_id.clone())) {
            let relation = Relation::try_new(
                RelationKind::Transformation { mapping_id: "audit-scan-item".to_string() },
                1.0,
            )?;
            fabric.connect(&item_id, &plan_id, relation)?;
        }
    }

    // 4. Process receipt if provided
    if let Some(_r) = receipt {
        let receipt_url =
            Url::parse(&format!("receipt:///{}", receipt_path.trim_start_matches('/')))
                .map_err(|e| FabricError::InvalidUrl(e.to_string()))?;
        let receipt_id = receipt_url.to_string();
        if seen_surfaces.insert(receipt_id.clone()) {
            let receipt_surface =
                Surface::from_url(receipt_id.clone(), receipt_url, "Deletion Receipt".to_string())?;
            fabric.add_surface(receipt_surface)?;
        }

        // Connect plan_surface -> receipt_surface via Evidence
        if plan_id != receipt_id && seen_edges.insert((plan_id.clone(), receipt_id.clone())) {
            let relation = Relation::try_new(
                RelationKind::Evidence { evaluator_id: "receipt-verifier".to_string() },
                1.0,
            )?;
            fabric.connect(&plan_id, &receipt_id, relation)?;
        }
    }

    Ok(fabric)
}

fn path_to_url(path: &std::path::Path) -> Result<Url, FabricError> {
    let path_str = path.to_string_lossy();
    if path_str == "github://" {
        Url::parse("github://github/root").map_err(|e| FabricError::InvalidUrl(e.to_string()))
    } else if path_str.starts_with("github://") {
        Url::parse(&path_str).map_err(|e| FabricError::InvalidUrl(e.to_string()))
    } else {
        Url::from_file_path(path)
            .map_err(|_| FabricError::InvalidUrl(format!("Invalid file path: {:?}", path)))
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;
    use crate::domain::plan::{PlanItem, PlanItemKind};

    #[test]
    fn build_fabric_handles_github_root_and_duplicate_items() {
        let item_path = PathBuf::from("/Users/user/osx-clnr/target");
        let item = PlanItem {
            path: item_path.clone(),
            kind: PlanItemKind::Dir,
            reason: "rebuildable cargo target".to_string(),
            bytes: 128,
            reversibility: Default::default(),
            retention_class: Default::default(),
        };
        let plan = DeletionPlan::new(
            vec![PathBuf::from("github://"), item_path],
            false,
            true,
            vec![
                item.clone(),
                item,
                PlanItem {
                    path: PathBuf::from("github://repo/owner/name"),
                    kind: PlanItemKind::GithubRepo,
                    reason: "empty".to_string(),
                    bytes: 0,
                    reversibility: Default::default(),
                    retention_class: Default::default(),
                },
            ],
            vec![],
        );

        let fabric = build_fabric(&plan, None, "/tmp/plan.json", "/tmp/receipt.json").unwrap();
        assert_eq!(fabric.len(), 4); // plan + github root + local item + github item
    }
}
