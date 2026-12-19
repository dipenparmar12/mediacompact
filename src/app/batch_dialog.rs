//! The small "Compress folder" dialog shown after the folder is picked: whether to include its
//! sub-folders, and what happens to the originals, said in plain words before anything runs.
//! Modal, in the style of the folder settings dialog.
// Window handles are opaque values: passing one around is not a raw-pointer dereference.
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use super::ui::{self, Builder};
use super::win;
use crate::config::Originals;
use std::path::Path;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::DeleteObject;
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::HiDpi::GetDpiForSystem;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    AdjustWindowRectEx, CW_USEDEFAULT, CreateWindowExW, DefWindowProcW, DestroyWindow,
    DispatchMessageW, GetMessageW, IDC_ARROW, IsDialogMessageW, LoadCursorW, MSG, RegisterClassW,
    SW_SHOW, SetForegroundWindow, ShowWindow, TranslateMessage, WM_CLOSE, WM_COMMAND, WNDCLASSW,
    WS_CAPTION, WS_POPUP, WS_SYSMENU,
};

const IDOK: usize = 1;
const IDCANCEL: usize = 2;
const ID_PATH: i32 = 401;
const ID_RECURSIVE: i32 = 402;
const ID_ORIGINALS: i32 = 403;
const ID_NOTE: i32 = 404;
const CBN_SELCHANGE: usize = 1;
const CLIENT_W: i32 = 520;
const CLIENT_H: i32 = 214;

static DONE: AtomicBool = AtomicBool::new(false);
static BEFORE: AtomicUsize = AtomicUsize::new(0);
static RESULT: Mutex<Option<(bool, Originals)>> = Mutex::new(None);

/// Asks how to compress `folder`. `originals` is the starting choice (the folder's own setting
/// when it is a watched folder). Returns (include sub-folders, originals), or `None` if cancelled.
pub fn ask(owner: HWND, folder: &Path, originals: Originals) -> Option<(bool, Originals)> {
    DONE.store(false, Ordering::Relaxed);
    *RESULT.lock().unwrap_or_else(|e| e.into_inner()) = None;
    // SAFETY: standard class registration, modal window and a nested message loop on the UI thread.
    unsafe {
        let hinst = GetModuleHandleW(std::ptr::null());
        let class = win::wide("MediaCompactBatch");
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
        let title = win::wide("Compress folder");
        let dlg = CreateWindowExW(
            0,
            class.as_ptr(),
            title.as_ptr(),
            style,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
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
        build(dlg, font, dpi, folder, originals);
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
        DestroyWindow(dlg);
        DeleteObject(font as _);
    }
    RESULT.lock().unwrap_or_else(|e| e.into_inner()).take()
}

fn build(
    dlg: HWND,
    font: windows_sys::Win32::Graphics::Gdi::HFONT,
    dpi: u32,
    folder: &Path,
    originals: Originals,
) {
    let mut b = Builder::new(dlg, font, dpi);
    b.y = 14;
    b.label_at(16, 60, "Folder");
    let y = b.y;
    b.child(
        "STATIC",
        &folder.display().to_string(),
        0x8000 | 0x80, /* SS_PATHELLIPSIS | SS_NOPREFIX */
        0,
        (90, y + 3, 414, 18),
        ID_PATH,
    );
    b.y += 30;
    b.check(90, 300, "Include its sub-folders", ID_RECURSIVE, false);
    b.y += 32;
    b.label_at(16, 70, "Originals");
    let choices: Vec<&str> = ui::ORIGINALS.iter().map(|(t, _)| *t).collect();
    let current = ui::originals_index(originals);
    BEFORE.store(current, Ordering::Relaxed);
    b.combo(90, 300, ID_ORIGINALS, &choices, current);
    b.y += 30;
    b.note(90, 414, 46, ui::originals_note(originals), ID_NOTE);
    b.y += 58;
    b.button(306, 100, "Compress", IDOK, true);
    b.button(414, 90, "Cancel", IDCANCEL, false);
}

unsafe extern "system" fn proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_COMMAND => {
            let (id, code) = (wp & 0xFFFF, wp >> 16);
            match id {
                IDOK => {
                    let o = ui::ORIGINALS[ui::selected(hwnd, ID_ORIGINALS).min(2)].1;
                    *RESULT.lock().unwrap_or_else(|e| e.into_inner()) =
                        Some((ui::checked(hwnd, ID_RECURSIVE), o));
                    DONE.store(true, Ordering::Relaxed);
                }
                IDCANCEL => DONE.store(true, Ordering::Relaxed),
                x if x == ID_ORIGINALS as usize && code == CBN_SELCHANGE => {
                    let now = ui::selected(hwnd, ID_ORIGINALS).min(2);
                    let before = BEFORE.load(Ordering::Relaxed);
                    let chosen = if ui::ORIGINALS[now].1 == Originals::RecycleBin
                        && ui::ORIGINALS[before].1 != Originals::RecycleBin
                        && !ui::confirm_recycle(hwnd)
                    {
                        ui::set_selected(hwnd, ID_ORIGINALS, before);
                        before
                    } else {
                        now
                    };
                    BEFORE.store(chosen, Ordering::Relaxed);
                    ui::set_text(hwnd, ID_NOTE, ui::originals_note(ui::ORIGINALS[chosen].1));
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
