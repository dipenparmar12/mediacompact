//! Start with Windows: a per-user `HKCU\...\Run` value. No administrator rights needed.

use super::win::wide;
use std::path::Path;
use windows_sys::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, KEY_READ, KEY_WRITE, REG_SZ, RegCloseKey, RegDeleteValueW,
    RegOpenKeyExW, RegQueryValueExW, RegSetValueExW,
};

const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
const VALUE: &str = "MediaCompact";

fn value_name() -> Vec<u16> {
    match crate::ipc::test_instance_id() {
        Some(id) => wide(format!("{VALUE}-test-{id}")),
        None => wide(VALUE),
    }
}

fn open(access: u32) -> Option<HKEY> {
    let key = wide(RUN_KEY);
    let mut h: HKEY = std::ptr::null_mut();
    // SAFETY: NUL-terminated key path, valid out-pointer.
    (unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, key.as_ptr(), 0, access, &mut h) } == 0).then_some(h)
}

pub fn is_enabled() -> bool {
    let Some(h) = open(KEY_READ) else {
        return false;
    };
    let name = value_name();
    // SAFETY: querying existence only (null data pointer).
    let found = unsafe {
        RegQueryValueExW(
            h,
            name.as_ptr(),
            std::ptr::null(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    } == 0;
    unsafe { RegCloseKey(h) };
    found
}

pub fn set(enabled: bool, exe: &Path) -> Result<(), String> {
    let h = open(KEY_WRITE).ok_or("cannot open the Run registry key")?;
    let name = value_name();
    // SAFETY: valid key handle; data is a NUL-terminated UTF-16 string of the stated byte length.
    let code = unsafe {
        if enabled {
            let cmd = wide(format!("\"{}\"", exe.display()));
            RegSetValueExW(
                h,
                name.as_ptr(),
                0,
                REG_SZ,
                cmd.as_ptr().cast(),
                (cmd.len() * 2) as u32,
            )
        } else {
            let c = RegDeleteValueW(h, name.as_ptr());
            if c == 2 { 0 } else { c } // already absent is fine
        }
    };
    unsafe { RegCloseKey(h) };
    if code == 0 {
        Ok(())
    } else {
        Err(format!("registry error {code}"))
    }
}
