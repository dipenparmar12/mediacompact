//! Local IPC over a Windows named pipe restricted to the current user. The only way to talk to
//! a running instance; there is no HTTP listener and no command is ever run through a shell.
//! Requests are a closed set of typed commands; paths go through the normal job safety checks.

use crate::job::Report;
use crate::storage::cache::CleanReport;
use serde::{Deserialize, Serialize};
use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;
use windows_sys::Win32::Foundation::{
    CloseHandle, ERROR_FILE_NOT_FOUND, ERROR_MORE_DATA, ERROR_PIPE_BUSY, GetLastError, HANDLE,
    INVALID_HANDLE_VALUE, LocalFree,
};
use windows_sys::Win32::Security::Authorization::{
    ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
};
use windows_sys::Win32::Security::{
    GetTokenInformation, SECURITY_ATTRIBUTES, TOKEN_QUERY, TOKEN_USER, TokenUser,
};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, FILE_FLAG_FIRST_PIPE_INSTANCE, FlushFileBuffers, OPEN_EXISTING,
    PIPE_ACCESS_DUPLEX, ReadFile, WriteFile,
};
use windows_sys::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, PIPE_READMODE_MESSAGE,
    PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_MESSAGE, PIPE_WAIT, SetNamedPipeHandleState,
    WaitNamedPipeW,
};
use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

const MAX_MESSAGE: usize = 1024 * 1024;
const GENERIC_READ_WRITE: u32 = 0xC000_0000;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "cmd", rename_all = "snake_case")]
pub enum Req {
    Status,
    /// Pause everything, or one area (`only`: clipboard, folders or batches), for `minutes`,
    /// or `until` "restart" (the default) or "resume".
    Pause {
        #[serde(default)]
        minutes: Option<u32>,
        #[serde(default)]
        until: Option<String>,
        #[serde(default)]
        only: Option<String>,
    },
    Resume {
        #[serde(default)]
        only: Option<String>,
    },
    Compress {
        path: PathBuf,
        format: Option<String>,
        mode: Option<String>,
        #[serde(default)]
        reduction: Option<u32>,
        #[serde(default)]
        force: bool,
        effort: Option<String>,
        output: Option<PathBuf>,
        dry_run: bool,
    },
    Batch {
        folder: PathBuf,
        recursive: bool,
        format: Option<String>,
        mode: Option<String>,
        #[serde(default)]
        reduction: Option<u32>,
        #[serde(default)]
        force: bool,
        effort: Option<String>,
        output: Option<PathBuf>,
        dry_run: bool,
    },
    CacheClean,
    /// Stop every running picture and remove the waiting ones (watching goes on).
    StopAll,
    /// Windows Explorer context menu action: `compress` (quick profile), `options` (open the
    /// options dialog) or `folder` (compress the pictures in folders).
    Context {
        action: String,
        paths: Vec<PathBuf>,
        #[serde(default)]
        recursive: Option<bool>,
    },
    /// Reload the config file after an external edit.
    Reload,
    /// Open the settings window.
    Settings,
    Exit,
}

#[derive(Debug, Default, Serialize, Deserialize)]
pub struct Resp {
    pub ok: bool,
    pub error: Option<String>,
    pub status: Option<serde_json::Value>,
    pub reports: Vec<Report>,
    pub clean: Option<serde_json::Value>,
    pub message: Option<String>,
}

impl Resp {
    pub fn ok() -> Self {
        Self {
            ok: true,
            ..Self::default()
        }
    }

    pub fn err(msg: impl Into<String>) -> Self {
        Self {
            ok: false,
            error: Some(msg.into()),
            ..Self::default()
        }
    }

    pub fn with_clean(c: &CleanReport) -> Self {
        Self {
            clean: serde_json::to_value(c).ok(),
            ..Self::ok()
        }
    }
}

fn wide(s: impl AsRef<OsStr>) -> Vec<u16> {
    s.as_ref().encode_wide().chain(Some(0)).collect()
}

/// The current user's SID as a string, e.g. `S-1-5-21-...`.
fn user_sid() -> Option<String> {
    // SAFETY: standard token query; buffers are sized from the first call.
    unsafe {
        let mut token: HANDLE = std::ptr::null_mut();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
            return None;
        }
        let mut len = 0u32;
        GetTokenInformation(token, TokenUser, std::ptr::null_mut(), 0, &mut len);
        let mut buf = vec![0u8; len as usize];
        let ok = GetTokenInformation(token, TokenUser, buf.as_mut_ptr().cast(), len, &mut len);
        CloseHandle(token);
        if ok == 0 {
            return None;
        }
        let user = &*(buf.as_ptr() as *const TOKEN_USER);
        let mut s: *mut u16 = std::ptr::null_mut();
        if ConvertSidToStringSidW(user.User.Sid, &mut s) == 0 {
            return None;
        }
        let n = (0..).take_while(|&i| *s.add(i) != 0).count();
        let out = String::from_utf16_lossy(std::slice::from_raw_parts(s, n));
        LocalFree(s.cast());
        Some(out)
    }
}

/// Integration tests set this to their runner PID to isolate Windows resources.
pub(crate) fn test_instance_id() -> Option<u32> {
    std::env::var("MEDIACOMPACT_TEST_INSTANCE")
        .ok()?
        .parse::<u32>()
        .ok()
        .filter(|id| *id != 0)
}

/// Per-user pipe name. The SID makes it unique to this account.
pub fn pipe_name() -> Vec<u16> {
    let sid = user_sid().unwrap_or_default();
    let mut name = format!(r"\\.\pipe\MediaCompact-{sid}");
    if let Some(id) = test_instance_id() {
        name.push_str(&format!("-test-{id}"));
    }
    wide(name)
}

pub enum CallError {
    /// No instance is listening.
    NoInstance,
    Other(String),
}

fn read_message(h: HANDLE) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    let mut buf = [0u8; 16 * 1024];
    loop {
        let mut n = 0u32;
        // SAFETY: valid handle and buffer.
        let ok = unsafe {
            ReadFile(
                h,
                buf.as_mut_ptr().cast(),
                buf.len() as u32,
                &mut n,
                std::ptr::null_mut(),
            )
        };
        out.extend_from_slice(&buf[..n as usize]);
        if out.len() > MAX_MESSAGE {
            return Err("message too large".into());
        }
        if ok != 0 {
            return Ok(out);
        }
        // SAFETY: reads the thread's last error right after the failing call.
        if unsafe { GetLastError() } != ERROR_MORE_DATA {
            return Err("pipe read failed".into());
        }
    }
}

fn write_all(h: HANDLE, data: &[u8]) -> bool {
    let mut n = 0u32;
    // SAFETY: valid handle; data length fits u32 (bounded by MAX_MESSAGE on both sides).
    unsafe {
        WriteFile(
            h,
            data.as_ptr().cast(),
            data.len() as u32,
            &mut n,
            std::ptr::null_mut(),
        ) != 0
    }
}

/// Sends one request to the running instance and waits for its reply.
pub fn call(req: &Req) -> Result<Resp, CallError> {
    let name = pipe_name();
    // SAFETY: Win32 calls with valid, NUL-terminated names and owned handles.
    unsafe {
        let mut h;
        let mut tries = 0;
        loop {
            h = CreateFileW(
                name.as_ptr(),
                GENERIC_READ_WRITE,
                0,
                std::ptr::null(),
                OPEN_EXISTING,
                0,
                std::ptr::null_mut(),
            );
            if h != INVALID_HANDLE_VALUE {
                break;
            }
            match GetLastError() {
                // A fast request can close the previous instance before the listener opens
                // the next one. Retry opening the pipe before reporting that the tray is down.
                ERROR_FILE_NOT_FOUND if tries < 3 => {
                    tries += 1;
                    std::thread::sleep(Duration::from_millis(30));
                }
                ERROR_FILE_NOT_FOUND => return Err(CallError::NoInstance),
                ERROR_PIPE_BUSY if tries < 3 => {
                    tries += 1;
                    WaitNamedPipeW(name.as_ptr(), 2000);
                }
                e => return Err(CallError::Other(format!("cannot open pipe (error {e})"))),
            }
        }
        let mode = PIPE_READMODE_MESSAGE;
        SetNamedPipeHandleState(h, &mode, std::ptr::null(), std::ptr::null());
        let body = serde_json::to_vec(req).map_err(|e| CallError::Other(e.to_string()))?;
        let result = if write_all(h, &body) {
            read_message(h).map_err(CallError::Other)
        } else {
            Err(CallError::Other("pipe write failed".into()))
        };
        CloseHandle(h);
        let bytes = result?;
        serde_json::from_slice(&bytes).map_err(|e| CallError::Other(format!("bad reply: {e}")))
    }
}

/// Serves requests forever on the calling thread; each client is handled on its own thread
/// (at most `MAX_CLIENTS` at once, enforced by the pipe's instance limit).
pub fn serve(handler: Arc<dyn Fn(Req) -> Resp + Send + Sync>) -> Result<(), String> {
    const MAX_CLIENTS: u32 = 8;
    let name = pipe_name();
    let sid = user_sid().ok_or("cannot determine user SID")?;
    // Only the current user (and nobody else, not even administrators by default) may connect.
    let sddl = wide(format!("D:P(A;;GA;;;{sid})"));
    let mut first = true;
    loop {
        // SAFETY: the security descriptor is freed after the pipe instance is created.
        let pipe = unsafe {
            let mut psd = std::ptr::null_mut();
            if ConvertStringSecurityDescriptorToSecurityDescriptorW(
                sddl.as_ptr(),
                SDDL_REVISION_1,
                &mut psd,
                std::ptr::null_mut(),
            ) == 0
            {
                return Err("cannot build pipe security descriptor".into());
            }
            let sa = SECURITY_ATTRIBUTES {
                nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
                lpSecurityDescriptor: psd,
                bInheritHandle: 0,
            };
            let open_mode = PIPE_ACCESS_DUPLEX
                | if first {
                    FILE_FLAG_FIRST_PIPE_INSTANCE
                } else {
                    0
                };
            let h = CreateNamedPipeW(
                name.as_ptr(),
                open_mode,
                PIPE_TYPE_MESSAGE | PIPE_READMODE_MESSAGE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
                MAX_CLIENTS,
                64 * 1024,
                64 * 1024,
                0,
                &sa,
            );
            LocalFree(psd);
            h
        };
        if pipe == INVALID_HANDLE_VALUE {
            return Err(if first {
                "pipe already exists (another instance or squatter)".into()
            } else {
                "cannot create pipe".into()
            });
        }
        first = false;
        // SAFETY: blocks until a client connects (no polling).
        let connected = unsafe { ConnectNamedPipe(pipe, std::ptr::null_mut()) } != 0
            || unsafe { GetLastError() } == windows_sys::Win32::Foundation::ERROR_PIPE_CONNECTED;
        if !connected {
            unsafe { CloseHandle(pipe) };
            continue;
        }
        let handler = handler.clone();
        let raw = pipe as isize;
        std::thread::spawn(move || {
            let h = raw as HANDLE;
            let reply = match read_message(h)
                .and_then(|b| serde_json::from_slice::<Req>(&b).map_err(|e| e.to_string()))
            {
                Ok(req) => handler(req),
                Err(e) => Resp::err(format!("bad request: {e}")),
            };
            let body = serde_json::to_vec(&reply).unwrap_or_default();
            write_all(h, &body);
            // SAFETY: owned handle; flush so the client reads the whole reply before disconnect.
            unsafe {
                FlushFileBuffers(h);
                DisconnectNamedPipe(h);
                CloseHandle(h);
            }
        });
    }
}
