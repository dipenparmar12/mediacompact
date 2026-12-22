//! A small preview window: shows one picture, or the original and the smaller copy side by side
//! with their sizes, dimensions and saving. It decodes on a background thread, limits large
//! pictures to 2048 px for display and draws with GDI. No file is changed here.
//!
//! ```text
//!  Original - shot.png                 Compressed - shot_compressed.webp
//!  1.4 MB · 1920 x 1080                300 KB · 1920 x 1080 · 79% smaller
//!  ┌─────────────────────┐             ┌─────────────────────┐
//!  │      picture        │             │      picture        │
//!  └─────────────────────┘             └─────────────────────┘
//!  [Open original] [Open compressed]                                [Close]
//! ```
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use super::{ui, win};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicIsize, AtomicU64, Ordering};
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{
    BITMAPINFO, BITMAPINFOHEADER, BeginPaint, COLOR_BTNFACE, COLOR_WINDOWTEXT, DEFAULT_GUI_FONT,
    DIB_RGB_COLORS, DT_CENTER, DT_END_ELLIPSIS, DT_NOPREFIX, DT_SINGLELINE, DT_VCENTER,
    DT_WORDBREAK, DeleteObject, DrawTextW, EndPaint, FillRect, GetStockObject, GetSysColor,
    GetSysColorBrush, InvalidateRect, PAINTSTRUCT, SRCCOPY, SelectObject, SetBkMode, SetTextColor,
    StretchDIBits, TRANSPARENT,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::Controls::InitCommonControlsEx;
use windows_sys::Win32::UI::HiDpi::GetDpiForSystem;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::EnableWindow;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    BS_PUSHBUTTON, CW_USEDEFAULT, CreateWindowExW, DefWindowProcW, DestroyWindow, GetClientRect,
    GetDlgItem, IDC_ARROW, IsDialogMessageW, LoadCursorW, MSG, MoveWindow, PostMessageW,
    RegisterClassW, SW_SHOW, SetForegroundWindow, ShowWindow, WM_CLOSE, WM_COMMAND, WM_DESTROY,
    WM_PAINT, WM_SETFONT, WM_SIZE, WNDCLASSW, WS_CHILD, WS_CLIPCHILDREN, WS_OVERLAPPEDWINDOW,
    WS_TABSTOP, WS_VISIBLE,
};

const WM_PREVIEW_LOADED: u32 = super::WM_APP + 30;
const ID_OPEN_ORIGINAL: usize = 701;
const ID_OPEN_COMPRESSED: usize = 702;
const ID_CLOSE: usize = 703;
const START_W: i32 = 940;
const START_H: i32 = 640;
const MAX_PREVIEW_BYTES: u64 = 128 * 1024 * 1024;
const MAX_DISPLAY_EDGE: u32 = 2048;

static WINDOW: AtomicIsize = AtomicIsize::new(0);
static FONT: AtomicIsize = AtomicIsize::new(0);
static GENERATION: AtomicU64 = AtomicU64::new(0);
static STATE: Mutex<Option<State>> = Mutex::new(None);

struct Pane {
    heading: String,
    info: String,
    path: PathBuf,
    w: u32,
    h: u32,
    /// Pixels in BGRA order, top row first, for GDI.
    bgra: Vec<u8>,
}

struct State {
    left: Option<Pane>,
    right: Option<Pane>,
    error: String,
    loading: bool,
}

pub fn pre_translate(msg: &MSG) -> bool {
    let h = WINDOW.load(Ordering::Relaxed);
    // SAFETY: IsDialogMessageW only inspects the message for our own window.
    h != 0 && unsafe { IsDialogMessageW(h as HWND, msg) } != 0
}

/// Shows one picture on its own.
pub fn open_preview(owner: HWND, path: &Path) {
    open_compare(owner, path, None);
}

/// Shows the original and, when it exists, the smaller copy side by side.
pub fn open_compare(owner: HWND, original: &Path, compressed: Option<&Path>) {
    let hwnd = ensure_window(owner);
    if hwnd.is_null() {
        return;
    }
    *STATE.lock().unwrap_or_else(|e| e.into_inner()) = Some(State {
        left: None,
        right: None,
        error: String::new(),
        loading: true,
    });
    update_buttons(hwnd);
    // SAFETY: invalidating our own window.
    unsafe { InvalidateRect(hwnd, std::ptr::null(), 1) };

    let generation = GENERATION.fetch_add(1, Ordering::SeqCst) + 1;
    let (orig, comp) = (original.to_path_buf(), compressed.map(Path::to_path_buf));
    let h = hwnd as isize;
    std::thread::Builder::new()
        .name("preview".into())
        .spawn(move || {
            let mut st = State {
                left: None,
                right: None,
                error: String::new(),
                loading: false,
            };
            let orig_len = std::fs::metadata(&orig).map(|m| m.len()).unwrap_or(0);
            match load_pane(&orig, "Original") {
                Ok(left) => {
                    st.left = Some(left);
                    if let Some(c) = comp.filter(|c| c.exists()) {
                        let comp_len = std::fs::metadata(&c).map(|m| m.len()).unwrap_or(0);
                        match load_pane(&c, "Compressed") {
                            Ok(mut right) => {
                                if orig_len > 0 && comp_len > 0 && comp_len < orig_len {
                                    right.info.push_str(&format!(
                                        "  \u{b7}  {:.0}% smaller",
                                        100.0 - comp_len as f64 * 100.0 / orig_len as f64
                                    ));
                                }
                                st.right = Some(right);
                            }
                            Err(e) => st.error = e,
                        }
                    }
                }
                Err(e) => st.error = e,
            }
            if GENERATION.load(Ordering::SeqCst) == generation {
                *STATE.lock().unwrap_or_else(|e| e.into_inner()) = Some(st);
            }
            // SAFETY: posting to our window is harmless when it was closed meanwhile.
            unsafe { PostMessageW(h as HWND, WM_PREVIEW_LOADED, 0, 0) };
        })
        .ok();
}

fn load_pane(path: &Path, label: &str) -> Result<Pane, String> {
    let meta = std::fs::metadata(path).map_err(|e| format!("Cannot read this file: {e}"))?;
    if meta.len() > MAX_PREVIEW_BYTES {
        return Err("This picture is too large to preview.".into());
    }
    let img = image::open(path).map_err(|e| format!("Cannot show this picture: {e}"))?;
    let (w, h) = (img.width(), img.height());
    let shown = if w > MAX_DISPLAY_EDGE || h > MAX_DISPLAY_EDGE {
        img.thumbnail(MAX_DISPLAY_EDGE, MAX_DISPLAY_EDGE)
    } else {
        img
    };
    let rgba = shown.to_rgba8();
    let (sw, sh) = (rgba.width(), rgba.height());
    let mut bgra = rgba.into_raw();
    for px in bgra.chunks_exact_mut(4) {
        px.swap(0, 2);
    }
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.display().to_string());
    Ok(Pane {
        heading: format!("{label} \u{2014} {name}"),
        info: format!("{} \u{b7} {} \u{d7} {}", win::human(meta.len()), w, h),
        path: path.to_path_buf(),
        w: sw,
        h: sh,
        bgra,
    })
}

fn ensure_window(owner: HWND) -> HWND {
    let existing = WINDOW.load(Ordering::Relaxed);
    if existing != 0 {
        // SAFETY: bringing our own window forward.
        unsafe {
            ShowWindow(existing as HWND, SW_SHOW);
            SetForegroundWindow(existing as HWND);
        }
        return existing as HWND;
    }
    // SAFETY: standard class registration and window creation on the UI thread.
    unsafe {
        let icc = windows_sys::Win32::UI::Controls::INITCOMMONCONTROLSEX {
            dwSize: std::mem::size_of::<windows_sys::Win32::UI::Controls::INITCOMMONCONTROLSEX>()
                as u32,
            dwICC: windows_sys::Win32::UI::Controls::ICC_STANDARD_CLASSES,
        };
        InitCommonControlsEx(&icc);
        let hinst = GetModuleHandleW(std::ptr::null());
        let class = win::wide("MediaCompactPreview");
        let wc = WNDCLASSW {
            style: 0,
            lpfnWndProc: Some(proc),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: hinst,
            hIcon: std::ptr::null_mut(),
            hCursor: LoadCursorW(std::ptr::null_mut(), IDC_ARROW),
            hbrBackground: 16isize as _, // COLOR_BTNFACE + 1
            lpszMenuName: std::ptr::null(),
            lpszClassName: class.as_ptr(),
        };
        RegisterClassW(&wc);
        let dpi = GetDpiForSystem().max(96);
        let font = ui::message_font(dpi);
        FONT.store(font as isize, Ordering::Relaxed);
        let title = win::wide("MediaCompact preview");
        let hwnd = CreateWindowExW(
            0,
            class.as_ptr(),
            title.as_ptr(),
            WS_OVERLAPPEDWINDOW | WS_CLIPCHILDREN,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            ui::px(START_W, dpi),
            ui::px(START_H, dpi),
            owner,
            std::ptr::null_mut(),
            hinst,
            std::ptr::null(),
        );
        if hwnd.is_null() {
            return std::ptr::null_mut();
        }
        WINDOW.store(hwnd as isize, Ordering::Relaxed);
        for (id, text, style) in [
            (
                ID_OPEN_ORIGINAL,
                "Open original",
                BS_PUSHBUTTON as u32 | WS_TABSTOP,
            ),
            (
                ID_OPEN_COMPRESSED,
                "Open compressed",
                BS_PUSHBUTTON as u32 | WS_TABSTOP,
            ),
            (ID_CLOSE, "Close", BS_PUSHBUTTON as u32 | WS_TABSTOP),
        ] {
            let c = win::wide("BUTTON");
            let t = win::wide(text);
            let h = CreateWindowExW(
                0,
                c.as_ptr(),
                t.as_ptr(),
                WS_CHILD | WS_VISIBLE | style,
                0,
                0,
                10,
                10,
                hwnd,
                id as isize as _,
                hinst,
                std::ptr::null(),
            );
            windows_sys::Win32::UI::WindowsAndMessaging::SendMessageW(
                h,
                WM_SETFONT,
                font as usize,
                1,
            );
        }
        layout(hwnd);
        ShowWindow(hwnd, SW_SHOW);
        SetForegroundWindow(hwnd);
        hwnd
    }
}

fn layout(hwnd: HWND) {
    let dpi = unsafe { GetDpiForSystem() }.max(96);
    let p = |v: i32| ui::px(v, dpi);
    let mut rc = RECT::default();
    // SAFETY: plain query of our own window.
    unsafe { GetClientRect(hwnd, &mut rc) };
    let (w, h) = (rc.right, rc.bottom);
    let bh = p(28);
    let by = h - p(12) - bh;
    let place = |id: i32, x: i32, cw: i32| {
        // SAFETY: moving our own child controls.
        unsafe {
            let c = GetDlgItem(hwnd, id);
            if !c.is_null() {
                MoveWindow(c, x, by, cw, bh, 1);
            }
        }
    };
    place(ID_OPEN_ORIGINAL as i32, p(12), p(120));
    place(ID_OPEN_COMPRESSED as i32, p(140), p(130));
    place(ID_CLOSE as i32, w - p(12) - p(84), p(84));
}

fn update_buttons(hwnd: HWND) {
    let (has_left, has_right) = {
        let g = STATE.lock().unwrap_or_else(|e| e.into_inner());
        match g.as_ref() {
            Some(s) => (s.left.is_some(), s.right.is_some()),
            None => (false, false),
        }
    };
    // SAFETY: enabling or disabling our own child controls.
    unsafe {
        EnableWindow(
            GetDlgItem(hwnd, ID_OPEN_ORIGINAL as i32),
            i32::from(has_left),
        );
        EnableWindow(
            GetDlgItem(hwnd, ID_OPEN_COMPRESSED as i32),
            i32::from(has_right),
        );
    }
}

fn paint(hwnd: HWND) {
    // SAFETY: standard paint sequence; the device context is released with EndPaint.
    unsafe {
        let mut ps: PAINTSTRUCT = std::mem::zeroed();
        let hdc = BeginPaint(hwnd, &mut ps);
        let mut rc = RECT::default();
        GetClientRect(hwnd, &mut rc);
        FillRect(hdc, &rc, GetSysColorBrush(COLOR_BTNFACE));
        let dpi = GetDpiForSystem().max(96);
        let old = SelectObject(hdc, GetStockObject(DEFAULT_GUI_FONT));
        SetBkMode(hdc, TRANSPARENT as i32);
        SetTextColor(hdc, GetSysColor(COLOR_WINDOWTEXT));
        let guard = STATE.lock().unwrap_or_else(|e| e.into_inner());
        match guard.as_ref() {
            None => {}
            Some(st) if st.loading => draw_centered(hdc, rc, "Loading preview..."),
            Some(st) if st.left.is_none() => {
                let msg = if st.error.is_empty() {
                    "Nothing to preview."
                } else {
                    &st.error
                };
                draw_centered(hdc, rc, msg);
            }
            Some(st) => {
                let left = st.left.as_ref().expect("checked above");
                let top = rc.top + ui::px(8, dpi);
                let bottom = rc.bottom - ui::px(52, dpi);
                let margin = ui::px(10, dpi);
                if let Some(right) = &st.right {
                    let mid = (rc.left + rc.right) / 2;
                    draw_pane(
                        hdc,
                        RECT {
                            left: rc.left + margin,
                            top,
                            right: mid - margin / 2,
                            bottom,
                        },
                        left,
                        dpi,
                    );
                    draw_pane(
                        hdc,
                        RECT {
                            left: mid + margin / 2,
                            top,
                            right: rc.right - margin,
                            bottom,
                        },
                        right,
                        dpi,
                    );
                } else {
                    draw_pane(
                        hdc,
                        RECT {
                            left: rc.left + margin,
                            top,
                            right: rc.right - margin,
                            bottom,
                        },
                        left,
                        dpi,
                    );
                }
            }
        }
        drop(guard);
        SelectObject(hdc, old);
        EndPaint(hwnd, &ps);
    }
}

/// Draws a line of text centred in `rc`.
fn draw_centered(hdc: windows_sys::Win32::Graphics::Gdi::HDC, mut rc: RECT, text: &str) {
    let w = win::wide(text);
    // SAFETY: the text outlives the call; rc is a valid rect.
    unsafe {
        DrawTextW(
            hdc,
            w.as_ptr(),
            -1,
            &mut rc,
            DT_CENTER | DT_VCENTER | DT_WORDBREAK | DT_NOPREFIX,
        );
    }
}

fn draw_pane(hdc: windows_sys::Win32::Graphics::Gdi::HDC, rc: RECT, pane: &Pane, dpi: u32) {
    let p = |v: i32| ui::px(v, dpi);
    let (left, top) = (rc.left + p(8), rc.top + p(8));
    let mut head = RECT {
        left,
        top,
        right: rc.right - p(8),
        bottom: top + p(22),
    };
    let h_text = win::wide(&pane.heading);
    let mut info = RECT {
        left,
        top: head.bottom,
        right: rc.right - p(8),
        bottom: rc.bottom,
    };
    let info_text = win::wide(&pane.info);
    // SAFETY: text buffers outlive each call; rects are valid.
    unsafe {
        DrawTextW(
            hdc,
            h_text.as_ptr(),
            -1,
            &mut head,
            DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS | DT_NOPREFIX,
        );
        DrawTextW(
            hdc,
            info_text.as_ptr(),
            -1,
            &mut info,
            DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS | DT_NOPREFIX,
        );
    }
    let area = RECT {
        left: rc.left + p(8),
        top: rc.top + p(56),
        right: rc.right - p(8),
        bottom: rc.bottom - p(8),
    };
    let (aw, ah) = (
        (area.right - area.left).max(1),
        (area.bottom - area.top).max(1),
    );
    if pane.w == 0 || pane.h == 0 || pane.bgra.is_empty() {
        return;
    }
    let scale = ((aw as f64) / (pane.w as f64)).min((ah as f64) / (pane.h as f64));
    let dw = ((pane.w as f64) * scale).round().max(1.0) as i32;
    let dh = ((pane.h as f64) * scale).round().max(1.0) as i32;
    let dx = area.left + (aw - dw) / 2;
    let dy = area.top + (ah - dh) / 2;
    let mut bi: BITMAPINFO = unsafe { std::mem::zeroed() };
    bi.bmiHeader = BITMAPINFOHEADER {
        biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
        biWidth: pane.w as i32,
        biHeight: -(pane.h as i32),
        biPlanes: 1,
        biBitCount: 32,
        biCompression: 0,
        ..Default::default()
    };
    // SAFETY: the pixel buffer and header are valid for the call; GDI only reads them.
    unsafe {
        StretchDIBits(
            hdc,
            dx,
            dy,
            dw,
            dh,
            0,
            0,
            pane.w as i32,
            pane.h as i32,
            pane.bgra.as_ptr().cast(),
            &bi,
            DIB_RGB_COLORS,
            SRCCOPY,
        );
    }
}

fn open_pane(hwnd: HWND, which: bool) {
    let path = {
        let g = STATE.lock().unwrap_or_else(|e| e.into_inner());
        g.as_ref().and_then(|s| {
            if which {
                s.right.as_ref().map(|p| p.path.clone())
            } else {
                s.left.as_ref().map(|p| p.path.clone())
            }
        })
    };
    if let Some(p) = path {
        win::shell_open(&p);
    } else {
        win::info(hwnd, "There is no picture to open.", "MediaCompact");
    }
}

fn command(hwnd: HWND, id: usize) {
    match id {
        ID_OPEN_ORIGINAL => open_pane(hwnd, false),
        ID_OPEN_COMPRESSED => open_pane(hwnd, true),
        ID_CLOSE => {
            // SAFETY: closing our own window.
            unsafe { DestroyWindow(hwnd) };
        }
        _ => {}
    }
}

unsafe extern "system" fn proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_PAINT => {
            paint(hwnd);
            0
        }
        WM_SIZE => {
            layout(hwnd);
            // SAFETY: invalidating our own window.
            unsafe { InvalidateRect(hwnd, std::ptr::null(), 1) };
            0
        }
        WM_PREVIEW_LOADED => {
            update_buttons(hwnd);
            // SAFETY: invalidating our own window.
            unsafe { InvalidateRect(hwnd, std::ptr::null(), 1) };
            0
        }
        WM_COMMAND => {
            command(hwnd, wp & 0xFFFF);
            0
        }
        WM_CLOSE => {
            // SAFETY: closing our own window.
            unsafe { DestroyWindow(hwnd) };
            0
        }
        WM_DESTROY => {
            WINDOW.store(0, Ordering::Relaxed);
            *STATE.lock().unwrap_or_else(|e| e.into_inner()) = None;
            let f = FONT.swap(0, Ordering::Relaxed);
            if f != 0 {
                // SAFETY: created in `ensure_window`; no control uses it any more.
                unsafe { DeleteObject(f as _) };
            }
            0
        }
        // SAFETY: default handling.
        _ => unsafe { DefWindowProcW(hwnd, msg, wp, lp) },
    }
}
