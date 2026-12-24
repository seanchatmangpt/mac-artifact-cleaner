//! Drift-sample series storage: append-only JSONL at
//! `~/.oclnr/drift/samples.jsonl`. One [`DriftSample`] per line; a corrupt
//! line is skipped with a stderr warning so one bad line never bricks
//! `drift check`, while corruption stays visible. All I/O lives here; the
//! domain (`domain::spc`) stays pure.

use std::{
    fs::OpenOptions,
    io::Write,
    path::{Path, PathBuf},
};

use anyhow::Context;

use crate::domain::spc::DriftSample;

/// Directory holding the drift series and its per-record evidence files.
pub fn drift_dir() -> PathBuf {
    dirs::home_dir().unwrap_or_else(|| PathBuf::from("/tmp")).join(".oclnr/drift")
}

/// Path of the append-only sample series.
pub fn samples_path() -> PathBuf {
    drift_dir().join("samples.jsonl")
}

/// Appends one sample as a single JSONL line (create + append).
pub fn append_sample(sample: &DriftSample) -> anyhow::Result<()> {
    append_sample_to(&samples_path(), sample)
}

/// Path-parameterized core of [`append_sample`] (tests pass a tempdir path).
pub fn append_sample_to(path: &Path, sample: &DriftSample) -> anyhow::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("creating {}", parent.display()))?;
    }
    let line = serde_json::to_string(sample).context("serializing drift sample")?;
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .with_context(|| format!("opening {}", path.display()))?;
    writeln!(file, "{line}").with_context(|| format!("appending to {}", path.display()))?;
    Ok(())
}

/// Reads the whole series. Returns the samples plus the number of corrupt
/// lines skipped (each warned on stderr — corruption is visible, never
/// silent, but one bad line must not brick `drift check`).
pub fn read_samples() -> anyhow::Result<(Vec<DriftSample>, usize)> {
    read_samples_from(&samples_path())
}

/// Path-parameterized core of [`read_samples`].
pub fn read_samples_from(path: &Path) -> anyhow::Result<(Vec<DriftSample>, usize)> {
    if !path.exists() {
        return Ok((Vec::new(), 0));
    }
    let content =
        std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
    let mut samples = Vec::new();
    let mut skipped = 0;
    for line in content.lines().filter(|l| !l.trim().is_empty()) {
        match serde_json::from_str::<DriftSample>(line) {
            Ok(sample) => samples.push(sample),
            Err(_) => {
                skipped += 1;
                eprintln!("warning: skipping corrupt drift-sample line in {}", path.display());
            }
        }
    }
    Ok((samples, skipped))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(bytes: u64, mount: &str) -> DriftSample {
        DriftSample {
            ts_unix: 1_766_000_000,
            available_bytes: bytes,
            total_bytes: None,
            mount: mount.into(),
            note: None,
        }
    }

    #[test]
    fn append_and_read_round_trip_on_tempdir() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("nested").join("samples.jsonl");
        append_sample_to(&path, &sample(172, "/t")).unwrap();
        let (samples, skipped) = read_samples_from(&path).unwrap();
        assert_eq!(skipped, 0);
        assert_eq!(samples.len(), 1);
        assert_eq!(samples[0].mount, "/t");
        assert_eq!(samples[0].available_bytes, 172);
    }

    #[test]
    fn missing_file_reads_as_empty_not_an_error() {
        let dir = tempfile::tempdir().unwrap();
        let (samples, skipped) = read_samples_from(&dir.path().join("absent.jsonl")).unwrap();
        assert!(samples.is_empty());
        assert_eq!(skipped, 0);
    }

    #[test]
    fn corrupt_line_is_skipped_and_counted() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("samples.jsonl");
        append_sample_to(&path, &sample(1, "/ok")).unwrap();
        let mut content = std::fs::read_to_string(&path).unwrap();
        content.push_str("{not json at all\n");
        std::fs::write(&path, content).unwrap();
        let (samples, skipped) = read_samples_from(&path).unwrap();
        assert_eq!(skipped, 1);
        assert_eq!(samples.len(), 1);
    }
}
