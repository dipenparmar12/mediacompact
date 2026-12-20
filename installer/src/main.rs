//! MediaCompact per-user installer and uninstaller. No administrator rights, no network.
//!
//! * Install (default): copies the embedded programs to `%LOCALAPPDATA%\Programs\MediaCompact`,
//!   registers an uninstall entry under HKCU. `/S` runs without dialogs.
//! * Uninstall (`--uninstall`, run from the installed `uninstall.exe`): stops the app, removes the
//!   start-with-Windows entry, the uninstall entry, the clipboard cache and logs, and the program
//!   files. Settings and history are kept unless you say otherwise. Original images and generated
//!   optimized copies are never touched.
#![windows_subsystem = "windows"]

use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;
use windows_sys::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, KEY_WRITE, REG_DWORD, REG_OPTION_NON_VOLATILE, REG_SZ, RegCloseKey,
    RegCreateKeyExW, RegDeleteKeyW, RegDeleteTreeW, RegDeleteValueW, RegOpenKeyExW,
    RegSetValueExW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    IDYES, MB_ICONINFORMATION, MB_ICONQUESTION, MB_OK, MB_YESNO, MessageBoxW,
};

const TRAY_EXE: &[u8] = include_bytes!(env!("MC_TRAY_EXE"));
const CLI_EXE: &[u8] = include_bytes!(env!("MC_CLI_EXE"));
const VERSION: &str = env!("CARGO_PKG_VERSION");
const UNINSTALL_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Uninstall\MediaCompact";
/// Written by the tray app (`src/app/toast.rs`) the first time it shows a toast.
const TOAST_APP_ID_KEY: &str = r"Software\Classes\AppUserModelId\MediaCompact.App";
const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
const DETACHED_PROCESS: u32 = 0x0000_0008;
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

fn wide(s: impl AsRef<OsStr>) -> Vec<u16> {
    s.as_ref().encode_wide().chain(Some(0)).collect()
}

fn dialog(text: &str, flags: u32) -> i32 {
    let (t, c) = (wide(text), wide("MediaCompact setup"));
    // SAFETY: NUL-terminated strings.
    unsafe { MessageBoxW(std::ptr::null_mut(), t.as_ptr(), c.as_ptr(), flags) }
}

fn install_dir() -> PathBuf {
    PathBuf::from(std::env::var_os("LOCALAPPDATA").unwrap_or_default())
        .join("Programs")
        .join("MediaCompact")
}

fn data_dir() -> PathBuf {
    PathBuf::from(std::env::var_os("LOCALAPPDATA").unwrap_or_default()).join("MediaCompact")
}

fn open_key(path: &str, create: bool) -> Option<HKEY> {
    let p = wide(path);
    let mut h: HKEY = std::ptr::null_mut();
    // SAFETY: valid NUL-terminated path and out-pointer.
    let code = unsafe {
        if create {
            RegCreateKeyExW(
                HKEY_CURRENT_USER,
                p.as_ptr(),
                0,
                std::ptr::null(),
                REG_OPTION_NON_VOLATILE,
                KEY_WRITE,
                std::ptr::null(),
                &mut h,
                std::ptr::null_mut(),
            )
        } else {
            RegOpenKeyExW(HKEY_CURRENT_USER, p.as_ptr(), 0, KEY_WRITE, &mut h)
        }
    };
    (code == 0).then_some(h)
}

fn set_str(h: HKEY, name: &str, value: &str) {
    let (n, v) = (wide(name), wide(value));
    // SAFETY: byte length covers the NUL-terminated UTF-16 value.
    unsafe {
        RegSetValueExW(
            h,
            n.as_ptr(),
            0,
            REG_SZ,
            v.as_ptr().cast(),
            (v.len() * 2) as u32,
        )
    };
}

fn set_dword(h: HKEY, name: &str, value: u32) {
    let n = wide(name);
    // SAFETY: four bytes of DWORD data.
    unsafe { RegSetValueExW(h, n.as_ptr(), 0, REG_DWORD, (&raw const value).cast(), 4) };
}

/// Asks a running instance to exit, then waits briefly for it to release its files.
fn stop_running_app(dir: &Path) {
    let cli = dir.join("mediacompact.exe");
    if cli.exists() {
        let _ = Command::new(&cli)
            .arg("stop")
            .creation_flags(CREATE_NO_WINDOW)
            .status();
        std::thread::sleep(Duration::from_millis(1200));
    }
}

fn install(silent: bool) -> Result<(), String> {
    if !silent
        && dialog(
            "Install MediaCompact for your Windows account?\n\nNo administrator rights are needed. Your images are never changed.",
            MB_YESNO | MB_ICONQUESTION,
        ) != IDYES
    {
        return Ok(());
    }
    let dir = install_dir();
    std::fs::create_dir_all(&dir).map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
    stop_running_app(&dir);
    std::fs::write(dir.join("mediacompact-tray.exe"), TRAY_EXE)
        .map_err(|e| format!("cannot write the tray app (is it still running?): {e}"))?;
    std::fs::write(dir.join("mediacompact.exe"), CLI_EXE)
        .map_err(|e| format!("cannot write the command-line tool: {e}"))?;
    let me = std::env::current_exe().map_err(|e| e.to_string())?;
    let uninstaller = dir.join("uninstall.exe");
    if me != uninstaller {
        std::fs::copy(&me, &uninstaller)
            .map_err(|e| format!("cannot write the uninstaller: {e}"))?;
    }
    let h = open_key(UNINSTALL_KEY, true).ok_or("cannot write the uninstall entry")?;
    set_str(h, "DisplayName", "MediaCompact");
    set_str(h, "DisplayVersion", VERSION);
    set_str(h, "Publisher", "MediaCompact");
    set_str(h, "InstallLocation", &dir.display().to_string());
    set_str(
        h,
        "DisplayIcon",
        &dir.join("mediacompact-tray.exe").display().to_string(),
    );
    set_str(
        h,
        "UninstallString",
        &format!("\"{}\" --uninstall", uninstaller.display()),
    );
    set_str(
        h,
        "QuietUninstallString",
        &format!("\"{}\" --uninstall /S", uninstaller.display()),
    );
    set_dword(h, "NoModify", 1);
    set_dword(h, "NoRepair", 1);
    let own = std::fs::metadata(&me).map_or(0, |m| m.len() as usize);
    set_dword(
        h,
        "EstimatedSize",
        ((TRAY_EXE.len() + CLI_EXE.len() + own) / 1024) as u32,
    );
    // SAFETY: handle from open_key.
    unsafe { RegCloseKey(h) };
    if !silent
        && dialog(
            &format!(
                "MediaCompact is installed in\n{}\n\nStart it now?",
                dir.display()
            ),
            MB_YESNO | MB_ICONINFORMATION,
        ) == IDYES
    {
        let _ = Command::new(dir.join("mediacompact-tray.exe"))
            .creation_flags(DETACHED_PROCESS)
            .spawn();
    }
    Ok(())
}

/// Removes every Explorer context menu key MediaCompact may have created (per-user).
fn remove_context_menu() {
    let mut roots: Vec<String> = ["png", "bmp", "jpg", "jpeg", "webp"]
        .iter()
        .map(|e| format!(r"Software\Classes\SystemFileAssociations\.{e}\shell"))
        .collect();
    roots.push(r"Software\Classes\Directory\shell".into());
    roots.push(r"Software\Classes\Directory\Background\shell".into());
    roots.push(r"Software\Classes\*\shell".into());
    for root in roots {
        for verb in [
            "MediaCompact",
            "MediaCompact.Compress",
            "MediaCompact.CompressOptions",
            "MediaCompact.CompressFolder",
        ] {
            let key = wide(format!(r"{root}\{verb}"));
            // SAFETY: NUL-terminated key path; a missing key is fine.
            unsafe { RegDeleteTreeW(HKEY_CURRENT_USER, key.as_ptr()) };
        }
    }
}

fn uninstall(silent: bool) -> Result<(), String> {
    if !silent
        && dialog(
            "Remove MediaCompact?\n\nYour original images and any optimized copies are not deleted.",
            MB_YESNO | MB_ICONQUESTION,
        ) != IDYES
    {
        return Ok(());
    }
    let dir = install_dir();
    stop_running_app(&dir);
    // Start-with-Windows entry and the uninstall entry.
    if let Some(h) = open_key(RUN_KEY, false) {
        let n = wide("MediaCompact");
        // SAFETY: valid key and name.
        unsafe {
            RegDeleteValueW(h, n.as_ptr());
            RegCloseKey(h);
        }
    }
    let k = wide(UNINSTALL_KEY);
    // SAFETY: valid NUL-terminated key path.
    unsafe { RegDeleteKeyW(HKEY_CURRENT_USER, k.as_ptr()) };
    // The app identity that lets the tray app show toast notifications.
    let k = wide(TOAST_APP_ID_KEY);
    // SAFETY: valid NUL-terminated key path; the key has no subkeys.
    unsafe { RegDeleteKeyW(HKEY_CURRENT_USER, k.as_ptr()) };
    remove_context_menu();
    // App-owned temporary data only: the clipboard cache, logs and notification pictures.
    let data = data_dir();
    for sub in ["cache", "logs", "previews"] {
        let _ = std::fs::remove_dir_all(data.join(sub));
    }
    let _ = std::fs::remove_file(data.join("notification-icon.png"));
    let wipe = !silent
        && dialog(
            "Also delete your MediaCompact settings and history?\n\n(Choose No to keep them if you reinstall later.)",
            MB_YESNO | MB_ICONQUESTION,
        ) == IDYES;
    if wipe {
        for f in ["config.json", "index.json", "index.json.bad", "crash.txt"] {
            let _ = std::fs::remove_file(data.join(f));
        }
        let _ = std::fs::remove_dir(&data); // only succeeds when empty
    }
    // This program lives in the install folder, so a copy finishes the job after we exit.
    let me = std::env::current_exe().map_err(|e| e.to_string())?;
    let tmp =
        std::env::temp_dir().join(format!("mediacompact-uninstall-{}.exe", std::process::id()));
    std::fs::copy(&me, &tmp).map_err(|e| e.to_string())?;
    Command::new(&tmp)
        .arg("--remove-dir")
        .arg(&dir)
        .creation_flags(DETACHED_PROCESS)
        .spawn()
        .map_err(|e| e.to_string())?;
    if !silent {
        dialog("MediaCompact has been removed.", MB_OK | MB_ICONINFORMATION);
    }
    Ok(())
}

/// Second stage of the uninstall, run from a temporary copy: delete the install folder once the
/// first stage has exited. Refuses to delete anything except the expected install location.
fn remove_dir(arg: &Path) {
    let expected = install_dir();
    if arg != expected || !arg.join("uninstall.exe").exists() {
        return;
    }
    for _ in 0..50 {
        if std::fs::remove_dir_all(arg).is_ok() {
            break;
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    // A running program cannot delete itself: a hidden helper removes this temporary copy a
    // moment after we exit. Only our own temp copy (recognized by its name) is ever deleted.
    if let Ok(me) = std::env::current_exe()
        && me.parent() == Some(std::env::temp_dir().as_path())
        && me
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.starts_with("mediacompact-uninstall-"))
    {
        let _ = Command::new("cmd")
            .raw_arg(format!(
                "/C ping -n 3 127.0.0.1 >nul & del /f /q \"{}\"",
                me.display()
            ))
            .creation_flags(CREATE_NO_WINDOW)
            .spawn();
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let silent = args.iter().any(|a| a.eq_ignore_ascii_case("/S"));
    let result = if let Some(i) = args.iter().position(|a| a == "--remove-dir") {
        if let Some(d) = args.get(i + 1) {
            remove_dir(Path::new(d));
        }
        Ok(())
    } else if args.iter().any(|a| a == "--uninstall") {
        uninstall(silent)
    } else {
        install(silent)
    };
    if let Err(e) = result {
        if !silent {
            dialog(
                &format!("Setup could not finish:\n\n{e}"),
                MB_OK | MB_ICONINFORMATION,
            );
        }
        std::process::exit(1);
    }
}
