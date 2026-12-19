//! Bounded job queue. Holds small descriptors (a path and a deadline), never image data.
//!
//! * Repeated events for the same path are coalesced and push its deadline out (debounce).
//! * When full, new paths are dropped and counted; the owning folder is flagged so a bounded
//!   reconciliation scan can pick up what was missed once the queue drains.
//! * Consumers block on a condition variable; there is no polling.
//! * Pauses hold back one area of work (clipboard, watched folders, explicit batches) or all of
//!   them, until a set time, until the app restarts, or until the user resumes. Held jobs stay
//!   queued; a timed pause ends by itself the moment its time passes.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant, SystemTime};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Origin {
    /// Found by the watcher of the folder rule rooted at this path.
    Folder(String),
    /// A snapshot of the clipboard image written to the cache. The source file is app-owned.
    Clipboard { seq: u32 },
    /// CLI, tray menu or IPC request.
    Manual,
}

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
            Area::Batches => "Compress File and Folder",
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
}

impl Job {
    pub fn new(path: PathBuf, origin: Origin, delay: Duration) -> Self {
        Self {
            path,
            origin,
            not_before: Instant::now() + delay,
            attempts: 0,
            busy: 0,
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
    in_flight: HashSet<PathBuf>,
    /// Events that arrived for a path while it was being processed.
    redo: HashMap<PathBuf, Job>,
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
        }
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.st.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn push(&self, job: Job) -> Push {
        let mut s = self.lock();
        if let Some(existing) = s.items.iter_mut().find(|j| j.path == job.path) {
            existing.not_before = existing.not_before.max(job.not_before);
            s.coalesced += 1;
            self.cv.notify_all();
            return Push::Coalesced;
        }
        if s.in_flight.contains(&job.path) {
            s.redo.insert(job.path.clone(), job);
            s.coalesced += 1;
            return Push::Coalesced;
        }
        if s.items.len() >= self.limit.load(std::sync::atomic::Ordering::Relaxed) {
            s.dropped += 1;
            if let Origin::Folder(rule) = &job.origin {
                s.overflow
                    .entry(rule.clone())
                    .or_insert_with(SystemTime::now);
            }
            return Push::Dropped;
        }
        s.items.push(job);
        s.peak = s.peak.max(s.items.len());
        self.cv.notify_all();
        Push::Queued
    }

    /// Puts a job back after a retryable failure. Allowed even when full: it was already admitted.
    pub fn requeue(&self, mut job: Job, delay: Duration) {
        let mut s = self.lock();
        s.in_flight.remove(&job.path);
        job.not_before = Instant::now() + delay;
        s.items.push(job);
        self.cv.notify_all();
    }

    /// Marks a job as finished. A newer event that arrived meanwhile is queued again.
    pub fn finish(&self, path: &Path) {
        let mut s = self.lock();
        s.in_flight.remove(path);
        if let Some(job) = s.redo.remove(path) {
            s.items.push(job);
        }
        self.cv.notify_all();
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
                .min_by_key(|(_, j)| j.not_before)
                .map(|(i, _)| i);
            if let Some(i) = due {
                let job = s.items.remove(i);
                s.in_flight.insert(job.path.clone());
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
