//! Agent-residue filesystem walk + scan-record store. All I/O lives here;
//! classification and growth math live in `domain::agent_residue`.

use std::{
    os::unix::fs::MetadataExt as _,
    path::{Path, PathBuf},
};

use anyhow::Context;

use crate::domain::agent_residue::{AgentResidueDir, AgentRootKind, AgentScanRecord};

/// The residue roots (dispatch law): (kind, path) pairs under home. Missing
/// roots are skipped by the walk, not errors.
pub fn residue_roots() -> Vec<(AgentRootKind, PathBuf)> {
    let home = dirs::home_dir().unwrap_or_else(|| PathBuf::from("/tmp"));
    vec![
        (AgentRootKind::Brain, home.join(".gemini/antigravity-cli/brain")),
        (AgentRootKind::Conversations, home.join(".gemini/antigravity-cli/conversations")),
        (AgentRootKind::ChatTranscripts, home.join(".claude/projects")),
        (AgentRootKind::OcelHot, home.join(".claude/dfcm/ocel-hot")),
    ]
}

/// Walks one residue root and returns its observed facts. Per-entry walk
/// errors are tolerated (observation, not actuation): what can be read is
/// counted, and unreadable entries are skipped — the classification fence
/// (unknown mtimes → ProtectedNever) covers the rest.
fn walk_root(kind: AgentRootKind, root: &Path) -> anyhow::Result<AgentResidueDir> {
    use ignore::WalkBuilder;

    let mut file_count: u64 = 0;
    let mut bytes: u64 = 0;
    let mut newest: Option<i64> = None;
    let mut oldest: Option<i64> = None;

    let mut builder = WalkBuilder::new(root);
    builder
        .hidden(false)
        .ignore(false)
        .git_ignore(false)
        .git_global(false)
        .git_exclude(false)
        .parents(false)
        .follow_links(false)
        .same_file_system(true);

    for entry in builder.build() {
        let Ok(entry) = entry else { continue };
        let Ok(meta) = entry.metadata() else { continue };
        if meta.file_type().is_symlink() {
            continue;
        }
        if meta.is_dir() {
            continue;
        }
        file_count += 1;
        bytes += meta.blocks() * 512;
        let mt = mtime_unix(&meta);
        if let Some(m) = mt {
            newest = Some(match newest {
                Some(p) => p.max(m),
                None => m,
            });
            oldest = Some(match oldest {
                Some(p) => p.min(m),
                None => m,
            });
        }
    }

    Ok(AgentResidueDir {
        path: root.to_path_buf(),
        kind,
        file_count,
        bytes,
        newest_mtime_unix: newest,
        oldest_mtime_unix: oldest,
    })
}

/// Unix-seconds mtime from filesystem metadata; `None` when unavailable or
/// pre-epoch.
fn mtime_unix(meta: &std::fs::Metadata) -> Option<i64> {
    let t = meta.modified().ok()?;
    match t.duration_since(std::time::UNIX_EPOCH) {
        Ok(d) => i64::try_from(d.as_secs()).ok(),
        Err(e) => {
            let secs = i64::try_from(e.duration().as_secs()).ok()?;
            Some(-secs)
        }
    }
}

/// Walks every existing residue root.
pub fn scan_agent_residue() -> anyhow::Result<Vec<AgentResidueDir>> {
    let mut out = Vec::new();
    for (kind, root) in residue_roots() {
        if !root.is_dir() {
            continue;
        }
        out.push(walk_root(kind, &root)?);
    }
    Ok(out)
}

/// Directory holding the scan records.
pub fn agents_dir() -> PathBuf {
    dirs::home_dir().unwrap_or_else(|| PathBuf::from("/tmp")).join(".oclnr/agents")
}

/// Path of the append-only scan series.
pub fn scans_path() -> PathBuf {
    agents_dir().join("scans.jsonl")
}

/// Appends one scan record (create + append).
pub fn append_scan_record(record: &AgentScanRecord) -> anyhow::Result<()> {
    append_scan_record_to(&scans_path(), record)
}

/// Path-parameterized core of append_scan_record (tests pass a tempdir path).
pub fn append_scan_record_to(path: &Path, record: &AgentScanRecord) -> anyhow::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("creating {}", parent.display()))?;
    }
    let line = serde_json::to_string(record).context("serializing agent scan record")?;
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .with_context(|| format!("opening {}", path.display()))?;
    use std::io::Write as _;
    writeln!(file, "{line}").with_context(|| format!("appending to {}", path.display()))?;
    Ok(())
}

/// Reads all stored scan records plus the count of corrupt lines skipped.
pub fn read_scan_records() -> anyhow::Result<(Vec<AgentScanRecord>, usize)> {
    read_scan_records_from(&scans_path())
}

/// Path-parameterized core of read_scan_records.
pub fn read_scan_records_from(path: &Path) -> anyhow::Result<(Vec<AgentScanRecord>, usize)> {
    if !path.exists() {
        return Ok((Vec::new(), 0));
    }
    let content =
        std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
    let mut records = Vec::new();
    let mut skipped = 0;
    for line in content.lines().filter(|l| !l.trim().is_empty()) {
        match serde_json::from_str::<AgentScanRecord>(line) {
            Ok(r) => records.push(r),
            Err(_) => {
                skipped += 1;
                eprintln!("warning: skipping corrupt agent-scan line in {}", path.display());
            }
        }
    }
    Ok((records, skipped))
}

/// Latest stored scan record, if any.
pub fn latest_scan_record() -> anyhow::Result<Option<AgentScanRecord>> {
    Ok(read_scan_records()?.0.pop())
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;
    use crate::domain::{
        agent_residue::{classify_agent_residue, AgentRootKind},
        retention::RetentionClass,
    };

    #[test]
    fn classification_table_and_48h_boundary() {
        let cutoff = 1_766_000_000i64;
        let stale = cutoff - 86_400;
        let fresh = cutoff + 3_600;
        assert_eq!(
            classify_agent_residue(AgentRootKind::Brain, Some(stale), cutoff),
            RetentionClass::StaleRegenerable
        );
        assert_eq!(
            classify_agent_residue(AgentRootKind::OcelHot, Some(stale), cutoff),
            RetentionClass::StaleRegenerable
        );
        assert_eq!(
            classify_agent_residue(AgentRootKind::Brain, Some(fresh), cutoff),
            RetentionClass::FreshKeep
        );
        assert_eq!(
            classify_agent_residue(AgentRootKind::Conversations, Some(fresh), cutoff),
            RetentionClass::HumanDecision
        );
        assert_eq!(
            classify_agent_residue(AgentRootKind::ChatTranscripts, Some(stale), cutoff),
            RetentionClass::ProtectedNever
        );
        assert_eq!(
            classify_agent_residue(AgentRootKind::Brain, None, cutoff),
            RetentionClass::ProtectedNever
        );
    }

    #[test]
    fn store_round_trip_and_corrupt_line_skip() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("nested").join("scans.jsonl");
        let mut counts = BTreeMap::new();
        counts.insert("/h/brain".to_string(), 10u64);
        let record = AgentScanRecord { ts_unix: 1_766_000_000, counts: counts.clone() };
        append_scan_record_to(&path, &record).unwrap();
        let mut content = std::fs::read_to_string(&path).unwrap();
        content.push_str("{corrupt\n");
        std::fs::write(&path, content).unwrap();
        let (records, skipped) = read_scan_records_from(&path).unwrap();
        assert_eq!(skipped, 1);
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].counts.get("/h/brain"), Some(&10));
        assert_eq!(records[0].ts_unix, 1_766_000_000);
    }

    #[test]
    fn walk_root_counts_real_files_and_skips_symlinks() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("brain");
        std::fs::create_dir_all(root.join("sess-1")).unwrap();
        std::fs::write(root.join("sess-1/a.json"), vec![0u8; 512]).unwrap();
        std::fs::write(root.join("b.json"), vec![0u8; 512]).unwrap();
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(root.join("b.json"), root.join("link.json")).unwrap();
        }
        let d = walk_root(AgentRootKind::Brain, &root).unwrap();
        assert_eq!(d.file_count, 2, "symlink not counted");
        // Physical bytes are allocation-granularity-dependent (APFS packs a
        // 512-byte file into a 4096-byte block); the lawful invariant is
        // physical >= logical, not equality.
        assert!(d.bytes >= 1024, "physical bytes (blocks x 512) >= logical bytes");
        assert!(d.newest_mtime_unix.is_some());
        assert!(d.oldest_mtime_unix <= d.newest_mtime_unix);
    }
}
