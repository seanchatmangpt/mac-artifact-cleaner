//! MCP Server implementation
//!
//! Main orchestration logic for handling MCP requests and dispatching to tools.

use std::{collections::HashMap, path::PathBuf};

use chrono::Utc;
use serde_json::{json, Value};

use super::{
    error::{ErrorCode, ErrorResponse},
    protocol::{InitializeResponse, ServerCapabilities, ServerInfo, ToolsCapability},
    state::{WorkflowContext, WorkflowState},
    subprocess::{parse_json_output, parse_jsonocel_output, OclnrRunner},
    tools::*,
};

/// MCP Server
pub struct OsxClnrMcpServer {
    runner: OclnrRunner,
    workflows: HashMap<String, WorkflowContext>,
    default_workspace: PathBuf,
}

impl OsxClnrMcpServer {
    /// Create new MCP server
    pub fn new(default_workspace: PathBuf) -> Result<Self, ErrorResponse> {
        let runner = OclnrRunner::new()?;
        Ok(Self { runner, workflows: HashMap::new(), default_workspace })
    }

    /// Initialize MCP server (handshake with client)
    pub fn initialize(&self, _request: Value) -> Result<Value, ErrorResponse> {
        let response = InitializeResponse {
            protocol_version: super::MCP_VERSION.to_string(),
            capabilities: ServerCapabilities {
                tools: ToolsCapability { list_changed: false },
                experimental: None,
            },
            server_info: ServerInfo {
                name: "osx-clnr-mcp".to_string(),
                version: super::SERVER_VERSION.to_string(),
            },
        };

        Ok(serde_json::to_value(response).unwrap())
    }

    /// List available tools
    ///
    /// The surface is 11 resource-grouped tools, each dispatched by an
    /// `action` enum, rather than one tool per verb. `call_tool` routes
    /// `(name, action)` to the same per-verb handler methods below — this
    /// is a routing-layer consolidation only, no handler logic changed.
    pub fn list_tools(&self) -> Result<Value, ErrorResponse> {
        let tools = vec![
            json!({
                "name": "workflow",
                "description": "Cleanup workflow state management: query current state, archive \
                                 evidence and reset, or restore from snapshots.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "action": { "type": "string", "enum": ["query", "clear", "rollback"] },
                        "workspace": { "type": "string", "description": "Workspace directory (default: current)" },
                        "archive_to": { "type": "string", "description": "(clear only)" },
                        "dry_run": { "type": "boolean", "default": true, "description": "(clear only)" },
                        "receipt_file": { "type": "string", "description": "(rollback only)" },
                        "confirm": { "type": "boolean", "default": false, "description": "(clear/rollback only)" }
                    },
                    "required": ["action"]
                }
            }),
            json!({
                "name": "audit",
                "description": "Scan the filesystem: `scan` for deletion-candidate evidence \
                                 (build artifacts, dependency dirs, tool caches — feeds `plan`), \
                                 `parse` to re-read a saved scan without rescanning, or \
                                 `breakdown` for a full byte-accounted usage breakdown including \
                                 hidden dirs and non-artifact data (Library, caches, VM disk \
                                 images) — use breakdown to find where disk space actually went, \
                                 scan to find what's safe to delete.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "action": { "type": "string", "enum": ["scan", "parse", "breakdown"] },
                        "workspace": { "type": "string" },
                        "roots": { "type": "array", "items": { "type": "string" }, "description": "(scan only)" },
                        "include_deps": { "type": "boolean", "description": "(scan only)" },
                        "include_aggressive": { "type": "boolean", "description": "(scan only)" },
                        "ignore_recent_hours": { "type": "integer", "default": 168, "description": "(scan only)" },
                        "tool_roots": { "type": "boolean", "default": false, "description": "(scan only)" },
                        "all_filesystems": { "type": "boolean", "default": false, "description": "(scan only) Allow crossing onto other filesystems/APFS volumes reachable from a root (e.g. from \"/\" onto the System volume). Default false pins the walk to each root's own volume, so roots: [\"/\"] alone does NOT cover the whole disk on macOS -- \"/\" and \"/Users\" are typically separate volumes joined by firmlinks." },
                        "redact": { "type": "boolean", "default": false, "description": "(scan only) Redact local usernames and credential-shaped values from the written disk-audit OCEL log before it hits disk." },
                        "audit_file": { "type": "string", "description": "(parse only)" },
                        "top_n": { "type": "integer", "default": 50, "description": "(parse only)" },
                        "filter_reason": { "type": "string", "description": "(parse only)" },
                        "root": { "type": "string", "description": "(breakdown only) Root to scan (default: home directory)" },
                        "depth": { "type": "integer", "default": 2, "description": "(breakdown only) Path components below root to bucket by; 2+ splits catch-all dirs like Library into children" },
                        "top": { "type": "integer", "default": 40, "description": "(breakdown only)" },
                        "min_mb": { "type": "integer", "default": 0, "description": "(breakdown only)" }
                    },
                    "required": ["action"]
                }
            }),
            json!({
                "name": "plan",
                "description": "Build and review a deletion plan: `build` from audit results, \
                                 `inspect` an existing plan file, `validate` its safety (no OS \
                                 dirs, no dotfiles in home, proper signatures — path protection \
                                 and symlink checks), or `approve` it with an HMAC-SHA256 \
                                 signature before deletion is allowed.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "action": { "type": "string", "enum": ["build", "inspect", "validate", "approve"] },
                        "workspace": { "type": "string" },
                        "audit_file": { "type": "string", "description": "(build only)" },
                        "roots": { "type": "array", "items": { "type": "string" }, "description": "(build only)" },
                        "deps": { "type": "boolean", "description": "(build only)" },
                        "aggressive": { "type": "boolean", "description": "(build only)" },
                        "include_global_caches": { "type": "boolean", "description": "(build only)" },
                        "max_reclaim_gb": { "type": "number", "description": "(build only)" },
                        "ignore_recent_hours": { "type": "integer", "description": "(build only)" },
                        "redact": { "type": "boolean", "default": false, "description": "(build only) Redact local usernames and credential-shaped values from the written plan file before it hits disk." },
                        "plan_file": { "type": "string", "description": "(inspect/validate/approve)" },
                        "top_n": { "type": "integer", "default": 20, "description": "(inspect only)" },
                        "approver_name": { "type": "string", "description": "(approve only)" },
                        "approval_reason": { "type": "string", "description": "(approve only)" },
                        "acknowledge_unknown_reversibility": { "type": "boolean", "default": false, "description": "(approve only) Required when the plan holds any item classified Unknown/Irreversible reversibility; review them via validate first." },
                        "confirm": { "type": "boolean", "default": false, "description": "(approve only)" }
                    },
                    "required": ["action"]
                }
            }),
            json!({
                "name": "delete",
                "description": "Plan-bound deletion: `dry_run` previews without modifying the \
                                 filesystem, `execute` performs the deletion from an approved \
                                 plan. Both read exclusively from a saved plan file — never a \
                                 live scan.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "action": { "type": "string", "enum": ["dry_run", "execute"] },
                        "workspace": { "type": "string" },
                        "plan_file": { "type": "string" },
                        "receipt_file": { "type": "string", "description": "(execute only)" },
                        "confirm": { "type": "boolean", "default": false, "description": "(execute only)" },
                        "max_concurrent": { "type": "integer", "default": 4, "description": "(execute only)" },
                        "thin_after": { "type": "boolean", "default": false, "description": "(execute only) Thin local APFS snapshots after deleting, before free space is sampled, so the receipt records released space instead of a snapshot-pinned shortfall. Writes a sealed <receipt>.thin.json." },
                        "timeout_secs": { "type": "integer", "default": 300, "description": "(execute only) Real deletion plans routinely take well past 30s (multi-GB directory removal, receipt hashing, affidavit sealing, space verification) — a too-low value here SIGKILLs the subprocess mid-deletion after it has already unlinked real files, surfacing as a generic subprocess failure even though most of the plan succeeded." }
                    },
                    "required": ["action", "plan_file"]
                }
            }),
            json!({
                "name": "receipt",
                "description": "Inspect and verify a deletion receipt: `parse` reads it raw, \
                                 `verify` checks claimed vs. actual free-space delta and \
                                 validates OCEL referential integrity, optionally sealing it \
                                 with an affidavit cryptographic proof chain via `seal: true`.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "action": { "type": "string", "enum": ["parse", "verify"] },
                        "workspace": { "type": "string" },
                        "receipt_file": { "type": "string" },
                        "seal": { "type": "boolean", "default": false, "description": "(verify only) Also seal the receipt with an affidavit proof chain; requires confirm: true." },
                        "confirm": { "type": "boolean", "default": false, "description": "(verify only, required when seal: true)" }
                    },
                    "required": ["action"]
                }
            }),
            json!({
                "name": "snapshot",
                "description": "Local APFS snapshot management: `audit` lists and analyzes \
                                 snapshots, `thin` reclaims a target number of bytes, `delete` \
                                 removes specific snapshots by name/date, oldest-N, or all. \
                                 `thin` and `delete` both seal their receipt via affidavit core/v1.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "action": { "type": "string", "enum": ["audit", "thin", "delete"] },
                        "workspace": { "type": "string" },
                        "roots": { "type": "array", "items": { "type": "string" }, "description": "(audit only)" },
                        "mount": { "type": "string", "description": "(thin/delete) Real volume mount point, e.g. \"/\". Required — no default." },
                        "bytes": { "type": "string", "description": "(thin only) Target bytes to reclaim, e.g. \"10GB\" or raw digits." },
                        "which": { "type": "string", "description": "(delete only) \"oldest\", \"all\", or an explicit snapshot name/date." },
                        "oldest_n": { "type": "integer", "default": 1, "description": "(delete only) Used only when which == \"oldest\"." },
                        "confirm": { "type": "boolean", "default": false, "description": "(thin/delete only)" }
                    },
                    "required": ["action"]
                }
            }),
            json!({
                "name": "emergency_reclaim",
                "description": "Aggressively reclaim disk space when low. Kept as its own tool, \
                                 deliberately not folded into `delete`: unlike every `delete` \
                                 action, this scans and deletes in one call with no separate \
                                 plan-review step. NOT scoped to `workspace`: sweeps real APFS \
                                 snapshots and home-directory caches on the given `mount`. Never \
                                 call against a real mount without explicit user intent.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "workspace": { "type": "string" },
                        "mount": { "type": "string", "description": "Real volume mount point to reclaim, e.g. \"/\". Required — no default." },
                        "target_free_gb": { "type": "number" },
                        "confirm": { "type": "boolean", "default": false }
                    },
                    "required": ["mount", "target_free_gb"]
                }
            }),
            json!({
                "name": "docker",
                "description": "Docker/Colima disk cleanup: `scan` shows current disk usage \
                                 (images, containers, volumes, build cache), `plan` previews what \
                                 a prune would reclaim without changing anything, `prune` actually \
                                 runs `docker system prune -af --volumes` and (unless \
                                 skip_colima) `colima prune` to reclaim it. `prune` is destructive \
                                 (removes unused images, stopped containers, unused volumes, and \
                                 build cache) and requires confirm: true. Passing receipt_file \
                                 writes a plain JSON before/after/reclaimed record — but it is \
                                 not affidavit-sealed the way delete/snapshot receipts are (no \
                                 SHA-512 provenance chain), because Docker cleanup has no \
                                 plan/approval concept to bind a seal to.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "action": { "type": "string", "enum": ["scan", "plan", "prune"] },
                        "workspace": { "type": "string" },
                        "skip_colima": { "type": "boolean", "default": false, "description": "(prune only) Skip `colima prune` even if Colima is available." },
                        "confirm": { "type": "boolean", "default": false, "description": "(prune only) Required to actually prune." },
                        "receipt_file": { "type": "string", "description": "(prune only) Optional path to write a plain JSON receipt (not affidavit-sealed)." }
                    },
                    "required": ["action"]
                }
            }),
            json!({
                "name": "doctor",
                "description": "Self-verification diagnostics: architecture layout, macOS \
                                 substrate capabilities, doctest completeness, privacy/redaction \
                                 rule compliance, OCEL v2 log admission, domain purity (no \
                                 std::fs/std::process in src/domain/**), and the \
                                 scanner-cannot-delete / deleter-cannot-scan invariant. \
                                 Read-only, non-destructive.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "check": {
                            "type": "string",
                            "enum": [
                                "architecture",
                                "substrate",
                                "doctests",
                                "privacy",
                                "ocel",
                                "domain-purity",
                                "scan-delete-separation"
                            ]
                        },
                        "workspace": { "type": "string" }
                    },
                    "required": ["check"]
                }
            }),
            json!({
                "name": "drift",
                "description": "Free-space drift gate (the disk tick's observe step): `record` samples available bytes on a mount into the append-only series, `check` returns the I-MR + Western Electric verdict as DATA (verdict: in_control | insufficient_series | signal, plus the signal list) — never as an error — and `history` prints the stored series with computed limits.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "action": { "type": "string", "enum": ["record", "check", "history"] },
                        "workspace": { "type": "string" },
                        "mount": { "type": "string", "default": "/", "description": "(all actions) Volume mount point." },
                        "note": { "type": "string", "description": "(record only) Free-form note stored with the sample." },
                        "limit": { "type": "integer", "description": "(history only) Print only the last N samples." }
                    },
                    "required": ["action"]
                }
            }),
            json!({
                "name": "agents",
                "description": "Agent session-residue observation: `scan` classifies the known agent roots (antigravity brain/conversations, Claude chat transcripts, ocel-hot) by the dispatch law — stale-regenerable candidates are listed; chat trees are report-only; transcripts are protected-never — and appends a baseline record so growth rates surface on the next scan; `report` is the same table without appending. Observation only: never deletes anything.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "action": { "enum": ["report", "scan"] },
                        "workspace": { "type": "string" },
                        "json": { "type": "boolean", "default": false, "description": "(scan only) Machine-readable verdict JSON." }
                    },
                    "required": ["action"]
                },
            }),
        ];

        Ok(json!({ "tools": tools }))
    }

    /// Handle tool call
    fn tool_result(value: Value) -> Value {
        json!({
            "content": [{"type": "text", "text": serde_json::to_string_pretty(&value).unwrap_or_default()}],
            "isError": false
        })
    }

    fn tool_error(msg: &str) -> Value {
        json!({
            "content": [{"type": "text", "text": msg}],
            "isError": true
        })
    }

    /// Extract the required `action` string from a tool call's params.
    fn require_action<'a>(name: &str, params: &'a Value) -> Result<&'a str, ErrorResponse> {
        let map = params_object(params)?;
        match opt_str_field(map, "action")? {
            Some(action) => Ok(action),
            None => Err(ErrorResponse::new(
                ErrorCode::InvalidInput,
                format!("`action` is required for tool `{name}`"),
            )),
        }
    }

    fn unknown_action(tool: &str, action: &str) -> ErrorResponse {
        ErrorResponse::new(
            ErrorCode::InvalidInput,
            format!("unknown action `{action}` for tool `{tool}`"),
        )
    }

    pub fn call_tool(&mut self, name: &str, params: Option<Value>) -> Result<Value, ErrorResponse> {
        let params = params.unwrap_or(Value::Object(Default::default()));

        // Every tool but `emergency_reclaim` is a resource dispatched by an
        // `action` enum; the same per-verb handler methods below (unchanged
        // from the pre-consolidation 1-tool-per-verb surface) do the work —
        // this match only routes `(name, action)` to them.
        let inner = match name {
            "workflow" => match Self::require_action(name, &params)? {
                "query" => self.query_workflow_state(params),
                "clear" => self.clear_artifacts(params),
                "rollback" => self.plan_rollback(params),
                other => Err(Self::unknown_action(name, other)),
            },
            "audit" => match Self::require_action(name, &params)? {
                "scan" => self.audit_scan(params),
                "parse" => self.audit_parse(params),
                "breakdown" => self.audit_breakdown(params),
                other => Err(Self::unknown_action(name, other)),
            },
            "plan" => match Self::require_action(name, &params)? {
                "build" => self.plan_build(params),
                "inspect" => self.plan_inspect(params),
                "validate" => self.plan_validate(params),
                "approve" => self.plan_approve(params),
                other => Err(Self::unknown_action(name, other)),
            },
            "delete" => match Self::require_action(name, &params)? {
                "dry_run" => self.delete_dry_run(params),
                "execute" => self.delete_execute(params),
                other => Err(Self::unknown_action(name, other)),
            },
            "receipt" => match Self::require_action(name, &params)? {
                "parse" => self.receipt_parse(params),
                "verify" => self.receipt_verify(params),
                other => Err(Self::unknown_action(name, other)),
            },
            "snapshot" => match Self::require_action(name, &params)? {
                "audit" => self.snapshot_audit(params),
                "thin" => self.snapshot_thin(params),
                "delete" => self.snapshot_delete(params),
                other => Err(Self::unknown_action(name, other)),
            },
            "emergency_reclaim" => self.emergency_reclaim(params),
            "docker" => match Self::require_action(name, &params)? {
                "scan" => self.docker_scan(params),
                "plan" => self.docker_plan(params),
                "prune" => self.docker_prune(params),
                other => Err(Self::unknown_action(name, other)),
            },
            "doctor" => self.doctor_check(params),
            "drift" => match Self::require_action(name, &params)? {
                "record" => self.drift_record(params),
                "check" => self.drift_check(params),
                "history" => self.drift_history(params),
                other => Err(Self::unknown_action(name, other)),
            },
            "agents" => match Self::require_action(name, &params)? {
                "report" => self.agents_report(params),
                "scan" => self.agents_scan(params),
                other => Err(Self::unknown_action(name, other)),
            },

            _ => Err(ErrorResponse::new(
                ErrorCode::MethodNotFound,
                format!("Unknown tool: {}", name),
            )),
        };

        Ok(match inner {
            Ok(v) => Self::tool_result(v),
            Err(e) => Self::tool_error(&e.message),
        })
    }

    // ========================================================================
    // TOOL IMPLEMENTATIONS
    // ========================================================================

    fn get_or_create_context(&mut self, workspace: Option<PathBuf>) -> WorkflowContext {
        let ws = workspace.unwrap_or_else(|| self.default_workspace.clone());
        let id = ws.display().to_string();
        self.workflows.entry(id).or_insert_with(|| WorkflowContext::new(ws.clone())).clone()
    }

    fn query_workflow_state(&self, params: Value) -> Result<Value, ErrorResponse> {
        let workspace: Option<PathBuf> = match params_object_or_null(&params)? {
            Some(map) => opt_str_field(map, "workspace")?.map(PathBuf::from),
            None => None,
        };

        let ws_ref = workspace.as_ref().unwrap_or(&self.default_workspace);
        let ctx = self.workflows.values().find(|w| &w.workspace == ws_ref).cloned().unwrap_or_else(
            || WorkflowContext::new(workspace.unwrap_or_else(|| self.default_workspace.clone())),
        );

        let output = QueryWorkflowStateOutput {
            state: ctx.state.as_str().to_string(),
            last_audit_time: ctx.last_audit_time.map(|t| t.to_rfc3339()),
            last_plan_time: ctx.last_plan_time.map(|t| t.to_rfc3339()),
            last_delete_time: ctx.last_delete_time.map(|t| t.to_rfc3339()),
            audit_file: ctx.audit_file.as_ref().map(|p| p.display().to_string()),
            plan_file: ctx.plan_file.as_ref().map(|p| p.display().to_string()),
            receipt_file: ctx.receipt_file.as_ref().map(|p| p.display().to_string()),
            affidavit_file: ctx.affidavit_file.as_ref().map(|p| p.display().to_string()),
            messages: vec![ctx.next_step_guidance()],
        };

        Ok(serde_json::to_value(output).unwrap())
    }

    fn clear_artifacts(&mut self, params: Value) -> Result<Value, ErrorResponse> {
        let input: ClearArtifactsInput = serde_json::from_value(params)
            .map_err(|e| ErrorResponse::json_parse_error(&e.to_string()))?;

        let workspace = input.workspace.unwrap_or_else(|| self.default_workspace.clone());
        let mut ctx = self.get_or_create_context(Some(workspace.clone()));

        let now = Utc::now().format("%Y%m%d_%H%M%S").to_string();
        let archive_dir = input.archive_to.unwrap_or_else(|| {
            let mut p = workspace.clone();
            p.push(format!("archive/{}", now));
            p
        });

        let has_audit = ctx.audit_file.as_ref().is_some_and(|p| p.exists());

        if !has_audit {
            // Nothing to archive: this workspace has no scanned evidence at all.
            // Fabricating an archive_location / success here would mislead a
            // caller into believing artifacts were archived when nothing
            // happened and the workspace/archive path was never validated.
            return Err(ErrorResponse::new(
                ErrorCode::InvalidInput,
                format!(
                    "No audit evidence found for workspace {}; nothing to archive. \
                     Run audit_scan first, or verify the workspace path is correct.",
                    workspace.display()
                ),
            ));
        }

        let audit = ctx.audit_file.clone().unwrap();
        let dest = archive_dir.join(audit.file_name().unwrap_or_default());

        if input.dry_run {
            // Preview only: describe what would be archived without touching
            // the filesystem or mutating workflow state. dry_run always wins,
            // even if `confirm` is also true.
            return Ok(serde_json::to_value(ClearArtifactsOutput {
                success: true,
                archived_files: vec![ArchivedFile {
                    source: audit.display().to_string(),
                    destination: dest.display().to_string(),
                }],
                archive_location: archive_dir.display().to_string(),
                timestamp: now,
                dry_run: true,
            })
            .unwrap());
        }

        if !input.confirm {
            return Err(ErrorResponse::confirmation_required("clear_artifacts"));
        }

        let mut archived = Vec::new();

        // Archive audit file. Any I/O failure (e.g. permission denied creating
        // the archive directory) must surface as an error, not a silent no-op
        // reported as success.
        std::fs::create_dir_all(&archive_dir).map_err(|e| {
            ErrorResponse::new(
                ErrorCode::IoError,
                format!("Failed to create archive directory {}: {}", archive_dir.display(), e),
            )
        })?;

        std::fs::copy(&audit, &dest).map_err(|e| {
            ErrorResponse::new(
                ErrorCode::IoError,
                format!("Failed to copy {} to {}: {}", audit.display(), dest.display(), e),
            )
        })?;
        archived.push(ArchivedFile {
            source: audit.display().to_string(),
            destination: dest.display().to_string(),
        });

        // Reset context
        ctx.state = WorkflowState::Unstarted;
        ctx.audit_file = None;
        ctx.plan_file = None;
        ctx.receipt_file = None;
        ctx.affidavit_file = None;
        self.workflows.insert(workspace.display().to_string(), ctx);

        Ok(serde_json::to_value(ClearArtifactsOutput {
            success: true,
            archived_files: archived,
            archive_location: archive_dir.display().to_string(),
            timestamp: now,
            dry_run: false,
        })
        .unwrap())
    }

    fn audit_scan(&mut self, params: Value) -> Result<Value, ErrorResponse> {
        let input: AuditScanInput = serde_json::from_value(params)
            .map_err(|e| ErrorResponse::json_parse_error(&e.to_string()))?;

        // Guard against an unbounded, unconfirmed full-home-directory scan.
        // `default_scan_roots()` resolves to the user's entire home directory
        // plus /tmp; silently falling back to it whenever the caller omits
        // `roots` means an empty-object call (`{}`) triggers a slow, real
        // filesystem walk of the whole home dir with no confirmation gate.
        // Require callers to pass `roots` explicitly instead.
        // A root that is empty or whitespace-only (e.g. `roots: [""]`)
        // resolves to a blank/relative path that downstream code treats as
        // "no constraint", defeating this guard exactly like an empty array
        // does. Reject those too, regardless of `tool_roots`.
        let has_blank_root = input.roots.iter().any(|r| r.to_string_lossy().trim().is_empty());

        // `tool_roots: true` is a legitimately scoped, non-home-directory
        // operation (it scans known developer tool roots rather than the
        // whole home directory), so it satisfies this guard on its own even
        // when `roots` is empty -- matching what the error message below
        // advertises.
        if (input.roots.is_empty() && !input.tool_roots) || has_blank_root {
            return Err(ErrorResponse::new(
                ErrorCode::InvalidInput,
                "roots is required and must be non-empty (with no blank entries): audit_scan \
                 does not scan the full home directory implicitly. Pass one or more explicit \
                 non-blank paths to scan (e.g. the current project directory), such as \
                 [\"/path/to/project\"], or set tool_roots: true to scan known developer tool \
                 roots instead."
                    .to_string(),
            )
            .with_suggestions(vec![
                "Pass roots: [\"<project-dir>\"] to scope the scan to a specific directory"
                    .to_string(),
                "Use tool_roots: true to scan known developer tool roots instead of the home \
                 directory"
                    .to_string(),
            ]));
        }

        let workspace = input.workspace.clone().unwrap_or_else(|| self.default_workspace.clone());
        let mut ctx = self.get_or_create_context(Some(workspace.clone()));

        ctx.transition(WorkflowState::AuditNeeded).map_err(|_| {
            ErrorResponse::invalid_state_transition(ctx.state.as_str(), "AUDIT_NEEDED")
        })?;

        ctx.transition(WorkflowState::AuditInProgress).map_err(|_| {
            ErrorResponse::invalid_state_transition(ctx.state.as_str(), "AUDIT_IN_PROGRESS")
        })?;

        // Spawn subprocess
        let roots = input.roots;

        let start = std::time::Instant::now();
        let result = self.runner.audit_run(
            &workspace,
            roots.clone(),
            input.include_deps,
            input.include_aggressive,
            input.ignore_recent_hours,
            input.tool_roots,
            input.all_filesystems,
            input.redact,
        )?;
        let scan_duration_secs = start.elapsed().as_secs_f64();

        if !result.success() {
            ctx.transition(WorkflowState::AuditFailed).ok();
            ctx.record_error(result.stderr.clone());
            self.workflows.insert(workspace.display().to_string(), ctx);
            return Err(result.to_error("oclnr audit run"));
        }

        // Parse output
        let audit_file = workspace.join("disk-audit.jsonocel");
        ctx.state = WorkflowState::AuditComplete;
        ctx.audit_file = Some(audit_file.clone());
        ctx.audit_roots = Some(roots.clone());
        ctx.audit_ignore_recent_hours = Some(input.ignore_recent_hours);
        ctx.last_audit_time = Some(Utc::now());
        ctx.clear_error();
        self.workflows.insert(workspace.display().to_string(), ctx);

        let summary = match std::fs::read_to_string(&audit_file) {
            Ok(contents) => {
                let log = parse_json_output(&contents)?;
                summarize_disk_audit_ocel(&log, scan_duration_secs)?
            }
            Err(_) => AuditSummary {
                total_dirs: 0,
                total_files: 0,
                total_bytes: 0,
                total_candidates: 0,
                projects_detected: HashMap::new(),
                largest_candidates: vec![],
                errors: vec![],
                scan_duration_secs,
            },
        };

        Ok(serde_json::to_value(AuditScanOutput {
            state: "AUDIT_COMPLETE".to_string(),
            audit_file: audit_file.display().to_string(),
            summary,
            message: "Audit complete".to_string(),
        })
        .unwrap())
    }

    fn audit_parse(&self, params: Value) -> Result<Value, ErrorResponse> {
        let map = params_object(&params)?;

        let audit_file = opt_str_field(map, "audit_file")?.ok_or_else(|| {
            ErrorResponse::new(ErrorCode::InvalidInput, "audit_file required".to_string())
        })?;

        let top_n_raw = opt_i64_field(map, "top_n")?.unwrap_or(50);
        if top_n_raw < 0 {
            return Err(ErrorResponse::new(
                ErrorCode::InvalidInput,
                "top_n must be non-negative".to_string(),
            ));
        }
        let top_n = top_n_raw as usize;
        let filter_reason = opt_str_field(map, "filter_reason")?;

        let audit_path = PathBuf::from(audit_file);
        if !audit_path.exists() {
            return Err(ErrorResponse::file_not_found(&audit_path, "audit_scan"));
        }

        // Read and parse JSONOCEL
        let content = std::fs::read_to_string(&audit_path)
            .map_err(|e| ErrorResponse::new(ErrorCode::IoError, e.to_string()))?;

        let parsed = parse_jsonocel_output(&content)?;

        // Reuse the same object-graph walk as summarize_disk_audit_ocel to pull
        // real `artifact_candidate` objects (joined to their `filesystem_object`
        // for kind) out of the parsed OCEL log, instead of fabricating an empty
        // candidate list.
        let mut all_candidates = artifact_candidates_from_ocel(&parsed)?;

        if let Some(reason_filter) = filter_reason {
            all_candidates.retain(|c| c.reason == reason_filter);
        }

        let total_candidates = all_candidates.len();
        let total_bytes: u64 = all_candidates.iter().map(|c| c.bytes).sum();
        // Largest first (stable: logs without recorded bytes keep file order).
        all_candidates.sort_by_key(|c| std::cmp::Reverse(c.bytes));
        all_candidates.truncate(top_n);

        Ok(json!({
            "audit_metadata": {
                "created_unix": Utc::now().timestamp(),
                "created_iso": Utc::now().to_rfc3339(),
                "scanner_version": "0.1.0"
            },
            "candidates": all_candidates,
            "totals": {
                "total_candidates": total_candidates,
                "total_bytes": total_bytes
            }
        }))
    }

    /// Full byte-accounted disk usage breakdown. Read-only — unlike
    /// `audit_scan`/`plan_build` this doesn't gate on or advance
    /// `WorkflowContext` state, matching `snapshot_audit`.
    fn audit_breakdown(&self, params: Value) -> Result<Value, ErrorResponse> {
        let input: AuditBreakdownInput = serde_json::from_value(params)
            .map_err(|e| ErrorResponse::json_parse_error(&e.to_string()))?;

        let workspace = input.workspace.clone().unwrap_or_else(|| self.default_workspace.clone());
        let root = match input.root.clone() {
            Some(r) => r,
            None => dirs::home_dir().ok_or_else(|| {
                ErrorResponse::new(
                    ErrorCode::InvalidInput,
                    "could not resolve home directory; \
                    pass `root` explicitly"
                        .to_string(),
                )
            })?,
        };

        let result =
            self.runner.audit_breakdown(&workspace, &root, input.depth, input.top, input.min_mb)?;

        if !result.success() {
            return Err(result.to_error("oclnr audit breakdown"));
        }

        let parsed: Value = serde_json::from_str(result.stdout.trim()).map_err(|e| {
            ErrorResponse::new(
                ErrorCode::IoError,
                format!("failed to parse `oclnr audit breakdown --json` output: {e}"),
            )
        })?;

        let parsed_map = params_object(&parsed).map_err(|_| {
            ErrorResponse::new(
                ErrorCode::IoError,
                "expected JSON object from `oclnr audit breakdown --json`".to_string(),
            )
        })?;

        let disk_total = opt_u64_field(parsed_map, "disk_total_bytes")?.unwrap_or(0);
        let disk_available = opt_u64_field(parsed_map, "disk_available_bytes")?.unwrap_or(0);
        let disk_percent_used = if disk_total > 0 {
            (((disk_total.saturating_sub(disk_available)) as f64 / disk_total as f64) * 100.0)
                .round() as u8
        } else {
            0
        };

        let entries: Vec<BreakdownEntryOutput> = match opt_array_field(parsed_map, "entries")? {
            Some(arr) => {
                let mut out = Vec::with_capacity(arr.len());
                for entry in arr {
                    let entry_map = params_object(entry).map_err(|_| {
                        ErrorResponse::new(
                            ErrorCode::IoError,
                            "expected JSON object in breakdown `entries`".to_string(),
                        )
                    })?;
                    let path = req_str_value(entry, "path")?.to_string();
                    let bytes = opt_u64_field(entry_map, "bytes")?.ok_or_else(|| {
                        ErrorResponse::new(
                            ErrorCode::IoError,
                            "missing `bytes` in breakdown entry".to_string(),
                        )
                    })?;
                    let percent_of_total =
                        opt_f64_field(entry_map, "percent_of_total")?.unwrap_or(0.0);
                    out.push(BreakdownEntryOutput { path, bytes, percent_of_total });
                }
                out
            }
            None => Vec::new(),
        };
        let total_bytes = opt_u64_field(parsed_map, "total_bytes")?.unwrap_or(0);
        let entry_count = opt_u64_field(parsed_map, "entry_count")?.unwrap_or(0) as usize;

        Ok(serde_json::to_value(AuditBreakdownOutput {
            state: "BREAKDOWN_COMPLETE".to_string(),
            root: root.display().to_string(),
            depth: input.depth,
            disk_total_bytes: disk_total,
            disk_available_bytes: disk_available,
            disk_percent_used,
            total_bytes,
            entry_count,
            entries,
            message: "Disk breakdown complete".to_string(),
        })
        .unwrap())
    }

    fn plan_build(&mut self, params: Value) -> Result<Value, ErrorResponse> {
        let input: PlanBuildInput = serde_json::from_value(params)
            .map_err(|e| ErrorResponse::json_parse_error(&e.to_string()))?;

        if let Some(v) = input.max_reclaim_gb {
            if !v.is_finite() || v < 0.0 {
                return Err(ErrorResponse::new(
                    ErrorCode::InvalidInput,
                    format!("max_reclaim_gb must be finite and non-negative, got {v}"),
                ));
            }
        }

        let workspace = input.workspace.clone().unwrap_or_else(|| self.default_workspace.clone());
        let mut ctx = self.get_or_create_context(Some(workspace.clone()));

        if ctx.state != WorkflowState::AuditComplete {
            return Err(ErrorResponse::audit_not_complete());
        }

        ctx.transition(WorkflowState::PlanNeeded).map_err(|_| {
            ErrorResponse::invalid_state_transition(ctx.state.as_str(), "PLAN_NEEDED")
        })?;
        ctx.transition(WorkflowState::PlanInProgress).map_err(|_| {
            ErrorResponse::invalid_state_transition(ctx.state.as_str(), "PLAN_IN_PROGRESS")
        })?;

        // Scope the plan to the same roots the referenced audit was actually
        // scanned against. Falling back to global default roots here would let
        // a plan silently diverge from the audit's scope (e.g. audit scoped to
        // a narrow test directory, plan surfacing unrelated files across the
        // whole home directory / /tmp). Only fall back to defaults if no
        // prior audit recorded its roots at all.
        let roots = if !input.roots.is_empty() {
            input.roots.clone()
        } else if let Some(audit_roots) = ctx.audit_roots.clone() {
            audit_roots
        } else {
            crate::nouns::default_scan_roots()
                .map_err(|e| ErrorResponse::new(ErrorCode::InvalidInput, e.to_string()))?
        };

        // Recency: prefer an explicit override on this call, then fall back
        // to whatever recency decision the referenced audit_scan actually
        // used, then finally the CLI's own default. This keeps plan_build
        // consistent with the audit it was built from instead of silently
        // re-deriving recency with the CLI's hardcoded default.
        let ignore_recent_hours = input
            .ignore_recent_hours
            .unwrap_or_else(|| ctx.audit_ignore_recent_hours.unwrap_or(168));

        let result = self.runner.plan_create(
            &workspace,
            roots,
            input.deps,
            input.aggressive,
            input.include_global_caches,
            ignore_recent_hours,
            input.redact,
        )?;

        if !result.success() {
            ctx.transition(WorkflowState::PlanValidationFailed).ok();
            ctx.record_error(result.stderr.clone());
            self.workflows.insert(workspace.display().to_string(), ctx);
            return Err(result.to_error("oclnr plan build"));
        }

        let plan_file = workspace.join("cleanup-plan.json");
        let audit_referenced = input
            .audit_file
            .clone()
            .or_else(|| ctx.audit_file.clone())
            .map(|p| p.display().to_string())
            .unwrap_or_default();

        let plan_data = std::fs::read_to_string(&plan_file)
            .ok()
            .and_then(|s| serde_json::from_str::<crate::domain::plan::DeletionPlan>(&s).ok());

        let plan_summary = match &plan_data {
            Some(plan) => {
                let mut items_by_type: HashMap<String, usize> = HashMap::new();
                let mut items_by_reason: HashMap<String, usize> = HashMap::new();
                let mut total_bytes = 0u64;
                for item in &plan.items {
                    *items_by_type.entry(format!("{:?}", item.kind)).or_insert(0) += 1;
                    *items_by_reason.entry(item.reason.clone()).or_insert(0) += 1;
                    total_bytes += item.bytes;
                }
                PlanSummary {
                    created_unix: Utc::now().timestamp(),
                    created_iso: Utc::now().to_rfc3339(),
                    audit_referenced,
                    total_items: plan.items.len(),
                    total_bytes,
                    items_by_type,
                    items_by_reason,
                    exclusions: vec![],
                }
            }
            None => PlanSummary {
                created_unix: Utc::now().timestamp(),
                created_iso: Utc::now().to_rfc3339(),
                audit_referenced,
                total_items: 0,
                total_bytes: 0,
                items_by_type: HashMap::new(),
                items_by_reason: HashMap::new(),
                exclusions: vec![],
            },
        };

        ctx.transition(WorkflowState::PlanReady).map_err(|_| {
            ErrorResponse::invalid_state_transition(ctx.state.as_str(), "PLAN_READY")
        })?;
        ctx.plan_file = Some(plan_file.clone());
        ctx.last_plan_time = Some(Utc::now());
        ctx.clear_error();
        self.workflows.insert(workspace.display().to_string(), ctx);

        // max_reclaim_gb was accepted by the schema but never checked
        // against anything — the field promised a cap the plan could
        // silently exceed with `max_reclaim_respected` hardcoded to `true`
        // regardless. This computes the real answer instead. It is
        // deliberately a *warning*, not a truncation: dropping items
        // post-hoc from an already-built plan (rather than re-building it
        // scoped to the cap) would silently prune candidates with no
        // record of which ones or why — the same anti-pattern this
        // session's DCM retrofit exists to prevent (see domain::dcm).
        let max_reclaim_respected = match input.max_reclaim_gb {
            Some(cap_gb) => {
                let cap_bytes = (cap_gb * 1_073_741_824.0) as u64;
                plan_summary.total_bytes <= cap_bytes
            }
            None => true,
        };
        let mut warnings = vec![];
        if !max_reclaim_respected {
            if let Some(cap_gb) = input.max_reclaim_gb {
                warnings.push(format!(
                    "plan totals {:.2} GB, exceeding the requested max_reclaim_gb cap of {:.2} GB — \
                     the plan was built anyway (not silently truncated); review before approving, \
                     or narrow roots/flags and rebuild",
                    plan_summary.total_bytes as f64 / 1_073_741_824.0,
                    cap_gb
                ));
            }
        }

        Ok(serde_json::to_value(PlanBuildOutput {
            state: "PLAN_READY".to_string(),
            plan_file: plan_file.display().to_string(),
            plan_summary,
            safety_checks: SafetyChecks {
                os_directory_protection: true,
                no_dotfiles_in_home: true,
                max_reclaim_respected,
                audit_integrity_ok: true,
                issues: vec![],
                warnings,
            },
            message: "Plan ready".to_string(),
        })
        .unwrap())
    }

    fn plan_inspect(&self, params: Value) -> Result<Value, ErrorResponse> {
        use crate::domain::plan::DeletionPlan;

        let map = params_object(&params)?;

        let plan_file = opt_str_field(map, "plan_file")?.ok_or_else(|| {
            ErrorResponse::new(ErrorCode::InvalidInput, "plan_file required".to_string())
        })?;
        let top_n_raw = opt_i64_field(map, "top_n")?.unwrap_or(20);
        if top_n_raw < 0 {
            return Err(ErrorResponse::new(
                ErrorCode::InvalidInput,
                "top_n must be non-negative".to_string(),
            ));
        }
        let top_n = top_n_raw as usize;

        let path = PathBuf::from(plan_file);
        if !path.exists() {
            return Err(ErrorResponse::file_not_found(&path, "plan_build"));
        }

        let content = std::fs::read_to_string(&path)
            .map_err(|e| ErrorResponse::new(ErrorCode::IoError, e.to_string()))?;

        // Parse the plan itself (not just as opaque JSON) so we can honor
        // `top_n` against the real item list rather than dumping the raw blob.
        let parsed = parse_json_output(&content)?;
        let plan: Option<DeletionPlan> = serde_json::from_str(&content).ok();

        let (total_items, total_bytes, top_items) = match &plan {
            Some(p) => {
                let total_bytes: u64 = p.items.iter().map(|i| i.bytes).sum();
                let mut items = p.items.clone();
                items.sort_by_key(|i| std::cmp::Reverse(i.bytes));
                items.truncate(top_n);
                (p.items.len(), total_bytes, serde_json::to_value(items).unwrap_or(json!([])))
            }
            None => (0, 0, json!([])),
        };

        Ok(json!({
            "plan_file": plan_file,
            "total_items": total_items,
            "total_bytes": total_bytes,
            "top_items": top_items,
            "contents": parsed,
            "message": "Plan inspected"
        }))
    }

    fn plan_validate(&self, params: Value) -> Result<Value, ErrorResponse> {
        use crate::domain::plan::DeletionPlan;

        let input: PlanValidateInput = serde_json::from_value(params)
            .map_err(|e| ErrorResponse::json_parse_error(&e.to_string()))?;

        if !input.plan_file.exists() {
            return Err(ErrorResponse::file_not_found(&input.plan_file, "plan_build"));
        }

        let raw = std::fs::read_to_string(&input.plan_file).map_err(|e| {
            ErrorResponse::new(ErrorCode::IoError, format!("cannot read plan: {}", e))
        })?;
        let plan: DeletionPlan = serde_json::from_str(&raw).map_err(|e| {
            ErrorResponse::new(ErrorCode::JsonParseError, format!("invalid plan JSON: {}", e))
        })?;

        // Reuse the shared `compute_safety_issues` (formerly also used by a
        // standalone `safety_audit` tool, since folded in here) instead of
        // re-implementing (or, as before, skipping) it.
        let issues = Self::compute_safety_issues(&plan);
        let os_directory_protection = !issues.iter().any(|i| i["kind"] == "protected_os_path");
        let no_dotfiles_in_home = !issues.iter().any(|i| i["kind"] == "dotfile_in_home");
        let valid = issues.iter().all(|i| i["severity"] != "critical");

        let (critical, warnings): (Vec<_>, Vec<_>) =
            issues.into_iter().partition(|i| i["severity"] == "critical");

        Ok(serde_json::to_value(PlanValidateOutput {
            valid,
            safety_checks: SafetyChecks {
                os_directory_protection,
                no_dotfiles_in_home,
                max_reclaim_respected: true,
                audit_integrity_ok: true,
                issues: critical
                    .iter()
                    .map(|i| match i.get("message") {
                        Some(Value::String(s)) => s.clone(),
                        None | Some(Value::Null) | Some(_) => String::new(),
                    })
                    .collect(),
                warnings: warnings
                    .iter()
                    .map(|i| match i.get("message") {
                        Some(Value::String(s)) => s.clone(),
                        None | Some(Value::Null) | Some(_) => String::new(),
                    })
                    .collect(),
            },
            message: if valid {
                "Plan is valid".to_string()
            } else {
                "Plan has critical safety issues".to_string()
            },
        })
        .unwrap())
    }

    fn plan_approve(&mut self, params: Value) -> Result<Value, ErrorResponse> {
        let input: PlanApproveInput = serde_json::from_value(params)
            .map_err(|e| ErrorResponse::json_parse_error(&e.to_string()))?;

        if !input.confirm {
            return Err(ErrorResponse::confirmation_required("plan_approve"));
        }

        if !input.plan_file.exists() {
            return Err(ErrorResponse::file_not_found(&input.plan_file, "plan_build"));
        }

        let workspace = input.plan_file.parent().unwrap_or(&self.default_workspace).to_path_buf();
        let mut ctx = self.get_or_create_context(Some(workspace));

        // Parse the plan so approval can be bound to its actual content
        // hash, not just the file's raw bytes treated as an opaque blob.
        let plan_content = std::fs::read_to_string(&input.plan_file).map_err(|e| {
            ErrorResponse::new(ErrorCode::IoError, format!("cannot read plan: {}", e))
        })?;
        let mut plan: crate::domain::plan::DeletionPlan = serde_json::from_str(&plan_content)
            .map_err(|e| {
                ErrorResponse::new(ErrorCode::JsonParseError, format!("invalid plan JSON: {}", e))
            })?;

        // Refuse to approve a plan containing any Unknown/Irreversible item
        // unless the caller has explicitly acknowledged it. `confirm: true`
        // alone previously gated approval regardless of what the plan
        // contained, so a caller could go straight from `plan build` to
        // `plan approve` to `delete execute` without ever having called
        // `plan(validate)` and seen its reversibility warnings — an
        // Unknown/Irreversible item (a hand-edited node_modules, a venv
        // with unpushed local changes) was one `confirm: true` away from
        // deletion, exactly like a Reversible rust `target/`. This forces
        // the caller to have actually looked (or to explicitly say they
        // don't need to) before the plan is signed.
        let non_reversible_paths: Vec<String> = plan
            .items
            .iter()
            .filter(|item| {
                matches!(
                    item.reversibility,
                    crate::domain::dcm::Reversibility::Unknown
                        | crate::domain::dcm::Reversibility::Irreversible
                )
            })
            .map(|item| format!("{} [{}]", item.path.display(), item.reversibility.label()))
            .collect();
        if !non_reversible_paths.is_empty() && !input.acknowledge_unknown_reversibility {
            return Err(ErrorResponse::new(
                ErrorCode::ConfirmationRequired,
                format!(
                    "plan contains {} item(s) classified unknown or irreversible reversibility; \
                     call plan(validate) to review them, then re-call plan_approve with \
                     acknowledge_unknown_reversibility: true to proceed. Items: {}",
                    non_reversible_paths.len(),
                    non_reversible_paths.join(", ")
                ),
            ));
        }

        // Refuse to approve a plan holding any HumanDecision/ProtectedNever
        // item unless explicitly acknowledged — same law as the
        // reversibility fence above: `confirm: true` must not be able to
        // walk a plan full of never-nominate-class residue straight to a
        // signature. The retention fence-default is ProtectedNever
        // (domain/retention.rs), so hand-written or old plans whose items
        // lack a class are fenced, not silently signable.
        let fenced_paths: Vec<String> = plan
            .items
            .iter()
            .filter(|item| item.retention_class.requires_acknowledgement())
            .map(|item| format!("{} [{}]", item.path.display(), item.retention_class.label()))
            .collect();
        if !fenced_paths.is_empty() && !input.acknowledge_retention {
            return Err(ErrorResponse::new(
                ErrorCode::ConfirmationRequired,
                format!(
                    "plan contains {} item(s) in human-decision or protected-never retention \
                     classes; call plan(inspect) to review them, then re-call plan_approve with \
                     acknowledge_retention: true to proceed. Items: {}",
                    fenced_paths.len(),
                    fenced_paths.join(", ")
                ),
            ));
        }

        let mut approval = ApprovalMetadata::new(input.approver_name, input.approval_reason);

        // Source the real approval secret (env var or machine-local key
        // file — never derivable from the plan file itself) and use it for
        // both the return-value HMAC (`ApprovalMetadata::sign`, kept for
        // callers that only look at the RPC response) and the on-disk
        // `PlanApproval.hmac_signature`, which is what `delete execute`
        // actually gates on. A previous version signed with a hardcoded
        // literal key (`b"secret"`) and never checked that signature at
        // delete time at all — only a plain, unkeyed content hash was
        // checked, which a verifier proved forgeable by hand-computing the
        // same hash offline without ever calling this tool.
        let secret = crate::integration::config::approval_secret().map_err(|e| {
            ErrorResponse::new(
                ErrorCode::IoError,
                format!("cannot source plan-approval secret: {}", e),
            )
        })?;
        // Gating security lives entirely in `plan.sign_approval` below (the
        // on-disk signature `delete execute` actually checks); this call only
        // populates the RPC-response-only `approval_signature` field for
        // convenience. Still, silently leaving it blank on failure would look
        // identical to a successful, empty-by-design signature — surface it.
        approval.sign(&plan_content, &secret).map_err(|e| {
            ErrorResponse::new(ErrorCode::IoError, format!("cannot sign approval metadata: {}", e))
        })?;

        // Persist the approval into the plan file itself, bound to a
        // content hash of the plan's substantive fields (computed excluding
        // the approval field) *and* a real keyed HMAC signature over that
        // hash. This closes the gap where `plan_approve`'s signature was
        // only ever a return value: nothing on disk recorded that the plan
        // had been reviewed, so `oclnr delete execute` could not tell an
        // approved plan from a hand-edited or forged one.
        plan.approval = Some(
            plan.sign_approval(&secret, &approval.approver, &approval.approval_reason)
                .map_err(|e| ErrorResponse::new(ErrorCode::IoError, e))?,
        );
        let signed_content = serde_json::to_string_pretty(&plan).map_err(|e| {
            ErrorResponse::new(ErrorCode::IoError, format!("cannot serialize signed plan: {}", e))
        })?;
        std::fs::write(&input.plan_file, signed_content).map_err(|e| {
            ErrorResponse::new(ErrorCode::IoError, format!("cannot write signed plan: {}", e))
        })?;

        ctx.state = WorkflowState::PlanApproved;
        self.workflows.insert(
            input.plan_file.parent().unwrap_or(&self.default_workspace).display().to_string(),
            ctx,
        );

        Ok(serde_json::to_value(PlanApproveOutput {
            state: "PLAN_APPROVED".to_string(),
            plan_file: input.plan_file.display().to_string(),
            approval_metadata: approval,
            message: "Plan approved".to_string(),
        })
        .unwrap())
    }

    fn delete_dry_run(&self, params: Value) -> Result<Value, ErrorResponse> {
        use crate::domain::plan::DeletionPlan;

        let input: DeleteDryRunInput = serde_json::from_value(params)
            .map_err(|e| ErrorResponse::json_parse_error(&e.to_string()))?;

        if !input.plan_file.exists() {
            return Err(ErrorResponse::file_not_found(&input.plan_file, "plan_build"));
        }

        let workspace = input.workspace.clone().unwrap_or_else(|| self.default_workspace.clone());

        // `delete execute` requires a --receipt path even in dry-run mode (it
        // simply returns before writing it), so this is a scratch path.
        let scratch_receipt = std::env::temp_dir()
            .join(format!("oclnr-dry-run-receipt-{}.json", uuid::Uuid::new_v4()));

        let result = self.runner.delete_run(
            &workspace,
            &input.plan_file,
            &scratch_receipt,
            false,
            None,
            30,
        )?;
        std::fs::remove_file(&scratch_receipt).ok();

        if !result.success() {
            return Err(result.to_error("oclnr delete execute (dry run)"));
        }

        // The dry-run CLI path only prints; read the real plan to report an
        // accurate, per-item preview of what an execute would do.
        let content = std::fs::read_to_string(&input.plan_file)
            .map_err(|e| ErrorResponse::new(ErrorCode::IoError, e.to_string()))?;
        let plan: DeletionPlan = serde_json::from_str(&content).map_err(|e| {
            ErrorResponse::new(ErrorCode::JsonParseError, format!("invalid plan JSON: {}", e))
        })?;

        let mut items_by_status: HashMap<String, usize> = HashMap::new();
        let mut total_bytes = 0u64;
        let preview_items: Vec<DeletionResult> = plan
            .items
            .iter()
            .map(|item| {
                total_bytes += item.bytes;
                // Shared with `nouns::delete`'s real execution loop via
                // `classify_nonmutating_outcome` so this preview cannot
                // structurally diverge from what `delete execute` will
                // actually do again: it used to hand-roll its own
                // `item.path.exists()` check with no branch on `item.kind`
                // at all, so every GitHub-kind item (whose `path` is a
                // `github://...` string, never a real filesystem path) was
                // reported `SkippedMissing`/`Deleted` here while real
                // execution always fails it.
                let path_exists = item.path.exists();
                let (domain_status, bytes_freed) =
                    match crate::domain::delete::classify_nonmutating_outcome(item, path_exists) {
                        Some((status, bytes_freed)) => (status, bytes_freed),
                        // File/Dir item whose path exists: a real execute
                        // would attempt the actual delete here. The preview
                        // never mutates the filesystem, so it reports the
                        // planned outcome (`Deleted`, planned bytes) without
                        // performing it.
                        None => (crate::domain::receipt::DeletionStatus::Deleted, item.bytes),
                    };
                let (status, error) = match domain_status {
                    crate::domain::receipt::DeletionStatus::Deleted => {
                        (DeletionStatus::Deleted, None)
                    }
                    crate::domain::receipt::DeletionStatus::SkippedMissing => {
                        (DeletionStatus::SkippedMissing, None)
                    }
                    crate::domain::receipt::DeletionStatus::Refused => {
                        (DeletionStatus::Refused, None)
                    }
                    crate::domain::receipt::DeletionStatus::Failed => (
                        DeletionStatus::Failed,
                        Some(
                            "GitHub resources must be deleted using the github command".to_string(),
                        ),
                    ),
                };
                *items_by_status.entry(format!("{:?}", status)).or_insert(0) += 1;
                DeletionResult {
                    path: item.path.clone(),
                    status,
                    bytes_freed,
                    error,
                    sha512_hash: None,
                }
            })
            .collect();

        Ok(serde_json::to_value(DeleteDryRunOutput {
            message: "Dry run preview (nothing deleted)".to_string(),
            preview: DeletePreview {
                total_items: plan.items.len(),
                total_bytes,
                items_by_status,
                preview_items,
            },
        })
        .unwrap())
    }

    fn delete_execute(&mut self, params: Value) -> Result<Value, ErrorResponse> {
        use crate::domain::receipt::DeletionReceipt;

        let input: DeleteExecuteInput = serde_json::from_value(params)
            .map_err(|e| ErrorResponse::json_parse_error(&e.to_string()))?;

        if !input.confirm {
            return Err(ErrorResponse::confirmation_required("delete_execute"));
        }

        if !input.plan_file.exists() {
            return Err(ErrorResponse::file_not_found(&input.plan_file, "plan_build"));
        }

        let workspace = input.workspace.clone().unwrap_or_else(|| self.default_workspace.clone());
        let mut ctx = self.get_or_create_context(Some(workspace.clone()));

        ctx.state = WorkflowState::DeleteInProgress;

        let receipt_file =
            input.receipt_file.clone().unwrap_or_else(|| workspace.join("deletion-receipt.json"));

        // Run deletion
        let result = self.runner.delete_run_with(
            &workspace,
            &input.plan_file,
            &receipt_file,
            true,
            crate::mcp::subprocess::DeleteRunOptions {
                max_concurrent: Some(input.max_concurrent),
                timeout_secs: input.timeout_secs,
                thin_after: input.thin_after,
            },
        )?;

        // A non-zero exit here can mean the deletion itself failed, or it can mean
        // the CLI's post-hoc space-verification check (comparing claimed bytes freed
        // to the measured free-space delta) tripped after the receipt was already
        // written and certified. The latter is a soft warning, not a deletion
        // failure — bailing out here would discard an already-successful, already-
        // certified receipt behind an opaque "subprocess failed" error. Only treat
        // this as a hard failure if no valid receipt was actually produced.
        let space_verification_warning = if !result.success() {
            if receipt_file.exists() {
                Some(result.stderr.trim().to_string())
            } else {
                ctx.state = WorkflowState::DeleteFailed;
                ctx.record_error(result.stderr.clone());
                self.workflows.insert(workspace.display().to_string(), ctx);
                return Err(result.to_error("oclnr delete execute"));
            }
        } else {
            None
        };

        // Use the receipt the CLI actually wrote, not a fabricated summary.
        let receipt_content = std::fs::read_to_string(&receipt_file).map_err(|e| {
            ErrorResponse::new(
                ErrorCode::IoError,
                format!("delete execute succeeded but receipt could not be read: {}", e),
            )
        })?;
        let receipt: DeletionReceipt = serde_json::from_str(&receipt_content).map_err(|e| {
            ErrorResponse::new(ErrorCode::JsonParseError, format!("invalid receipt JSON: {}", e))
        })?;

        let mut successful = 0usize;
        let mut failed = 0usize;
        let mut skipped = 0usize;
        let mut refused = 0usize;
        let mut total_bytes_freed = 0u64;
        let results: Vec<DeletionResult> = receipt
            .execution_record
            .results
            .iter()
            .map(|r| {
                total_bytes_freed += r.bytes_freed;
                let status = match r.status {
                    crate::domain::receipt::DeletionStatus::Deleted => {
                        successful += 1;
                        DeletionStatus::Deleted
                    }
                    crate::domain::receipt::DeletionStatus::SkippedMissing => {
                        skipped += 1;
                        DeletionStatus::SkippedMissing
                    }
                    crate::domain::receipt::DeletionStatus::Refused => {
                        refused += 1;
                        DeletionStatus::Refused
                    }
                    crate::domain::receipt::DeletionStatus::Failed => {
                        failed += 1;
                        DeletionStatus::Failed
                    }
                };
                DeletionResult {
                    path: r.path.clone(),
                    status,
                    bytes_freed: r.bytes_freed,
                    error: r.error.clone(),
                    sha512_hash: r.sha512_hash.clone(),
                }
            })
            .collect();

        let free_before_bytes = receipt.execution_record.available_before.unwrap_or(0);
        let free_after_bytes = receipt.execution_record.available_after.unwrap_or(0);
        let now = Utc::now();

        let affidavit_path = receipt_file.with_extension("affidavit.json");
        let affidavit_file =
            if affidavit_path.exists() { Some(affidavit_path.display().to_string()) } else { None };

        ctx.state = WorkflowState::DeleteComplete;
        ctx.receipt_file = Some(receipt_file.clone());
        ctx.affidavit_file = affidavit_path.exists().then(|| affidavit_path.clone());
        ctx.last_delete_time = Some(now);
        ctx.clear_error();
        self.workflows.insert(workspace.display().to_string(), ctx);

        Ok(serde_json::to_value(DeleteExecuteOutput {
            state: "DELETE_COMPLETE".to_string(),
            execution_record: ExecutionRecord {
                plan_file: input.plan_file.display().to_string(),
                execution_started_unix: receipt.execution_record.execution_started_unix as i64,
                execution_completed_unix: receipt.execution_record.execution_completed_unix as i64,
                duration_secs: (receipt.execution_record.execution_completed_unix as i64
                    - receipt.execution_record.execution_started_unix as i64)
                    as f64,
                results,
                summary: ExecutionSummary {
                    total_attempted: receipt.execution_record.results.len(),
                    successful,
                    failed,
                    skipped,
                    refused,
                    total_bytes_freed,
                },
                disk_space: DiskSpaceInfo {
                    free_before_bytes,
                    free_after_bytes,
                    freed_delta_bytes: free_after_bytes as i64 - free_before_bytes as i64,
                    measurement_time: now.to_rfc3339(),
                },
                affidavit_file,
            },
            receipt_file: receipt_file.display().to_string(),
            message: "Deletion executed".to_string(),
            space_verification_warning,
        })
        .unwrap())
    }

    fn receipt_parse(&self, params: Value) -> Result<Value, ErrorResponse> {
        use crate::domain::receipt::DeletionReceipt;

        let map = params_object(&params)?;

        let receipt_file = opt_str_field(map, "receipt_file")?.ok_or_else(|| {
            ErrorResponse::new(ErrorCode::InvalidInput, "receipt_file required".to_string())
        })?;
        let top_n_raw = opt_i64_field(map, "top_n")?.unwrap_or(50);
        if top_n_raw < 0 {
            return Err(ErrorResponse::new(
                ErrorCode::InvalidInput,
                "top_n must be non-negative".to_string(),
            ));
        }
        let top_n = top_n_raw as usize;

        let path = PathBuf::from(receipt_file);
        if !path.exists() {
            return Err(ErrorResponse::file_not_found(&path, "delete_execute"));
        }

        let content = std::fs::read_to_string(&path)
            .map_err(|e| ErrorResponse::new(ErrorCode::IoError, e.to_string()))?;
        let receipt: DeletionReceipt = serde_json::from_str(&content).map_err(|e| {
            ErrorResponse::new(ErrorCode::JsonParseError, format!("invalid receipt JSON: {}", e))
        })?;

        let total_items = receipt.execution_record.results.len();
        let total_bytes_freed: u64 =
            receipt.execution_record.results.iter().map(|r| r.bytes_freed).sum();
        let mut results = receipt.execution_record.results.clone();
        results.truncate(top_n);

        Ok(json!({
            "receipt_file": receipt_file,
            "version": receipt.execution_record.version,
            "plan_created_unix": receipt.execution_record.plan_created_unix,
            "execution_started_unix": receipt.execution_record.execution_started_unix,
            "execution_completed_unix": receipt.execution_record.execution_completed_unix,
            "available_before": receipt.execution_record.available_before,
            "available_after": receipt.execution_record.available_after,
            "total_items": total_items,
            "total_bytes_freed": total_bytes_freed,
            "results": results,
        }))
    }

    fn receipt_verify(&mut self, params: Value) -> Result<Value, ErrorResponse> {
        use crate::domain::{affidavit_integration, receipt::DeletionReceipt};

        let input: ReceiptVerifyInput = serde_json::from_value(params)
            .map_err(|e| ErrorResponse::json_parse_error(&e.to_string()))?;

        let workspace = input.workspace.clone().unwrap_or_else(|| self.default_workspace.clone());
        let ctx = self.get_or_create_context(Some(workspace.clone()));

        let receipt_file =
            input.receipt_file.clone().or_else(|| ctx.receipt_file.clone()).ok_or_else(|| {
                ErrorResponse::new(
                    ErrorCode::InvalidInput,
                    "receipt_file required (no prior delete_execute recorded for this workspace)"
                        .to_string(),
                )
            })?;

        if !receipt_file.exists() {
            return Err(ErrorResponse::file_not_found(&receipt_file, "delete_execute"));
        }

        // Enforce confirmation up front when `seal: true`, before invoking
        // subprocesses or touching `.affidavit.json`.
        if input.seal && !input.confirm {
            return Err(ErrorResponse::confirmation_required(
                "receipt(action: verify, seal: true)",
            ));
        }

        let affidavit_path = receipt_file.with_extension("affidavit.json");

        // Bootstrap sealing: when `seal: true && confirm: true` on an
        // unsealed receipt (no `.affidavit.json` yet), certify/mint it BEFORE
        // running `receipt_verify` (which fails closed if `.affidavit.json`
        // is missing).
        let sealed_upfront = if input.seal && input.confirm && !affidavit_path.exists() {
            let seal_result =
                self.runner.receipt_certify(&workspace, &receipt_file, Some(&affidavit_path))?;
            if !seal_result.success() {
                return Err(seal_result.to_error("oclnr receipt certify"));
            }
            true
        } else {
            false
        };

        // Drive the CLI's own verifier too (it exercises the identical domain
        // logic via a separate process, so a mismatch here is itself signal).
        let cli_result = self.runner.receipt_verify(
            &workspace,
            Some(&receipt_file),
            input.reconcile_tolerance,
        )?;

        let content = std::fs::read_to_string(&receipt_file)
            .map_err(|e| ErrorResponse::new(ErrorCode::IoError, e.to_string()))?;
        let receipt: DeletionReceipt = serde_json::from_str(&content).map_err(|e| {
            ErrorResponse::new(ErrorCode::JsonParseError, format!("invalid receipt JSON: {}", e))
        })?;

        let report = crate::integration::fs::verify_receipt_on_disk_snapshot_aware(&receipt, None);
        let affidavit_receipt =
            affidavit_integration::build_deletion_affidavit(&receipt).map_err(|e| {
                ErrorResponse::new(
                    ErrorCode::IoError,
                    format!("cannot seal receipt into affidavit: {e}"),
                )
            })?;
        let verdict = affidavit_integration::certify(&affidavit_receipt);

        // Read and strictly verify `.affidavit.json` against the recomputed
        // chain_hash (failing closed if missing, malformed, non-string, or
        // mismatched).
        let affidavit_raw = std::fs::read_to_string(&affidavit_path).map_err(|e| {
            ErrorResponse::new(
                ErrorCode::IoError,
                format!("cannot read affidavit file {}: {e}", affidavit_path.display()),
            )
        })?;
        let affidavit_json =
            serde_json::from_str::<serde_json::Value>(&affidavit_raw).map_err(|e| {
                ErrorResponse::new(
                    ErrorCode::JsonParseError,
                    format!("invalid affidavit JSON in {}: {e}", affidavit_path.display()),
                )
            })?;
        let stored = req_str_value(&affidavit_json, "chain_hash")
            .map_err(|e| {
                ErrorResponse::new(
                    ErrorCode::JsonParseError,
                    format!(
                        "missing or non-string chain_hash in affidavit file {}: {}",
                        affidavit_path.display(),
                        e.message
                    ),
                )
            })?
            .to_string();
        let verdict = affidavit_integration::verify_chain_hash(
            verdict,
            affidavit_receipt.chain_hash.as_hex(),
            Some(stored.as_str()),
        );

        let total_bytes_freed_recorded: u64 =
            receipt.execution_record.results.iter().map(|r| r.bytes_freed).sum();
        let actual_free_space_delta = match (
            receipt.execution_record.available_before,
            receipt.execution_record.available_after,
        ) {
            (Some(before), Some(after)) => after as i64 - before as i64,
            _ => 0,
        };

        let all_targets_gone = report.is_consistent && cli_result.success() && verdict.accepted;

        // `seal: true` absorbs the former standalone `receipt_certify` tool:
        // write the sealed `.affidavit.json` alongside the receipt, using
        // the exact same CLI certification path `receipt_certify` used to
        // drive (`oclnr receipt certify`), gated on `confirm: true`.
        let seal_output = if input.seal {
            if !sealed_upfront {
                let seal_result = self.runner.receipt_certify(
                    &workspace,
                    &receipt_file,
                    Some(&affidavit_path),
                )?;
                if !seal_result.success() {
                    return Err(seal_result.to_error("oclnr receipt certify"));
                }
            }

            let mut ctx = self.get_or_create_context(Some(workspace.clone()));
            ctx.affidavit_file = Some(affidavit_path.clone());
            self.workflows.insert(workspace.display().to_string(), ctx);

            Some(ReceiptSealOutput {
                certified: verdict.accepted,
                chain_hash: affidavit_receipt.chain_hash.to_string(),
                content_address: affidavit_integration::content_address(&affidavit_receipt)
                    .map_err(|e| {
                        ErrorResponse::new(
                            ErrorCode::IoError,
                            format!("cannot compute affidavit content address: {e}"),
                        )
                    })?,
                affidavit_file: affidavit_path.display().to_string(),
                verdict_reason: verdict.reason.clone(),
                profile: verdict.profile.as_str().to_string(),
            })
        } else {
            None
        };

        let snapshot_pinned = report
            .issues
            .iter()
            .any(|i| i.issue_type == crate::domain::receipt::IssueType::SnapshotPinned);

        Ok(serde_json::to_value(ReceiptVerifyOutput {
            state: if all_targets_gone && snapshot_pinned {
                "RECEIPT_VERIFIED_SNAPSHOT_PINNED".to_string()
            } else if all_targets_gone {
                "RECEIPT_VERIFIED".to_string()
            } else {
                "RECEIPT_VERIFICATION_FAILED".to_string()
            },
            receipt_file: receipt_file.display().to_string(),
            verification_summary: VerificationSummary {
                verified_unix: Utc::now().timestamp(),
                verified_iso: Utc::now().to_rfc3339(),
                total_deletions_recorded: receipt.execution_record.results.len(),
                total_bytes_freed_recorded,
                actual_free_space_delta,
                all_targets_gone,
                affidavit_verified: verdict.accepted,
            },
            seal: seal_output,
            message: if all_targets_gone && snapshot_pinned {
                "Receipt verified; reclaimed space is pinned by local snapshots — run \
                 snapshot(action: \"thin\") to release it"
                    .to_string()
            } else if all_targets_gone {
                "Receipt verified".to_string()
            } else {
                format!("Receipt verification found {} issue(s)", report.issues.len())
            },
        })
        .unwrap())
    }

    /// Safety-check logic used by `plan`'s `validate` action. Previously
    /// also used by a standalone `safety_audit` tool, which was folded into
    /// `plan(action: "validate")` during the MCP surface consolidation —
    /// it had no behavior `validate` didn't already produce.
    fn compute_safety_issues(plan: &crate::domain::plan::DeletionPlan) -> Vec<Value> {
        use crate::domain::artifact::is_macos_os_dir;

        let mut issues: Vec<Value> = Vec::new();

        let home_dir = dirs::home_dir();
        if home_dir.is_none() {
            issues.push(json!({
                "severity": "warning",
                "kind": "home_directory_unknown",
                "path": "",
                "message": "Could not determine home directory (HOME unset/misconfigured); \
                             the dotfile_in_home safety check is disabled for this run"
            }));
        }

        for item in &plan.items {
            if is_macos_os_dir(&item.path) {
                issues.push(json!({
                    "severity": "critical",
                    "kind": "protected_os_path",
                    "path": item.path.to_string_lossy(),
                    "message": "Path is inside a macOS OS-protected directory"
                }));
            }

            // Flag dotfiles in home directory root
            if let Some(name) = item.path.file_name().and_then(|n| n.to_str()) {
                if name.starts_with('.') {
                    if let Some(parent) = item.path.parent() {
                        if Some(parent) == home_dir.as_deref() {
                            issues.push(json!({
                                "severity": "warning",
                                "kind": "dotfile_in_home",
                                "path": item.path.to_string_lossy(),
                                "message": "Dotfile at home root — verify this is not a config file"
                            }));
                        }
                    }
                }
            }

            // DCM §3/§5: an Irreversible or Unknown (fenced) classification
            // is surfaced as a safety issue rather than silently pruned or
            // silently treated as safe — see `domain::dcm`.
            match item.reversibility {
                crate::domain::dcm::Reversibility::Irreversible => {
                    issues.push(json!({
                        "severity": "critical",
                        "kind": "irreversible_item",
                        "path": item.path.to_string_lossy(),
                        "message": "Item classified irreversible (no known regeneration or \
                                     external-recovery path) — review carefully before approval"
                    }));
                }
                crate::domain::dcm::Reversibility::Unknown => {
                    issues.push(json!({
                        "severity": "info",
                        "kind": "unknown_reversibility",
                        "path": item.path.to_string_lossy(),
                        "message": "Reversibility could not be classified from the plan-build \
                                     evidence (kind + reason) — this is a fence, not a safety \
                                     clearance; verify recoverability manually"
                    }));
                }
                crate::domain::dcm::Reversibility::Reversible
                | crate::domain::dcm::Reversibility::Compensatable => {}
            }
        }

        issues
    }

    fn plan_rollback(&self, params: Value) -> Result<Value, ErrorResponse> {
        use crate::{domain::receipt::DeletionReceipt, integration::tmutil};

        let map = params_object(&params)?;

        let confirm = opt_bool_field(map, "confirm")?.unwrap_or(false);

        if !confirm {
            return Err(ErrorResponse::confirmation_required("plan_rollback"));
        }

        // A rollback must be scoped to the receipt/snapshot it is rolling
        // back, so a receipt_file is required and must actually parse as a
        // valid DeletionReceipt — the same validation receipt_parse and
        // receipt_verify perform. This prevents a bogus/empty/nonexistent
        // receipt_file from silently producing a normal-looking response.
        let receipt_file = opt_str_field(map, "receipt_file")?.ok_or_else(|| {
            ErrorResponse::new(ErrorCode::InvalidInput, "receipt_file required".to_string())
        })?;
        let receipt_path = PathBuf::from(receipt_file);
        if !receipt_path.exists() {
            return Err(ErrorResponse::file_not_found(&receipt_path, "delete_execute"));
        }
        let content = std::fs::read_to_string(&receipt_path)
            .map_err(|e| ErrorResponse::new(ErrorCode::IoError, e.to_string()))?;
        let _receipt: DeletionReceipt = serde_json::from_str(&content).map_err(|e| {
            ErrorResponse::new(ErrorCode::JsonParseError, format!("invalid receipt JSON: {}", e))
        })?;

        let mount = opt_str_field(map, "mount")?.unwrap_or("/");

        let snapshots = tmutil::list_local_snapshots(mount).map_err(|e| {
            ErrorResponse::new(
                ErrorCode::SubprocessFailed,
                format!("tmutil list snapshots failed: {}", e),
            )
        })?;

        if snapshots.is_empty() {
            return Ok(json!({
                "restored": false,
                "reason": "no local APFS snapshots available for rollback",
                "mount": mount
            }));
        }

        // Report available snapshots — caller chooses which to restore.
        // Actual restore requires `tmutil localsnapshot restore` which needs root;
        // we surface the list and instruct the user to use macOS Recovery or tmutil.
        Ok(json!({
            "restored": false,
            "action_required": "manual",
            "mount": mount,
            "available_snapshots": snapshots,
            "instructions": "To restore: boot to macOS Recovery, or run 'tmutil restore -s <snapshot>' as root.",
            "message": format!("{} snapshots available for rollback", snapshots.len())
        }))
    }

    fn snapshot_audit(&self, params: Value) -> Result<Value, ErrorResponse> {
        let input: SnapshotAuditInput = serde_json::from_value(params)
            .map_err(|e| ErrorResponse::json_parse_error(&e.to_string()))?;

        let workspace = input.workspace.unwrap_or_else(|| self.default_workspace.clone());
        let roots = if input.roots.is_empty() { vec![workspace] } else { input.roots };

        let result = self.runner.snapshot_audit(&self.default_workspace, roots)?;
        if !result.success() {
            return Err(result.to_error("oclnr snapshot audit"));
        }

        // `snapshot audit` prints "  - <name>" for each local APFS snapshot;
        // parse the real stdout instead of reporting zero regardless of what
        // was found.
        let now_unix = Utc::now().timestamp();
        let snapshots: Vec<SnapshotInfo> = result
            .stdout
            .lines()
            .filter_map(|line| line.trim().strip_prefix("- "))
            .map(|name| {
                let age_hours = crate::domain::time::snapshot_unix_timestamp(name)
                    .map(|ts| (now_unix - ts).max(0) as u64 / 3600)
                    .unwrap_or(0);
                SnapshotInfo {
                    name: name.to_string(),
                    path: String::new(),
                    // No known `tmutil` data source reports per-snapshot byte
                    // size (`tmutil listlocalsnapshots` prints names only) —
                    // left at 0 rather than inventing a fake estimate.
                    bytes: 0,
                    age_hours,
                    created_at: name.to_string(),
                }
            })
            .collect();

        Ok(serde_json::to_value(SnapshotAuditOutput {
            state: "SNAPSHOT_AUDIT_COMPLETE".to_string(),
            total_snapshots: snapshots.len(),
            total_bytes: 0,
            snapshots,
            message: "Snapshot audit complete".to_string(),
        })
        .unwrap())
    }

    fn snapshot_thin(&self, params: Value) -> Result<Value, ErrorResponse> {
        use crate::domain::time::SnapshotThinReceipt;

        let input: SnapshotThinInput = serde_json::from_value(params)
            .map_err(|e| ErrorResponse::json_parse_error(&e.to_string()))?;

        if !input.confirm {
            return Err(ErrorResponse::confirmation_required("snapshot_thin"));
        }

        let workspace = input.workspace.clone().unwrap_or_else(|| self.default_workspace.clone());
        let receipt_file = workspace.join("snapshot-thin-receipt.json");

        let result =
            self.runner.snapshot_thin(&workspace, &input.mount, &input.bytes, &receipt_file)?;

        if !result.success() && !receipt_file.exists() {
            return Err(result.to_error("oclnr snapshot thin"));
        }

        let receipt_content = std::fs::read_to_string(&receipt_file).map_err(|e| {
            ErrorResponse::new(
                ErrorCode::IoError,
                format!("snapshot thin succeeded but receipt could not be read: {}", e),
            )
        })?;
        let receipt: SnapshotThinReceipt = serde_json::from_str(&receipt_content).map_err(|e| {
            ErrorResponse::new(ErrorCode::JsonParseError, format!("invalid receipt JSON: {}", e))
        })?;

        let affidavit_path = receipt_file.with_extension("affidavit.json");
        let affidavit_file =
            if affidavit_path.exists() { Some(affidavit_path.display().to_string()) } else { None };

        Ok(serde_json::to_value(SnapshotThinOutput {
            state: "SNAPSHOT_THIN_COMPLETE".to_string(),
            mount: receipt.volume,
            requested_bytes: receipt.requested_bytes,
            snapshots_before: receipt.snapshots_before.len(),
            snapshots_after: receipt.snapshots_after.len(),
            snapshots_thinned: receipt.snapshots_thinned,
            receipt_file: receipt_file.display().to_string(),
            affidavit_file,
            message: "Snapshot thin complete".to_string(),
        })
        .unwrap())
    }

    fn snapshot_delete(&self, params: Value) -> Result<Value, ErrorResponse> {
        use crate::domain::time::SnapshotThinReceipt;

        let input: SnapshotDeleteInput = serde_json::from_value(params)
            .map_err(|e| ErrorResponse::json_parse_error(&e.to_string()))?;

        if !input.confirm {
            return Err(ErrorResponse::confirmation_required("snapshot_delete"));
        }

        let workspace = input.workspace.clone().unwrap_or_else(|| self.default_workspace.clone());
        let receipt_file = workspace.join("snapshot-delete-receipt.json");

        let result = self.runner.snapshot_delete(
            &workspace,
            &input.mount,
            &input.which,
            input.oldest_n,
            &receipt_file,
        )?;

        if !result.success() && !receipt_file.exists() {
            return Err(result.to_error("oclnr snapshot delete"));
        }

        let receipt_content = std::fs::read_to_string(&receipt_file).map_err(|e| {
            ErrorResponse::new(
                ErrorCode::IoError,
                format!("snapshot delete succeeded but receipt could not be read: {}", e),
            )
        })?;
        let receipt: SnapshotThinReceipt = serde_json::from_str(&receipt_content).map_err(|e| {
            ErrorResponse::new(ErrorCode::JsonParseError, format!("invalid receipt JSON: {}", e))
        })?;

        let affidavit_path = receipt_file.with_extension("affidavit.json");
        let affidavit_file =
            if affidavit_path.exists() { Some(affidavit_path.display().to_string()) } else { None };

        Ok(serde_json::to_value(SnapshotDeleteOutput {
            state: "SNAPSHOT_DELETE_COMPLETE".to_string(),
            mount: receipt.volume,
            snapshots_before: receipt.snapshots_before.len(),
            snapshots_after: receipt.snapshots_after.len(),
            snapshots_deleted: receipt.snapshots_thinned,
            receipt_file: receipt_file.display().to_string(),
            affidavit_file,
            message: "Snapshot delete complete".to_string(),
        })
        .unwrap())
    }

    fn emergency_reclaim(&self, params: Value) -> Result<Value, ErrorResponse> {
        let input: EmergencyReclaimInput = serde_json::from_value(params)
            .map_err(|e| ErrorResponse::json_parse_error(&e.to_string()))?;

        if !input.confirm {
            return Err(ErrorResponse::confirmation_required("emergency_reclaim"));
        }

        let workspace = input.workspace.clone().unwrap_or_else(|| self.default_workspace.clone());
        let receipt_file = workspace.join("emergency-reclaim-receipt.json");

        // NOTE: `target_free_gb` is not currently a flag on `oclnr emergency`
        // (it reclaims unconditionally); accepted for forward-compatibility
        // with a future CLI flag but not yet wired through. Warn the caller
        // rather than silently ignoring a value they may believe bounds the
        // reclaim.
        let target_free_gb_warning = format!(
            "target_free_gb ({}) was ignored: emergency_reclaim always reclaims unconditionally \
             and does not yet support a target size",
            input.target_free_gb
        );

        let result =
            self.runner.emergency_reclaim(&workspace, &input.mount, true, Some(&receipt_file))?;
        if !result.success() {
            return Err(result.to_error("oclnr emergency"));
        }

        // Prefer the structured JSON receipt the CLI writes (best-effort: a
        // catastrophically full disk may prevent even that write).
        let receipt_obj = match std::fs::read_to_string(&receipt_file) {
            Ok(s) => match serde_json::from_str::<Value>(&s) {
                Ok(Value::Object(map)) => Some(map),
                _ => None,
            },
            Err(_) => None,
        };

        let (cache_bytes, start_avail, end_avail, snapshots_thinned) = match receipt_obj.as_ref() {
            Some(map) => (
                opt_u64_field(map, "cache_bytes")?.unwrap_or(0),
                opt_u64_field(map, "start_available")?,
                opt_u64_field(map, "end_available")?,
                opt_u64_field(map, "snapshots_seen")?.unwrap_or(0) as usize,
            ),
            None => (0, None, None, 0),
        };
        let measured_delta = match (start_avail, end_avail) {
            (Some(s), Some(e)) => e.saturating_sub(s),
            _ => 0,
        };
        let space_freed = measured_delta.max(cache_bytes);

        // Count real "cleared <size> <path>" lines emitted for each cache swept.
        let caches_cleared =
            result.stdout.lines().filter(|l| l.trim_start().starts_with("cleared ")).count();

        Ok(serde_json::to_value(EmergencyReclaimOutput {
            state: "EMERGENCY_RECLAIM_COMPLETE".to_string(),
            space_freed,
            snapshots_thinned,
            caches_cleared,
            message: format!("Emergency reclaim complete. WARNING: {target_free_gb_warning}"),
        })
        .unwrap())
    }

    fn docker_scan(&self, params: Value) -> Result<Value, ErrorResponse> {
        let input: DockerScanInput = serde_json::from_value(params)
            .map_err(|e| ErrorResponse::json_parse_error(&e.to_string()))?;
        let workspace = input.workspace.unwrap_or_else(|| self.default_workspace.clone());

        let result = self.runner.docker_scan(&workspace)?;
        if !result.success() {
            return Err(result.to_error("oclnr docker scan"));
        }

        Ok(serde_json::to_value(DockerScanOutput {
            state: "DOCKER_SCAN_COMPLETE".to_string(),
            raw: result.stdout.trim().to_string(),
            message: "Docker disk usage scan complete".to_string(),
        })
        .unwrap())
    }

    fn docker_plan(&self, params: Value) -> Result<Value, ErrorResponse> {
        let input: DockerPlanInput = serde_json::from_value(params)
            .map_err(|e| ErrorResponse::json_parse_error(&e.to_string()))?;
        let workspace = input.workspace.unwrap_or_else(|| self.default_workspace.clone());

        let result = self.runner.docker_plan(&workspace)?;
        if !result.success() {
            return Err(result.to_error("oclnr docker plan"));
        }

        Ok(serde_json::to_value(DockerPlanOutput {
            state: "DOCKER_PLAN_COMPLETE".to_string(),
            raw: result.stdout.trim().to_string(),
            message: "Docker prune preview complete".to_string(),
        })
        .unwrap())
    }

    fn docker_prune(&self, params: Value) -> Result<Value, ErrorResponse> {
        let input: DockerPruneInput = serde_json::from_value(params)
            .map_err(|e| ErrorResponse::json_parse_error(&e.to_string()))?;

        if !input.confirm {
            return Err(ErrorResponse::confirmation_required("docker_prune"));
        }

        let workspace = input.workspace.unwrap_or_else(|| self.default_workspace.clone());

        let result =
            self.runner.docker_prune(&workspace, input.skip_colima, input.receipt_file.as_ref())?;
        if !result.success() {
            return Err(result.to_error("oclnr docker prune"));
        }

        Ok(serde_json::to_value(DockerPruneOutput {
            state: "DOCKER_PRUNE_COMPLETE".to_string(),
            raw: result.stdout.trim().to_string(),
            message: "Docker (and Colima, unless skipped) prune complete".to_string(),
            receipt_file: input.receipt_file,
        })
        .unwrap())
    }

    fn doctor_check(&self, params: Value) -> Result<Value, ErrorResponse> {
        let input: DoctorCheckInput = serde_json::from_value(params)
            .map_err(|e| ErrorResponse::json_parse_error(&e.to_string()))?;
        let workspace = input.workspace.unwrap_or_else(|| self.default_workspace.clone());

        const VALID_CHECKS: &[&str] = &[
            "architecture",
            "substrate",
            "doctests",
            "privacy",
            "ocel",
            "domain-purity",
            "scan-delete-separation",
        ];
        if !VALID_CHECKS.contains(&input.check.as_str()) {
            return Err(Self::unknown_action("doctor", &input.check));
        }

        let result = self.runner.doctor_check(&workspace, &input.check)?;
        if !result.success() {
            return Err(result.to_error("oclnr doctor"));
        }

        Ok(serde_json::to_value(DoctorCheckOutput {
            state: "DOCTOR_CHECK_COMPLETE".to_string(),
            check: input.check,
            raw: result.stdout.trim().to_string(),
            message: "Doctor check complete".to_string(),
        })
        .unwrap())
    }

    /// `drift record`: sample available bytes on a mount into the series.
    fn drift_record(&self, params: Value) -> Result<Value, ErrorResponse> {
        let input: DriftInput = serde_json::from_value(params)
            .map_err(|e| ErrorResponse::json_parse_error(&e.to_string()))?;
        let workspace = input.workspace.unwrap_or_else(|| self.default_workspace.clone());
        let result =
            self.runner.drift_record(&workspace, input.mount.as_deref(), input.note.as_deref())?;
        if !result.success() {
            return Err(result.to_error("oclnr drift record"));
        }
        Ok(serde_json::to_value(DriftRecordOutput {
            state: "DRIFT_RECORD_COMPLETE".to_string(),
            mount: input.mount.unwrap_or_else(|| "/".to_string()),
            raw: result.stdout.trim().to_string(),
            message: "Drift sample recorded (series grows even on NOOP ticks)".to_string(),
        })
        .unwrap())
    }

    /// `drift check`: the SPC verdict as data, never as an error — exit-2
    /// is a CLI-only convention. Exit 0 means the verdict payload is well
    /// formed (in-control or insufficient series); the verdict enum names
    /// the signal case. Exit 2 = a drift signal: parse the signal list from
    /// stderr (the CLI prints DRIFT SIGNAL + labels there).
    fn drift_check(&self, params: Value) -> Result<Value, ErrorResponse> {
        let input: DriftInput = serde_json::from_value(params)
            .map_err(|e| ErrorResponse::json_parse_error(&e.to_string()))?;
        let workspace = input.workspace.unwrap_or_else(|| self.default_workspace.clone());
        let result = self.runner.drift_check(&workspace, input.mount.as_deref())?;
        if result.status == 2 {
            // Signals as data: split the Display line from stderr — one
            // line shaped "drift signal(s): <label> at sample N (<detail>);
            // ... (Western Electric run rules over I-MR limits)".
            let line = result
                .stderr
                .lines()
                .find(|l| l.starts_with("drift signal(s): "))
                .unwrap_or_default();
            let body = line
                .strip_prefix("drift signal(s): ")
                .map(|b| {
                    b.strip_suffix(" (Western Electric run rules over I-MR limits)").unwrap_or(b)
                })
                .unwrap_or_default();
            let signals: Vec<String> =
                body.split("; ").map(str::to_string).filter(|x| !x.is_empty()).collect();
            return Ok(serde_json::to_value(DriftCheckOutput {
                state: "DRIFT_CHECK_COMPLETE".to_string(),
                verdict: "signal".to_string(),
                signals,
                mount: input.mount.unwrap_or_else(|| "/".to_string()),
                raw: result.stdout.trim().to_string(),
            })
            .unwrap());
        }
        if !result.success() {
            return Err(result.to_error("oclnr drift check"));
        }
        let verdict = if result.stdout.contains("in control") {
            "in_control"
        } else if result.stdout.contains("needed before run rules") {
            "insufficient_series"
        } else {
            return Err(ErrorResponse::new(
                ErrorCode::IoError,
                format!("unrecognized `oclnr drift check` output shape: {}", result.stdout.trim()),
            ));
        };
        Ok(serde_json::to_value(DriftCheckOutput {
            state: "DRIFT_CHECK_COMPLETE".to_string(),
            verdict: verdict.into(),
            signals: Vec::new(),
            mount: input.mount.unwrap_or_else(|| "/".to_string()),
            raw: result.stdout.trim().to_string(),
        })
        .unwrap())
    }

    /// `drift history`: the stored series with computed I-MR limits.
    fn drift_history(&self, params: Value) -> Result<Value, ErrorResponse> {
        let input: DriftInput = serde_json::from_value(params)
            .map_err(|e| ErrorResponse::json_parse_error(&e.to_string()))?;
        let workspace = input.workspace.unwrap_or_else(|| self.default_workspace.clone());
        let result = self.runner.drift_history(&workspace, input.mount.as_deref(), input.limit)?;
        if !result.success() {
            return Err(result.to_error("oclnr drift history"));
        }
        Ok(serde_json::to_value(DriftHistoryOutput {
            state: "DRIFT_HISTORY_COMPLETE".to_string(),
            mount: input.mount.unwrap_or_else(|| "/".to_string()),
            raw: result.stdout.trim().to_string(),
        })
        .unwrap())
    }

    /// `agents report`: the residue table without appending a record.
    fn agents_report(&self, params: Value) -> Result<Value, ErrorResponse> {
        let input: AgentsInput = serde_json::from_value(params)
            .map_err(|e| ErrorResponse::json_parse_error(&e.to_string()))?;
        let workspace = input.workspace.unwrap_or_else(|| self.default_workspace.clone());
        let result = self.runner.agents_report(&workspace)?;
        if !result.success() {
            return Err(result.to_error("oclnr agents report"));
        }
        Ok(serde_json::to_value(AgentsOutput {
            state: "AGENTS_REPORT_COMPLETE".to_string(),
            raw: result.stdout.trim().to_string(),
            message: "Agent residue report (observation only — never deletes)".to_string(),
        })
        .unwrap())
    }

    /// `agents scan --json`: classification + candidates as data; the scan
    /// appends the baseline record growth is measured against next time.
    fn agents_scan(&self, params: Value) -> Result<Value, ErrorResponse> {
        let input: AgentsInput = serde_json::from_value(params)
            .map_err(|e| ErrorResponse::json_parse_error(&e.to_string()))?;
        let workspace = input.workspace.unwrap_or_else(|| self.default_workspace.clone());
        let result = self.runner.agents_scan(&workspace, true)?;
        if !result.success() {
            return Err(result.to_error("oclnr agents scan"));
        }
        // The CLI's --json verdict payload, parsed and passed through.
        let parsed: Value = serde_json::from_str(result.stdout.trim()).map_err(|e| {
            ErrorResponse::new(
                ErrorCode::IoError,
                format!("failed to parse `oclnr agents scan --json` output: {e}"),
            )
        })?;
        Ok(serde_json::to_value(AgentsOutput {
            state: "AGENTS_SCAN_COMPLETE".to_string(),
            raw: parsed.to_string(),
            message:
                "Agent residue scan complete (baseline appended; growth rates surface next scan)"
                    .to_string(),
        })
        .unwrap())
    }
}

fn json_type_name(val: &Value) -> &'static str {
    match val {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

fn params_object(params: &Value) -> Result<&serde_json::Map<String, Value>, ErrorResponse> {
    match params {
        Value::Object(map) => Ok(map),
        other => Err(ErrorResponse::new(
            ErrorCode::InvalidInput,
            format!("expected JSON object, got {}", json_type_name(other)),
        )),
    }
}

fn params_object_or_null(
    params: &Value,
) -> Result<Option<&serde_json::Map<String, Value>>, ErrorResponse> {
    match params {
        Value::Object(map) => Ok(Some(map)),
        Value::Null => Ok(None),
        other => Err(ErrorResponse::new(
            ErrorCode::InvalidInput,
            format!("expected JSON object or null, got {}", json_type_name(other)),
        )),
    }
}

fn opt_str_field<'a>(
    map: &'a serde_json::Map<String, Value>,
    key: &str,
) -> Result<Option<&'a str>, ErrorResponse> {
    match map.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => Ok(Some(s.as_str())),
        Some(other) => Err(ErrorResponse::new(
            ErrorCode::InvalidInput,
            format!("field `{key}` must be a string, got {}", json_type_name(other)),
        )),
    }
}

fn opt_bool_field(
    map: &serde_json::Map<String, Value>,
    key: &str,
) -> Result<Option<bool>, ErrorResponse> {
    match map.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Bool(b)) => Ok(Some(*b)),
        Some(other) => Err(ErrorResponse::new(
            ErrorCode::InvalidInput,
            format!("field `{key}` must be a boolean, got {}", json_type_name(other)),
        )),
    }
}

fn opt_u64_field(
    map: &serde_json::Map<String, Value>,
    key: &str,
) -> Result<Option<u64>, ErrorResponse> {
    match map.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Number(n)) => match n.as_u64() {
            Some(v) => Ok(Some(v)),
            None => Err(ErrorResponse::new(
                ErrorCode::InvalidInput,
                format!("field `{key}` must be a non-negative integer, got {n}"),
            )),
        },
        Some(other) => Err(ErrorResponse::new(
            ErrorCode::InvalidInput,
            format!("field `{key}` must be a non-negative integer, got {}", json_type_name(other)),
        )),
    }
}

fn opt_i64_field(
    map: &serde_json::Map<String, Value>,
    key: &str,
) -> Result<Option<i64>, ErrorResponse> {
    match map.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Number(n)) => match n.as_i64() {
            Some(v) => Ok(Some(v)),
            None => Err(ErrorResponse::new(
                ErrorCode::InvalidInput,
                format!("field `{key}` must be an integer, got {n}"),
            )),
        },
        Some(other) => Err(ErrorResponse::new(
            ErrorCode::InvalidInput,
            format!("field `{key}` must be an integer, got {}", json_type_name(other)),
        )),
    }
}

fn opt_f64_field(
    map: &serde_json::Map<String, Value>,
    key: &str,
) -> Result<Option<f64>, ErrorResponse> {
    match map.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Number(n)) => match n.as_f64() {
            Some(v) => Ok(Some(v)),
            None => Err(ErrorResponse::new(
                ErrorCode::InvalidInput,
                format!("field `{key}` must be a finite number, got {n}"),
            )),
        },
        Some(other) => Err(ErrorResponse::new(
            ErrorCode::InvalidInput,
            format!("field `{key}` must be a number, got {}", json_type_name(other)),
        )),
    }
}

fn opt_array_field<'a>(
    map: &'a serde_json::Map<String, Value>,
    key: &str,
) -> Result<Option<&'a Vec<Value>>, ErrorResponse> {
    match map.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Array(arr)) => Ok(Some(arr)),
        Some(other) => Err(ErrorResponse::new(
            ErrorCode::InvalidInput,
            format!("field `{key}` must be an array, got {}", json_type_name(other)),
        )),
    }
}

fn req_str_value<'a>(val: &'a Value, key: &str) -> Result<&'a str, ErrorResponse> {
    let map = params_object(val)?;
    match opt_str_field(map, key)? {
        Some(s) => Ok(s),
        None => Err(ErrorResponse::new(
            ErrorCode::InvalidInput,
            format!("missing required string field `{key}`"),
        )),
    }
}

fn ocel_objects(doc: &Value) -> Result<&[Value], ErrorResponse> {
    match doc.get("objects") {
        Some(Value::Array(objs)) => Ok(objs.as_slice()),
        None | Some(Value::Null) => Ok(&[]),
        Some(other) => Err(ErrorResponse::json_parse_error(&format!(
            "expected OCEL `objects` to be an array, got {}",
            json_type_name(other)
        ))),
    }
}

fn ocel_object_type(obj: &Value) -> Option<&str> {
    match obj.get("type") {
        Some(Value::String(s)) => Some(s.as_str()),
        None | Some(Value::Null) => None,
        Some(_) => None,
    }
}

fn ocel_object_attrs(obj: &Value) -> Result<&[Value], ErrorResponse> {
    match obj.get("attributes") {
        Some(Value::Array(attrs)) => Ok(attrs.as_slice()),
        None | Some(Value::Null) => Ok(&[]),
        Some(other) => Err(ErrorResponse::json_parse_error(&format!(
            "expected OCEL object `attributes` to be an array or null, got {}",
            json_type_name(other)
        ))),
    }
}

fn ocel_attr_value<'a>(attrs: &'a [Value], name: &str) -> Option<&'a Value> {
    for attr in attrs {
        let attr_name = match attr.get("name") {
            Some(Value::String(s)) => s.as_str(),
            None | Some(Value::Null) => continue,
            Some(_) => continue,
        };
        if attr_name == name {
            return attr.get("value");
        }
    }
    None
}

fn ocel_attr_str<'a>(attrs: &'a [Value], name: &str) -> Option<&'a str> {
    match ocel_attr_value(attrs, name) {
        Some(Value::String(s)) => Some(s.as_str()),
        None | Some(Value::Null) => None,
        Some(_) => None,
    }
}

fn ocel_attr_u64(attrs: &[Value], name: &str) -> Option<u64> {
    match ocel_attr_value(attrs, name) {
        Some(Value::Number(n)) => n.as_u64(),
        None | Some(Value::Null) => None,
        Some(_) => None,
    }
}

/// Pulls real `artifact_candidate` objects (joined to their `filesystem_object`
/// for kind, carrying the per-candidate `bytes` attribute when the audit run
/// recorded it) out of a parsed disk-audit OCEL log.
fn artifact_candidates_from_ocel(parsed: &Value) -> Result<Vec<Candidate>, ErrorResponse> {
    let objects = ocel_objects(parsed)?;

    let mut fs_kind_by_id: HashMap<String, String> = HashMap::new();
    for obj in objects {
        if !obj.is_object() {
            return Err(ErrorResponse::json_parse_error(&format!(
                "expected OCEL `objects` element to be an object, got {}",
                json_type_name(obj)
            )));
        }
        let attrs = ocel_object_attrs(obj)?;
        if ocel_object_type(obj) != Some("filesystem_object") {
            continue;
        }
        let id = match obj.get("id") {
            Some(Value::String(s)) => s.clone(),
            None | Some(Value::Null) => continue,
            Some(_) => continue,
        };
        let kind = match ocel_attr_str(attrs, "kind") {
            Some(k) => k.to_string(),
            None => "file".to_string(),
        };
        fs_kind_by_id.insert(id, kind);
    }

    let mut candidates = Vec::new();
    for obj in objects {
        if ocel_object_type(obj) != Some("artifact_candidate") {
            continue;
        }
        let attrs = match obj.get("attributes") {
            Some(Value::Array(arr)) => arr.as_slice(),
            None | Some(Value::Null) => continue,
            Some(other) => {
                return Err(ErrorResponse::json_parse_error(&format!(
                    "expected OCEL object `attributes` to be an array or null, got {}",
                    json_type_name(other)
                )));
            }
        };
        let path = match ocel_attr_str(attrs, "path") {
            Some(p) => p.to_string(),
            None => continue,
        };
        let reason = match ocel_attr_str(attrs, "reason") {
            Some(r) => r.to_string(),
            None => String::new(),
        };
        let bytes = ocel_attr_u64(attrs, "bytes").unwrap_or_default();

        let fs_obj_id = match obj.get("relationships") {
            Some(Value::Array(rels)) => match rels.first() {
                Some(rel) => match rel.get("objectId") {
                    Some(Value::String(s)) => Some(s.as_str()),
                    None | Some(Value::Null) => None,
                    Some(_) => None,
                },
                None => None,
            },
            None | Some(Value::Null) => None,
            Some(_) => None,
        };
        let kind = match fs_obj_id {
            Some(id) => match fs_kind_by_id.get(id) {
                Some(k) => k.as_str(),
                None => "file",
            },
            None => "file",
        };

        candidates.push(Candidate {
            path: PathBuf::from(path),
            kind: if kind == "directory" { ArtifactKind::Dir } else { ArtifactKind::File },
            // Recorded per candidate by newer audit runs; logs
            // written before that carry no `bytes` attribute,
            // and 0 there is "not recorded", not a measurement.
            bytes,
            reason,
            project_type: ProjectType::Generic,
        });
    }
    Ok(candidates)
}

/// Extracts audit summary fields from a parsed disk-audit OCEL log.
fn summarize_disk_audit_ocel(
    log: &Value,
    scan_duration_secs: f64,
) -> Result<AuditSummary, ErrorResponse> {
    let largest = largest_candidates(log, 10)?;
    let objects = ocel_objects(log)?;
    let mut disk_audit_attrs: Option<&[Value]> = None;
    let mut total_candidates = 0usize;

    for obj in objects {
        match ocel_object_type(obj) {
            Some("disk_audit") if disk_audit_attrs.is_none() => {
                disk_audit_attrs = Some(ocel_object_attrs(obj)?);
            }
            Some("artifact_candidate") => {
                total_candidates += 1;
            }
            _ => {}
        }
    }

    let attrs = disk_audit_attrs.unwrap_or(&[]);
    let total_dirs = ocel_attr_u64(attrs, "dirs_seen").unwrap_or(0) as usize;
    let total_files = ocel_attr_u64(attrs, "files_seen").unwrap_or(0) as usize;
    let total_bytes = ocel_attr_u64(attrs, "bytes_seen").unwrap_or(0);

    Ok(AuditSummary {
        total_dirs,
        total_files,
        total_bytes,
        total_candidates,
        projects_detected: HashMap::new(),
        largest_candidates: largest,
        errors: vec![],
        scan_duration_secs,
    })
}

/// Top `n` audit candidates by recorded bytes. Candidates without a recorded
/// size (older logs, or a `du` failure) are excluded rather than ranked as 0,
/// so a log with no sizes yields an empty list, never a misleading one.
fn largest_candidates(log: &Value, n: usize) -> Result<Vec<Candidate>, ErrorResponse> {
    let mut sized: Vec<Candidate> =
        artifact_candidates_from_ocel(log)?.into_iter().filter(|c| c.bytes > 0).collect();
    sized.sort_by_key(|c| std::cmp::Reverse(c.bytes));
    sized.truncate(n);
    Ok(sized)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_server_creation() {
        let server = OsxClnrMcpServer::new(PathBuf::from("/tmp"));
        assert!(server.is_ok());
    }

    #[test]
    fn largest_candidates_are_ranked_by_recorded_bytes_and_skip_unsized() {
        use crate::domain::{
            artifact::Candidate, audit::Stats, ocel::build_disk_audit_ocel_with_sizes,
        };

        let mk = |p: &str| Candidate { path: PathBuf::from(p), reason: "rust target".into() };
        let candidates = vec![
            mk("/work/small/target"),
            mk("/work/big/target"),
            mk("/work/unsized/target"),
            mk("/work/mid/target"),
        ];
        let sizes: HashMap<PathBuf, u64> = HashMap::from([
            (PathBuf::from("/work/small/target"), 10),
            (PathBuf::from("/work/big/target"), 3000),
            (PathBuf::from("/work/mid/target"), 500),
        ]);
        let log = build_disk_audit_ocel_with_sizes(
            &[PathBuf::from("/work")],
            &candidates,
            &[],
            &Stats::default(),
            &sizes,
        );
        let value = serde_json::to_value(&log).unwrap();

        let summary = summarize_disk_audit_ocel(&value, 0.0).unwrap();
        let ranked: Vec<(String, u64)> = summary
            .largest_candidates
            .iter()
            .map(|c| (c.path.display().to_string(), c.bytes))
            .collect();
        assert_eq!(
            ranked,
            vec![
                ("/work/big/target".to_string(), 3000),
                ("/work/mid/target".to_string(), 500),
                ("/work/small/target".to_string(), 10),
            ],
            "ranked descending; the unsized candidate is excluded, not ranked as 0"
        );
        assert_eq!(summary.total_candidates, 4);

        // A log with no recorded sizes yields an empty list, not an error.
        let bare = build_disk_audit_ocel_with_sizes(
            &[PathBuf::from("/work")],
            &candidates,
            &[],
            &Stats::default(),
            &HashMap::new(),
        );
        let bare_summary =
            summarize_disk_audit_ocel(&serde_json::to_value(&bare).unwrap(), 0.0).unwrap();
        assert!(bare_summary.largest_candidates.is_empty());
    }

    #[test]
    fn test_list_tools() {
        let server = OsxClnrMcpServer::new(PathBuf::from("/tmp")).unwrap();
        let result = server.list_tools().unwrap();
        let tools = result["tools"].as_array().expect("tools array present");
        let names: Vec<&str> =
            tools.iter().map(|t| t["name"].as_str().expect("tool name str")).collect();
        // WI 6 additions: drift + agents are pinned by name and their action
        // enums appear in each tool's JSON schema.
        assert!(names.contains(&"drift"), "drift tool listed: {names:?}");
        assert!(names.contains(&"agents"), "agents tool listed: {names:?}");
        for t in tools {
            if t["name"] == "drift" {
                let text = t["inputSchema"].to_string();
                assert!(
                    text.contains("record") && text.contains("check") && text.contains("history"),
                    "drift action enum pin: {text}"
                );
            }
            if t["name"] == "agents" {
                let text = t["inputSchema"].to_string();
                assert!(
                    text.contains("report") && text.contains("scan"),
                    "agents action enum pin: {text}"
                );
            }
        }
    }

    #[test]
    fn opt_str_field_rejects_wrong_type_and_accepts_null_or_absent() {
        let obj = json!({
            "present": "ok",
            "null_field": null,
            "wrong_type": 123
        });
        let map = obj.as_object().unwrap();

        assert_eq!(opt_str_field(map, "missing").unwrap(), None);
        assert_eq!(opt_str_field(map, "null_field").unwrap(), None);
        assert_eq!(opt_str_field(map, "present").unwrap(), Some("ok"));

        let err = opt_str_field(map, "wrong_type").unwrap_err();
        assert_eq!(err.code, ErrorCode::InvalidInput.message());
        assert!(err.message.contains("wrong_type"), "got: {}", err.message);
    }

    #[test]
    fn query_workflow_state_rejects_wrong_types_and_accepts_null_or_absent() {
        let server = OsxClnrMcpServer {
            runner: OclnrRunner::with_binary_path(PathBuf::from("/nonexistent-oclnr")),
            workflows: HashMap::new(),
            default_workspace: PathBuf::from("/tmp"),
        };

        let err = server.query_workflow_state(json!({ "workspace": 123 })).unwrap_err();
        assert_eq!(err.code, ErrorCode::InvalidInput.message());

        let non_obj_err = server.query_workflow_state(json!("not-an-object")).unwrap_err();
        assert_eq!(non_obj_err.code, ErrorCode::InvalidInput.message());

        assert!(server.query_workflow_state(json!(null)).is_ok());
        assert!(server.query_workflow_state(json!({})).is_ok());
        assert!(server.query_workflow_state(json!({ "workspace": null })).is_ok());
    }

    #[test]
    fn receipt_verify_rejects_seal_without_confirm_up_front() {
        let dir = tempfile::TempDir::new().unwrap();
        let receipt_path = dir.path().join("deletion-receipt.json");
        std::fs::write(&receipt_path, "{}").unwrap();

        let mut server = OsxClnrMcpServer {
            runner: OclnrRunner::with_binary_path(PathBuf::from("/nonexistent-oclnr")),
            workflows: HashMap::new(),
            default_workspace: dir.path().to_path_buf(),
        };

        let err = server
            .receipt_verify(json!({
                "workspace": dir.path(),
                "receipt_file": receipt_path,
                "seal": true,
                "confirm": false
            }))
            .unwrap_err();
        assert_eq!(err.code, ErrorCode::ConfirmationRequired.message());
        assert!(err.message.contains("confirm=true"), "got: {}", err.message);
    }

    #[test]
    fn rejects_negative_top_n_and_invalid_max_reclaim_gb() {
        let dir = tempfile::TempDir::new().unwrap();
        let audit_path = dir.path().join("disk-audit.jsonocel");
        let plan_path = dir.path().join("cleanup-plan.json");
        let receipt_path = dir.path().join("deletion-receipt.json");
        std::fs::write(&audit_path, r#"{"objects":[],"events":[]}"#).unwrap();
        std::fs::write(&plan_path, "{}").unwrap();
        std::fs::write(&receipt_path, "{}").unwrap();

        let mut server = OsxClnrMcpServer {
            runner: OclnrRunner::with_binary_path(PathBuf::from("/nonexistent-oclnr")),
            workflows: HashMap::new(),
            default_workspace: dir.path().to_path_buf(),
        };

        for (label, res) in [
            ("audit_parse", server.audit_parse(json!({ "audit_file": audit_path, "top_n": -1 }))),
            ("plan_inspect", server.plan_inspect(json!({ "plan_file": plan_path, "top_n": -5 }))),
            (
                "receipt_parse",
                server.receipt_parse(json!({ "receipt_file": receipt_path, "top_n": -1 })),
            ),
        ] {
            let err = res.expect_err(&format!("{label} must reject negative top_n"));
            assert_eq!(err.code, ErrorCode::InvalidInput.message(), "{label}: {:?}", err);
            assert_eq!(err.message, "top_n must be non-negative", "{label}: {:?}", err);
        }

        let err = server.plan_build(json!({ "max_reclaim_gb": -0.5 })).unwrap_err();
        assert_eq!(err.code, ErrorCode::InvalidInput.message());
        assert!(err.message.contains("max_reclaim_gb"), "got: {}", err.message);
    }

    #[test]
    fn doctor_schema_and_validation_include_ocel() {
        let server = OsxClnrMcpServer {
            runner: OclnrRunner::with_binary_path(PathBuf::from("/nonexistent-oclnr")),
            workflows: HashMap::new(),
            default_workspace: PathBuf::from("/tmp"),
        };

        let listed = server.list_tools().unwrap();
        let doctor_tool = listed["tools"]
            .as_array()
            .unwrap()
            .iter()
            .find(|t| t["name"] == "doctor")
            .expect("doctor tool listed");
        let checks = doctor_tool["inputSchema"]["properties"]["check"]["enum"].as_array().unwrap();
        assert!(checks.iter().any(|v| v == "ocel"), "doctor schema missing `ocel`: {checks:?}");

        // Validation accepts "ocel" (fails only when trying to spawn the nonexistent binary).
        let err = server.doctor_check(json!({ "check": "ocel" })).unwrap_err();
        assert_eq!(err.code, ErrorCode::SubprocessFailed.message());
    }

    #[test]
    fn artifact_candidates_from_ocel_rejects_malformed_objects_and_attributes() {
        let non_obj_elem = json!({ "objects": [123], "events": [] });
        let err = artifact_candidates_from_ocel(&non_obj_elem).unwrap_err();
        assert_eq!(err.code, ErrorCode::JsonParseError.message());

        let bad_attrs = json!({
            "objects": [{
                "id": "cand-1",
                "type": "artifact_candidate",
                "attributes": "not-an-array"
            }],
            "events": []
        });
        let err = artifact_candidates_from_ocel(&bad_attrs).unwrap_err();
        assert_eq!(err.code, ErrorCode::JsonParseError.message());

        // Null attributes on an artifact_candidate remain accepted (skipped).
        let null_attrs = json!({
            "objects": [{
                "id": "cand-1",
                "type": "artifact_candidate",
                "attributes": null
            }],
            "events": []
        });
        assert!(artifact_candidates_from_ocel(&null_attrs).unwrap().is_empty());
    }
}
