//! Compression runs in a separate worker process (this same executable with the hidden
//! `__worker` argument). The host puts each worker in a Windows Job Object with a memory limit
//! (and optional CPU cap), starts it at below-normal priority, and terminates it on timeout or
//! exit. A crashing or runaway decoder therefore cannot take the tray app down, and a thread is
//! never killed.

use crate::config::Config;
use crate::job::{self, JobOptions, Report};
use crate::storage::output;
use serde::{Deserialize, Serialize};
use std::io::{Read, Write};
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::AsRawHandle;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, WAIT_TIMEOUT};
use windows_sys::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_CPU_RATE_CONTROL_ENABLE,
    JOB_OBJECT_CPU_RATE_CONTROL_HARD_CAP, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    JOB_OBJECT_LIMIT_PROCESS_MEMORY, JOBOBJECT_CPU_RATE_CONTROL_INFORMATION,
    JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectCpuRateControlInformation,
    JobObjectExtendedLimitInformation, SetInformationJobObject, TerminateJobObject,
};
use windows_sys::Win32::System::Threading::{
    CreateEventW, OpenEventW, OpenProcess, PROCESS_TERMINATE, SetEvent, TerminateProcess,
    WaitForMultipleObjects, WaitForSingleObject,
};

pub const WORKER_ARG: &str = "__worker";
const BELOW_NORMAL_PRIORITY_CLASS: u32 = 0x0000_4000;
const CREATE_NO_WINDOW: u32 = 0x0800_0000;
/// Extra memory a worker may use beyond the job budget: executable image, stacks, heap overhead.
const WORKER_OVERHEAD_MB: usize = 48;
/// Time allowed on top of the compression timeout for decoding, verification and writing.
const GRACE: Duration = Duration::from_secs(5);
const MAX_REPLY: u64 = 1024 * 1024;
const SYNCHRONIZE: u32 = 0x0010_0000;
const WAIT_OBJECT_0: u32 = 0;
static NEXT_EVENT: AtomicU64 = AtomicU64::new(0);

fn wide(s: &str) -> Vec<u16> {
    std::ffi::OsStr::new(s)
        .encode_wide()
        .chain(Some(0))
        .collect()
}

#[derive(Serialize, Deserialize)]
pub struct Request {
    pub path: PathBuf,
    pub cfg: Config,
    pub out_dir: Option<PathBuf>,
    pub dry_run: bool,
    #[serde(default)]
    pub force: bool,
}

/// Test support (debug builds only): run workers from a different executable, because the test
/// harness binary is not the app.
#[cfg(debug_assertions)]
pub static EXE_OVERRIDE: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();

fn worker_exe() -> Option<PathBuf> {
    #[cfg(debug_assertions)]
    if let Some(p) = EXE_OVERRIDE.get() {
        return Some(p.clone());
    }
    std::env::current_exe().ok()
}

/// Test support (debug builds only): make the worker hang or allocate, so that the timeout and
/// memory-limit protections can be exercised.
#[cfg(debug_assertions)]
fn inject_fault() {
    if let Some(ms) = std::env::var("MEDIACOMPACT_TEST_WORKER_SLEEP_MS")
        .ok()
        .and_then(|v| v.parse().ok())
    {
        std::thread::sleep(Duration::from_millis(ms));
    }
    if let Some(mb) = std::env::var("MEDIACOMPACT_TEST_WORKER_ALLOC_MB")
        .ok()
        .and_then(|v| v.parse::<usize>().ok())
    {
        let mut v = vec![0u8; mb * 1024 * 1024];
        for i in (0..v.len()).step_by(4096) {
            v[i] = 1; // touch every page so the memory is really committed
        }
        std::hint::black_box(&v);
    }
}

/// Entry point of the worker process: one request on stdin, one report on stdout.
pub fn worker_main() -> u8 {
    // A worker that is killed for exceeding its memory limit must not pop up a crash dialog.
    // SAFETY: plain process-wide error-mode flags.
    unsafe {
        use windows_sys::Win32::System::Diagnostics::Debug::{
            SEM_FAILCRITICALERRORS, SEM_NOGPFAULTERRORBOX, SetErrorMode,
        };
        SetErrorMode(SEM_FAILCRITICALERRORS | SEM_NOGPFAULTERRORBOX);
    }
    // Cooperative stop: the host signals a named event; this thread turns it into a flag the
    // compression stages check between steps. The host kills the process if it takes too long.
    if let Ok(name) = std::env::var("MEDIACOMPACT_CANCEL_EVENT") {
        let wname = wide(&name);
        // SAFETY: NUL-terminated name; the handle is closed when the monitor ends.
        let event = unsafe { OpenEventW(SYNCHRONIZE, 0, wname.as_ptr()) };
        if !event.is_null() {
            let raw = event as isize;
            std::thread::spawn(move || {
                let event = raw as HANDLE;
                loop {
                    // SAFETY: valid event handle, 100 ms poll so the process can exit normally.
                    if unsafe { WaitForSingleObject(event, 100) } == WAIT_OBJECT_0 {
                        crate::compression::request_cancel();
                        break;
                    }
                }
                // SAFETY: owned handle.
                unsafe { CloseHandle(event) };
            });
        }
    }
    #[cfg(debug_assertions)]
    inject_fault();
    // Test hook: a long wait that ends as soon as a cooperative stop is requested.
    #[cfg(debug_assertions)]
    if let Ok(ms) = std::env::var("MEDIACOMPACT_TEST_WORKER_COOP_SLEEP_MS")
        && let Ok(ms) = ms.parse::<u64>()
    {
        let end = Instant::now() + Duration::from_millis(ms);
        while Instant::now() < end && !crate::compression::is_cancelled() {
            std::thread::sleep(Duration::from_millis(20));
        }
    }
    let mut input = String::new();
    if std::io::stdin()
        .take(MAX_REPLY * 4)
        .read_to_string(&mut input)
        .is_err()
    {
        return 2;
    }
    let Ok(mut req) = serde_json::from_str::<Request>(&input) else {
        return 2;
    };
    if let Ok(t) = std::env::var("MEDIACOMPACT_TIMEOUT_SECONDS")
        && let Ok(v) = t.parse::<u32>()
    {
        req.cfg.resources.timeout_seconds = v.clamp(1, 3600);
    }
    let report = job::process_file(
        &req.path,
        &JobOptions {
            cfg: &req.cfg,
            out_dir: req.out_dir.as_deref(),
            dry_run: req.dry_run,
            force: req.force,
        },
    );
    let json = serde_json::to_string(&report).unwrap_or_default();
    let _ = std::io::stdout().write_all(json.as_bytes());
    0
}

#[derive(Clone)]
struct Live {
    pid: u32,
    dir: PathBuf,
    path: PathBuf,
    job: isize,
    cancel_event: isize,
    cleanup: bool,
}

fn terminate_process(pid: u32) {
    // Terminate the worker process directly too, in case assigning it to the Job Object failed.
    // SAFETY: OpenProcess returns a fresh handle or null; the handle is closed below.
    unsafe {
        let h = OpenProcess(PROCESS_TERMINATE, 0, pid);
        if !h.is_null() {
            TerminateProcess(h, 1);
            CloseHandle(h);
        }
    }
}

fn terminate_now(l: &Live) {
    // SAFETY: handles were created for this worker and are still valid here.
    unsafe {
        if l.job != 0 {
            TerminateJobObject(l.job as HANDLE, 1);
        }
    }
    terminate_process(l.pid);
    if l.cleanup {
        output::remove_orphan_temps(&l.dir, l.pid);
    }
}

/// Windows paths differ only by case: "C:\\Temp\\A.png" and "c:\\temp\\a.png" are one file.
fn same_path(a: &std::path::Path, b: &std::path::Path) -> bool {
    crate::queue::same_path(a, b)
}

/// Tracks running workers so they can be cancelled (one file from the progress view, or all of
/// them at exit).
#[derive(Default)]
pub struct Registry {
    live: Mutex<Vec<Live>>,
    /// Workers stopped on purpose: their run reports "cancelled" instead of an error.
    cancelled: Mutex<Vec<u32>>,
    /// Stop requests that arrived before the worker registered (a small race at start-up).
    pending: Mutex<Vec<PathBuf>>,
}

impl Registry {
    /// Stops every running worker immediately at exit and removes their half-written temp files.
    pub fn cancel_all(&self) {
        let live = std::mem::take(&mut *self.live.lock().unwrap_or_else(|e| e.into_inner()));
        let mut cancelled = self.cancelled.lock().unwrap_or_else(|e| e.into_inner());
        for l in live {
            cancelled.push(l.pid);
            terminate_now(&l);
        }
        self.pending
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
    }

    /// Asks the worker compressing `path` to stop, if any. Returns whether one was running.
    /// The worker gets its cooperative grace period in `run`, then is terminated. When no
    /// worker is registered yet, the stop is remembered for the next start of `path`.
    pub fn cancel(&self, path: &std::path::Path) -> bool {
        // The entry stays in `live` until the run ends, so a second Stop and the stop at exit
        // still see the worker. The lock is held while signalling: `run` removes the entry before
        // it closes the event handle.
        let live = self.live.lock().unwrap_or_else(|e| e.into_inner());
        let hit: Vec<&Live> = live.iter().filter(|l| same_path(&l.path, path)).collect();
        if hit.is_empty() {
            // Recorded while the live lock is held, so a worker that registers at the same
            // moment always sees either the entry or the pending stop.
            let mut pending = self.pending.lock().unwrap_or_else(|e| e.into_inner());
            if !pending.iter().any(|p| same_path(p, path)) {
                pending.push(path.to_path_buf());
            }
            return false;
        }
        self.stop(&hit);
        true
    }
    /// True if a worker for `path` is running.
    pub fn is_live(&self, path: &std::path::Path) -> bool {
        let live = self.live.lock().unwrap_or_else(|e| e.into_inner());
        live.iter().any(|l| same_path(&l.path, path))
    }

    /// A file is queued again: a stop requested for an earlier run no longer applies.
    pub fn forget(&self, path: &std::path::Path) {
        self.pending
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .retain(|p| !same_path(p, path));
    }

    fn take_pending(&self, path: &std::path::Path) -> bool {
        let mut pending = self.pending.lock().unwrap_or_else(|e| e.into_inner());
        let before = pending.len();
        pending.retain(|p| !same_path(p, path));
        pending.len() != before
    }

    /// Adds a worker and checks for a stop that arrived between the start-up check and now.
    fn add_and_take_pending(&self, l: Live) -> bool {
        let path = l.path.clone();
        let mut live = self.live.lock().unwrap_or_else(|e| e.into_inner());
        live.push(l);
        let mut pending = self.pending.lock().unwrap_or_else(|e| e.into_inner());
        let before = pending.len();
        pending.retain(|p| !same_path(p, &path));
        pending.len() != before
    }

    fn stop(&self, live: &[&Live]) {
        let mut cancelled = self.cancelled.lock().unwrap_or_else(|e| e.into_inner());
        for l in live {
            if cancelled.contains(&l.pid) {
                continue; // already asked to stop: it is ending within its grace time
            }
            cancelled.push(l.pid);
            if l.cancel_event != 0 {
                // Ask the worker to stop between processing steps; `run` enforces the grace
                // time and kills it (and its job) if it does not finish in time.
                // SAFETY: event handle is owned by this worker run.
                unsafe { SetEvent(l.cancel_event as HANDLE) };
            } else {
                terminate_now(l);
            }
        }
    }

    fn take_cancelled(&self, pid: u32) -> bool {
        let mut c = self.cancelled.lock().unwrap_or_else(|e| e.into_inner());
        let before = c.len();
        c.retain(|p| *p != pid);
        c.len() != before
    }

    fn remove(&self, pid: u32) {
        self.live
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .retain(|l| l.pid != pid);
    }
}

fn make_job(cfg: &Config) -> Option<HANDLE> {
    // SAFETY: plain Win32 calls with correctly sized, zero-initialised structs.
    unsafe {
        let job = CreateJobObjectW(std::ptr::null(), std::ptr::null());
        if job.is_null() {
            return None;
        }
        let mut ext: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
        ext.BasicLimitInformation.LimitFlags =
            JOB_OBJECT_LIMIT_PROCESS_MEMORY | JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        ext.ProcessMemoryLimit =
            (cfg.resources.memory_mb as usize + WORKER_OVERHEAD_MB) * 1024 * 1024;
        SetInformationJobObject(
            job,
            JobObjectExtendedLimitInformation,
            (&raw const ext).cast(),
            std::mem::size_of_val(&ext) as u32,
        );
        if cfg.resources.worker_cpu_percent < 100 {
            let mut cpu: JOBOBJECT_CPU_RATE_CONTROL_INFORMATION = std::mem::zeroed();
            cpu.ControlFlags =
                JOB_OBJECT_CPU_RATE_CONTROL_ENABLE | JOB_OBJECT_CPU_RATE_CONTROL_HARD_CAP;
            cpu.Anonymous.CpuRate = cfg.resources.worker_cpu_percent * 100;
            SetInformationJobObject(
                job,
                JobObjectCpuRateControlInformation,
                (&raw const cpu).cast(),
                std::mem::size_of_val(&cpu) as u32,
            );
        }
        Some(job)
    }
}

/// Runs one job in an isolated worker. Always returns a report; failures become `error` reports.
pub fn run(req: &Request, registry: &Registry) -> Report {
    let started = Instant::now();
    let cleanup = req.cfg.resources.temp_cleanup;
    let with_time = |mut r: Report| {
        r.duration_ms = Some(started.elapsed().as_millis() as u64);
        r.effort = Some(effort_name(req.cfg.effort).to_string());
        r
    };
    let fail = |msg: String| with_time(Report::with(&req.path, "error", msg));
    // A stop asked for before this run started ends it without launching a worker.
    if registry.take_pending(&req.path) {
        return with_time(Report::with(&req.path, "cancelled", "stopped by you"));
    }
    let Some(exe) = worker_exe() else {
        return fail("cannot locate own executable".into());
    };
    let Some(job) = make_job(&req.cfg) else {
        return fail("cannot create job object".into());
    };
    let event_name = format!(
        "Local\\MediaCompactCancel-{}-{}",
        std::process::id(),
        NEXT_EVENT.fetch_add(1, Ordering::Relaxed)
    );
    let event_wide = wide(&event_name);
    // SAFETY: creates an owned manual-reset event; closed on every path below.
    let cancel_event = unsafe { CreateEventW(std::ptr::null(), 1, 0, event_wide.as_ptr()) };
    if cancel_event.is_null() {
        // SAFETY: job handle created above.
        unsafe { CloseHandle(job) };
        return fail("cannot create cancel event".into());
    }
    let timeout_s = req.cfg.effective_timeout_seconds(&req.path);
    let mut child = match Command::new(exe)
        .arg(WORKER_ARG)
        .env("MEDIACOMPACT_CANCEL_EVENT", &event_name)
        .env("MEDIACOMPACT_TIMEOUT_SECONDS", timeout_s.to_string())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .creation_flags(BELOW_NORMAL_PRIORITY_CLASS | CREATE_NO_WINDOW)
        .spawn()
    {
        Ok(c) => c,
        Err(e) => {
            // SAFETY: handles created above.
            unsafe {
                CloseHandle(cancel_event);
                CloseHandle(job);
            }
            return fail(format!("cannot start worker: {e}"));
        }
    };
    let pid = child.id();
    let handle = child.as_raw_handle() as HANDLE;
    // SAFETY: both handles are valid; the job outlives the child (closed below).
    unsafe { AssignProcessToJobObject(job, handle) };
    let work_dir = req
        .out_dir
        .clone()
        .or_else(|| req.path.parent().map(Path::to_path_buf))
        .unwrap_or_default();
    if registry.add_and_take_pending(Live {
        pid,
        dir: work_dir.clone(),
        path: req.path.clone(),
        job: job as isize,
        cancel_event: cancel_event as isize,
        cleanup,
    }) {
        // A stop arrived during start-up: end the just-started worker and report cancelled.
        // SAFETY: job handle is valid; terminating it kills the worker and any children.
        unsafe { TerminateJobObject(job, 1) };
        let _ = child.kill();
        let _ = child.wait();
        registry.remove(pid);
        registry.take_cancelled(pid);
        // SAFETY: handles created above.
        unsafe {
            CloseHandle(job);
            CloseHandle(cancel_event);
        }
        if cleanup {
            output::remove_orphan_temps(&work_dir, pid);
        }
        return with_time(Report::with(&req.path, "cancelled", "stopped by you"));
    }

    if let Some(mut stdin) = child.stdin.take() {
        let body = serde_json::to_vec(req).unwrap_or_default();
        let _ = stdin.write_all(&body); // dropped here: closes the pipe
    }
    let mut stdout = child.stdout.take();
    let reader = std::thread::spawn(move || {
        let mut buf = String::new();
        if let Some(s) = stdout.as_mut() {
            let _ = s.take(MAX_REPLY).read_to_string(&mut buf);
        }
        buf
    });

    let limit = Duration::from_secs(u64::from(timeout_s)) + GRACE;
    let grace_ms = req.cfg.resources.cancel_grace_ms.min(30_000);
    let wait_ms = u32::try_from(limit.as_millis()).unwrap_or(u32::MAX);
    let handles = [handle, cancel_event];
    // SAFETY: waiting on a live process handle and our own event without busy-looping.
    let waited = unsafe { WaitForMultipleObjects(2, handles.as_ptr(), 0, wait_ms) };
    let mut timed_out = false;
    let mut cancel_requested = false;
    let mut cancel_started = None;
    if waited == WAIT_OBJECT_0 + 1 {
        cancel_requested = true;
        cancel_started = Some(Instant::now());
        // Graceful window: the worker checks the event between processing steps.
        // SAFETY: plain wait on the process handle.
        if unsafe { WaitForSingleObject(handle, grace_ms) } == WAIT_TIMEOUT {
            // SAFETY: job and process handles are valid; this kills the worker and children.
            unsafe { TerminateJobObject(job, 1) };
            let _ = child.kill();
        }
    } else if waited == WAIT_TIMEOUT {
        timed_out = true;
        // SAFETY: job and process handles are valid; this kills the worker and children.
        unsafe { TerminateJobObject(job, 1) };
        let _ = child.kill();
    }
    let status = child.wait();
    registry.remove(pid);
    // Close the job before joining the reader: this kills any child process still holding the
    // output pipe, so the read cannot wait forever on an orphan.
    // SAFETY: closing the job also kills anything left (KILL_ON_JOB_CLOSE).
    unsafe {
        CloseHandle(job);
        CloseHandle(cancel_event);
    }
    let reply = reader.join().unwrap_or_default();
    let cancelled = registry.take_cancelled(pid) || cancel_requested;
    if cancelled {
        if cleanup {
            output::remove_orphan_temps(&work_dir, pid);
        }
        let mut r = Report::with(&req.path, "cancelled", "stopped by you");
        r.cancel_ms = cancel_started.map(|t| t.elapsed().as_millis() as u64);
        return with_time(r);
    }

    if timed_out {
        if cleanup {
            output::remove_orphan_temps(&work_dir, pid);
        }
        let mut r = Report::with(
            &req.path,
            "timed_out",
            format!("timed out after {timeout_s} s"),
        );
        r.engine = Some("worker".into());
        return with_time(r);
    }
    match (serde_json::from_str::<Report>(&reply), status) {
        (Ok(report), _) => with_time(report),
        (Err(_), Ok(s)) => {
            if cleanup {
                output::remove_orphan_temps(&work_dir, pid);
            }
            fail(format!(
                "worker ended without a result (exit code {:?}); it may have exceeded the memory limit",
                s.code()
            ))
        }
        (Err(_), Err(e)) => fail(format!("worker failed: {e}")),
    }
}

fn effort_name(e: crate::config::Effort) -> &'static str {
    match e {
        crate::config::Effort::Eco => "fast",
        crate::config::Effort::Balanced => "balanced",
        crate::config::Effort::Adaptive => "smart",
        crate::config::Effort::Maximum => "maximum",
    }
}
