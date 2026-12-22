//! The Compress folders window: choose one or more folders, tick the ones to run, and give each
//! its own settings (sub-folders, quality, file type, speed, where copies go, how they are
//! named, what happens to the originals, and whether to keep watching it).
//!
//! ```text
//!  Compress folders
//!  Add folders, tick the ones to compress now, and choose settings for each one.
//!  ┌[x] Folder ───────────────────────────┬ Pictures ──────┬ Settings ──────────────────┐
//!  │[x] D:\Screens\2026                    │ 412 (186 MB)   │ with sub-folders, ...      │
//!  │[ ] E:\Photos\Trip                     │ counting...    │ originals to Recycle Bin   │
//!  └───────────────────────────────────────┴────────────────┴────────────────────────────┘
//!  [Add folders...] [Remove]                                 [Use these settings for all]
//!  ┌ Settings for 2026 ────────────────────────────────────────────────────────────────┐
//!  │ [x] Include sub-folders                                                            │
//!  │ Quality      [Balanced (reduce quality 25%)        v]                             │
//!  │ File type    [Whichever is smallest (PNG or WebP)  v]                             │
//!  │ Speed        [Fast - lightest on your PC           v]                             │
//!  │ Save copies  [Next to the original  v] [                       ] [Browse...]      │
//!  │ Name copies  [photo_compressed.png  v] [                                  ]      │
//!  │ Originals    [Go to the Recycle Bin v] [                       ] [Browse...]      │
//!  │              Once its smaller copy is saved and checked, each original goes ...   │
//!  │ [ ] Keep watching this folder with these settings                                  │
//!  └────────────────────────────────────────────────────────────────────────────────────┘
//!  1 folder ticked: 412 pictures, 186 MB                  [Start compressing] [Cancel]
//! ```
//!
//! Folders come from the standard Windows picker (several at once) or by dragging them in
//! from Explorer. A folder starts with the settings it had last time here, else its watched
//! folder settings, else the settings used last. Pictures are counted in the background.
//! Starting queues every ticked folder as one batch with its own settings and opens the
//! progress window.
// Window handles are opaque values: passing one around is not a raw-pointer dereference.
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use super::picker::{self, Purpose};
use super::rules::{self, DESTS, NAMES};
use super::settings::{EFFORTS, FORMATS};
use super::ui::{self, Builder, PRESETS, ctl, text};
use super::{App, preview, progress_ui, tray, win};
use crate::config::{Config, Destination, FolderRule, Mode, Originals};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::DeleteObject;
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::Controls::{
    ICC_LISTVIEW_CLASSES, ICC_STANDARD_CLASSES, INITCOMMONCONTROLSEX, InitCommonControlsEx,
    LVCOLUMNW, LVITEMW, NMHDR, NMLISTVIEW, NMLVKEYDOWN,
};
use windows_sys::Win32::UI::HiDpi::GetDpiForSystem;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::SetFocus;
use windows_sys::Win32::UI::Shell::{DragAcceptFiles, DragFinish, DragQueryFileW, HDROP};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    AdjustWindowRectEx, CW_USEDEFAULT, CreateWindowExW, DefWindowProcW, DestroyWindow, IDC_ARROW,
    IsDialogMessageW, LoadCursorW, MSG, PostMessageW, RegisterClassW, SW_SHOW, SendMessageW,
    SetForegroundWindow, ShowWindow, WM_CLOSE, WM_COMMAND, WM_DESTROY, WM_DROPFILES, WM_NOTIFY,
    WM_SETFONT, WNDCLASSW, WS_CAPTION, WS_EX_ACCEPTFILES, WS_EX_CLIENTEDGE, WS_MINIMIZEBOX,
    WS_OVERLAPPED, WS_SYSMENU, WS_TABSTOP,
};

static WINDOW: AtomicIsize = AtomicIsize::new(0);
static FONT: AtomicIsize = AtomicIsize::new(0);
static HEAD_FONT: AtomicIsize = AtomicIsize::new(0);
/// True while the settings controls are being filled from a folder (their change events are
/// then not changes made by the user).
static LOADING: AtomicBool = AtomicBool::new(false);
static NEXT_ID: AtomicU64 = AtomicU64::new(0);
static ENTRIES: Mutex<Vec<Entry>> = Mutex::new(Vec::new());
/// Finished background counts, by entry id: (generation, files, bytes).
static COUNTS: Mutex<Option<HashMap<u64, Counted>>> = Mutex::new(None);

/// A finished count: (generation it was made for, pictures, their total size).
type Counted = (u64, Vec<PathBuf>, u64);
/// The originals choice shown before the last change (to undo an unconfirmed Recycle Bin).
static ORIGINALS_BEFORE: AtomicIsize = AtomicIsize::new(0);

/// One folder in the list.
struct Entry {
    id: u64,
    rule: FolderRule,
    ticked: bool,
    /// Save these settings as the watched folder's (or start watching it).
    watch: bool,
    /// It is a watched folder already.
    watched: bool,
    /// Bumped whenever a setting that changes which files count changes.
    generation: u64,
    /// The pictures found, once counted.
    files: Option<(Vec<PathBuf>, u64)>,
}

/// What this window remembers between runs (in the data folder): the settings used last, and
/// the settings each folder had last time (at most `MAX_REMEMBERED`).
#[derive(Default, Serialize, Deserialize)]
struct Memory {
    #[serde(default)]
    defaults: Option<FolderRule>,
    #[serde(default)]
    folders: Vec<FolderRule>,
}

const MEMORY_FILE: &str = "compress-folders.json";
const MAX_REMEMBERED: usize = 50;

const IDOK: usize = 1; // Start compressing
const IDCANCEL: usize = 2;
const ID_LIST: i32 = 500;
const ID_ADD: usize = 501;
const ID_REMOVE: usize = 502;
const ID_ALL: usize = 503;
const ID_GROUP: i32 = 504;
const ID_RECURSIVE: i32 = 505;
const ID_QUALITY: i32 = 506;
const ID_FORMAT: i32 = 507;
const ID_EFFORT: i32 = 508;
const ID_DEST: i32 = 509;
const ID_DEST_TEXT: i32 = 510;
const ID_DEST_BROWSE: usize = 511;
const ID_NAME: i32 = 512;
const ID_NAME_TEXT: i32 = 513;
const ID_ORIGINALS: i32 = 514;
const ID_ORIGINALS_TEXT: i32 = 515;
const ID_ORIGINALS_BROWSE: usize = 516;
const ID_ORIGINALS_NOTE: i32 = 517;
const ID_WATCH: i32 = 518;
const ID_SUMMARY: i32 = 519;
const ID_HEAD: i32 = 520;
const ID_INTRO: i32 = 521;
const ID_MIN_KB: i32 = 522;
const ID_MAX_MB: i32 = 523;
const ID_MIN_SAVE: i32 = 524;
const ID_WORKERS: i32 = 525;
const ID_TIMEOUT: i32 = 526;
const ID_PREVIEW: usize = 527;
/// The most pictures offered at once (the settings file allows up to 16).
const MAX_AT_ONCE: u32 = 8;
/// Controls that belong to the settings group (enabled only while a folder is selected).
const GROUP_CONTROLS: [i32; 16] = [
    ID_RECURSIVE,
    ID_MIN_KB,
    ID_MAX_MB,
    ID_MIN_SAVE,
    ID_QUALITY,
    ID_FORMAT,
    ID_EFFORT,
    ID_DEST,
    ID_DEST_TEXT,
    ID_DEST_BROWSE as i32,
    ID_NAME,
    ID_NAME_TEXT,
    ID_ORIGINALS,
    ID_ORIGINALS_TEXT,
    ID_ORIGINALS_BROWSE as i32,
    ID_WATCH,
];

const WM_COUNTED: u32 = super::WM_APP + 20;
const WM_ASK_FOLDERS: u32 = super::WM_APP + 21;

const CLIENT_W: i32 = 760;
const CLIENT_H: i32 = 680;

// Common-control messages and flags.
const LVM_FIRST: u32 = 0x1000;
const LVM_DELETEALLITEMS: u32 = LVM_FIRST + 9;
const LVM_GETNEXTITEM: u32 = LVM_FIRST + 12;
const LVM_SETITEMSTATE: u32 = LVM_FIRST + 43;
const LVM_GETITEMSTATE: u32 = LVM_FIRST + 44;
const LVM_SETEXTENDEDLISTVIEWSTYLE: u32 = LVM_FIRST + 54;
const LVM_INSERTITEMW: u32 = LVM_FIRST + 77;
const LVM_SETITEMTEXTW: u32 = LVM_FIRST + 116;
const LVM_INSERTCOLUMNW: u32 = LVM_FIRST + 97;
const LVS_REPORT: u32 = 0x1;
const LVS_SHOWSELALWAYS: u32 = 0x8;
const LVS_EX_CHECKBOXES: usize = 0x4;
const LVS_EX_FULLROWSELECT: usize = 0x20;
const LVS_EX_LABELTIP: usize = 0x4000;
const LVS_EX_DOUBLEBUFFER: usize = 0x10000;
const LVIF_TEXT: u32 = 0x1;
const LVIF_STATE: u32 = 0x8;
const LVIS_SELECTED: u32 = 0x2;
const LVIS_STATEIMAGEMASK: u32 = 0xF000;
const LVNI_SELECTED: usize = 0x2;
const LVCF_WIDTH: u32 = 0x2;
const LVCF_TEXT: u32 = 0x4;
const LVN_ITEMCHANGED: u32 = (-101i32) as u32;
const LVN_KEYDOWN: u32 = (-155i32) as u32;
const BN_CLICKED: usize = 0;
const CBN_SELCHANGE: usize = 1;
const EN_CHANGE: usize = 0x300;
const BS_GROUPBOX: u32 = 0x7;
const SS_NOPREFIX: u32 = 0x80;
const SS_ENDELLIPSIS: u32 = 0x4000;
const VK_DELETE: u16 = 0x2E;

fn checked_state(on: bool) -> u32 {
    // INDEXTOSTATEIMAGEMASK: image 1 = unticked, 2 = ticked.
    if on { 2 << 12 } else { 1 << 12 }
}

pub fn is_open() -> bool {
    WINDOW.load(Ordering::Relaxed) != 0
}

/// Lets Tab, Enter and Esc work in the window while it is open.
pub fn pre_translate(msg: &MSG) -> bool {
    let h = WINDOW.load(Ordering::Relaxed);
    // SAFETY: IsDialogMessageW only inspects the message for our own window.
    h != 0 && unsafe { IsDialogMessageW(h as HWND, msg) } != 0
}

fn memory_path(app: &App) -> PathBuf {
    app.engine.data_dir.join(MEMORY_FILE)
}

fn load_memory(app: &App) -> Memory {
    std::fs::read(memory_path(app))
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

/// Remembers `rules` (the folders just started) and the last of them as the new defaults.
fn save_memory(app: &App, rules: &[FolderRule]) {
    let mut m = load_memory(app);
    for r in rules {
        m.folders.retain(|f| !f.path.eq_ignore_ascii_case(&r.path));
        m.folders.push(r.clone());
    }
    let extra = m.folders.len().saturating_sub(MAX_REMEMBERED);
    m.folders.drain(..extra);
    if let Some(last) = rules.last() {
        m.defaults = Some(FolderRule {
            path: String::new(),
            ..last.clone()
        });
    }
    if let Ok(json) = serde_json::to_vec_pretty(&m) {
        let _ = crate::storage::atomic_write(&memory_path(app), &json);
    }
}

/// The starting settings for `path`: last time's here, else the watched folder's, else the
/// settings used last, else the app's defaults. Returns (rule, is watched).
fn starting_rule(app: &App, memory: &Memory, path: &Path) -> (FolderRule, bool) {
    let p = path.display().to_string();
    let cfg = app.engine.config();
    let watched = cfg.folders.iter().find(|r| r.path.eq_ignore_ascii_case(&p));
    let rule = memory
        .folders
        .iter()
        .find(|r| r.path.eq_ignore_ascii_case(&p))
        .or(watched)
        .cloned()
        .unwrap_or_else(|| FolderRule {
            path: p.clone(),
            enabled: true,
            ..memory.defaults.clone().unwrap_or_default()
        });
    (FolderRule { path: p, ..rule }, watched.is_some())
}

/// Opens the window (or brings it forward) and adds `folders`. With no folder to show, the
/// picker opens right away, since choosing folders is the first step.
pub fn open(app: &Arc<App>, folders: Vec<PathBuf>) {
    let existing = WINDOW.load(Ordering::Relaxed);
    if existing != 0 {
        // SAFETY: focusing our own window.
        unsafe { SetForegroundWindow(existing as HWND) };
        add_folders(existing as HWND, app, folders);
        return;
    }
    // SAFETY: standard class registration and window creation on the UI thread.
    unsafe {
        let icc = INITCOMMONCONTROLSEX {
            dwSize: std::mem::size_of::<INITCOMMONCONTROLSEX>() as u32,
            dwICC: ICC_STANDARD_CLASSES | ICC_LISTVIEW_CLASSES,
        };
        InitCommonControlsEx(&icc);
        let hinst = GetModuleHandleW(std::ptr::null());
        let class = win::wide("MediaCompactCompressFolders");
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
        RegisterClassW(&wc);
        let dpi = GetDpiForSystem().max(96);
        let style = WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX;
        let mut r = RECT {
            left: 0,
            top: 0,
            right: ui::px(CLIENT_W, dpi),
            bottom: ui::px(CLIENT_H, dpi),
        };
        AdjustWindowRectEx(&mut r, style, 0, WS_EX_ACCEPTFILES);
        let title = win::wide("Compress folders");
        let hwnd = CreateWindowExW(
            WS_EX_ACCEPTFILES,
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
        let icon = tray::icon_for(super::TrayState::Idle);
        SendMessageW(
            hwnd,
            windows_sys::Win32::UI::WindowsAndMessaging::WM_SETICON,
            0,
            icon,
        );
        SendMessageW(
            hwnd,
            windows_sys::Win32::UI::WindowsAndMessaging::WM_SETICON,
            1,
            icon,
        );
        build(hwnd, dpi, &app.engine.config());
        DragAcceptFiles(hwnd, 1);
        ShowWindow(hwnd, SW_SHOW);
        SetForegroundWindow(hwnd);
        let empty = folders.is_empty();
        add_folders(hwnd, app, folders);
        show_selection(hwnd);
        if empty {
            PostMessageW(hwnd, WM_ASK_FOLDERS, 0, 0);
        }
    }
}

fn build(hwnd: HWND, dpi: u32, cfg: &Config) {
    let font = ui::message_font(dpi);
    let head = ui::headline_font(dpi);
    FONT.store(font as isize, Ordering::Relaxed);
    HEAD_FONT.store(head as isize, Ordering::Relaxed);
    let mut b = Builder::new(hwnd, font, dpi);
    let h = b.child(
        "STATIC",
        "Compress folders",
        SS_NOPREFIX,
        0,
        (16, 12, 728, 28),
        ID_HEAD,
    );
    // SAFETY: setting the headline font on our own control.
    unsafe { SendMessageW(h, WM_SETFONT, head as usize, 1) };
    b.child(
        "STATIC",
        "Add folders, tick the ones to compress now, and choose settings for each one. You can also drag folders here from Explorer.",
        SS_NOPREFIX,
        0,
        (16, 42, 728, 34),
        ID_INTRO,
    );
    let list = b.child(
        "SysListView32",
        "",
        LVS_REPORT | LVS_SHOWSELALWAYS | WS_TABSTOP,
        WS_EX_CLIENTEDGE,
        (16, 80, 728, 130),
        ID_LIST,
    );
    // SAFETY: list-view setup on our own control; column texts outlive each call.
    unsafe {
        SendMessageW(
            list,
            LVM_SETEXTENDEDLISTVIEWSTYLE,
            0,
            (LVS_EX_CHECKBOXES | LVS_EX_FULLROWSELECT | LVS_EX_DOUBLEBUFFER | LVS_EX_LABELTIP)
                as isize,
        );
        for (i, (name, w)) in [("Folder", 330), ("Pictures", 130), ("Settings", 240)]
            .iter()
            .enumerate()
        {
            let mut t = win::wide(name);
            let col = LVCOLUMNW {
                mask: LVCF_WIDTH | LVCF_TEXT,
                cx: ui::px(*w, dpi),
                pszText: t.as_mut_ptr(),
                ..Default::default()
            };
            SendMessageW(list, LVM_INSERTCOLUMNW, i, (&raw const col) as isize);
        }
    }
    b.y = 218;
    b.button(16, 120, "Add folders...", ID_ADD, false);
    b.button(144, 90, "Remove", ID_REMOVE, false);
    b.button(242, 140, "Preview picture...", ID_PREVIEW, false);
    b.button(532, 212, "Use these settings for all", ID_ALL, false);

    b.child(
        "BUTTON",
        "Settings",
        BS_GROUPBOX,
        0,
        (16, 252, 728, 340),
        ID_GROUP,
    );
    b.y = 274;
    b.check(32, 400, "Include sub-folders", ID_RECURSIVE, false);
    b.y += 28;
    b.label_at(32, 130, "Quality");
    b.combo(170, 420, ID_QUALITY, &rules::quality_items(), 0);
    b.y += 30;
    b.label_at(32, 130, "File type");
    let formats: Vec<&str> = std::iter::once("Use the default setting")
        .chain(FORMATS.iter().map(|f| f.0))
        .collect();
    b.combo(170, 420, ID_FORMAT, &formats, 0);
    b.y += 30;
    b.label_at(32, 130, "Speed");
    let efforts: Vec<&str> = std::iter::once("Use the default setting")
        .chain(EFFORTS.iter().map(|e| e.0))
        .collect();
    b.combo(170, 420, ID_EFFORT, &efforts, 0);
    b.y += 30;
    // Which pictures are worth it: empty boxes use the app's defaults, shown inside them.
    let e = &cfg.eligibility;
    b.label_at(32, 130, "Skip pictures");
    b.label_at(170, 50, "under");
    cue(b.edit(220, 64, "", ID_MIN_KB, true, 0), e.min_input_kb);
    b.label_at(290, 70, "KB or over");
    cue(b.edit(362, 56, "", ID_MAX_MB, true, 0), e.max_input_mb);
    b.label_at(424, 26, "MB");
    b.label_at(470, 150, "Keep copies smaller by");
    cue(
        b.edit(622, 44, "", ID_MIN_SAVE, true, 0),
        e.min_savings_percent,
    );
    b.label_at(670, 60, "% or more");
    b.y += 34;
    b.label_at(32, 130, "Save copies");
    b.combo(170, 250, ID_DEST, &DESTS, 0);
    b.edit(428, 214, "", ID_DEST_TEXT, false, 0);
    b.button(650, 80, "Browse...", ID_DEST_BROWSE, false);
    b.y += 30;
    b.label_at(32, 130, "Name copies");
    b.combo(170, 250, ID_NAME, &NAMES.map(|n| n.0), 0);
    b.edit(428, 302, "", ID_NAME_TEXT, false, 0);
    b.y += 34;
    b.label_at(32, 130, "Originals");
    b.combo(170, 250, ID_ORIGINALS, &ui::ORIGINALS, 0);
    b.edit(428, 214, "", ID_ORIGINALS_TEXT, false, 0);
    b.button(650, 80, "Browse...", ID_ORIGINALS_BROWSE, false);
    b.y += 28;
    b.note(170, 560, 32, "", ID_ORIGINALS_NOTE);
    b.y += 34;
    b.check(
        32,
        690,
        "Keep watching this folder with these settings",
        ID_WATCH,
        false,
    );

    // How hard MediaCompact works, for everything it compresses (the same as in Settings).
    b.y = 604;
    b.label_at(16, 140, "For all compressing:");
    let at_once: Vec<String> = (1..=MAX_AT_ONCE)
        .map(|n| match n {
            1 => "1 picture at a time".to_string(),
            n => format!("{n} pictures at a time"),
        })
        .collect();
    let at_once: Vec<&str> = at_once.iter().map(String::as_str).collect();
    let workers = (cfg.resources.workers.clamp(1, MAX_AT_ONCE) - 1) as usize;
    b.combo(160, 190, ID_WORKERS, &at_once, workers);
    b.label_at(366, 170, "Give up on a picture after");
    b.edit(
        540,
        56,
        &cfg.resources.timeout_seconds.to_string(),
        ID_TIMEOUT,
        true,
        0,
    );
    b.label_at(602, 70, "seconds");
    b.child(
        "STATIC",
        "",
        SS_NOPREFIX | SS_ENDELLIPSIS,
        0,
        (16, 648, 470, 20),
        ID_SUMMARY,
    );
    b.y = 642;
    b.button(494, 150, "Start compressing", IDOK, true);
    b.button(652, 92, "Cancel", IDCANCEL, false);
}

/// Shows the default inside an empty number box ("100 (default)").
fn cue(edit: HWND, default: u32) {
    const EM_SETCUEBANNER: u32 = 0x1501;
    let t = win::wide(format!("{default}"));
    // SAFETY: the edit copies the text; TRUE keeps it shown while the box has focus.
    unsafe { SendMessageW(edit, EM_SETCUEBANNER, 1, t.as_ptr() as isize) };
}

fn list(hwnd: HWND) -> HWND {
    ctl(hwnd, ID_LIST)
}

fn selected_indices(hwnd: HWND) -> Vec<usize> {
    let mut out = Vec::new();
    let mut i: isize = -1;
    loop {
        // SAFETY: plain list-view query.
        i = unsafe {
            SendMessageW(
                list(hwnd),
                LVM_GETNEXTITEM,
                i as usize,
                LVNI_SELECTED as isize,
            )
        };
        if i < 0 {
            return out;
        }
        out.push(i as usize);
    }
}

fn set_item_text(hwnd: HWND, index: usize, column: i32, s: &str) {
    let mut t = win::wide(s);
    let item = LVITEMW {
        iSubItem: column,
        pszText: t.as_mut_ptr(),
        ..Default::default()
    };
    // SAFETY: the item text is copied by the list during the call.
    unsafe {
        SendMessageW(
            list(hwnd),
            LVM_SETITEMTEXTW,
            index,
            (&raw const item) as isize,
        )
    };
}

fn set_item_state(hwnd: HWND, index: isize, state: u32, mask: u32) {
    let item = LVITEMW {
        state,
        stateMask: mask,
        ..Default::default()
    };
    // SAFETY: LVM_SETITEMSTATE reads the struct during the call; -1 means every item.
    unsafe {
        SendMessageW(
            list(hwnd),
            LVM_SETITEMSTATE,
            index as usize,
            (&raw const item) as isize,
        )
    };
}

/// The Settings column: what differs from the plain defaults, in a few words.
fn settings_summary(e: &Entry) -> String {
    let r = &e.rule;
    let mut parts: Vec<String> = Vec::new();
    if r.recursive {
        parts.push("with sub-folders".into());
    }
    if let (Some(_), _) | (_, Some(_)) = (r.mode, r.reduction_percent) {
        let q = rules::quality_index(r);
        if q > 0 {
            parts.push(
                PRESETS[q - 1]
                    .name
                    .split(" (")
                    .next()
                    .unwrap_or("")
                    .to_string(),
            );
        }
    }
    if r.min_input_kb.is_some() || r.max_input_mb.is_some() || r.min_savings_percent.is_some() {
        parts.push("own size limits".into());
    }
    match &r.destination {
        Destination::Same => {}
        Destination::Subdir { name } => parts.push(format!("copies in \"{name}\"")),
        Destination::Dedicated { path } | Destination::Mirrored { path } => {
            parts.push(format!("copies in {path}"))
        }
    }
    match ui::originals_index(r) {
        ui::ORIGINALS_SUBFOLDER | ui::ORIGINALS_FOLDER => {
            parts.push(format!("originals to {}", ui::originals_text(r)))
        }
        ui::ORIGINALS_RECYCLE => parts.push("originals to Recycle Bin".into()),
        _ => {}
    }
    if e.watch {
        parts.push(
            if e.watched {
                "updates watching"
            } else {
                "keeps watching"
            }
            .into(),
        );
    }
    if parts.is_empty() {
        "Default settings".into()
    } else {
        sentence(&parts.join(", "))
    }
}

fn sentence(s: &str) -> String {
    let mut c = s.chars();
    match c.next() {
        Some(f) => f.to_uppercase().collect::<String>() + c.as_str(),
        None => String::new(),
    }
}

fn count_text(e: &Entry) -> String {
    match &e.files {
        None => "Counting...".into(),
        Some((f, _)) if f.is_empty() => "No pictures".into(),
        Some((f, bytes)) => format!("{} ({})", f.len(), win::human(*bytes)),
    }
}

/// Counts a folder's pictures on a background thread; the window hears back by message.
fn start_count(hwnd: HWND, e: &Entry) {
    let (id, generation, rule) = (e.id, e.generation, e.rule.clone());
    let hwnd = hwnd as isize;
    std::thread::spawn(move || {
        let (files, bytes) = pictures_in(&rule);
        COUNTS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get_or_insert_with(HashMap::new)
            .insert(id, (generation, files, bytes));
        // SAFETY: posting to a window that may have closed meanwhile is harmless.
        unsafe { PostMessageW(hwnd as HWND, WM_COUNTED, 0, 0) };
    });
}

/// Adds folders (ignoring ones already listed and anything that is not a folder) and selects
/// the first one added.
fn add_folders(hwnd: HWND, app: &App, folders: Vec<PathBuf>) {
    let memory = load_memory(app);
    let mut added = Vec::new();
    {
        let mut entries = ENTRIES.lock().unwrap_or_else(|e| e.into_inner());
        for f in folders.into_iter().filter(|f| f.is_dir()) {
            let p = f.display().to_string();
            if entries.iter().any(|e| e.rule.path.eq_ignore_ascii_case(&p)) {
                continue;
            }
            let (rule, watched) = starting_rule(app, &memory, &f);
            let e = Entry {
                id: NEXT_ID.fetch_add(1, Ordering::Relaxed) + 1,
                rule,
                ticked: true,
                watch: false,
                watched,
                generation: 0,
                files: None,
            };
            start_count(hwnd, &e);
            added.push(entries.len());
            entries.push(e);
        }
    }
    if added.is_empty() {
        return;
    }
    rebuild_list(hwnd);
    set_item_state(hwnd, -1, 0, LVIS_SELECTED);
    for &i in &added {
        set_item_state(hwnd, i as isize, LVIS_SELECTED, LVIS_SELECTED);
    }
    show_selection(hwnd);
    update_summary(hwnd);
}

/// Refills the list from the entries (texts and ticks).
fn rebuild_list(hwnd: HWND) {
    let rows: Vec<(String, String, String, bool)> = ENTRIES
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .map(|e| {
            (
                e.rule.path.clone(),
                count_text(e),
                settings_summary(e),
                e.ticked,
            )
        })
        .collect();
    LOADING.store(true, Ordering::Relaxed);
    // SAFETY: list-view updates on our own control; texts are copied during each call.
    unsafe {
        let lv = list(hwnd);
        let selected = selected_indices(hwnd);
        SendMessageW(lv, LVM_DELETEALLITEMS, 0, 0);
        for (i, (path, count, summary, ticked)) in rows.iter().enumerate() {
            let mut t = win::wide(path);
            let item = LVITEMW {
                mask: LVIF_TEXT | LVIF_STATE,
                iItem: i as i32,
                pszText: t.as_mut_ptr(),
                state: checked_state(*ticked),
                stateMask: LVIS_STATEIMAGEMASK,
                ..Default::default()
            };
            SendMessageW(lv, LVM_INSERTITEMW, 0, (&raw const item) as isize);
            set_item_text(hwnd, i, 1, count);
            set_item_text(hwnd, i, 2, summary);
            set_item_state(
                hwnd,
                i as isize,
                checked_state(*ticked),
                LVIS_STATEIMAGEMASK,
            );
        }
        for i in selected.into_iter().filter(|&i| i < rows.len()) {
            set_item_state(hwnd, i as isize, LVIS_SELECTED, LVIS_SELECTED);
        }
    }
    LOADING.store(false, Ordering::Relaxed);
}

/// Updates one row's Pictures and Settings columns.
fn refresh_row(hwnd: HWND, i: usize) {
    let row = ENTRIES
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(i)
        .map(|e| (count_text(e), settings_summary(e)));
    if let Some((count, summary)) = row {
        set_item_text(hwnd, i, 1, &count);
        set_item_text(hwnd, i, 2, &summary);
    }
}

/// Fills the settings group from the first selected folder (or disables it with none).
fn show_selection(hwnd: HWND) {
    let sel = selected_indices(hwnd);
    let entries = ENTRIES.lock().unwrap_or_else(|e| e.into_inner());
    let first = sel.first().and_then(|&i| entries.get(i));
    let title = match (first, sel.len()) {
        (None, _) => "Settings (select a folder above)".to_string(),
        (Some(e), 1) => format!(
            "Settings for {}",
            Path::new(&e.rule.path)
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| e.rule.path.clone())
        ),
        (Some(_), n) => format!("Settings for the {n} selected folders"),
    };
    ui::set_text(hwnd, ID_GROUP, &title.replace('&', "&&"));
    let Some(e) = first else {
        drop(entries);
        for id in GROUP_CONTROLS {
            ui::enable(hwnd, id, false);
        }
        ui::enable(hwnd, ID_ALL as i32, false);
        ui::enable(hwnd, ID_REMOVE as i32, false);
        return;
    };
    let r = e.rule.clone();
    let (watch, watched) = (e.watch, e.watched);
    drop(entries);
    LOADING.store(true, Ordering::Relaxed);
    for id in GROUP_CONTROLS {
        ui::enable(hwnd, id, true);
    }
    ui::enable(hwnd, ID_REMOVE as i32, true);
    ui::enable(hwnd, ID_ALL as i32, true);
    ui::set_checked(hwnd, ID_RECURSIVE, r.recursive);
    ui::set_selected(hwnd, ID_QUALITY, rules::quality_index(&r));
    ui::set_selected(
        hwnd,
        ID_FORMAT,
        r.format
            .and_then(|f| FORMATS.iter().position(|x| x.1 == f))
            .map_or(0, |i| i + 1),
    );
    ui::set_selected(
        hwnd,
        ID_EFFORT,
        r.effort
            .and_then(|f| EFFORTS.iter().position(|x| x.1 == f))
            .map_or(0, |i| i + 1),
    );
    let opt = |v: Option<u32>| v.map(|v| v.to_string()).unwrap_or_default();
    ui::set_text(hwnd, ID_MIN_KB, &opt(r.min_input_kb));
    ui::set_text(hwnd, ID_MAX_MB, &opt(r.max_input_mb));
    ui::set_text(hwnd, ID_MIN_SAVE, &opt(r.min_savings_percent));
    ui::set_selected(hwnd, ID_DEST, rules::destination_index(&r.destination));
    let dest_text = match &r.destination {
        Destination::Same => String::new(),
        Destination::Subdir { name } => name.clone(),
        Destination::Dedicated { path } | Destination::Mirrored { path } => path.clone(),
    };
    ui::set_text(hwnd, ID_DEST_TEXT, &dest_text);
    let name = rules::name_index(&r.template);
    ui::set_selected(hwnd, ID_NAME, name);
    ui::set_text(hwnd, ID_NAME_TEXT, if name == 4 { &r.template } else { "" });
    let o = ui::originals_index(&r);
    ORIGINALS_BEFORE.store(o as isize, Ordering::Relaxed);
    ui::set_selected(hwnd, ID_ORIGINALS, o);
    ui::set_text(hwnd, ID_ORIGINALS_TEXT, &ui::originals_text(&r));
    ui::set_checked(hwnd, ID_WATCH, watch);
    ui::set_text(
        hwnd,
        ID_WATCH,
        if watched {
            "Also use these settings for watching this folder"
        } else {
            "Keep watching this folder with these settings"
        },
    );
    LOADING.store(false, Ordering::Relaxed);
    update_enables(hwnd);
}

/// Enables the text boxes that the current choices use, and updates the originals note.
fn update_enables(hwnd: HWND) {
    let d = ui::selected(hwnd, ID_DEST);
    ui::enable(hwnd, ID_DEST_TEXT, d != 0);
    ui::enable(hwnd, ID_DEST_BROWSE as i32, d >= 2);
    ui::enable(hwnd, ID_NAME_TEXT, ui::selected(hwnd, ID_NAME) == 4);
    let o = ui::selected(hwnd, ID_ORIGINALS);
    ui::enable(
        hwnd,
        ID_ORIGINALS_TEXT,
        o == ui::ORIGINALS_SUBFOLDER || o == ui::ORIGINALS_FOLDER,
    );
    ui::enable(hwnd, ID_ORIGINALS_BROWSE as i32, o == ui::ORIGINALS_FOLDER);
    ui::set_text(hwnd, ID_ORIGINALS_NOTE, ui::originals_note(o));
}

/// Which setting a control belongs to, so that changing it on several selected folders
/// changes only that setting in each one.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Part {
    Every,
    Recursive,
    Quality,
    Format,
    Effort,
    Limits,
    Copies,
    Name,
    Originals,
    Watch,
}

fn part_of(id: i32) -> Part {
    match id {
        ID_RECURSIVE => Part::Recursive,
        ID_QUALITY => Part::Quality,
        ID_FORMAT => Part::Format,
        ID_EFFORT => Part::Effort,
        ID_MIN_KB | ID_MAX_MB | ID_MIN_SAVE => Part::Limits,
        ID_DEST | ID_DEST_TEXT => Part::Copies,
        ID_NAME | ID_NAME_TEXT => Part::Name,
        ID_ORIGINALS | ID_ORIGINALS_TEXT => Part::Originals,
        ID_WATCH => Part::Watch,
        _ => Part::Every,
    }
}

/// Reads one setting (or all of them) from the controls into `r`; its folder path is kept.
fn read_into(hwnd: HWND, r: &mut FolderRule, part: Part) {
    let want = |p: Part| part == Part::Every || part == p;
    if want(Part::Recursive) {
        r.recursive = ui::checked(hwnd, ID_RECURSIVE);
    }
    if want(Part::Quality) {
        match ui::selected(hwnd, ID_QUALITY) {
            // Unchanged: a hand-written value in the settings file stays as it is.
            i if i == rules::quality_index(r) => {}
            0 => (r.mode, r.reduction_percent) = (None, None),
            i => {
                let p = &PRESETS[i - 1];
                r.mode = Some(p.mode);
                r.reduction_percent = (p.mode == Mode::Reduced).then_some(p.reduction);
            }
        }
    }
    if want(Part::Format) {
        r.format = match ui::selected(hwnd, ID_FORMAT) {
            0 => None,
            i => FORMATS.get(i - 1).map(|f| f.1),
        };
    }
    if want(Part::Effort) {
        r.effort = match ui::selected(hwnd, ID_EFFORT) {
            0 => None,
            i => EFFORTS.get(i - 1).map(|e| e.1),
        };
    }
    if want(Part::Limits) {
        let num = |id| text(hwnd, id).trim().parse::<u32>().ok();
        r.min_input_kb = num(ID_MIN_KB);
        r.max_input_mb = num(ID_MAX_MB);
        r.min_savings_percent = num(ID_MIN_SAVE);
    }
    if want(Part::Copies) {
        let dest = text(hwnd, ID_DEST_TEXT).trim().to_string();
        r.destination = match ui::selected(hwnd, ID_DEST) {
            1 => Destination::Subdir { name: dest },
            2 => Destination::Dedicated { path: dest },
            3 => Destination::Mirrored { path: dest },
            _ => Destination::Same,
        };
    }
    if want(Part::Name) {
        r.template = match ui::selected(hwnd, ID_NAME) {
            4 => text(hwnd, ID_NAME_TEXT).trim().to_string(),
            i => NAMES[i].1.to_string(),
        };
    }
    if want(Part::Originals) {
        ui::apply_originals(
            r,
            ui::selected(hwnd, ID_ORIGINALS),
            &text(hwnd, ID_ORIGINALS_TEXT),
        );
    }
}

/// A setting changed: write it into every selected folder. `Part::Every` (Use these settings
/// for all) copies every setting shown into every folder in the list.
fn apply(hwnd: HWND, part: Part) {
    if LOADING.load(Ordering::Relaxed) {
        return;
    }
    let targets: Vec<usize> = if part == Part::Every {
        (0..ENTRIES.lock().unwrap_or_else(|e| e.into_inner()).len()).collect()
    } else {
        selected_indices(hwnd)
    };
    let watch = ui::checked(hwnd, ID_WATCH);
    let mut recount = Vec::new();
    {
        let mut entries = ENTRIES.lock().unwrap_or_else(|e| e.into_inner());
        for &i in &targets {
            let Some(e) = entries.get_mut(i) else {
                continue;
            };
            let before = e.rule.recursive;
            read_into(hwnd, &mut e.rule, part);
            // Watching stays a per-folder choice: "for all" does not start watching every folder.
            if part == Part::Watch {
                e.watch = watch;
            }
            if before != e.rule.recursive {
                e.generation += 1;
                e.files = None;
                recount.push(i);
            }
        }
        for &i in &recount {
            start_count(hwnd, &entries[i]);
        }
    }
    for i in targets {
        refresh_row(hwnd, i);
    }
    update_summary(hwnd);
}

fn update_summary(hwnd: HWND) {
    let entries = ENTRIES.lock().unwrap_or_else(|e| e.into_inner());
    let ticked: Vec<&Entry> = entries.iter().filter(|e| e.ticked).collect();
    let counting = ticked.iter().any(|e| e.files.is_none());
    let (n, bytes) = ticked
        .iter()
        .filter_map(|e| e.files.as_ref())
        .fold((0, 0), |(n, b), (f, bytes)| (n + f.len(), b + bytes));
    let text = match (entries.len(), ticked.len()) {
        (0, _) => "No folders yet. Add folders, or drag them here.".to_string(),
        (_, 0) => "Tick the folders to compress.".to_string(),
        (_, t) => format!(
            "{t} folder{} ticked: {n} picture{}, {}{}",
            if t == 1 { "" } else { "s" },
            if n == 1 { "" } else { "s" },
            win::human(bytes),
            if counting {
                " so far (still counting)"
            } else {
                ""
            }
        ),
    };
    let ready = !ticked.is_empty();
    drop(entries);
    ui::set_text(hwnd, ID_SUMMARY, &text);
    ui::enable(hwnd, IDOK as i32, ready);
}

fn remove_selected(hwnd: HWND) {
    let sel = selected_indices(hwnd);
    {
        let mut entries = ENTRIES.lock().unwrap_or_else(|e| e.into_inner());
        for &i in sel.iter().rev() {
            if i < entries.len() {
                entries.remove(i);
            }
        }
    }
    // SAFETY: plain list-view message.
    unsafe { SendMessageW(list(hwnd), LVM_DELETEALLITEMS, 0, 0) };
    rebuild_list(hwnd);
    let n = ENTRIES.lock().unwrap_or_else(|e| e.into_inner()).len();
    if let Some(&first) = sel.first()
        && n > 0
    {
        set_item_state(
            hwnd,
            first.min(n - 1) as isize,
            LVIS_SELECTED,
            LVIS_SELECTED,
        );
    }
    show_selection(hwnd);
    update_summary(hwnd);
}

fn ask_folders(hwnd: HWND, app: &App) {
    let start = ENTRIES
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .last()
        .and_then(|e| Path::new(&e.rule.path).parent().map(Path::to_path_buf));
    let chosen = picker::pick(hwnd, Purpose::CompressFolders, start.as_deref());
    add_folders(hwnd, app, chosen);
}

fn browse(hwnd: HWND, field: i32, purpose: Purpose) {
    let current = text(hwnd, field);
    let start = Some(current.trim())
        .filter(|t| t.contains('\\'))
        .map(Path::new);
    if let Some(p) = picker::folder(hwnd, purpose, start) {
        ui::set_text(hwnd, field, &p.display().to_string());
        apply(hwnd, part_of(field));
    }
}

/// Sets a text box's starting text without it counting as the user's change.
fn prefill(hwnd: HWND, field: i32, value: &str) {
    LOADING.store(true, Ordering::Relaxed);
    ui::set_text(hwnd, field, value);
    LOADING.store(false, Ordering::Relaxed);
}

/// Where copies go changed: a sub-folder starts with a name, and a folder choice opens the
/// picker straight away when there is no folder yet.
fn copies_changed(hwnd: HWND) {
    let t = text(hwnd, ID_DEST_TEXT);
    match ui::selected(hwnd, ID_DEST) {
        0 => prefill(hwnd, ID_DEST_TEXT, ""),
        1 if t.trim().is_empty() || t.contains('\\') => prefill(hwnd, ID_DEST_TEXT, "Compressed"),
        2 | 3 if !t.contains('\\') => {
            prefill(hwnd, ID_DEST_TEXT, "");
            update_enables(hwnd);
            browse(hwnd, ID_DEST_TEXT, Purpose::CopiesFolder);
        }
        _ => {}
    }
    update_enables(hwnd);
    apply(hwnd, Part::Copies);
}

/// Naming changed: "My own pattern" starts from the pattern shown before, ready to edit.
fn name_changed(hwnd: HWND) {
    if ui::selected(hwnd, ID_NAME) == 4 && text(hwnd, ID_NAME_TEXT).trim().is_empty() {
        let current = selected_indices(hwnd)
            .first()
            .and_then(|&i| {
                ENTRIES
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .get(i)
                    .map(|e| e.rule.template.clone())
            })
            .filter(|t| !t.is_empty())
            .unwrap_or_else(|| "{name}{suffix}.{ext}".to_string());
        prefill(hwnd, ID_NAME_TEXT, &current);
    }
    update_enables(hwnd);
    apply(hwnd, Part::Name);
}

/// Recycle Bin needs a deliberate yes when chosen; otherwise the earlier choice comes back.
fn originals_changed(hwnd: HWND) {
    let now = ui::selected(hwnd, ID_ORIGINALS);
    let before = ORIGINALS_BEFORE.load(Ordering::Relaxed) as usize;
    if now == ui::ORIGINALS_RECYCLE && before != now && !ui::confirm_recycle(hwnd) {
        ui::set_selected(hwnd, ID_ORIGINALS, before);
        return;
    }
    if now != before {
        let t = text(hwnd, ID_ORIGINALS_TEXT);
        LOADING.store(true, Ordering::Relaxed);
        if now == ui::ORIGINALS_SUBFOLDER && (t.trim().is_empty() || t.contains('\\')) {
            ui::set_text(hwnd, ID_ORIGINALS_TEXT, crate::config::ORIGINAL_DIR);
        } else if now == ui::ORIGINALS_FOLDER && !t.contains('\\') {
            ui::set_text(hwnd, ID_ORIGINALS_TEXT, "");
        }
        LOADING.store(false, Ordering::Relaxed);
    }
    ORIGINALS_BEFORE.store(now as isize, Ordering::Relaxed);
    update_enables(hwnd);
    if now == ui::ORIGINALS_FOLDER && !text(hwnd, ID_ORIGINALS_TEXT).contains('\\') {
        browse(hwnd, ID_ORIGINALS_TEXT, Purpose::OriginalsFolder);
    }
    apply(hwnd, Part::Originals);
}

/// Opens the first picture of the selected folder (or the first ticked folder) in the preview
/// window, so the user can see what will be compressed before starting.
fn preview_selected(hwnd: HWND, app: &App) {
    let picked: Option<(FolderRule, Option<Vec<PathBuf>>)> = {
        let entries = ENTRIES.lock().unwrap_or_else(|e| e.into_inner());
        let sel = selected_indices(hwnd);
        let entry = sel
            .first()
            .and_then(|&i| entries.get(i))
            .or_else(|| entries.iter().find(|e| e.ticked));
        entry.map(|e| (e.rule.clone(), e.files.as_ref().map(|f| f.0.clone())))
    };
    let Some((rule, files)) = picked else {
        win::info(
            hwnd,
            "Add a folder or select one in the list to preview its pictures.",
            "Compress folders",
        );
        return;
    };
    let first = files
        .and_then(|f| f.into_iter().next())
        .or_else(|| pictures_in(&rule).0.into_iter().next());
    match first {
        Some(path) => preview::open_preview(hwnd, &path),
        None => win::info(
            hwnd,
            "There are no pictures to preview in this folder.",
            "Compress folders",
        ),
    }
    let _ = app;
}

/// Checks every ticked folder, then queues them as one batch, each with its own settings.
fn start(hwnd: HWND, app: &Arc<App>) {
    // (row, settings, keep watching, pictures if already counted)
    let ticked: Vec<(usize, FolderRule, bool, Option<Vec<PathBuf>>)> = ENTRIES
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .enumerate()
        .filter(|(_, e)| e.ticked)
        .map(|(i, e)| {
            let files = e.files.as_ref().map(|f| f.0.clone());
            (i, e.rule.clone(), e.watch, files)
        })
        .collect();
    if ticked.is_empty() {
        return;
    }
    // Same checks as the settings file, with the folder named and selected.
    for (i, rule, _, _) in &ticked {
        let check = Config {
            folders: vec![rule.clone()],
            ..Config::default()
        }
        .validate();
        if let Err(msg) = check {
            set_item_state(hwnd, -1, 0, LVIS_SELECTED);
            set_item_state(hwnd, *i as isize, LVIS_SELECTED, LVIS_SELECTED);
            show_selection(hwnd);
            win::message_box(
                hwnd,
                &format!(
                    "{}\n\n{}",
                    rule.path,
                    msg.trim_start_matches("folders[0]: ")
                ),
                "Compress folders",
                win::MB_ICONWARNING,
            );
            return;
        }
    }
    // Recycle Bin chosen earlier (remembered settings) is confirmed again before it happens.
    let recycling: Vec<&str> = ticked
        .iter()
        .filter(|t| t.1.originals() == Originals::RecycleBin)
        .map(|t| t.1.path.as_str())
        .collect();
    if !recycling.is_empty()
        && !win::ask(
            hwnd,
            &format!(
                "Originals in these folders will go to the Recycle Bin once their smaller copies are saved and checked:\n\n{}\n\nStart?",
                recycling.join("\n")
            ),
            "Compress folders",
        )
    {
        return;
    }
    // Anything still being counted is counted now.
    let ticked: Vec<(FolderRule, bool, Vec<PathBuf>)> = ticked
        .into_iter()
        .map(|(_, rule, watch, files)| {
            let files = files.unwrap_or_else(|| pictures_in(&rule).0);
            (rule, watch, files)
        })
        .collect();
    if ticked.iter().all(|t| t.2.is_empty()) {
        win::info(
            hwnd,
            "There are no pictures to compress in the ticked folders.",
            "Compress folders",
        );
        return;
    }
    // Settings that are saved: watching (add the folder, or give a watched folder these
    // settings) and how many pictures run at once and for how long.
    let timeout = text(hwnd, ID_TIMEOUT).trim().parse::<u32>().unwrap_or(0);
    if !(5..=3600).contains(&timeout) {
        // SAFETY: focusing our own control.
        unsafe { SetFocus(ctl(hwnd, ID_TIMEOUT)) };
        win::message_box(
            hwnd,
            "Give each picture between 5 and 3600 seconds.",
            "Compress folders",
            win::MB_ICONWARNING,
        );
        return;
    }
    let current = app.engine.config();
    let mut cfg = (*current).clone();
    let mut changed = false;
    for t in ticked.iter().filter(|t| t.1) {
        let r = FolderRule {
            enabled: true,
            ..t.0.clone()
        };
        match cfg
            .folders
            .iter_mut()
            .find(|f| f.path.eq_ignore_ascii_case(&r.path))
        {
            Some(f) => *f = r,
            None => cfg.folders.push(r),
        }
        changed = true;
    }
    let workers = ui::selected(hwnd, ID_WORKERS) as u32 + 1;
    if workers != cfg.resources.workers || timeout != cfg.resources.timeout_seconds {
        cfg.resources.workers = workers;
        cfg.resources.timeout_seconds = timeout;
        changed = true;
    }
    if changed {
        match cfg.validate().and_then(|()| cfg.save(&app.cfg_path)) {
            Ok(()) => app.apply_config(cfg),
            Err(e) => {
                win::message_box(
                    hwnd,
                    &format!(
                        "These settings could not be saved, so nothing has started yet:\n\n{e}"
                    ),
                    "Compress folders",
                    win::MB_ICONWARNING,
                );
                return;
            }
        }
    }
    let rules: Vec<FolderRule> = ticked.iter().map(|t| t.0.clone()).collect();
    save_memory(app, &rules);
    tray::batches_paused_note(app);
    let items = ticked
        .into_iter()
        .flat_map(|(rule, _, files)| {
            let rule = Arc::new(rule);
            files.into_iter().map(move |f| (f, Some(rule.clone())))
        })
        .collect();
    app.start_batch_with(items, true);
    progress_ui::open(app);
    // SAFETY: closing our own window; the batch runs on.
    unsafe { DestroyWindow(hwnd) };
}

/// The pictures a folder's settings would compress, sorted, and their total size.
fn pictures_in(rule: &FolderRule) -> (Vec<PathBuf>, u64) {
    let mut files = Vec::new();
    crate::engine::scan(rule, Path::new(&rule.path), &mut files);
    // Originals already moved aside by MediaCompact are never compressed again.
    files.retain(|f| !crate::storage::archive::contains(f));
    files.sort();
    let bytes = files
        .iter()
        .filter_map(|f| std::fs::metadata(f).ok())
        .map(|m| m.len())
        .sum();
    (files, bytes)
}

fn on_counted(hwnd: HWND) {
    // Counts for folders removed meanwhile are dropped with the rest.
    let done = COUNTS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .take()
        .unwrap_or_default();
    let mut rows = Vec::new();
    {
        let mut entries = ENTRIES.lock().unwrap_or_else(|e| e.into_inner());
        for (i, e) in entries.iter_mut().enumerate() {
            if let Some((generation, files, bytes)) = done.get(&e.id)
                && *generation == e.generation
            {
                e.files = Some((files.clone(), *bytes));
                rows.push(i);
            }
        }
    }
    for i in rows {
        refresh_row(hwnd, i);
    }
    update_summary(hwnd);
}

fn on_drop(hwnd: HWND, app: &App, drop: HDROP) {
    let mut folders = Vec::new();
    let mut skipped_files = 0;
    // SAFETY: the shell gave us this drop handle; DragFinish frees it.
    unsafe {
        let n = DragQueryFileW(drop, u32::MAX, std::ptr::null_mut(), 0);
        for i in 0..n.min(256) {
            let mut buf = vec![0u16; 1024];
            let len = DragQueryFileW(drop, i, buf.as_mut_ptr(), buf.len() as u32) as usize;
            if len == 0 || len >= buf.len() {
                continue;
            }
            let p = PathBuf::from(String::from_utf16_lossy(&buf[..len]));
            if p.is_dir() {
                folders.push(p);
            } else {
                skipped_files += 1;
            }
        }
        DragFinish(drop);
    }
    add_folders(hwnd, app, folders);
    if skipped_files > 0 {
        ui::set_text(
            hwnd,
            ID_SUMMARY,
            "Only folders can be added here. To compress single pictures, use Compress File in the tray menu.",
        );
    }
}

fn notify(hwnd: HWND, lp: LPARAM) -> LRESULT {
    // SAFETY: lp points to the NMHDR of the sending control, followed by the fields of the
    // notifications handled here.
    let hdr = unsafe { &*(lp as *const NMHDR) };
    if hdr.idFrom != ID_LIST as usize {
        return 0;
    }
    match hdr.code {
        LVN_ITEMCHANGED if !LOADING.load(Ordering::Relaxed) => {
            // SAFETY: LVN_ITEMCHANGED carries an NMLISTVIEW.
            let nm = unsafe { &*(lp as *const NMLISTVIEW) };
            let i = nm.iItem;
            if i >= 0 && (nm.uOldState ^ nm.uNewState) & LVIS_STATEIMAGEMASK != 0 {
                // SAFETY: plain list-view query.
                let state = unsafe {
                    SendMessageW(
                        list(hwnd),
                        LVM_GETITEMSTATE,
                        i as usize,
                        LVIS_STATEIMAGEMASK as isize,
                    )
                } as u32;
                if let Some(e) = ENTRIES
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .get_mut(i as usize)
                {
                    e.ticked = state & LVIS_STATEIMAGEMASK == checked_state(true);
                }
                update_summary(hwnd);
            }
            if (nm.uOldState ^ nm.uNewState) & LVIS_SELECTED != 0 {
                show_selection(hwnd);
            }
        }
        // SAFETY: LVN_KEYDOWN carries an NMLVKEYDOWN.
        LVN_KEYDOWN if unsafe { &*(lp as *const NMLVKEYDOWN) }.wVKey == VK_DELETE => {
            remove_selected(hwnd);
        }
        _ => {}
    }
    0
}

unsafe extern "system" fn proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let app = super::app();
    match msg {
        WM_COMMAND => {
            let (id, code) = (wp & 0xFFFF, wp >> 16);
            match id {
                IDOK => start(hwnd, app),
                IDCANCEL => {
                    // SAFETY: closing our own window.
                    unsafe { DestroyWindow(hwnd) };
                }
                ID_ADD => ask_folders(hwnd, app),
                ID_REMOVE => remove_selected(hwnd),
                ID_PREVIEW => preview_selected(hwnd, app),
                ID_ALL => apply(hwnd, Part::Every),
                ID_DEST_BROWSE => browse(hwnd, ID_DEST_TEXT, Purpose::CopiesFolder),
                ID_ORIGINALS_BROWSE => browse(hwnd, ID_ORIGINALS_TEXT, Purpose::OriginalsFolder),
                _ if LOADING.load(Ordering::Relaxed) => {}
                x if x == ID_ORIGINALS as usize && code == CBN_SELCHANGE => originals_changed(hwnd),
                x if x == ID_DEST as usize && code == CBN_SELCHANGE => copies_changed(hwnd),
                x if x == ID_NAME as usize && code == CBN_SELCHANGE => name_changed(hwnd),
                x if (x == ID_QUALITY as usize
                    || x == ID_FORMAT as usize
                    || x == ID_EFFORT as usize)
                    && code == CBN_SELCHANGE =>
                {
                    apply(hwnd, part_of(x as i32))
                }
                x if (x == ID_RECURSIVE as usize || x == ID_WATCH as usize)
                    && code == BN_CLICKED =>
                {
                    apply(hwnd, part_of(x as i32))
                }
                x if (x == ID_DEST_TEXT as usize
                    || x == ID_MIN_KB as usize
                    || x == ID_MAX_MB as usize
                    || x == ID_MIN_SAVE as usize
                    || x == ID_NAME_TEXT as usize
                    || x == ID_ORIGINALS_TEXT as usize)
                    && code == EN_CHANGE =>
                {
                    apply(hwnd, part_of(x as i32))
                }
                _ => {}
            }
            0
        }
        WM_NOTIFY => notify(hwnd, lp),
        WM_COUNTED => {
            on_counted(hwnd);
            0
        }
        WM_ASK_FOLDERS => {
            ask_folders(hwnd, app);
            update_summary(hwnd);
            0
        }
        WM_DROPFILES => {
            on_drop(hwnd, app, wp as HDROP);
            0
        }
        WM_CLOSE => {
            // SAFETY: closing our own window.
            unsafe { DestroyWindow(hwnd) };
            0
        }
        WM_DESTROY => {
            WINDOW.store(0, Ordering::Relaxed);
            ENTRIES.lock().unwrap_or_else(|e| e.into_inner()).clear();
            COUNTS.lock().unwrap_or_else(|e| e.into_inner()).take();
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
