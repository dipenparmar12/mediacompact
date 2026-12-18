//! Clipboard cache and cleanup. Only files this app created are ever deleted:
//! cache files carry the `clip-` prefix, temp files the `.mediacompact-tmp` suffix.

use crate::config::Config;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

pub const CACHE_PREFIX: &str = "clip-";
const TMP_SUFFIX: &str = ".mediacompact-tmp";

pub fn cache_dir(data: &Path) -> PathBuf {
    data.join("cache")
}

#[derive(Debug, Default, PartialEq, Eq, serde::Serialize)]
pub struct CleanReport {
    pub removed_files: u32,
    pub freed_bytes: u64,
    pub cache_bytes_after: u64,
}

fn owned(name: &str) -> bool {
    name.starts_with(CACHE_PREFIX) || name.ends_with(TMP_SUFFIX)
}

/// Deletes expired cache files and stale temp files, then trims the oldest cache files until the
/// cache fits `clipboard.cache_mb`. `keep` (e.g. the latest optimized image) is never removed.
pub fn clean(data: &Path, cfg: &Config, now: SystemTime, keep: Option<&Path>) -> CleanReport {
    let dir = cache_dir(data);
    let mut report = CleanReport::default();
    let Ok(rd) = fs::read_dir(&dir) else {
        return report;
    };
    let retention = Duration::from_secs(u64::from(cfg.clipboard.retention_hours) * 3600);
    let mut live: Vec<(SystemTime, u64, PathBuf)> = Vec::new();
    for e in rd.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        let Ok(meta) = e.metadata() else { continue };
        if !meta.is_file() || !owned(&name) {
            continue;
        }
        let modified = meta.modified().unwrap_or(now);
        let age = now.duration_since(modified).unwrap_or_default();
        let is_tmp = name.ends_with(TMP_SUFFIX);
        let expired = if is_tmp {
            age > Duration::from_secs(600)
        } else {
            age > retention
        };
        if expired && Some(e.path().as_path()) != keep && fs::remove_file(e.path()).is_ok() {
            report.removed_files += 1;
            report.freed_bytes += meta.len();
        } else {
            live.push((modified, meta.len(), e.path()));
        }
    }
    let budget = u64::from(cfg.clipboard.cache_mb) * 1024 * 1024;
    live.sort_by_key(|(t, _, _)| *t);
    let mut total: u64 = live.iter().map(|(_, s, _)| s).sum();
    for (_, size, path) in &live {
        if total <= budget {
            break;
        }
        if Some(path.as_path()) == keep {
            continue;
        }
        if fs::remove_file(path).is_ok() {
            total -= size;
            report.removed_files += 1;
            report.freed_bytes += size;
        }
    }
    report.cache_bytes_after = total;
    report
}

pub fn cache_bytes(data: &Path) -> u64 {
    fs::read_dir(cache_dir(data))
        .map(|rd| {
            rd.flatten()
                .filter_map(|e| e.metadata().ok())
                .filter(|m| m.is_file())
                .map(|m| m.len())
                .sum()
        })
        .unwrap_or(0)
}
