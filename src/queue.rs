//! Bounded job queue. Holds small descriptors (a path and a deadline), never image data.
//!
//! * Repeated events for the same path are coalesced and push its deadline out (debounce).
//! * When full, new paths are dropped and counted; the owning folder is flagged so a bounded
//!   reconciliation scan can pick up what was missed once the queue drains.
//! * Consumers block on a condition variable; there is no polling.
//! * Pauses hold back one area of work (clipboard, watched folders, explicit batches) or all of
//!   them, until a set time, until the app restarts, or until the user resumes. Held jobs stay
//!   queued; a timed pause ends by itself the moment its time passes.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant, SystemTime};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Origin {
    /// Found by the watcher of the folder rule rooted at this path.
    Folder(String),
    /// A snapshot of the clipboard image written to the cache. The source file is app-owned.
    Clipboard { seq: u32 },
    /// CLI, tray menu or IPC request, and files copied to the clipboard.
    Manual,
    /// One file of a Compress File or Compress Folder batch started from the tray.
    Batch { id: u64 },
}

impl Origin {
    /// Asked for by the user (as opposed to found by a watcher or the clipboard listener).
    pub fn is_explicit(&self) -> bool {
        matches!(self, Origin::Manual | Origin::Batch { .. })
    }
}

/// What the queue tells its observer (the progress view). Paths identify items.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum QueueEvent {
    /// A new item is waiting (not sent for coalesced events).
    Queued(PathBuf, Area),
    /// A worker took the item.
    Started(PathBuf),
    /// The item went back to waiting (resources, locked file).
    Requeued(PathBuf),
    /// The user removed a waiting item; it will not run.
    Removed(PathBuf),
}

pub type Observer = std::sync::Arc<dyn Fn(QueueEvent) + Send + Sync>;

/// Windows paths differ only by case and by a `\\?\` prefix: one key per file, used wherever
/// paths are compared (queue, engine, worker registry, progress rows).
pub fn path_key(p: &Path) -> String {
    let s = p.to_string_lossy();
    let s = s.strip_prefix(r"\\?\").unwrap_or(&s);
    s.replace('/', "\\").to_lowercase()
}
/// True if both paths name the same Windows file (see `path_key`).
pub fn same_path(a: &Path, b: &Path) -> bool {
    a == b || path_key(a) == path_key(b)
}
/// Batch jobs the user picked are not subject to the event queue's bound, only to this cap.
pub const MAX_BATCH_ITEMS: usize = 100_000;

/// An area of work that can be paused on its own.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Area {
    /// Pictures and files copied to the clipboard.
    Clipboard,
    /// Files found in watched folders, and their catch-up scans.
    Folders,
    /// Compress File, Compress Folder and the `compress` / `batch` commands.
    Batches,
}

impl Area {
    pub const ALL: [Area; 3] = [Area::Clipboard, Area::Folders, Area::Batches];

    fn idx(self) -> usize {
        self as usize
    }

    /// The area a queued job belongs to. Files copied to the clipboard come in as `Manual`.
    pub fn of(origin: &Origin) -> Area {
        match origin {
            Origin::Folder(_) => Area::Folders,
            Origin::Clipboard { .. } | Origin::Manual => Area::Clipboard,
            Origin::Batch { .. } => Area::Batches,
        }
    }

    pub fn parse(s: &str) -> Option<Area> {
        match s {
            "clipboard" => Some(Area::Clipboard),
            "folders" => Some(Area::Folders),
            "batches" => Some(Area::Batches),
            _ => None,
        }
    }

    /// Plain-language name for menus and status lines.
    pub fn label(self) -> &'static str {
        match self {
            Area::Clipboard => "clipboard",
            Area::Folders => "watched folders",
            Area::Batches => "Compress Files and Folders",
        }
    }
}

/// How long a pause lasts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Hold {
    /// Ends by itself at this time.
    Until(Instant),
    /// Ends when the app restarts (kept in memory only).
    Restart,
    /// Ends only when the user resumes; the app saves it so it survives a restart.
    Resume,
}

#[derive(Debug, Clone)]
pub struct Job {
    pub path: PathBuf,
    pub origin: Origin,
    pub not_before: Instant,
    /// Resource deferrals so far (drives the backoff).
    pub attempts: u32,
    /// Locked/changing-file retries so far (bounded).
    pub busy: u32,
    /// Order among due jobs: lower runs first. "Run next" and "Run last" change it.
    pub rank: i64,
    /// The settings a Compress Folder batch chose for this job (quality, file type, where copies
    /// go, what happens to the original). `None`: the watched folder's rule, or the defaults.
    pub rule: Option<std::sync::Arc<crate::config::FolderRule>>,
    /// Run even if the file looks already done (a retry of a skipped item).
    pub force: bool,
}

impl Job {
    pub fn new(path: PathBuf, origin: Origin, delay: Duration) -> Self {
        Self {
            path,
            origin,
            not_before: Instant::now() + delay,
            attempts: 0,
            busy: 0,
            rank: 0,
            rule: None,
            force: false,
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum Push {
    Queued,
    Coalesced,
    Dropped,
}

pub enum Work {
    Job(Job),
    /// The queue is idle and some folders lost events: rescan these (rule root, since).
    Reconcile(Vec<(String, SystemTime)>),
}

#[derive(Default)]
struct State {
    items: Vec<Job>,
    /// Jobs a worker took, by `path_key`.
    in_flight: HashMap<String, PathBuf>,
    /// Events that arrived for a path while it was being processed.
    redo: HashMap<String, Job>,
    /// Active pause per area, indexed by `Area::idx`.
    holds: [Option<Hold>; 3],
    shutdown: bool,
    dropped: u64,
    coalesced: u64,
    peak: usize,
    overflow: HashMap<String, SystemTime>,
}

pub struct Queue {
    st: Mutex<State>,
    cv: Condvar,
    limit: std::sync::atomic::AtomicUsize,
    observer: std::sync::RwLock<Option<Observer>>,
}

#[derive(Debug, Clone, Copy, Default, serde::Serialize)]
pub struct QueueStats {
    pub queued: usize,
    pub in_flight: usize,
    pub dropped: u64,
    pub coalesced: u64,
    pub peak: usize,
    /// Every area is paused.
    pub paused: bool,
    pub paused_clipboard: bool,
    pub paused_folders: bool,
    pub paused_batches: bool,
    /// Seconds until the earliest timed pause ends, if one is running.
    pub resumes_in_secs: Option<u64>,
}

impl State {
    /// Drops timed pauses whose time has passed.
    fn expire(&mut self, now: Instant) {
        for h in &mut self.holds {
            if matches!(h, Some(Hold::Until(t)) if *t <= now) {
                *h = None;
            }
        }
    }

    fn held(&self, area: Area) -> bool {
        self.holds[area.idx()].is_some()
    }

    /// The earliest time a timed pause ends.
    fn next_expiry(&self) -> Option<Instant> {
        self.holds
            .iter()
            .filter_map(|h| match h {
                Some(Hold::Until(t)) => Some(*t),
                _ => None,
            })
            .min()
    }
}

impl Queue {
    pub fn new(limit: usize) -> Self {
        Self {
            st: Mutex::new(State::default()),
            cv: Condvar::new(),
            limit: std::sync::atomic::AtomicUsize::new(limit.max(1)),
            observer: std::sync::RwLock::new(None),
        }
    }

    /// Receives item events. Called with no queue lock held.
    pub fn set_observer(&self, observer: Observer) {
        *self.observer.write().unwrap_or_else(|e| e.into_inner()) = Some(observer);
    }

    fn emit(&self, events: Vec<QueueEvent>) {
        if events.is_empty() {
            return;
        }
        let observer = self
            .observer
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        if let Some(o) = observer {
            for e in events {
                o(e);
            }
        }
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.st.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn push(&self, job: Job) -> Push {
        let (result, event) = self.push_inner(job);
        self.emit(event.into_iter().collect());
        result
    }

    fn push_inner(&self, mut job: Job) -> (Push, Option<QueueEvent>) {
        let mut s = self.lock();
        if let Some(existing) = s.items.iter_mut().find(|j| same_path(&j.path, &job.path)) {
            existing.not_before = existing.not_before.max(job.not_before);
            s.coalesced += 1;
            self.cv.notify_all();
            return (Push::Coalesced, None);
        }
        if s.in_flight.contains_key(&path_key(&job.path)) {
            let key = path_key(&job.path);
            s.redo.insert(key, job);
            s.coalesced += 1;
            return (Push::Coalesced, None);
        }
        let is_batch = matches!(job.origin, Origin::Batch { .. });
        let limit = if is_batch {
            MAX_BATCH_ITEMS
        } else {
            self.limit.load(std::sync::atomic::Ordering::Relaxed)
        };
        let events = s
            .items
            .iter()
            .filter(|j| !matches!(j.origin, Origin::Batch { .. }))
            .count();
        let held = if is_batch { s.items.len() } else { events };
        if held >= limit {
            s.dropped += 1;
            if let Origin::Folder(rule) = &job.origin {
                s.overflow
                    .entry(rule.clone())
                    .or_insert_with(SystemTime::now);
            }
            return (Push::Dropped, None);
        }
        // New work keeps rank 0: after "Run next" items, before "Run last" ones.
        job.rank = 0;
        let event = QueueEvent::Queued(job.path.clone(), Area::of(&job.origin));
        s.items.push(job);
        s.peak = s.peak.max(s.items.len());
        self.cv.notify_all();
        (Push::Queued, Some(event))
    }

    /// Puts a job back after a retryable failure. Allowed even when full: it was already admitted.
    pub fn requeue(&self, mut job: Job, delay: Duration) {
        let path = job.path.clone();
        {
            let mut s = self.lock();
            s.in_flight.remove(&path_key(&job.path));
            job.not_before = Instant::now() + delay;
            s.items.push(job);
            self.cv.notify_all();
        }
        self.emit(vec![QueueEvent::Requeued(path)]);
    }

    /// Marks a job as finished. A newer event that arrived meanwhile is queued again.
    pub fn finish(&self, path: &Path) {
        let event = {
            let mut s = self.lock();
            s.in_flight.remove(&path_key(path));
            let event = s.redo.remove(&path_key(path)).map(|job| {
                let e = QueueEvent::Queued(job.path.clone(), Area::of(&job.origin));
                s.items.push(job);
                e
            });
            self.cv.notify_all();
            event
        };
        self.emit(event.into_iter().collect());
    }

    /// Removes waiting items (running ones are not touched). Returns the removed jobs.
    pub fn remove(&self, paths: &[PathBuf]) -> Vec<Job> {
        let removed: Vec<Job> = {
            let mut s = self.lock();
            let mut removed = Vec::new();
            let mut i = 0;
            while i < s.items.len() {
                if paths.iter().any(|p| same_path(p, &s.items[i].path)) {
                    removed.push(s.items.remove(i));
                } else {
                    i += 1;
                }
            }
            for p in paths {
                if let Some(j) = s.redo.remove(&path_key(p)) {
                    removed.push(j);
                }
            }
            self.cv.notify_all();
            removed
        };
        self.emit(
            removed
                .iter()
                .map(|j| QueueEvent::Removed(j.path.clone()))
                .collect(),
        );
        removed
    }

    /// Removes every waiting item. Returns the removed jobs.
    pub fn clear_waiting(&self) -> Vec<Job> {
        let paths: Vec<PathBuf> = {
            let s = self.lock();
            s.items
                .iter()
                .map(|j| j.path.clone())
                .chain(s.redo.values().map(|j| j.path.clone()))
                .collect()
        };
        self.remove(&paths)
    }

    /// Moves waiting items ahead of all others ("Run next"), keeping their relative order.
    pub fn move_to_front(&self, paths: &[PathBuf]) {
        self.rerank(paths, true);
    }

    /// Moves waiting items behind all others ("Run last"), keeping their relative order.
    pub fn move_to_back(&self, paths: &[PathBuf]) {
        self.rerank(paths, false);
    }

    fn rerank(&self, paths: &[PathBuf], front: bool) {
        let mut s = self.lock();
        let (lo, hi) = s
            .items
            .iter()
            .fold((0i64, 0i64), |(lo, hi), j| (lo.min(j.rank), hi.max(j.rank)));
        // Keep the chosen items in their current run order.
        let mut chosen: Vec<usize> = (0..s.items.len())
            .filter(|&i| paths.iter().any(|p| same_path(p, &s.items[i].path)))
            .collect();
        chosen.sort_by_key(|&i| (s.items[i].rank, s.items[i].not_before));
        let n = chosen.len() as i64;
        for (k, i) in chosen.into_iter().enumerate() {
            s.items[i].rank = if front {
                lo - n + k as i64
            } else {
                hi + 1 + k as i64
            };
            if front {
                // Due now, so "Run next" is not held back by a debounce delay.
                s.items[i].not_before = s.items[i].not_before.min(Instant::now());
            }
        }
        self.cv.notify_all();
    }

    /// True if the file is waiting, being processed, or queued to run again.
    pub fn contains(&self, path: &Path) -> bool {
        let s = self.lock();
        let key = path_key(path);
        s.in_flight.contains_key(&key)
            || s.redo.contains_key(&key)
            || s.items.iter().any(|j| same_path(&j.path, path))
    }
    /// Files a worker has taken and not yet finished.
    pub fn in_flight_paths(&self) -> Vec<PathBuf> {
        self.lock().in_flight.values().cloned().collect()
    }
    /// Waiting items in the order they will run (paused areas included).
    pub fn waiting(&self) -> Vec<(PathBuf, Origin)> {
        let s = self.lock();
        let mut items: Vec<&Job> = s.items.iter().collect();
        items.sort_by_key(|j| (j.rank, j.not_before));
        items
            .into_iter()
            .map(|j| (j.path.clone(), j.origin.clone()))
            .collect()
    }

    /// Records that a folder lost events (watcher overflow) so it is rescanned when idle.
    pub fn mark_overflow(&self, rule_root: &str, since: SystemTime) {
        let mut s = self.lock();
        s.overflow.entry(rule_root.to_string()).or_insert(since);
        self.cv.notify_all();
    }

    /// Blocks until a job is due, the queue is idle with overflow to reconcile, or shutdown.
    /// Jobs in a paused area stay queued and are skipped until that area resumes.
    pub fn pop(&self) -> Option<Work> {
        let work = self.pop_inner();
        if let Some(Work::Job(j)) = &work {
            self.emit(vec![QueueEvent::Started(j.path.clone())]);
        }
        work
    }

    fn pop_inner(&self) -> Option<Work> {
        let mut s = self.lock();
        loop {
            if s.shutdown {
                return None;
            }
            let now = Instant::now();
            s.expire(now);
            let due = s
                .items
                .iter()
                .enumerate()
                .filter(|(_, j)| j.not_before <= now && !s.held(Area::of(&j.origin)))
                .min_by_key(|(_, j)| (j.rank, j.not_before))
                .map(|(i, _)| i);
            if let Some(i) = due {
                let job = s.items.remove(i);
                s.in_flight.insert(path_key(&job.path), job.path.clone());
                return Some(Work::Job(job));
            }
            if s.items.is_empty() && !s.overflow.is_empty() && !s.held(Area::Folders) {
                let rules = s.overflow.drain().collect();
                return Some(Work::Reconcile(rules));
            }
            let wait = s
                .items
                .iter()
                .filter(|j| !s.held(Area::of(&j.origin)))
                .map(|j| j.not_before)
                .chain(s.next_expiry())
                .min()
                .map(|t| t.saturating_duration_since(now));
            s = match wait {
                Some(d) => {
                    self.cv
                        .wait_timeout(s, d)
                        .unwrap_or_else(|e| e.into_inner())
                        .0
                }
                None => self.cv.wait(s).unwrap_or_else(|e| e.into_inner()),
            };
        }
    }

    /// Pauses or resumes every area. A pause set this way lasts until the app restarts.
    pub fn set_paused(&self, paused: bool) {
        if paused {
            self.pause(&Area::ALL, Hold::Restart);
        } else {
            self.resume(&Area::ALL);
        }
    }

    /// Pauses the given areas, replacing any pause they already had.
    pub fn pause(&self, areas: &[Area], hold: Hold) {
        let mut s = self.lock();
        for a in areas {
            s.holds[a.idx()] = Some(hold);
        }
        self.cv.notify_all();
    }

    /// Ends the pause of the given areas, timed or not.
    pub fn resume(&self, areas: &[Area]) {
        let mut s = self.lock();
        for a in areas {
            s.holds[a.idx()] = None;
        }
        self.cv.notify_all();
    }

    /// The current pause of an area, if any (a timed pause that has ended counts as none).
    pub fn hold(&self, area: Area) -> Option<Hold> {
        let mut s = self.lock();
        s.expire(Instant::now());
        s.holds[area.idx()]
    }

    pub fn is_paused(&self, area: Area) -> bool {
        self.hold(area).is_some()
    }

    /// Blocks while an area is paused. Returns false if the queue shut down meanwhile.
    pub fn wait_while_paused(&self, area: Area) -> bool {
        let mut s = self.lock();
        loop {
            if s.shutdown {
                return false;
            }
            let now = Instant::now();
            s.expire(now);
            if !s.held(area) {
                return true;
            }
            s = match s.holds[area.idx()] {
                Some(Hold::Until(t)) => {
                    self.cv
                        .wait_timeout(s, t.saturating_duration_since(now))
                        .unwrap_or_else(|e| e.into_inner())
                        .0
                }
                _ => self.cv.wait(s).unwrap_or_else(|e| e.into_inner()),
            };
        }
    }

    pub fn shutdown(&self) {
        self.lock().shutdown = true;
        self.cv.notify_all();
    }

    pub fn stats(&self) -> QueueStats {
        let mut s = self.lock();
        let now = Instant::now();
        s.expire(now);
        QueueStats {
            queued: s.items.len(),
            in_flight: s.in_flight.len(),
            dropped: s.dropped,
            coalesced: s.coalesced,
            peak: s.peak,
            paused: Area::ALL.iter().all(|a| s.held(*a)),
            paused_clipboard: s.held(Area::Clipboard),
            paused_folders: s.held(Area::Folders),
            paused_batches: s.held(Area::Batches),
            resumes_in_secs: s
                .next_expiry()
                .map(|t| t.saturating_duration_since(now).as_secs_f64().ceil() as u64),
        }
    }

    pub fn is_idle(&self) -> bool {
        let s = self.lock();
        s.items.is_empty() && s.in_flight.is_empty()
    }
}

impl Queue {
    pub fn set_limit(&self, limit: usize) {
        self.limit
            .store(limit.max(1), std::sync::atomic::Ordering::Relaxed);
    }
}
