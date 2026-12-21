//! One file in, one report out: safety checks around the pure compression pipeline.
//! This is what the worker process runs.

use crate::compression::{self, Reject};
use crate::config::Config;
use crate::storage::{index, output};
use serde::{Deserialize, Serialize};
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::{Instant, SystemTime};

pub struct JobOptions<'a> {
    pub cfg: &'a Config,
    /// Output directory; `None` writes beside the source.
    pub out_dir: Option<&'a Path>,
    /// Run everything including verification, but publish nothing.
    pub dry_run: bool,
    /// Also process files whose name already says they were compressed.
    pub force: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Report {
    /// `compressed`, `skipped`, `deferred` or `error`.
    pub status: String,
    pub source: String,
    pub output: Option<String>,
    pub format: Option<String>,
    pub original_bytes: Option<u64>,
    pub output_bytes: Option<u64>,
    pub saved_percent: Option<f64>,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub verified: bool,
    pub dry_run: bool,
    pub reason: Option<String>,
    /// BLAKE3 prefix of the source bytes and of the written output (dedup keys).
    pub source_hash: Option<String>,
    pub output_hash: Option<String>,
    /// Measured quality of a lossy result against the source, in dB (higher is closer).
    #[serde(default)]
    pub psnr: Option<f64>,
    /// True when the pixels were deliberately changed (reduced-quality or AI-optimized modes).
    #[serde(default)]
    pub lossy: bool,
    /// True when the optional online service produced the result.
    #[serde(default)]
    pub external: bool,
    /// Compression engine used (for diagnostics).
    #[serde(default)]
    pub engine: Option<String>,
    /// Compression profile/effort used (for diagnostics).
    #[serde(default)]
    pub effort: Option<String>,
    /// Total time spent on this job in milliseconds.
    #[serde(default)]
    pub duration_ms: Option<u64>,
    /// Time from the stop request until the worker process ended, in milliseconds.
    #[serde(default)]
    pub cancel_ms: Option<u64>,
}

impl Report {
    pub fn new(path: &Path, dry_run: bool) -> Self {
        Self {
            status: "error".into(),
            source: path.display().to_string(),
            output: None,
            format: None,
            original_bytes: None,
            output_bytes: None,
            saved_percent: None,
            width: None,
            height: None,
            verified: false,
            dry_run,
            reason: None,
            source_hash: None,
            output_hash: None,
            psnr: None,
            lossy: false,
            external: false,
            engine: None,
            effort: None,
            duration_ms: None,
            cancel_ms: None,
        }
    }

    pub fn with(path: &Path, status: &str, reason: impl Into<String>) -> Self {
        let mut r = Self::new(path, false);
        r.status = status.into();
        r.reason = Some(reason.into());
        r
    }

    /// Task details for copying, with timings, engine, profile and result.
    pub fn diagnostic_text(&self) -> String {
        let mut lines = vec![
            format!("File: {}", self.source),
            format!("Status: {}", self.status),
        ];
        if let Some(out) = &self.output {
            lines.push(format!("Output: {out}"));
        }
        if let Some(fmt) = &self.format {
            lines.push(format!("Format: {fmt}"));
        }
        if let (Some(w), Some(h)) = (self.width, self.height) {
            lines.push(format!("Dimensions: {w} x {h}"));
        }
        if let Some(engine) = &self.engine {
            lines.push(format!("Engine: {engine}"));
        }
        if let Some(effort) = &self.effort {
            lines.push(format!("Profile: {effort}"));
        }
        if let (Some(a), Some(b)) = (self.original_bytes, self.output_bytes) {
            lines.push(format!("Size: {a} -> {b} bytes"));
        } else if let Some(a) = self.original_bytes {
            lines.push(format!("Original size: {a} bytes"));
        }
        if let Some(ms) = self.duration_ms {
            lines.push(format!("Duration: {ms} ms"));
        }
        if let Some(ms) = self.cancel_ms {
            lines.push(format!("Stop took: {ms} ms"));
        }
        if let Some(reason) = &self.reason
            && !reason.is_empty()
        {
            lines.push(format!("Detail: {reason}"));
        }
        lines.join("\n")
    }

    /// CLI exit code: 0 success, 1 error, 3 skipped, 4 resource deferred.
    pub fn exit_code(&self) -> u8 {
        match self.status.as_str() {
            "compressed" => 0,
            "skipped" => 3,
            "deferred" => 4,
            _ => 1,
        }
    }
}

/// Size and modification time; a change in either means the source moved under us.
#[derive(PartialEq, Eq)]
struct Identity {
    len: u64,
    modified: Option<SystemTime>,
}

fn identity(path: &Path) -> Result<Identity, Reject> {
    let meta = fs::symlink_metadata(path)
        .map_err(|e| Reject::Failed(format!("cannot read source: {e}")))?;
    if output::is_reparse_or_symlink(&meta) {
        return Err(Reject::Skipped(
            "symbolic links and reparse points are not followed".into(),
        ));
    }
    if !meta.is_file() {
        return Err(Reject::Failed("not a regular file".into()));
    }
    Ok(Identity {
        len: meta.len(),
        modified: meta.modified().ok(),
    })
}

pub fn process_file(path: &Path, opts: &JobOptions) -> Report {
    let started = Instant::now();
    let mut report = Report::new(path, opts.dry_run);
    report.effort = Some(
        match opts.cfg.effort {
            crate::config::Effort::Eco => "fast",
            crate::config::Effort::Balanced => "balanced",
            crate::config::Effort::Adaptive => "smart",
            crate::config::Effort::Maximum => "maximum",
        }
        .to_string(),
    );
    report.engine = Some(
        match path
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| e.to_ascii_lowercase())
            .as_deref()
        {
            Some("jpg" | "jpeg") => "mozjpeg",
            Some("webp") => "libwebp",
            Some("bmp") => "png/libwebp",
            _ => "oxipng",
        }
        .to_string(),
    );
    match run(path, opts, &mut report) {
        Ok(()) => report.status = "compressed".into(),
        Err(reject) => {
            let (status, reason) = match reject {
                Reject::Skipped(r) => ("skipped", r),
                Reject::Deferred(r) => ("deferred", r),
                Reject::Failed(r) => ("error", r),
                Reject::Cancelled => ("cancelled", "stopped by you".into()),
            };
            report.status = status.into();
            report.reason = Some(reason);
        }
    }
    report.duration_ms = Some(started.elapsed().as_millis() as u64);
    report
}

fn run(path: &Path, opts: &JobOptions, report: &mut Report) -> Result<(), Reject> {
    let cfg = opts.cfg;
    if !opts.force
        && let Some(marker) = output::find_marker(path, &output::generated_markers(cfg))
    {
        return Err(Reject::Skipped(format!(
            "already looks compressed (the name contains \"{marker}\")"
        )));
    }
    let before = identity(path)?;
    report.original_bytes = Some(before.len);
    let max = u64::from(cfg.eligibility.max_input_mb) * 1024 * 1024;
    if before.len > max {
        return Err(Reject::Skipped(format!(
            "larger than {} MB",
            cfg.eligibility.max_input_mb
        )));
    }

    // Read-only access; the source is never opened for writing.
    let mut bytes = Vec::with_capacity(before.len as usize);
    fs::File::open(path)
        .and_then(|f| f.take(max + 1).read_to_end(&mut bytes))
        .map_err(|e| Reject::Failed(format!("cannot read source: {e}")))?;
    if identity(path)? != before {
        return Err(Reject::Failed(
            "source changed while it was being read".into(),
        ));
    }
    report.source_hash = Some(index::hash_bytes(&bytes));
    if compression::is_cancelled() {
        return Err(Reject::Cancelled);
    }

    let compressed = compression::compress(&bytes, cfg)?;
    drop(bytes);
    if compression::is_cancelled() {
        return Err(Reject::Cancelled);
    }

    // Revalidate source identity right before publication.
    if identity(path)? != before {
        return Err(Reject::Failed("source changed during processing".into()));
    }

    let out_len = compressed.data.len() as u64;
    let saved = (before.len - out_len) as f64 / before.len as f64 * 100.0;
    report.width = Some(compressed.width);
    report.height = Some(compressed.height);
    report.verified = true;
    report.output_bytes = Some(out_len);
    report.saved_percent = Some((saved * 10.0).round() / 10.0);
    report.format = Some(compressed.format.ext().to_string());
    report.engine = Some(
        match compressed.format {
            compression::OutFormat::Png => "oxipng/palette",
            compression::OutFormat::Webp => "libwebp",
            compression::OutFormat::Jpeg => "mozjpeg",
        }
        .to_string(),
    );
    report.psnr = compressed.psnr.map(|p| (p * 10.0).round() / 10.0);
    report.lossy = compressed.lossy;
    report.external = compressed.external;

    if !opts.dry_run {
        if compression::is_cancelled() {
            return Err(Reject::Cancelled);
        }
        let stem = path
            .file_stem()
            .and_then(|s| s.to_str())
            .ok_or_else(|| Reject::Failed("file name is not valid Unicode".into()))?;
        let dir: PathBuf = match opts.out_dir {
            Some(d) => d.to_path_buf(),
            None => path.parent().map(Path::to_path_buf).unwrap_or_default(),
        };
        let dir = if dir.as_os_str().is_empty() {
            PathBuf::from(".")
        } else {
            dir
        };
        // Lossy results always carry their own suffix so they cannot be mistaken for lossless copies.
        let suffix = match cfg.mode {
            crate::config::Mode::AiOptimized => crate::config::AI_SUFFIX,
            crate::config::Mode::Reduced if compressed.lossy => crate::config::REDUCED_SUFFIX,
            _ => &cfg.suffix,
        };
        let template = if compressed.lossy && !cfg.template.contains("{suffix}") {
            cfg.template.replace(".{ext}", "{suffix}.{ext}")
        } else {
            cfg.template.clone()
        };
        let name = output::output_name(
            &template,
            stem,
            suffix,
            compressed.format,
            saved.floor() as u32,
        );
        let published = output::publish(&dir, &name, &compressed.data)
            .map_err(|e| Reject::Failed(format!("cannot write output: {e}")))?;
        report.output_hash = Some(index::hash_bytes(&compressed.data));
        report.output = Some(published.display().to_string());
    }
    Ok(())
}
