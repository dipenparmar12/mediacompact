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
use std::os::windows::io::AsRawHandle;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::time::Duration;
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, WAIT_TIMEOUT};
use windows_sys::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_CPU_RATE_CONTROL_ENABLE,
    JOB_OBJECT_CPU_RATE_CONTROL_HARD_CAP, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    JOB_OBJECT_LIMIT_PROCESS_MEMORY, JOBOBJECT_CPU_RATE_CONTROL_INFORMATION,
    JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectCpuRateControlInformation,
    JobObjectExtendedLimitInformation, SetInformationJobObject, TerminateJobObject,
};
use windows_sys::Win32::System::Threading::{
    OpenProcess, PROCESS_TERMINATE, TerminateProcess, WaitForSingleObject,
};

pub const WORKER_ARG: &str = "__worker";
const BELOW_NORMAL_PRIORITY_CLASS: u32 = 0x0000_4000;
const CREATE_NO_WINDOW: u32 = 0x0800_0000;
/// Extra memory a worker may use beyond the job budget: executable image, stacks, heap overhead.
const WORKER_OVERHEAD_MB: usize = 48;
/// Time allowed on top of the compression timeout for decoding, verification and writing.
const GRACE: Duration = Duration::from_secs(5);
const MAX_REPLY: u64 = 1024 * 1024;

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
    #[cfg(debug_assertions)]
    inject_fault();
    let mut input = String::new();
    if std::io::stdin()
        .take(MAX_REPLY * 4)
        .read_to_string(&mut input)
        .is_err()
    {
        return 2;
    }
    let Ok(req) = serde_json::from_str::<Request>(&input) else {
        return 2;
    };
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

struct Live {
    pid: u32,
    dir: PathBuf,
    path: PathBuf,
}

/// Windows paths differ only by case: "C:\\Temp\\A.png" and "c:\\temp\\a.png" are one file.
fn same_path(a: &std::path::Path, b: &std::path::Path) -> bool {
    a == b || a.to_string_lossy().eq_ignore_ascii_case(&b.to_string_lossy())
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
    /// Terminates every running worker and removes their half-written temp files.
    pub fn cancel_all(&self) {
        let live = std::mem::take(&mut *self.live.lock().unwrap_or_else(|e| e.into_inner()));
        self.stop(live);
        self.pending.lock().unwrap_or_else(|e| e.into_inner()).clear();
    }

    /// Terminates the worker compressing `path`, if any. Returns whether one was running.
    /// When no worker is registered yet, the stop is remembered for the next start of `path`.
    pub fn cancel(&self, path: &std::path::Path) -> bool {
        let stopped: Vec<Live> = {
            let mut live = self.live.lock().unwrap_or_else(|e| e.into_inner());
            let (hit, keep) = std::mem::take(&mut *live)
                .into_iter()
                .partition(|l| same_path(&l.path, path));
            *live = keep;
            if hit.is_empty() {
                // Hold the live lock while recording this, so a worker that registers at the
                // same moment always sees either the entry or the pending stop.
                let mut pending = self.pending.lock().unwrap_or_else(|e| e.into_inner());
                if !pending.iter().any(|p| same_path(p, path)) {
                    pending.push(path.to_path_buf());
                }
            }
            hit
        };
        let any = !stopped.is_empty();
        self.stop(stopped);
        any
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

    fn stop(&self, live: Vec<Live>) {
        let mut cancelled = self.cancelled.lock().unwrap_or_else(|e| e.into_inner());
        for l in live {
            cancelled.push(l.pid);
            // Terminate the worker process directly. This works even if assigning it to the
            // Job Object failed, so Stop cannot depend on the job handle alone.
            // SAFETY: OpenProcess returns a fresh handle or null; the handle is closed below.
            unsafe {
                let h = OpenProcess(PROCESS_TERMINATE, 0, l.pid);
                if !h.is_null() {
                    TerminateProcess(h, 1);
                    CloseHandle(h);
                }
            }
            output::remove_orphan_temps(&l.dir, l.pid);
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
    let fail = |msg: String| Report::with(&req.path, "error", msg);
    // A stop asked for before this run started ends it without launching a worker.
    if registry.take_pending(&req.path) {
        return Report::with(&req.path, "cancelled", "stopped by you");
    }
    let Some(exe) = worker_exe() else {
        return fail("cannot locate own executable".into());
    };
    let Some(job) = make_job(&req.cfg) else {
        return fail("cannot create job object".into());
    };
    let mut child = match Command::new(exe)
        .arg(WORKER_ARG)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .creation_flags(BELOW_NORMAL_PRIORITY_CLASS | CREATE_NO_WINDOW)
        .spawn()
    {
        Ok(c) => c,
        Err(e) => {
            // SAFETY: handle created above.
            unsafe { CloseHandle(job) };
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
    }) {
        // A stop arrived during start-up: end the just-started worker and report cancelled.
        let _ = child.kill();
        let _ = child.wait();
        registry.remove(pid);
        // SAFETY: job is valid; closing it also kills anything left in the job.
        unsafe { CloseHandle(job) };
        output::remove_orphan_temps(&work_dir, pid);
        return Report::with(&req.path, "cancelled", "stopped by you");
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

    let limit = Duration::from_secs(u64::from(req.cfg.resources.timeout_seconds)) + GRACE;
    // SAFETY: waiting on a live process handle without busy-looping.
    let waited = unsafe { WaitForSingleObject(handle, limit.as_millis() as u32) };
    let timed_out = waited == WAIT_TIMEOUT;
    if timed_out {
        // SAFETY: job handle is valid; this kills the worker and any children.
        unsafe { TerminateJobObject(job, 1) };
        // Also terminate the process directly in case assigning it to the job failed.
        let _ = child.kill();
    }
    let status = child.wait();
    let reply = reader.join().unwrap_or_default();
    registry.remove(pid);
    // SAFETY: closing the job also kills anything left (KILL_ON_JOB_CLOSE).
    unsafe { CloseHandle(job) };
    if registry.take_cancelled(pid) {
        output::remove_orphan_temps(&work_dir, pid);
        return Report::with(&req.path, "cancelled", "stopped by you");
    }

    if timed_out {
        output::remove_orphan_temps(&work_dir, pid);
        return fail(format!(
            "timed out after {} s",
            req.cfg.resources.timeout_seconds
        ));
    }
    match (serde_json::from_str::<Report>(&reply), status) {
        (Ok(report), _) => report,
        (Err(_), Ok(s)) => {
            output::remove_orphan_temps(&work_dir, pid);
            fail(format!(
                "worker ended without a result (exit code {:?}); it may have exceeded the memory limit",
                s.code()
            ))
        }
        (Err(_), Err(e)) => fail(format!("worker failed: {e}")),
    }
}
