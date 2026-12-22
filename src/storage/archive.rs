//! Opt-in handling of a verified job's source: moving it to an `Original` folder beside it, or
//! to the Recycle Bin. Both only after the source and the smaller copy are checked against the
//! hashes the worker reported, so a changed file is never moved away.

use super::{index, output};
use crate::config::ArchiveTo;
use std::ffi::OsStr;
use std::fs::{self, File, OpenOptions};
use std::io;
use std::mem::{size_of, size_of_val};
use std::os::windows::ffi::OsStrExt;
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::AsRawHandle;
use std::path::{Path, PathBuf};
use windows_sys::Win32::Foundation::GENERIC_READ;
use windows_sys::Win32::Storage::FileSystem::{
    DELETE, FILE_ATTRIBUTE_TAG_INFO, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
    FILE_READ_ATTRIBUTES, FILE_RENAME_INFO, FILE_SHARE_READ, FILE_SHARE_WRITE,
    FileAttributeTagInfo, FileRenameInfo, GetFileInformationByHandleEx, SetFileInformationByHandle,
};
use windows_sys::Win32::System::SystemServices::IO_REPARSE_TAG_CLOUD;

const MARKER: &str = ".mediacompact-originals";

/// Managed archives stay excluded even if the rule is removed or their parent is watched elsewhere.
/// Any folder MediaCompact moved originals into holds a marker file, whatever its name. `path`
/// is a file or a folder; a folder that holds the marker counts as inside.
pub fn contains(path: &Path) -> bool {
    path.ancestors()
        .any(|ancestor| fs::symlink_metadata(ancestor.join(MARKER)).is_ok_and(|m| m.is_file()))
}

/// Where an original goes: `target` for `rule_root`'s file `source`. A sub-folder sits beside
/// the original; a chosen folder gets the original's sub-folder path below `rule_root` again.
pub fn archive_dir(source: &Path, rule_root: Option<&Path>, target: &ArchiveTo) -> PathBuf {
    let parent = source.parent().unwrap_or(Path::new(""));
    match target {
        ArchiveTo::Subfolder { name } => parent.join(name),
        ArchiveTo::Folder { path } => {
            let rel = rule_root
                .and_then(|root| parent.strip_prefix(root).ok())
                .unwrap_or(Path::new(""));
            Path::new(path).join(rel)
        }
    }
}

/// Moves a verified source into `dir` (created if needed), keeping its name, numbered if the
/// name is taken. Across drives the file is copied, the copy is checked, and only then is the
/// original removed.
pub fn move_verified(
    source: &Path,
    source_hash: &str,
    optimized: &Path,
    optimized_hash: &str,
    dir: &Path,
) -> io::Result<PathBuf> {
    let source = std::path::absolute(source)?;
    let optimized = std::path::absolute(optimized)?;
    let dir = std::path::absolute(dir)?;
    let name = source
        .file_name()
        .and_then(OsStr::to_str)
        .ok_or_else(|| io::Error::other("source has no Unicode file name"))?;
    if optimized
        .ancestors()
        .any(|path| path.as_os_str().eq_ignore_ascii_case(dir.as_os_str()))
    {
        return Err(io::Error::other(
            "the optimized file is inside the originals folder",
        ));
    }
    if source.parent() == Some(dir.as_path()) {
        return Err(io::Error::other(
            "the originals folder is the picture's own folder",
        ));
    }

    let (original, _copy) = open_verified(&source, source_hash, &optimized, optimized_hash)?;

    fs::create_dir_all(&dir)?;
    let archive = OpenOptions::new()
        .access_mode(FILE_READ_ATTRIBUTES)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(&dir)?;
    let meta = archive.metadata()?;
    if !meta.is_dir() || (output::is_reparse_or_symlink(&meta) && !cloud_directory(&archive)?) {
        return Err(io::Error::other(
            "the originals folder must be a local folder or a OneDrive folder",
        ));
    }
    let marker = dir.join(MARKER);
    match File::create_new(&marker) {
        Ok(file) => file.sync_all()?,
        Err(e)
            if e.kind() == io::ErrorKind::AlreadyExists
                && fs::symlink_metadata(&marker)?.is_file() => {}
        Err(e) => return Err(e),
    }

    const ERROR_NOT_SAME_DEVICE: i32 = 17;
    for n in 0..1000 {
        let candidate = dir.join(output::numbered(name, n));
        match rename(&original, &candidate) {
            Ok(()) => return Ok(candidate),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            Err(e) if e.raw_os_error() == Some(ERROR_NOT_SAME_DEVICE) => {
                return copy_then_delete(&original, source_hash, &dir, name);
            }
            Err(e) => return Err(e),
        }
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "too many original names already exist",
    ))
}

/// Opens the source (with delete access) and the optimized copy, and checks both against the
/// hashes the worker reported. Sharing read access only keeps writers out until the handles drop.
fn open_verified(
    source: &Path,
    source_hash: &str,
    optimized: &Path,
    optimized_hash: &str,
) -> io::Result<(File, File)> {
    let original = OpenOptions::new()
        .access_mode(GENERIC_READ | DELETE)
        .share_mode(FILE_SHARE_READ)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(source)?;
    let copy = OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(optimized)?;
    for (file, expected) in [(&original, source_hash), (&copy, optimized_hash)] {
        let meta = file.metadata()?;
        if !meta.is_file()
            || output::is_reparse_or_symlink(&meta)
            || index::hash_reader(file)? != expected
        {
            return Err(io::Error::other("the source or optimized file changed"));
        }
    }
    Ok((original, copy))
}

/// Replaces a verified source with its verified smaller copy, keeping the source's name and
/// location. The copy is written to a temp file beside the source, synced, checked, and renamed
/// over the source in one step. If either file changed or anything fails, the source is left
/// untouched.
pub fn replace_verified(
    source: &Path,
    source_hash: &str,
    optimized: &Path,
    optimized_hash: &str,
) -> io::Result<()> {
    use std::io::{Read, Seek, SeekFrom, Write};
    let source = std::path::absolute(source)?;
    let optimized = std::path::absolute(optimized)?;
    if source
        .as_os_str()
        .eq_ignore_ascii_case(optimized.as_os_str())
    {
        return Err(io::Error::other(
            "the optimized copy is already the original",
        ));
    }
    let (original, mut copy) = open_verified(&source, source_hash, &optimized, optimized_hash)?;
    let before = original.metadata()?;
    // open_verified hashed the copy to EOF: read it again from the start.
    copy.seek(SeekFrom::Start(0))?;
    let mut bytes = Vec::with_capacity(before.len().min(256 * 1024 * 1024) as usize);
    copy.read_to_end(&mut bytes)?;
    if index::hash_bytes(&bytes) != optimized_hash {
        return Err(io::Error::other("the optimized copy changed"));
    }
    drop(copy);
    drop(original);

    let dir = source.parent().unwrap_or(Path::new("."));
    let name = source
        .file_name()
        .and_then(OsStr::to_str)
        .ok_or_else(|| io::Error::other("source has no Unicode file name"))?;
    let tmp = dir.join(format!(
        ".{name}.{}.mediacompact-replace-tmp",
        std::process::id()
    ));
    let write = (|| -> io::Result<()> {
        match File::create_new(&tmp) {
            Ok(mut f) => {
                f.write_all(&bytes)?;
                f.sync_all()
            }
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                let _ = fs::remove_file(&tmp);
                let mut f = File::create_new(&tmp)?;
                f.write_all(&bytes)?;
                f.sync_all()
            }
            Err(e) => Err(e),
        }
    })();
    if let Err(e) = write {
        let _ = fs::remove_file(&tmp);
        return Err(e);
    }
    // Another program must not have replaced the source while its handle was open.
    let now = fs::symlink_metadata(&source)?;
    if now.len() != before.len() || now.modified().ok() != before.modified().ok() {
        let _ = fs::remove_file(&tmp);
        return Err(io::Error::other("the source changed"));
    }
    if let Err(e) = fs::rename(&tmp, &source) {
        let _ = fs::remove_file(&tmp);
        return Err(e);
    }
    Ok(())
}

/// Moves a verified source to the Recycle Bin, where the user can restore it.
///
/// Refuses (and keeps the source) when the drive has no Recycle Bin: Windows would delete such a
/// file for good. If Windows would still have to delete it for good (a file larger than the
/// Recycle Bin), it asks the user instead of doing it silently.
pub fn recycle_verified(
    source: &Path,
    source_hash: &str,
    optimized: &Path,
    optimized_hash: &str,
) -> io::Result<()> {
    let source = std::path::absolute(source)?;
    let optimized = std::path::absolute(optimized)?;
    if source
        .as_os_str()
        .eq_ignore_ascii_case(optimized.as_os_str())
    {
        return Err(io::Error::other("the optimized copy replaced the original"));
    }
    if !has_recycle_bin(&source) {
        return Err(io::Error::other(
            "this drive has no Recycle Bin (network or removable drive)",
        ));
    }
    let before = {
        let (original, _copy) = open_verified(&source, source_hash, &optimized, optimized_hash)?;
        original.metadata()?
    };
    // The handles must be closed for Windows to move the file. Check that nothing replaced it
    // in the moment since (same size and write time), then hand it to the shell.
    let now = fs::symlink_metadata(&source)?;
    if now.len() != before.len() || now.modified().ok() != before.modified().ok() {
        return Err(io::Error::other("the source changed"));
    }
    shell_recycle(&source)?;
    if fs::symlink_metadata(&source).is_ok() {
        return Err(io::Error::other("Windows did not move it"));
    }
    Ok(())
}

/// True for fixed local drives, the ones with a Recycle Bin. Network shares and removable
/// drives delete files for good even when asked to recycle.
fn has_recycle_bin(path: &Path) -> bool {
    use windows_sys::Win32::Storage::FileSystem::{GetDriveTypeW, GetVolumePathNameW};
    const DRIVE_FIXED: u32 = 3;
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
    let mut root = vec![0u16; 1024];
    // SAFETY: NUL-terminated input; the output length is passed.
    unsafe {
        if GetVolumePathNameW(wide.as_ptr(), root.as_mut_ptr(), root.len() as u32) == 0 {
            return false;
        }
        GetDriveTypeW(root.as_ptr()) == DRIVE_FIXED
    }
}

fn shell_recycle(path: &Path) -> io::Result<()> {
    use windows_sys::Win32::System::Com::{
        COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize,
    };
    use windows_sys::Win32::UI::Shell::{SHFILEOPSTRUCTW, SHFileOperationW};
    const FO_DELETE: u32 = 3;
    const FOF_SILENT: u16 = 0x4;
    const FOF_NOCONFIRMATION: u16 = 0x10;
    const FOF_ALLOWUNDO: u16 = 0x40;
    const FOF_NOERRORUI: u16 = 0x400;
    const FOF_WANTNUKEWARNING: u16 = 0x4000;
    // pFrom is a list: each name NUL-terminated, and the list ends with one more NUL.
    let from: Vec<u16> = path.as_os_str().encode_wide().chain([0, 0]).collect();
    let mut op = SHFILEOPSTRUCTW {
        hwnd: std::ptr::null_mut(),
        wFunc: FO_DELETE,
        pFrom: from.as_ptr(),
        pTo: std::ptr::null(),
        fFlags: FOF_ALLOWUNDO
            | FOF_NOCONFIRMATION
            | FOF_SILENT
            | FOF_NOERRORUI
            | FOF_WANTNUKEWARNING,
        fAnyOperationsAborted: 0,
        hNameMappings: std::ptr::null_mut(),
        lpszProgressTitle: std::ptr::null(),
    };
    // SAFETY: the shell's file operations want COM on the calling thread; `from` outlives the
    // call. CoUninitialize only balances a successful CoInitializeEx.
    let (rc, aborted) = unsafe {
        let com = CoInitializeEx(std::ptr::null(), COINIT_APARTMENTTHREADED as u32);
        let rc = SHFileOperationW(&mut op);
        if com >= 0 {
            CoUninitialize();
        }
        (rc, op.fAnyOperationsAborted != 0)
    };
    if rc != 0 {
        return Err(io::Error::other(format!("Windows error {rc:#x}")));
    }
    if aborted {
        return Err(io::Error::other("cancelled"));
    }
    Ok(())
}

/// Another drive: copy to a new name in `dir`, check the copy's hash, then delete the original
/// through its open handle (so a file put in its place meanwhile is never deleted).
fn copy_then_delete(
    original: &File,
    source_hash: &str,
    dir: &Path,
    name: &str,
) -> io::Result<PathBuf> {
    use std::io::{Seek, SeekFrom};
    use windows_sys::Win32::Storage::FileSystem::{FILE_DISPOSITION_INFO, FileDispositionInfo};
    for n in 0..1000 {
        let candidate = dir.join(output::numbered(name, n));
        let mut dest = match File::create_new(&candidate) {
            Ok(f) => f,
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        };
        let mut src = original;
        let copied = src
            .seek(SeekFrom::Start(0))
            .and_then(|_| io::copy(&mut src, &mut dest))
            .and_then(|_| dest.sync_all());
        drop(dest);
        let check = || -> io::Result<bool> {
            Ok(index::hash_reader(&File::open(&candidate)?)? == source_hash)
        };
        if copied.is_err() || !check().unwrap_or(false) {
            let _ = fs::remove_file(&candidate);
            return Err(copied
                .err()
                .unwrap_or_else(|| io::Error::other("the copy on the other drive did not match")));
        }
        let info = FILE_DISPOSITION_INFO { DeleteFile: 1 };
        // SAFETY: the handle was opened with DELETE access; the struct is correctly sized.
        let deleted = unsafe {
            SetFileInformationByHandle(
                original.as_raw_handle(),
                FileDispositionInfo,
                (&raw const info).cast(),
                size_of_val(&info) as u32,
            )
        };
        if deleted == 0 {
            let e = io::Error::last_os_error();
            let _ = fs::remove_file(&candidate); // keep one copy: the original, where it was
            return Err(e);
        }
        return Ok(candidate);
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "too many original names already exist",
    ))
}

fn cloud_directory(directory: &File) -> io::Result<bool> {
    let mut tag = FILE_ATTRIBUTE_TAG_INFO::default();
    // SAFETY: the live directory handle and correctly sized information buffer are valid.
    if unsafe {
        GetFileInformationByHandleEx(
            directory.as_raw_handle(),
            FileAttributeTagInfo,
            (&raw mut tag).cast(),
            size_of_val(&tag) as u32,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    // Cloud reparse tags vary in bits 12 through 15. Junction and symlink tags are different.
    Ok(tag.ReparseTag & 0xffff_0fff == IO_REPARSE_TAG_CLOUD)
}

fn rename(source: &File, destination: &Path) -> io::Result<()> {
    let name: Vec<u16> = destination.as_os_str().encode_wide().collect();
    let name_bytes = size_of_val(name.as_slice());
    let size = size_of::<FILE_RENAME_INFO>() + name_bytes;
    let mut storage = vec![0usize; size.div_ceil(size_of::<usize>())];
    let info = storage.as_mut_ptr().cast::<FILE_RENAME_INFO>();
    // SAFETY: the buffer is aligned and large enough for the structure and the variable name.
    // Zero initialization leaves the replace flag false, so the OS never overwrites a target.
    let renamed = unsafe {
        (*info).FileNameLength = name_bytes as u32;
        std::ptr::copy_nonoverlapping(
            name.as_ptr(),
            (&raw mut (*info).FileName).cast(),
            name.len(),
        );
        SetFileInformationByHandle(
            source.as_raw_handle(),
            FileRenameInfo,
            info.cast(),
            size as u32,
        )
    };
    if renamed == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}
