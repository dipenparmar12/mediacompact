//! The hidden main window, tray icon and context menu.

use super::{
    App, TrayState, WM_BALLOON, WM_CONTEXT_OPTIONS, WM_EXIT, WM_RELOADED, WM_SETTINGS, WM_STATE,
    WM_TRAY, clipboard, compress_ui, context_ui, icon, picker, preview, progress_ui, settings,
    toast, win,
};
use crate::config::parse_hotkey;
use crate::queue::{Area, Hold};
use crate::storage::log;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicIsize, AtomicU32, Ordering};
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows_sys::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx};
use windows_sys::Win32::System::DataExchange::{
    AddClipboardFormatListener, RemoveClipboardFormatListener,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{RegisterHotKey, UnregisterHotKey};
use windows_sys::Win32::UI::Shell::{
    NIF_ICON, NIF_INFO, NIF_MESSAGE, NIF_TIP, NIIF_INFO, NIM_ADD, NIM_DELETE, NIM_MODIFY,
    NOTIFYICONDATAW, Shell_NotifyIconW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyIcon, DestroyMenu,
    DispatchMessageW, GetCursorPos, GetMessageW, HMENU, MF_DISABLED, MF_GRAYED, MF_POPUP,
    MF_SEPARATOR, MF_STRING, MSG, PostMessageW, PostQuitMessage, RegisterClassW,
    RegisterWindowMessageW, SetForegroundWindow, SetMenuDefaultItem, TPM_RETURNCMD,
    TPM_RIGHTBUTTON, TrackPopupMenu, TranslateMessage, WM_CLIPBOARDUPDATE, WM_COMMAND,
    WM_CONTEXTMENU, WM_DESTROY, WM_HOTKEY, WM_LBUTTONUP, WM_NULL, WM_POWERBROADCAST, WM_RBUTTONUP,
    WNDCLASSW, WS_OVERLAPPED,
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
    "Compress Files and Folders only",
];
const ID_FILE: usize = 1002;
const ID_FOLDER: usize = 1003;
const ID_COPY_IMAGE: usize = 1004;
const ID_COPY_PATH: usize = 1005;
const ID_OPEN_OUT: usize = 1006;
const ID_STATS: usize = 1007;
const ID_SETTINGS: usize = 1008;
const ID_EXIT: usize = 1009;
const ID_PROGRESS: usize = 1010;
/// Recent results: `ID_RECENT_BASE + i` shows the i-th newest in its folder.
const ID_RECENT_BASE: usize = 1200;
const RECENT_COUNT: usize = 5;
/// Watched folders: `ID_WATCHED_BASE + i` stops watching the i-th one (after a yes).
const ID_WATCHED_BASE: usize = 1300;
const WATCHED_MAX: usize = 40;
const ID_WATCHED_END: usize = ID_WATCHED_BASE + WATCHED_MAX;
const ID_WATCH_ADD: usize = 1011;
const ID_WATCH_MANAGE: usize = 1012;
const ID_STOP_ALL: usize = 1013;
const HOTKEY_ID: i32 = 1;
const MOD_NOREPEAT: u32 = 0x4000;
const PBT_APMRESUMEAUTOMATIC: usize = 0x12;

/// One icon per tray state, made on first use and kept until exit.
static ICONS: [AtomicIsize; 5] = [const { AtomicIsize::new(0) }; 5];
/// The state the tray icon shows now (index into `ICONS`).
static SHOWN: AtomicIsize = AtomicIsize::new(-1);

fn state_index(s: TrayState) -> usize {
    match s {
        TrayState::Idle => 0,
        TrayState::Working => 1,
        TrayState::Paused => 2,
        TrayState::Waiting => 3,
        TrayState::Attention => 4,
    }
}

pub(super) fn icon_for(s: TrayState) -> isize {
    let slot = &ICONS[state_index(s)];
    let mut h = slot.load(Ordering::Relaxed);
    if h == 0 {
        h = icon::create(s) as isize;
        slot.store(h, Ordering::Relaxed);
    }
    h
}
static TASKBAR_CREATED: AtomicU32 = AtomicU32::new(0);

fn nid(hwnd: HWND) -> NOTIFYICONDATAW {
    // SAFETY: NOTIFYICONDATAW is plain data; zero is a valid initial state.
    let mut d: NOTIFYICONDATAW = unsafe { std::mem::zeroed() };
    d.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
    d.hWnd = hwnd;
    d.uID = 1;
    d
}

/// Tooltip: the app name and the status line (the same words as the menu), so hovering is
/// enough to know whether it is working, paused or waiting.
fn set_tip(app: &App, d: &mut NOTIFYICONDATAW) {
    let mut tip = format!("MediaCompact\n{}", app.status_line());
    if app.tray_state() == TrayState::Attention {
        tip += "\nSome pictures could not be compressed: click to see why";
    }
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
pub(super) unsafe fn pause_menu(app: &App) -> HMENU {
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
    let state = app.tray_state();
    SHOWN.store(state_index(state) as isize, Ordering::Relaxed);
    d.hIcon = icon_for(state) as _;
    set_tip(app, &mut d);
    // SAFETY: valid NOTIFYICONDATAW for our window.
    unsafe { Shell_NotifyIconW(NIM_ADD, &d) };
}

/// Refreshes the tooltip, and the icon when the state changed.
fn update_tip(app: &App) {
    let mut d = nid(app.hwnd());
    d.uFlags = NIF_TIP;
    let state = app.tray_state();
    if SHOWN.swap(state_index(state) as isize, Ordering::Relaxed) != state_index(state) as isize {
        d.uFlags |= NIF_ICON;
        d.hIcon = icon_for(state) as _;
    }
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
        item(MF_STRING | MF_GRAYED | MF_DISABLED, 0, &app.status_line());
        if let Some(e) = &st.last_error {
            let short: String = e.chars().take(80).collect();
            item(
                MF_STRING | MF_GRAYED | MF_DISABLED,
                0,
                &format!("Last problem: {short}"),
            );
        }
        item(MF_STRING, ID_PROGRESS, "Show progress...");
        SetMenuDefaultItem(menu, ID_PROGRESS as u32, 0); // bold: also what a left click opens
        item(MF_POPUP, recent_menu(app) as usize, "Recent");
        let q = &st.queue;
        if q.paused_clipboard || q.paused_folders || q.paused_batches {
            item(MF_STRING, ID_RESUME, "Resume");
        }
        item(MF_POPUP, pause_menu(app) as usize, "Pause");
        // Stopping must not depend on the progress window being open.
        let busy = q.queued + q.in_flight > 0;
        item(
            if busy {
                MF_STRING
            } else {
                MF_STRING | MF_GRAYED | MF_DISABLED
            },
            ID_STOP_ALL,
            "Stop all compression...",
        );
        AppendMenuW(menu, MF_SEPARATOR, 0, std::ptr::null());
        item(MF_STRING, ID_FILE, "Compress Files...");
        item(MF_STRING, ID_FOLDER, "Compress Folders...");
        item(MF_POPUP, watched_menu(app) as usize, "Watched Folders");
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
pub(super) fn batches_paused_note(app: &App) {
    if let Some(hold) = app.queue.hold(Area::Batches) {
        win::info(
            app.hwnd(),
            &format!(
                "Compressing files and folders is paused {}. These pictures will be compressed when the pause ends.",
                super::hold_text(hold)
            ),
            "MediaCompact",
        );
    }
}

/// Handles the Pause menu's commands (from the tray or the progress window). Returns whether
/// `id` was one of them.
pub(super) fn pause_command(app: &Arc<App>, id: usize) -> bool {
    match id {
        ID_RESUME => app.resume(&Area::ALL),
        ID_PAUSE_BASE..=ID_PAUSE_LAST => {
            let (scope, choice) = ((id - ID_PAUSE_BASE) / 10, (id - ID_PAUSE_BASE) % 10);
            if scope > SCOPE_MENUS.len() {
                return false;
            }
            if choice == RESUME_CHOICE {
                app.resume(&scope_areas(scope));
            } else if let Some(hold) = hold_for(choice) {
                app.pause(&scope_areas(scope), hold);
            } else {
                return false;
            }
        }
        _ => return false,
    }
    true
}

/// The newest results, from the history (so they survive a restart): menu text and the file
/// to show (the optimized copy when there is one, otherwise the picture itself).
fn recent_items(app: &App) -> Vec<(String, PathBuf)> {
    app.engine
        .recent_entries(RECENT_COUNT)
        .into_iter()
        .map(|e| {
            let src = PathBuf::from(&e.src);
            let name = src
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| e.src.clone());
            let what = match e.status.as_str() {
                "compressed" if e.orig > 0 => format!(
                    "{} -> {} ({:.0}% smaller)",
                    win::human(e.orig),
                    win::human(e.size),
                    100.0 - e.size as f64 * 100.0 / e.orig as f64
                ),
                "compressed" => "made smaller".into(),
                "error" => "could not be compressed".into(),
                _ => "not changed".into(),
            };
            let show = e
                .out
                .as_ref()
                .map(PathBuf::from)
                .filter(|o| o.exists())
                .unwrap_or(src);
            // Menu text: a tab right-aligns the result; "&" would become a shortcut underline.
            (format!("{}\t{what}", name.replace('&', "&&")), show)
        })
        .collect()
}

/// The Watched Folders submenu: each watched folder (click to stop watching it), and the ways
/// to add one or change their settings.
unsafe fn watched_menu(app: &App) -> HMENU {
    // SAFETY: standard menu construction; the parent menu owns and destroys it.
    unsafe {
        let menu = CreatePopupMenu();
        let add = |flags: u32, id: usize, text: &str| {
            let w = win::wide(text.replace('&', "&&"));
            AppendMenuW(menu, flags, id, w.as_ptr());
        };
        let cfg = app.engine.config();
        if cfg.folders.is_empty() {
            add(MF_STRING | MF_GRAYED | MF_DISABLED, 0, "No folders watched");
        } else {
            add(
                MF_STRING | MF_GRAYED | MF_DISABLED,
                0,
                "Click a folder to stop watching it:",
            );
        }
        for (i, r) in cfg.folders.iter().take(WATCHED_MAX).enumerate() {
            let label = if r.enabled {
                r.path.clone()
            } else {
                format!("{} (turned off)", r.path)
            };
            add(MF_STRING, ID_WATCHED_BASE + i, &label);
        }
        AppendMenuW(menu, MF_SEPARATOR, 0, std::ptr::null());
        add(MF_STRING, ID_WATCH_ADD, "Watch a Folder...");
        add(MF_STRING, ID_WATCH_MANAGE, "Folder Settings...");
        menu
    }
}

/// Shows the Watched Folders menu at a screen point (used by the progress window's quick
/// access button). The chosen command runs the same way as from the tray menu.
pub(super) fn show_watched_at(app: &Arc<App>, hwnd: HWND, x: i32, y: i32) {
    // SAFETY: standard popup-menu handling for our own window; the menu is destroyed here.
    unsafe {
        let menu = watched_menu(app);
        SetForegroundWindow(hwnd);
        let id = TrackPopupMenu(
            menu,
            TPM_RIGHTBUTTON | TPM_RETURNCMD,
            x,
            y,
            0,
            hwnd,
            std::ptr::null(),
        );
        PostMessageW(hwnd, WM_NULL, 0, 0);
        DestroyMenu(menu);
        if id > 0 {
            on_command(app, id as usize);
        }
    }
}

/// Adds or removes a watched folder and saves the settings file at once.
fn change_watched(app: &Arc<App>, change: impl FnOnce(&mut Vec<crate::config::FolderRule>)) {
    let mut cfg = (*app.engine.config()).clone();
    change(&mut cfg.folders);
    match cfg.validate().and_then(|()| cfg.save(&app.cfg_path)) {
        Ok(()) => app.apply_config(cfg),
        Err(e) => {
            win::message_box(
                app.hwnd(),
                &format!("The watched folders could not be changed:\n\n{e}"),
                "MediaCompact",
                win::MB_ICONWARNING,
            );
        }
    }
}

/// The Recent submenu: the last few results, and the way to see all of them.
unsafe fn recent_menu(app: &App) -> HMENU {
    // SAFETY: standard menu construction; the parent menu owns and destroys it.
    unsafe {
        let menu = CreatePopupMenu();
        let add = |flags: u32, id: usize, text: &str| {
            let w = win::wide(text);
            AppendMenuW(menu, flags, id, w.as_ptr());
        };
        let recent = recent_items(app);
        if recent.is_empty() {
            add(
                MF_STRING | MF_GRAYED | MF_DISABLED,
                0,
                "Nothing compressed yet",
            );
        }
        for (i, (text, _)) in recent.iter().enumerate() {
            add(MF_STRING, ID_RECENT_BASE + i, text);
        }
        AppendMenuW(menu, MF_SEPARATOR, 0, std::ptr::null());
        add(MF_STRING, ID_PROGRESS, "Show all in the progress window");
        add(MF_STRING, ID_OPEN_OUT, "Open output folder");
        menu
    }
}

fn on_command(app: &Arc<App>, id: usize) {
    let hwnd = app.hwnd();
    match id {
        ID_RESUME | ID_PAUSE_BASE..=ID_PAUSE_LAST => {
            pause_command(app, id);
        }
        ID_PROGRESS => progress_ui::open(app),
        ID_STOP_ALL => {
            let text = "Stop all compression now?\n\nThe pictures being compressed are stopped and the waiting ones are removed from the list. Pictures already compressed are kept, and watched folders and the clipboard keep working.\n\nTo stop for a while instead, use Pause.";
            if win::ask(hwnd, text, "Stop all") {
                app.stop_all();
            }
        }
        x if (ID_RECENT_BASE..ID_RECENT_BASE + RECENT_COUNT).contains(&x) => {
            let recent = recent_items(app);
            if let Some((_, path)) = recent.get(x - ID_RECENT_BASE) {
                win::show_in_folder(path);
            }
        }
        ID_FILE => {
            let files = picker::pick(hwnd, picker::Purpose::CompressFiles, None);
            if !files.is_empty() {
                batches_paused_note(app);
                app.start_batch_asking(files, true);
            }
        }
        ID_FOLDER => compress_ui::open(app, Vec::new()),
        // While Settings is open its own list is the one being edited: changes go there.
        ID_WATCH_ADD | ID_WATCH_MANAGE | ID_WATCHED_BASE..ID_WATCHED_END if settings::is_open() => {
            settings::open_folders(app)
        }
        ID_WATCH_MANAGE => settings::open_folders(app),
        ID_WATCH_ADD => {
            if let Some(dir) = picker::folder(hwnd, picker::Purpose::WatchFolder, None) {
                let path = dir.display().to_string();
                change_watched(app, |folders| {
                    if !folders.iter().any(|f| f.path.eq_ignore_ascii_case(&path)) {
                        folders.push(crate::config::FolderRule::new(path));
                    }
                });
            }
        }
        ID_WATCHED_BASE..ID_WATCHED_END => {
            let Some(path) = app
                .engine
                .config()
                .folders
                .get(id - ID_WATCHED_BASE)
                .map(|r| r.path.clone())
            else {
                return;
            };
            if win::ask(
                hwnd,
                &format!(
                    "Stop watching this folder?\n\n{path}\n\nIts pictures and the copies already made stay as they are."
                ),
                "Watched Folders",
            ) {
                change_watched(app, |folders| folders.retain(|f| f.path != path));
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
            // Left click opens the progress window, right click the menu (like sync tools).
            if ev == WM_LBUTTONUP {
                progress_ui::open(app);
            } else if ev == WM_RBUTTONUP || ev == WM_CONTEXTMENU {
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
        WM_CONTEXT_OPTIONS => {
            if let Some(paths) = app.take_pending_context() {
                context_ui::open(app, paths);
            }
            0
        }
        WM_RELOADED => {
            register_hotkey(app);
            update_tip(app);
            0
        }
        WM_STATE => {
            update_tip(app);
            progress_ui::refresh_if_open();
            0
        }
        WM_BALLOON => {
            if let Some(notice) = app.take_balloon() {
                let as_toast = notice.toast.as_ref().is_some_and(|t| {
                    toast::show(t, &app.engine.data_dir)
                        .inspect_err(|e| {
                            log::warn(&format!("toast not shown, using a balloon: {e}"))
                        })
                        .is_ok()
                });
                if !as_toast {
                    balloon(app, &notice.title, &notice.text);
                }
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
        add_icon(app);
        if AddClipboardFormatListener(hwnd) == 0 {
            log::warn("clipboard listener not registered");
        }
        super::start_background(app);
        register_hotkey(app);

        let mut msg: MSG = std::mem::zeroed();
        while GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {
            if !settings::pre_translate(&msg)
                && !progress_ui::pre_translate(&msg)
                && !compress_ui::pre_translate(&msg)
                && !preview::pre_translate(&msg)
                && !context_ui::pre_translate(&msg)
            {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }

        let d = nid(hwnd);
        Shell_NotifyIconW(NIM_DELETE, &d);
        RemoveClipboardFormatListener(hwnd);
        UnregisterHotKey(hwnd, HOTKEY_ID);
        for slot in &ICONS {
            let h = slot.swap(0, Ordering::Relaxed);
            if h != 0 {
                DestroyIcon(h as _);
            }
        }
    }
    0
}
