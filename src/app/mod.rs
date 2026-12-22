//! The tray application: one hidden window owns the tray icon, clipboard listener, hotkey and
//! power notifications; background threads run the queue, folder watchers and the IPC pipe.
//! The message loop blocks in `GetMessageW`, so an idle app uses no CPU.

pub mod clipboard;
pub mod compress_ui;
pub mod context_menu;
pub mod context_ui;
pub mod icon;
pub mod picker;
pub mod preview;
pub mod progress_ui;
pub mod rules;
pub mod settings;
pub mod startup;
pub mod toast;
pub mod tray;
pub mod ui;
pub mod watcher;
pub mod win;

use crate::config::{self, Config, FolderRule};
use crate::engine::{Engine, Overrides};
use crate::ipc::{self, Req, Resp};
use crate::job::Report;
use crate::progress::Tracker;
use crate::queue::{Area, Hold, Job, Origin, Push, Queue, QueueEvent};
use crate::storage::log;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicIsize, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::{CloseHandle, ERROR_ALREADY_EXISTS, GetLastError, HWND};
use windows_sys::Win32::System::Threading::CreateMutexW;
use windows_sys::Win32::UI::WindowsAndMessaging::PostMessageW;

pub const WM_APP: u32 = 0x8000;
pub const WM_TRAY: u32 = WM_APP + 1;
pub const WM_SETTINGS: u32 = WM_APP + 2;
pub const WM_RELOADED: u32 = WM_APP + 3;
pub const WM_EXIT: u32 = WM_APP + 4;
pub const WM_BALLOON: u32 = WM_APP + 5;
pub const WM_STATE: u32 = WM_APP + 6;
pub const WM_CONTEXT_OPTIONS: u32 = WM_APP + 7;

const BALLOON_MIN_INTERVAL: Duration = Duration::from_secs(15);

/// A notification waiting for the UI thread: the balloon's words, and a toast with a picture
/// when one could be prepared (the balloon is the fallback when the toast cannot be shown).
pub struct Notice {
    pub title: String,
    pub text: String,
    pub toast: Option<toast::Toast>,
}

/// One Compress File or Folder batch.
struct BatchRun {
    left: usize,
    reports: Vec<Report>,
    /// Show the summary box at the end (when the progress window is not open).
    show_result: bool,
    /// True while `start_batch_with` is still adding files to the queue.
    open: bool,
    /// Files added by hand: when the run ends, settle what happens to the originals.
    ask_originals: bool,
}

/// What the tray icon shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayState {
    Idle,
    Working,
    Paused,
    /// Held back by the resource governor (low memory, battery saver, disk space).
    Waiting,
    /// Several results in a row failed.
    Attention,
}
/// Areas paused until the user resumes, kept across restarts (data folder).
const PAUSE_FILE: &str = "pause.json";

/// Origin and settings a file was queued with, by `path_key`.
type RetryInfo = std::collections::HashMap<String, (Origin, Option<Arc<FolderRule>>)>;

pub struct App {
    pub engine: Arc<Engine>,
    pub queue: Arc<Queue>,
    pub cfg_path: PathBuf,
    hwnd: AtomicIsize,
    /// Clipboard sequence number of our own last write; updates with this number are ignored.
    pub self_seq: AtomicU32,
    /// Holds an automatically published file open until the clipboard changes.
    pasted_file: Mutex<Option<(u32, std::fs::File)>>,
    watchers: Mutex<watcher::Watchers>,
    balloon: Mutex<Option<Notice>>,
    last_balloon: Mutex<Option<Instant>>,
    dispatchers: AtomicUsize,
    /// Bumped on every pause or resume, so a pause timer knows whether its pause still stands.
    pause_gen: AtomicU64,
    /// What is waiting, running and finished: the progress window and the tray read it.
    pub progress: Arc<Tracker>,
    /// Compress Files and Folders batches still running: results so far and items left.
    batches: Mutex<std::collections::HashMap<u64, BatchRun>>,
    next_batch: AtomicU64,
    /// Serialises adding batch files with Stop all, so a batch being added cannot slip past it.
    batch_lock: Mutex<()>,
    /// Bumped by Stop all; a batch started before it stops adding files.
    batch_epoch: AtomicU64,
    /// How each stopped, failed or skipped file was queued (origin and settings), so Retry runs
    /// it the same way. Keyed by `path_key`; bounded.
    retry_info: Mutex<RetryInfo>,
    /// A config file that failed validation at start: saving settings must back it up first.
    pub config_was_invalid: bool,
    /// Paths from a context-menu "Compress with Options..." request, waiting for the UI thread.
    pending_context: Mutex<Option<Vec<PathBuf>>>,
}

static APP: OnceLock<Arc<App>> = OnceLock::new();

pub fn app() -> &'static Arc<App> {
    APP.get().expect("app initialised before the window exists")
}

impl App {
    pub fn hwnd(&self) -> HWND {
        self.hwnd.load(Ordering::Relaxed) as HWND
    }

    pub fn hwnd_store(&self, h: HWND) {
        self.hwnd.store(h as isize, Ordering::Relaxed);
    }

    pub fn post(&self, msg: u32) {
        // SAFETY: posting to our own window from any thread is allowed.
        unsafe { PostMessageW(self.hwnd(), msg, 0, 0) };
    }

    /// Balloon notification: only when enabled, and at most one every 15 seconds.
    pub fn notify(&self, title: &str, text: &str) {
        self.notify_with(title, text, || None);
    }

    /// Like [`App::notify`], with a toast made by `toast` (a picture of the result). `toast`
    /// runs only when the notification will be shown, on the calling thread; when it gives
    /// nothing, the plain balloon is shown.
    pub fn notify_with(
        &self,
        title: &str,
        text: &str,
        toast: impl FnOnce() -> Option<toast::Toast>,
    ) {
        if !self.engine.config().notifications {
            return;
        }
        {
            let mut last = self.last_balloon.lock().unwrap_or_else(|e| e.into_inner());
            if last.is_some_and(|t| t.elapsed() < BALLOON_MIN_INTERVAL) {
                return;
            }
            *last = Some(Instant::now());
        }
        let notice = Notice {
            title: title.into(),
            text: text.into(),
            toast: toast(),
        };
        *self.balloon.lock().unwrap_or_else(|e| e.into_inner()) = Some(notice);
        self.post(WM_BALLOON);
    }

    pub fn take_balloon(&self) -> Option<Notice> {
        self.balloon
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
    }

    pub fn watched_count(&self) -> usize {
        self.watchers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .len()
    }

    pub fn status_json(&self) -> serde_json::Value {
        let s = self.engine.status(self.queue.stats(), self.watched_count());
        serde_json::to_value(s).unwrap_or_default()
    }

    /// (Re)start folder watchers from the current config.
    pub fn restart_watchers(&self) {
        let cfg = self.engine.config();
        let mut w = self.watchers.lock().unwrap_or_else(|e| e.into_inner());
        w.stop();
        let engine = self.engine.clone();
        *w = watcher::start(
            &cfg,
            &self.queue,
            Arc::new(move |r, p| engine.is_known(r, p)),
        );
    }

    pub fn take_pending_context(&self) -> Option<Vec<PathBuf>> {
        self.pending_context
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
    }

    /// Applies a validated config: engine, queue bound, workers, watchers, start-with-Windows,
    /// and the Explorer context menu entries (removed when turned off).
    pub fn apply_config(self: &Arc<Self>, cfg: Config) {
        self.queue.set_limit(cfg.resources.queue_limit as usize);
        let want = cfg.resources.workers as usize;
        let startup_wanted = cfg.startup;
        if let Err(e) = context_menu::apply(&cfg) {
            log::warn(&format!("context menu not updated: {e}"));
        }
        self.engine.set_config(cfg);
        while self.dispatchers.load(Ordering::Relaxed) < want {
            self.dispatchers.fetch_add(1, Ordering::Relaxed);
            let (engine, queue) = (self.engine.clone(), self.queue.clone());
            std::thread::Builder::new()
                .name("dispatch".into())
                .spawn(move || engine.dispatch(&queue))
                .ok();
        }
        self.restart_watchers();
        if startup_wanted != startup::is_enabled()
            && let Ok(exe) = std::env::current_exe()
            && let Err(e) = startup::set(startup_wanted, &exe)
        {
            log::warn(&format!("start-with-Windows not changed: {e}"));
        }
        self.post(WM_RELOADED);
    }

    pub fn reload_from_disk(self: &Arc<Self>) -> Result<(), String> {
        let cfg = Config::load(&self.cfg_path)?;
        self.apply_config(cfg);
        Ok(())
    }

    /// Re-scan every watched folder for files created while we were not listening (after sleep).
    pub fn reconcile_all(&self) {
        let since = std::time::SystemTime::now() - Duration::from_secs(300);
        for r in self.engine.config().folders.iter().filter(|r| r.enabled) {
            self.queue.mark_overflow(&r.path, since);
        }
    }

    /// Pauses some areas. Running work finishes normally; nothing new starts in a paused area,
    /// and its queued work waits. A timed pause ends by itself; a pause until the user resumes
    /// is saved so it survives a restart.
    pub fn pause(self: &Arc<Self>, areas: &[Area], hold: Hold) {
        self.queue.pause(areas, hold);
        let generation = self.pause_gen.fetch_add(1, Ordering::Relaxed) + 1;
        self.save_pauses();
        log::info(&format!("paused {} {}", areas_text(areas), hold_text(hold)));
        if let Hold::Until(end) = hold {
            let app = self.clone();
            std::thread::Builder::new()
                .name("pause-timer".into())
                .spawn(move || {
                    let left = end.saturating_duration_since(Instant::now());
                    std::thread::sleep(left + Duration::from_millis(50));
                    if app.pause_gen.load(Ordering::Relaxed) == generation {
                        log::info("timed pause ended; resumed");
                    }
                    app.post(WM_STATE);
                })
                .ok();
        }
        self.post(WM_STATE);
    }

    /// Ends the pause of some areas, timed or not.
    pub fn resume(&self, areas: &[Area]) {
        self.queue.resume(areas);
        self.pause_gen.fetch_add(1, Ordering::Relaxed);
        self.save_pauses();
        log::info(&format!("resumed {}", areas_text(areas)));
        self.post(WM_STATE);
    }

    fn save_pauses(&self) {
        let kept: Vec<Area> = Area::ALL
            .into_iter()
            .filter(|a| self.queue.hold(*a) == Some(Hold::Resume))
            .collect();
        let path = self.engine.data_dir.join(PAUSE_FILE);
        let result = if kept.is_empty() {
            match std::fs::remove_file(&path) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
                _ => Ok(()),
            }
        } else {
            std::fs::write(&path, serde_json::to_vec(&kept).unwrap_or_default())
        };
        if let Err(e) = result {
            log::warn(&format!("could not save the pause: {e}"));
        }
    }

    /// Puts back a pause the user chose to keep until they resume.
    fn restore_pauses(&self) {
        let path = self.engine.data_dir.join(PAUSE_FILE);
        let Ok(bytes) = std::fs::read(&path) else {
            return;
        };
        let areas: Vec<Area> = serde_json::from_slice(&bytes).unwrap_or_default();
        if !areas.is_empty() {
            self.queue.pause(&areas, Hold::Resume);
            log::info(&format!("still paused: {}", areas_text(&areas)));
        }
    }

    /// What is paused and until when, in plain words; `None` when nothing is paused.
    pub fn pause_summary(&self) -> Option<String> {
        let mut groups: Vec<(Hold, Vec<Area>)> = Vec::new();
        for a in Area::ALL {
            let Some(h) = self.queue.hold(a) else {
                continue;
            };
            match groups.iter_mut().find(|(g, _)| *g == h) {
                Some((_, areas)) => areas.push(a),
                None => groups.push((h, vec![a])),
            }
        }
        if groups.is_empty() {
            return None;
        }
        let parts: Vec<String> = groups
            .iter()
            .map(|(h, areas)| {
                if areas.len() == Area::ALL.len() {
                    format!("Paused {}", hold_text(*h))
                } else {
                    let mut who = areas_text(areas);
                    if let Some(c) = who.get(..1) {
                        who = c.to_uppercase() + &who[1..];
                    }
                    format!("{who} paused {}", hold_text(*h))
                }
            })
            .collect();
        Some(parts.join("; "))
    }

    /// One line for the tray menu and the progress window: what MediaCompact is doing now.
    pub fn status_line(&self) -> String {
        let s = self.engine.status(self.queue.stats(), self.watched_count());
        let (t, _) = self.progress.totals();
        let pause = self.pause_summary();
        let watching = match s.watched_folders {
            0 => String::new(),
            1 => ", watching 1 folder".into(),
            n => format!(", watching {n} folders"),
        };
        let base = match s.state.as_str() {
            "paused" => {
                let what = pause.unwrap_or_else(|| "Paused".into());
                return if t.total > 0 && t.active() {
                    format!("{what}. {} of {} done", t.finished, t.total)
                } else {
                    what
                };
            }
            "suspended" => format!("Waiting: {}", s.reason.unwrap_or_default()),
            _ if t.active() && t.total > 0 => {
                format!("Compressing: {} of {} done", t.finished, t.total)
            }
            "monitoring" => "Compressing...".into(),
            _ => format!("Up to date{watching}"),
        };
        match pause {
            Some(p) => format!("{base}. {p}"),
            None => base,
        }
    }

    /// Queues a Compress File or Folder batch. Its items show in the progress window, can be
    /// paused, reordered, removed or stopped there, and wait while batches are paused. Returns
    /// how many files were accepted (a file already waiting is not queued twice).
    /// `rule` holds the settings chosen in the Compress folders window (`None`: the defaults).
    pub fn start_batch(
        &self,
        paths: Vec<PathBuf>,
        show_result: bool,
        rule: Option<Arc<FolderRule>>,
    ) -> usize {
        let items = paths.into_iter().map(|p| (p, rule.clone())).collect();
        self.start_batch_with(items, show_result)
    }

    /// Queues one batch whose files may each bring their own folder's settings (Compress
    /// folders with several folders), so the whole run ends with one summary.
    pub fn start_batch_with(
        &self,
        items: Vec<(PathBuf, Option<Arc<FolderRule>>)>,
        show_result: bool,
    ) -> usize {
        self.queue_batch(items, show_result, false)
    }
    /// Queues files the user added by hand (dropped on the progress window, picked with Compress
    /// Files). Nothing is changed while compressing; when the run ends the user is asked what to
    /// do with the originals, or the saved choice (`drop_originals`) is applied.
    pub fn start_batch_asking(&self, paths: Vec<PathBuf>, show_result: bool) -> usize {
        let items = paths.into_iter().map(|p| (p, None)).collect();
        self.queue_batch(items, show_result, true)
    }
    fn queue_batch(
        &self,
        items: Vec<(PathBuf, Option<Arc<FolderRule>>)>,
        show_result: bool,
        ask_originals: bool,
    ) -> usize {
        let id = self.next_batch.fetch_add(1, Ordering::Relaxed) + 1;
        if items.is_empty() {
            return 0;
        }
        let epoch = self.batch_epoch.load(Ordering::Relaxed);
        self.batches
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(
                id,
                BatchRun {
                    left: 0,
                    reports: Vec::new(),
                    show_result,
                    open: true,
                    ask_originals,
                },
            );
        let mut accepted = 0;
        for (p, rule) in items {
            // Adding one file and Stop all never overlap, so Stop all either removes this job
            // from the queue or the next pass sees the new epoch and stops adding.
            let adding = self.batch_lock.lock().unwrap_or_else(|e| e.into_inner());
            if self.batch_epoch.load(Ordering::Relaxed) != epoch {
                break;
            }
            {
                let mut batches = self.batches.lock().unwrap_or_else(|e| e.into_inner());
                let Some(run) = batches.get_mut(&id) else {
                    break;
                };
                // Count the item before pushing: a fast worker may finish it immediately.
                run.left += 1;
            }
            let mut job = Job::new(p, Origin::Batch { id }, Duration::ZERO);
            job.rule = rule;
            if self.queue.push(job) == Push::Queued {
                accepted += 1;
            } else {
                let mut batches = self.batches.lock().unwrap_or_else(|e| e.into_inner());
                if let Some(run) = batches.get_mut(&id) {
                    run.left = run.left.saturating_sub(1);
                }
            }
            drop(adding);
        }
        {
            let mut batches = self.batches.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(run) = batches.get_mut(&id) {
                run.open = false;
            }
            let finished = batches.get(&id).is_some_and(|r| r.left == 0);
            drop(batches);
            if finished {
                self.batch_item_done(id, None);
            }
        }
        self.post(WM_STATE);
        accepted
    }

    /// One item of a batch finished (`Some`) or was removed (`None`). The last one shows the
    /// summary, unless the progress window already shows it.
    fn batch_item_done(&self, id: u64, report: Option<&Report>) {
        let finished = {
            let mut batches = self.batches.lock().unwrap_or_else(|e| e.into_inner());
            let Some(run) = batches.get_mut(&id) else {
                return;
            };
            run.left = run.left.saturating_sub(1);
            if let Some(r) = report {
                run.reports.push(r.clone());
            }
            if run.left > 0 || run.open {
                return;
            }
            batches.remove(&id)
        };
        if let Some(run) = finished {
            let summary = (run.show_result && !run.reports.is_empty() && !progress_ui::is_open())
                .then(|| summarize(&run.reports));
            let items = if run.ask_originals {
                originals_of(&run.reports)
            } else {
                Vec::new()
            };
            if summary.is_some() || !items.is_empty() {
                std::thread::spawn(move || {
                    if let Some(text) = summary {
                        win::info(std::ptr::null_mut(), &text, "MediaCompact");
                    }
                    if !items.is_empty() {
                        settle_originals(items);
                    }
                });
            }
        }
    }

    fn removed_jobs(&self, jobs: &[Job]) {
        for j in jobs {
            if let Origin::Batch { id } = j.origin {
                self.batch_item_done(id, None);
            }
        }
        self.post(WM_STATE);
    }

    /// Removes waiting items; they will not run.
    pub fn remove_waiting(&self, paths: &[PathBuf]) {
        let jobs = self.queue.remove(paths);
        self.removed_jobs(&jobs);
    }

    /// Stops the given running items. Their result shows as "Stopped".
    pub fn stop_running(&self, paths: &[PathBuf]) {
        for p in paths {
            self.progress.stop_requested(p);
            // A file the queue no longer knows has finished: a stop for it would only linger.
            if self.queue.contains(p) {
                self.engine.cancel(p);
            }
        }
        self.post(WM_STATE);
    }
    /// Runs finished rows again (`ids` are their rows, `paths` their files; a skipped one is
    /// forced). Each file keeps the origin and settings it had; the batch totals are kept.
    pub fn retry(&self, ids: &[u64], paths: &[(PathBuf, bool)]) -> usize {
        self.progress.reopen(ids);
        let mut queued = 0;
        let mut plain = Vec::new();
        for (p, force) in paths {
            let known = self
                .retry_info
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(&crate::queue::path_key(p));
            let Some((origin, rule)) = known else {
                plain.push(p.clone());
                continue;
            };
            let mut job = Job::new(p.clone(), origin, Duration::ZERO);
            job.rule = rule;
            job.force = *force;
            if self.queue.push(job) == Push::Queued {
                queued += 1;
            }
        }
        if !plain.is_empty() {
            queued += self.start_batch(plain, false, None);
        }
        self.progress.reopen_done();
        self.post(WM_STATE);
        queued
    }
    /// Stops the given running items and takes them off the list once they have stopped.
    pub fn remove_running(&self, paths: &[PathBuf]) {
        for p in paths {
            self.progress.remove_when_stopped(p);
            self.engine.cancel(p);
        }
        self.post(WM_STATE);
    }

    /// Stops everything: removes all waiting items and stops the running ones. Watching goes on.
    pub fn stop_all(&self) {
        let (jobs, running): (Vec<Job>, Vec<PathBuf>) = {
            // Stop batches that are still adding files: bumping the epoch makes their loop
            // quit, and holding the lock keeps one file from slipping in after the clear.
            let _adding = self.batch_lock.lock().unwrap_or_else(|e| e.into_inner());
            self.batch_epoch.fetch_add(1, Ordering::Relaxed);
            let jobs = self.queue.clear_waiting();
            self.removed_jobs(&jobs);
            let running = self
                .progress
                .snapshot()
                .items
                .into_iter()
                .filter(|i| i.is_running())
                .map(|i| i.path)
                .collect::<Vec<PathBuf>>();
            // A job a worker has just taken may not show as running yet: stop those too.
            let mut running = running;
            for p in self.queue.in_flight_paths() {
                if !running.iter().any(|r| crate::queue::same_path(r, &p)) {
                    running.push(p);
                }
            }
            (jobs, running)
        };
        self.stop_running(&running);
        log::info(&format!(
            "stopped by the user: {} waiting removed, {} running stopped",
            jobs.len(),
            running.len()
        ));
    }

    /// What the tray icon should show.
    pub fn tray_state(&self) -> TrayState {
        let (totals, attention) = self.progress.totals();
        if attention {
            return TrayState::Attention;
        }
        let q = self.queue.stats();
        let busy = totals.active() || q.queued + q.in_flight > 0;
        if q.paused {
            return TrayState::Paused;
        }
        if self.engine.suspended_reason().is_some() && busy {
            return TrayState::Waiting;
        }
        if q.in_flight > 0 || totals.running > 0 {
            TrayState::Working
        } else {
            TrayState::Idle
        }
    }
}

/// "everything", or the areas joined in plain words ("clipboard and watched folders").
pub fn areas_text(areas: &[Area]) -> String {
    if Area::ALL.iter().all(|a| areas.contains(a)) {
        return "everything".into();
    }
    let names: Vec<&str> = areas.iter().map(|a| a.label()).collect();
    match names.as_slice() {
        [] => String::new(),
        [one] => (*one).into(),
        [rest @ .., last] => format!("{} and {last}", rest.join(", ")),
    }
}

/// When a pause ends, in plain words.
pub fn hold_text(hold: Hold) -> String {
    match hold {
        Hold::Until(t) => format!(
            "until {}",
            win::clock_after(t.saturating_duration_since(Instant::now()))
        ),
        Hold::Restart => "until MediaCompact restarts".into(),
        Hold::Resume => "until you resume".into(),
    }
}

fn areas_arg(only: Option<&str>) -> Result<Vec<Area>, String> {
    match only {
        None => Ok(Area::ALL.to_vec()),
        Some(name) => Area::parse(name)
            .map(|a| vec![a])
            .ok_or_else(|| format!("unknown area {name:?}: use clipboard, folders or batches")),
    }
}

/// Hands unused pages back to Windows. Called when the settings window closes and when the queue
/// runs dry, so the resident size drops back to the idle level after any burst of activity.
pub fn trim_working_set() {
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, SetProcessWorkingSetSize};
    // SAFETY: (-1, -1) asks the system to trim the current process; no pointers involved.
    unsafe { SetProcessWorkingSetSize(GetCurrentProcess(), usize::MAX, usize::MAX) };
}

pub fn summarize(reports: &[Report]) -> String {
    let n = |s: &str| reports.iter().filter(|r| r.status == s).count();
    let (orig, out): (u64, u64) =
        reports
            .iter()
            .filter(|r| r.status == "compressed")
            .fold((0, 0), |a, r| {
                (
                    a.0 + r.original_bytes.unwrap_or(0),
                    a.1 + r.output_bytes.unwrap_or(0),
                )
            });
    let mut text = format!(
        "{} compressed, {} skipped, {} deferred, {} errors.\n",
        n("compressed"),
        n("skipped"),
        n("deferred"),
        n("error")
    );
    if n("compressed") > 0 {
        text += &format!(
            "\n{} -> {} (transfer size; originals are kept)\n",
            win::human(orig),
            win::human(out)
        );
    }
    for r in reports.iter().filter(|r| r.status != "compressed").take(6) {
        let name = Path::new(&r.source)
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        text += &format!("\n{name}: {}", r.reason.as_deref().unwrap_or(&r.status));
    }
    text
}

/// An original with the hashes saved for it, and its smaller copy with its own.
type OriginalPair = (PathBuf, String, PathBuf, String);

/// Every verified result whose original can be checked against its copy and moved.
fn originals_of(reports: &[Report]) -> Vec<OriginalPair> {
    reports
        .iter()
        .filter(|r| r.status == "compressed" && r.verified && !r.dry_run)
        .filter_map(|r| {
            let (src, out) = (PathBuf::from(&r.source), PathBuf::from(r.output.as_ref()?));
            (!crate::queue::same_path(&src, &out)).then_some(())?;
            Some((src, r.source_hash.clone()?, out, r.output_hash.clone()?))
        })
        .collect()
}

/// Applies the saved choice for the originals of a run, or asks.
fn settle_originals(items: Vec<OriginalPair>) {
    let Some(app) = APP.get() else {
        return;
    };
    match app.engine.config().drop_originals {
        config::DropOriginals::Keep => {}
        config::DropOriginals::RecycleBin => {
            let (done, failed) = move_to_bin(app, &items);
            log::info(&format!(
                "originals moved to the Recycle Bin: {done} done, {} kept",
                failed.len()
            ));
        }
        config::DropOriginals::Ask => ask_originals(app, &items),
    }
}

/// Moves originals to the Recycle Bin after the engine checks each pair. Returns how many were
/// moved and why the others stayed.
fn move_to_bin(app: &Arc<App>, items: &[OriginalPair]) -> (usize, Vec<String>) {
    let (mut done, mut failed) = (0, Vec::new());
    for (src, sh, out, oh) in items {
        match app.engine.recycle_original(src, sh, out, oh) {
            Ok(()) => done += 1,
            Err(e) => failed.push(format!(
                "{}: {e}",
                src.file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default()
            )),
        }
    }
    progress_ui::refresh_if_open();
    (done, failed)
}

/// Asks what to do with the originals; the safe answer (keep both) is the default button.
fn ask_originals(app: &Arc<App>, items: &[OriginalPair]) {
    use windows_sys::Win32::UI::WindowsAndMessaging::{IDNO, MB_DEFBUTTON2, MB_YESNOCANCEL};
    let none = std::ptr::null_mut();
    let n = items.len();
    let s = if n == 1 { "" } else { "s" };
    let bytes: u64 = items
        .iter()
        .filter_map(|i| std::fs::metadata(&i.0).ok())
        .map(|m| m.len())
        .sum();
    let text = format!(
        "{n} picture{s} compressed. Nothing was changed: the smaller cop{} saved next to the original{s}.\n\nWhat should happen to the {n} original{s} ({})?\n\nYes: move the original{s} to the Recycle Bin (you can restore {})\nNo: keep both the original{s} and the smaller cop{}\nCancel: decide later",
        if n == 1 { "y is" } else { "ies are" },
        win::human(bytes),
        if n == 1 { "it" } else { "them" },
        if n == 1 { "y" } else { "ies" },
    );
    let flags = MB_YESNOCANCEL | MB_DEFBUTTON2 | win::MB_ICONQUESTION | win::MB_SETFOREGROUND;
    let answer = win::message_box(none, &text, "MediaCompact: originals", flags);
    let choice = if answer == win::IDYES {
        let (done, failed) = move_to_bin(app, items);
        let mut msg = format!(
            "Moved {done} original{} to the Recycle Bin.",
            if done == 1 { "" } else { "s" }
        );
        if !failed.is_empty() {
            msg += &format!(
                "\n\nKept in place because they could not be checked or moved:\n{}",
                failed
                    .iter()
                    .take(8)
                    .cloned()
                    .collect::<Vec<_>>()
                    .join("\n")
            );
        }
        win::info(none, &msg, "MediaCompact: originals");
        config::DropOriginals::RecycleBin
    } else if answer == IDNO {
        config::DropOriginals::Keep
    } else {
        return; // Cancel: decide later
    };
    let what = if choice == config::DropOriginals::RecycleBin {
        "move the originals to the Recycle Bin"
    } else {
        "keep the originals"
    };
    let text = format!(
        "Do this every time, without asking?\n\nFrom now on MediaCompact will {what} after pictures you add yourself. You can change this in Settings."
    );
    if win::ask(none, &text, "MediaCompact: originals") {
        let mut cfg = (*app.engine.config()).clone();
        cfg.drop_originals = choice;
        match cfg.validate().and_then(|()| cfg.save(&app.cfg_path)) {
            Ok(()) => app.apply_config(cfg),
            Err(e) => log::warn(&format!("could not save the choice: {e}")),
        }
    }
}

fn on_job_done(app: &Arc<App>, job: &Job, rep: &Report) {
    let attention_before = app.progress.attention();
    app.progress.finished(&job.path, rep);
    {
        let key = crate::queue::path_key(&job.path);
        let mut info = app.retry_info.lock().unwrap_or_else(|e| e.into_inner());
        if rep.status == "compressed" {
            info.remove(&key);
        } else {
            if info.len() >= 5000 {
                info.clear();
            }
            info.insert(key, (job.origin.clone(), job.rule.clone()));
        }
    }
    let attention_tripped = !attention_before && app.progress.attention();
    if let Origin::Batch { id } = job.origin {
        app.batch_item_done(id, Some(rep));
    }
    let cfg = app.engine.config();
    let mut ready_as_file = false;
    if let Origin::Clipboard { seq } = job.origin {
        let as_file = cfg.clipboard.paste_as_file;
        let mut keep_source = cfg.clipboard.save_original;
        let output = rep.output.as_deref().map(Path::new);
        let publish = match rep.status.as_str() {
            "compressed" if as_file || cfg.clipboard.mode == config::ClipboardMode::Replace => {
                output
            }
            "skipped" if as_file => output.or(Some(job.path.as_path())),
            _ => None,
        };
        if cfg.clipboard.enabled
            && let Some(path) = publish
        {
            match clipboard::replace_image(app, seq, path, as_file) {
                Ok(true) => {
                    log::info("clipboard image replaced");
                    ready_as_file = as_file;
                    keep_source |= path == job.path;
                }
                Ok(false) => log::info("clipboard changed meanwhile: not replaced"),
                Err(e) => log::warn(&format!("clipboard replace failed: {e}")),
            }
        }
        if !keep_source {
            let _ = std::fs::remove_file(&job.path);
        }
    }
    let is_clip = matches!(job.origin, Origin::Clipboard { .. });
    match rep.status.as_str() {
        // Only compressed clipboard pictures get a per-picture notice (with preview): skipped
        // captures stay quiet, and folder/batch results are in the progress window and Recent menu.
        "compressed" if is_clip => notify_optimized(app, rep, ready_as_file),
        "error" if !matches!(job.origin, Origin::Batch { .. }) => {
            let name = Path::new(&rep.source)
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            app.notify(
                "Could not compress a picture",
                &format!("{name}: {}", rep.reason.as_deref().unwrap_or("it failed")),
            );
        }
        _ => {}
    }
    if attention_tripped {
        app.notify(
            "Several pictures could not be compressed",
            "Click the MediaCompact icon to see which ones and why.",
        );
    }
    app.post(WM_STATE);
    if app.queue.is_idle() {
        trim_working_set();
    }
}

/// "Image optimized": sizes before and after, what was saved, and a picture of the result
/// when Windows can show one (see [`toast`]).
fn notify_optimized(app: &Arc<App>, rep: &Report, ready_as_file: bool) {
    const TITLE: &str = "Image optimized";
    let name = Path::new(&rep.source)
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let sizes = toast::size_line(
        rep.original_bytes.unwrap_or(0),
        rep.output_bytes.unwrap_or(0),
        rep.saved_percent.unwrap_or(0.0),
    );
    let mut notes: Vec<&str> = rep.reason.as_deref().into_iter().collect();
    if ready_as_file {
        notes.push("Press Ctrl+V in a folder to paste the file.");
    }
    let text: String = std::iter::once(format!("{name}: {sizes}"))
        .chain(notes.iter().map(|n| n.to_string()))
        .collect::<Vec<_>>()
        .join("\n");
    let fits = match (rep.width, rep.height) {
        (Some(w), Some(h)) => u64::from(w) * u64::from(h) <= toast::PREVIEW_MAX_PIXELS,
        _ => true,
    };
    let picture = rep.output.as_deref().filter(|_| fits).map(PathBuf::from);
    app.notify_with(TITLE, &text, || {
        let dir = toast::preview_dir(&app.engine.data_dir);
        let image = match toast::make_preview(&picture?, &dir) {
            Ok(p) => p,
            Err(e) => {
                log::warn(&format!("no notification preview: {e}"));
                return None;
            }
        };
        let mut lines = vec![sizes.clone()];
        if !notes.is_empty() {
            lines.push(notes.join(" "));
        }
        Some(toast::Toast {
            title: TITLE.into(),
            lines,
            attribution: name.clone(),
            image,
        })
    });
}

fn handle_ipc(app: &Arc<App>, req: Req) -> Resp {
    let ov = |reduction: Option<u32>,
              force: bool,
              mode: &Option<String>,
              format: &Option<String>,
              effort: &Option<String>,
              output: &Option<PathBuf>,
              dry_run: bool| Overrides {
        mode: mode
            .as_deref()
            .and_then(config::Mode::parse)
            .or(reduction.map(|_| config::Mode::Reduced)),
        reduction,
        force,
        format: format.as_deref().and_then(config::Format::parse),
        effort: effort.as_deref().and_then(config::Effort::parse),
        out_dir: output.clone(),
        dry_run,
    };
    match req {
        Req::Status => Resp {
            status: Some(app.status_json()),
            ..Resp::ok()
        },
        Req::Pause {
            minutes,
            until,
            only,
        } => {
            let areas = match areas_arg(only.as_deref()) {
                Ok(a) => a,
                Err(e) => return Resp::err(e),
            };
            let hold = match (minutes, until.as_deref()) {
                (Some(m), None) if (1..=1440).contains(&m) => {
                    Hold::Until(Instant::now() + Duration::from_secs(u64::from(m) * 60))
                }
                (None, None | Some("restart")) => Hold::Restart,
                (None, Some("resume")) => Hold::Resume,
                _ => {
                    return Resp::err("pause takes --minutes 1-1440, or --until restart or resume");
                }
            };
            app.pause(&areas, hold);
            Resp {
                message: Some(format!("paused {} {}", areas_text(&areas), hold_text(hold))),
                ..Resp::ok()
            }
        }
        Req::Resume { only } => {
            let areas = match areas_arg(only.as_deref()) {
                Ok(a) => a,
                Err(e) => return Resp::err(e),
            };
            app.resume(&areas);
            Resp {
                message: Some(format!("resumed {}", areas_text(&areas))),
                ..Resp::ok()
            }
        }
        Req::Compress {
            path,
            format,
            mode,
            reduction,
            force,
            effort,
            output,
            dry_run,
        } => {
            if app.queue.is_paused(Area::Batches) {
                return Resp::err("compression is paused; run `mediacompact resume`");
            }
            let r = app.engine.run_manual(
                &path,
                &ov(reduction, force, &mode, &format, &effort, &output, dry_run),
            );
            app.post(WM_STATE);
            Resp {
                reports: vec![r],
                ..Resp::ok()
            }
        }
        Req::Batch {
            folder,
            recursive,
            format,
            mode,
            reduction,
            force,
            effort,
            output,
            dry_run,
        } => {
            if app.queue.is_paused(Area::Batches) {
                return Resp::err("compression is paused; run `mediacompact resume`");
            }
            let rule = FolderRule {
                recursive,
                ..FolderRule::new(folder.display().to_string())
            };
            let mut files = Vec::new();
            crate::engine::scan(&rule, &folder, &mut files);
            files.sort();
            let ov = ov(reduction, force, &mode, &format, &effort, &output, dry_run);
            let reports = files
                .iter()
                .map(|f| app.engine.run_manual(f, &ov))
                .collect();
            app.post(WM_STATE);
            Resp {
                reports,
                ..Resp::ok()
            }
        }
        Req::Context {
            action,
            paths,
            recursive,
        } => match action.as_str() {
            "options" => {
                *app.pending_context
                    .lock()
                    .unwrap_or_else(|e| e.into_inner()) = Some(paths);
                app.post(WM_CONTEXT_OPTIONS);
                Resp::ok()
            }
            "compress" | "folder" => {
                let cfg = app.engine.config();
                let rec = recursive.unwrap_or(cfg.context_menu.recursive_folders);
                let rule = context_menu::quick_rule(&cfg);
                let accepted = context_menu::start_batch(app, &paths, rec, rule);
                app.post(WM_STATE);
                if accepted == 0 {
                    Resp::err("No supported pictures were found in the selected items")
                } else {
                    Resp {
                        message: Some(format!("queued {accepted} picture(s)")),
                        ..Resp::ok()
                    }
                }
            }
            other => Resp::err(format!("unknown context action {other:?}")),
        },
        Req::CacheClean => Resp::with_clean(&app.engine.maintenance()),
        Req::Reload => match app.reload_from_disk() {
            Ok(()) => Resp::ok(),
            Err(e) => Resp::err(e),
        },
        Req::Settings => {
            app.post(WM_SETTINGS);
            Resp::ok()
        }
        Req::StopAll => {
            app.stop_all();
            Resp {
                message: Some("stopped all compression".into()),
                ..Resp::ok()
            }
        }
        Req::Exit => {
            app.post(WM_EXIT);
            Resp {
                message: Some("exiting".into()),
                ..Resp::ok()
            }
        }
    }
}

/// First run: three plain questions, then the config is written. Nothing is monitored before this.
fn first_run_wizard(cfg_path: &Path) -> Config {
    let mut cfg = Config::default();
    let none = std::ptr::null_mut();
    if std::env::var_os("MEDIACOMPACT_NO_WIZARD").is_some() {
        return cfg;
    }
    win::info(
        none,
        "MediaCompact makes smaller, verified copies of your screenshots and images.\n\
         Originals are never changed or deleted, and nothing leaves your computer.\n\n\
         A few quick questions follow. You can change everything later in Settings.",
        "Welcome to MediaCompact",
    );
    if let Some(dir) = win::screenshots_folder().filter(|d| d.is_dir())
        && win::ask(
            none,
            &format!("Watch your Screenshots folder?\n\n{}", dir.display()),
            "MediaCompact setup",
        )
    {
        cfg.folders.push(FolderRule::new(dir.display().to_string()));
    }
    cfg.clipboard.enabled = win::ask(
        none,
        "Also optimize images you copy to the clipboard?\n\nYour clipboard is left unchanged; the smaller copy is kept in a cache.",
        "MediaCompact setup",
    );
    cfg.startup = win::ask(
        none,
        "Start MediaCompact when you sign in to Windows?",
        "MediaCompact setup",
    );
    if let Err(e) = cfg.save(cfg_path) {
        win::message_box(
            none,
            &format!("Could not save settings: {e}"),
            "MediaCompact",
            win::MB_ICONWARNING,
        );
    }
    cfg
}

pub fn run_tray() -> i32 {
    // Single instance: a second launch just opens the running instance's settings.
    let mut name = String::from("Local\\MediaCompact.SingleInstance");
    if let Some(id) = ipc::test_instance_id() {
        name.push_str(&format!(".test-{id}"));
    }
    let name = win::wide(name);
    // SAFETY: NUL-terminated name; the handle lives for the whole process.
    let mutex = unsafe { CreateMutexW(std::ptr::null(), 0, name.as_ptr()) };
    if mutex.is_null() || unsafe { GetLastError() } == ERROR_ALREADY_EXISTS {
        let _ = ipc::call(&Req::Settings);
        if !mutex.is_null() {
            unsafe { CloseHandle(mutex) };
        }
        return 0;
    }

    let data = config::data_dir();
    let _ = std::fs::create_dir_all(&data);
    #[cfg(debug_assertions)]
    install_crash_trace();
    let cfg_path = config::default_config_path();
    let first_run = !cfg_path.exists();
    let (cfg, invalid) = if first_run {
        (first_run_wizard(&cfg_path), None)
    } else {
        match Config::load(&cfg_path) {
            Ok(c) => (c, None),
            Err(e) => (Config::default(), Some(e)),
        }
    };
    if let Some(e) = &invalid {
        win::message_box(
            std::ptr::null_mut(),
            &format!(
                "Your settings file is not valid, so MediaCompact is running with defaults and your file was not changed.\n\n{e}\n\nFix the file or open Settings (saving makes a backup copy first)."
            ),
            "MediaCompact",
            win::MB_ICONWARNING,
        );
    }

    let engine = Engine::new(data, cfg.clone());
    let queue = Arc::new(Queue::new(cfg.resources.queue_limit as usize));
    let app = Arc::new(App {
        engine: engine.clone(),
        queue: queue.clone(),
        cfg_path,
        hwnd: AtomicIsize::new(0),
        self_seq: AtomicU32::new(0),
        pasted_file: Mutex::new(None),
        watchers: Mutex::new(watcher::Watchers::default()),
        balloon: Mutex::new(None),
        last_balloon: Mutex::new(None),
        dispatchers: AtomicUsize::new(0),
        pause_gen: AtomicU64::new(0),
        progress: Arc::new(Tracker::new()),
        batches: Mutex::new(std::collections::HashMap::new()),
        next_batch: AtomicU64::new(0),
        batch_lock: Mutex::new(()),
        batch_epoch: AtomicU64::new(0),
        retry_info: Mutex::new(RetryInfo::new()),
        config_was_invalid: invalid.is_some(),
        pending_context: Mutex::new(None),
    });
    let _ = APP.set(app.clone());
    app.restore_pauses();
    let tracker = app.progress.clone();
    let stops = app.engine.clone();
    queue.set_observer(Arc::new(move |e: QueueEvent| {
        if let QueueEvent::Queued(p, _) = &e {
            stops.forget_stop(p); // a stop asked for an earlier run of this file is over
        }
        tracker.on_queue(&e);
        if let Some(a) = APP.get()
            && matches!(e, QueueEvent::Started(_) | QueueEvent::Removed(_))
        {
            a.post(WM_STATE); // the tray icon and status line show work in progress
        }
    }));

    let hook_app = app.clone();
    engine.set_hook(Arc::new(move |job, rep| on_job_done(&hook_app, job, rep)));

    let code = tray::run(&app);

    // Exit: cancel running work, remove half-written files, stop watchers.
    app.queue.shutdown();
    app.engine.cancel_all();
    app.watchers
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .stop();
    log::info("exit");
    code
}

/// Spawned from the tray after the window exists.
pub fn start_background(app: &Arc<App>) {
    // Notification previews from an earlier run are no longer shown anywhere.
    toast::clear_previews(&app.engine.data_dir);
    let cfg = app.engine.config();
    app.apply_config((*cfg).clone());
    let maint = app.engine.clone();
    std::thread::spawn(move || {
        maint.maintenance();
    });
    let ipc_app = app.clone();
    std::thread::Builder::new()
        .name("ipc".into())
        .spawn(move || {
            let handler_app = ipc_app.clone();
            if let Err(e) = ipc::serve(Arc::new(move |req| handle_ipc(&handler_app, req))) {
                log::warn(&format!("IPC stopped: {e}"));
            }
        })
        .ok();
    log::info("started");
}

/// Debug builds only: write a backtrace next to the data folder if the process hits an access
/// violation, to make native crashes diagnosable during development.
#[cfg(debug_assertions)]
pub fn install_crash_trace() {
    use windows_sys::Win32::System::Diagnostics::Debug::{
        AddVectoredExceptionHandler, EXCEPTION_POINTERS,
    };
    unsafe extern "system" fn handler(info: *mut EXCEPTION_POINTERS) -> i32 {
        // SAFETY: the OS passes a valid EXCEPTION_POINTERS.
        let code = unsafe { (*(*info).ExceptionRecord).ExceptionCode };
        if code as u32 == 0xC000_0005 {
            let bt = std::backtrace::Backtrace::force_capture();
            let _ = std::fs::write(config::data_dir().join("crash.txt"), format!("{bt}"));
        }
        0 // EXCEPTION_CONTINUE_SEARCH
    }
    // SAFETY: registering a process-wide handler once.
    unsafe { AddVectoredExceptionHandler(1, Some(handler)) };
}
