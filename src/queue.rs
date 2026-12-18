//! Bounded job queue. Holds small descriptors (a path and a deadline), never image data.
//!
//! * Repeated events for the same path are coalesced and push its deadline out (debounce).
//! * When full, new paths are dropped and counted; the owning folder is flagged so a bounded
//!   reconciliation scan can pick up what was missed once the queue drains.
//! * Consumers block on a condition variable; there is no polling.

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
    paused: bool,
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
    pub paused: bool,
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
    pub fn pop(&self) -> Option<Work> {
        let mut s = self.lock();
        loop {
            if s.shutdown {
                return None;
            }
            if !s.paused {
                let now = Instant::now();
                let due = s
                    .items
                    .iter()
                    .enumerate()
                    .filter(|(_, j)| j.not_before <= now)
                    .min_by_key(|(_, j)| j.not_before)
                    .map(|(i, _)| i);
                if let Some(i) = due {
                    let job = s.items.remove(i);
                    s.in_flight.insert(job.path.clone());
                    return Some(Work::Job(job));
                }
                if s.items.is_empty() && !s.overflow.is_empty() {
                    let rules = s.overflow.drain().collect();
                    return Some(Work::Reconcile(rules));
                }
                let wait = s
                    .items
                    .iter()
                    .map(|j| j.not_before)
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
            } else {
                s = self.cv.wait(s).unwrap_or_else(|e| e.into_inner());
            }
        }
    }

    pub fn set_paused(&self, paused: bool) {
        self.lock().paused = paused;
        self.cv.notify_all();
    }

    pub fn shutdown(&self) {
        self.lock().shutdown = true;
        self.cv.notify_all();
    }

    pub fn stats(&self) -> QueueStats {
        let s = self.lock();
        QueueStats {
            queued: s.items.len(),
            in_flight: s.in_flight.len(),
            dropped: s.dropped,
            coalesced: s.coalesced,
            peak: s.peak,
            paused: s.paused,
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
