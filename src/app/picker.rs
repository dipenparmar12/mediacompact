//! The standard Windows file and folder picker (the Explorer-style "Open" dialog with the
//! navigation pane, Quick access, the address bar and search), instead of the old small folder
//! tree. Each purpose has its own id, so Windows remembers the last folder used for it.
//!
//! windows-sys has no COM interfaces, so the few methods used here are called through
//! hand-written vtables of `IFileOpenDialog`, `IShellItem` and `IShellItemArray`. Only the
//! slots up to the last one called are named; their order is fixed by the Windows SDK.
// Window handles are opaque values: passing one around is not a raw-pointer dereference.
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use super::win;
use std::ffi::c_void;
use std::path::{Path, PathBuf};
use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance, CoTaskMemFree};
use windows_sys::Win32::UI::Shell::Common::COMDLG_FILTERSPEC;
use windows_sys::Win32::UI::Shell::SHCreateItemFromParsingName;
use windows_sys::core::{GUID, HRESULT, PCWSTR, PWSTR};

const CLSID_FILE_OPEN_DIALOG: GUID = GUID::from_u128(0xdc1c5a9c_e88a_4dde_a5a1_60f82a20aef7);
const IID_IFILE_OPEN_DIALOG: GUID = GUID::from_u128(0xd57c7288_d4ad_4768_be02_9d969532d960);
const IID_ISHELL_ITEM: GUID = GUID::from_u128(0x43826d1e_e718_42ee_bc55_a1e261c37bfe);
const FOS_NOCHANGEDIR: u32 = 0x8;
const FOS_PICKFOLDERS: u32 = 0x20;
const FOS_FORCEFILESYSTEM: u32 = 0x40;
const FOS_ALLOWMULTISELECT: u32 = 0x200;
const FOS_PATHMUSTEXIST: u32 = 0x800;
const FOS_FILEMUSTEXIST: u32 = 0x1000;
const SIGDN_FILESYSPATH: u32 = 0x8005_8000;

/// What the picker is for: its title, its button, and the id Windows remembers the folder by.
#[derive(Clone, Copy)]
pub enum Purpose {
    /// Folders to compress now (several at once).
    CompressFolders,
    /// Pictures to compress now (several at once).
    CompressFiles,
    /// A folder to watch.
    WatchFolder,
    /// Where smaller copies are saved.
    CopiesFolder,
    /// Where originals are moved.
    OriginalsFolder,
}

impl Purpose {
    fn spec(self) -> (&'static str, &'static str, u128, bool, bool) {
        // (title, button, remembered-folder id, folders, several)
        match self {
            Purpose::CompressFolders => (
                "Choose folders to compress",
                "Add folders",
                0x6d1f0c01_5a4e_4d38_9a52_0b8e3c1f2a01,
                true,
                true,
            ),
            Purpose::CompressFiles => (
                "Choose pictures to compress",
                "Compress",
                0x6d1f0c01_5a4e_4d38_9a52_0b8e3c1f2a02,
                false,
                true,
            ),
            Purpose::WatchFolder => (
                "Choose a folder to watch",
                "Watch this folder",
                0x6d1f0c01_5a4e_4d38_9a52_0b8e3c1f2a03,
                true,
                false,
            ),
            Purpose::CopiesFolder => (
                "Choose where smaller copies are saved",
                "Save copies here",
                0x6d1f0c01_5a4e_4d38_9a52_0b8e3c1f2a04,
                true,
                false,
            ),
            Purpose::OriginalsFolder => (
                "Choose where originals are moved",
                "Move originals here",
                0x6d1f0c01_5a4e_4d38_9a52_0b8e3c1f2a05,
                true,
                false,
            ),
        }
    }
}

#[repr(C)]
struct Unknown {
    query_interface: usize,
    add_ref: usize,
    release: unsafe extern "system" fn(*mut c_void) -> u32,
}

#[repr(C)]
struct FileOpenDialogVtbl {
    base: Unknown,
    show: unsafe extern "system" fn(*mut c_void, HWND) -> HRESULT,
    set_file_types:
        unsafe extern "system" fn(*mut c_void, u32, *const COMDLG_FILTERSPEC) -> HRESULT,
    set_file_type_index: usize,
    get_file_type_index: usize,
    advise: usize,
    unadvise: usize,
    set_options: unsafe extern "system" fn(*mut c_void, u32) -> HRESULT,
    get_options: unsafe extern "system" fn(*mut c_void, *mut u32) -> HRESULT,
    set_default_folder: usize,
    set_folder: unsafe extern "system" fn(*mut c_void, *mut c_void) -> HRESULT,
    get_folder: usize,
    get_current_selection: usize,
    set_file_name: usize,
    get_file_name: usize,
    set_title: unsafe extern "system" fn(*mut c_void, PCWSTR) -> HRESULT,
    set_ok_button_label: unsafe extern "system" fn(*mut c_void, PCWSTR) -> HRESULT,
    set_file_name_label: usize,
    get_result: usize,
    add_place: usize,
    set_default_extension: usize,
    close: usize,
    set_client_guid: unsafe extern "system" fn(*mut c_void, *const GUID) -> HRESULT,
    clear_client_data: usize,
    set_filter: usize,
    get_results: unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> HRESULT,
}

#[repr(C)]
struct ShellItemVtbl {
    base: Unknown,
    bind_to_handler: usize,
    get_parent: usize,
    get_display_name: unsafe extern "system" fn(*mut c_void, u32, *mut PWSTR) -> HRESULT,
}

#[repr(C)]
struct ShellItemArrayVtbl {
    base: Unknown,
    bind_to_handler: usize,
    get_property_store: usize,
    get_property_description_list: usize,
    get_attributes: usize,
    get_count: unsafe extern "system" fn(*mut c_void, *mut u32) -> HRESULT,
    get_item_at: unsafe extern "system" fn(*mut c_void, u32, *mut *mut c_void) -> HRESULT,
}

/// A COM pointer that is released when dropped.
struct Com(*mut c_void);

impl Com {
    /// # Safety
    /// The pointer's vtable must start with the layout `T` describes.
    unsafe fn vtbl<T>(&self) -> &T {
        // SAFETY: as documented; a COM object's first field points to its vtable.
        unsafe { &**(self.0 as *const *const T) }
    }
}

impl Drop for Com {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: every COM vtable starts with IUnknown; we own one reference.
            unsafe { (self.vtbl::<Unknown>().release)(self.0) };
        }
    }
}

fn item_path(item: &Com) -> Option<PathBuf> {
    let mut name: PWSTR = std::ptr::null_mut();
    // SAFETY: IShellItem::GetDisplayName allocates the string; we free it with CoTaskMemFree.
    unsafe {
        if (item.vtbl::<ShellItemVtbl>().get_display_name)(item.0, SIGDN_FILESYSPATH, &mut name) < 0
            || name.is_null()
        {
            return None;
        }
        let mut len = 0;
        while *name.add(len) != 0 {
            len += 1;
        }
        let path = String::from_utf16_lossy(std::slice::from_raw_parts(name, len));
        CoTaskMemFree(name.cast());
        Some(PathBuf::from(path))
    }
}

/// Shows the picker. Returns the chosen paths (empty if cancelled or the dialog failed).
/// `start` opens the dialog in that folder; otherwise Windows uses the last one for `purpose`.
pub fn pick(owner: HWND, purpose: Purpose, start: Option<&Path>) -> Vec<PathBuf> {
    let (title, button, id, folders, several) = purpose.spec();
    // The calling (UI) thread initialised COM in `tray::run`.
    // SAFETY: standard IFileOpenDialog use; every interface pointer is wrapped in `Com`.
    unsafe {
        let mut raw: *mut c_void = std::ptr::null_mut();
        if CoCreateInstance(
            &CLSID_FILE_OPEN_DIALOG,
            std::ptr::null_mut(),
            CLSCTX_INPROC_SERVER,
            &IID_IFILE_OPEN_DIALOG,
            &mut raw,
        ) < 0
            || raw.is_null()
        {
            return Vec::new();
        }
        let dlg = Com(raw);
        let v = dlg.vtbl::<FileOpenDialogVtbl>();
        let mut opts = 0u32;
        (v.get_options)(dlg.0, &mut opts);
        opts |= FOS_FORCEFILESYSTEM | FOS_PATHMUSTEXIST | FOS_NOCHANGEDIR;
        opts |= if folders {
            FOS_PICKFOLDERS
        } else {
            FOS_FILEMUSTEXIST
        };
        if several {
            opts |= FOS_ALLOWMULTISELECT;
        }
        (v.set_options)(dlg.0, opts);
        let guid = GUID::from_u128(id);
        (v.set_client_guid)(dlg.0, &guid);
        let (t, b) = (win::wide(title), win::wide(button));
        (v.set_title)(dlg.0, t.as_ptr());
        (v.set_ok_button_label)(dlg.0, b.as_ptr());
        let (images, images_spec) = (
            win::wide("Pictures"),
            win::wide("*.png;*.bmp;*.jpg;*.jpeg;*.webp"),
        );
        let (all, all_spec) = (win::wide("All files"), win::wide("*.*"));
        let filters = [
            COMDLG_FILTERSPEC {
                pszName: images.as_ptr(),
                pszSpec: images_spec.as_ptr(),
            },
            COMDLG_FILTERSPEC {
                pszName: all.as_ptr(),
                pszSpec: all_spec.as_ptr(),
            },
        ];
        if !folders {
            (v.set_file_types)(dlg.0, filters.len() as u32, filters.as_ptr());
        }
        if let Some(dir) = start.filter(|d| d.is_dir()) {
            let w = win::wide(dir);
            let mut item: *mut c_void = std::ptr::null_mut();
            if SHCreateItemFromParsingName(
                w.as_ptr(),
                std::ptr::null_mut(),
                &IID_ISHELL_ITEM,
                &mut item,
            ) >= 0
            {
                let item = Com(item);
                (v.set_folder)(dlg.0, item.0);
            }
        }
        if (v.show)(dlg.0, owner) < 0 {
            return Vec::new(); // cancelled (or failed)
        }
        let mut arr: *mut c_void = std::ptr::null_mut();
        if (v.get_results)(dlg.0, &mut arr) < 0 || arr.is_null() {
            return Vec::new();
        }
        let arr = Com(arr);
        let av = arr.vtbl::<ShellItemArrayVtbl>();
        let mut n = 0u32;
        (av.get_count)(arr.0, &mut n);
        (0..n)
            .filter_map(|i| {
                let mut it: *mut c_void = std::ptr::null_mut();
                ((av.get_item_at)(arr.0, i, &mut it) >= 0 && !it.is_null())
                    .then(|| Com(it))
                    .and_then(|it| item_path(&it))
            })
            .collect()
    }
}

/// One folder, or `None` if cancelled.
pub fn folder(owner: HWND, purpose: Purpose, start: Option<&Path>) -> Option<PathBuf> {
    pick(owner, purpose, start).into_iter().next()
}
