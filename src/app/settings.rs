//! Settings window for non-technical users: five tabs in plain language (quality, folders,
//! clipboard and general, the optional online service, limits). Plain Win32 controls, created when
//! asked for and destroyed on close, so nothing stays allocated while it is closed. The JSON file
//! remains available for experts ("Edit settings file...").
//!
//! Every control is a child of the main window; a tab only shows or hides its own controls, so
//! the same control ids work for every tab.

use super::ui::{self, Builder, PRESETS, checked, ctl, num, preset_index, selected, text};
use super::{App, rules, win};
use crate::config::{
    AuthStyle, ClipboardMode, ClipboardMultiple, Config, DropOriginals, Effort, External,
    FolderRule, Format, Mode, Preset, ResponseStyle, parse_hotkey, parse_service_url,
};
use crate::external;
use std::sync::atomic::{AtomicIsize, Ordering};
use std::sync::{Arc, Mutex};
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::DeleteObject;
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::Controls::{
    ICC_STANDARD_CLASSES, ICC_TAB_CLASSES, INITCOMMONCONTROLSEX, InitCommonControlsEx, NMHDR,
    TCIF_TEXT, TCITEMW, TCN_SELCHANGE,
};
use windows_sys::Win32::UI::HiDpi::GetDpiForSystem;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    AdjustWindowRectEx, CW_USEDEFAULT, CreateWindowExW, DefWindowProcW, DestroyWindow,
    IsDialogMessageW, LBS_NOTIFY, MSG, RegisterClassW, SW_HIDE, SW_SHOW, SendMessageW,
    SetForegroundWindow, ShowWindow, WM_CLOSE, WM_COMMAND, WM_DESTROY, WM_NOTIFY, WNDCLASSW,
    WS_BORDER, WS_CAPTION, WS_EX_CLIENTEDGE, WS_OVERLAPPED, WS_SYSMENU, WS_TABSTOP, WS_VSCROLL,
};

static SETTINGS: AtomicIsize = AtomicIsize::new(0);
static FONT: AtomicIsize = AtomicIsize::new(0);
/// The folder rules being edited (the list box shows a one-line summary of each).
static RULES: Mutex<Vec<FolderRule>> = Mutex::new(Vec::new());
/// (control, tab) for every control that belongs to a tab.
static PAGES: Mutex<Vec<(isize, usize)>> = Mutex::new(Vec::new());

const IDOK: usize = 1;
const IDCANCEL: usize = 2;
const ID_TABS: i32 = 100;
const ID_EFFORT: i32 = 101;
/// The quality choice (it replaced the old "mode" box, so the id is kept).
const ID_MODE: i32 = 102;
const ID_FORMAT: i32 = 103;
const ID_CLIP_MODE: i32 = 104;
const ID_STARTUP: i32 = 111;
const ID_CLIP_ON: i32 = 112;
const ID_SAVE_ORIG: i32 = 113;
const ID_NOTIFY: i32 = 114;
const ID_CLIP_PASTE_FILE: i32 = 115;
const ID_START_ON_DROP: i32 = 116;
const ID_CLIP_MULTI: i32 = 117;
const ID_CLIP_ASK_MAX: i32 = 118;
const ID_CTX_ON: i32 = 230;
const ID_CTX_COMPRESS: i32 = 231;
const ID_CTX_OPTIONS: i32 = 232;
const ID_CTX_FOLDER: i32 = 233;
const ID_CTX_RECURSIVE: i32 = 234;
const ID_CTX_FILES: i32 = 235;
const ID_CTX_FOLDERS: i32 = 236;
const ID_CTX_SUBMENU: i32 = 237;
const ID_CTX_PNG: i32 = 238;
const ID_CTX_JPEG: i32 = 239;
const ID_CTX_BMP: i32 = 240;
const ID_CTX_WEBP: i32 = 241;
const ID_CTX_QUALITY: i32 = 242;
const ID_CTX_FORMAT: i32 = 243;
const ID_CTX_EFFORT: i32 = 244;
const ID_CTX_OUT: i32 = 245;
const ID_CTX_BROWSE: usize = 246;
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
const ID_FOLDER_SETTINGS: usize = 144;
const ID_PRESET_NOTE: i32 = 150;
const ID_REDUCTION: i32 = 152;
const ID_EXT_ON: i32 = 201;
const ID_EXT_SERVICE: i32 = 202;
const ID_EXT_KEY: i32 = 203;
const ID_EXT_KEY_NOTE: i32 = 204;
const ID_EXT_URL: i32 = 205;
const ID_EXT_AUTH: i32 = 206;
const ID_EXT_HEADER: i32 = 207;
const ID_EXT_RESPONSE: i32 = 208;
const ID_EXT_JSON: i32 = 209;
const ID_EXT_LIMIT: i32 = 210;
const ID_EXT_SKIP: i32 = 211;
const ID_EXT_MAX_MB: i32 = 212;
const ID_EXT_TEST: usize = 213;
const ID_EXT_USAGE: i32 = 214;
const ID_LIMIT_FILES: i32 = 215;
const ID_DROP_ORIGINALS: i32 = 216;

const LB_RESETCONTENT: u32 = 0x184;
const LB_SETCURSEL: u32 = 0x186;
const LB_ADDSTRING: u32 = 0x180;
const LB_GETCURSEL: u32 = 0x188;
const LBN_DBLCLK: usize = 2;
const CBN_SELCHANGE: usize = 1;
const BN_CLICKED: usize = 0;
const TCM_INSERTITEMW: u32 = 0x133E;
const TCM_GETCURSEL: u32 = 0x130B;

const TABS: [&str; 6] = [
    "Quality",
    "Folders",
    "Clipboard and general",
    "Context menu",
    "Online (optional)",
    "Limits",
];

pub(super) const EFFORTS: [(&str, Effort); 4] = [
    ("Fast - lightest on your PC", Effort::Eco),
    ("Balanced (recommended) - smaller files", Effort::Balanced),
    (
        "Smart - picks a fitting speed for each picture",
        Effort::Adaptive,
    ),
    ("Maximum - slowest, smallest files", Effort::Maximum),
];
pub(super) const FORMATS: [(&str, Format); 4] = [
    (
        "Whichever is smallest (PNG or WebP)",
        Format::SmallestCompatible,
    ),
    ("PNG only", Format::Png),
    ("WebP only", Format::Webp),
    ("Keep the original file type", Format::Original),
];
const CLIP_MULTIPLE: [(&str, ClipboardMultiple); 3] = [
    ("Ask me before compressing them", ClipboardMultiple::Ask),
    ("Do not compress them", ClipboardMultiple::Skip),
    ("Compress them automatically", ClipboardMultiple::Compress),
];
/// What happens to the originals of pictures added by hand, after they are compressed.
const DROP_ORIGINALS: [(&str, DropOriginals); 3] = [
    ("Ask me each time", DropOriginals::Ask),
    (
        "Keep the originals and the smaller copies",
        DropOriginals::Keep,
    ),
    (
        "Move the originals to the Recycle Bin",
        DropOriginals::RecycleBin,
    ),
];
const CLIP_MODES: [(&str, ClipboardMode); 3] = [
    (
        "Leave the clipboard alone (save a smaller copy as a file)",
        ClipboardMode::Preserve,
    ),
    (
        "Replace the copied image with the smaller PNG",
        ClipboardMode::Replace,
    ),
    (
        "Only when I press the hotkey or use the menu",
        ClipboardMode::SmartCopy,
    ),
];
const SERVICES: [&str; 2] = ["TinyPNG (api.tinify.com)", "Another service (advanced)"];
const AUTHS: [(&str, AuthStyle); 4] = [
    ("Key as password, user \"api\" (TinyPNG)", AuthStyle::Basic),
    ("Bearer token", AuthStyle::Bearer),
    ("Key in a header (name below)", AuthStyle::Header),
    ("No key needed", AuthStyle::None),
];
const RESPONSES: [(&str, ResponseStyle); 3] = [
    (
        "Result address in the reply headers (TinyPNG)",
        ResponseStyle::Location,
    ),
    (
        "Result address in a JSON reply (path below)",
        ResponseStyle::JsonUrl,
    ),
    ("The reply is the image itself", ResponseStyle::Binary),
];

/// Opens Settings on the Folders tab (the list of watched folders).
pub fn open_folders(app: &Arc<App>) {
    open(app);
    let h = SETTINGS.load(Ordering::Relaxed);
    if h != 0 {
        const TCM_SETCURSEL: u32 = 0x130C;
        // SAFETY: selecting a tab of our own window, then showing its controls.
        unsafe { SendMessageW(ctl(h as HWND, ID_TABS), TCM_SETCURSEL, 1, 0) };
        show_page(1);
    }
}

pub fn is_open() -> bool {
    SETTINGS.load(Ordering::Relaxed) != 0
}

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
            dwICC: ICC_STANDARD_CLASSES | ICC_TAB_CLASSES,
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
            right: ui::px(CLIENT_W, dpi),
            bottom: ui::px(CLIENT_H, dpi),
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
const CLIENT_W: i32 = 640;
const CLIENT_H: i32 = 520;
/// Left edge and width of the content of every tab.
const L: i32 = 20;
const W: i32 = 600;
const TOP: i32 = 52;

fn n(v: u32) -> String {
    v.to_string()
}

fn build(hwnd: HWND, app: &Arc<App>) {
    let cfg = app.engine.config();
    // SAFETY: plain query.
    let dpi = unsafe { GetDpiForSystem() }.max(96);
    let font = ui::message_font(dpi);
    FONT.store(font as isize, Ordering::Relaxed);
    *RULES.lock().unwrap_or_else(|e| e.into_inner()) = cfg.folders.clone();
    let mut b = Builder::new(hwnd, font, dpi);

    // ---- the tab strip (only the headers; the pages are drawn below it) ----
    let tabs = b.child(
        "SysTabControl32",
        "",
        WS_TABSTOP,
        0,
        (8, 8, CLIENT_W - 16, 30),
        ID_TABS,
    );
    for (i, name) in TABS.iter().enumerate() {
        let mut label = win::wide(name);
        let item = TCITEMW {
            mask: TCIF_TEXT,
            dwState: 0,
            dwStateMask: 0,
            pszText: label.as_mut_ptr(),
            cchTextMax: 0,
            iImage: -1,
            lParam: 0,
        };
        // SAFETY: TCM_INSERTITEMW copies the item and its text.
        unsafe { SendMessageW(tabs, TCM_INSERTITEMW, i, &raw const item as isize) };
    }
    b.made.clear(); // the strip itself is always visible

    // ---- tab 0: quality ----
    b.page = 0;
    b.y = TOP;
    b.note(L, W, 20, "How small should the copies be?", -1);
    b.y += 24;
    let names: Vec<&str> = PRESETS.iter().map(|p| p.name).collect();
    b.combo(
        L,
        W,
        ID_MODE,
        &names,
        preset_index(cfg.mode, cfg.quality.reduction_percent),
    );
    b.y += 30;
    b.note(L, W, 54, "", ID_PRESET_NOTE);
    b.y += 62;
    b.label_at(L, 190, "Reduce quality by (%)");
    b.edit(
        L + 200,
        60,
        &n(cfg.quality.reduction_percent),
        ID_REDUCTION,
        true,
        0,
    );
    b.label_at(L + 270, 330, "1 to 90. Used by \"Custom reduction\" only.");
    b.y += 36;
    b.label_at(L, 190, "Speed");
    b.combo(
        L + 200,
        400,
        ID_EFFORT,
        &EFFORTS.map(|e| e.0),
        EFFORTS.iter().position(|e| e.1 == cfg.effort).unwrap_or(0),
    );
    b.y += 32;
    b.label_at(L, 190, "File type of the copies");
    b.combo(
        L + 200,
        400,
        ID_FORMAT,
        &FORMATS.map(|e| e.0),
        FORMATS.iter().position(|e| e.1 == cfg.format).unwrap_or(0),
    );
    b.y += 44;
    b.note(
        L,
        W,
        130,
        "Your original pictures are never changed or deleted. MediaCompact saves a smaller copy next to each one, \
         for example photo_compressed.png. A picture whose name already says \"compressed\" is skipped, so nothing \
         is compressed twice.\n\nEvery \"reduce quality\" copy is checked against your chosen limit; if it cannot \
         stay above it, the lossless result is used instead.",
        -1,
    );

    // ---- tab 1: folders ----
    b.page = 1;
    b.y = TOP;
    b.note(
        L,
        W,
        38,
        "MediaCompact watches these folders and makes a smaller copy of every new picture. Select a folder and press \
         \"Folder settings\" to choose sub-folders, where the copies go, quality and more.",
        -1,
    );
    b.y += 46;
    b.child(
        "LISTBOX",
        "",
        LBS_NOTIFY as u32 | WS_TABSTOP | WS_BORDER | WS_VSCROLL,
        WS_EX_CLIENTEDGE,
        (L, b.y, W, 220),
        ID_FOLDERS,
    );
    refresh_list(hwnd, None);
    b.y += 232;
    b.button(L, 120, "Add folder...", ID_ADD, false);
    b.button(
        L + 128,
        130,
        "Folder settings...",
        ID_FOLDER_SETTINGS,
        false,
    );
    b.button(L + 266, 90, "Remove", ID_REMOVE, false);
    b.button(L + 450, 150, "Edit settings file...", ID_EDIT_FILE, false);

    // ---- tab 2: clipboard and general ----
    b.page = 2;
    b.y = TOP;
    b.check(
        L,
        W,
        "Start MediaCompact when I sign in to Windows",
        ID_STARTUP,
        cfg.startup,
    );
    b.y += 26;
    b.check(
        L,
        W,
        "Show a notification when pictures are compressed",
        ID_NOTIFY,
        cfg.notifications,
    );
    b.y += 26;
    b.check(
        L,
        W,
        "Start compressing as soon as files are dropped on the window",
        ID_START_ON_DROP,
        cfg.start_on_drop,
    );
    b.y += 32;
    b.check(
        L,
        W,
        "Make pictures I copy to the clipboard smaller",
        ID_CLIP_ON,
        cfg.clipboard.enabled,
    );
    b.y += 28;
    b.label_at(L + 20, 170, "When a picture is copied");
    b.combo(
        L + 200,
        400,
        ID_CLIP_MODE,
        &CLIP_MODES.map(|e| e.0),
        CLIP_MODES
            .iter()
            .position(|e| e.1 == cfg.clipboard.mode)
            .unwrap_or(0),
    );
    b.y += 32;
    b.label_at(L + 20, 180, "When 2 or more pictures are copied");
    b.combo(
        L + 200,
        400,
        ID_CLIP_MULTI,
        &CLIP_MULTIPLE.map(|e| e.0),
        CLIP_MULTIPLE
            .iter()
            .position(|e| e.1 == cfg.clipboard.multiple_images)
            .unwrap_or(0),
    );
    b.y += 30;
    b.label_at(L + 20, 170, "Ask about up to (pictures)");
    b.edit(
        L + 200,
        70,
        &n(cfg.clipboard.multiple_images_ask_max),
        ID_CLIP_ASK_MAX,
        true,
        0,
    );
    b.label_at(
        L + 280,
        320,
        "More pictures are kept as they are (2 to 20).",
    );
    b.y += 32;
    b.check(
        L + 20,
        W - 20,
        "Paste copied pictures and screenshots as files (Ctrl+V)",
        ID_CLIP_PASTE_FILE,
        cfg.clipboard.paste_as_file,
    );
    b.y += 28;
    b.check(
        L + 20,
        W - 20,
        "Keep the original of a copied picture for a while",
        ID_SAVE_ORIG,
        cfg.clipboard.save_original,
    );
    b.y += 30;
    b.label_at(L + 20, 170, "Space for those originals (MB)");
    b.edit(L + 200, 70, &n(cfg.clipboard.cache_mb), ID_CACHE, true, 0);
    b.y += 34;
    b.label_at(L, 190, "Hotkey: copy latest picture");
    b.edit(L + 200, 140, &cfg.hotkeys.copy_latest, ID_HOTKEY, false, 0);
    b.label_at(L + 360, 240, "for example Ctrl+Alt+C");

    // ---- tab 3: Windows context menu ----
    b.page = 3;
    b.y = TOP;
    let cm = &cfg.context_menu;
    b.note(
        L,
        W,
        32,
        "Add MediaCompact to the Windows right-click menu in File Explorer for picture files and folders. Entries are per-user and are removed when you turn this off or uninstall MediaCompact.",
        -1,
    );
    b.y += 38;
    b.check(
        L,
        W,
        "Show MediaCompact in the Windows right-click menu",
        ID_CTX_ON,
        cm.enabled,
    );
    b.y += 24;
    b.check(
        L + 20,
        W - 20,
        "Compress with MediaCompact (quick, uses the profile below)",
        ID_CTX_COMPRESS,
        cm.compress,
    );
    b.y += 22;
    b.check(
        L + 20,
        W - 20,
        "Compress with Options... (choose settings in a dialog)",
        ID_CTX_OPTIONS,
        cm.compress_options,
    );
    b.y += 22;
    b.check(
        L + 20,
        W - 20,
        "Compress Folder",
        ID_CTX_FOLDER,
        cm.compress_folder,
    );
    b.y += 22;
    b.check(
        L + 40,
        W - 40,
        "Compress Folder includes sub-folders",
        ID_CTX_RECURSIVE,
        cm.recursive_folders,
    );
    b.y += 22;
    b.check(
        L + 20,
        W - 20,
        "Show the entries for picture files",
        ID_CTX_FILES,
        cm.files,
    );
    b.y += 22;
    b.check(
        L + 20,
        W - 20,
        "Show the entries for folders",
        ID_CTX_FOLDERS,
        cm.folders,
    );
    b.y += 22;
    b.check(
        L + 20,
        W - 20,
        "Group the entries in one MediaCompact submenu",
        ID_CTX_SUBMENU,
        cm.as_submenu,
    );
    b.y += 26;
    b.label_at(L, 110, "File types:");
    let has = |e: &str| cm.file_types.iter().any(|t| t.eq_ignore_ascii_case(e));
    b.check(L + 118, 70, "PNG", ID_CTX_PNG, has("png"));
    b.check(L + 190, 70, "JPEG", ID_CTX_JPEG, has("jpg") || has("jpeg"));
    b.check(L + 262, 70, "BMP", ID_CTX_BMP, has("bmp"));
    b.check(L + 334, 80, "WebP", ID_CTX_WEBP, has("webp"));
    b.y += 26;
    b.label_at(L, 160, "Quick profile: quality");
    let names: Vec<&str> = PRESETS.iter().map(|p| p.name).collect();
    b.combo(
        L + 200,
        400,
        ID_CTX_QUALITY,
        &names,
        preset_index(cm.profile_mode, cm.profile_reduction_percent),
    );
    b.y += 26;
    b.label_at(L, 160, "File type");
    b.combo(
        L + 200,
        400,
        ID_CTX_FORMAT,
        &FORMATS.map(|f| f.0),
        FORMATS
            .iter()
            .position(|f| f.1 == cm.profile_format)
            .unwrap_or(0),
    );
    b.y += 26;
    b.label_at(L, 160, "Speed");
    b.combo(
        L + 200,
        400,
        ID_CTX_EFFORT,
        &EFFORTS.map(|e| e.0),
        EFFORTS
            .iter()
            .position(|e| e.1 == cm.profile_effort)
            .unwrap_or(0),
    );
    b.y += 26;
    b.label_at(L, 160, "Save copies in");
    b.edit(L + 200, 290, &cm.profile_output, ID_CTX_OUT, false, 0);
    b.button(L + 500, 80, "Browse...", ID_CTX_BROWSE, false);
    b.y += 26;
    b.note(
        L,
        W,
        18,
        "Leave \"Save copies in\" empty to save each smaller copy beside its original. Originals are always kept.",
        -1,
    );

    // ---- tab 4: online service ----
    b.page = 4;
    b.y = TOP;
    let ex = &cfg.external;
    b.note(
        L,
        W,
        58,
        "Optional and off by default. Everything works offline without it. When on, a copy is also sent to an \
         online optimizer (for example TinyPNG) and its result is used only if it is smaller and still above your \
         quality limit. This sends your pictures to that service, and only when a \"reduce quality\" choice is set.",
        -1,
    );
    b.y += 64;
    b.check(
        L,
        W,
        "Use an online optimizer in addition to this computer",
        ID_EXT_ON,
        ex.enabled,
    );
    b.y += 30;
    b.label_at(L, 150, "Service");
    b.combo(
        L + 160,
        440,
        ID_EXT_SERVICE,
        &SERVICES,
        usize::from(ex.preset == Preset::Custom),
    );
    b.y += 30;
    b.label_at(L, 150, "API key");
    b.edit(L + 160, 280, "", ID_EXT_KEY, false, ui::ES_PASSWORD);
    let have_key = !ex.api_key_protected.is_empty();
    b.child(
        "STATIC",
        if have_key {
            "saved - type to replace"
        } else {
            "none saved yet"
        },
        0,
        0,
        (L + 450, b.y + 3, 150, 18),
        ID_EXT_KEY_NOTE,
    );
    b.y += 30;
    b.label_at(L, 150, "Service address");
    b.edit(L + 160, 440, &ex.url, ID_EXT_URL, false, 0);
    b.y += 30;
    b.label_at(L, 150, "Sign in with");
    b.combo(
        L + 160,
        300,
        ID_EXT_AUTH,
        &AUTHS.map(|e| e.0),
        AUTHS.iter().position(|e| e.1 == ex.auth).unwrap_or(0),
    );
    b.edit(L + 470, 130, &ex.auth_header, ID_EXT_HEADER, false, 0);
    b.y += 30;
    b.label_at(L, 150, "Result comes as");
    b.combo(
        L + 160,
        300,
        ID_EXT_RESPONSE,
        &RESPONSES.map(|e| e.0),
        RESPONSES
            .iter()
            .position(|e| e.1 == ex.response)
            .unwrap_or(0),
    );
    b.edit(L + 470, 130, &ex.json_path, ID_EXT_JSON, false, 0);
    b.y += 38;
    b.label_at(L, 250, "Most uploads per month (0 = no limit)");
    b.edit(L + 260, 70, &n(ex.monthly_limit), ID_EXT_LIMIT, true, 0);
    b.y += 28;
    b.label_at(
        L,
        550,
        "Skip the online step when this computer already saved at least (%)",
    );
    b.edit(
        L + 560,
        40,
        &n(ex.skip_if_local_saves_percent),
        ID_EXT_SKIP,
        true,
        0,
    );
    b.y += 28;
    b.label_at(L, 250, "Largest picture to upload (MB)");
    b.edit(L + 260, 70, &n(ex.max_upload_mb), ID_EXT_MAX_MB, true, 0);
    b.y += 36;
    b.button(L, 150, "Test connection", ID_EXT_TEST, false);
    let used = app.status_json()["external_used"].as_u64().unwrap_or(0);
    b.child(
        "STATIC",
        &format!("Uploads this month: {used}"),
        0,
        0,
        (L + 170, b.y + 5, 430, 18),
        ID_EXT_USAGE,
    );

    // ---- tab 5: limits ----
    b.page = 5;
    b.y = TOP;
    b.note(
        L,
        W,
        54,
        "Most people never need to change these. They keep MediaCompact light on your computer. Very large pictures (4K and up) with a \"reduce quality\" choice need more memory: raise the memory limit to 512 or more.",
        -1,
    );
    b.y += 62;
    let rows: [(&str, i32, u32); 8] = [
        (
            "Pictures processed at once (1-2)",
            ID_WORKERS,
            cfg.resources.workers,
        ),
        (
            "Pictures waiting in line (most)",
            ID_QUEUE,
            cfg.resources.queue_limit,
        ),
        ("Memory it may use (MB)", ID_MEMORY, cfg.resources.memory_mb),
        (
            "Give up on one picture after (seconds)",
            ID_TIMEOUT,
            cfg.resources.timeout_seconds,
        ),
        (
            "Skip pictures smaller than (KB)",
            ID_MIN_KB,
            cfg.eligibility.min_input_kb,
        ),
        (
            "Keep a copy only if it saves at least (%)",
            ID_MIN_PCT,
            cfg.eligibility.min_savings_percent,
        ),
        (
            "... and at least (KB)",
            ID_MIN_SAVE_KB,
            cfg.eligibility.min_savings_kb,
        ),
        (
            "Most disk space for the copies (MB)",
            ID_BUDGET,
            cfg.storage.permanent_output_budget_mb,
        ),
    ];
    for (label, id, v) in rows {
        b.label_at(L, 330, label);
        b.edit(L + 350, 80, &n(v), id, true, 0);
        b.y += 32;
    }
    b.check(
        L,
        W,
        "Also hold files to the size and picture-size limits (off: only clipboard pictures)",
        ID_LIMIT_FILES,
        cfg.eligibility.limit_files,
    );
    b.y += 34;
    b.label_at(L, 250, "Originals of pictures I add myself");
    b.combo(
        L + 260,
        340,
        ID_DROP_ORIGINALS,
        &DROP_ORIGINALS.map(|e| e.0),
        DROP_ORIGINALS
            .iter()
            .position(|e| e.1 == cfg.drop_originals)
            .unwrap_or(0),
    );

    *PAGES.lock().unwrap_or_else(|e| e.into_inner()) = b.made.to_vec();
    show_page(0);
    update_preset(hwnd);
    update_online(hwnd);
    update_ctx(hwnd);

    // ---- always visible ----
    b.page = 0;
    b.made.clear();
    b.y = CLIENT_H - 40;
    b.button(CLIENT_W - 220, 96, "Save", IDOK, true);
    b.button(CLIENT_W - 114, 94, "Cancel", IDCANCEL, false);
    // The buttons were created visible (page 0) but must not be hidden by tab changes.
}

/// Shows the controls of tab `page` and hides the others.
fn show_page(page: usize) {
    for &(h, p) in PAGES.lock().unwrap_or_else(|e| e.into_inner()).iter() {
        // SAFETY: showing or hiding one of our own child windows.
        unsafe { ShowWindow(h as HWND, if p == page { SW_SHOW } else { SW_HIDE }) };
    }
}

fn refresh_list(hwnd: HWND, select: Option<usize>) {
    let list = ctl(hwnd, ID_FOLDERS);
    let rules = RULES.lock().unwrap_or_else(|e| e.into_inner());
    // SAFETY: LB_* messages copy their strings.
    unsafe {
        SendMessageW(list, LB_RESETCONTENT, 0, 0);
        for r in rules.iter() {
            SendMessageW(
                list,
                LB_ADDSTRING,
                0,
                win::wide(rules::summary(r)).as_ptr() as isize,
            );
        }
        if let Some(i) = select.filter(|&i| i < rules.len()) {
            SendMessageW(list, LB_SETCURSEL, i, 0);
        }
    }
}

/// Explains the chosen quality and enables the custom box only when it applies.
fn update_preset(hwnd: HWND) {
    let i = selected(hwnd, ID_MODE).min(PRESETS.len() - 1);
    let p = &PRESETS[i];
    ui::set_text(hwnd, ID_PRESET_NOTE, p.about);
    let custom = i == 6;
    ui::enable(hwnd, ID_REDUCTION, custom);
    if (2..=5).contains(&i) {
        ui::set_text(hwnd, ID_REDUCTION, &n(p.reduction));
    }
}

/// Enables the online-service fields that currently matter.
/// Enables the context-menu controls that currently matter.
fn update_ctx(hwnd: HWND) {
    let on = checked(hwnd, ID_CTX_ON);
    let files = checked(hwnd, ID_CTX_FILES);
    let folders = checked(hwnd, ID_CTX_FOLDERS);
    let folder_action = checked(hwnd, ID_CTX_FOLDER);
    for id in [
        ID_CTX_COMPRESS,
        ID_CTX_OPTIONS,
        ID_CTX_FOLDER,
        ID_CTX_FILES,
        ID_CTX_FOLDERS,
        ID_CTX_SUBMENU,
        ID_CTX_QUALITY,
        ID_CTX_FORMAT,
        ID_CTX_EFFORT,
        ID_CTX_OUT,
        ID_CTX_BROWSE as i32,
    ] {
        ui::enable(hwnd, id, on);
    }
    ui::enable(hwnd, ID_CTX_RECURSIVE, on && folders && folder_action);
    for id in [ID_CTX_PNG, ID_CTX_JPEG, ID_CTX_BMP, ID_CTX_WEBP] {
        ui::enable(hwnd, id, on && files);
    }
}

fn update_online(hwnd: HWND) {
    let on = checked(hwnd, ID_EXT_ON);
    let custom = selected(hwnd, ID_EXT_SERVICE) == 1;
    for id in [
        ID_EXT_SERVICE,
        ID_EXT_KEY,
        ID_EXT_LIMIT,
        ID_EXT_SKIP,
        ID_EXT_MAX_MB,
    ] {
        ui::enable(hwnd, id, on);
    }
    for id in [
        ID_EXT_URL,
        ID_EXT_AUTH,
        ID_EXT_HEADER,
        ID_EXT_RESPONSE,
        ID_EXT_JSON,
    ] {
        ui::enable(hwnd, id, on && custom);
    }
}

fn read_external(hwnd: HWND, current: &External) -> Result<External, String> {
    let mut e = current.clone();
    e.enabled = checked(hwnd, ID_EXT_ON);
    if selected(hwnd, ID_EXT_SERVICE) == 0 {
        let d = External::default();
        (e.preset, e.url, e.auth, e.auth_header) = (Preset::Tinypng, d.url, d.auth, d.auth_header);
        (e.response, e.json_path) = (d.response, d.json_path);
    } else {
        e.preset = Preset::Custom;
        e.url = text(hwnd, ID_EXT_URL).trim().to_string();
        e.auth = AUTHS[selected(hwnd, ID_EXT_AUTH).min(AUTHS.len() - 1)].1;
        e.auth_header = text(hwnd, ID_EXT_HEADER).trim().to_string();
        e.response = RESPONSES[selected(hwnd, ID_EXT_RESPONSE).min(RESPONSES.len() - 1)].1;
        e.json_path = text(hwnd, ID_EXT_JSON).trim().to_string();
        parse_service_url(&e.url).map_err(|m| format!("Service address: {m}"))?;
    }
    let key = text(hwnd, ID_EXT_KEY);
    if !key.trim().is_empty() {
        e.api_key_protected = external::protect_key(key.trim())?;
    }
    e.monthly_limit = num(hwnd, ID_EXT_LIMIT, "Most uploads per month")?;
    e.skip_if_local_saves_percent = num(hwnd, ID_EXT_SKIP, "The skip percentage")?;
    e.max_upload_mb = num(hwnd, ID_EXT_MAX_MB, "Largest picture to upload")?;
    Ok(e)
}

/// Builds the new config from the controls, keeping everything the window does not show
/// (schema fields, advanced per-folder values) from the current config.
fn read(hwnd: HWND, current: &Config) -> Result<Config, String> {
    let mut c = current.clone();
    c.effort = EFFORTS[selected(hwnd, ID_EFFORT).min(EFFORTS.len() - 1)].1;
    let p = selected(hwnd, ID_MODE).min(PRESETS.len() - 1);
    c.mode = PRESETS[p].mode;
    if c.mode == Mode::Reduced {
        c.quality.reduction_percent = if p == 6 {
            num(hwnd, ID_REDUCTION, "The quality reduction")?
        } else {
            PRESETS[p].reduction
        };
    }
    c.format = FORMATS[selected(hwnd, ID_FORMAT).min(FORMATS.len() - 1)].1;
    c.clipboard.mode = CLIP_MODES[selected(hwnd, ID_CLIP_MODE).min(CLIP_MODES.len() - 1)].1;
    c.clipboard.multiple_images =
        CLIP_MULTIPLE[selected(hwnd, ID_CLIP_MULTI).min(CLIP_MULTIPLE.len() - 1)].1;
    c.clipboard.multiple_images_ask_max = num(hwnd, ID_CLIP_ASK_MAX, "Ask about up to")?;
    c.clipboard.enabled = checked(hwnd, ID_CLIP_ON);
    c.clipboard.paste_as_file = checked(hwnd, ID_CLIP_PASTE_FILE);
    c.clipboard.save_original = checked(hwnd, ID_SAVE_ORIG);
    c.notifications = checked(hwnd, ID_NOTIFY);
    c.startup = checked(hwnd, ID_STARTUP);
    c.start_on_drop = checked(hwnd, ID_START_ON_DROP);
    let cm = &mut c.context_menu;
    cm.enabled = checked(hwnd, ID_CTX_ON);
    cm.compress = checked(hwnd, ID_CTX_COMPRESS);
    cm.compress_options = checked(hwnd, ID_CTX_OPTIONS);
    cm.compress_folder = checked(hwnd, ID_CTX_FOLDER);
    cm.recursive_folders = checked(hwnd, ID_CTX_RECURSIVE);
    cm.files = checked(hwnd, ID_CTX_FILES);
    cm.folders = checked(hwnd, ID_CTX_FOLDERS);
    cm.as_submenu = checked(hwnd, ID_CTX_SUBMENU);
    let mut types = Vec::new();
    if checked(hwnd, ID_CTX_PNG) {
        types.push("png".to_string());
    }
    if checked(hwnd, ID_CTX_JPEG) {
        types.push("jpg".to_string());
        types.push("jpeg".to_string());
    }
    if checked(hwnd, ID_CTX_BMP) {
        types.push("bmp".to_string());
    }
    if checked(hwnd, ID_CTX_WEBP) {
        types.push("webp".to_string());
    }
    cm.file_types = types;
    let q = selected(hwnd, ID_CTX_QUALITY).min(PRESETS.len() - 1);
    let preset = &PRESETS[q];
    cm.profile_mode = preset.mode;
    if preset.mode == Mode::Reduced {
        cm.profile_reduction_percent = if q == 6 {
            current.context_menu.profile_reduction_percent
        } else {
            preset.reduction
        };
    }
    cm.profile_format = FORMATS[selected(hwnd, ID_CTX_FORMAT).min(FORMATS.len() - 1)].1;
    cm.profile_effort = EFFORTS[selected(hwnd, ID_CTX_EFFORT).min(EFFORTS.len() - 1)].1;
    cm.profile_output = text(hwnd, ID_CTX_OUT).trim().to_string();
    c.resources.workers = num(hwnd, ID_WORKERS, "Workers")?;
    c.resources.queue_limit = num(hwnd, ID_QUEUE, "Queue limit")?;
    c.resources.memory_mb = num(hwnd, ID_MEMORY, "Memory budget")?;
    c.resources.timeout_seconds = num(hwnd, ID_TIMEOUT, "Timeout")?;
    c.clipboard.cache_mb = num(hwnd, ID_CACHE, "Cache limit")?;
    c.storage.permanent_output_budget_mb = num(hwnd, ID_BUDGET, "Output budget")?;
    c.eligibility.limit_files = checked(hwnd, ID_LIMIT_FILES);
    c.drop_originals =
        DROP_ORIGINALS[selected(hwnd, ID_DROP_ORIGINALS).min(DROP_ORIGINALS.len() - 1)].1;
    c.eligibility.min_input_kb = num(hwnd, ID_MIN_KB, "Minimum size")?;
    c.eligibility.min_savings_percent = num(hwnd, ID_MIN_PCT, "Minimum savings %")?;
    c.eligibility.min_savings_kb = num(hwnd, ID_MIN_SAVE_KB, "Minimum savings KB")?;
    let hotkey = text(hwnd, ID_HOTKEY).trim().to_string();
    if !hotkey.is_empty() {
        parse_hotkey(&hotkey)?;
    }
    c.hotkeys.copy_latest = hotkey;
    c.folders = RULES.lock().unwrap_or_else(|e| e.into_inner()).clone();
    c.external = read_external(hwnd, &current.external)?;
    c.validate()?;
    Ok(c)
}

fn save(hwnd: HWND) -> bool {
    let app = super::app();
    let current = app.engine.config();
    let mut new = match read_for_save(hwnd, &current) {
        Ok(c) => c,
        Err(e) => {
            win::message_box(hwnd, &e, "Settings not saved", win::MB_ICONWARNING);
            return false;
        }
    };
    if new.clipboard.mode == ClipboardMode::Replace
        && !new.clipboard.paste_as_file
        && (current.clipboard.mode != ClipboardMode::Replace || current.clipboard.paste_as_file)
        && !win::ask(
            hwnd,
            "Replace mode swaps the image on your clipboard for the compressed PNG, only if you have not copied anything else meanwhile.\n\nSome older programs cannot paste PNG-only clipboard images. Turn Replace on?",
            "Replace clipboard images",
        )
    {
        return false;
    }
    let new_host = new.external.url != current.external.url;
    if new.external.enabled && (!current.external.enabled || !current.external.consent || new_host)
    {
        let host =
            parse_service_url(&new.external.url).map_or_else(|_| "the service".into(), |u| u.host);
        let note = format!(
            "With this on, pictures are uploaded to {host} to be optimized there. The service's own terms and privacy policy apply, and its limits may cost money.\n\nNothing is uploaded unless a \"reduce quality\" choice is set, and you can turn this off at any time.\n\nAllow uploads to {host}?"
        );
        if !win::ask(hwnd, &note, "Send pictures to an online service?") {
            return false;
        }
        new.external.consent = true;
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

/// Like `read`, but the upload notice (asked in `save`) is not part of validation yet.
fn read_for_save(hwnd: HWND, current: &Config) -> Result<Config, String> {
    let mut c = current.clone();
    // `read` validates the whole config, and "enabled" needs consent: validate with it granted
    // here and let `save` ask the user before it is really stored.
    c.external.consent = true;
    let mut new = read(hwnd, &c)?;
    new.external.consent = current.external.consent;
    Ok(new)
}

fn test_service(hwnd: HWND) {
    let app = super::app();
    let ex = match read_external(hwnd, &app.engine.config().external) {
        Ok(e) => e,
        Err(m) => {
            win::message_box(hwnd, &m, "Online service", win::MB_ICONWARNING);
            return;
        }
    };
    let host = parse_service_url(&ex.url).map_or_else(|_| "the service".into(), |u| u.host);
    let ask = format!(
        "This sends one small test picture to {host} and uses one of your service calls.\n\nContinue?"
    );
    if !win::ask(hwnd, &ask, "Test the online service") {
        return;
    }
    // The network call can take a while: do it away from the window so it never freezes.
    let owner = hwnd as isize;
    let _ = std::thread::Builder::new()
        .name("service-test".into())
        .spawn(move || {
            let (msg, flags) = match external::test_connection(&ex) {
                Ok(m) => (m, win::MB_ICONINFORMATION),
                Err(e) => (format!("It did not work: {e}"), win::MB_ICONWARNING),
            };
            win::message_box(owner as HWND, &msg, "Online service", flags);
        });
}

fn edit_folder(hwnd: HWND) {
    // SAFETY: plain query of the list selection.
    let sel = unsafe { SendMessageW(ctl(hwnd, ID_FOLDERS), LB_GETCURSEL, 0, 0) };
    let i = sel.max(0) as usize;
    let rule = RULES
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(i)
        .cloned();
    let Some(rule) = rule.filter(|_| sel >= 0) else {
        win::message_box(
            hwnd,
            "Select a folder in the list first.",
            "Folder settings",
            win::MB_ICONINFORMATION,
        );
        return;
    };
    if let Some(new) = rules::edit(hwnd, &rule) {
        RULES.lock().unwrap_or_else(|e| e.into_inner())[i] = new;
        refresh_list(hwnd, Some(i));
    }
}

unsafe extern "system" fn proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_COMMAND => {
            let (id, code) = (wp & 0xFFFF, wp >> 16);
            match id {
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
                    if let Some(dir) =
                        super::picker::folder(hwnd, super::picker::Purpose::WatchFolder, None)
                    {
                        let path = dir.display().to_string();
                        let mut rules = RULES.lock().unwrap_or_else(|e| e.into_inner());
                        let at = rules
                            .iter()
                            .position(|r| r.path.eq_ignore_ascii_case(&path));
                        let at = at.unwrap_or_else(|| {
                            rules.push(FolderRule::new(path));
                            rules.len() - 1
                        });
                        drop(rules);
                        refresh_list(hwnd, Some(at));
                    }
                }
                ID_REMOVE => {
                    // SAFETY: plain query of the list selection.
                    let sel = unsafe { SendMessageW(ctl(hwnd, ID_FOLDERS), LB_GETCURSEL, 0, 0) };
                    let path = RULES
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .get(sel.max(0) as usize)
                        .filter(|_| sel >= 0)
                        .map(|r| r.path.clone());
                    match path {
                        None => win::info(
                            hwnd,
                            "Select the folder to stop watching in the list first.",
                            "Remove folder",
                        ),
                        Some(path)
                            if win::ask(
                                hwnd,
                                &format!(
                                    "Stop watching this folder?\n\n{path}\n\nIts pictures and the copies already made stay as they are. The change is kept when you press Save."
                                ),
                                "Remove folder",
                            ) =>
                        {
                            let mut rules = RULES.lock().unwrap_or_else(|e| e.into_inner());
                            if (sel as usize) < rules.len() {
                                rules.remove(sel as usize);
                            }
                            let next = (sel as usize).min(rules.len().saturating_sub(1));
                            drop(rules);
                            refresh_list(hwnd, Some(next));
                        }
                        Some(_) => {}
                    }
                }
                ID_FOLDER_SETTINGS => edit_folder(hwnd),
                ID_CTX_BROWSE => {
                    let current = text(hwnd, ID_CTX_OUT);
                    let start = Some(current.trim())
                        .filter(|t| t.contains('\\'))
                        .map(std::path::Path::new);
                    if let Some(dir) =
                        super::picker::folder(hwnd, super::picker::Purpose::CopiesFolder, start)
                    {
                        ui::set_text(hwnd, ID_CTX_OUT, &dir.display().to_string());
                    }
                }
                x if matches!(
                    x as i32,
                    ID_CTX_ON | ID_CTX_FILES | ID_CTX_FOLDERS | ID_CTX_FOLDER
                ) && code == BN_CLICKED =>
                {
                    update_ctx(hwnd);
                }
                x if x == ID_FOLDERS as usize && code == LBN_DBLCLK => edit_folder(hwnd),
                ID_EDIT_FILE => {
                    let path = super::app().cfg_path.clone();
                    if !path.exists() {
                        let _ = super::app().engine.config().save(&path);
                    }
                    let _ = std::process::Command::new("notepad.exe").arg(&path).spawn();
                }
                ID_EXT_TEST => test_service(hwnd),
                x if x == ID_MODE as usize && code == CBN_SELCHANGE => update_preset(hwnd),
                x if (x == ID_EXT_SERVICE as usize && code == CBN_SELCHANGE)
                    || (x == ID_EXT_ON as usize && code == BN_CLICKED) =>
                {
                    update_online(hwnd)
                }
                _ => {}
            }
            0
        }
        WM_NOTIFY => {
            // SAFETY: for WM_NOTIFY, lp points to the NMHDR of the sending control.
            let hdr = unsafe { &*(lp as *const NMHDR) };
            if hdr.idFrom == ID_TABS as usize && hdr.code == TCN_SELCHANGE {
                // SAFETY: plain query of the selected tab.
                let tab = unsafe { SendMessageW(ctl(hwnd, ID_TABS), TCM_GETCURSEL, 0, 0) };
                show_page(tab.max(0) as usize);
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
            PAGES.lock().unwrap_or_else(|e| e.into_inner()).clear();
            RULES.lock().unwrap_or_else(|e| e.into_inner()).clear();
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
