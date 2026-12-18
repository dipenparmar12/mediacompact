//! Opt-in relocation of a verified job's source within its own directory.

use super::{index, output};
use crate::config::ORIGINAL_DIR;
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
pub fn contains(path: &Path) -> bool {
    path.ancestors().any(|ancestor| {
        ancestor
            .file_name()
            .is_some_and(|name| name.eq_ignore_ascii_case(ORIGINAL_DIR))
            && fs::symlink_metadata(ancestor.join(MARKER)).is_ok_and(|meta| meta.is_file())
    })
}

pub fn move_verified(
    source: &Path,
    source_hash: &str,
    optimized: &Path,
    optimized_hash: &str,
) -> io::Result<PathBuf> {
    let source = std::path::absolute(source)?;
    let optimized = std::path::absolute(optimized)?;
    let parent = source
        .parent()
        .ok_or_else(|| io::Error::other("source has no parent directory"))?;
    let name = source
        .file_name()
        .and_then(OsStr::to_str)
        .ok_or_else(|| io::Error::other("source has no Unicode file name"))?;
    let dir = parent.join(ORIGINAL_DIR);
    if optimized
        .ancestors()
        .any(|path| path.as_os_str().eq_ignore_ascii_case(dir.as_os_str()))
    {
        return Err(io::Error::other(
            "the optimized file is inside the Original archive",
        ));
    }

    // Keep both exact files stable through the move. Share read access only to prevent writers
    // and path replacement between the hash check and the handle-based rename.
    let original = OpenOptions::new()
        .access_mode(GENERIC_READ | DELETE)
        .share_mode(FILE_SHARE_READ)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(&source)?;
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

    match fs::create_dir(&dir) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
        Err(e) => return Err(e),
    }
    let archive = OpenOptions::new()
        .access_mode(FILE_READ_ATTRIBUTES)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(&dir)?;
    let meta = archive.metadata()?;
    if !meta.is_dir() || (output::is_reparse_or_symlink(&meta) && !cloud_directory(&archive)?) {
        return Err(io::Error::other(
            "Original must be a local folder or a OneDrive folder",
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

    for n in 0..1000 {
        let candidate = dir.join(output::numbered(name, n));
        match rename(&original, &candidate) {
            Ok(()) => return Ok(candidate),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e),
        }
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
