//! Host-side job runner shared by the tray app, the CLI and IPC. For each job it checks
//! resources, file readiness and duplicates, runs the isolated worker, then records the result.

use crate::config::{Config, Destination, Effort, Format, Originals};
use crate::job::Report;
use crate::queue::{Job, Origin, Push, Queue, QueueStats, Work};
use crate::resources::{self, Decision};
use crate::storage::index::{self, Entry, Index, Stats};
use crate::storage::{cache, log, output};
use crate::worker::{self, Registry, Request};
use serde::Serialize;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, RwLock};
use std::time::{Duration, Instant, SystemTime};

/// File still locked or changing: wait 0.5 s, 1, 2, 4, 8, 16 s, then give up.
const MAX_BUSY_RETRIES: u32 = 6;
const STABLE_WAIT: Duration = Duration::from_millis(300);
/// The most memory a worker is given on its own for a big file.
const MAX_AUTO_MEMORY_MB: u64 = 8192;
const MAX_RESOURCE_DELAY: Duration = Duration::from_secs(300);

#[derive(Debug, Clone, Default)]
pub struct Overrides {
    pub mode: Option<crate::config::Mode>,
    pub format: Option<Format>,
    pub effort: Option<Effort>,
    pub out_dir: Option<PathBuf>,
    pub dry_run: bool,
    /// Run anyway, for this file only: also files whose name already says "compressed", files
    /// already processed, files over the size or picture-size limits (whatever the global setting
    /// says), and when the computer is busy or low on RAM.
    pub force: bool,
    /// Quality to give up in reduced-quality mode (1-90).
    pub reduction: Option<u32>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RetryKind {
    Busy,
    Resources,
}

// One Outcome lives per job, so the size difference between the variants does not matter.
#[allow(clippy::large_enum_variant)]
pub enum Outcome {
    Done(Report),
    Retry {
        kind: RetryKind,
        reason: String,
        delay: Duration,
    },
}

#[derive(Debug, Clone, Serialize)]
pub struct Status {
    pub version: &'static str,
    /// `monitoring`, `idle`, `paused` or `suspended`.
    pub state: String,
    pub reason: Option<String>,
    pub queue: QueueStats,
    pub stats: Stats,
    pub last_error: Option<String>,
    pub permanent_output_bytes: u64,
    pub cache_bytes: u64,
    pub working_set_mb: Option<u64>,
    pub uptime_seconds: u64,
    pub watched_folders: usize,
    /// Uploads to the online service this calendar month.
    pub external_used: u32,
}

struct Slots {
    in_use: Mutex<usize>,
    cv: Condvar,
}

struct SlotGuard<'a>(&'a Slots);

impl Drop for SlotGuard<'_> {
    fn drop(&mut self) {
        *self.0.in_use.lock().unwrap_or_else(|e| e.into_inner()) -= 1;
        // All waiters re-check: one of them may have been stopped and will leave instead.
        self.0.cv.notify_all();
    }
}

type Hook = Arc<dyn Fn(&Job, &Report) + Send + Sync>;

pub struct Engine {
    pub data_dir: PathBuf,
    cfg: RwLock<Arc<Config>>,
    index: Mutex<Index>,
    registry: Registry,
    slots: Slots,
    hook: RwLock<Option<Hook>>,
    suspended: Mutex<Option<String>>,
    last_error: Mutex<Option<String>>,
    started: Instant,
    /// Hashes of (path, identity) pairs already handled or queued by a rescan. Keeps a rescan from
    /// re-queuing work whose history entry was evicted by the bounded index. Capped, and cleared
    /// when a rescan finds nothing new.
    handled: Mutex<std::collections::HashSet<u64>>,
    /// Files the user stopped before their worker started (waiting for a free slot, for the file
    /// to settle, or between retries). Their job ends as "cancelled" at the next check.
    stops: Mutex<std::collections::HashSet<String>>,
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl Engine {
    pub fn new(data_dir: PathBuf, cfg: Config) -> Arc<Self> {
        log::init(&data_dir, cfg.storage.logs_mb);
        let index = Index::load(
            data_dir.join("index.json"),
            cfg.storage.history_limit,
            cfg.storage.history_mb,
        );
        Arc::new(Self {
            data_dir,
            cfg: RwLock::new(Arc::new(cfg)),
            index: Mutex::new(index),
            registry: Registry::default(),
            slots: Slots {
                in_use: Mutex::new(0),
                cv: Condvar::new(),
            },
            hook: RwLock::new(None),
            suspended: Mutex::new(None),
            last_error: Mutex::new(None),
            started: Instant::now(),
            handled: Mutex::new(Default::default()),
            stops: Mutex::new(Default::default()),
        })
    }

    pub fn config(&self) -> Arc<Config> {
        self.cfg.read().unwrap_or_else(|e| e.into_inner()).clone()
    }

    pub fn set_config(&self, cfg: Config) {
        lock(&self.index).set_limits(cfg.storage.history_limit, cfg.storage.history_mb);
        *self.cfg.write().unwrap_or_else(|e| e.into_inner()) = Arc::new(cfg);
    }

    /// Called after every finished job (used by the app for clipboard and notifications).
    pub fn set_hook(&self, hook: Hook) {
        *self.hook.write().unwrap_or_else(|e| e.into_inner()) = Some(hook);
    }

    pub fn cancel_all(&self) {
        self.registry.cancel_all();
    }

    /// Stops this file's job. A running worker is ended at once; a job that has not reached its
    /// worker yet (waiting for a free slot, or for the file to settle) ends at its next check.
    /// Either way its report says "cancelled". Returns whether a worker was running.
    pub fn cancel(&self, path: &Path) -> bool {
        if self.registry.cancel(path) {
            return true;
        }
        lock(&self.stops).insert(crate::queue::path_key(path));
        // Wake jobs waiting for a slot, so a stopped one leaves without waiting its turn.
        let _g = lock(&self.slots.in_use);
        self.slots.cv.notify_all();
        false
    }

    /// A file was queued again: an old stop request for it no longer applies.
    pub fn forget_stop(&self, path: &Path) {
        lock(&self.stops).remove(&crate::queue::path_key(path));
        self.registry.forget(path);
    }

    fn take_stop(&self, path: &Path) -> bool {
        lock(&self.stops).remove(&crate::queue::path_key(path))
    }
    /// A stop for this file is waiting to be taken.
    fn has_stop(&self, path: &Path) -> bool {
        lock(&self.stops).contains(&crate::queue::path_key(path))
    }

    fn stopped(&self, job: &Job) -> Outcome {
        self.registry.forget(&job.path);
        self.finish(
            job,
            Report::with(&job.path, "cancelled", "stopped by you"),
            None,
        )
    }

    pub fn cache_dir(&self) -> PathBuf {
        cache::cache_dir(&self.data_dir)
    }

    pub fn latest_output(&self) -> Option<PathBuf> {
        lock(&self.index).latest_output()
    }

    pub fn recent_entries(&self, n: usize) -> Vec<Entry> {
        lock(&self.index).entries().rev().take(n).cloned().collect()
    }

    pub fn stats(&self) -> Stats {
        lock(&self.index).stats().clone()
    }

    pub fn suspended_reason(&self) -> Option<String> {
        lock(&self.suspended).clone()
    }

    /// Waits for a free worker slot. The configured limit is capped by the resource governor,
    /// so several workers only run at once when the computer has RAM and CPU headroom.
    /// Returns `None` if the user stopped `path` meanwhile.
    fn acquire(&self, path: &Path) -> Option<SlotGuard<'_>> {
        let mut n = lock(&self.slots.in_use);
        loop {
            if self.has_stop(path) {
                return None;
            }
            if *n == 0 {
                *n = 1;
                return Some(SlotGuard(&self.slots));
            }
            let cfg = self.config();
            let configured = cfg.resources.workers.max(1) as usize;
            let limit = if *n < configured && configured > 1 {
                resources::live_parallel_limit(&cfg).min(configured)
            } else {
                configured
            };
            if *n < limit {
                *n += 1;
                return Some(SlotGuard(&self.slots));
            }
            // A timeout, not a plain wait: a stop that arrives between the check and the wait
            // must not leave this job asleep.
            n = self
                .slots
                .cv
                .wait_timeout(n, Duration::from_millis(250))
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
    }

    /// Moves a verified original to the Recycle Bin. Both files are checked against the hashes
    /// the worker reported first, so a changed file is never removed.
    pub fn recycle_original(
        &self,
        source: &Path,
        source_hash: &str,
        optimized: &Path,
        output_hash: &str,
    ) -> Result<(), String> {
        crate::storage::archive::recycle_verified(source, source_hash, optimized, output_hash)
            .map_err(|e| e.to_string())?;
        log::info(&format!(
            "original moved to the Recycle Bin: {}",
            source.display()
        ));
        Ok(())
    }

    /// Replaces a verified original with its verified smaller copy and removes the now-duplicate
    /// copy. Both files are checked against the worker's hashes first.
    pub fn replace_original(
        &self,
        source: &Path,
        source_hash: &str,
        optimized: &Path,
        output_hash: &str,
    ) -> Result<(), String> {
        crate::storage::archive::replace_verified(source, source_hash, optimized, output_hash)
            .map_err(|e| e.to_string())?;
        if !source
            .as_os_str()
            .eq_ignore_ascii_case(optimized.as_os_str())
        {
            let _ = std::fs::remove_file(optimized);
        }
        {
            let mut idx = lock(&self.index);
            idx.forget_output(optimized);
            let _ = idx.save();
        }
        log::info(&format!(
            "original replaced with its smaller copy: {}",
            source.display()
        ));
        Ok(())
    }

    fn effective(&self, job: &Job, ov: &Overrides) -> (Config, Option<crate::config::FolderRule>) {
        let base = self.config();
        let rule = match &job.origin {
            Origin::Folder(root) => base.folders.iter().find(|r| &r.path == root).cloned(),
            Origin::Batch { .. } => job.rule.as_deref().cloned(),
            _ => None,
        };
        let mut cfg = rule
            .as_ref()
            .map_or_else(|| (*base).clone(), |r| r.apply(&base));
        if !matches!(job.origin, Origin::Clipboard { .. }) && (rule.is_none() || ov.force) {
            // A rule's own limits (if any) were kept by `apply`; a forced run lifts them too.
            cfg.eligibility.limit_files &= !ov.force;
            cfg = cfg.for_files();
        }
        cfg.format = ov.format.unwrap_or(cfg.format);
        cfg.mode = ov.mode.unwrap_or(cfg.mode);
        if let Some(r) = ov.reduction {
            cfg.quality.reduction_percent = r;
        }
        if matches!(job.origin, Origin::Clipboard { .. }) {
            cfg.format = Format::Png; // clipboard consumers expect PNG
        }
        cfg.effort = ov.effort.unwrap_or(cfg.effort);
        (cfg, rule)
    }

    /// True if `path` lies inside a directory some rule writes outputs to (avoids feedback loops).
    fn in_output_dir(cfg: &Config, path: &Path) -> bool {
        cfg.folders.iter().any(|r| match &r.destination {
            Destination::Dedicated { path: d } | Destination::Mirrored { path: d } => {
                path.starts_with(d)
            }
            Destination::Subdir { name } => path
                .parent()
                .and_then(Path::file_name)
                .is_some_and(|n| n.eq_ignore_ascii_case(name)),
            Destination::Same => false,
        })
    }

    pub fn run_job(&self, job: &mut Job, ov: &Overrides) -> Outcome {
        let path = job.path.clone();
        if self.take_stop(&path) {
            return self.stopped(job);
        }
        let base = self.config();
        let (mut cfg, rule) = self.effective(job, ov);

        let meta = match std::fs::symlink_metadata(&path) {
            Ok(m) => m,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                // Through `finish`, so the progress row and the batch are told it ended.
                return self.finish(
                    job,
                    Report::with(&path, "skipped", "source no longer exists"),
                    None,
                );
            }
            Err(e) => return self.busy(job, format!("cannot read source: {e}"), None),
        };
        let ident = index::identity(&meta);
        let fp = cfg.fingerprint();
        let is_clip = matches!(job.origin, Origin::Clipboard { .. });
        let rec = |hash: &str, keep_days: Option<u32>| Rec {
            ident: ident.clone(),
            fp: fp.clone(),
            hash: hash.to_string(),
            is_clip,
            keep_days,
        };

        // Cheap, local checks first. Every outcome is remembered, so a rescan always makes progress.
        let early: Option<String> = if output::is_reparse_or_symlink(&meta) {
            Some("symbolic links and reparse points are not followed".into())
        } else if rule.as_ref().is_some_and(|r| {
            !r.extension_allowed(&path)
                || r.in_excluded_dir(&path)
                || crate::storage::archive::contains(&path)
        }) {
            Some("excluded by folder rule".into())
        } else if !is_clip && Self::in_output_dir(&base, &path) {
            Some("inside an output folder".into())
        } else if !ov.force
            && let Some(marker) = output::find_marker(&path, &output::generated_markers(&base))
        {
            // A copy this app already made (or one named like it): never compress it again.
            Some(format!(
                "already looks compressed (the name contains \"{marker}\")"
            ))
        } else {
            None
        };
        if let Some(reason) = early {
            return self.finish(
                job,
                Report::with(&path, "skipped", reason),
                Some(rec("", None)),
            );
        }
        if !meta.is_file() {
            return self.finish(
                job,
                Report::with(&path, "skipped", "not a regular file"),
                None,
            );
        }
        // The index lock is released before `finish`, which takes it again.
        let known = lock(&self.index)
            .by_identity(&path, &ident, &fp, !job.origin.is_explicit())
            .and_then(|e| {
                // Asked for explicitly and the copy was deleted since: make it again. Forcing
                // (a retry) overrides any earlier record, skipped or compressed.
                let output_gone = e.status == "compressed"
                    && e.out.as_deref().is_some_and(|o| !Path::new(o).exists());
                (!ov.force && (!job.origin.is_explicit() || !output_gone))
                    .then(|| already(e))
            });
        if let Some(why) = known {
            return self.finish(job, Report::with(&path, "skipped", why), None);
        }
        let dest = if is_clip {
            self.cache_dir()
        } else {
            output::destination_dir(&path, rule.as_ref(), ov.out_dir.as_deref())
        };

        // Resource governor, at the job boundary.
        let need_mb = meta.len().saturating_mul(2) / (1024 * 1024) + 1;
        let snapshot = resources::snapshot(&dest);
        let decision = match resources::decide(&cfg, &snapshot, need_mb) {
            // The user chose to run this one now: a busy or low-RAM computer does not hold it back.
            Decision::Defer(_) if ov.force => Decision::Go { eco: false },
            d => d,
        };
        match decision {
            Decision::Go { eco } => {
                *lock(&self.suspended) = None;
                if eco {
                    cfg.effort = Effort::Eco;
                }
                // A big picture needs more than the usual memory budget: give this worker the
                // RAM that is free (its share of it), instead of refusing the file.
                if !is_clip && !cfg.eligibility.limit_files {
                    let share = snapshot
                        .free_ram_mb
                        .saturating_sub(u64::from(cfg.resources.min_free_ram_mb))
                        / u64::from(cfg.resources.workers.max(1));
                    let room = u32::try_from(share.min(MAX_AUTO_MEMORY_MB)).unwrap_or(u32::MAX);
                    cfg.resources.memory_mb = cfg.resources.memory_mb.max(room);
                }
            }
            Decision::Defer(r) => return self.resources_retry(job, r, false),
            Decision::Suspend(r) => return self.resources_retry(job, r, true),
        }

        // Readiness: readable, and size/mtime stable across a short pause (recently written files).
        let basis = Some((ident.clone(), fp.clone()));
        if std::fs::File::open(&path).is_err() {
            return self.busy(job, "file is locked".into(), basis);
        }
        let fresh = meta
            .modified()
            .ok()
            .and_then(|m| m.elapsed().ok())
            .is_none_or(|age| age < Duration::from_secs(2));
        if matches!(job.origin, Origin::Folder(_)) && fresh {
            std::thread::sleep(STABLE_WAIT);
            if self.take_stop(&path) {
                return self.stopped(job);
            }
            match std::fs::symlink_metadata(&path) {
                Ok(m2) if index::identity(&m2) == ident => {}
                _ => return self.busy(job, "file is still changing".into(), basis),
            }
        }

        // Content hash, only now that the file is known to be worth reading.
        let Ok(hash) = index::hash_file(&path) else {
            return self.busy(job, "file is locked".into(), basis);
        };
        let (own, dup) = {
            let idx = lock(&self.index);
            // The same bytes were processed before. A forced run, or a file the user added from
            // another place (a copy), is compressed anyway; so is one whose copy is gone.
            let redo = |e: &&Entry| {
                ov.force
                    || (job.origin.is_explicit()
                        && (!crate::queue::same_path(Path::new(&e.src), &path)
                            || (e.status == "compressed"
                                && e.out.as_deref().is_some_and(|o| !Path::new(o).exists()))))
            };
            (
                idx.is_own_output(&hash) && !ov.force,
                idx.by_hash(&hash, &fp).filter(|e| !redo(e)).cloned(),
            )
        };
        if own {
            return self.finish(
                job,
                Report::with(&path, "skipped", "already a generated output"),
                Some(rec(&hash, None)),
            );
        }
        if let Some(previous) = dup {
            let mut report = Report::with(&path, "skipped", already(&previous));
            if !is_clip || !cfg.clipboard.paste_as_file || previous.status != "compressed" {
                return self.finish(job, report, Some(rec(&hash, None)));
            }
            // A fresh clipboard copy still needs its file published. Reuse the matching output
            // when it is intact, or optimize again if the old cache file has gone away.
            if let (Some(out), Some(expected)) = (&previous.out, &previous.out_hash)
                && index::hash_file(Path::new(out)).is_ok_and(|actual| actual == *expected)
            {
                report.output = Some(out.clone());
                return self.finish(job, report, None);
            }
        }

        // Permanent output budget: pause new generation, never delete to make room.
        let budget = u64::from(cfg.storage.permanent_output_budget_mb) * 1024 * 1024;
        if !is_clip && !ov.dry_run && lock(&self.index).permanent_output_bytes() >= budget {
            return self.finish(
                job,
                Report::with(&path, "deferred", "permanent output budget reached"),
                None,
            );
        }

        // The online service is capped per calendar month; at the cap this job stays local.
        let mut worker_cfg = cfg.clone();
        if worker_cfg.external.enabled && worker_cfg.external.monthly_limit > 0 {
            let used = lock(&self.index).external_used(index::now_secs());
            if used >= worker_cfg.external.monthly_limit {
                worker_cfg.external.enabled = false;
                log::info("online service monthly limit reached: using local compression only");
            }
        }
        let mut report = {
            let Some(_slot) = self.acquire(&path) else {
                self.take_stop(&path);
                return self.stopped(job);
            };
            if self.take_stop(&path) {
                return self.stopped(job);
            }
            worker::run(
                &Request {
                    path: path.clone(),
                    cfg: worker_cfg,
                    out_dir: Some(dest),
                    dry_run: ov.dry_run,
                    force: ov.force,
                },
                &self.registry,
            )
        };
        // What happens to the original: the job's own choice (Compress Folder), else the folder
        // rule's. Only after a verified copy, never for clipboard snapshots, never on a dry run.
        let originals = rule.as_ref().map_or(Originals::Keep, |r| r.originals());
        if report.verified
            && report.status == "compressed"
            && !ov.dry_run
            && !is_clip
            && originals != Originals::Keep
            && let (Some(source_hash), Some(out), Some(out_hash)) =
                (&report.source_hash, &report.output, &report.output_hash)
        {
            let result = match originals {
                Originals::RecycleBin => crate::storage::archive::recycle_verified(
                    &path,
                    source_hash,
                    Path::new(out),
                    out_hash,
                )
                .map(|()| "moved to the Recycle Bin".to_string()),
                _ => {
                    let target = rule
                        .as_ref()
                        .map(|r| r.archive_target())
                        .unwrap_or_default();
                    let dir = crate::storage::archive::archive_dir(
                        &path,
                        rule.as_ref().map(|r| Path::new(r.path.as_str())),
                        &target,
                    );
                    crate::storage::archive::move_verified(
                        &path,
                        source_hash,
                        Path::new(out),
                        out_hash,
                        &dir,
                    )
                }
                .map(|archived| format!("archived: {}", archived.display())),
            };
            match result {
                Ok(done) => log::info(&format!("original {done}: {}", path.display())),
                Err(e) => {
                    let place = if originals == Originals::RecycleBin {
                        "the Recycle Bin"
                    } else {
                        "the originals folder"
                    };
                    let warning =
                        format!("Original kept in place. Could not move it to {place}: {e}");
                    log::warn(&format!("{}: {warning}", path.display()));
                    report.reason = Some(warning);
                }
            }
        }
        let keep_days = rule.as_ref().and_then(|r| r.retention_days);
        self.finish(job, report, (!ov.dry_run).then(|| rec(&hash, keep_days)))
    }

    /// Locked or changing file: retry with backoff, then give up (and remember the failure briefly).
    fn busy(&self, job: &mut Job, reason: String, basis: Option<(String, String)>) -> Outcome {
        job.busy += 1;
        if job.busy > MAX_BUSY_RETRIES {
            let r = Report::with(
                &job.path,
                "error",
                format!("{reason}; gave up after {MAX_BUSY_RETRIES} retries"),
            );
            let rec = basis.map(|(ident, fp)| Rec {
                ident,
                fp,
                hash: String::new(),
                is_clip: false,
                keep_days: None,
            });
            return self.finish(job, r, rec);
        }
        let delay = Duration::from_millis(500 << (job.busy - 1));
        Outcome::Retry {
            kind: RetryKind::Busy,
            reason,
            delay,
        }
    }

    fn resources_retry(&self, job: &mut Job, reason: String, suspend: bool) -> Outcome {
        job.attempts += 1;
        *lock(&self.suspended) = Some(reason.clone());
        log::info(&format!(
            "{}: {reason}",
            if suspend { "suspended" } else { "deferred" }
        ));
        let delay =
            (Duration::from_secs(2) * 2u32.pow(job.attempts.min(7))).min(MAX_RESOURCE_DELAY);
        Outcome::Retry {
            kind: RetryKind::Resources,
            reason,
            delay,
        }
    }

    fn mark_handled(&self, path: &Path, ident: &str) {
        let mut seen = lock(&self.handled);
        if seen.len() >= 100_000 {
            seen.clear();
        }
        seen.insert(handled_key(path, ident));
    }

    /// Records the result and runs the hook.
    fn finish(&self, job: &Job, report: Report, rec: Option<Rec>) -> Outcome {
        if let Some(r) = &rec {
            self.mark_handled(Path::new(&report.source), &r.ident);
        }
        {
            let mut idx = lock(&self.index);
            let entry = |status: &str, r: Rec, reason: Option<String>| Entry {
                t: index::now_secs(),
                src: report.source.clone(),
                ident: r.ident,
                hash: r.hash,
                fp: r.fp,
                status: status.into(),
                reason,
                out: report.output.clone(),
                out_hash: report.output_hash.clone(),
                cache: r.is_clip,
                orig: report.original_bytes.unwrap_or(0),
                size: report.output_bytes.unwrap_or(0),
                keep_days: r.keep_days,
            };
            if report.external {
                idx.note_external_use(index::now_secs());
            }
            match (report.status.as_str(), rec) {
                ("compressed", Some(r)) => {
                    idx.record(entry("compressed", r, None));
                    log::info(&format!(
                        "compressed {} -> {} ({} -> {} bytes)",
                        report.source,
                        report.output.as_deref().unwrap_or("?"),
                        report.original_bytes.unwrap_or(0),
                        report.output_bytes.unwrap_or(0)
                    ));
                }
                ("skipped", Some(r)) if !is_transient_skip(&report) => {
                    idx.record(entry("skipped", r, report.reason.clone()));
                }
                ("error", r) => {
                    let msg = format!(
                        "{}: {}",
                        report.source,
                        report.reason.as_deref().unwrap_or("error")
                    );
                    log::warn(&msg);
                    *lock(&self.last_error) = Some(msg);
                    match r {
                        Some(r) => idx.record(entry("error", r, report.reason.clone())),
                        None => idx.count_error(),
                    }
                }
                ("deferred", _) => idx.count_deferred(),
                _ => {}
            }
            let _ = idx.save();
        }
        if let Some(hook) = self.hook.read().unwrap_or_else(|e| e.into_inner()).clone() {
            hook(job, &report);
        }
        Outcome::Done(report)
    }

    /// Runs one explicit request (CLI or IPC) to completion. Locked files are retried with
    /// bounded backoff; resource deferrals are reported (exit code 4) instead of waited on.
    pub fn run_manual(&self, path: &Path, ov: &Overrides) -> Report {
        let mut job = Job::new(path.to_path_buf(), Origin::Manual, Duration::ZERO);
        loop {
            match self.run_job(&mut job, ov) {
                Outcome::Done(r) => return r,
                Outcome::Retry {
                    kind: RetryKind::Busy,
                    delay,
                    ..
                } => std::thread::sleep(delay),
                Outcome::Retry {
                    kind: RetryKind::Resources,
                    reason,
                    ..
                } => {
                    return Report::with(path, "deferred", reason);
                }
            }
        }
    }

    /// Worker-thread body: take jobs from the queue until shutdown.
    pub fn dispatch(self: &Arc<Self>, queue: &Arc<Queue>) {
        while let Some(work) = queue.pop() {
            match work {
                Work::Job(mut job) => {
                    let ov = Overrides {
                        force: job.force,
                        ..Overrides::default()
                    };
                    match self.run_job(&mut job, &ov) {
                        Outcome::Done(_) => {
                            self.forget_stop(&job.path); // a stop that came too late is over
                            queue.finish(&job.path);
                        }
                        Outcome::Retry { delay, .. } => {
                            // Stopped while it was being retried: it ends now, not after the
                            // back-off, and is never put back in the queue.
                            if self.take_stop(&job.path) {
                                let _ = self.stopped(&job);
                                queue.finish(&job.path);
                            } else {
                                queue.requeue(job, delay);
                            }
                        }
                    }
                }
                Work::Reconcile(rules) => self.reconcile(queue, rules),
            }
        }
    }

    /// Bounded rescan of folders that lost events: recent, unprocessed files only, at most one
    /// queue's worth per pass.
    fn reconcile(&self, queue: &Queue, rules: Vec<(String, SystemTime)>) {
        let cfg = self.config();
        let mut pushed_total = 0;
        for (root, since) in rules {
            let Some(rule) = cfg.folders.iter().find(|r| r.path == root) else {
                continue;
            };
            let fp = rule.apply(&cfg).fingerprint();
            let floor = since.checked_sub(Duration::from_secs(60)).unwrap_or(since);
            let mut found = Vec::new();
            scan(rule, Path::new(&rule.path), &mut found);
            // Files named "compressed" (including this app's own copies) never need a job.
            let markers = output::generated_markers(&cfg);
            found.retain(|f| output::find_marker(f, &markers).is_none());
            found.sort();
            let limit = cfg.resources.queue_limit as usize;
            let mut pushed = 0;
            for f in found {
                let Ok(meta) = std::fs::metadata(&f) else {
                    continue;
                };
                let ident = index::identity(&meta);
                if meta.modified().is_ok_and(|m| m < floor)
                    || lock(&self.index)
                        .by_identity(&f, &ident, &fp, true)
                        .is_some()
                    || lock(&self.handled).contains(&handled_key(&f, &ident))
                {
                    continue;
                }
                if pushed >= limit {
                    queue.mark_overflow(&root, since); // more remain: continue on the next idle pass
                    break;
                }
                if queue.push(Job::new(
                    f.clone(),
                    Origin::Folder(root.clone()),
                    Duration::ZERO,
                )) == Push::Queued
                {
                    pushed += 1;
                    self.mark_handled(&f, &ident);
                }
            }
            pushed_total += pushed;
        }
        if pushed_total == 0 {
            lock(&self.handled).clear(); // nothing new: the episode is over
        }
    }

    /// Cache expiry only (cheap; run after each clipboard capture).
    pub fn maintenance_light(&self) {
        let keep = self.latest_output();
        cache::clean(
            &self.data_dir,
            &self.config(),
            SystemTime::now(),
            keep.as_deref(),
        );
    }

    /// Expired cache files, stale temp files and (only when a rule opts in) expired outputs.
    pub fn maintenance(&self) -> cache::CleanReport {
        let cfg = self.config();
        let keep = self.latest_output();
        let mut report = cache::clean(&self.data_dir, &cfg, SystemTime::now(), keep.as_deref());
        let expired = lock(&self.index).expired_outputs(index::now_secs());
        for (out, expected_hash) in expired {
            // Only delete a file that is still byte-identical to what this app wrote.
            if index::hash_file(&out).is_ok_and(|h| h == expected_hash) {
                let size = std::fs::metadata(&out).map_or(0, |m| m.len());
                if std::fs::remove_file(&out).is_ok() {
                    report.removed_files += 1;
                    report.freed_bytes += size;
                    log::info(&format!("retention: removed {}", out.display()));
                }
            }
            lock(&self.index).forget_output(&out);
        }
        let _ = lock(&self.index).save();
        report.cache_bytes_after = cache::cache_bytes(&self.data_dir);
        report
    }

    /// True if the watcher can ignore this event: the file is unchanged since it was handled
    /// (cloud-sync clients touch files without changing them).
    pub fn is_known(&self, rule: &crate::config::FolderRule, path: &Path) -> bool {
        let Ok(meta) = std::fs::symlink_metadata(path) else {
            return false;
        };
        let fp = rule.apply(&self.config()).fingerprint();
        lock(&self.index)
            .by_identity(path, &index::identity(&meta), &fp, true)
            .is_some()
    }

    pub fn status(&self, queue: QueueStats, watched: usize) -> Status {
        let (permanent, stats) = {
            let idx = lock(&self.index);
            (idx.permanent_output_bytes(), idx.stats().clone())
        };
        let reason = self.suspended_reason();
        let state = if queue.paused {
            "paused"
        } else if reason.is_some() {
            "suspended"
        } else if queue.queued + queue.in_flight > 0 {
            "monitoring"
        } else {
            "idle"
        };
        Status {
            version: env!("CARGO_PKG_VERSION"),
            state: state.into(),
            reason,
            queue,
            stats,
            last_error: lock(&self.last_error).clone(),
            permanent_output_bytes: permanent,
            cache_bytes: cache::cache_bytes(&self.data_dir),
            working_set_mb: working_set_mb(),
            uptime_seconds: self.started.elapsed().as_secs(),
            watched_folders: watched,
            external_used: lock(&self.index).external_used(index::now_secs()),
        }
    }
}

fn handled_key(path: &Path, ident: &str) -> u64 {
    use std::hash::{DefaultHasher, Hash, Hasher};
    let mut h = DefaultHasher::new();
    path.hash(&mut h);
    ident.hash(&mut h);
    h.finish()
}

struct Rec {
    ident: String,
    fp: String,
    hash: String,
    is_clip: bool,
    keep_days: Option<u32>,
}

fn already(e: &Entry) -> String {
    match &e.out {
        Some(o) => format!("already processed: {o}"),
        None => format!(
            "already processed ({})",
            e.reason.as_deref().unwrap_or(&e.status)
        ),
    }
}

/// Skips that depend on timing rather than on the file and settings are not remembered.
fn is_transient_skip(r: &Report) -> bool {
    r.reason
        .as_deref()
        .is_some_and(|s| s.contains("no longer exists") || s.contains("already a generated"))
}

/// Walks a rule's folder (respecting recursion, extension and excluded-directory settings).
pub fn scan(rule: &crate::config::FolderRule, dir: &Path, out: &mut Vec<PathBuf>) {
    if crate::storage::archive::contains(dir) {
        return;
    }
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    for e in rd.flatten() {
        let Ok(meta) = std::fs::symlink_metadata(e.path()) else {
            continue;
        };
        if output::is_reparse_or_symlink(&meta) {
            continue;
        }
        let p = e.path();
        if meta.is_dir() {
            if rule.recursive && !rule.in_excluded_dir(&p.join("x")) {
                scan(rule, &p, out);
            }
        } else if meta.is_file() && rule.extension_allowed(&p) {
            out.push(p);
        }
    }
}

fn working_set_mb() -> Option<u64> {
    use windows_sys::Win32::System::ProcessStatus::{
        GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS,
    };
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    // SAFETY: out-struct sized as the API requires.
    unsafe {
        let mut c: PROCESS_MEMORY_COUNTERS = std::mem::zeroed();
        c.cb = std::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32;
        (GetProcessMemoryInfo(GetCurrentProcess(), &mut c, c.cb) != 0)
            .then_some(c.WorkingSetSize as u64 / (1024 * 1024))
    }
}
