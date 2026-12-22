//! Live record of compression work for the progress window and the tray: what is waiting,
//! running and finished in the current batch. Portable core logic with no UI code.
//!
//! A batch starts when work arrives while nothing is waiting or running, and ends when the last
//! item finishes. Its totals only count that batch; finished rows stay listed (across batches)
//! until the user clears them, bounded by `MAX_FINISHED`.

use crate::job::Report;
use crate::queue::{Area, QueueEvent};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// Finished rows kept for the list; the oldest are dropped first.
pub const MAX_FINISHED: usize = 2000;
/// Consecutive failures that make the tray ask for attention.
pub const ATTENTION_AFTER: usize = 3;

#[derive(Debug, Clone, PartialEq)]
pub enum Outcome {
    /// A verified smaller copy was written.
    Smaller {
        before: u64,
        after: u64,
        output: Option<PathBuf>,
        /// A warning that came with the result (for example: the original could not be moved).
        note: Option<String>,
        /// Hashes reported by the worker: used to check the source and copy before they are
        /// deleted, replaced or replaced in place from the progress window.
        source_hash: Option<String>,
        output_hash: Option<String>,
        /// The worker checked the copy against the source.
        verified: bool,
    },
    /// Nothing smaller was possible, or the file was already done.
    Unchanged(String),
    /// Not processed, for a reason that is not a fault (unsupported, excluded, too small).
    Skipped(String),
    Failed(String),
    /// The worker did not finish within its time limit and was stopped.
    TimedOut(String),
    /// Stopped by the user while it was running.
    Cancelled,
}

impl Outcome {
    pub fn from_report(r: &Report) -> Outcome {
        let reason = r.reason.clone().unwrap_or_default();
        match r.status.as_str() {
            "compressed" => Outcome::Smaller {
                before: r.original_bytes.unwrap_or(0),
                after: r.output_bytes.unwrap_or(0),
                output: r.output.as_ref().map(PathBuf::from),
                note: r.reason.clone().filter(|n| !n.is_empty()),
                source_hash: r.source_hash.clone(),
                output_hash: r.output_hash.clone(),
                verified: r.verified,
            },
            "cancelled" => Outcome::Cancelled,
            "timed_out" => Outcome::TimedOut(if reason.is_empty() {
                "timed out".into()
            } else {
                reason
            }),
            "error" => Outcome::Failed(if reason.is_empty() {
                "failed".into()
            } else {
                reason
            }),
            "deferred" => Outcome::Failed(format!("postponed: {reason}")),
            _ if is_unchanged(&reason) => Outcome::Unchanged(reason),
            _ => Outcome::Skipped(reason),
        }
    }

    pub fn is_problem(&self) -> bool {
        matches!(self, Outcome::Failed(_) | Outcome::TimedOut(_))
    }
}

/// Skips that mean "the file is fine as it is" rather than "this file was not looked at".
fn is_unchanged(reason: &str) -> bool {
    let r = reason.to_ascii_lowercase();
    ["smaller", "already", "saving", "within"]
        .iter()
        .any(|k| r.contains(k))
}

#[derive(Debug, Clone, PartialEq)]
pub enum State {
    Waiting,
    Running { since: Instant },
    Done { outcome: Outcome, took: Duration },
}

#[derive(Debug, Clone)]
pub struct Item {
    pub id: u64,
    pub path: PathBuf,
    pub area: Area,
    /// File size when it was queued (0 if unknown); used to estimate running progress.
    pub size: u64,
    pub state: State,
    /// The user asked to stop it while it was running.
    pub stop_requested: bool,
    /// The user removed it while it was running: its row goes once it has stopped.
    pub remove_when_done: bool,
    /// Diagnosis text for Copy task details (empty while waiting/running).
    pub diagnostic: String,
}

impl Item {
    pub fn is_waiting(&self) -> bool {
        self.state == State::Waiting
    }

    pub fn is_running(&self) -> bool {
        matches!(self.state, State::Running { .. })
    }

    pub fn is_done(&self) -> bool {
        matches!(self.state, State::Done { .. })
    }

    pub fn outcome(&self) -> Option<&Outcome> {
        match &self.state {
            State::Done { outcome, .. } => Some(outcome),
            _ => None,
        }
    }
}

/// Counts for the current batch.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Totals {
    pub total: usize,
    pub waiting: usize,
    pub running: usize,
    /// Finished in this batch, whatever the outcome.
    pub finished: usize,
    pub smaller: usize,
    pub unchanged: usize,
    pub skipped: usize,
    pub failed: usize,
    pub timed_out: usize,
    pub cancelled: usize,
    pub bytes_before: u64,
    pub bytes_after: u64,
    /// Seconds since the batch started (frozen when it ends).
    pub elapsed_secs: u64,
    /// Rough time left, once enough items finished to judge.
    pub eta_secs: Option<u64>,
}

impl Totals {
    pub fn saved_bytes(&self) -> u64 {
        self.bytes_before.saturating_sub(self.bytes_after)
    }

    pub fn active(&self) -> bool {
        self.waiting + self.running > 0
    }

    /// 0.0..=1.0 for the overall bar.
    pub fn fraction(&self) -> f64 {
        if self.total == 0 {
            0.0
        } else {
            self.finished as f64 / self.total as f64
        }
    }
}

#[derive(Debug, Clone)]
pub struct Snapshot {
    /// Changes whenever anything in the tracker changes.
    pub version: u64,
    pub items: Vec<Item>,
    pub totals: Totals,
    /// Several recent results failed in a row and the user has not looked yet.
    pub attention: bool,
}

#[derive(Default)]
struct Inner {
    items: Vec<Item>,
    next_id: u64,
    version: u64,
    batch_start: Option<Instant>,
    batch_end: Option<Instant>,
    batch: Totals,
    failures_in_a_row: usize,
    attention_seen: bool,
    /// The newest finished items, kept apart from the list so that clearing the list (or a new
    /// batch replacing it) leaves the tray's Recent menu alone.
    recent: std::collections::VecDeque<Item>,
    /// Finished rows taken back for a retry whose new item has not arrived yet: they keep the
    /// batch totals and the other results instead of starting a new batch.
    reopened: usize,
}

const RECENT: usize = 10;

#[derive(Default)]
pub struct Tracker {
    inner: Mutex<Inner>,
}

impl Inner {
    fn idle(&self) -> bool {
        !self.items.iter().any(|i| i.is_waiting() || i.is_running())
    }

    fn find_open(&mut self, path: &Path) -> Option<&mut Item> {
        self.items
            .iter_mut()
            .find(|i| crate::queue::same_path(&i.path, path) && !i.is_done())
    }

    fn trim_finished(&mut self) {
        let finished = self.items.iter().filter(|i| i.is_done()).count();
        if finished > MAX_FINISHED {
            let mut extra = finished - MAX_FINISHED;
            // Finished rows are appended in completion order: drop from the front.
            self.items.retain(|i| {
                if extra > 0 && i.is_done() {
                    extra -= 1;
                    false
                } else {
                    true
                }
            });
        }
    }
}

impl Tracker {
    pub fn new() -> Self {
        Self::default()
    }

    fn with<R>(&self, f: impl FnOnce(&mut Inner) -> R) -> R {
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let r = f(&mut g);
        g.version += 1;
        r
    }

    /// Applies a queue event.
    pub fn on_queue(&self, e: &QueueEvent) {
        match e {
            QueueEvent::Queued(p, area) => self.queued(p, *area),
            QueueEvent::Started(p) => self.started(p),
            QueueEvent::Requeued(p) => self.requeued(p),
            QueueEvent::Removed(p) => self.removed(p),
        }
    }

    /// A new item is waiting. An item already waiting or running for the path is kept.
    pub fn queued(&self, path: &Path, area: Area) {
        let size = std::fs::metadata(path).map(|m| m.len()).unwrap_or(0);
        self.with(|s| {
            if s.find_open(path).is_some() {
                return;
            }
            let reopening = s.reopened > 0;
            s.reopened = s.reopened.saturating_sub(1);
            if reopening && s.idle() {
                s.batch_end = None; // the batch carries on
            } else if s.idle() {
                s.batch = Totals::default();
                s.batch_start = Some(Instant::now());
                s.batch_end = None;
                // A new Compress Files or Folders run starts on a clean list: the results of the
                // last one (stopped ones included) make way. Watched folders and the clipboard add
                // to the list instead, since their results arrive one at a time.
                if area == Area::Batches {
                    s.items.retain(|i| !i.is_done());
                    s.failures_in_a_row = 0;
                }
            }
            s.batch.total += 1;
            s.next_id += 1;
            let id = s.next_id;
            // Waiting items go before finished ones, so the newest work is easy to find.
            s.items.push(Item {
                id,
                path: path.to_path_buf(),
                area,
                size,
                state: State::Waiting,
                stop_requested: false,
                remove_when_done: false,
                diagnostic: String::new(),
            });
        });
    }

    pub fn started(&self, path: &Path) {
        self.with(|s| {
            if let Some(i) = s.find_open(path) {
                i.state = State::Running {
                    since: Instant::now(),
                };
            }
        });
    }

    pub fn requeued(&self, path: &Path) {
        self.with(|s| {
            if let Some(i) = s.find_open(path) {
                i.state = State::Waiting;
            }
        });
    }

    /// A waiting item was removed by the user: it leaves the list and the batch total.
    pub fn removed(&self, path: &Path) {
        self.with(|s| {
            let before = s.items.len();
            s.items
                .retain(|i| !(crate::queue::same_path(&i.path, path) && i.is_waiting()));
            if s.items.len() < before {
                s.batch.total = s.batch.total.saturating_sub(1);
                if s.idle() {
                    s.batch_end = Some(Instant::now());
                }
            }
        });
    }

    /// Marks a running item as asked to stop and to leave the list once it has.
    pub fn remove_when_stopped(&self, path: &Path) {
        self.with(|s| {
            if let Some(i) = s.find_open(path) {
                i.stop_requested = true;
                i.remove_when_done = true;
            }
        });
    }

    /// Marks a running item as asked to stop (the result arrives through `finished`).
    pub fn stop_requested(&self, path: &Path) {
        self.with(|s| {
            if let Some(i) = s.find_open(path) {
                i.stop_requested = true;
            }
        });
    }

    /// A job finished. Results for paths the tracker never saw (CLI runs) are ignored.
    pub fn finished(&self, path: &Path, report: &Report) {
        let outcome = Outcome::from_report(report);
        self.with(|s| {
            let Some(pos) = s
                .items
                .iter()
                .position(|i| crate::queue::same_path(&i.path, path) && !i.is_done())
            else {
                return;
            };
            let mut item = s.items.remove(pos);
            let took = match item.state {
                State::Running { since } => since.elapsed(),
                _ => Duration::ZERO,
            };
            let b = &mut s.batch;
            b.finished += 1;
            match &outcome {
                Outcome::Smaller { before, after, .. } => {
                    b.smaller += 1;
                    b.bytes_before += before;
                    b.bytes_after += after;
                }
                Outcome::Unchanged(_) => b.unchanged += 1,
                Outcome::Skipped(_) => b.skipped += 1,
                Outcome::Failed(_) => b.failed += 1,
                Outcome::TimedOut(_) => b.timed_out += 1,
                Outcome::Cancelled => b.cancelled += 1,
            }
            if outcome.is_problem() {
                s.failures_in_a_row += 1;
                s.attention_seen = false;
            } else if !matches!(outcome, Outcome::Cancelled) {
                s.failures_in_a_row = 0;
            }
            item.diagnostic = report.diagnostic_text();
            item.state = State::Done { outcome, took };
            s.recent.push_back(item.clone());
            if s.recent.len() > RECENT {
                s.recent.pop_front();
            }
            if !item.remove_when_done {
                s.items.push(item);
            }
            if s.idle() {
                s.batch_end = Some(Instant::now());
            }
            s.trim_finished();
        });
    }

    /// Takes finished rows back for a retry: they leave the list and the batch counts, and the
    /// next items queued join the same batch (other results stay). Call `reopen_done` after.
    pub fn reopen(&self, ids: &[u64]) {
        self.with(|s| {
            let gone: Vec<Outcome> = s
                .items
                .iter()
                .filter(|i| ids.contains(&i.id))
                .filter_map(|i| i.outcome().cloned())
                .collect();
            s.items.retain(|i| !(ids.contains(&i.id) && i.is_done()));
            let b = &mut s.batch;
            for o in &gone {
                b.total = b.total.saturating_sub(1);
                b.finished = b.finished.saturating_sub(1);
                let counter = match o {
                    Outcome::Smaller { .. } => &mut b.smaller,
                    Outcome::Unchanged(_) => &mut b.unchanged,
                    Outcome::Skipped(_) => &mut b.skipped,
                    Outcome::Failed(_) => &mut b.failed,
                    Outcome::TimedOut(_) => &mut b.timed_out,
                    Outcome::Cancelled => &mut b.cancelled,
                };
                *counter = counter.saturating_sub(1);
            }
            s.reopened = gone.len();
        });
    }
    /// The retry has queued what it could: nothing is left to join the old batch.
    pub fn reopen_done(&self) {
        self.with(|s| s.reopened = 0);
    }
    /// Removes finished rows (all, or only the given ids).
    pub fn clear_finished(&self, ids: Option<&[u64]>) {
        self.with(|s| {
            s.items
                .retain(|i| !i.is_done() || ids.is_some_and(|ids| !ids.contains(&i.id)));
        });
    }

    /// The user has seen the failures (opened the progress view).
    pub fn acknowledge(&self) {
        self.with(|s| s.attention_seen = true);
    }

    pub fn version(&self) -> u64 {
        self.inner.lock().unwrap_or_else(|e| e.into_inner()).version
    }

    /// Batch totals and the attention flag, without copying the item list.
    pub fn totals(&self) -> (Totals, bool) {
        let s = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        (Self::totals_of(&s), Self::attention_of(&s))
    }

    pub fn attention(&self) -> bool {
        Self::attention_of(&self.inner.lock().unwrap_or_else(|e| e.into_inner()))
    }

    fn attention_of(s: &Inner) -> bool {
        s.failures_in_a_row >= ATTENTION_AFTER && !s.attention_seen
    }

    fn totals_of(s: &Inner) -> Totals {
        let mut t = s.batch.clone();
        t.waiting = s.items.iter().filter(|i| i.is_waiting()).count();
        t.running = s.items.iter().filter(|i| i.is_running()).count();
        let elapsed = match (s.batch_start, s.batch_end) {
            (Some(a), Some(b)) => b.saturating_duration_since(a),
            (Some(a), None) => a.elapsed(),
            _ => Duration::ZERO,
        };
        t.elapsed_secs = elapsed.as_secs();
        t.eta_secs = eta(elapsed, t.finished, t.waiting + t.running);
        t
    }

    pub fn snapshot(&self) -> Snapshot {
        let s = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        Snapshot {
            version: s.version,
            items: s.items.clone(),
            totals: Self::totals_of(&s),
            attention: Self::attention_of(&s),
        }
    }

    /// The newest finished items, newest first.
    pub fn recent(&self, n: usize) -> Vec<Item> {
        let s = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        s.recent.iter().rev().take(n).cloned().collect()
    }
}

/// Time left from the pace so far: needs a few finished items and some elapsed time.
pub fn eta(elapsed: Duration, finished: usize, remaining: usize) -> Option<u64> {
    if remaining == 0 || finished < 3 || elapsed < Duration::from_secs(3) {
        return None;
    }
    let per_item = elapsed.as_secs_f64() / finished as f64;
    Some((per_item * remaining as f64).ceil() as u64)
}

/// Estimated share done of a running item, from how long similar items took in this list.
/// Capped below 1.0: a running item is never shown as finished.
pub fn estimate(item: &Item, items: &[Item]) -> f64 {
    let State::Running { since } = item.state else {
        return 0.0;
    };
    let done: Vec<(u64, Duration)> = items
        .iter()
        .filter_map(|i| match &i.state {
            State::Done {
                outcome: Outcome::Smaller { .. } | Outcome::Unchanged(_),
                took,
            } if !took.is_zero() => Some((i.size, *took)),
            _ => None,
        })
        .rev()
        .take(20)
        .collect();
    let expected = if done.is_empty() {
        // No history yet: assume about 1 s per megabyte, at least 2 s.
        Duration::from_secs_f64((item.size as f64 / 1_000_000.0).max(2.0))
    } else {
        let bytes: u64 = done.iter().map(|d| d.0).sum();
        let secs: f64 = done.iter().map(|d| d.1.as_secs_f64()).sum();
        if bytes > 0 && item.size > 0 {
            Duration::from_secs_f64((secs / bytes as f64 * item.size as f64).max(0.5))
        } else {
            Duration::from_secs_f64((secs / done.len() as f64).max(0.5))
        }
    };
    (since.elapsed().as_secs_f64() / expected.as_secs_f64()).clamp(0.0, 0.95)
}

/// "3 min 20 s", "45 s", "1 h 05 min".
pub fn human_duration(secs: u64) -> String {
    match secs {
        0..=59 => format!("{secs} s"),
        60..=3599 => format!("{} min {:02} s", secs / 60, secs % 60),
        _ => format!("{} h {:02} min", secs / 3600, secs % 3600 / 60),
    }
}
