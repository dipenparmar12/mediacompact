//! Small Win32 helpers shared by the tray app modules.

use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::UI::WindowsAndMessaging::MessageBoxW;

pub fn wide(s: impl AsRef<OsStr>) -> Vec<u16> {
    s.as_ref().encode_wide().chain(Some(0)).collect()
}

/// Reads a NUL-terminated UTF-16 string.
///
/// # Safety
/// `p` must point to a valid NUL-terminated UTF-16 string.
pub unsafe fn from_wide_ptr(p: *const u16) -> String {
    // SAFETY: guaranteed by the caller.
    unsafe {
        let n = (0..).take_while(|&i| *p.add(i) != 0).count();
        String::from_utf16_lossy(std::slice::from_raw_parts(p, n))
    }
}

pub fn from_wide_buf(buf: &[u16]) -> String {
    let n = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..n])
}

/// Copies `s` into a fixed UTF-16 buffer (truncating, always NUL-terminated).
pub fn fill_wide(dst: &mut [u16], s: &str) {
    let w: Vec<u16> = s.encode_utf16().collect();
    let n = w.len().min(dst.len().saturating_sub(1));
    dst[..n].copy_from_slice(&w[..n]);
    dst[n] = 0;
}

pub const MB_OK: u32 = 0;
pub const MB_YESNO: u32 = 4;
pub const MB_ICONINFORMATION: u32 = 0x40;
pub const MB_ICONWARNING: u32 = 0x30;
pub const MB_ICONQUESTION: u32 = 0x20;
pub const MB_SETFOREGROUND: u32 = 0x0001_0000;
pub const IDYES: i32 = 6;

#[allow(clippy::not_unsafe_ptr_arg_deref)] // the handle is only handed to Win32
pub fn message_box(owner: HWND, text: &str, title: &str, flags: u32) -> i32 {
    let (t, c) = (wide(text), wide(title));
    // SAFETY: both strings are NUL-terminated and outlive the call.
    unsafe { MessageBoxW(owner, t.as_ptr(), c.as_ptr(), flags) }
}

pub fn ask(owner: HWND, text: &str, title: &str) -> bool {
    message_box(owner, text, title, MB_YESNO | MB_ICONQUESTION) == IDYES
}

pub fn info(owner: HWND, text: &str, title: &str) {
    message_box(owner, text, title, MB_OK | MB_ICONINFORMATION);
}

/// `ShellExecuteW(open)` for a folder or file.
pub fn shell_open(path: &Path) {
    use windows_sys::Win32::UI::Shell::ShellExecuteW;
    let (verb, target) = (wide("open"), wide(path));
    // SAFETY: NUL-terminated strings; null optional parameters.
    unsafe {
        ShellExecuteW(
            std::ptr::null_mut(),
            verb.as_ptr(),
            target.as_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            1,
        );
    }
}

/// Opens Explorer on the file's folder with the file selected.
pub fn show_in_folder(path: &Path) {
    use std::os::windows::process::CommandExt;
    if !path.exists() {
        if let Some(dir) = path.parent() {
            shell_open(dir);
        }
        return;
    }
    // Explorer wants `/select,"path"` as one raw argument; a Windows path cannot contain `"`.
    let _ = std::process::Command::new("explorer.exe")
        .raw_arg(format!("/select,\"{}\"", path.display()))
        .spawn();
}

/// Human-readable size: `1.4 MB`.
pub fn human(bytes: u64) -> String {
    const U: [&str; 4] = ["B", "KB", "MB", "GB"];
    let (mut v, mut i) = (bytes as f64, 0);
    while v >= 1024.0 && i < U.len() - 1 {
        v /= 1024.0;
        i += 1;
    }
    if i == 0 {
        format!("{bytes} B")
    } else {
        format!("{v:.1} {}", U[i])
    }
}

/// The Windows Screenshots known folder, or `Pictures\Screenshots` as a fallback.
pub fn screenshots_folder() -> Option<PathBuf> {
    use windows_sys::Win32::System::Com::CoTaskMemFree;
    use windows_sys::Win32::UI::Shell::{FOLDERID_Screenshots, SHGetKnownFolderPath};
    // SAFETY: SHGetKnownFolderPath allocates a string we free with CoTaskMemFree.
    let known = unsafe {
        let mut p: *mut u16 = std::ptr::null_mut();
        let hr = SHGetKnownFolderPath(&FOLDERID_Screenshots, 0, std::ptr::null_mut(), &mut p);
        let out = (hr == 0 && !p.is_null()).then(|| PathBuf::from(from_wide_ptr(p)));
        if !p.is_null() {
            CoTaskMemFree(p.cast());
        }
        out
    };
    known.or_else(|| {
        std::env::var_os("USERPROFILE")
            .map(|u| PathBuf::from(u).join("Pictures").join("Screenshots"))
    })
}

/// The local wall-clock time `after` from now, in the user's own time format without seconds
/// (for example "2:35 PM" or "14:35").
pub fn clock_after(after: std::time::Duration) -> String {
    use windows_sys::Win32::Foundation::{FILETIME, SYSTEMTIME};
    use windows_sys::Win32::Globalization::{GetTimeFormatEx, TIME_NOSECONDS};
    use windows_sys::Win32::System::Time::{FileTimeToSystemTime, SystemTimeToTzSpecificLocalTime};
    const UNIX_TO_FILETIME_100NS: u128 = 116_444_736_000_000_000;
    let at = std::time::SystemTime::now() + after;
    let ticks = at
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos()
        / 100
        + UNIX_TO_FILETIME_100NS;
    let ft = FILETIME {
        dwLowDateTime: ticks as u32,
        dwHighDateTime: (ticks >> 32) as u32,
    };
    let fallback = || format!("in {} min", after.as_secs().div_ceil(60).max(1));
    // SAFETY: plain conversions on stack values; the output buffer length is passed.
    unsafe {
        let mut utc: SYSTEMTIME = std::mem::zeroed();
        let mut local: SYSTEMTIME = std::mem::zeroed();
        if FileTimeToSystemTime(&ft, &mut utc) == 0
            || SystemTimeToTzSpecificLocalTime(std::ptr::null(), &utc, &mut local) == 0
        {
            return fallback();
        }
        let mut buf = [0u16; 64];
        let n = GetTimeFormatEx(
            std::ptr::null(),
            TIME_NOSECONDS,
            &local,
            std::ptr::null(),
            buf.as_mut_ptr(),
            buf.len() as i32,
        );
        if n > 1 {
            String::from_utf16_lossy(&buf[..n as usize - 1])
        } else {
            fallback()
        }
    }
}
