//! The hidden main window, tray icon and context menu.

use super::{
    App, WM_BALLOON, WM_EXIT, WM_RELOADED, WM_SETTINGS, WM_STATE, WM_TRAY, clipboard, icon,
    settings, win,
};
use crate::config::{FolderRule, parse_hotkey};
use crate::engine::Overrides;
use crate::queue::{Area, Hold};
use crate::storage::log;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicIsize, AtomicU32, Ordering};
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows_sys::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoTaskMemFree};
use windows_sys::Win32::System::DataExchange::{
    AddClipboardFormatListener, RemoveClipboardFormatListener,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::Controls::Dialogs::{
    GetOpenFileNameW, OFN_FILEMUSTEXIST, OFN_NOCHANGEDIR, OFN_PATHMUSTEXIST, OPENFILENAMEW,
};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{RegisterHotKey, UnregisterHotKey};
use windows_sys::Win32::UI::Shell::{
    BIF_NEWDIALOGSTYLE, BIF_RETURNONLYFSDIRS, BROWSEINFOW, NIF_ICON, NIF_INFO, NIF_MESSAGE,
    NIF_TIP, NIIF_INFO, NIM_ADD, NIM_DELETE, NIM_MODIFY, NOTIFYICONDATAW, SHBrowseForFolderW,
    SHGetPathFromIDListW, Shell_NotifyIconW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyIcon, DestroyMenu,
    DispatchMessageW, GetCursorPos, GetMessageW, HMENU, MF_DISABLED, MF_GRAYED, MF_POPUP,
    MF_SEPARATOR, MF_STRING, MSG, PostMessageW, PostQuitMessage, RegisterClassW,
    RegisterWindowMessageW, SetForegroundWindow, TPM_RIGHTBUTTON, TrackPopupMenu, TranslateMessage,
    WM_CLIPBOARDUPDATE, WM_COMMAND, WM_CONTEXTMENU, WM_DESTROY, WM_HOTKEY, WM_LBUTTONUP, WM_NULL,
    WM_POWERBROADCAST, WM_RBUTTONUP, WNDCLASSW, WS_OVERLAPPED,
};

/// Resumes everything that is paused.
const ID_RESUME: usize = 1001;
/// Pause items: `ID_PAUSE_BASE + 10 * scope + choice`, where scope 0 is everything and
/// 1..=3 are `Area::ALL` in order, and choice indexes `PAUSE_CHOICES`; choice 9 resumes that area.
const ID_PAUSE_BASE: usize = 1100;
const ID_PAUSE_LAST: usize = ID_PAUSE_BASE + 39;
const RESUME_CHOICE: usize = 9;
const PAUSE_CHOICES: [&str; 5] = [
    "For 1 minute",
    "For 5 minutes",
    "For 10 minutes",
    "Until MediaCompact restarts",
    "Until I resume",
];
const SCOPE_MENUS: [&str; 3] = [
    "Clipboard only",
    "Watched folders only",
    "Compress File and Folder only",
];
const ID_FILE: usize = 1002;
const ID_FOLDER: usize = 1003;
const ID_COPY_IMAGE: usize = 1004;
const ID_COPY_PATH: usize = 1005;
const ID_OPEN_OUT: usize = 1006;
const ID_STATS: usize = 1007;
const ID_SETTINGS: usize = 1008;
const ID_EXIT: usize = 1009;
const HOTKEY_ID: i32 = 1;
const MOD_NOREPEAT: u32 = 0x4000;
const PBT_APMRESUMEAUTOMATIC: usize = 0x12;

static ICON: AtomicIsize = AtomicIsize::new(0);
static TASKBAR_CREATED: AtomicU32 = AtomicU32::new(0);

fn nid(hwnd: HWND) -> NOTIFYICONDATAW {
    // SAFETY: NOTIFYICONDATAW is plain data; zero is a valid initial state.
    let mut d: NOTIFYICONDATAW = unsafe { std::mem::zeroed() };
    d.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
    d.hWnd = hwnd;
    d.uID = 1;
    d
}

fn set_tip(app: &App, d: &mut NOTIFYICONDATAW) {
    let tip = match app.pause_summary() {
        Some(p) => format!("MediaCompact: {p}"),
        None => "MediaCompact".into(),
    };
    win::fill_wide(&mut d.szTip, &tip);
}

/// The scope's areas: 0 is everything, 1..=3 one area each.
fn scope_areas(scope: usize) -> Vec<Area> {
    match scope {
        0 => Area::ALL.to_vec(),
        n => vec![Area::ALL[n - 1]],
    }
}

fn hold_for(choice: usize) -> Option<Hold> {
    let minutes =
        |m: u64| Hold::Until(std::time::Instant::now() + std::time::Duration::from_secs(m * 60));
    match choice {
        0 => Some(minutes(1)),
        1 => Some(minutes(5)),
        2 => Some(minutes(10)),
        3 => Some(Hold::Restart),
        4 => Some(Hold::Resume),
        _ => None,
    }
}

/// The Pause submenu: the five lengths for everything, then one submenu per area.
/// SAFETY (caller): standard menu construction; the returned menu is owned by its parent.
unsafe fn pause_menu(app: &App) -> HMENU {
    // SAFETY: as documented above.
    unsafe {
        let add = |menu: HMENU, flags: u32, id: usize, text: &str| {
            let w = win::wide(text);
            AppendMenuW(menu, flags, id, w.as_ptr());
        };
        let fill = |menu: HMENU, scope: usize| {
            for (choice, text) in PAUSE_CHOICES.iter().enumerate() {
                add(menu, MF_STRING, ID_PAUSE_BASE + 10 * scope + choice, text);
            }
        };
        let top = CreatePopupMenu();
        fill(top, 0);
        AppendMenuW(top, MF_SEPARATOR, 0, std::ptr::null());
        for (i, name) in SCOPE_MENUS.iter().enumerate() {
            let scope = i + 1;
            let sub = CreatePopupMenu();
            if app.queue.is_paused(Area::ALL[i]) {
                add(
                    sub,
                    MF_STRING,
                    ID_PAUSE_BASE + 10 * scope + RESUME_CHOICE,
                    "Resume",
                );
                AppendMenuW(sub, MF_SEPARATOR, 0, std::ptr::null());
            }
            fill(sub, scope);
            add(top, MF_POPUP, sub as usize, name);
        }
        top
    }
}

fn add_icon(app: &App) {
    let mut d = nid(app.hwnd());
    d.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP;
    d.uCallbackMessage = WM_TRAY;
    d.hIcon = ICON.load(Ordering::Relaxed) as _;
    set_tip(app, &mut d);
    // SAFETY: valid NOTIFYICONDATAW for our window.
    unsafe { Shell_NotifyIconW(NIM_ADD, &d) };
}

fn update_tip(app: &App) {
    let mut d = nid(app.hwnd());
    d.uFlags = NIF_TIP;
    set_tip(app, &mut d);
    // SAFETY: as above.
    unsafe { Shell_NotifyIconW(NIM_MODIFY, &d) };
}

fn balloon(app: &App, title: &str, text: &str) {
    let mut d = nid(app.hwnd());
    d.uFlags = NIF_INFO;
    d.dwInfoFlags = NIIF_INFO;
    win::fill_wide(&mut d.szInfoTitle, title);
    win::fill_wide(&mut d.szInfo, text);
    // SAFETY: as above.
    unsafe { Shell_NotifyIconW(NIM_MODIFY, &d) };
}

fn register_hotkey(app: &App) {
    let hwnd = app.hwnd();
    // SAFETY: unregistering a hotkey that may not exist is harmless.
    unsafe { UnregisterHotKey(hwnd, HOTKEY_ID) };
    let spec = app.engine.config().hotkeys.copy_latest.clone();
    if spec.is_empty() {
        return;
    }
    let Ok((mods, vk)) = parse_hotkey(&spec) else {
        return;
    };
    // SAFETY: plain registration on our own window.
    if unsafe { RegisterHotKey(hwnd, HOTKEY_ID, mods | MOD_NOREPEAT, vk) } == 0 {
        log::warn(&format!("hotkey {spec} is already used by another program"));
        app.notify(
            "MediaCompact",
            &format!("Hotkey {spec} is in use by another program."),
        );
    }
}

fn show_menu(app: &Arc<App>) {
    let st = app.engine.status(app.queue.stats(), app.watched_count());
    // SAFETY: standard popup-menu construction; the menu is destroyed before returning.
    unsafe {
        let menu = CreatePopupMenu();
        let item = |flags: u32, id: usize, text: &str| {
            let w = win::wide(text);
            AppendMenuW(menu, flags, id, w.as_ptr());
        };
        item(
            MF_STRING | MF_GRAYED | MF_DISABLED,
            0,
            &format!("Status: {}", app.status_line()),
        );
        if let Some(e) = &st.last_error {
            let short: String = e.chars().take(80).collect();
            item(
                MF_STRING | MF_GRAYED | MF_DISABLED,
                0,
                &format!("Last problem: {short}"),
            );
        }
        let q = &st.queue;
        if q.paused_clipboard || q.paused_folders || q.paused_batches {
            item(MF_STRING, ID_RESUME, "Resume");
        }
        item(MF_POPUP, pause_menu(app) as usize, "Pause");
        AppendMenuW(menu, MF_SEPARATOR, 0, std::ptr::null());
        item(MF_STRING, ID_FILE, "Compress File...");
        item(MF_STRING, ID_FOLDER, "Compress Folder...");
        item(MF_STRING, ID_COPY_IMAGE, "Copy Latest Optimized Image");
        item(MF_STRING, ID_COPY_PATH, "Copy Latest File Path");
        item(MF_STRING, ID_OPEN_OUT, "Open Output Folder");
        AppendMenuW(menu, MF_SEPARATOR, 0, std::ptr::null());
        item(MF_STRING, ID_STATS, "Statistics...");
        item(MF_STRING, ID_SETTINGS, "Settings...");
        item(MF_STRING, ID_EXIT, "Exit");

        let mut pt = POINT { x: 0, y: 0 };
        GetCursorPos(&mut pt);
        SetForegroundWindow(app.hwnd()); // required so the menu closes when clicking elsewhere
        TrackPopupMenu(
            menu,
            TPM_RIGHTBUTTON,
            pt.x,
            pt.y,
            0,
            app.hwnd(),
            std::ptr::null(),
        );
        PostMessageW(app.hwnd(), WM_NULL, 0, 0);
        DestroyMenu(menu);
    }
}

fn pick_file(owner: HWND) -> Option<PathBuf> {
    let filter: Vec<u16> = "Images\0*.png;*.bmp;*.jpg;*.jpeg;*.webp\0All files\0*.*\0\0"
        .encode_utf16()
        .collect();
    let mut file = vec![0u16; 1024];
    // SAFETY: OPENFILENAMEW is plain data; buffers outlive the modal call.
    unsafe {
        let mut ofn: OPENFILENAMEW = std::mem::zeroed();
        ofn.lStructSize = std::mem::size_of::<OPENFILENAMEW>() as u32;
        ofn.hwndOwner = owner;
        ofn.lpstrFilter = filter.as_ptr();
        ofn.lpstrFile = file.as_mut_ptr();
        ofn.nMaxFile = file.len() as u32;
        ofn.Flags = OFN_FILEMUSTEXIST | OFN_PATHMUSTEXIST | OFN_NOCHANGEDIR;
        (GetOpenFileNameW(&mut ofn) != 0).then(|| PathBuf::from(win::from_wide_buf(&file)))
    }
}

pub fn pick_folder(owner: HWND, title: &str) -> Option<PathBuf> {
    let t = win::wide(title);
    let mut name = vec![0u16; 260];
    // SAFETY: BROWSEINFOW is plain data; the returned PIDL is freed with CoTaskMemFree.
    unsafe {
        let mut bi: BROWSEINFOW = std::mem::zeroed();
        bi.hwndOwner = owner;
        bi.pszDisplayName = name.as_mut_ptr();
        bi.lpszTitle = t.as_ptr();
        bi.ulFlags = BIF_RETURNONLYFSDIRS | BIF_NEWDIALOGSTYLE;
        let pidl = SHBrowseForFolderW(&bi);
        if pidl.is_null() {
            return None;
        }
        let mut path = vec![0u16; 1024];
        let ok = SHGetPathFromIDListW(pidl, path.as_mut_ptr()) != 0;
        CoTaskMemFree(pidl.cast());
        ok.then(|| PathBuf::from(win::from_wide_buf(&path)))
    }
}

fn copy_latest(app: &Arc<App>, as_path: bool) {
    let none = std::ptr::null_mut();
    let Some(latest) = app.engine.latest_output() else {
        win::info(none, "There is no optimized image yet.", "MediaCompact");
        return;
    };
    let result = if as_path {
        clipboard::put_text(app, &latest.display().to_string())
    } else {
        clipboard::put_file(app, &latest)
    };
    if let Err(e) = result {
        win::message_box(
            none,
            &format!("Could not use the clipboard: {e}"),
            "MediaCompact",
            win::MB_ICONWARNING,
        );
    }
}

fn statistics(app: &Arc<App>) {
    let s = app.engine.status(app.queue.stats(), app.watched_count());
    let cfg = app.engine.config();
    let st = &s.stats;
    let mut t = format!(
        "State: {}\n\nProcessed: {} compressed, {} skipped, {} errors, {} deferred\n\n",
        app.status_line(),
        st.compressed,
        st.skipped,
        st.errors,
        st.deferred
    );
    t += &format!(
        "Originals that were compressed: {}\nOptimized copies created: {}\nTransfer size saved: {}  (upload size; not freed disk space)\n\n",
        win::human(st.original_bytes),
        win::human(st.output_bytes),
        win::human(st.transfer_saved())
    );
    t += &format!(
        "Extra disk used by permanent copies: {} of {} budget\nClipboard cache: {} of {} limit\n\n",
        win::human(s.permanent_output_bytes),
        win::human(u64::from(cfg.storage.permanent_output_budget_mb) * 1024 * 1024),
        win::human(s.cache_bytes),
        win::human(u64::from(cfg.clipboard.cache_mb) * 1024 * 1024)
    );
    t += &format!(
        "Queue: {} waiting, peak {}, {} events dropped, {} merged\nMemory in use: {} MB\n",
        s.queue.queued,
        s.queue.peak,
        s.queue.dropped,
        s.queue.coalesced,
        s.working_set_mb.unwrap_or(0)
    );
    if cfg.external.enabled {
        t += &format!(
            "\nOnline service: {} uploads this month (limit {})\n",
            s.external_used,
            if cfg.external.monthly_limit == 0 {
                "none".into()
            } else {
                cfg.external.monthly_limit.to_string()
            }
        );
    }
    if let Some(e) = &s.last_error {
        t += &format!("\nLast problem: {e}\n");
    }
    let recent = app.engine.recent_entries(5);
    if !recent.is_empty() {
        t += "\nRecent:\n";
        for e in recent {
            let name = Path::new(&e.src)
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            t += &format!(
                "  {name}: {}\n",
                if e.status == "compressed" {
                    format!("{} -> {}", win::human(e.orig), win::human(e.size))
                } else {
                    e.reason.unwrap_or(e.status)
                }
            );
        }
    }
    win::info(app.hwnd(), &t, "MediaCompact statistics");
}

/// Tells the user that a new Compress File or Folder will wait for the pause to end.
fn batches_paused_note(app: &App) {
    if let Some(hold) = app.queue.hold(Area::Batches) {
        win::info(
            app.hwnd(),
            &format!(
                "Compress File and Folder is paused {}. These pictures will be compressed when the pause ends.",
                super::hold_text(hold)
            ),
            "MediaCompact",
        );
    }
}

fn on_command(app: &Arc<App>, id: usize) {
    let hwnd = app.hwnd();
    match id {
        ID_RESUME => app.resume(&Area::ALL),
        ID_PAUSE_BASE..=ID_PAUSE_LAST => {
            let (scope, choice) = ((id - ID_PAUSE_BASE) / 10, (id - ID_PAUSE_BASE) % 10);
            if scope <= SCOPE_MENUS.len() {
                if choice == RESUME_CHOICE {
                    app.resume(&scope_areas(scope));
                } else if let Some(hold) = hold_for(choice) {
                    app.pause(&scope_areas(scope), hold);
                }
            }
        }
        ID_FILE => {
            if let Some(p) = pick_file(hwnd) {
                batches_paused_note(app);
                app.spawn_manual(vec![p], Overrides::default(), true);
            }
        }
        ID_FOLDER => {
            if let Some(dir) = pick_folder(hwnd, "Choose a folder to optimize") {
                let recursive = win::ask(hwnd, "Include subfolders?", "Compress folder");
                let rule = FolderRule {
                    recursive,
                    ..FolderRule::new(dir.display().to_string())
                };
                let mut files = Vec::new();
                crate::engine::scan(&rule, &dir, &mut files);
                files.sort();
                if files.is_empty() {
                    win::info(hwnd, "No supported images found.", "MediaCompact");
                } else {
                    batches_paused_note(app);
                    app.spawn_manual(files, Overrides::default(), true);
                }
            }
        }
        ID_COPY_IMAGE => copy_latest(app, false),
        ID_COPY_PATH => copy_latest(app, true),
        ID_OPEN_OUT => match app
            .engine
            .latest_output()
            .and_then(|p| p.parent().map(Path::to_path_buf))
        {
            Some(dir) => win::shell_open(&dir),
            None => win::info(hwnd, "There is no optimized image yet.", "MediaCompact"),
        },
        ID_STATS => statistics(app),
        ID_SETTINGS => settings::open(app),
        ID_EXIT => unsafe { PostQuitMessage(0) },
        _ => {}
    }
}

unsafe extern "system" fn wnd_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let Some(app) = super::APP.get() else {
        // SAFETY: default handling before the app exists.
        return unsafe { DefWindowProcW(hwnd, msg, wp, lp) };
    };
    match msg {
        WM_TRAY => {
            let ev = (lp & 0xFFFF) as u32;
            if ev == WM_RBUTTONUP || ev == WM_LBUTTONUP || ev == WM_CONTEXTMENU {
                show_menu(app);
            }
            0
        }
        WM_COMMAND => {
            on_command(app, wp & 0xFFFF);
            0
        }
        WM_CLIPBOARDUPDATE => {
            clipboard::on_update(app);
            0
        }
        WM_HOTKEY => {
            copy_latest(app, false);
            0
        }
        WM_SETTINGS => {
            settings::open(app);
            0
        }
        WM_RELOADED => {
            register_hotkey(app);
            update_tip(app);
            0
        }
        WM_STATE => {
            update_tip(app);
            0
        }
        WM_BALLOON => {
            if let Some((t, x)) = app.take_balloon() {
                balloon(app, &t, &x);
            }
            0
        }
        WM_EXIT => {
            // SAFETY: ends the message loop.
            unsafe { PostQuitMessage(0) };
            0
        }
        WM_POWERBROADCAST if wp == PBT_APMRESUMEAUTOMATIC => {
            // After sleep the watchers may have missed events and Explorer may have restarted.
            app.reconcile_all();
            add_icon(app);
            1
        }
        WM_DESTROY => {
            // SAFETY: ends the message loop.
            unsafe { PostQuitMessage(0) };
            0
        }
        m if m == TASKBAR_CREATED.load(Ordering::Relaxed) && m != 0 => {
            add_icon(app); // Explorer restarted: put the icon back
            0
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wp, lp) },
    }
}

pub fn run(app: &Arc<App>) -> i32 {
    // SAFETY: standard window-class registration and message loop on the UI thread.
    unsafe {
        CoInitializeEx(std::ptr::null(), COINIT_APARTMENTTHREADED as u32);
        let hinst = GetModuleHandleW(std::ptr::null());
        let class = win::wide("MediaCompactMain");
        let wc = WNDCLASSW {
            style: 0,
            lpfnWndProc: Some(wnd_proc),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: hinst,
            hIcon: std::ptr::null_mut(),
            hCursor: std::ptr::null_mut(),
            hbrBackground: std::ptr::null_mut(),
            lpszMenuName: std::ptr::null(),
            lpszClassName: class.as_ptr(),
        };
        RegisterClassW(&wc);
        let title = win::wide("MediaCompact");
        let hwnd = CreateWindowExW(
            0,
            class.as_ptr(),
            title.as_ptr(),
            WS_OVERLAPPED,
            0,
            0,
            0,
            0,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            hinst,
            std::ptr::null(),
        );
        if hwnd.is_null() {
            log::warn("cannot create the main window");
            return 1;
        }
        app.hwnd_store(hwnd);
        TASKBAR_CREATED.store(
            RegisterWindowMessageW(win::wide("TaskbarCreated").as_ptr()),
            Ordering::Relaxed,
        );
        ICON.store(icon::create() as isize, Ordering::Relaxed);
        add_icon(app);
        if AddClipboardFormatListener(hwnd) == 0 {
            log::warn("clipboard listener not registered");
        }
        super::start_background(app);
        register_hotkey(app);

        let mut msg: MSG = std::mem::zeroed();
        while GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {
            if !settings::pre_translate(&msg) {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }

        let d = nid(hwnd);
        Shell_NotifyIconW(NIM_DELETE, &d);
        RemoveClipboardFormatListener(hwnd);
        UnregisterHotKey(hwnd, HOTKEY_ID);
        DestroyIcon(ICON.load(Ordering::Relaxed) as _);
    }
    0
}
