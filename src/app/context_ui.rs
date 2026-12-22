//! Lightweight "Compress with Options" dialog opened from the Explorer context menu. It asks
//! for quality, output format, speed, sub-folders and where the copies go, then queues the
//! selected pictures through the normal batch pipeline. Originals are always kept.
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use super::context_menu;
use super::picker::{self, Purpose};
use super::settings::{EFFORTS, FORMATS};
use super::ui::{self, Builder, PRESETS, checked, selected, text};
use super::{App, win};
use crate::config::Mode;
use std::path::PathBuf;
use std::sync::atomic::{AtomicIsize, Ordering};
use std::sync::{Arc, Mutex};
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::DeleteObject;
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::Controls::{
    ICC_STANDARD_CLASSES, INITCOMMONCONTROLSEX, InitCommonControlsEx,
};
use windows_sys::Win32::UI::HiDpi::GetDpiForSystem;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    AdjustWindowRectEx, CW_USEDEFAULT, CreateWindowExW, DefWindowProcW, DestroyWindow,
    IsDialogMessageW, MSG, RegisterClassW, SW_SHOW, SendMessageW, SetForegroundWindow, ShowWindow,
    WM_CLOSE, WM_COMMAND, WM_DESTROY, WM_SETFONT, WNDCLASSW, WS_CAPTION, WS_OVERLAPPED, WS_SYSMENU,
};

static WINDOW: AtomicIsize = AtomicIsize::new(0);
static FONT: AtomicIsize = AtomicIsize::new(0);
static HEAD_FONT: AtomicIsize = AtomicIsize::new(0);
static PATHS: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());

const IDOK: usize = 1;
const IDCANCEL: usize = 2;
const ID_HEAD: i32 = 300;
const ID_QUALITY: i32 = 301;
const ID_REDUCTION: i32 = 302;
const ID_FORMAT: i32 = 303;
const ID_EFFORT: i32 = 304;
const ID_OUT: i32 = 305;
const ID_BROWSE: usize = 306;
const ID_RECURSIVE: i32 = 307;
const CBN_SELCHANGE: usize = 1;
const CLIENT_W: i32 = 500;
const CLIENT_H: i32 = 380;

pub fn pre_translate(msg: &MSG) -> bool {
    let h = WINDOW.load(Ordering::Relaxed);
    // SAFETY: IsDialogMessageW only inspects the message for our own window.
    h != 0 && unsafe { IsDialogMessageW(h as HWND, msg) } != 0
}

/// Opens the options dialog for the selected paths (or brings it forward and updates them).
pub fn open(app: &Arc<App>, paths: Vec<PathBuf>) {
    *PATHS.lock().unwrap_or_else(|e| e.into_inner()) = paths;
    let existing = WINDOW.load(Ordering::Relaxed);
    if existing != 0 {
        ui::set_text(existing as HWND, ID_HEAD, &heading());
        // SAFETY: bringing our own window forward.
        unsafe { SetForegroundWindow(existing as HWND) };
        return;
    }
    // SAFETY: standard class registration and window creation on the UI thread.
    unsafe {
        let icc = INITCOMMONCONTROLSEX {
            dwSize: std::mem::size_of::<INITCOMMONCONTROLSEX>() as u32,
            dwICC: ICC_STANDARD_CLASSES,
        };
        InitCommonControlsEx(&icc);
        let hinst = GetModuleHandleW(std::ptr::null());
        let class = win::wide("MediaCompactContextOptions");
        let wc = WNDCLASSW {
            style: 0,
            lpfnWndProc: Some(proc),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: hinst,
            hIcon: std::ptr::null_mut(),
            hCursor: windows_sys::Win32::UI::WindowsAndMessaging::LoadCursorW(
                std::ptr::null_mut(),
                windows_sys::Win32::UI::WindowsAndMessaging::IDC_ARROW,
            ),
            hbrBackground: 16isize as _, // COLOR_BTNFACE + 1
            lpszMenuName: std::ptr::null(),
            lpszClassName: class.as_ptr(),
        };
        RegisterClassW(&wc);
        let dpi = GetDpiForSystem().max(96);
        let style = WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU;
        let mut r = RECT {
            left: 0,
            top: 0,
            right: ui::px(CLIENT_W, dpi),
            bottom: ui::px(CLIENT_H, dpi),
        };
        AdjustWindowRectEx(&mut r, style, 0, 0);
        let title = win::wide("Compress with MediaCompact");
        let hwnd = CreateWindowExW(
            0,
            class.as_ptr(),
            title.as_ptr(),
            style,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            r.right - r.left,
            r.bottom - r.top,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            hinst,
            std::ptr::null(),
        );
        if hwnd.is_null() {
            return;
        }
        WINDOW.store(hwnd as isize, Ordering::Relaxed);
        build(hwnd, dpi, app);
        ShowWindow(hwnd, SW_SHOW);
        SetForegroundWindow(hwnd);
    }
}

fn heading() -> String {
    let n = PATHS.lock().unwrap_or_else(|e| e.into_inner()).len();
    format!(
        "Compress {} selected item{}",
        n,
        if n == 1 { "" } else { "s" }
    )
}

fn build(hwnd: HWND, dpi: u32, app: &App) {
    let cfg = app.engine.config();
    let cm = &cfg.context_menu;
    let font = ui::message_font(dpi);
    let head = ui::headline_font(dpi);
    FONT.store(font as isize, Ordering::Relaxed);
    HEAD_FONT.store(head as isize, Ordering::Relaxed);
    let mut b = Builder::new(hwnd, font, dpi);
    let h = b.child("STATIC", &heading(), 0x80, 0, (16, 12, 468, 24), ID_HEAD);
    // SAFETY: setting the headline font on our own control.
    unsafe { SendMessageW(h, WM_SETFONT, head as usize, 1) };

    b.y = 48;
    b.label_at(16, 150, "Quality");
    let names: Vec<&str> = PRESETS.iter().map(|p| p.name).collect();
    b.combo(
        170,
        314,
        ID_QUALITY,
        &names,
        ui::preset_index(cm.profile_mode, cm.profile_reduction_percent),
    );
    b.y += 30;
    b.label_at(16, 150, "Reduce quality by (%)");
    b.edit(
        170,
        60,
        &cm.profile_reduction_percent.to_string(),
        ID_REDUCTION,
        true,
        0,
    );
    b.label_at(238, 240, "1 to 90, for custom reduction only");
    b.y += 30;
    b.label_at(16, 150, "File type");
    b.combo(
        170,
        314,
        ID_FORMAT,
        &FORMATS.map(|f| f.0),
        FORMATS
            .iter()
            .position(|f| f.1 == cm.profile_format)
            .unwrap_or(0),
    );
    b.y += 30;
    b.label_at(16, 150, "Speed");
    b.combo(
        170,
        314,
        ID_EFFORT,
        &EFFORTS.map(|e| e.0),
        EFFORTS
            .iter()
            .position(|e| e.1 == cm.profile_effort)
            .unwrap_or(0),
    );
    b.y += 30;
    b.label_at(16, 150, "Save copies in");
    b.edit(170, 240, &cm.profile_output, ID_OUT, false, 0);
    b.button(418, 66, "Browse...", ID_BROWSE, false);
    b.y += 26;
    b.note(
        170,
        314,
        32,
        "Leave empty to save each smaller copy beside its original.",
        -1,
    );
    b.y = 292;
    b.check(
        16,
        468,
        "Include sub-folders",
        ID_RECURSIVE,
        cm.recursive_folders,
    );
    b.y += 28;
    b.note(
        16,
        468,
        20,
        "Originals are always kept. Smaller copies are checked before they are saved.",
        -1,
    );
    b.y = 336;
    b.button(292, 100, "Compress", IDOK, true);
    b.button(400, 84, "Cancel", IDCANCEL, false);
    update_preset(hwnd);
}

fn update_preset(hwnd: HWND) {
    let i = selected(hwnd, ID_QUALITY).min(PRESETS.len() - 1);
    ui::enable(hwnd, ID_REDUCTION, i == 6);
    if (2..=5).contains(&i) {
        ui::set_text(hwnd, ID_REDUCTION, &PRESETS[i].reduction.to_string());
    }
}

fn submit(hwnd: HWND, app: &Arc<App>) {
    let p = selected(hwnd, ID_QUALITY).min(PRESETS.len() - 1);
    let preset = &PRESETS[p];
    let reduction = if p == 6 {
        match text(hwnd, ID_REDUCTION).trim().parse::<u32>() {
            Ok(v) if (1..=90).contains(&v) => v,
            _ => {
                win::message_box(
                    hwnd,
                    "Reduce quality by must be a whole number from 1 to 90.",
                    "Compress with MediaCompact",
                    win::MB_ICONWARNING,
                );
                return;
            }
        }
    } else if preset.mode == Mode::Reduced {
        preset.reduction
    } else {
        app.engine.config().context_menu.profile_reduction_percent
    };
    let format = FORMATS[selected(hwnd, ID_FORMAT).min(FORMATS.len() - 1)].1;
    let effort = EFFORTS[selected(hwnd, ID_EFFORT).min(EFFORTS.len() - 1)].1;
    let output = text(hwnd, ID_OUT).trim().to_string();
    let recursive = checked(hwnd, ID_RECURSIVE);
    let rule = context_menu::rule_for(preset.mode, reduction, format, effort, &output, recursive);
    let paths = PATHS.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let accepted = context_menu::start_batch(app, &paths, recursive, rule);
    if accepted == 0 {
        win::info(
            hwnd,
            "No supported pictures were found in the selected items.",
            "Compress with MediaCompact",
        );
        return;
    }
    // SAFETY: closing our own window.
    unsafe { DestroyWindow(hwnd) };
}

fn browse(hwnd: HWND) {
    let current = text(hwnd, ID_OUT);
    let start = Some(current.trim())
        .filter(|t| t.contains('\\'))
        .map(std::path::Path::new);
    if let Some(dir) = picker::folder(hwnd, Purpose::CopiesFolder, start) {
        ui::set_text(hwnd, ID_OUT, &dir.display().to_string());
    }
}

unsafe extern "system" fn proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_COMMAND => {
            let (id, code) = (wp & 0xFFFF, wp >> 16);
            match id {
                IDOK => submit(hwnd, super::app()),
                IDCANCEL => {
                    // SAFETY: closing our own window.
                    unsafe { DestroyWindow(hwnd) };
                }
                ID_BROWSE => browse(hwnd),
                x if x == ID_QUALITY as usize && code == CBN_SELCHANGE => update_preset(hwnd),
                _ => {}
            }
            0
        }
        WM_CLOSE => {
            // SAFETY: closing our own window.
            unsafe { DestroyWindow(hwnd) };
            0
        }
        WM_DESTROY => {
            WINDOW.store(0, Ordering::Relaxed);
            PATHS.lock().unwrap_or_else(|e| e.into_inner()).clear();
            for f in [&FONT, &HEAD_FONT] {
                let h = f.swap(0, Ordering::Relaxed);
                if h != 0 {
                    // SAFETY: created in `build`; no control uses it any more.
                    unsafe { DeleteObject(h as _) };
                }
            }
            super::trim_working_set();
            0
        }
        // SAFETY: default handling.
        _ => unsafe { DefWindowProcW(hwnd, msg, wp, lp) },
    }
}
