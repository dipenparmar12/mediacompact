//! Small helpers shared by the settings window and the folder dialog: DPI scaling, the message
//! font, and a builder that lays controls out on a 96-dpi grid and tags each with its tab page.
// Window handles are opaque values: passing one around is not a raw-pointer dereference.
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use super::win;
use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::Graphics::Gdi::{CreateFontIndirectW, HFONT};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::HiDpi::SystemParametersInfoForDpi;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::EnableWindow;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    BS_AUTOCHECKBOX, BS_PUSHBUTTON, CBS_DROPDOWNLIST, CreateWindowExW, ES_AUTOHSCROLL, ES_NUMBER,
    GetDlgItem, GetWindowTextW, NONCLIENTMETRICSW, SPI_GETNONCLIENTMETRICS, SW_HIDE, SW_SHOW,
    SendMessageW, SetWindowTextW, ShowWindow, WM_SETFONT, WS_BORDER, WS_CHILD, WS_EX_CLIENTEDGE,
    WS_TABSTOP, WS_VISIBLE, WS_VSCROLL,
};

pub const CB_ADDSTRING: u32 = 0x143;
pub const CB_GETCURSEL: u32 = 0x147;
pub const CB_SETCURSEL: u32 = 0x14E;
pub const BM_GETCHECK: u32 = 0xF0;
pub const BM_SETCHECK: u32 = 0xF1;
pub const ES_PASSWORD: u32 = 0x20;

pub fn px(v: i32, dpi: u32) -> i32 {
    v * dpi as i32 / 96
}

pub fn message_font(dpi: u32) -> HFONT {
    // SAFETY: standard metrics query; the caller deletes the font.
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

/// The message font, a third larger and semibold: for a window's one-line headline.
pub fn headline_font(dpi: u32) -> HFONT {
    // SAFETY: standard metrics query; the caller deletes the font.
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
        let mut lf = m.lfMessageFont;
        lf.lfHeight = lf.lfHeight * 4 / 3;
        lf.lfWeight = 600;
        CreateFontIndirectW(&lf)
    }
}

/// Lays out controls in logical pixels. Controls on a page other than the first start hidden;
/// `made` records (window, page) so the tab control can show and hide whole pages.
pub struct Builder {
    pub parent: HWND,
    pub font: HFONT,
    pub dpi: u32,
    pub y: i32,
    pub page: usize,
    pub made: Vec<(isize, usize)>,
}

impl Builder {
    pub fn new(parent: HWND, font: HFONT, dpi: u32) -> Self {
        Self {
            parent,
            font,
            dpi,
            y: 0,
            page: 0,
            made: Vec::new(),
        }
    }

    pub fn child(
        &mut self,
        class: &str,
        text: &str,
        style: u32,
        ex: u32,
        (x, y, w, h): (i32, i32, i32, i32),
        id: i32,
    ) -> HWND {
        let (c, t) = (win::wide(class), win::wide(text));
        let d = self.dpi;
        let visible = if self.page == 0 { WS_VISIBLE } else { 0 };
        // SAFETY: child control creation with NUL-terminated strings.
        let h = unsafe {
            let hinst = GetModuleHandleW(std::ptr::null());
            let h = CreateWindowExW(
                ex,
                c.as_ptr(),
                t.as_ptr(),
                WS_CHILD | visible | style,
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
        };
        self.made.push((h as isize, self.page));
        h
    }

    pub fn label_at(&mut self, x: i32, w: i32, text: &str) -> HWND {
        let y = self.y + 3;
        self.child("STATIC", text, 0, 0, (x, y, w, 18), -1)
    }

    /// A multi-line explanation.
    pub fn note(&mut self, x: i32, w: i32, h: i32, text: &str, id: i32) -> HWND {
        let y = self.y;
        self.child("STATIC", text, 0, 0, (x, y, w, h), id)
    }

    pub fn combo(&mut self, x: i32, w: i32, id: i32, items: &[&str], sel: usize) -> HWND {
        let y = self.y;
        let h = self.child(
            "COMBOBOX",
            "",
            CBS_DROPDOWNLIST as u32 | WS_TABSTOP | WS_VSCROLL,
            0,
            (x, y, w, 200),
            id,
        );
        for it in items {
            let w = win::wide(it);
            // SAFETY: CB_ADDSTRING copies the string.
            unsafe { SendMessageW(h, CB_ADDSTRING, 0, w.as_ptr() as isize) };
        }
        // SAFETY: selecting an existing item.
        unsafe { SendMessageW(h, CB_SETCURSEL, sel, 0) };
        h
    }

    pub fn check(&mut self, x: i32, w: i32, label: &str, id: i32, on: bool) -> HWND {
        let y = self.y;
        let h = self.child(
            "BUTTON",
            label,
            BS_AUTOCHECKBOX as u32 | WS_TABSTOP,
            0,
            (x, y, w, 20),
            id,
        );
        // SAFETY: sets the check state.
        unsafe { SendMessageW(h, BM_SETCHECK, usize::from(on), 0) };
        h
    }

    pub fn edit(&mut self, x: i32, w: i32, text: &str, id: i32, numeric: bool, extra: u32) -> HWND {
        let y = self.y;
        let style = if numeric {
            (ES_NUMBER | ES_AUTOHSCROLL) as u32
        } else {
            ES_AUTOHSCROLL as u32
        };
        self.child(
            "EDIT",
            text,
            style | extra | WS_TABSTOP | WS_BORDER,
            WS_EX_CLIENTEDGE,
            (x, y, w, 22),
            id,
        )
    }

    pub fn button(&mut self, x: i32, w: i32, text: &str, id: usize, default: bool) -> HWND {
        let y = self.y;
        let style = if default {
            windows_sys::Win32::UI::WindowsAndMessaging::BS_DEFPUSHBUTTON
        } else {
            BS_PUSHBUTTON
        };
        self.child(
            "BUTTON",
            text,
            style as u32 | WS_TABSTOP,
            0,
            (x, y, w, 26),
            id as i32,
        )
    }
}

pub fn ctl(hwnd: HWND, id: i32) -> HWND {
    // SAFETY: lookup of a child by id.
    unsafe { GetDlgItem(hwnd, id) }
}

pub fn text(hwnd: HWND, id: i32) -> String {
    let mut buf = vec![0u16; 2048];
    // SAFETY: buffer length is passed.
    unsafe { GetWindowTextW(ctl(hwnd, id), buf.as_mut_ptr(), buf.len() as i32) };
    win::from_wide_buf(&buf)
}

pub fn set_text(hwnd: HWND, id: i32, s: &str) {
    // SAFETY: NUL-terminated string.
    unsafe { SetWindowTextW(ctl(hwnd, id), win::wide(s).as_ptr()) };
}

/// A whole number from an edit box; an empty box is `None`.
pub fn opt_num(hwnd: HWND, id: i32, name: &str) -> Result<Option<u32>, String> {
    let t = text(hwnd, id);
    let t = t.trim();
    if t.is_empty() {
        return Ok(None);
    }
    t.parse()
        .map(Some)
        .map_err(|_| format!("{name} must be a whole number"))
}

pub fn num(hwnd: HWND, id: i32, name: &str) -> Result<u32, String> {
    opt_num(hwnd, id, name)?.ok_or_else(|| format!("{name} must be a whole number"))
}

pub fn checked(hwnd: HWND, id: i32) -> bool {
    // SAFETY: query of a checkbox.
    unsafe { SendMessageW(ctl(hwnd, id), BM_GETCHECK, 0, 0) == 1 }
}

pub fn set_checked(hwnd: HWND, id: i32, on: bool) {
    // SAFETY: sets the check state.
    unsafe { SendMessageW(ctl(hwnd, id), BM_SETCHECK, usize::from(on), 0) };
}

pub fn selected(hwnd: HWND, id: i32) -> usize {
    // SAFETY: query of a combo box.
    unsafe { SendMessageW(ctl(hwnd, id), CB_GETCURSEL, 0, 0).max(0) as usize }
}

pub fn set_selected(hwnd: HWND, id: i32, i: usize) {
    // SAFETY: selecting an item.
    unsafe { SendMessageW(ctl(hwnd, id), CB_SETCURSEL, i, 0) };
}

pub fn show(hwnd: HWND, id: i32, visible: bool) {
    // SAFETY: shows or hides a child control.
    unsafe { ShowWindow(ctl(hwnd, id), if visible { SW_SHOW } else { SW_HIDE }) };
}

pub fn enable(hwnd: HWND, id: i32, on: bool) {
    // SAFETY: enables or disables a child control.
    unsafe { EnableWindow(ctl(hwnd, id), i32::from(on)) };
}

/// The quality choices offered in plain language. `reduction` is only used by the reduced modes.
pub struct Preset {
    pub name: &'static str,
    pub mode: crate::config::Mode,
    pub reduction: u32,
    pub about: &'static str,
}

use crate::config::Mode;

pub const PRESETS: [Preset; 8] = [
    Preset {
        name: "Exact copy (lossless)",
        mode: Mode::StrictLossless,
        reduction: 0,
        about: "Every pixel and all hidden data stay exactly the same. Typically 10-40% smaller. The safest choice.",
    },
    Preset {
        name: "Exact pixels, drop hidden extras (lossless)",
        mode: Mode::PixelLossless,
        reduction: 0,
        about: "Every pixel stays exactly the same, but hidden data (colour notes, text) may be dropped and the file may become WebP. Often 40-60% smaller.",
    },
    Preset {
        name: "Visually identical (reduce quality 10%)",
        mode: Mode::Reduced,
        reduction: 10,
        about: "Tiny changes you will not see by eye, like online optimizers do. Often 60-80% smaller.",
    },
    Preset {
        name: "Balanced (reduce quality 25%)",
        mode: Mode::Reduced,
        reduction: 25,
        about: "Slightly softer when zoomed in. Often 85-95% smaller for screenshots and photos.",
    },
    Preset {
        name: "Smaller (reduce quality 40%)",
        mode: Mode::Reduced,
        reduction: 40,
        about: "Visible softening on close inspection. Good for chat and email.",
    },
    Preset {
        name: "Smallest (reduce quality 60%)",
        mode: Mode::Reduced,
        reduction: 60,
        about: "Clearly lower quality. Use for previews only.",
    },
    Preset {
        name: "Custom reduction (choose below)",
        mode: Mode::Reduced,
        reduction: 10,
        about: "Choose how much quality you are willing to give up. Every result is checked so it never falls below that level.",
    },
    Preset {
        name: "Resize large images for AI chats",
        mode: Mode::AiOptimized,
        reduction: 0,
        about: "Shrinks images whose longest side is over the limit (Limits tab). Not lossless.",
    },
];

/// Which preset a (mode, reduction) pair corresponds to; anything unusual is "custom".
pub fn preset_index(mode: Mode, reduction: u32) -> usize {
    match mode {
        Mode::StrictLossless => 0,
        Mode::PixelLossless => 1,
        Mode::AiOptimized => 7,
        Mode::Reduced => PRESETS[2..6]
            .iter()
            .position(|p| p.reduction == reduction)
            .map_or(6, |i| i + 2),
    }
}

/// The choices for what happens to originals, in the order of the combo boxes that offer them.
/// The text box beside the combo holds the sub-folder name (1) or the folder path (2).
pub const ORIGINALS: [&str; 4] = [
    "Stay where they are (recommended)",
    "Move to a sub-folder beside them (name)",
    "Move to a folder I choose (path)",
    "Go to the Recycle Bin",
];
pub const ORIGINALS_SUBFOLDER: usize = 1;
pub const ORIGINALS_FOLDER: usize = 2;
pub const ORIGINALS_RECYCLE: usize = 3;

pub fn originals_index(r: &crate::config::FolderRule) -> usize {
    use crate::config::{ArchiveTo, Originals};
    match (r.originals(), r.archive_target()) {
        (Originals::Keep, _) => 0,
        (Originals::Archive, ArchiveTo::Subfolder { .. }) => ORIGINALS_SUBFOLDER,
        (Originals::Archive, ArchiveTo::Folder { .. }) => ORIGINALS_FOLDER,
        (Originals::RecycleBin, _) => ORIGINALS_RECYCLE,
    }
}

/// What the text box beside the combo shows for this rule.
pub fn originals_text(r: &crate::config::FolderRule) -> String {
    match r.archive_target() {
        crate::config::ArchiveTo::Subfolder { name } => name,
        crate::config::ArchiveTo::Folder { path } => path,
    }
}

/// Writes combo choice `i` and the text box into the rule.
pub fn apply_originals(r: &mut crate::config::FolderRule, i: usize, text: &str) {
    use crate::config::{ArchiveTo, Originals};
    let text = text.trim().to_string();
    match i {
        ORIGINALS_SUBFOLDER => {
            r.set_originals(Originals::Archive);
            r.archive_to = Some(ArchiveTo::Subfolder {
                name: if text.is_empty() || text.contains(['\\', '/', ':']) {
                    crate::config::ORIGINAL_DIR.into()
                } else {
                    text
                },
            });
        }
        ORIGINALS_FOLDER => {
            r.set_originals(Originals::Archive);
            r.archive_to = Some(ArchiveTo::Folder { path: text });
        }
        ORIGINALS_RECYCLE => r.set_originals(Originals::RecycleBin),
        _ => r.set_originals(Originals::Keep),
    }
}

/// One plain sentence on what choice `i` does, shown under the combo box.
pub fn originals_note(i: usize) -> &'static str {
    match i {
        ORIGINALS_SUBFOLDER => {
            "Once its smaller copy is saved and checked, each original moves into a sub-folder with this name beside it."
        }
        ORIGINALS_FOLDER => {
            "Once its smaller copy is saved and checked, each original moves to this folder (any drive), keeping its sub-folder."
        }
        ORIGINALS_RECYCLE => {
            "Once its smaller copy is saved and checked, each original goes to the Recycle Bin, where you can restore it. On network and USB drives originals are kept."
        }
        _ => "Originals are never moved or deleted. Smaller copies are saved as well.",
    }
}

/// Asks before originals may go to the Recycle Bin. "No" is the default button.
pub fn confirm_recycle(owner: HWND) -> bool {
    const MB_DEFBUTTON2: u32 = 0x100;
    win::message_box(
        owner,
        "Send originals to the Recycle Bin?\n\nEach time MediaCompact saves a smaller copy and checks that it shows exactly the same picture, the original is moved to the Recycle Bin. You can restore it from there until the Recycle Bin is emptied.\n\nIf anything goes wrong, or the picture is on a network or USB drive, the original stays where it is.",
        "Originals",
        win::MB_YESNO | win::MB_ICONWARNING | MB_DEFBUTTON2,
    ) == win::IDYES
}
