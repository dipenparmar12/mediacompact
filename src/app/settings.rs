//! Settings window: plain Win32 controls, created when asked for and destroyed on close
//! (nothing stays allocated while it is closed). Detailed per-folder rules live in the JSON
//! file; this window covers the everyday options and the list of watched folders.

use super::{App, tray, win};
use crate::config::{ClipboardMode, Config, Effort, FolderRule, Format, Mode, parse_hotkey};
use std::sync::Arc;
use std::sync::atomic::{AtomicIsize, Ordering};
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{CreateFontIndirectW, DeleteObject, HFONT};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::Controls::{
    ICC_STANDARD_CLASSES, INITCOMMONCONTROLSEX, InitCommonControlsEx,
};
use windows_sys::Win32::UI::HiDpi::{GetDpiForSystem, SystemParametersInfoForDpi};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    AdjustWindowRectEx, BS_AUTOCHECKBOX, BS_DEFPUSHBUTTON, BS_PUSHBUTTON, CBS_DROPDOWNLIST,
    CW_USEDEFAULT, CreateWindowExW, DefWindowProcW, DestroyWindow, ES_AUTOHSCROLL, ES_NUMBER,
    GetWindowTextW, IsDialogMessageW, LBS_NOTIFY, MSG, NONCLIENTMETRICSW, RegisterClassW,
    SPI_GETNONCLIENTMETRICS, SW_SHOW, SendMessageW, SetForegroundWindow, ShowWindow, WM_CLOSE,
    WM_COMMAND, WM_DESTROY, WM_SETFONT, WNDCLASSW, WS_BORDER, WS_CAPTION, WS_CHILD,
    WS_EX_CLIENTEDGE, WS_OVERLAPPED, WS_SYSMENU, WS_TABSTOP, WS_VISIBLE, WS_VSCROLL,
};

static SETTINGS: AtomicIsize = AtomicIsize::new(0);
static FONT: AtomicIsize = AtomicIsize::new(0);

const IDOK: usize = 1;
const IDCANCEL: usize = 2;
const ID_EFFORT: i32 = 101;
const ID_MODE: i32 = 102;
const ID_FORMAT: i32 = 103;
const ID_CLIP_MODE: i32 = 104;
const ID_STARTUP: i32 = 111;
const ID_CLIP_ON: i32 = 112;
const ID_SAVE_ORIG: i32 = 113;
const ID_NOTIFY: i32 = 114;
const ID_WORKERS: i32 = 121;
const ID_QUEUE: i32 = 122;
const ID_MEMORY: i32 = 123;
const ID_TIMEOUT: i32 = 124;
const ID_CACHE: i32 = 125;
const ID_BUDGET: i32 = 126;
const ID_MIN_KB: i32 = 127;
const ID_MIN_PCT: i32 = 128;
const ID_MIN_SAVE_KB: i32 = 129;
const ID_HOTKEY: i32 = 130;
const ID_FOLDERS: i32 = 140;
const ID_ADD: usize = 141;
const ID_REMOVE: usize = 142;
const ID_EDIT_FILE: usize = 143;

const CB_ADDSTRING: u32 = 0x143;
const CB_GETCURSEL: u32 = 0x147;
const CB_SETCURSEL: u32 = 0x14E;
const BM_GETCHECK: u32 = 0xF0;
const BM_SETCHECK: u32 = 0xF1;
const LB_ADDSTRING: u32 = 0x180;
const LB_DELETESTRING: u32 = 0x182;
const LB_GETCURSEL: u32 = 0x188;
const LB_GETTEXT: u32 = 0x189;
const LB_GETTEXTLEN: u32 = 0x18A;
const LB_GETCOUNT: u32 = 0x18B;

const EFFORTS: [(&str, Effort); 3] = [
    ("Eco (lowest resource use)", Effort::Eco),
    ("Balanced", Effort::Balanced),
    ("Maximum", Effort::Maximum),
];
const MODES: [(&str, Mode); 3] = [
    ("Strict lossless (keeps all metadata)", Mode::StrictLossless),
    (
        "Pixel lossless (may drop safe metadata)",
        Mode::PixelLossless,
    ),
    (
        "AI optimized (shrinks large images, NOT lossless)",
        Mode::AiOptimized,
    ),
];
const FORMATS: [(&str, Format); 4] = [
    ("Smallest compatible", Format::SmallestCompatible),
    ("PNG", Format::Png),
    ("Lossless WebP", Format::Webp),
    ("Original format", Format::Original),
];
const CLIP_MODES: [(&str, ClipboardMode); 3] = [
    (
        "Preserve (leave clipboard unchanged)",
        ClipboardMode::Preserve,
    ),
    ("Replace with compressed PNG", ClipboardMode::Replace),
    ("Smart copy (hotkey / menu only)", ClipboardMode::SmartCopy),
];

pub fn open(app: &Arc<App>) {
    let existing = SETTINGS.load(Ordering::Relaxed);
    if existing != 0 {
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
        let class = win::wide("MediaCompactSettings");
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
        RegisterClassW(&wc); // fails harmlessly on the second open
        let title = win::wide("MediaCompact settings");
        let dpi = GetDpiForSystem().max(96);
        let style = WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU;
        // Outer size from the wanted client size, so the borders and caption fit at any scale.
        let mut r = RECT {
            left: 0,
            top: 0,
            right: px(CLIENT_W, dpi),
            bottom: px(CLIENT_H, dpi),
        };
        AdjustWindowRectEx(&mut r, style, 0, 0);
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
        SETTINGS.store(hwnd as isize, Ordering::Relaxed);
        build(hwnd, app);
        ShowWindow(hwnd, SW_SHOW);
        SetForegroundWindow(hwnd);
    }
}

/// Lets Tab/Enter/Esc work in the settings window while it is open.
pub fn pre_translate(msg: &MSG) -> bool {
    let h = SETTINGS.load(Ordering::Relaxed);
    // SAFETY: IsDialogMessageW only inspects the message for our own window.
    h != 0 && unsafe { IsDialogMessageW(h as HWND, msg) } != 0
}

/// Logical (96 dpi) client size of the window; everything is scaled by the system DPI.
const CLIENT_W: i32 = 620;
const CLIENT_H: i32 = 540;

fn px(v: i32, dpi: u32) -> i32 {
    v * dpi as i32 / 96
}

fn message_font(dpi: u32) -> HFONT {
    // SAFETY: standard metrics query; the font is deleted in WM_DESTROY.
    unsafe {
        let mut m: NONCLIENTMETRICSW = std::mem::zeroed();
        m.cbSize = std::mem::size_of::<NONCLIENTMETRICSW>() as u32;
        SystemParametersInfoForDpi(
            SPI_GETNONCLIENTMETRICS,
            m.cbSize,
            (&raw mut m).cast(),
            0,
            dpi,
        );
        CreateFontIndirectW(&m.lfMessageFont)
    }
}

struct Builder {
    parent: HWND,
    font: HFONT,
    dpi: u32,
    /// Next row, in logical pixels.
    y: i32,
}

impl Builder {
    fn child(
        &self,
        class: &str,
        text: &str,
        style: u32,
        ex: u32,
        (x, y, w, h): (i32, i32, i32, i32),
        id: i32,
    ) -> HWND {
        let (c, t) = (win::wide(class), win::wide(text));
        let d = self.dpi;
        // SAFETY: child control creation with NUL-terminated strings.
        unsafe {
            let hinst = GetModuleHandleW(std::ptr::null());
            let h = CreateWindowExW(
                ex,
                c.as_ptr(),
                t.as_ptr(),
                WS_CHILD | WS_VISIBLE | style,
                px(x, d),
                px(y, d),
                px(w, d),
                px(h, d),
                self.parent,
                id as isize as _,
                hinst,
                std::ptr::null(),
            );
            SendMessageW(h, WM_SETFONT, self.font as usize, 1);
            h
        }
    }

    fn label_at(&self, x: i32, w: i32, text: &str) {
        self.child("STATIC", text, 0, 0, (x, self.y + 3, w, 18), -1);
    }

    fn combo(&mut self, label: &str, id: i32, items: &[&str], sel: usize) {
        self.label_at(16, 190, label);
        let h = self.child(
            "COMBOBOX",
            "",
            CBS_DROPDOWNLIST as u32 | WS_TABSTOP | WS_VSCROLL,
            0,
            (210, self.y, 390, 200),
            id,
        );
        for it in items {
            let w = win::wide(it);
            // SAFETY: CB_ADDSTRING copies the string.
            unsafe { SendMessageW(h, CB_ADDSTRING, 0, w.as_ptr() as isize) };
        }
        // SAFETY: selecting an existing item.
        unsafe { SendMessageW(h, CB_SETCURSEL, sel, 0) };
        self.y += 28;
    }

    fn check(&mut self, label: &str, id: i32, on: bool) {
        let h = self.child(
            "BUTTON",
            label,
            BS_AUTOCHECKBOX as u32 | WS_TABSTOP,
            0,
            (16, self.y, 584, 20),
            id,
        );
        // SAFETY: sets the check state.
        unsafe { SendMessageW(h, BM_SETCHECK, usize::from(on), 0) };
        self.y += 22;
    }

    /// One labelled edit box in the left (`col` 0) or right (`col` 1) column; the caller advances `y`.
    fn field(&self, col: i32, label: &str, id: i32, text: &str, numeric: bool, width: i32) {
        let (lx, ex) = if col == 0 { (16, 200) } else { (316, 500) };
        self.label_at(lx, 180, label);
        let style = if numeric {
            (ES_NUMBER | ES_AUTOHSCROLL) as u32
        } else {
            ES_AUTOHSCROLL as u32
        };
        self.child(
            "EDIT",
            text,
            style | WS_TABSTOP | WS_BORDER,
            WS_EX_CLIENTEDGE,
            (ex, self.y, width, 22),
            id,
        );
    }
}

fn build(hwnd: HWND, app: &Arc<App>) {
    let cfg = app.engine.config();
    // SAFETY: plain query.
    let dpi = unsafe { GetDpiForSystem() }.max(96);
    let font = message_font(dpi);
    FONT.store(font as isize, Ordering::Relaxed);
    let mut b = Builder {
        parent: hwnd,
        font,
        dpi,
        y: 14,
    };
    b.combo(
        "Compression effort",
        ID_EFFORT,
        &EFFORTS.map(|e| e.0),
        EFFORTS.iter().position(|e| e.1 == cfg.effort).unwrap_or(0),
    );
    b.combo(
        "Compression mode",
        ID_MODE,
        &MODES.map(|e| e.0),
        MODES.iter().position(|e| e.1 == cfg.mode).unwrap_or(0),
    );
    b.combo(
        "Output format",
        ID_FORMAT,
        &FORMATS.map(|e| e.0),
        FORMATS.iter().position(|e| e.1 == cfg.format).unwrap_or(0),
    );
    b.combo(
        "Clipboard images",
        ID_CLIP_MODE,
        &CLIP_MODES.map(|e| e.0),
        CLIP_MODES
            .iter()
            .position(|e| e.1 == cfg.clipboard.mode)
            .unwrap_or(0),
    );
    b.check(
        "Optimize images copied to the clipboard",
        ID_CLIP_ON,
        cfg.clipboard.enabled,
    );
    b.check(
        "Keep the clipboard original in the cache",
        ID_SAVE_ORIG,
        cfg.clipboard.save_original,
    );
    b.check(
        "Show notifications (rate-limited)",
        ID_NOTIFY,
        cfg.notifications,
    );
    b.check(
        "Start MediaCompact when I sign in to Windows",
        ID_STARTUP,
        cfg.startup,
    );
    b.y += 6;
    let n = |v: u32| v.to_string();
    let rows: [(&str, i32, String, &str, i32, String); 5] = [
        (
            "Workers (1-2 recommended)",
            ID_WORKERS,
            n(cfg.resources.workers),
            "Permanent output budget (MB)",
            ID_BUDGET,
            n(cfg.storage.permanent_output_budget_mb),
        ),
        (
            "Queue limit (jobs)",
            ID_QUEUE,
            n(cfg.resources.queue_limit),
            "Skip images smaller than (KB)",
            ID_MIN_KB,
            n(cfg.eligibility.min_input_kb),
        ),
        (
            "Memory budget (MB)",
            ID_MEMORY,
            n(cfg.resources.memory_mb),
            "Minimum savings (%)",
            ID_MIN_PCT,
            n(cfg.eligibility.min_savings_percent),
        ),
        (
            "Timeout per image (s)",
            ID_TIMEOUT,
            n(cfg.resources.timeout_seconds),
            "Minimum savings (KB)",
            ID_MIN_SAVE_KB,
            n(cfg.eligibility.min_savings_kb),
        ),
        (
            "Clipboard cache (MB)",
            ID_CACHE,
            n(cfg.clipboard.cache_mb),
            "Copy-latest hotkey",
            ID_HOTKEY,
            cfg.hotkeys.copy_latest.clone(),
        ),
    ];
    for (l_label, l_id, l_val, r_label, r_id, r_val) in rows {
        b.field(0, l_label, l_id, &l_val, true, 70);
        b.field(
            1,
            r_label,
            r_id,
            &r_val,
            r_id != ID_HOTKEY,
            if r_id == ID_HOTKEY { 100 } else { 70 },
        );
        b.y += 26;
    }
    b.y += 6;
    b.label_at(16, 300, "Watched folders");
    b.y += 20;
    let list = b.child(
        "LISTBOX",
        "",
        LBS_NOTIFY as u32 | WS_TABSTOP | WS_BORDER | WS_VSCROLL,
        WS_EX_CLIENTEDGE,
        (16, b.y, 584, 70),
        ID_FOLDERS,
    );
    for f in &cfg.folders {
        let w = win::wide(&f.path);
        // SAFETY: LB_ADDSTRING copies the string.
        unsafe { SendMessageW(list, LB_ADDSTRING, 0, w.as_ptr() as isize) };
    }
    b.y += 76;
    b.child(
        "BUTTON",
        "Add folder...",
        BS_PUSHBUTTON as u32 | WS_TABSTOP,
        0,
        (16, b.y, 110, 26),
        ID_ADD as i32,
    );
    b.child(
        "BUTTON",
        "Remove",
        BS_PUSHBUTTON as u32 | WS_TABSTOP,
        0,
        (132, b.y, 90, 26),
        ID_REMOVE as i32,
    );
    b.child(
        "BUTTON",
        "Edit rules file...",
        BS_PUSHBUTTON as u32 | WS_TABSTOP,
        0,
        (228, b.y, 130, 26),
        ID_EDIT_FILE as i32,
    );
    b.y += 38;
    b.child(
        "BUTTON",
        "Save",
        BS_DEFPUSHBUTTON as u32 | WS_TABSTOP,
        0,
        (400, b.y, 90, 28),
        IDOK as i32,
    );
    b.child(
        "BUTTON",
        "Cancel",
        BS_PUSHBUTTON as u32 | WS_TABSTOP,
        0,
        (500, b.y, 100, 28),
        IDCANCEL as i32,
    );
}

fn ctl(hwnd: HWND, id: i32) -> HWND {
    // SAFETY: lookup of a child by id.
    unsafe { windows_sys::Win32::UI::WindowsAndMessaging::GetDlgItem(hwnd, id) }
}

fn text(hwnd: HWND, id: i32) -> String {
    let mut buf = vec![0u16; 1024];
    // SAFETY: buffer length is passed.
    unsafe { GetWindowTextW(ctl(hwnd, id), buf.as_mut_ptr(), buf.len() as i32) };
    win::from_wide_buf(&buf)
}

fn num(hwnd: HWND, id: i32, name: &str) -> Result<u32, String> {
    text(hwnd, id)
        .trim()
        .parse()
        .map_err(|_| format!("{name} must be a whole number"))
}

fn checked(hwnd: HWND, id: i32) -> bool {
    // SAFETY: query of a checkbox.
    unsafe { SendMessageW(ctl(hwnd, id), BM_GETCHECK, 0, 0) == 1 }
}

fn selected(hwnd: HWND, id: i32) -> usize {
    // SAFETY: query of a combo box.
    unsafe { SendMessageW(ctl(hwnd, id), CB_GETCURSEL, 0, 0).max(0) as usize }
}

fn folder_paths(hwnd: HWND) -> Vec<String> {
    let list = ctl(hwnd, ID_FOLDERS);
    // SAFETY: LB_GETTEXT writes at most the length reported by LB_GETTEXTLEN plus the NUL.
    unsafe {
        let n = SendMessageW(list, LB_GETCOUNT, 0, 0).max(0) as usize;
        (0..n)
            .map(|i| {
                let len = SendMessageW(list, LB_GETTEXTLEN, i, 0).max(0) as usize;
                let mut buf = vec![0u16; len + 1];
                SendMessageW(list, LB_GETTEXT, i, buf.as_mut_ptr() as isize);
                win::from_wide_buf(&buf)
            })
            .collect()
    }
}

/// Builds the new config from the controls, keeping everything the window does not show
/// (per-folder rule details, schema fields) from the current config.
fn read(hwnd: HWND, current: &Config) -> Result<Config, String> {
    let mut c = current.clone();
    c.effort = EFFORTS[selected(hwnd, ID_EFFORT).min(EFFORTS.len() - 1)].1;
    c.mode = MODES[selected(hwnd, ID_MODE).min(MODES.len() - 1)].1;
    c.format = FORMATS[selected(hwnd, ID_FORMAT).min(FORMATS.len() - 1)].1;
    c.clipboard.mode = CLIP_MODES[selected(hwnd, ID_CLIP_MODE).min(CLIP_MODES.len() - 1)].1;
    c.clipboard.enabled = checked(hwnd, ID_CLIP_ON);
    c.clipboard.save_original = checked(hwnd, ID_SAVE_ORIG);
    c.notifications = checked(hwnd, ID_NOTIFY);
    c.startup = checked(hwnd, ID_STARTUP);
    c.resources.workers = num(hwnd, ID_WORKERS, "Workers")?;
    c.resources.queue_limit = num(hwnd, ID_QUEUE, "Queue limit")?;
    c.resources.memory_mb = num(hwnd, ID_MEMORY, "Memory budget")?;
    c.resources.timeout_seconds = num(hwnd, ID_TIMEOUT, "Timeout")?;
    c.clipboard.cache_mb = num(hwnd, ID_CACHE, "Cache limit")?;
    c.storage.permanent_output_budget_mb = num(hwnd, ID_BUDGET, "Output budget")?;
    c.eligibility.min_input_kb = num(hwnd, ID_MIN_KB, "Minimum size")?;
    c.eligibility.min_savings_percent = num(hwnd, ID_MIN_PCT, "Minimum savings %")?;
    c.eligibility.min_savings_kb = num(hwnd, ID_MIN_SAVE_KB, "Minimum savings KB")?;
    let hotkey = text(hwnd, ID_HOTKEY).trim().to_string();
    if !hotkey.is_empty() {
        parse_hotkey(&hotkey)?;
    }
    c.hotkeys.copy_latest = hotkey;
    c.folders = folder_paths(hwnd)
        .into_iter()
        .map(|p| {
            current
                .folders
                .iter()
                .find(|f| f.path.eq_ignore_ascii_case(&p))
                .cloned()
                .unwrap_or_else(|| FolderRule::new(p))
        })
        .collect();
    c.validate()?;
    Ok(c)
}

fn save(hwnd: HWND) -> bool {
    let app = super::app();
    let current = app.engine.config();
    let new = match read(hwnd, &current) {
        Ok(c) => c,
        Err(e) => {
            win::message_box(hwnd, &e, "Settings not saved", win::MB_ICONWARNING);
            return false;
        }
    };
    if new.clipboard.mode == ClipboardMode::Replace
        && current.clipboard.mode != ClipboardMode::Replace
        && !win::ask(
            hwnd,
            "Replace mode swaps the image on your clipboard for the compressed PNG, only if you have not copied anything else meanwhile.\n\nSome older programs cannot paste PNG-only clipboard images. Turn Replace on?",
            "Replace clipboard images",
        )
    {
        return false;
    }
    if app.config_was_invalid && app.cfg_path.exists() {
        let backup = app.cfg_path.with_extension(format!(
            "json.invalid-{}",
            crate::storage::index::now_secs()
        ));
        let _ = std::fs::copy(&app.cfg_path, &backup);
    }
    if let Err(e) = new.save(&app.cfg_path) {
        win::message_box(hwnd, &e, "Settings not saved", win::MB_ICONWARNING);
        return false;
    }
    app.apply_config(new);
    true
}

unsafe extern "system" fn proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_COMMAND => {
            match wp & 0xFFFF {
                IDOK => {
                    if save(hwnd) {
                        // SAFETY: closing our own window.
                        unsafe { DestroyWindow(hwnd) };
                    }
                }
                IDCANCEL => unsafe {
                    DestroyWindow(hwnd);
                },
                ID_ADD => {
                    if let Some(dir) = tray::pick_folder(hwnd, "Choose a folder to watch") {
                        let w = win::wide(&dir);
                        // SAFETY: LB_ADDSTRING copies the string.
                        unsafe {
                            SendMessageW(
                                ctl(hwnd, ID_FOLDERS),
                                LB_ADDSTRING,
                                0,
                                w.as_ptr() as isize,
                            )
                        };
                    }
                }
                ID_REMOVE => {
                    let list = ctl(hwnd, ID_FOLDERS);
                    // SAFETY: removes the selected entry, if any.
                    unsafe {
                        let sel = SendMessageW(list, LB_GETCURSEL, 0, 0);
                        if sel >= 0 {
                            SendMessageW(list, LB_DELETESTRING, sel as usize, 0);
                        }
                    }
                }
                ID_EDIT_FILE => {
                    let path = super::app().cfg_path.clone();
                    if !path.exists() {
                        let _ = super::app().engine.config().save(&path);
                    }
                    let _ = std::process::Command::new("notepad.exe").arg(&path).spawn();
                }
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
            SETTINGS.store(0, Ordering::Relaxed);
            let f = FONT.swap(0, Ordering::Relaxed);
            if f != 0 {
                // SAFETY: the font was created in `build` and no control uses it any more.
                unsafe { DeleteObject(f as _) };
            }
            super::trim_working_set(); // give the settings window's memory back to Windows
            0
        }
        // SAFETY: default handling.
        _ => unsafe { DefWindowProcW(hwnd, msg, wp, lp) },
    }
}
