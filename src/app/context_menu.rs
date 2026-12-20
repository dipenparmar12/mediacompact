//! Windows Explorer context menu integration and launcher.
//!
//! Entries live under `HKCU\Software\Classes` (per user, no administrator rights): one set for
//! picture files (one key per enabled extension under `SystemFileAssociations`) and one set for
//! folders (`Directory` and `Directory\Background`). The registry contains only short commands
//! that start this program with `--context ...`; all compression goes through the running
//! instance and the normal queue. Disabling the setting, or uninstalling, removes every key.
//!
//! `plan` is pure and returns the registry operations, so the registration can be tested
//! without touching the registry.

use super::win;
use crate::config::{Config, Destination, FolderRule, Mode, Originals};
use crate::ipc::{self, CallError, Req};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use windows_sys::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, KEY_WRITE, REG_OPTION_NON_VOLATILE, REG_SZ, RegCloseKey,
    RegCreateKeyExW, RegDeleteTreeW, RegSetValueExW,
};

/// Picture types the app compresses, in the order shown in Settings.
pub const PICTURE_TYPES: [&str; 5] = ["png", "bmp", "jpg", "jpeg", "webp"];
/// Every verb key this app may create, per shell root (both layouts, so switching cleans up).
pub const VERB_KEYS: [&str; 4] = [
    "MediaCompact",
    "MediaCompact.Compress",
    "MediaCompact.CompressOptions",
    "MediaCompact.CompressFolder",
];
const CLASSES: &str = r"Software\Classes";
const MAX_FILES: usize = 100_000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RegOp {
    /// Remove a key and all of its subkeys (missing is fine).
    DeleteTree(String),
    /// Write a string value (`name` empty means the key's default value).
    SetString {
        path: String,
        name: String,
        value: String,
    },
}

/// All roots that can hold a verb, used for cleanup regardless of the current settings.
fn all_roots() -> Vec<String> {
    let mut roots: Vec<String> = PICTURE_TYPES
        .iter()
        .map(|e| format!(r"{CLASSES}\SystemFileAssociations\.{e}\shell"))
        .collect();
    roots.push(format!(r"{CLASSES}\Directory\shell"));
    roots.push(format!(r"{CLASSES}\Directory\Background\shell"));
    roots
}

/// The registry operations for `cfg` and the tray program `exe`.
pub fn plan(cfg: &Config, exe: &Path) -> Vec<RegOp> {
    let ctx = &cfg.context_menu;
    let mut ops = Vec::new();
    // Remove everything this app may have written before, so switches leave no stale entry.
    for root in all_roots() {
        // Roots not in use now only need cleanup; the enabled roots get entries below.
        for verb in VERB_KEYS {
            ops.push(RegOp::DeleteTree(format!(r"{root}\{verb}")));
        }
    }
    if !ctx.enabled {
        return ops;
    }
    let exe = exe.display().to_string();
    let icon = exe.clone();
    let mut add_actions = |root: &str, actions: &[(&str, &str, &str)], background: bool| {
        let placeholder = if background { "%V" } else { "%1" };
        if ctx.as_submenu {
            let parent = format!(r"{root}\MediaCompact");
            ops.push(RegOp::SetString {
                path: parent.clone(),
                name: String::new(),
                value: "MediaCompact".into(),
            });
            ops.push(RegOp::SetString {
                path: parent.clone(),
                name: "MUIVerb".into(),
                value: "MediaCompact".into(),
            });
            ops.push(RegOp::SetString {
                path: parent.clone(),
                name: "Icon".into(),
                value: icon.clone(),
            });
            ops.push(RegOp::SetString {
                path: parent.clone(),
                name: "SubCommands".into(),
                value: String::new(),
            });
            ops.push(RegOp::SetString {
                path: parent.clone(),
                name: "MultiSelectModel".into(),
                value: "Player".into(),
            });
            for (key, label, args) in actions {
                let child = format!(r"{parent}\shell\{key}");
                ops.push(RegOp::SetString {
                    path: child.clone(),
                    name: String::new(),
                    value: (*label).into(),
                });
                ops.push(RegOp::SetString {
                    path: child.clone(),
                    name: "MultiSelectModel".into(),
                    value: "Player".into(),
                });
                let cmd = format!(
                    "\"{exe}\" --context {args} \"{placeholder}\""
                );
                ops.push(RegOp::SetString {
                    path: format!(r"{child}\command"),
                    name: String::new(),
                    value: cmd,
                });
            }
        } else {
            for (key, label, args) in actions {
                let verb = format!(r"{root}\MediaCompact.{key}");
                ops.push(RegOp::SetString {
                    path: verb.clone(),
                    name: String::new(),
                    value: (*label).into(),
                });
                ops.push(RegOp::SetString {
                    path: verb.clone(),
                    name: "Icon".into(),
                    value: icon.clone(),
                });
                ops.push(RegOp::SetString {
                    path: verb.clone(),
                    name: "MultiSelectModel".into(),
                    value: "Player".into(),
                });
                let cmd = format!("\"{exe}\" --context {args} \"{placeholder}\"");
                ops.push(RegOp::SetString {
                    path: format!(r"{verb}\command"),
                    name: String::new(),
                    value: cmd,
                });
            }
        }
    };

    let mut file_actions: Vec<(&str, &str, &str)> = Vec::new();
    if ctx.compress {
        file_actions.push(("Compress", "Compress with MediaCompact", "compress"));
    }
    if ctx.compress_options {
        file_actions.push((
            "CompressOptions",
            "Compress with Options...",
            "options",
        ));
    }
    if !file_actions.is_empty() && ctx.files {
        for ext in &ctx.file_types {
            let e = ext.trim_start_matches('.').to_ascii_lowercase();
            if !PICTURE_TYPES.contains(&e.as_str()) {
                continue;
            }
            let root = format!(r"{CLASSES}\SystemFileAssociations\.{e}\shell");
            add_actions(&root, &file_actions, false);
        }
    }

    if ctx.folders && ctx.compress_folder {
        let folder_actions: Vec<(&str, &str, &str)> = vec![(
            "CompressFolder",
            "Compress Folder",
            if ctx.recursive_folders {
                "folder --recursive"
            } else {
                "folder"
            },
        )];
        let root = format!(r"{CLASSES}\Directory\shell");
        add_actions(&root, &folder_actions, false);
        let bg = format!(r"{CLASSES}\Directory\Background\shell");
        add_actions(&bg, &folder_actions, true);
    }
    ops
}

fn wide(s: &str) -> Vec<u16> {
    win::wide(s)
}

fn execute(ops: &[RegOp]) -> Result<(), String> {
    for op in ops {
        match op {
            RegOp::DeleteTree(path) => {
                let p = wide(path);
                // SAFETY: NUL-terminated key path; a missing key is fine.
                unsafe { RegDeleteTreeW(HKEY_CURRENT_USER, p.as_ptr()) };
            }
            RegOp::SetString { path, name, value } => {
                let p = wide(path);
                let mut h: HKEY = std::ptr::null_mut();
                // SAFETY: valid NUL-terminated path and out-pointer.
                let rc = unsafe {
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
                };
                if rc != 0 {
                    return Err(format!("registry error {rc} creating {path}"));
                }
                let n = if name.is_empty() {
                    Vec::new()
                } else {
                    wide(name)
                };
                let v = wide(value);
                // SAFETY: valid key handle; value is NUL-terminated UTF-16 of stated length.
                let rc = unsafe {
                    RegSetValueExW(
                        h,
                        if n.is_empty() {
                            std::ptr::null()
                        } else {
                            n.as_ptr()
                        },
                        0,
                        REG_SZ,
                        v.as_ptr().cast(),
                        (v.len() * 2) as u32,
                    )
                };
                unsafe { RegCloseKey(h) };
                if rc != 0 {
                    return Err(format!("registry error {rc} writing {path}"));
                }
            }
        }
    }
    Ok(())
}

/// Registers or removes the context menu entries to match `cfg`. Called at start and whenever
/// settings are saved, so changes apply without a restart.
pub fn apply(cfg: &Config) -> Result<(), String> {
    let exe = tray_exe()?;
    execute(&plan(cfg, &exe))
}

/// The tray program next to the running one (falling back to the running program).
pub fn tray_exe() -> Result<PathBuf, String> {
    let me = std::env::current_exe().map_err(|e| e.to_string())?;
    if let Some(dir) = me.parent() {
        let sibling = dir.join("mediacompact-tray.exe");
        if sibling.exists() {
            return Ok(sibling);
        }
    }
    Ok(me)
}

/// Turns a context-menu choice into the per-file settings the queue uses. Originals are always
/// kept, because deleting originals must stay an explicit per-folder choice.
pub fn rule_for(
    mode: Mode,
    reduction_percent: u32,
    format: crate::config::Format,
    effort: crate::config::Effort,
    output: &str,
    recursive: bool,
) -> FolderRule {
    let mut r = FolderRule::new(String::new());
    r.recursive = recursive;
    r.mode = Some(mode);
    r.reduction_percent = (mode == Mode::Reduced).then_some(reduction_percent);
    r.format = Some(format);
    r.effort = Some(effort);
    r.exclude_dirs.clear();
    r.exclude_extensions.clear();
    r.set_originals(Originals::Keep);
    let out = output.trim();
    if !out.is_empty() {
        r.destination = Destination::Dedicated {
            path: out.to_string(),
        };
    }
    r
}

/// The quick profile from settings.
pub fn quick_rule(cfg: &Config) -> FolderRule {
    let c = &cfg.context_menu;
    rule_for(
        c.profile_mode,
        c.profile_reduction_percent,
        c.profile_format,
        c.profile_effort,
        &c.profile_output,
        c.recursive_folders,
    )
}

/// Expands the selected paths into supported picture files. Folders are searched when
/// `recursive` is set; symlinks and managed originals folders are skipped.
pub fn collect(paths: &[PathBuf], recursive: bool) -> Vec<PathBuf> {
    let mut files = Vec::new();
    for p in paths {
        if p.is_dir() {
            let rule = FolderRule {
                recursive,
                path: p.display().to_string(),
                exclude_dirs: Vec::new(),
                ..FolderRule::default()
            };
            crate::engine::scan(&rule, p, &mut files);
        } else if p.is_file()
            && p.extension().and_then(|e| e.to_str()).is_some_and(|e| {
                PICTURE_TYPES
                    .iter()
                    .any(|t| e.eq_ignore_ascii_case(t))
            })
        {
            files.push(p.clone());
        }
        if files.len() >= MAX_FILES {
            break;
        }
    }
    files.retain(|f| !crate::storage::archive::contains(f));
    files.sort();
    files.dedup();
    files.truncate(MAX_FILES);
    files
}

/// Queues the collected pictures for one batch with `rule`. Returns how many were accepted.
pub fn start_batch(
    app: &Arc<super::App>,
    paths: &[PathBuf],
    recursive: bool,
    rule: FolderRule,
) -> usize {
    let files = collect(paths, recursive);
    if files.is_empty() {
        return 0;
    }
    let rule = Arc::new(rule);
    let items: Vec<(PathBuf, Option<Arc<FolderRule>>)> =
        files.into_iter().map(|f| (f, Some(rule.clone()))).collect();
    let accepted = app.start_batch_with(items, false);
    crate::storage::log::info(&format!(
        "context menu: queued {accepted} picture(s)"
    ));
    accepted
}

/// Entry point for `mediacompact-tray.exe --context <action> [--recursive] <paths...>`.
/// Talks to the running instance; starts the tray once when none is running.
pub fn launch(args: &[String]) -> i32 {
    let Some(action) = args.first().map(String::as_str) else {
        return 2;
    };
    if !matches!(action, "compress" | "options" | "folder") {
        return 2;
    }
    let mut recursive = action == "folder";
    let mut paths = Vec::new();
    for a in &args[1..] {
        if a == "--recursive" {
            recursive = true;
        } else if !a.starts_with("--") {
            let p = std::path::absolute(Path::new(a)).unwrap_or_else(|_| PathBuf::from(a));
            paths.push(p);
        }
    }
    if paths.is_empty() {
        return 2;
    }
    let req = Req::Context {
        action: action.to_string(),
        paths,
        recursive: Some(recursive),
    };
    match ipc::call(&req) {
        Ok(resp) => i32::from(!resp.ok),
        Err(CallError::NoInstance) => {
            if start_tray().is_err() {
                return 1;
            }
            match ipc::call(&req) {
                Ok(resp) => i32::from(!resp.ok),
                Err(_) => 1,
            }
        }
        Err(_) => 1,
    }
}

/// Starts the tray program in the background and waits briefly for its pipe.
fn start_tray() -> Result<(), String> {
    use std::os::windows::process::CommandExt;
    let exe = tray_exe()?;
    std::process::Command::new(&exe)
        .creation_flags(0x0000_0008 /* DETACHED_PROCESS */)
        .spawn()
        .map_err(|e| format!("cannot start {}: {e}", exe.display()))?;
    for _ in 0..60 {
        std::thread::sleep(Duration::from_millis(150));
        if ipc::call(&Req::Status).is_ok() {
            return Ok(());
        }
    }
    Err("MediaCompact did not start".into())
}
