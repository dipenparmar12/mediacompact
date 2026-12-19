//! The "Settings for this folder" dialog: every per-folder option in plain language, so nobody has
//! to edit JSON. It is modal over the settings window and returns the edited rule (or nothing).
// Window handles are opaque values: passing one around is not a raw-pointer dereference.
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use super::picker::{self, Purpose};
use super::ui::{self, Builder, PRESETS, text};
use super::win;
use crate::config::{Config, Destination, FolderRule, Mode};
use std::path::Path;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::DeleteObject;
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::HiDpi::GetDpiForSystem;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::EnableWindow;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    AdjustWindowRectEx, CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW,
    GetMessageW, IDC_ARROW, IsDialogMessageW, LoadCursorW, MSG, RegisterClassW, SW_SHOW,
    SetForegroundWindow, ShowWindow, TranslateMessage, WM_CLOSE, WM_COMMAND, WNDCLASSW, WS_CAPTION,
    WS_POPUP, WS_SYSMENU,
};

const IDOK: usize = 1;
const IDCANCEL: usize = 2;
pub const ID_ENABLED: i32 = 301;
pub const ID_RECURSIVE: i32 = 302;
pub const ID_PNG: i32 = 303;
pub const ID_BMP: i32 = 304;
pub const ID_JPEG: i32 = 305;
pub const ID_WEBP: i32 = 306;
pub const ID_DEST: i32 = 307;
pub const ID_DEST_TEXT: i32 = 308;
pub const ID_BROWSE: usize = 309;
pub const ID_NAME: i32 = 310;
pub const ID_NAME_TEXT: i32 = 311;
pub const ID_QUALITY: i32 = 312;
pub const ID_MIN_KB: i32 = 313;
pub const ID_KEEP_DAYS: i32 = 314;
pub const ID_SKIP_DIRS: i32 = 315;
pub const ID_PATH: i32 = 316;
pub const ID_ORIGINALS: i32 = 317;
pub const ID_ORIGINALS_NOTE: i32 = 318;
pub const ID_ORIGINALS_TEXT: i32 = 319;
pub const ID_ORIGINALS_BROWSE: usize = 320;

const CLIENT_W: i32 = 560;
const CLIENT_H: i32 = 560;
const CB_SELCHANGE: usize = 1;

static DONE: AtomicBool = AtomicBool::new(false);
/// The originals choice before the last change, to go back to if the user does not confirm.
static ORIGINALS_BEFORE: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
static ORIGINAL: Mutex<Option<FolderRule>> = Mutex::new(None);
static RESULT: Mutex<Option<FolderRule>> = Mutex::new(None);

pub(super) const DESTS: [&str; 4] = [
    "Next to the original",
    "In a sub-folder (name below)",
    "In one folder (path below)",
    "Mirror the folder structure in (path below)",
];

pub(super) const NAMES: [(&str, &str); 5] = [
    ("Use the default naming", ""),
    ("photo_compressed.png", "{name}{suffix}.{ext}"),
    ("compressed_photo.png", "compressed_{name}.{ext}"),
    ("photo.optimized.png", "{name}.optimized.{ext}"),
    ("My own pattern (below)", "\u{0}custom"),
];

/// Quality choices for a folder: "use the default" plus the first six presets.
pub(super) fn quality_items() -> Vec<&'static str> {
    std::iter::once("Use the default setting")
        .chain(PRESETS[..6].iter().map(|p| p.name))
        .collect()
}

pub(super) fn destination_index(d: &Destination) -> usize {
    match d {
        Destination::Same => 0,
        Destination::Subdir { .. } => 1,
        Destination::Dedicated { .. } => 2,
        Destination::Mirrored { .. } => 3,
    }
}

pub(super) fn quality_index(r: &FolderRule) -> usize {
    match (r.mode, r.reduction_percent) {
        (None, None) => 0,
        (Some(Mode::StrictLossless), _) => 1,
        (Some(Mode::PixelLossless), _) => 2,
        (_, Some(p)) => 1 + (2..6).find(|&i| PRESETS[i].reduction == p).unwrap_or(3),
        _ => 0,
    }
}

pub(super) fn name_index(t: &str) -> usize {
    NAMES.iter().position(|(_, p)| *p == t).unwrap_or(4)
}

/// Opens the dialog. Returns the edited rule, or `None` if cancelled.
pub fn edit(owner: HWND, rule: &FolderRule) -> Option<FolderRule> {
    DONE.store(false, Ordering::Relaxed);
    *ORIGINAL.lock().unwrap_or_else(|e| e.into_inner()) = Some(rule.clone());
    *RESULT.lock().unwrap_or_else(|e| e.into_inner()) = None;
    // SAFETY: standard class registration, modal window and a nested message loop on the UI thread.
    unsafe {
        let hinst = GetModuleHandleW(std::ptr::null());
        let class = win::wide("MediaCompactFolder");
        let wc = WNDCLASSW {
            style: 0,
            lpfnWndProc: Some(proc),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: hinst,
            hIcon: std::ptr::null_mut(),
            hCursor: LoadCursorW(std::ptr::null_mut(), IDC_ARROW),
            hbrBackground: 16isize as _,
            lpszMenuName: std::ptr::null(),
            lpszClassName: class.as_ptr(),
        };
        RegisterClassW(&wc);
        let dpi = GetDpiForSystem().max(96);
        let style = WS_POPUP | WS_CAPTION | WS_SYSMENU;
        let mut r = RECT {
            left: 0,
            top: 0,
            right: ui::px(CLIENT_W, dpi),
            bottom: ui::px(CLIENT_H, dpi),
        };
        AdjustWindowRectEx(&mut r, style, 0, 0);
        let title = win::wide("Settings for this folder");
        let dlg = CreateWindowExW(
            0,
            class.as_ptr(),
            title.as_ptr(),
            style,
            120,
            90,
            r.right - r.left,
            r.bottom - r.top,
            owner,
            std::ptr::null_mut(),
            hinst,
            std::ptr::null(),
        );
        if dlg.is_null() {
            return None;
        }
        let font = ui::message_font(dpi);
        build(dlg, font, dpi, rule);
        EnableWindow(owner, 0);
        ShowWindow(dlg, SW_SHOW);
        SetForegroundWindow(dlg);
        let mut msg: MSG = std::mem::zeroed();
        while !DONE.load(Ordering::Relaxed) && GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0
        {
            if IsDialogMessageW(dlg, &msg) == 0 {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        EnableWindow(owner, 1);
        DestroyWindow(dlg);
        DeleteObject(font as _);
        SetForegroundWindow(owner);
    }
    RESULT.lock().unwrap_or_else(|e| e.into_inner()).take()
}

fn build(dlg: HWND, font: windows_sys::Win32::Graphics::Gdi::HFONT, dpi: u32, r: &FolderRule) {
    let mut b = Builder::new(dlg, font, dpi);
    b.y = 12;
    b.label_at(16, 60, "Folder");
    let y = b.y;
    b.child(
        "STATIC",
        &r.path,
        0x8000, /* SS_PATHELLIPSIS */
        0,
        (80, y + 3, 460, 18),
        ID_PATH,
    );
    b.y += 28;
    b.check(16, 250, "Watch this folder", ID_ENABLED, r.enabled);
    b.check(
        280,
        260,
        "Include its sub-folders",
        ID_RECURSIVE,
        r.recursive,
    );
    b.y += 28;
    b.label_at(16, 120, "File types");
    let has = |e: &str| {
        r.include_extensions
            .iter()
            .any(|x| x.eq_ignore_ascii_case(e))
    };
    b.check(140, 70, "PNG", ID_PNG, has("png"));
    b.check(215, 70, "BMP", ID_BMP, has("bmp"));
    b.check(290, 80, "JPEG", ID_JPEG, has("jpg") || has("jpeg"));
    b.check(375, 80, "WebP", ID_WEBP, has("webp"));
    b.y += 32;
    b.label_at(16, 120, "Save copies");
    b.combo(140, 400, ID_DEST, &DESTS, destination_index(&r.destination));
    b.y += 28;
    let dest_text = match &r.destination {
        Destination::Same => String::new(),
        Destination::Subdir { name } => name.clone(),
        Destination::Dedicated { path } | Destination::Mirrored { path } => path.clone(),
    };
    b.edit(140, 320, &dest_text, ID_DEST_TEXT, false, 0);
    b.button(468, 72, "Browse...", ID_BROWSE, false);
    b.y += 34;
    b.label_at(16, 120, "Name of copies");
    b.combo(
        140,
        400,
        ID_NAME,
        &NAMES.map(|n| n.0),
        name_index(&r.template),
    );
    b.y += 28;
    b.edit(
        140,
        400,
        if name_index(&r.template) == 4 {
            &r.template
        } else {
            ""
        },
        ID_NAME_TEXT,
        false,
        0,
    );
    b.y += 34;
    b.label_at(16, 120, "Quality");
    b.combo(140, 400, ID_QUALITY, &quality_items(), quality_index(r));
    b.y += 34;
    b.label_at(16, 200, "Skip images smaller than (KB)");
    b.edit(
        230,
        80,
        &r.min_input_kb.map(|v| v.to_string()).unwrap_or_default(),
        ID_MIN_KB,
        true,
        0,
    );
    b.label_at(330, 120, "(empty = default)");
    b.y += 30;
    b.label_at(16, 200, "Delete copies after (days)");
    b.edit(
        230,
        80,
        &r.retention_days.map(|v| v.to_string()).unwrap_or_default(),
        ID_KEEP_DAYS,
        true,
        0,
    );
    b.label_at(330, 220, "(empty = never)");
    b.y += 30;
    b.label_at(16, 200, "Ignore sub-folders named");
    b.edit(230, 310, &r.exclude_dirs.join(", "), ID_SKIP_DIRS, false, 0);
    b.y += 30;
    b.label_at(16, 200, "After a smaller copy, originals");
    let current = ui::originals_index(r);
    ORIGINALS_BEFORE.store(current, Ordering::Relaxed);
    b.combo(230, 310, ID_ORIGINALS, &ui::ORIGINALS, current);
    b.y += 30;
    b.edit(
        230,
        230,
        &ui::originals_text(r),
        ID_ORIGINALS_TEXT,
        false,
        0,
    );
    b.button(468, 72, "Browse...", ID_ORIGINALS_BROWSE, false);
    b.y += 30;
    b.note(230, 310, 46, ui::originals_note(current), ID_ORIGINALS_NOTE);
    b.y += 58;
    b.button(340, 90, "OK", IDOK, true);
    b.button(440, 100, "Cancel", IDCANCEL, false);
    update(dlg);
}

/// Shows or enables the fields that depend on a choice.
fn update(dlg: HWND) {
    let o = ui::selected(dlg, ID_ORIGINALS);
    ui::set_text(dlg, ID_ORIGINALS_NOTE, ui::originals_note(o));
    ui::enable(
        dlg,
        ID_ORIGINALS_TEXT,
        o == ui::ORIGINALS_SUBFOLDER || o == ui::ORIGINALS_FOLDER,
    );
    ui::enable(dlg, ID_ORIGINALS_BROWSE as i32, o == ui::ORIGINALS_FOLDER);
    let d = ui::selected(dlg, ID_DEST);
    ui::enable(dlg, ID_DEST_TEXT, d != 0);
    ui::enable(dlg, ID_BROWSE as i32, d >= 2);
    ui::enable(dlg, ID_NAME_TEXT, ui::selected(dlg, ID_NAME) == 4);
}

/// Choosing the Recycle Bin needs a deliberate yes; otherwise the earlier choice comes back.
fn originals_changed(dlg: HWND) {
    let now = ui::selected(dlg, ID_ORIGINALS);
    let before = ORIGINALS_BEFORE.load(Ordering::Relaxed);
    if now == ui::ORIGINALS_RECYCLE && before != now && !ui::confirm_recycle(dlg) {
        ui::set_selected(dlg, ID_ORIGINALS, before);
        return;
    }
    // Switching between a sub-folder name and a folder path: start from a sensible value.
    if now != before {
        let text = text(dlg, ID_ORIGINALS_TEXT);
        if now == ui::ORIGINALS_SUBFOLDER && (text.trim().is_empty() || text.contains('\\')) {
            ui::set_text(dlg, ID_ORIGINALS_TEXT, crate::config::ORIGINAL_DIR);
        } else if now == ui::ORIGINALS_FOLDER && !text.contains('\\') {
            ui::set_text(dlg, ID_ORIGINALS_TEXT, "");
        }
    }
    ORIGINALS_BEFORE.store(now, Ordering::Relaxed);
}

fn collect(dlg: HWND) -> Result<FolderRule, String> {
    let mut r = ORIGINAL
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
        .ok_or("no folder")?;
    r.enabled = ui::checked(dlg, ID_ENABLED);
    r.recursive = ui::checked(dlg, ID_RECURSIVE);
    ui::apply_originals(
        &mut r,
        ui::selected(dlg, ID_ORIGINALS),
        &text(dlg, ID_ORIGINALS_TEXT),
    );
    // Known types follow the checkboxes; unusual extensions the user added by hand are kept.
    let known = ["png", "bmp", "jpg", "jpeg", "webp"];
    let mut ext: Vec<String> = r
        .include_extensions
        .iter()
        .filter(|e| !known.contains(&e.to_ascii_lowercase().as_str()))
        .cloned()
        .collect();
    for (id, names) in [
        (ID_PNG, &["png"][..]),
        (ID_BMP, &["bmp"]),
        (ID_JPEG, &["jpg", "jpeg"]),
        (ID_WEBP, &["webp"]),
    ] {
        if ui::checked(dlg, id) {
            ext.extend(names.iter().map(|s| s.to_string()));
        }
    }
    if ext.is_empty() {
        return Err("Choose at least one file type.".into());
    }
    r.include_extensions = ext;
    let dest = text(dlg, ID_DEST_TEXT).trim().to_string();
    r.destination = match ui::selected(dlg, ID_DEST) {
        1 => Destination::Subdir { name: dest },
        2 => Destination::Dedicated { path: dest },
        3 => Destination::Mirrored { path: dest },
        _ => Destination::Same,
    };
    r.template = match ui::selected(dlg, ID_NAME) {
        4 => text(dlg, ID_NAME_TEXT).trim().to_string(),
        i => NAMES[i].1.to_string(),
    };
    // Left alone when untouched, so a custom value set in the settings file is not rounded.
    match ui::selected(dlg, ID_QUALITY) {
        i if i == quality_index(&r) => {}
        0 => (r.mode, r.reduction_percent) = (None, None),
        i => {
            let p = &PRESETS[i - 1];
            r.mode = Some(p.mode);
            r.reduction_percent = (p.mode == Mode::Reduced).then_some(p.reduction);
        }
    }
    r.min_input_kb = ui::opt_num(dlg, ID_MIN_KB, "The minimum size")?;
    r.retention_days = ui::opt_num(dlg, ID_KEEP_DAYS, "The number of days")?;
    r.exclude_dirs = text(dlg, ID_SKIP_DIRS)
        .split(',')
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();
    // Same rules as the settings file, with the same plain explanation if something is off.
    Config {
        folders: vec![r.clone()],
        ..Config::default()
    }
    .validate()
    .map_err(|e| e.trim_start_matches("folders[0]: ").to_string())?;
    Ok(r)
}

unsafe extern "system" fn proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_COMMAND => {
            let (id, code) = (wp & 0xFFFF, wp >> 16);
            match id {
                IDOK => match collect(hwnd) {
                    Ok(rule) => {
                        *RESULT.lock().unwrap_or_else(|e| e.into_inner()) = Some(rule);
                        DONE.store(true, Ordering::Relaxed);
                    }
                    Err(e) => {
                        win::message_box(hwnd, &e, "Folder settings", win::MB_ICONWARNING);
                    }
                },
                IDCANCEL => DONE.store(true, Ordering::Relaxed),
                ID_BROWSE => {
                    let start = text(hwnd, ID_DEST_TEXT);
                    if let Some(p) =
                        picker::folder(hwnd, Purpose::CopiesFolder, Some(Path::new(&start)))
                    {
                        ui::set_text(hwnd, ID_DEST_TEXT, &p.display().to_string());
                    }
                }
                ID_ORIGINALS_BROWSE => {
                    let start = text(hwnd, ID_ORIGINALS_TEXT);
                    if let Some(p) =
                        picker::folder(hwnd, Purpose::OriginalsFolder, Some(Path::new(&start)))
                    {
                        ui::set_text(hwnd, ID_ORIGINALS_TEXT, &p.display().to_string());
                    }
                }
                x if x == ID_ORIGINALS as usize && code == CB_SELCHANGE => {
                    originals_changed(hwnd);
                    update(hwnd)
                }
                x if (x == ID_DEST as usize || x == ID_NAME as usize) && code == CB_SELCHANGE => {
                    update(hwnd)
                }
                _ => {}
            }
            0
        }
        WM_CLOSE => {
            DONE.store(true, Ordering::Relaxed);
            0
        }
        // SAFETY: default handling.
        _ => unsafe { DefWindowProcW(hwnd, msg, wp, lp) },
    }
}

/// One line describing a folder rule for the list in the settings window.
pub fn summary(r: &FolderRule) -> String {
    let mut parts: Vec<String> = Vec::new();
    if !r.enabled {
        parts.push("paused".into());
    }
    if r.recursive {
        parts.push("with sub-folders".into());
    }
    match &r.destination {
        Destination::Same => {}
        Destination::Subdir { name } => parts.push(format!("copies in \"{name}\"")),
        Destination::Dedicated { path } => {
            parts.push(format!("copies in {}", Path::new(path).display()))
        }
        Destination::Mirrored { path } => {
            parts.push(format!("mirrored in {}", Path::new(path).display()))
        }
    }
    if r.mode.is_some() || r.reduction_percent.is_some() {
        parts.push("own quality".into());
    }
    match ui::originals_index(r) {
        ui::ORIGINALS_SUBFOLDER => {
            parts.push(format!("originals to \"{}\"", ui::originals_text(r)))
        }
        ui::ORIGINALS_FOLDER => parts.push(format!("originals to {}", ui::originals_text(r))),
        ui::ORIGINALS_RECYCLE => parts.push("originals to Recycle Bin".into()),
        _ => {}
    }
    if parts.is_empty() {
        r.path.clone()
    } else {
        format!("{}   [{}]", r.path, parts.join(", "))
    }
}
