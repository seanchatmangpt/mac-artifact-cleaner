//! Tick-ledger JSONL store (`~/.oclnr/tick-ledger.jsonl`): one record per
//! gated tick run. Mirrors `drift_store` (append-only, path-parameterized
//! cores, corrupt-line skip with stderr warning).

use std::path::PathBuf;

use anyhow::Context;

use crate::domain::tick::TickLedgerRecord;

/// The tick ledger path.
pub fn ledger_path() -> PathBuf {
    dirs::home_dir().unwrap_or_else(|| PathBuf::from("/tmp")).join(".oclnr/tick-ledger.jsonl")
}

/// Appends one record (create + append).
pub fn append_record(record: &TickLedgerRecord) -> anyhow::Result<()> {
    append_record_to(&ledger_path(), record)
}

/// Path-parameterized core of [`append_record`].
pub fn append_record_to(path: &std::path::Path, record: &TickLedgerRecord) -> anyhow::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("creating {}", parent.display()))?;
    }
    let line = serde_json::to_string(record).context("serializing tick ledger record")?;
    let mut f = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .with_context(|| format!("opening {}", path.display()))?;
    use std::io::Write as _;
    writeln!(f, "{line}").with_context(|| format!("appending to {}", path.display()))?;
    Ok(())
}

/// Reads every stored record plus the count of corrupt lines skipped.
pub fn read_records() -> anyhow::Result<(Vec<TickLedgerRecord>, usize)> {
    read_records_from(&ledger_path())
}

/// Path-parameterized core of [`read_records`].
pub fn read_records_from(path: &std::path::Path) -> anyhow::Result<(Vec<TickLedgerRecord>, usize)> {
    if !path.exists() {
        return Ok((Vec::new(), 0));
    }
    let content =
        std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
    let mut records = Vec::new();
    let mut skipped = 0;
    for line in content.lines().filter(|l| !l.trim().is_empty()) {
        match serde_json::from_str::<TickLedgerRecord>(line) {
            Ok(r) => records.push(r),
            Err(_) => {
                skipped += 1;
                eprintln!("warning: skipping corrupt tick-ledger line in {}", path.display());
            }
        }
    }
    Ok((records, skipped))
}
