//! Persistent, bounded record of what was processed: dedup keys, generated outputs,
//! recent history and cumulative statistics. One small JSON file, replaced atomically.
//! No image data is ever stored.

use serde::{Deserialize, Serialize};
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Entry {
    /// Unix seconds.
    pub t: u64,
    pub src: String,
    /// `len:modified-nanos` of the source when it was processed.
    pub ident: String,
    /// BLAKE3 of the source bytes (hex, truncated to 32 chars).
    pub hash: String,
    /// Settings fingerprint the result is valid for.
    pub fp: String,
    /// `compressed` or `skipped`.
    pub status: String,
    pub reason: Option<String>,
    pub out: Option<String>,
    pub out_hash: Option<String>,
    /// True for outputs in the clipboard cache (not counted against the permanent budget).
    pub cache: bool,
    pub orig: u64,
    pub size: u64,
    /// Folder-rule retention: the output may be deleted after this many days.
    pub keep_days: Option<u32>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct Stats {
    pub compressed: u64,
    pub skipped: u64,
    pub errors: u64,
    pub deferred: u64,
    /// Bytes of originals that were successfully compressed.
    pub original_bytes: u64,
    /// Bytes of the optimized copies produced.
    pub output_bytes: u64,
}

impl Stats {
    /// Upload/transfer reduction. This is NOT reclaimed disk space: originals are kept.
    pub fn transfer_saved(&self) -> u64 {
        self.original_bytes.saturating_sub(self.output_bytes)
    }
}

/// Uploads to the online service in one calendar month (`month` is "YYYY-MM").
#[derive(Debug, Default, Serialize, Deserialize)]
struct ExternalUsage {
    month: String,
    count: u32,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct Data {
    entries: VecDeque<Entry>,
    stats: Stats,
    #[serde(default)]
    external: ExternalUsage,
}

/// "YYYY-MM" for a Unix time (UTC), from the days-since-epoch civil calendar algorithm.
pub fn month_key(secs: u64) -> String {
    let z = (secs / 86_400) as i64 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!("{year:04}-{month:02}")
}

pub struct Index {
    path: PathBuf,
    data: Data,
    limit: usize,
    max_bytes: usize,
}

/// How long a failed file is left alone before it may be tried again.
pub const ERROR_MEMORY_SECS: u64 = 600;

pub fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// `len:modified-nanos`, the cheap "did this file change" key.
pub fn identity(meta: &std::fs::Metadata) -> String {
    let nanos = meta
        .modified()
        .ok()
        .and_then(|m| m.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_nanos());
    format!("{}:{nanos}", meta.len())
}

impl Index {
    /// Loads the index; a corrupt file is moved aside and a fresh index started
    /// (it only holds derived state, never user settings).
    pub fn load(path: PathBuf, history_limit: u32, history_mb: u32) -> Self {
        let data = match std::fs::read_to_string(&path) {
            Ok(text) => serde_json::from_str(&text).unwrap_or_else(|_| {
                let _ = std::fs::rename(&path, path.with_extension("json.bad"));
                Data::default()
            }),
            Err(_) => Data::default(),
        };
        Self {
            path,
            data,
            limit: history_limit as usize,
            max_bytes: history_mb as usize * 1024 * 1024,
        }
    }

    pub fn set_limits(&mut self, history_limit: u32, history_mb: u32) {
        self.limit = history_limit as usize;
        self.max_bytes = history_mb as usize * 1024 * 1024;
    }

    pub fn stats(&self) -> &Stats {
        &self.data.stats
    }

    pub fn entries(&self) -> impl DoubleEndedIterator<Item = &Entry> {
        self.data.entries.iter()
    }

    /// Same path, same size+mtime, same settings: nothing to do. A failure is only remembered
    /// for ERROR_MEMORY_SECS, and only for automatic work (`remember_errors`): an explicit request
    /// from the user always tries again.
    pub fn by_identity(
        &self,
        src: &Path,
        ident: &str,
        fp: &str,
        remember_errors: bool,
    ) -> Option<&Entry> {
        let s = src.to_string_lossy();
        let now = now_secs();
        self.data.entries.iter().rev().find(|e| {
            e.ident == ident
                && e.fp == fp
                && e.src == s
                && (e.status != "error"
                    || (remember_errors && now.saturating_sub(e.t) < ERROR_MEMORY_SECS))
        })
    }

    /// Same bytes (e.g. the same screenshot from clipboard and disk), same settings.
    pub fn by_hash(&self, hash: &str, fp: &str) -> Option<&Entry> {
        if hash.is_empty() {
            return None;
        }
        self.data
            .entries
            .iter()
            .rev()
            .find(|e| e.hash == hash && e.fp == fp && e.status != "error")
    }

    /// True if these bytes are an output this app generated earlier (survives restarts).
    pub fn is_own_output(&self, hash: &str) -> bool {
        !hash.is_empty()
            && self
                .data
                .entries
                .iter()
                .any(|e| e.out_hash.as_deref() == Some(hash))
    }

    pub fn record(&mut self, entry: Entry) {
        let s = &mut self.data.stats;
        match entry.status.as_str() {
            "compressed" => {
                s.compressed += 1;
                s.original_bytes += entry.orig;
                s.output_bytes += entry.size;
            }
            "error" => s.errors += 1,
            _ => s.skipped += 1,
        }
        // A newer result for the same source and settings replaces the older one.
        self.data
            .entries
            .retain(|e| !(e.src == entry.src && e.fp == entry.fp && e.status != "compressed"));
        self.data.entries.push_back(entry);
        self.trim();
    }

    /// Uploads made in the month containing `now`.
    pub fn external_used(&self, now: u64) -> u32 {
        if self.data.external.month == month_key(now) {
            self.data.external.count
        } else {
            0
        }
    }

    pub fn note_external_use(&mut self, now: u64) {
        let m = month_key(now);
        if self.data.external.month != m {
            self.data.external = ExternalUsage { month: m, count: 0 };
        }
        self.data.external.count += 1;
    }

    pub fn count_error(&mut self) {
        self.data.stats.errors += 1;
    }

    pub fn count_deferred(&mut self) {
        self.data.stats.deferred += 1;
    }

    fn trim(&mut self) {
        while self.data.entries.len() > self.limit {
            self.data.entries.pop_front();
        }
        // Size bound: drop oldest entries until the serialized form fits.
        while self.data.entries.len() > 1
            && serde_json::to_vec(&self.data).map_or(0, |v| v.len()) > self.max_bytes
        {
            self.data.entries.pop_front();
        }
    }

    pub fn save(&self) -> std::io::Result<()> {
        let bytes = serde_json::to_vec(&self.data).map_err(std::io::Error::other)?;
        super::atomic_write_fast(&self.path, &bytes)
    }

    /// Bytes of generated outputs that still exist outside the clipboard cache.
    pub fn permanent_output_bytes(&self) -> u64 {
        self.data
            .entries
            .iter()
            .filter(|e| !e.cache)
            .filter_map(|e| e.out.as_deref())
            .filter_map(|o| std::fs::metadata(o).ok())
            .map(|m| m.len())
            .sum()
    }

    /// Outputs whose rule retention has expired and which are still byte-identical to what we wrote.
    pub fn expired_outputs(&self, now: u64) -> Vec<(PathBuf, String)> {
        self.data
            .entries
            .iter()
            .filter(|e| !e.cache)
            .filter_map(|e| {
                let days = u64::from(e.keep_days?);
                (now.saturating_sub(e.t) >= days * 86_400)
                    .then(|| Some((PathBuf::from(e.out.as_ref()?), e.out_hash.clone()?)))
                    .flatten()
            })
            .collect()
    }

    /// Forget an output that was deleted by retention so it is not counted or deleted again.
    pub fn forget_output(&mut self, out: &Path) {
        let s = out.to_string_lossy();
        for e in &mut self.data.entries {
            if e.out.as_deref() == Some(&*s) {
                e.out = None;
                e.keep_days = None;
            }
        }
    }

    /// Most recent compressed entry with an existing output file.
    pub fn latest_output(&self) -> Option<PathBuf> {
        self.data
            .entries
            .iter()
            .rev()
            .filter_map(|e| e.out.as_deref())
            .map(PathBuf::from)
            .find(|p| p.exists())
    }
}

/// Streams a file through BLAKE3 with a bounded buffer; returns 32 hex chars.
pub fn hash_file(path: &Path) -> std::io::Result<String> {
    hash_reader(std::fs::File::open(path)?)
}

pub(crate) fn hash_reader(reader: impl std::io::Read) -> std::io::Result<String> {
    let mut hasher = blake3::Hasher::new();
    hasher.update_reader(reader)?;
    Ok(hasher.finalize().to_hex()[..32].to_string())
}

pub fn hash_bytes(bytes: &[u8]) -> String {
    blake3::hash(bytes).to_hex()[..32].to_string()
}
