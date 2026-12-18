//! Bounded local log: one file that rotates to `.1` at half the configured budget, so the
//! total stays within `storage.logs_mb`. Messages never contain image data.

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::PathBuf;
use std::sync::Mutex;

struct State {
    path: PathBuf,
    max_each: u64,
}

static LOG: Mutex<Option<State>> = Mutex::new(None);

pub fn init(data_dir: &std::path::Path, logs_mb: u32) {
    let dir = data_dir.join("logs");
    let _ = fs::create_dir_all(&dir);
    let mut g = LOG.lock().unwrap_or_else(|e| e.into_inner());
    *g = Some(State {
        path: dir.join("app.log"),
        max_each: u64::from(logs_mb) * 1024 * 1024 / 2,
    });
}

pub fn write(level: &str, msg: &str) {
    let g = LOG.lock().unwrap_or_else(|e| e.into_inner());
    let Some(s) = g.as_ref() else { return };
    if s.max_each == 0 {
        return;
    }
    if fs::metadata(&s.path).is_ok_and(|m| m.len() >= s.max_each) {
        let _ = fs::rename(&s.path, s.path.with_extension("log.1"));
    }
    if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(&s.path) {
        let t = super::index::now_secs();
        let line = msg.replace(['\r', '\n'], " ");
        let _ = writeln!(f, "{t} {level} {line}");
    }
}

pub fn info(msg: &str) {
    write("INFO", msg);
}

pub fn warn(msg: &str) {
    write("WARN", msg);
}

/// Replaces the user's profile path and name so a diagnostics export can be shared.
pub fn redact(text: &str) -> String {
    let mut out = text.to_string();
    for var in ["USERPROFILE", "LOCALAPPDATA", "APPDATA"] {
        if let Some(v) = std::env::var_os(var) {
            let v = v.to_string_lossy().into_owned();
            if v.len() > 3 {
                out = out.replace(&v, &format!("%{var}%"));
            }
        }
    }
    if let Some(u) = std::env::var_os("USERNAME") {
        let u = u.to_string_lossy().into_owned();
        if u.len() > 2 {
            out = out.replace(&u, "<user>");
        }
    }
    out
}
