//! Folder monitoring with `ReadDirectoryChangesW`: one blocking thread per watched folder,
//! no polling. Events become small queue entries delayed by a debounce interval.

use crate::config::{Config, FolderRule};
use crate::queue::{Job, Origin, Push, Queue};
use crate::storage::{log, output};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, SystemTime};
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, FILE_ACTION_ADDED, FILE_ACTION_MODIFIED, FILE_ACTION_RENAMED_NEW_NAME,
    FILE_FLAG_BACKUP_SEMANTICS, FILE_LIST_DIRECTORY, FILE_NOTIFY_CHANGE_FILE_NAME,
    FILE_NOTIFY_CHANGE_LAST_WRITE, FILE_NOTIFY_CHANGE_SIZE, FILE_NOTIFY_INFORMATION,
    FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING, ReadDirectoryChangesW,
};
use windows_sys::Win32::System::IO::CancelIoEx;

/// Repeated events within this window collapse into one job.
pub const DEBOUNCE: Duration = Duration::from_millis(1000);

struct Watcher {
    handle: isize,
    thread: Option<JoinHandle<()>>,
}

#[derive(Default)]
pub struct Watchers(Vec<Watcher>);

impl Watchers {
    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Cancels every pending read and waits for the threads to finish.
    pub fn stop(&mut self) {
        for w in &self.0 {
            // SAFETY: the handle is owned by the thread, which closes it only after the read returns.
            unsafe { CancelIoEx(w.handle as HANDLE, std::ptr::null()) };
        }
        for w in &mut self.0 {
            if let Some(t) = w.thread.take() {
                let _ = t.join();
            }
        }
        self.0.clear();
    }
}

/// True if `inner` lies within `outer` (case-insensitive, component-wise).
fn is_inside(inner: &Path, outer: &Path) -> bool {
    let lower = |p: &Path| PathBuf::from(p.to_string_lossy().to_lowercase());
    lower(inner).starts_with(lower(outer))
}

pub fn start(cfg: &Config, queue: &Arc<Queue>) -> Watchers {
    let enabled: Vec<&FolderRule> = cfg.folders.iter().filter(|r| r.enabled).collect();
    let mut out = Watchers::default();
    for (i, rule) in enabled.iter().enumerate() {
        let root = Path::new(&rule.path);
        if !root.is_dir() {
            log::warn(&format!("watch skipped, folder missing: {}", rule.path));
            continue;
        }
        // Avoid overlapping watchers: a folder already covered by a recursive rule is skipped.
        let covered = enabled.iter().enumerate().any(|(j, other)| {
            j != i
                && other.recursive
                && Path::new(&other.path) != root
                && is_inside(root, Path::new(&other.path))
        });
        if covered {
            log::warn(&format!(
                "watch skipped, covered by a recursive rule: {}",
                rule.path
            ));
            continue;
        }
        match spawn((*rule).clone(), queue.clone()) {
            Some(w) => out.0.push(w),
            None => log::warn(&format!("cannot watch {}", rule.path)),
        }
    }
    out
}

fn spawn(rule: FolderRule, queue: Arc<Queue>) -> Option<Watcher> {
    let wide = super::win::wide(&rule.path);
    // SAFETY: NUL-terminated path; backup semantics are required to open a directory.
    let handle = unsafe {
        CreateFileW(
            wide.as_ptr(),
            FILE_LIST_DIRECTORY,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            std::ptr::null(),
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS,
            std::ptr::null_mut(),
        )
    };
    if handle == INVALID_HANDLE_VALUE {
        return None;
    }
    let raw = handle as isize;
    let thread = std::thread::Builder::new()
        .name("watcher".into())
        .spawn(move || watch_loop(raw as HANDLE, &rule, &queue))
        .ok()?;
    Some(Watcher {
        handle: raw,
        thread: Some(thread),
    })
}

fn watch_loop(handle: HANDLE, rule: &FolderRule, queue: &Queue) {
    // 64 KB, DWORD-aligned as the API requires.
    let mut buf = vec![0u32; 16 * 1024];
    let root = PathBuf::from(&rule.path);
    let filter =
        FILE_NOTIFY_CHANGE_FILE_NAME | FILE_NOTIFY_CHANGE_LAST_WRITE | FILE_NOTIFY_CHANGE_SIZE;
    loop {
        let mut returned = 0u32;
        // SAFETY: buffer and out-pointer are valid; the call blocks until a change or CancelIoEx.
        let ok = unsafe {
            ReadDirectoryChangesW(
                handle,
                buf.as_mut_ptr().cast(),
                (buf.len() * 4) as u32,
                i32::from(rule.recursive),
                filter,
                &mut returned,
                std::ptr::null_mut(),
                None,
            )
        };
        if ok == 0 {
            break; // cancelled (stop) or the folder disappeared
        }
        if returned == 0 {
            // Kernel buffer overflowed: events were lost. Rescan recent files when idle.
            log::warn(&format!("watcher overflow in {}", rule.path));
            queue.mark_overflow(&rule.path, SystemTime::now());
            continue;
        }
        let mut offset = 0usize;
        let bytes =
            unsafe { std::slice::from_raw_parts(buf.as_ptr().cast::<u8>(), returned as usize) };
        loop {
            if offset + std::mem::size_of::<FILE_NOTIFY_INFORMATION>() > bytes.len() {
                break;
            }
            // SAFETY: the kernel wrote a FILE_NOTIFY_INFORMATION record at this DWORD-aligned offset.
            let rec = unsafe { &*(bytes.as_ptr().add(offset) as *const FILE_NOTIFY_INFORMATION) };
            let name_len = rec.FileNameLength as usize / 2;
            let name = unsafe { std::slice::from_raw_parts(rec.FileName.as_ptr(), name_len) };
            if matches!(
                rec.Action,
                FILE_ACTION_ADDED | FILE_ACTION_MODIFIED | FILE_ACTION_RENAMED_NEW_NAME
            ) {
                consider(rule, &root.join(String::from_utf16_lossy(name)), queue);
            }
            if rec.NextEntryOffset == 0 {
                break;
            }
            offset += rec.NextEntryOffset as usize;
        }
    }
    // SAFETY: this thread owns the handle.
    unsafe { CloseHandle(handle) };
}

fn consider(rule: &FolderRule, path: &Path, queue: &Queue) {
    if !rule.extension_allowed(path) || rule.in_excluded_dir(path) {
        return;
    }
    let suffix_hint = path
        .file_stem()
        .and_then(|s| s.to_str())
        .is_some_and(|s| s.contains("_compressed"));
    if suffix_hint && output::is_own_output(path, "_compressed") {
        return;
    }
    let job = Job::new(
        path.to_path_buf(),
        Origin::Folder(rule.path.clone()),
        DEBOUNCE,
    );
    if queue.push(job) == Push::Dropped {
        log::warn("queue full: event dropped, folder flagged for reconciliation");
    }
}
