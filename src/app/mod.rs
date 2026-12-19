//! The tray application: one hidden window owns the tray icon, clipboard listener, hotkey and
//! power notifications; background threads run the queue, folder watchers and the IPC pipe.
//! The message loop blocks in `GetMessageW`, so an idle app uses no CPU.

pub mod clipboard;
pub mod icon;
pub mod rules;
pub mod settings;
pub mod startup;
pub mod tray;
pub mod ui;
pub mod watcher;
pub mod win;

use crate::config::{self, Config, FolderRule};
use crate::engine::{Engine, Overrides};
use crate::ipc::{self, Req, Resp};
use crate::job::Report;
use crate::queue::{Area, Hold, Job, Origin, Queue};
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

const BALLOON_MIN_INTERVAL: Duration = Duration::from_secs(15);
/// Areas paused until the user resumes, kept across restarts (data folder).
const PAUSE_FILE: &str = "pause.json";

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
    balloon: Mutex<Option<(String, String)>>,
    last_balloon: Mutex<Option<Instant>>,
    dispatchers: AtomicUsize,
    /// Bumped on every pause or resume, so a pause timer knows whether its pause still stands.
    pause_gen: AtomicU64,
    /// A config file that failed validation at start: saving settings must back it up first.
    pub config_was_invalid: bool,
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
        if !self.engine.config().notifications {
            return;
        }
        let mut last = self.last_balloon.lock().unwrap_or_else(|e| e.into_inner());
        if last.is_some_and(|t| t.elapsed() < BALLOON_MIN_INTERVAL) {
            return;
        }
        *last = Some(Instant::now());
        *self.balloon.lock().unwrap_or_else(|e| e.into_inner()) = Some((title.into(), text.into()));
        self.post(WM_BALLOON);
    }

    pub fn take_balloon(&self) -> Option<(String, String)> {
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

    /// Applies a validated config: engine, queue bound, workers, watchers, start-with-Windows.
    pub fn apply_config(self: &Arc<Self>, cfg: Config) {
        self.queue.set_limit(cfg.resources.queue_limit as usize);
        let want = cfg.resources.workers as usize;
        let startup_wanted = cfg.startup;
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

    pub fn status_line(&self) -> String {
        let s = self.engine.status(self.queue.stats(), self.watched_count());
        let q = &s.queue;
        let pause = self.pause_summary();
        let base = match s.state.as_str() {
            "paused" => {
                let what = pause.as_deref().unwrap_or("Paused");
                return format!("{what} ({} waiting)", q.queued);
            }
            "suspended" => format!("Waiting: {}", s.reason.unwrap_or_default()),
            "monitoring" => format!("Compressing... ({} waiting)", q.queued),
            _ => format!("Idle, watching {} folder(s)", s.watched_folders),
        };
        match pause {
            Some(p) => format!("{base}. {p}"),
            None => base,
        }
    }

    /// Runs explicit work (menu actions, IPC batches) on its own thread and reports back.
    pub fn spawn_manual(self: &Arc<Self>, paths: Vec<PathBuf>, ov: Overrides, show_result: bool) {
        let app = self.clone();
        std::thread::spawn(move || {
            let mut reports: Vec<Report> = Vec::new();
            for p in &paths {
                // A pause of Compress File and Folder holds the rest of the batch until it ends.
                if !app.queue.wait_while_paused(Area::Batches) {
                    return;
                }
                reports.push(app.engine.run_manual(p, &ov));
            }
            if show_result {
                win::info(std::ptr::null_mut(), &summarize(&reports), "MediaCompact");
            }
        });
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

fn on_job_done(app: &Arc<App>, job: &Job, rep: &Report) {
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
    match rep.status.as_str() {
        "compressed" => {
            let name = Path::new(&rep.source)
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            let warning = rep
                .reason
                .as_ref()
                .map_or_else(String::new, |reason| format!("\n{reason}"));
            app.notify(
                "Image optimized",
                &format!(
                    "{name}: {} -> {} ({:.0}% smaller){}{warning}",
                    win::human(rep.original_bytes.unwrap_or(0)),
                    win::human(rep.output_bytes.unwrap_or(0)),
                    rep.saved_percent.unwrap_or(0.0),
                    if ready_as_file {
                        "\nPress Ctrl+V in a folder to paste the file."
                    } else {
                        ""
                    },
                ),
            );
        }
        "skipped" if ready_as_file => app.notify(
            "Clipboard image ready",
            "Press Ctrl+V in a folder to paste the file.",
        ),
        "error" | "deferred" => app.notify(
            "MediaCompact",
            rep.reason.as_deref().unwrap_or("a job failed"),
        ),
        _ => {}
    }
    app.post(WM_STATE);
    if app.queue.is_idle() {
        trim_working_set();
    }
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
        Req::CacheClean => Resp::with_clean(&app.engine.maintenance()),
        Req::Reload => match app.reload_from_disk() {
            Ok(()) => Resp::ok(),
            Err(e) => Resp::err(e),
        },
        Req::Settings => {
            app.post(WM_SETTINGS);
            Resp::ok()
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
        config_was_invalid: invalid.is_some(),
    });
    let _ = APP.set(app.clone());
    app.restore_pauses();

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
