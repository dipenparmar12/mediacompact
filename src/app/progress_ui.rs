//! The progress window: what MediaCompact is doing, has done and still has to do.
//!
//! ```text
//!  Compressing 13 of 40
//!  [==============================--------------------------------]
//!  12 done · 1 running · 27 waiting · 3.4 MB saved · about 2 min 10 s left
//!  Show: [Everything      v]
//!  ┌ Name ─────────┬ Status ──────────────┬ Result ──────────────────┬ Folder ───┐
//!  │ shot-12.png   │ [=====---] Compressing │ 3 s                      │ D:\Shots  │
//!  │ shot-13.png   │ Waiting                │ 1.2 MB                   │ D:\Shots  │
//!  │ shot-11.png   │ Smaller                │ 1.1 MB -> 610 KB (45%)   │ D:\Shots  │
//!  └───────────────┴────────────────────────┴──────────────────────────┴───────────┘
//!  [Pause |v] [Stop all]   [Run next] [Remove] [Retry]      [Clear finished] [Close]
//! ```
//!
//! Plain Win32 controls in the settings window's style (system message font, system colours,
//! DPI-scaled layout). The list is virtual (owner data), so thousands of rows cost nothing. Rows
//! can be multi-selected; Run next, Remove, Retry, Stop and the context menu act on all of
//! them. Closing the window never affects the work. While it is closed nothing here runs; while
//! it is open a 400 ms timer refreshes it, and does nothing when nothing changed.

use super::ui::{self, ctl};
use super::{App, clipboard, compress_ui, picker, preview, settings, tray, win};
use crate::progress::{self, Item, Outcome, State};
use crate::queue::{Area, Hold};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicIsize, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use windows_sys::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{
    ClientToScreen, DT_END_ELLIPSIS, DT_NOPREFIX, DT_SINGLELINE, DT_VCENTER, DeleteObject,
    DrawTextW, FillRect, FrameRect, GetSysColor, GetSysColorBrush, InvalidateRect, ScreenToClient,
    SetBkMode, SetTextColor, TRANSPARENT,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::Controls::{
    CloseThemeData, DrawThemeBackground, ICC_LISTVIEW_CLASSES, ICC_PROGRESS_CLASS,
    ICC_STANDARD_CLASSES, INITCOMMONCONTROLSEX, InitCommonControlsEx, LVCOLUMNW, LVHITTESTINFO,
    NMBCDROPDOWN, NMHDR, NMLVCUSTOMDRAW, NMLVDISPINFOW, NMLVKEYDOWN, OpenThemeData,
};
use windows_sys::Win32::UI::HiDpi::GetDpiForSystem;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetFocus, GetKeyState, SetFocus};
use windows_sys::Win32::UI::Shell::{DragAcceptFiles, DragFinish, DragQueryFileW, HDROP};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CW_USEDEFAULT, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyMenu,
    DestroyWindow, GetClientRect, GetCursorPos, IDC_ARROW, IsDialogMessageW, IsIconic, KillTimer,
    LoadCursorW, MF_DISABLED, MF_GRAYED, MF_POPUP, MF_SEPARATOR, MF_STRING, MINMAXINFO, MSG,
    MoveWindow, RegisterClassW, SW_RESTORE, SW_SHOW, SendMessageW, SetForegroundWindow, SetTimer,
    ShowWindow, TPM_RETURNCMD, TPM_RIGHTBUTTON, TrackPopupMenu, WM_CLOSE, WM_COMMAND,
    WM_CONTEXTMENU, WM_DESTROY, WM_DROPFILES, WM_GETMINMAXINFO, WM_NOTIFY, WM_SETICON, WM_SIZE,
    WM_THEMECHANGED, WM_TIMER, WNDCLASSW, WS_CLIPCHILDREN, WS_EX_ACCEPTFILES, WS_EX_CLIENTEDGE,
    WS_OVERLAPPEDWINDOW, WS_TABSTOP, WS_VSCROLL,
};

static WINDOW: AtomicIsize = AtomicIsize::new(0);
static FONT: AtomicIsize = AtomicIsize::new(0);
static NEXT_STAGED_ID: AtomicU64 = AtomicU64::new(0);
/// Dropped files waiting for the user to press Start (when "start on drop" is off).
static STAGED: Mutex<Vec<Staged>> = Mutex::new(Vec::new());

struct Staged {
    id: u64,
    path: PathBuf,
    size: u64,
}
static HEAD_FONT: AtomicIsize = AtomicIsize::new(0);
static VIEW: Mutex<View> = Mutex::new(View {
    rows: Vec::new(),
    version: u64::MAX,
    active: false,
    theme: 0,
    dpi: 96,
});

struct View {
    rows: Vec<Row>,
    /// Tracker version shown now (`u64::MAX` forces the next refresh).
    version: u64,
    /// Work was in progress at the last refresh (texts and bars move with time).
    active: bool,
    /// Visual-styles theme for drawing progress bars in the list (0 if unthemed).
    theme: isize,
    dpi: u32,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    /// Dropped and waiting for the user to press Start.
    Staged,
    Waiting,
    Running,
    Smaller,
    Unchanged,
    Skipped,
    Failed,
    TimedOut,
    Stopped,
}

struct Row {
    id: u64,
    path: PathBuf,
    kind: Kind,
    /// Name, Status, Result, Folder.
    cols: [String; 4],
    /// Estimated share done, for a running item's bar.
    frac: f64,
    /// The optimized copy, for Open and Show in folder.
    output: Option<PathBuf>,
    /// The item's area is paused (its bar and status say so).
    paused: bool,
    stopping: bool,
    /// Hashes reported by the worker and whether it verified the copy; needed before the
    /// original may be deleted or replaced from here.
    source_hash: Option<String>,
    output_hash: Option<String>,
    verified: bool,
    /// Diagnosis text for Copy task details.
    diagnostic: String,
}

/// One selected row: (source, kind, id, open target, output, source hash, output hash, verified,
/// diagnostics).
type Selected = (
    PathBuf,
    Kind,
    u64,
    PathBuf,
    Option<PathBuf>,
    Option<String>,
    Option<String>,
    bool,
    String,
);

impl Row {
    /// Worth running again: it did not produce a result for a reason that may pass.
    fn retryable(&self) -> bool {
        matches!(
            self.kind,
            Kind::Failed | Kind::TimedOut | Kind::Stopped | Kind::Skipped
        )
    }

    /// The file Open and Show in folder use: the smaller copy when there is one.
    fn target(&self) -> PathBuf {
        self.output
            .clone()
            .filter(|o| o.exists())
            .unwrap_or_else(|| self.path.clone())
    }

    /// The original can be deleted or replaced only after a verified result, while both files
    /// still exist and their hashes are known.
    fn manageable(&self) -> Option<(PathBuf, String, PathBuf, String)> {
        if self.kind != Kind::Smaller || !self.verified {
            return None;
        }
        let sh = self.source_hash.clone()?;
        let oh = self.output_hash.clone()?;
        let out = self.output.clone().filter(|o| o.exists())?;
        self.path.exists().then(|| (self.path.clone(), sh, out, oh))
    }
}

const IDOK: usize = 1;
const IDCANCEL: usize = 2; // also Esc, through IsDialogMessage: Close
const ID_HEAD: i32 = 300;
const ID_BAR: i32 = 301;
const ID_DETAIL: i32 = 302;
const ID_FILTER: i32 = 303;
const ID_LIST: i32 = 304;
const ID_EMPTY: i32 = 305;
const ID_SHOW: i32 = 306;
const ID_PAUSE: usize = 310;
const ID_STOP_ALL: usize = 311;
const ID_RUN_NEXT: usize = 312;
const ID_REMOVE: usize = 313;
const ID_RETRY: usize = 314;
const ID_CLEAR: usize = 315;
const ID_ADD_FILES: usize = 316;
const ID_FOLDERS: usize = 317;
const ID_WATCHED: usize = 318;
const ID_SETTINGS: usize = 319;
const ID_DELETE_ORIGINALS: usize = 320;
const ID_START: usize = 321;
const CM_OPEN: usize = 400;
const CM_SHOW: usize = 401;
const CM_RUN_NEXT: usize = 402;
const CM_RUN_LAST: usize = 403;
const CM_STOP: usize = 404;
const CM_REMOVE: usize = 405;
const CM_RETRY: usize = 406;
const CM_COPY: usize = 407;
const CM_SELECT_ALL: usize = 408;
const CM_COMPARE: usize = 409;
const CM_PREVIEW: usize = 410;
const CM_DELETE_ORIGINAL: usize = 411;
const CM_REPLACE_ORIGINAL: usize = 412;
const CM_OPEN_ORIGINAL: usize = 413;
const CM_OPEN_COMPRESSED: usize = 414;
const CM_COPY_DIAG: usize = 415;
const CM_RETRY_ALL: usize = 416;
/// "No" is the default button for destructive confirmations.
const MB_DEFBUTTON2: u32 = 0x100;
/// Picture extensions the manual drop area discovers inside folders by default.
const MEDIA_EXTENSIONS: [&str; 5] = ["png", "bmp", "jpg", "jpeg", "webp"];
const TIMER: usize = 1;
const TICK_MS: u32 = 400;

const FILTERS: [&str; 4] = [
    "Everything",
    "Waiting and running",
    "Finished",
    "Problems only",
];
const COLUMNS: [(&str, i32); 4] = [
    ("Name", 200),
    ("Status", 170),
    ("Result", 220),
    ("Folder", 190),
];

// Common-control messages and flags not worth a windows-sys feature each.
const LVM_FIRST: u32 = 0x1000;
const LVM_GETNEXTITEM: u32 = LVM_FIRST + 12;
const LVM_SETITEMSTATE: u32 = LVM_FIRST + 43;
const LVM_GETITEMSTATE: u32 = LVM_FIRST + 44;
const LVM_SETITEMCOUNT: u32 = LVM_FIRST + 47;
const LVM_SETEXTENDEDLISTVIEWSTYLE: u32 = LVM_FIRST + 54;
const LVM_INSERTCOLUMNW: u32 = LVM_FIRST + 97;
const LVNI_SELECTED: usize = 0x2;
const LVNI_FOCUSED: usize = 0x1;
const LVIS_FOCUSED: u32 = 0x1;
const LVIS_SELECTED: u32 = 0x2;
const LVIF_TEXT: u32 = 0x1;
const LVS_REPORT: u32 = 0x1;
const LVS_SHOWSELALWAYS: u32 = 0x8;
const LVS_OWNERDATA: u32 = 0x1000;
const LVS_EX_FULLROWSELECT: usize = 0x20;
const LVS_EX_LABELTIP: usize = 0x4000;
const LVS_EX_DOUBLEBUFFER: usize = 0x10000;
const LVSICF_NOINVALIDATEALL: usize = 0x1;
const LVSICF_NOSCROLL: usize = 0x2;
const LVCF_FMT: u32 = 0x1;
const LVCF_WIDTH: u32 = 0x2;
const LVCF_TEXT: u32 = 0x4;
const LVN_GETDISPINFOW: u32 = (-177i32) as u32;
const LVN_ITEMCHANGED: u32 = (-101i32) as u32;
const LVN_ODSTATECHANGED: u32 = (-115i32) as u32;
const LVN_KEYDOWN: u32 = (-155i32) as u32;
const NM_DBLCLK: u32 = (-3i32) as u32;
const NM_RETURN: u32 = (-4i32) as u32;
const NM_RCLICK: u32 = (-5i32) as u32;
const NM_CUSTOMDRAW: u32 = (-12i32) as u32;
const BCN_DROPDOWN: u32 = (-1248i32) as u32;
const CDDS_PREPAINT: u32 = 0x1;
const CDDS_ITEMPREPAINT: u32 = 0x10001;
const CDDS_SUBITEM: u32 = 0x20000;
const CDRF_DODEFAULT: isize = 0x0;
const CDRF_NEWFONT: isize = 0x2;
const CDRF_SKIPDEFAULT: isize = 0x4;
const CDRF_NOTIFYITEMDRAW: isize = 0x20;
const CDRF_NOTIFYSUBITEMDRAW: isize = 0x20;
const PBM_SETPOS: u32 = 0x402;
const PBM_SETRANGE32: u32 = 0x406;
const PBM_SETSTATE: u32 = 0x410;
const PBST_NORMAL: usize = 1;
const PBST_PAUSED: usize = 3;
const PBS_SMOOTH: u32 = 0x1;
const BS_SPLITBUTTON: u32 = 0xC;
const SS_CENTER: u32 = 0x1;
const SS_NOPREFIX: u32 = 0x80;
const SS_ENDELLIPSIS: u32 = 0x4000;
const CBN_SELCHANGE: usize = 1;
const PP_BAR: i32 = 1;
const PP_FILL: i32 = 5;
const PBFS_NORMAL: i32 = 1;
const PBFS_PAUSED: i32 = 4;
const COLOR_WINDOW: i32 = 5;
const COLOR_WINDOWTEXT: i32 = 8;
const COLOR_HIGHLIGHT: i32 = 13;
const COLOR_HIGHLIGHTTEXT: i32 = 14;
const COLOR_BTNFACE: i32 = 15;
const COLOR_GRAYTEXT: i32 = 17;
const VK_DELETE: u16 = 0x2E;
const VK_CONTROL: i32 = 0x11;
/// Status text colour for failures (readable on white and on the selection colour).
const FAIL_TEXT: COLORREF = 0x001C_2BC4;
/// Logical (96 dpi) window size and smallest size.
const START_W: i32 = 940;
const START_H: i32 = 580;
const MIN_W: i32 = 900;
const MIN_H: i32 = 420;
const M: i32 = 16;

pub fn is_open() -> bool {
    WINDOW.load(Ordering::Relaxed) != 0
}

/// Lets Tab, Enter and Esc work in the window while it is open.
pub fn pre_translate(msg: &MSG) -> bool {
    let h = WINDOW.load(Ordering::Relaxed);
    // SAFETY: IsDialogMessageW only inspects the message for our own window.
    h != 0 && unsafe { IsDialogMessageW(h as HWND, msg) } != 0
}

/// Refreshes the window, if open, after a state change elsewhere (pause, resume, settings).
pub fn refresh_if_open() {
    let h = WINDOW.load(Ordering::Relaxed);
    if h != 0 {
        VIEW.lock().unwrap_or_else(|e| e.into_inner()).version = u64::MAX;
        refresh(h as HWND);
    }
}

/// Opens the window, or brings it forward. Opening it counts as having seen any failures.
pub fn open(app: &Arc<App>) {
    app.progress.acknowledge();
    app.post(super::WM_STATE);
    let existing = WINDOW.load(Ordering::Relaxed);
    if existing != 0 {
        // SAFETY: restoring and focusing our own window.
        unsafe {
            if IsIconic(existing as HWND) != 0 {
                ShowWindow(existing as HWND, SW_RESTORE);
            }
            SetForegroundWindow(existing as HWND);
        }
        refresh_if_open();
        return;
    }
    // SAFETY: standard class registration and window creation on the UI thread.
    unsafe {
        let icc = INITCOMMONCONTROLSEX {
            dwSize: std::mem::size_of::<INITCOMMONCONTROLSEX>() as u32,
            dwICC: ICC_STANDARD_CLASSES | ICC_LISTVIEW_CLASSES | ICC_PROGRESS_CLASS,
        };
        InitCommonControlsEx(&icc);
        let hinst = GetModuleHandleW(std::ptr::null());
        let class = win::wide("MediaCompactProgress");
        let wc = WNDCLASSW {
            style: 0,
            lpfnWndProc: Some(proc),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: hinst,
            hIcon: std::ptr::null_mut(),
            hCursor: LoadCursorW(std::ptr::null_mut(), IDC_ARROW),
            hbrBackground: 16isize as _, // COLOR_BTNFACE + 1, like the settings window
            lpszMenuName: std::ptr::null(),
            lpszClassName: class.as_ptr(),
        };
        RegisterClassW(&wc); // fails harmlessly on the second open
        let dpi = GetDpiForSystem().max(96);
        let title = win::wide("MediaCompact progress");
        let hwnd = CreateWindowExW(
            WS_EX_ACCEPTFILES,
            class.as_ptr(),
            title.as_ptr(),
            WS_OVERLAPPEDWINDOW | WS_CLIPCHILDREN,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            ui::px(START_W, dpi),
            ui::px(START_H, dpi),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            hinst,
            std::ptr::null(),
        );
        if hwnd.is_null() {
            return;
        }
        WINDOW.store(hwnd as isize, Ordering::Relaxed);
        let icon = tray::icon_for(super::TrayState::Idle);
        SendMessageW(hwnd, WM_SETICON, 0, icon); // small
        SendMessageW(hwnd, WM_SETICON, 1, icon); // big
        build(hwnd, dpi);
        DragAcceptFiles(hwnd, 1);
        layout(hwnd);
        refresh(hwnd);
        SetTimer(hwnd, TIMER, TICK_MS, None);
        ShowWindow(hwnd, SW_SHOW);
        SetForegroundWindow(hwnd);
        SetFocus(ctl(hwnd, ID_LIST));
    }
}

fn build(hwnd: HWND, dpi: u32) {
    let font = ui::message_font(dpi);
    let head = ui::headline_font(dpi);
    FONT.store(font as isize, Ordering::Relaxed);
    HEAD_FONT.store(head as isize, Ordering::Relaxed);
    VIEW.lock().unwrap_or_else(|e| e.into_inner()).dpi = dpi;
    let mut b = ui::Builder::new(hwnd, font, dpi);
    // Positions are set by `layout`; sizes here are placeholders.
    let r = (0, 0, 10, 10);
    let h = b.child("STATIC", "", SS_NOPREFIX | SS_ENDELLIPSIS, 0, r, ID_HEAD);
    // SAFETY: setting the headline font on our own control.
    unsafe {
        SendMessageW(
            h,
            windows_sys::Win32::UI::WindowsAndMessaging::WM_SETFONT,
            head as usize,
            1,
        )
    };
    let bar = b.child("msctls_progress32", "", PBS_SMOOTH, 0, r, ID_BAR);
    // SAFETY: range 0..1000 gives a smooth bar for any batch size.
    unsafe { SendMessageW(bar, PBM_SETRANGE32, 0, 1000) };
    b.child("STATIC", "", SS_NOPREFIX | SS_ENDELLIPSIS, 0, r, ID_DETAIL);
    b.child("STATIC", "Show:", 0, 0, r, ID_SHOW);
    let filter = b.child(
        "COMBOBOX",
        "",
        windows_sys::Win32::UI::WindowsAndMessaging::CBS_DROPDOWNLIST as u32
            | WS_TABSTOP
            | WS_VSCROLL,
        0,
        (0, 0, 10, 200),
        ID_FILTER,
    );
    for f in FILTERS {
        let w = win::wide(f);
        // SAFETY: CB_ADDSTRING copies the string.
        unsafe { SendMessageW(filter, ui::CB_ADDSTRING, 0, w.as_ptr() as isize) };
    }
    // SAFETY: selecting an existing item.
    unsafe { SendMessageW(filter, ui::CB_SETCURSEL, 0, 0) };
    let list = b.child(
        "SysListView32",
        "",
        LVS_REPORT | LVS_OWNERDATA | LVS_SHOWSELALWAYS | WS_TABSTOP,
        WS_EX_CLIENTEDGE,
        r,
        ID_LIST,
    );
    // SAFETY: list-view setup messages on our own control; the column text outlives each call.
    unsafe {
        SendMessageW(
            list,
            LVM_SETEXTENDEDLISTVIEWSTYLE,
            0,
            (LVS_EX_FULLROWSELECT | LVS_EX_DOUBLEBUFFER | LVS_EX_LABELTIP) as isize,
        );
        for (i, (name, w)) in COLUMNS.iter().enumerate() {
            let mut text = win::wide(name);
            let col = LVCOLUMNW {
                mask: LVCF_FMT | LVCF_WIDTH | LVCF_TEXT,
                fmt: 0,
                cx: ui::px(*w, dpi),
                pszText: text.as_mut_ptr(),
                ..Default::default()
            };
            SendMessageW(list, LVM_INSERTCOLUMNW, i, (&raw const col) as isize);
        }
    }
    b.child("STATIC", "", SS_CENTER | SS_NOPREFIX, 0, r, ID_EMPTY);
    let button = |b: &mut ui::Builder, text: &str, id: usize, style: u32| {
        b.child("BUTTON", text, style | WS_TABSTOP, 0, r, id as i32)
    };
    button(&mut b, "Start", ID_START, 0);
    button(&mut b, "Pause", ID_PAUSE, BS_SPLITBUTTON);
    button(&mut b, "Stop all", ID_STOP_ALL, 0);
    button(&mut b, "Run next", ID_RUN_NEXT, 0);
    button(&mut b, "Remove", ID_REMOVE, 0);
    button(&mut b, "Retry", ID_RETRY, 0);
    button(&mut b, "Delete originals...", ID_DELETE_ORIGINALS, 0);
    button(&mut b, "Clear finished", ID_CLEAR, 0);
    button(&mut b, "Close", IDCANCEL, 0);
    // Quick access: add files, open the folders window, watched folders and settings.
    button(&mut b, "Add files...", ID_ADD_FILES, 0);
    button(&mut b, "Folders...", ID_FOLDERS, 0);
    button(&mut b, "Watched folders", ID_WATCHED, 0);
    button(&mut b, "Settings", ID_SETTINGS, 0);
    // SAFETY: opening the visual-styles data for the list's progress bars (may be null).
    let theme = unsafe { OpenThemeData(list, win::wide("PROGRESS").as_ptr()) };
    VIEW.lock().unwrap_or_else(|e| e.into_inner()).theme = theme as isize;
}

/// Places every control for the current client size.
fn layout(hwnd: HWND) {
    let dpi = VIEW.lock().unwrap_or_else(|e| e.into_inner()).dpi;
    let p = |v: i32| ui::px(v, dpi);
    let mut rc = RECT::default();
    // SAFETY: plain query of our own window.
    unsafe { GetClientRect(hwnd, &mut rc) };
    let (w, h) = (rc.right, rc.bottom);
    let place = |id: i32, x: i32, y: i32, cw: i32, ch: i32| {
        // SAFETY: moving our own child controls.
        unsafe { MoveWindow(ctl(hwnd, id), x, y, cw.max(0), ch.max(0), 1) };
    };
    let inner = w - 2 * p(M);
    place(ID_HEAD, p(M), p(14), inner, p(28));
    place(ID_BAR, p(M), p(46), inner, p(16));
    place(ID_DETAIL, p(M), p(68), inner, p(20));
    place(ID_SHOW, p(M), p(100), p(40), p(20));
    place(ID_FILTER, p(M + 44), p(96), p(190), p(200));
    let list_top = p(128);
    let buttons_y = h - p(16) - p(28);
    let list_h = buttons_y - p(12) - list_top;
    place(ID_LIST, p(M), list_top, inner, list_h);
    place(
        ID_EMPTY,
        p(M + 24),
        list_top + list_h / 3,
        inner - p(48),
        p(64),
    );
    // Quick access buttons beside the filter row.
    let mut qx = w - p(M);
    for (id, bw) in [
        (ID_SETTINGS, 78),
        (ID_WATCHED, 112),
        (ID_FOLDERS, 78),
        (ID_ADD_FILES, 84),
    ] {
        qx -= p(bw);
        place(id as i32, qx, p(94), p(bw), p(26));
        qx -= p(6);
    }
    // Buttons: two groups on the left (whole queue, then the selection), three on the right.
    let bh = p(28);
    let mut x = p(M);
    for (id, bw, gap_after) in [
        (ID_START, 64, 8),
        (ID_PAUSE, 92, 8),
        (ID_STOP_ALL, 76, 16),
        (ID_RUN_NEXT, 76, 8),
        (ID_REMOVE, 76, 8),
        (ID_RETRY, 64, 8),
        (ID_DELETE_ORIGINALS, 124, 0),
    ] {
        place(id as i32, x, buttons_y, p(bw), bh);
        x += p(bw + gap_after);
    }
    let close_x = w - p(M) - p(84);
    place(IDCANCEL as i32, close_x, buttons_y, p(84), bh);
    place(
        ID_CLEAR as i32,
        close_x - p(8) - p(112),
        buttons_y,
        p(112),
        bh,
    );
}

fn file_name(p: &Path) -> String {
    p.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| p.display().to_string())
}

fn sentence(s: &str) -> String {
    let mut c = s.chars();
    match c.next() {
        Some(f) => f.to_uppercase().collect::<String>() + c.as_str(),
        None => String::new(),
    }
}

fn row_of(app: &App, it: &Item, all: &[Item]) -> Row {
    let paused = app.queue.is_paused(it.area);
    let (kind, status, result, output, source_hash, output_hash, verified) = match &it.state {
        State::Waiting => (
            Kind::Waiting,
            if paused {
                "Waiting (paused)"
            } else {
                "Waiting"
            }
            .to_string(),
            if it.size > 0 {
                win::human(it.size)
            } else {
                String::new()
            },
            None,
            None,
            None,
            false,
        ),
        State::Running { since } => (
            Kind::Running,
            if it.stop_requested {
                "Stopping..."
            } else {
                "Compressing"
            }
            .to_string(),
            progress::human_duration(since.elapsed().as_secs()),
            None,
            None,
            None,
            false,
        ),
        State::Done { outcome, .. } => match outcome {
            Outcome::Smaller {
                before,
                after,
                output,
                note,
                source_hash,
                output_hash,
                verified,
            } => {
                let mut text = if *before > 0 {
                    format!(
                        "{} -> {} ({:.0}% smaller)",
                        win::human(*before),
                        win::human(*after),
                        100.0 - *after as f64 * 100.0 / *before as f64
                    )
                } else {
                    String::new()
                };
                if let Some(n) = note {
                    text += &format!(". {}", sentence(n));
                }
                (
                    Kind::Smaller,
                    "Completed".into(),
                    text,
                    output.clone(),
                    source_hash.clone(),
                    output_hash.clone(),
                    *verified,
                )
            }
            Outcome::Unchanged(r) => (
                Kind::Unchanged,
                "Not changed".into(),
                sentence(r),
                None,
                None,
                None,
                false,
            ),
            Outcome::Skipped(r) => (
                Kind::Skipped,
                "Skipped".into(),
                sentence(r),
                None,
                None,
                None,
                false,
            ),
            Outcome::Failed(r) => (
                Kind::Failed,
                "Failed".into(),
                sentence(r),
                None,
                None,
                None,
                false,
            ),
            Outcome::TimedOut(r) => (
                Kind::TimedOut,
                "Timed out".into(),
                sentence(r),
                None,
                None,
                None,
                false,
            ),
            Outcome::Cancelled => (
                Kind::Stopped,
                "Stopped".into(),
                "Stopped before it finished".into(),
                None,
                None,
                None,
                false,
            ),
        },
    };
    // Clipboard pictures live in the app's cache under a generated name: say what they are.
    let from_clipboard = it.area == Area::Clipboard
        && file_name(&it.path).starts_with(crate::storage::cache::CACHE_PREFIX);
    let (name, folder) = if from_clipboard {
        (
            "Picture from the clipboard".to_string(),
            "Clipboard".to_string(),
        )
    } else {
        (
            file_name(&it.path),
            it.path
                .parent()
                .map(|d| d.display().to_string())
                .unwrap_or_default(),
        )
    };
    Row {
        id: it.id,
        path: it.path.clone(),
        kind,
        cols: [name, status, result, folder],
        // Engines do not report real percentages: draw an indeterminate bar with elapsed time.
        frac: if it.is_running() {
            0.0
        } else {
            progress::estimate(it, all)
        },
        output,
        paused,
        stopping: it.stop_requested,
        source_hash,
        output_hash,
        verified,
        diagnostic: it.diagnostic.clone(),
    }
}

fn shown(kind: Kind, filter: usize) -> bool {
    match filter {
        1 => matches!(kind, Kind::Staged | Kind::Waiting | Kind::Running),
        2 => !matches!(kind, Kind::Staged | Kind::Waiting | Kind::Running),
        3 => matches!(kind, Kind::Failed | Kind::TimedOut | Kind::Stopped),
        _ => true,
    }
}

fn staged_row(s: &Staged) -> Row {
    Row {
        id: s.id,
        path: s.path.clone(),
        kind: Kind::Staged,
        cols: [
            file_name(&s.path),
            "Ready to start".into(),
            if s.size > 0 {
                win::human(s.size)
            } else {
                String::new()
            },
            s.path
                .parent()
                .map(|d| d.display().to_string())
                .unwrap_or_default(),
        ],
        frac: 0.0,
        output: None,
        paused: false,
        stopping: false,
        source_hash: None,
        output_hash: None,
        verified: false,
        diagnostic: String::new(),
    }
}

/// Indices of the selected rows.
fn selected_indices(list: HWND) -> Vec<usize> {
    let mut out = Vec::new();
    let mut i: isize = -1;
    loop {
        // SAFETY: plain list-view query.
        i = unsafe { SendMessageW(list, LVM_GETNEXTITEM, i as usize, LVNI_SELECTED as isize) };
        if i < 0 {
            return out;
        }
        out.push(i as usize);
    }
}

fn set_state(list: HWND, index: isize, state: u32, mask: u32) {
    let item = windows_sys::Win32::UI::Controls::LVITEMW {
        state,
        stateMask: mask,
        ..Default::default()
    };
    // SAFETY: LVM_SETITEMSTATE reads the struct during the call; -1 means every item.
    unsafe {
        SendMessageW(
            list,
            LVM_SETITEMSTATE,
            index as usize,
            (&raw const item) as isize,
        )
    };
}

/// Rebuilds the rows from the tracker and updates every control. Cheap when nothing changed.
fn refresh(hwnd: HWND) {
    let app = super::app();
    let list = ctl(hwnd, ID_LIST);
    {
        let v = VIEW.lock().unwrap_or_else(|e| e.into_inner());
        if v.version == app.progress.version() && !v.active {
            return;
        }
    }
    let snap = app.progress.snapshot();
    let filter = ui::selected(hwnd, ID_FILTER);

    // Run order: running (oldest first), waiting (queue order), finished (newest first).
    let order: HashMap<PathBuf, usize> = app
        .queue
        .waiting()
        .into_iter()
        .enumerate()
        .map(|(i, (p, _))| (p, i))
        .collect();
    let mut running: Vec<&Item> = snap.items.iter().filter(|i| i.is_running()).collect();
    running.sort_by_key(|i| match i.state {
        State::Running { since } => Some(since),
        _ => None,
    });
    let mut waiting: Vec<&Item> = snap.items.iter().filter(|i| i.is_waiting()).collect();
    waiting.sort_by_key(|i| (order.get(&i.path).copied().unwrap_or(usize::MAX), i.id));
    let done = snap.items.iter().rev().filter(|i| i.is_done());
    let mut rows: Vec<Row> = running
        .into_iter()
        .map(|i| row_of(app, i, &snap.items))
        .collect();
    if shown(Kind::Staged, filter) {
        let staged = STAGED.lock().unwrap_or_else(|e| e.into_inner());
        rows.extend(staged.iter().map(staged_row));
    }
    rows.extend(waiting.into_iter().map(|i| row_of(app, i, &snap.items)));
    rows.extend(done.map(|i| row_of(app, i, &snap.items)));
    rows.retain(|r| shown(r.kind, filter));

    let mut v = VIEW.lock().unwrap_or_else(|e| e.into_inner());
    let same_rows =
        v.rows.len() == rows.len() && v.rows.iter().zip(&rows).all(|(a, b)| a.id == b.id);
    let keep: Vec<u64> = if same_rows {
        Vec::new()
    } else {
        selected_indices(list)
            .into_iter()
            .filter_map(|i| v.rows.get(i).map(|r| r.id))
            .collect()
    };
    // SAFETY: plain focus query.
    let focused_id =
        unsafe { SendMessageW(list, LVM_GETNEXTITEM, usize::MAX, LVNI_FOCUSED as isize) };
    let focused_id = (focused_id >= 0)
        .then(|| v.rows.get(focused_id as usize).map(|r| r.id))
        .flatten();
    v.rows = rows;
    v.version = snap.version;
    v.active = snap.totals.active();
    let count = v.rows.len();
    let reselect: Vec<(usize, bool)> = if same_rows {
        Vec::new()
    } else {
        v.rows
            .iter()
            .enumerate()
            .filter(|(_, r)| keep.contains(&r.id) || focused_id == Some(r.id))
            .map(|(i, r)| (i, focused_id == Some(r.id)))
            .collect()
    };
    let any_rows = !v.rows.is_empty();
    drop(v);

    // SAFETY: list-view updates on our own control.
    unsafe {
        if !same_rows {
            SendMessageW(
                list,
                LVM_SETITEMCOUNT,
                count,
                (LVSICF_NOSCROLL | LVSICF_NOINVALIDATEALL) as isize,
            );
            set_state(list, -1, 0, LVIS_SELECTED | LVIS_FOCUSED);
            for (i, focus) in reselect {
                let state = if focus {
                    LVIS_SELECTED | LVIS_FOCUSED
                } else {
                    LVIS_SELECTED
                };
                set_state(list, i as isize, state, state);
            }
        }
        InvalidateRect(list, std::ptr::null(), 0);
    }
    ui::show(hwnd, ID_LIST, any_rows);
    ui::show(hwnd, ID_EMPTY, !any_rows);
    if !any_rows {
        ui::set_text(
            hwnd,
            ID_EMPTY,
            if snap.items.is_empty() {
                "Nothing to compress right now.\n\nDrag pictures or folders here to compress them. Pictures you copy and new pictures in watched folders show up here while MediaCompact works on them."
            } else {
                "Nothing to show here. Choose \"Everything\" to see all pictures."
            },
        );
    }
    update_texts(hwnd, app, &snap);
    update_buttons(hwnd);
}

fn update_texts(hwnd: HWND, app: &App, snap: &progress::Snapshot) {
    let t = &snap.totals;
    let q = app.queue.stats();
    let suspended = app.engine.suspended_reason();
    let staged = STAGED.lock().unwrap_or_else(|e| e.into_inner()).len();
    let head = if t.active() {
        if q.paused {
            format!("Paused: {} of {} done", t.finished, t.total)
        } else if let Some(r) = &suspended {
            format!("Waiting: {r}")
        } else {
            format!(
                "Compressing {} of {}",
                (t.finished + t.running).clamp(1, t.total.max(1)),
                t.total
            )
        }
    } else if t.total > 0 && !snap.items.is_empty() && staged == 0 {
        format!(
            "Done: {} picture{} checked",
            t.total,
            if t.total == 1 { "" } else { "s" }
        )
    } else if staged > 0 {
        format!(
            "{staged} picture{} ready to start",
            if staged == 1 { "" } else { "s" }
        )
    } else {
        "Nothing to compress right now".into()
    };
    let mut parts: Vec<String> = Vec::new();
    if let Some(p) = app.pause_summary() {
        parts.push(p);
    }
    if t.active() {
        parts.push(format!("{} done", t.finished));
        if t.running > 0 {
            parts.push(format!("{} running", t.running));
        }
        parts.push(format!("{} waiting", t.waiting));
    } else if t.total > 0 {
        if t.smaller > 0 {
            parts.push(format!("{} smaller", t.smaller));
        }
        if t.unchanged > 0 {
            parts.push(format!("{} not changed", t.unchanged));
        }
        if t.skipped > 0 {
            parts.push(format!("{} skipped", t.skipped));
        }
        if t.timed_out > 0 {
            parts.push(format!("{} timed out", t.timed_out));
        }
        if t.cancelled > 0 {
            parts.push(format!("{} stopped", t.cancelled));
        }
    }
    if t.failed > 0 {
        parts.push(format!("{} failed", t.failed));
    }
    if staged > 0 {
        parts.push(format!("{staged} ready to start"));
        parts.push("press Start to compress".into());
    }
    if t.saved_bytes() > 0 {
        parts.push(format!("{} saved", win::human(t.saved_bytes())));
    }
    if t.active() && !q.paused && suspended.is_none() {
        if let Some(eta) = t.eta_secs {
            parts.push(format!("about {} left", progress::human_duration(eta)));
        }
    } else if !t.active() && t.total > 0 && t.elapsed_secs > 0 {
        parts.push(format!("took {}", progress::human_duration(t.elapsed_secs)));
    }
    let saved_all = app.engine.stats().transfer_saved();
    if saved_all > 0 {
        parts.push(format!("{} saved in total", win::human(saved_all)));
    }
    ui::set_text(hwnd, ID_HEAD, &head);
    ui::set_text(hwnd, ID_DETAIL, &parts.join("  \u{b7}  "));
    let bar = ctl(hwnd, ID_BAR);
    let pos = if !t.active() && t.total > 0 && !snap.items.is_empty() {
        1000
    } else {
        (t.fraction() * 1000.0) as usize
    };
    let paused_work = q.paused
        || snap
            .items
            .iter()
            .any(|i| i.is_waiting() && app.queue.is_paused(i.area));
    // SAFETY: progress-bar messages on our own control.
    unsafe {
        SendMessageW(bar, PBM_SETPOS, pos, 0);
        SendMessageW(
            bar,
            PBM_SETSTATE,
            if paused_work {
                PBST_PAUSED
            } else {
                PBST_NORMAL
            },
            0,
        );
    }
    ui::set_text(
        hwnd,
        ID_PAUSE as i32,
        if q.paused { "Resume" } else { "Pause" },
    );
    ui::enable(hwnd, ID_STOP_ALL as i32, t.active());
    ui::enable(
        hwnd,
        ID_CLEAR as i32,
        snap.items.iter().any(|i| i.is_done()),
    );
}

/// Enables the selection buttons for what is selected.
fn update_buttons(hwnd: HWND) {
    let list = ctl(hwnd, ID_LIST);
    let sel = selected_indices(list);
    let v = VIEW.lock().unwrap_or_else(|e| e.into_inner());
    let rows: Vec<&Row> = sel.iter().filter_map(|&i| v.rows.get(i)).collect();
    let any = |f: fn(&Row) -> bool| rows.iter().any(|r| f(r));
    ui::enable(hwnd, ID_RUN_NEXT as i32, any(|r| r.kind == Kind::Waiting));
    ui::enable(
        hwnd,
        ID_REMOVE as i32,
        !rows.is_empty(), // waiting, running (stopped first) and finished rows can all go
    );
    ui::enable(hwnd, ID_RETRY as i32, v.rows.iter().any(Row::retryable));
    ui::enable(
        hwnd,
        ID_DELETE_ORIGINALS as i32,
        v.rows.iter().any(|r| r.manageable().is_some()),
    );
    let any_staged = !STAGED.lock().unwrap_or_else(|e| e.into_inner()).is_empty();
    ui::enable(hwnd, ID_START as i32, any_staged);
}

/// The selected rows, with what post-compression actions need.
fn selection(hwnd: HWND) -> Vec<Selected> {
    let list = ctl(hwnd, ID_LIST);
    let sel = selected_indices(list);
    let v = VIEW.lock().unwrap_or_else(|e| e.into_inner());
    sel.iter()
        .filter_map(|&i| v.rows.get(i))
        .map(|r| {
            (
                r.path.clone(),
                r.kind,
                r.id,
                r.target(),
                r.output.clone(),
                r.source_hash.clone(),
                r.output_hash.clone(),
                r.verified,
                r.diagnostic.clone(),
            )
        })
        .collect()
}

/// Every row, in the form `selection` returns.
fn all_rows(_hwnd: HWND) -> Vec<Selected> {
    let v = VIEW.lock().unwrap_or_else(|e| e.into_inner());
    v.rows
        .iter()
        .map(|r| {
            (
                r.path.clone(),
                r.kind,
                r.id,
                r.target(),
                r.output.clone(),
                r.source_hash.clone(),
                r.output_hash.clone(),
                r.verified,
                r.diagnostic.clone(),
            )
        })
        .collect()
}

fn paths_of(sel: &[Selected], want: impl Fn(Kind) -> bool) -> Vec<PathBuf> {
    sel.iter()
        .filter(|s| want(s.1))
        .map(|s| s.0.clone())
        .collect()
}

/// (source, source hash, output, output hash) for the selected rows that can be managed.
fn manageable_of(sel: &[Selected]) -> Vec<(PathBuf, String, PathBuf, String)> {
    sel.iter()
        .filter(|s| s.1 == Kind::Smaller && s.7 && s.0.exists())
        .filter_map(|s| {
            let sh = s.5.clone()?;
            let out = s.4.clone().filter(|o| o.exists())?;
            let oh = s.6.clone()?;
            Some((s.0.clone(), sh, out, oh))
        })
        .collect()
}

fn run_next(hwnd: HWND, last: bool) {
    let app = super::app();
    let paths = paths_of(&selection(hwnd), |k| k == Kind::Waiting);
    if last {
        app.queue.move_to_back(&paths);
    } else {
        app.queue.move_to_front(&paths);
    }
    refresh_if_open();
}

/// Removes the selection: waiting items leave the queue, running items are stopped and leave
/// the list once stopped, finished rows leave the list.
fn remove(hwnd: HWND) {
    let app = super::app();
    let sel = selection(hwnd);
    let waiting = paths_of(&sel, |k| k == Kind::Waiting);
    let running = paths_of(&sel, |k| k == Kind::Running);
    let staged: Vec<PathBuf> = paths_of(&sel, |k| k == Kind::Staged);
    if !staged.is_empty() {
        STAGED
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .retain(|s| !staged.contains(&s.path));
    }
    let done: Vec<u64> = sel
        .iter()
        .filter(|s| {
            matches!(
                s.1,
                Kind::Smaller
                    | Kind::Unchanged
                    | Kind::Skipped
                    | Kind::Failed
                    | Kind::TimedOut
                    | Kind::Stopped
            )
        })
        .map(|s| s.2)
        .collect();
    if !waiting.is_empty() {
        app.remove_waiting(&waiting);
    }
    if !running.is_empty() {
        app.remove_running(&running);
    }
    if !done.is_empty() {
        app.progress.clear_finished(Some(&done));
    }
    refresh_if_open();
}

fn retry(hwnd: HWND, all: bool) {
    let app = super::app();
    let mut sel = selection(hwnd);
    let can = |s: &Selected| {
        matches!(
            s.1,
            Kind::Failed | Kind::TimedOut | Kind::Stopped | Kind::Skipped
        )
    };
    // Nothing selected (or nothing retryable in the selection): retry every row that can be.
    if all || !sel.iter().any(can) {
        sel = all_rows(hwnd);
    }
    let rows: Vec<&Selected> = sel.iter().filter(|s| can(s)).collect();
    let ids: Vec<u64> = rows.iter().map(|s| s.2).collect();
    // Retrying is the user's decision for these files: skipped ("already processed") ones, ones
    // over a limit and ones held back for RAM all run anyway, without changing any setting.
    let paths: Vec<(PathBuf, bool)> = rows.iter().map(|s| (s.0.clone(), true)).collect();
    app.retry(&ids, &paths);
    refresh_if_open();
}

fn stop_selected(hwnd: HWND) {
    let app = super::app();
    let sel = selection(hwnd);
    let running = paths_of(&sel, |k| k == Kind::Running);
    let waiting = paths_of(&sel, |k| k == Kind::Waiting);
    // A waiting item is stopped by taking it out of the queue: it never runs.
    if !waiting.is_empty() {
        app.remove_waiting(&waiting);
    }
    if !running.is_empty() {
        app.stop_running(&running);
    }
    refresh_if_open();
}

fn stop_all(hwnd: HWND) {
    let app = super::app();
    let (t, _) = app.progress.totals();
    let text = format!(
        "Stop all compression now?\n\n{}{} waiting picture{} will be removed from the list. Pictures already compressed are kept, and watched folders and the clipboard keep working.\n\nTo stop for a while instead, use Pause.",
        if t.running > 0 {
            "The picture being compressed is stopped, and "
        } else {
            ""
        },
        t.waiting,
        if t.waiting == 1 { "" } else { "s" },
    );
    if win::ask(hwnd, &text, "Stop all") {
        app.stop_all();
        refresh_if_open();
    }
}

fn open_selected(hwnd: HWND) {
    if let Some(s) = selection(hwnd).first() {
        win::shell_open(&s.3);
    }
}

fn select_all(hwnd: HWND) {
    set_state(ctl(hwnd, ID_LIST), -1, LVIS_SELECTED, LVIS_SELECTED);
    update_buttons(hwnd);
}

fn copy_paths(hwnd: HWND) {
    let app = super::app();
    let text: Vec<String> = selection(hwnd)
        .iter()
        .map(|s| s.3.display().to_string())
        .collect();
    if !text.is_empty() && clipboard::put_text(app, &text.join("\r\n")).is_err() {
        win::info(
            hwnd,
            "Could not use the clipboard. Try again.",
            "MediaCompact",
        );
    }
}

fn copy_diagnostics(hwnd: HWND) {
    let app = super::app();
    let text: Vec<String> = selection(hwnd)
        .iter()
        .map(|s| {
            if s.8.is_empty() {
                format!("File: {}", s.0.display())
            } else {
                s.8.clone()
            }
        })
        .collect();
    if !text.is_empty() && clipboard::put_text(app, &text.join("\r\n\r\n")).is_err() {
        win::info(
            hwnd,
            "Could not use the clipboard. Try again.",
            "MediaCompact",
        );
    }
}

/// Confirms, then moves the given originals to the Recycle Bin after checking both files.
fn delete_originals(hwnd: HWND, items: Vec<(PathBuf, String, PathBuf, String)>) {
    if items.is_empty() {
        return;
    }
    let n = items.len();
    let bytes: u64 = items
        .iter()
        .filter_map(|i| std::fs::metadata(&i.0).ok())
        .map(|m| m.len())
        .sum();
    let text = format!(
        "Move {n} original file{} ({}) to the Recycle Bin?\n\nYou can restore {} from the Recycle Bin until it is emptied. The smaller copies stay where they are.\n\nMediaCompact checks each original and smaller copy against what it saved before moving anything.",
        if n == 1 { "" } else { "s" },
        win::human(bytes),
        if n == 1 { "it" } else { "them" }
    );
    if win::message_box(
        hwnd,
        &text,
        "Delete originals",
        win::MB_YESNO | win::MB_ICONWARNING | MB_DEFBUTTON2,
    ) != win::IDYES
    {
        return;
    }
    let app = super::app();
    let (mut done, mut failed) = (0usize, Vec::new());
    for (src, sh, out, oh) in items {
        match app.engine.recycle_original(&src, &sh, &out, &oh) {
            Ok(()) => done += 1,
            Err(e) => failed.push(format!("{}: {e}", file_name(&src))),
        }
    }
    let mut msg = format!(
        "Moved {done} original file{} to the Recycle Bin.",
        if done == 1 { "" } else { "s" }
    );
    if !failed.is_empty() {
        msg += &format!(
            "\n\nKept in place because they could not be checked or moved:\n{}",
            failed
                .iter()
                .take(8)
                .cloned()
                .collect::<Vec<_>>()
                .join("\n")
        );
    }
    win::info(hwnd, &msg, "Delete originals");
    refresh_if_open();
}

/// Confirms, then replaces each original with its verified smaller copy.
fn replace_originals(hwnd: HWND, items: Vec<(PathBuf, String, PathBuf, String)>) {
    if items.is_empty() {
        return;
    }
    let n = items.len();
    let text = format!(
        "Replace {n} original file{} with the smaller compressed version{}?\n\nThe original full-size file is overwritten and the separate smaller copy is removed. This cannot be undone from the Recycle Bin.\n\nMediaCompact checks both files before replacing anything.",
        if n == 1 { "" } else { "s" },
        if n == 1 { "" } else { "s" }
    );
    if win::message_box(
        hwnd,
        &text,
        "Replace originals",
        win::MB_YESNO | win::MB_ICONWARNING | MB_DEFBUTTON2,
    ) != win::IDYES
    {
        return;
    }
    let app = super::app();
    let (mut done, mut failed) = (0usize, Vec::new());
    for (src, sh, out, oh) in items {
        match app.engine.replace_original(&src, &sh, &out, &oh) {
            Ok(()) => done += 1,
            Err(e) => failed.push(format!("{}: {e}", file_name(&src))),
        }
    }
    let mut msg = format!(
        "Replaced {done} original file{} with the smaller copy.",
        if done == 1 { "" } else { "s" }
    );
    if !failed.is_empty() {
        msg += &format!(
            "\n\nLeft unchanged because they could not be checked or replaced:\n{}",
            failed
                .iter()
                .take(8)
                .cloned()
                .collect::<Vec<_>>()
                .join("\n")
        );
    }
    win::info(hwnd, &msg, "Replace originals");
    refresh_if_open();
}

/// All finished rows that can have their originals managed.
fn all_manageable() -> Vec<(PathBuf, String, PathBuf, String)> {
    let v = VIEW.lock().unwrap_or_else(|e| e.into_inner());
    let mut seen = std::collections::HashSet::new();
    v.rows
        .iter()
        .filter_map(|r| r.manageable())
        .filter(|m| seen.insert(m.0.clone()))
        .collect()
}

/// The right-click menu for the selection; every action applies to all selected rows.
fn context_menu(hwnd: HWND, at: POINT) {
    let sel = selection(hwnd);
    let has = |k: Kind| sel.iter().any(|s| s.1 == k);
    let retry = sel.iter().any(|s| {
        matches!(
            s.1,
            Kind::Failed | Kind::TimedOut | Kind::Stopped | Kind::Skipped
        )
    });
    let has_retryable_row = VIEW
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .rows
        .iter()
        .any(Row::retryable);
    let has_output = sel.iter().any(|s| s.4.as_ref().is_some_and(|o| o.exists()));
    let can_manage = !manageable_of(&sel).is_empty();
    // SAFETY: popup-menu construction; destroyed before returning.
    unsafe {
        let menu = CreatePopupMenu();
        let add = |on: bool, id: usize, text: &str| {
            let flags = if on {
                MF_STRING
            } else {
                MF_STRING | MF_GRAYED | MF_DISABLED
            };
            AppendMenuW(menu, flags, id, win::wide(text).as_ptr());
        };
        let one = sel.len() == 1;
        add(one, CM_OPEN, "Open");
        add(one, CM_OPEN_ORIGINAL, "Open original");
        add(has_output, CM_OPEN_COMPRESSED, "Open compressed copy");
        add(one, CM_SHOW, "Show in folder");
        add(one, CM_PREVIEW, "Preview");
        add(
            one && has_output,
            CM_COMPARE,
            "Compare original and compressed",
        );
        AppendMenuW(menu, MF_SEPARATOR, 0, std::ptr::null());
        add(has(Kind::Waiting), CM_RUN_NEXT, "Run next");
        add(has(Kind::Waiting), CM_RUN_LAST, "Run last");
        let stop_text = match (has(Kind::Running), has(Kind::Waiting)) {
            (false, true) => "Stop (do not run)",
            _ => "Stop",
        };
        add(has(Kind::Running) || has(Kind::Waiting), CM_STOP, stop_text);
        add(!sel.is_empty(), CM_REMOVE, "Remove\tDel");
        let only_stopped =
            has(Kind::Stopped) && !has(Kind::Failed) && !has(Kind::TimedOut) && !has(Kind::Skipped);
        add(
            retry,
            CM_RETRY,
            if only_stopped { "Start again" } else { "Retry" },
        );
        add(
            has_retryable_row,
            CM_RETRY_ALL,
            "Retry all (skipped, failed and stopped)",
        );
        AppendMenuW(menu, MF_SEPARATOR, 0, std::ptr::null());
        add(
            can_manage,
            CM_DELETE_ORIGINAL,
            "Delete original (Recycle Bin)",
        );
        add(
            can_manage,
            CM_REPLACE_ORIGINAL,
            "Replace original with compressed",
        );
        AppendMenuW(menu, MF_SEPARATOR, 0, std::ptr::null());
        add(!sel.is_empty(), CM_COPY, "Copy path");
        add(!sel.is_empty(), CM_COPY_DIAG, "Copy task details");
        add(true, CM_SELECT_ALL, "Select all\tCtrl+A");
        let id = TrackPopupMenu(
            menu,
            TPM_RIGHTBUTTON | TPM_RETURNCMD,
            at.x,
            at.y,
            0,
            hwnd,
            std::ptr::null(),
        );
        DestroyMenu(menu);
        command(hwnd, id as usize, 0);
    }
}

/// The split button's arrow: the same Pause menu as the tray.
fn pause_menu(hwnd: HWND, below: RECT) {
    let app = super::app();
    // SAFETY: popup menu for our own window; `pause_menu` hands over a menu we destroy here.
    unsafe {
        let menu = tray::pause_menu(app);
        if app.queue.stats().paused_clipboard
            || app.queue.stats().paused_folders
            || app.queue.stats().paused_batches
        {
            // Resume everything, first in the list, as in the tray menu.
            let root = CreatePopupMenu();
            AppendMenuW(root, MF_STRING, 1001, win::wide("Resume all").as_ptr());
            AppendMenuW(root, MF_SEPARATOR, 0, std::ptr::null());
            AppendMenuW(root, MF_POPUP, menu as usize, win::wide("Pause").as_ptr());
            show_pause_popup(hwnd, root, below);
        } else {
            show_pause_popup(hwnd, menu, below);
        }
    }
}

/// # Safety
/// `menu` is a popup menu this call takes ownership of.
unsafe fn show_pause_popup(
    hwnd: HWND,
    menu: windows_sys::Win32::UI::WindowsAndMessaging::HMENU,
    below: RECT,
) {
    let app = super::app();
    let mut pt = POINT {
        x: below.left,
        y: below.bottom,
    };
    // SAFETY: as documented; the menu is destroyed before returning.
    unsafe {
        ClientToScreen(ctl(hwnd, ID_PAUSE as i32), &mut pt);
        let id = TrackPopupMenu(menu, TPM_RETURNCMD, pt.x, pt.y, 0, hwnd, std::ptr::null());
        DestroyMenu(menu);
        if id > 0 {
            tray::pause_command(app, id as usize);
            refresh_if_open();
        }
    }
}

fn command(hwnd: HWND, id: usize, code: usize) {
    let app = super::app();
    match id {
        IDCANCEL => {
            // SAFETY: closing our own window; the work goes on.
            unsafe { DestroyWindow(hwnd) };
        }
        IDOK => {
            // Enter: open the focused row when the list has the focus.
            // SAFETY: plain focus query.
            if unsafe { GetFocus() } == ctl(hwnd, ID_LIST) {
                open_selected(hwnd);
            }
        }
        ID_PAUSE => {
            if app.queue.stats().paused {
                app.resume(&Area::ALL);
            } else {
                app.pause(&Area::ALL, Hold::Restart);
            }
            refresh_if_open();
        }
        ID_STOP_ALL => stop_all(hwnd),
        ID_RUN_NEXT | CM_RUN_NEXT => run_next(hwnd, false),
        CM_RUN_LAST => run_next(hwnd, true),
        ID_REMOVE | CM_REMOVE => remove(hwnd),
        ID_RETRY | CM_RETRY => retry(hwnd, false),
        CM_RETRY_ALL => retry(hwnd, true),
        CM_STOP => stop_selected(hwnd),
        ID_CLEAR => {
            app.progress.clear_finished(None);
            refresh_if_open();
        }
        CM_OPEN => open_selected(hwnd),
        CM_OPEN_ORIGINAL => {
            if let Some(s) = selection(hwnd).first() {
                win::shell_open(&s.0);
            }
        }
        CM_OPEN_COMPRESSED => {
            if let Some(s) = selection(hwnd).first() {
                match s.4.as_ref().filter(|o| o.exists()) {
                    Some(out) => win::shell_open(out),
                    None => win::info(
                        hwnd,
                        "The compressed copy no longer exists.",
                        "MediaCompact",
                    ),
                }
            }
        }
        CM_PREVIEW => {
            if let Some(s) = selection(hwnd).first() {
                preview::open_preview(hwnd, &s.0);
            }
        }
        CM_COMPARE => {
            if let Some(s) = selection(hwnd).first() {
                let out = s.4.as_deref().filter(|o| o.exists());
                preview::open_compare(hwnd, &s.0, out);
            }
        }
        CM_DELETE_ORIGINAL => delete_originals(hwnd, manageable_of(&selection(hwnd))),
        CM_REPLACE_ORIGINAL => replace_originals(hwnd, manageable_of(&selection(hwnd))),
        ID_DELETE_ORIGINALS => delete_originals(hwnd, all_manageable()),
        ID_START => start_staged(hwnd),
        ID_ADD_FILES => {
            let files = picker::pick(hwnd, picker::Purpose::CompressFiles, None);
            if !files.is_empty() {
                submit_files(app, files);
                refresh_if_open();
            }
        }
        ID_FOLDERS => compress_ui::open(app, Vec::new()),
        ID_WATCHED => {
            let mut pt = POINT { x: 0, y: 0 };
            // SAFETY: converting a point of our own control.
            unsafe { ClientToScreen(ctl(hwnd, ID_WATCHED as i32), &mut pt) };
            tray::show_watched_at(app, hwnd, pt.x, pt.y);
        }
        ID_SETTINGS => settings::open(app),
        CM_SHOW => {
            if let Some(s) = selection(hwnd).first() {
                win::show_in_folder(&s.3);
            }
        }
        CM_COPY => copy_paths(hwnd),
        CM_COPY_DIAG => copy_diagnostics(hwnd),
        CM_SELECT_ALL => select_all(hwnd),
        x if x == ID_FILTER as usize && code == CBN_SELCHANGE => refresh_if_open(),
        _ => {}
    }
}

/// Fills a list cell's text on request (the list is virtual).
fn display_info(info: &mut NMLVDISPINFOW) {
    if info.item.mask & LVIF_TEXT == 0 || info.item.pszText.is_null() || info.item.cchTextMax <= 0 {
        return;
    }
    let v = VIEW.lock().unwrap_or_else(|e| e.into_inner());
    let text = v
        .rows
        .get(info.item.iItem as usize)
        .and_then(|r| r.cols.get(info.item.iSubItem as usize))
        .map(String::as_str)
        .unwrap_or("");
    // SAFETY: the list gave us a buffer of cchTextMax characters.
    let buf =
        unsafe { std::slice::from_raw_parts_mut(info.item.pszText, info.item.cchTextMax as usize) };
    win::fill_wide(buf, text);
}

/// Draws the Status cell of a running row as a small progress bar with its label, and colours
/// failures. Everything else is drawn by the list itself.
fn custom_draw(list: HWND, cd: &mut NMLVCUSTOMDRAW) -> LRESULT {
    match cd.nmcd.dwDrawStage {
        CDDS_PREPAINT => CDRF_NOTIFYITEMDRAW,
        CDDS_ITEMPREPAINT => CDRF_NOTIFYSUBITEMDRAW,
        s if s == CDDS_ITEMPREPAINT | CDDS_SUBITEM => {
            let v = VIEW.lock().unwrap_or_else(|e| e.into_inner());
            let Some(row) = v.rows.get(cd.nmcd.dwItemSpec) else {
                return CDRF_DODEFAULT;
            };
            if cd.iSubItem != 1 {
                // SAFETY: plain query.
                cd.clrText = unsafe { GetSysColor(COLOR_WINDOWTEXT) };
                return CDRF_NEWFONT;
            }
            if matches!(row.kind, Kind::Failed | Kind::TimedOut) {
                cd.clrText = FAIL_TEXT;
                return CDRF_NEWFONT;
            }
            if row.kind != Kind::Running {
                // SAFETY: plain query.
                cd.clrText = unsafe { GetSysColor(COLOR_WINDOWTEXT) };
                return CDRF_NEWFONT;
            }
            let cell = Cell {
                frac: row.frac,
                dim: row.paused || row.stopping,
                text: row.cols[1].clone(),
            };
            let (theme, dpi) = (v.theme, v.dpi);
            drop(v); // drawing talks to the list: hold no lock meanwhile
            draw_running_cell(list, cd, &cell, theme, dpi);
            CDRF_SKIPDEFAULT
        }
        _ => CDRF_DODEFAULT,
    }
}

/// What a running row's Status cell shows.
struct Cell {
    frac: f64,
    /// Paused or stopping: the bar is drawn in its paused colour.
    dim: bool,
    text: String,
}

fn draw_running_cell(list: HWND, cd: &NMLVCUSTOMDRAW, row: &Cell, theme: isize, dpi: u32) {
    let hdc = cd.nmcd.hdc;
    let rc = cd.nmcd.rc;
    let p = |v: i32| ui::px(v, dpi);
    // SAFETY: drawing into the device context the list handed us, inside its cell rectangle.
    unsafe {
        let selected = SendMessageW(
            list,
            LVM_GETITEMSTATE,
            cd.nmcd.dwItemSpec,
            LVIS_SELECTED as isize,
        ) != 0;
        let focused = GetFocus() == list;
        let (bg, fg) = match (selected, focused) {
            (true, true) => (COLOR_HIGHLIGHT, COLOR_HIGHLIGHTTEXT),
            (true, false) => (COLOR_BTNFACE, COLOR_WINDOWTEXT),
            _ => (COLOR_WINDOW, COLOR_WINDOWTEXT),
        };
        FillRect(hdc, &rc, GetSysColorBrush(bg));
        let bar_w = (rc.right - rc.left - p(12)).clamp(0, p(72));
        let bar_h = p(10);
        let top = rc.top + (rc.bottom - rc.top - bar_h) / 2;
        let bar = RECT {
            left: rc.left + p(6),
            top,
            right: rc.left + p(6) + bar_w,
            bottom: top + bar_h,
        };
        let fill = RECT {
            right: bar.left + ((bar.right - bar.left) as f64 * row.frac) as i32,
            ..bar
        };
        if theme != 0 {
            let state = if row.dim { PBFS_PAUSED } else { PBFS_NORMAL };
            DrawThemeBackground(theme as _, hdc, PP_BAR, 0, &bar, std::ptr::null());
            DrawThemeBackground(theme as _, hdc, PP_FILL, state, &fill, std::ptr::null());
        } else {
            FrameRect(hdc, &bar, GetSysColorBrush(COLOR_GRAYTEXT));
            FillRect(hdc, &fill, GetSysColorBrush(COLOR_HIGHLIGHT));
        }
        let mut text_rc = RECT {
            left: bar.right + p(8),
            ..rc
        };
        SetBkMode(hdc, TRANSPARENT as i32);
        SetTextColor(hdc, GetSysColor(fg));
        let text = win::wide(&row.text);
        DrawTextW(
            hdc,
            text.as_ptr(),
            -1,
            &mut text_rc,
            DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS | DT_NOPREFIX,
        );
    }
}

/// True for a file extension this app can compress.
fn is_media(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| MEDIA_EXTENSIONS.iter().any(|x| e.eq_ignore_ascii_case(x)))
}

/// Files or folders dropped on the window: files are added as they are, folders are searched
/// for pictures (sub-folders included) and everything is queued as one batch.
fn on_drop(hwnd: HWND, app: &App, drop: HDROP) {
    const MAX_FILES: usize = 100_000;
    let mut files: Vec<PathBuf> = Vec::new();
    // SAFETY: the shell gave us this drop handle; DragFinish frees it.
    unsafe {
        let n = DragQueryFileW(drop, u32::MAX, std::ptr::null_mut(), 0);
        for i in 0..n.min(1024) {
            let mut buf = vec![0u16; 2048];
            let len = DragQueryFileW(drop, i, buf.as_mut_ptr(), buf.len() as u32) as usize;
            if len == 0 || len >= buf.len() {
                continue;
            }
            let p = PathBuf::from(String::from_utf16_lossy(&buf[..len]));
            if p.is_dir() {
                let rule = crate::config::FolderRule {
                    recursive: true,
                    path: p.display().to_string(),
                    ..crate::config::FolderRule::default()
                };
                crate::engine::scan(&rule, &p, &mut files);
            } else if p.is_file() && is_media(&p) {
                files.push(p);
            }
            if files.len() >= MAX_FILES {
                break;
            }
        }
        DragFinish(drop);
    }
    files.retain(|f| !crate::storage::archive::contains(f));
    files.sort();
    files.dedup();
    files.truncate(MAX_FILES);
    if files.is_empty() {
        win::info(
            hwnd,
            "No pictures to compress were found in what you dropped. Supported types are PNG, BMP, JPEG and WebP.",
            "MediaCompact",
        );
        return;
    }
    submit_files(app, files);
    refresh_if_open();
}

/// Compresses `files` right away or stages them until the user presses Start, depending on the
/// "start on drop" setting.
fn submit_files(app: &App, files: Vec<PathBuf>) {
    if app.engine.config().start_on_drop {
        tray::batches_paused_note(app);
        app.start_batch_asking(files, false);
    } else {
        let mut staged = STAGED.lock().unwrap_or_else(|e| e.into_inner());
        let mut next = NEXT_STAGED_ID.load(Ordering::Relaxed);
        for f in files {
            if staged.iter().any(|s| s.path == f) {
                continue;
            }
            next += 1;
            let size = std::fs::metadata(&f).map(|m| m.len()).unwrap_or(0);
            staged.push(Staged {
                id: next,
                path: f,
                size,
            });
        }
        NEXT_STAGED_ID.store(next, Ordering::Relaxed);
    }
}

/// Moves the staged files into the queue.
fn start_staged(hwnd: HWND) {
    let files: Vec<PathBuf> = {
        let mut staged = STAGED.lock().unwrap_or_else(|e| e.into_inner());
        staged.drain(..).map(|s| s.path).collect()
    };
    if files.is_empty() {
        return;
    }
    let app = super::app();
    tray::batches_paused_note(app);
    app.start_batch_asking(files, false);
    refresh_if_open();
    let _ = hwnd;
}

fn notify(hwnd: HWND, lp: LPARAM) -> LRESULT {
    // SAFETY: for WM_NOTIFY, lp points to the NMHDR of the sending control, followed by the
    // notification's own fields for the codes handled here.
    let hdr = unsafe { &*(lp as *const NMHDR) };
    if hdr.idFrom == ID_PAUSE && hdr.code == BCN_DROPDOWN {
        // SAFETY: BCN_DROPDOWN carries an NMBCDROPDOWN.
        let dd = unsafe { &*(lp as *const NMBCDROPDOWN) };
        pause_menu(hwnd, dd.rcButton);
        return 0;
    }
    if hdr.idFrom != ID_LIST as usize {
        return 0;
    }
    let list = hdr.hwndFrom;
    match hdr.code {
        LVN_GETDISPINFOW => {
            // SAFETY: LVN_GETDISPINFOW carries an NMLVDISPINFOW we may write to.
            display_info(unsafe { &mut *(lp as *mut NMLVDISPINFOW) });
        }
        NM_CUSTOMDRAW => {
            // SAFETY: a list view's NM_CUSTOMDRAW carries an NMLVCUSTOMDRAW.
            return custom_draw(list, unsafe { &mut *(lp as *mut NMLVCUSTOMDRAW) });
        }
        LVN_ITEMCHANGED | LVN_ODSTATECHANGED => update_buttons(hwnd),
        NM_DBLCLK | NM_RETURN => open_selected(hwnd),
        NM_RCLICK => {
            let mut pt = POINT { x: 0, y: 0 };
            // SAFETY: plain query.
            unsafe { GetCursorPos(&mut pt) };
            // Right-click selects the row under the pointer, like Explorer does.
            let mut local = pt;
            // SAFETY: converting the cursor point into the list's client area.
            unsafe { ScreenToClient(list, &mut local) };
            let mut hit = LVHITTESTINFO {
                pt: local,
                ..Default::default()
            };
            // SAFETY: list-view hit test reads the struct during the call.
            let row = unsafe { SendMessageW(list, 0x1012, 0, (&raw mut hit) as isize) };
            if row >= 0 {
                // SAFETY: list-view state query on our own control.
                let selected = unsafe {
                    SendMessageW(
                        list,
                        0x102C,
                        row as usize,
                        (LVIS_SELECTED | LVIS_FOCUSED) as isize,
                    )
                } as u32;
                if selected & LVIS_SELECTED == 0 {
                    set_state(list, -1, 0, LVIS_SELECTED | LVIS_FOCUSED);
                    set_state(
                        list,
                        row as isize,
                        LVIS_SELECTED | LVIS_FOCUSED,
                        LVIS_SELECTED | LVIS_FOCUSED,
                    );
                }
            }
            context_menu(hwnd, pt);
        }
        LVN_KEYDOWN => {
            // SAFETY: LVN_KEYDOWN carries an NMLVKEYDOWN.
            let key = unsafe { &*(lp as *const NMLVKEYDOWN) }.wVKey;
            // SAFETY: plain keyboard-state query.
            let ctrl = unsafe { GetKeyState(VK_CONTROL) } < 0;
            if key == VK_DELETE {
                remove(hwnd);
            } else if ctrl && key == u16::from(b'A') {
                select_all(hwnd);
            }
        }
        _ => {}
    }
    0
}

unsafe extern "system" fn proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_COMMAND => {
            command(hwnd, wp & 0xFFFF, wp >> 16);
            0
        }
        WM_NOTIFY => notify(hwnd, lp),
        WM_TIMER if wp == TIMER => {
            refresh(hwnd);
            0
        }
        WM_DROPFILES => {
            on_drop(hwnd, super::app(), wp as HDROP);
            0
        }
        WM_SIZE => {
            layout(hwnd);
            0
        }
        WM_GETMINMAXINFO => {
            let dpi = VIEW.lock().unwrap_or_else(|e| e.into_inner()).dpi;
            // SAFETY: lp points to a MINMAXINFO we may write to.
            let mmi = unsafe { &mut *(lp as *mut MINMAXINFO) };
            mmi.ptMinTrackSize.x = ui::px(MIN_W, dpi);
            mmi.ptMinTrackSize.y = ui::px(MIN_H, dpi);
            0
        }
        WM_CONTEXTMENU if wp as HWND == ctl(hwnd, ID_LIST) => {
            // Shift+F10 or the menu key: show the menu at the focused row's corner.
            let (x, y) = (
                (lp & 0xFFFF) as i16 as i32,
                ((lp >> 16) & 0xFFFF) as i16 as i32,
            );
            let mut pt = POINT { x, y };
            if x == -1 && y == -1 {
                pt = POINT { x: 0, y: 0 };
                // SAFETY: converting a point of our own control.
                unsafe { ClientToScreen(ctl(hwnd, ID_LIST), &mut pt) };
            }
            context_menu(hwnd, pt);
            0
        }
        WM_THEMECHANGED => {
            let mut v = VIEW.lock().unwrap_or_else(|e| e.into_inner());
            // SAFETY: closing and reopening our own theme handle.
            unsafe {
                if v.theme != 0 {
                    CloseThemeData(v.theme as _);
                }
                v.theme =
                    OpenThemeData(ctl(hwnd, ID_LIST), win::wide("PROGRESS").as_ptr()) as isize;
            }
            0
        }
        WM_CLOSE => {
            // SAFETY: closing our own window; the work goes on.
            unsafe { DestroyWindow(hwnd) };
            0
        }
        WM_DESTROY => {
            // SAFETY: the timer belongs to this window.
            unsafe { KillTimer(hwnd, TIMER) };
            WINDOW.store(0, Ordering::Relaxed);
            let mut v = VIEW.lock().unwrap_or_else(|e| e.into_inner());
            v.rows = Vec::new();
            v.version = u64::MAX;
            v.active = false;
            if v.theme != 0 {
                // SAFETY: opened in `build`.
                unsafe { CloseThemeData(v.theme as _) };
                v.theme = 0;
            }
            drop(v);
            for f in [&FONT, &HEAD_FONT] {
                let h = f.swap(0, Ordering::Relaxed);
                if h != 0 {
                    // SAFETY: created in `build`; no control uses it any more.
                    unsafe { DeleteObject(h as _) };
                }
            }
            super::trim_working_set(); // give the window's memory back to Windows
            0
        }
        // SAFETY: default handling.
        _ => unsafe { DefWindowProcW(hwnd, msg, wp, lp) },
    }
}
