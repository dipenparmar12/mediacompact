//! Clipboard integration. Updates arrive through `AddClipboardFormatListener` (no polling).
//! Only copies that carry an image format are opened. A copy that is really data (spreadsheet
//! cells, a CSV block, rich text) is left alone even when it also carries a picture: Excel puts
//! a picture of the selected cells beside the data, and Windows synthesizes `CF_DIB` from it.
//! Plain text is read only in that mixed case, only to tell a table from a single line such as
//! an image URL, and is never logged. Bounded retries handle a clipboard locked by another program.

use super::{App, win};
use crate::config::ClipboardMultiple;
use crate::queue::{Area, Job, Origin};
use crate::storage::{index, log};
use std::fs::{File, OpenOptions};
use std::io::{Read, Write};
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use windows_sys::Win32::Foundation::{GlobalFree, HANDLE, HWND};
use windows_sys::Win32::Storage::FileSystem::{FILE_SHARE_READ, FILE_SHARE_WRITE};
use windows_sys::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, GetClipboardData, GetClipboardSequenceNumber,
    IsClipboardFormatAvailable, OpenClipboard, RegisterClipboardFormatW, SetClipboardData,
};
use windows_sys::Win32::System::Memory::{
    GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock,
};
use windows_sys::Win32::System::Ole::DROPEFFECT_COPY;
use windows_sys::Win32::UI::Shell::{CFSTR_PREFERREDDROPEFFECT, DragQueryFileW, HDROP};

const CF_DIB: u32 = 8;
const CF_HDROP: u32 = 15;
const CF_DIBV5: u32 = 17;
const CF_UNICODETEXT: u32 = 13;
const CF_SYLK: u32 = 4;
const CF_DIF: u32 = 5;
/// Registered formats that only spreadsheets and document editors put on the clipboard. Their
/// presence means the user copied data, whatever picture comes with it.
const DATA_FORMAT_NAMES: [&str; 6] = [
    "Csv",
    "XML Spreadsheet",
    "Biff12",
    "Biff8",
    "Biff5",
    "Rich Text Format",
];
/// Largest plain-text block read to decide whether a mixed copy is a table.
const MAX_TEXT_PROBE: usize = 4 * 1024 * 1024;
/// Pauses between attempts to open a busy clipboard: 5 tries, about 150 ms in total.
const OPEN_BACKOFF_MS: [u64; 5] = [10, 20, 40, 80, 0];
/// Most copied file paths read from one clipboard file drop.
const MAX_CLIPBOARD_FILES: usize = 10_000;

/// One question at a time, and one prompt per clipboard sequence number.
static PROMPT_LOCK: Mutex<()> = Mutex::new(());
static LAST_PROMPT_SEQ: AtomicU32 = AtomicU32::new(0);

fn png_format() -> u32 {
    let name = win::wide("PNG");
    // SAFETY: NUL-terminated name.
    unsafe { RegisterClipboardFormatW(name.as_ptr()) }
}

/// RAII clipboard handle.
struct Open;

impl Open {
    fn acquire(owner: HWND) -> Option<Self> {
        for pause in OPEN_BACKOFF_MS {
            // SAFETY: plain Win32 call; closed in Drop on success.
            if unsafe { OpenClipboard(owner) } != 0 {
                return Some(Open);
            }
            std::thread::sleep(Duration::from_millis(pause));
        }
        None
    }
}

impl Drop for Open {
    fn drop(&mut self) {
        // SAFETY: only constructed when OpenClipboard succeeded.
        unsafe { CloseClipboard() };
    }
}

enum Image {
    Png(Vec<u8>),
    /// A complete .bmp file rebuilt from a clipboard DIB.
    Bmp(Vec<u8>),
}

/// Copies a global memory block out of the clipboard, refusing blocks over `max`.
///
/// The copy goes through `ReadProcessMemory` on our own process: if the memory turns out to be
/// shorter than `GlobalSize` claims, or is unmapped while we read (the owning program exited),
/// the call fails cleanly instead of raising an access violation.
fn read_global(h: HANDLE, max: usize, unreadable: &mut bool) -> Option<Vec<u8>> {
    use windows_sys::Win32::System::Diagnostics::Debug::ReadProcessMemory;
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    if h.is_null() {
        *unreadable = true;
        return None;
    }
    // SAFETY: the handle comes from GetClipboardData and stays valid while the clipboard is open;
    // the destination buffer is exactly `size` bytes.
    unsafe {
        let size = GlobalSize(h);
        if size == 0 || size > max {
            return None;
        }
        let p = GlobalLock(h);
        if p.is_null() {
            *unreadable = true;
            return None;
        }
        let mut buf = vec![0u8; size];
        let mut read = 0usize;
        let ok = ReadProcessMemory(
            GetCurrentProcess(),
            p,
            buf.as_mut_ptr().cast(),
            size,
            &mut read,
        );
        GlobalUnlock(h);
        if ok == 0 || read != size {
            *unreadable = true; // the owner may still be producing the data: the caller retries
            return None;
        }
        Some(buf)
    }
}

/// Prepends the 14-byte BMP file header to a clipboard DIB.
fn dib_to_bmp(dib: &[u8]) -> Option<Vec<u8>> {
    if dib.len() < 40 {
        return None;
    }
    let u32_at = |o: usize| u32::from_le_bytes(dib[o..o + 4].try_into().unwrap());
    let header = u32_at(0) as usize;
    let bit_count = u16::from_le_bytes([dib[14], dib[15]]);
    let compression = u32_at(16);
    let clr_used = u32_at(32) as usize;
    let table = if bit_count <= 8 {
        (if clr_used == 0 {
            1usize << bit_count
        } else {
            clr_used
        }) * 4
    } else {
        clr_used * 4
    };
    // BITMAPINFOHEADER stores channel masks after the header; V4/V5 headers contain them.
    let masks = match (header, compression) {
        (40, 3) => 12,
        (40, 6) => 16,
        _ => 0,
    };
    let offset = 14 + header + masks + table;
    if header < 40 || offset >= 14 + dib.len() {
        return None;
    }
    let mut out = Vec::with_capacity(14 + dib.len());
    out.extend(b"BM");
    out.extend(((14 + dib.len()) as u32).to_le_bytes());
    out.extend([0u8; 4]);
    out.extend((offset as u32).to_le_bytes());
    out.extend(dib);
    Some(out)
}

/// What is on the clipboard that we care about, without opening it.
fn has_image_formats() -> bool {
    // SAFETY: availability checks need no open clipboard.
    unsafe {
        IsClipboardFormatAvailable(png_format()) != 0
            || IsClipboardFormatAvailable(CF_DIBV5) != 0
            || IsClipboardFormatAvailable(CF_DIB) != 0
    }
}

/// True when the copy carries a spreadsheet or rich-document format (checked without opening).
fn has_data_formats() -> bool {
    // SAFETY: availability checks need no open clipboard; names are NUL-terminated.
    unsafe {
        IsClipboardFormatAvailable(CF_SYLK) != 0
            || IsClipboardFormatAvailable(CF_DIF) != 0
            || DATA_FORMAT_NAMES.iter().any(|name| {
                let wide = win::wide(name);
                let format = RegisterClipboardFormatW(wide.as_ptr());
                format != 0 && IsClipboardFormatAvailable(format) != 0
            })
    }
}

/// Whether copied plain text holds table data rather than a single value such as an image URL:
/// any tab (cells copied from a spreadsheet are tab-separated), or two or more non-empty lines
/// (rows of a CSV file).
pub fn looks_tabular(text: &str) -> bool {
    text.contains('\t')
        || text
            .lines()
            .filter(|l| !l.trim().is_empty())
            .nth(1)
            .is_some()
}

/// Decodes a `CF_UNICODETEXT` block (UTF-16, NUL-terminated).
fn utf16_text(bytes: &[u8]) -> String {
    let units: Vec<u16> = bytes
        .chunks_exact(2)
        .map(|c| u16::from_le_bytes([c[0], c[1]]))
        .take_while(|&u| u != 0)
        .collect();
    String::from_utf16_lossy(&units)
}

fn left_alone_as_data() {
    log::info(
        "clipboard: copy left unchanged because it holds table or text data, not only a picture",
    );
}

fn has_files() -> bool {
    // SAFETY: availability check only.
    unsafe { IsClipboardFormatAvailable(CF_HDROP) != 0 }
}

/// Called on `WM_CLIPBOARDUPDATE`. Cheap checks happen here; reading runs on a short thread.
pub fn on_update(app: &Arc<App>) {
    let seq = {
        let mut pasted_file = app.pasted_file.lock().unwrap_or_else(|e| e.into_inner());
        // SAFETY: plain query.
        let seq = unsafe { GetClipboardSequenceNumber() };
        if pasted_file
            .as_ref()
            .is_some_and(|(written, _)| *written != seq)
        {
            *pasted_file = None;
        }
        seq
    };
    if seq == app.self_seq.load(std::sync::atomic::Ordering::Relaxed) {
        return; // our own write
    }
    let cfg = app.engine.config();
    if !cfg.clipboard.enabled || app.queue.is_paused(Area::Clipboard) {
        return;
    }
    if !has_image_formats() && !has_files() {
        return; // text, URLs and everything else are ignored and never read
    }
    if has_image_formats() && has_data_formats() {
        left_alone_as_data(); // spreadsheet cells come with a picture of the selection
        return;
    }
    let app = app.clone();
    let _ = std::thread::Builder::new()
        .name("clipboard".into())
        .spawn(move || capture(&app, seq));
}

/// Pauses before re-reading a clipboard block that was not fully readable yet (bounded).
const READ_RETRY_MS: [u64; 4] = [50, 150, 400, 1000];

/// What one pass over the open clipboard found.
enum Grab {
    Picture(Image, u32),
    Files(Vec<PathBuf>),
    /// The picture came with table text; the copy is data and stays untouched.
    Data,
    /// Image data is advertised but not (fully) readable yet.
    NotReady(u32),
    Nothing,
}

fn grab(hwnd: HWND, seq: u32, max: usize) -> Option<Grab> {
    let _open = Open::acquire(hwnd)?;
    // SAFETY: plain query. If another program changed the clipboard, abandon this capture.
    if unsafe { GetClipboardSequenceNumber() } != seq {
        return Some(Grab::Nothing);
    }
    let mut unreadable = false;
    // SAFETY: the clipboard is open and the format is checked before reading.
    unsafe {
        if has_data_formats() {
            return Some(Grab::Data);
        }
        if IsClipboardFormatAvailable(CF_UNICODETEXT) != 0 {
            let h = GetClipboardData(CF_UNICODETEXT);
            if !h.is_null() && GlobalSize(h) > MAX_TEXT_PROBE {
                return Some(Grab::Data); // a text block this large is data, not a caption
            }
            match read_global(h, MAX_TEXT_PROBE, &mut unreadable) {
                Some(b) if looks_tabular(&utf16_text(&b)) => return Some(Grab::Data),
                None if unreadable => {
                    return Some(Grab::NotReady(GetClipboardSequenceNumber()));
                }
                // A single line, such as the image URL a browser adds: the picture is the copy.
                _ => {}
            }
        }
    }
    // SAFETY: the clipboard is open, and each format is checked before reading. Reading a
    // delayed format can itself advance the sequence number, so record it after the read.
    unsafe {
        let png = png_format();
        if IsClipboardFormatAvailable(png) != 0
            && let Some(b) = read_global(GetClipboardData(png), max, &mut unreadable)
            && b.starts_with(b"\x89PNG\r\n\x1a\n")
        {
            return Some(Grab::Picture(Image::Png(b), GetClipboardSequenceNumber()));
        }
        for fmt in [CF_DIBV5, CF_DIB] {
            if IsClipboardFormatAvailable(fmt) != 0
                && let Some(b) = read_global(GetClipboardData(fmt), max, &mut unreadable)
                    .and_then(|d| dib_to_bmp(&d))
            {
                return Some(Grab::Picture(Image::Bmp(b), GetClipboardSequenceNumber()));
            }
        }
        if unreadable {
            return Some(Grab::NotReady(GetClipboardSequenceNumber()));
        }
    }
    if has_files() {
        return Some(Grab::Files(read_file_list()));
    }
    Some(Grab::Nothing)
}

fn capture(app: &Arc<App>, mut seq: u32) {
    let cfg = app.engine.config();
    let max = cfg.eligibility.max_input_mb as usize * 1024 * 1024;
    let hwnd = app.hwnd() as HWND;
    let mut result = Grab::Nothing;
    for pause in std::iter::once(0).chain(READ_RETRY_MS) {
        std::thread::sleep(Duration::from_millis(pause));
        // The clipboard is closed again before any heavy work happens.
        match grab(hwnd, seq, max) {
            None => {
                log::warn("clipboard busy: gave up after bounded retries");
                return;
            }
            Some(Grab::NotReady(current)) => {
                seq = current;
                result = Grab::NotReady(current);
            }
            Some(g) => {
                result = g;
                break;
            }
        }
    }
    let (picture, files) = match result {
        Grab::Picture(p, captured_seq) => (Some((p, captured_seq)), Vec::new()),
        Grab::Files(f) => (None, f),
        Grab::Data => {
            left_alone_as_data();
            return;
        }
        Grab::NotReady(_) => {
            log::warn("clipboard image never became readable; skipped");
            return;
        }
        Grab::Nothing => return,
    };

    let cache = app.engine.cache_dir();
    if let Some((img, seq)) = picture {
        let (ext, bytes) = match &img {
            Image::Png(b) => ("png", b),
            Image::Bmp(b) => ("bmp", b),
        };
        let name = format!(
            "{}{seq}-{}.{ext}",
            crate::storage::cache::CACHE_PREFIX,
            &index::hash_bytes(bytes)[..8]
        );
        let path = cache.join(name);
        app.engine.maintenance_light();
        if std::fs::create_dir_all(&cache).is_ok()
            && let Ok(mut snapshot) = File::options().write(true).create_new(true).open(&path)
        {
            let written = snapshot.write_all(bytes);
            drop(snapshot);
            if written.is_ok() {
                app.queue
                    .push(Job::new(path, Origin::Clipboard { seq }, Duration::ZERO));
            } else {
                let _ = std::fs::remove_file(&path);
            }
        }
        return;
    }
    let pictures: Vec<PathBuf> = files
        .into_iter()
        .filter(|f| crate::cli::has_supported_extension(f))
        .collect();
    if pictures.is_empty() {
        return;
    }
    match decide_for_pictures(
        pictures.len(),
        cfg.clipboard.multiple_images,
        cfg.clipboard.multiple_images_ask_max,
    ) {
        ClipboardAction::Compress => queue_picture_files(app, pictures),
        ClipboardAction::Ask => {
            if ask_to_compress(app, pictures.len(), seq) {
                log::info(&format!(
                    "clipboard: compressing {} copied picture(s) after confirmation",
                    pictures.len()
                ));
                queue_picture_files(app, pictures);
            } else {
                log::info(&format!(
                    "clipboard: left {} copied picture(s) unchanged (not confirmed)",
                    pictures.len()
                ));
            }
        }
        ClipboardAction::Skip => log::info(&format!(
            "clipboard: left {} copied picture(s) unchanged; more than 1 picture was copied",
            pictures.len()
        )),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ClipboardAction {
    /// Compress now: one picture, or the setting says compress automatically.
    Compress,
    /// Show a Yes/No prompt first.
    Ask,
    /// Do nothing and leave the clipboard alone.
    Skip,
}

/// One copied picture is compressed as before. For two or more, follow the setting; with
/// `Ask`, only small sets prompt so moving many files does not stop the user.
fn decide_for_pictures(count: usize, setting: ClipboardMultiple, ask_max: u32) -> ClipboardAction {
    if count <= 1 {
        return ClipboardAction::Compress;
    }
    match setting {
        ClipboardMultiple::Compress => ClipboardAction::Compress,
        ClipboardMultiple::Skip => ClipboardAction::Skip,
        ClipboardMultiple::Ask if count <= ask_max as usize => ClipboardAction::Ask,
        ClipboardMultiple::Ask => ClipboardAction::Skip,
    }
}

fn queue_picture_files(app: &Arc<App>, pictures: Vec<PathBuf>) {
    if pictures.len() == 1 {
        if let Some(f) = pictures.into_iter().next() {
            app.queue
                .push(Job::new(f, Origin::Manual, Duration::from_millis(200)));
        }
        return;
    }
    let total = pictures.len();
    let accepted = app.start_batch(pictures, false, None);
    log::info(&format!(
        "clipboard: queued {accepted} of {total} copied picture(s)"
    ));
}

fn ask_to_compress(app: &Arc<App>, count: usize, seq: u32) -> bool {
    let _guard = PROMPT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    if seq != 0 && LAST_PROMPT_SEQ.load(Ordering::Relaxed) == seq {
        return false;
    }
    LAST_PROMPT_SEQ.store(seq, Ordering::Relaxed);
    let text = format!(
        "You copied {count} pictures.\n\nMediaCompact did not start automatically because you may only be moving them.\n\nPress Yes to compress these pictures now, or No to keep them unchanged."
    );
    win::message_box(
        app.hwnd() as HWND,
        &text,
        "MediaCompact",
        win::MB_YESNO | win::MB_ICONQUESTION | win::MB_SETFOREGROUND,
    ) == win::IDYES
}

fn read_file_list() -> Vec<PathBuf> {
    // SAFETY: clipboard is open (caller); DragQueryFileW is bounded by the buffer length.
    unsafe {
        let h = GetClipboardData(CF_HDROP);
        if h.is_null() {
            return Vec::new();
        }
        let drop = h as HDROP;
        let n = DragQueryFileW(drop, u32::MAX, std::ptr::null_mut(), 0);
        (0..n.min(MAX_CLIPBOARD_FILES as u32))
            .filter_map(|i| {
                let mut buf = vec![0u16; 1024];
                let len = DragQueryFileW(drop, i, buf.as_mut_ptr(), buf.len() as u32) as usize;
                (len > 0 && len < buf.len())
                    .then(|| PathBuf::from(String::from_utf16_lossy(&buf[..len])))
            })
            .collect()
    }
}

fn alloc_global(bytes: &[u8]) -> Option<HANDLE> {
    // SAFETY: allocate, lock, copy, unlock; ownership passes to the clipboard on SetClipboardData.
    unsafe {
        let h = GlobalAlloc(GMEM_MOVEABLE, bytes.len().max(1));
        if h.is_null() {
            return None;
        }
        let p = GlobalLock(h);
        if p.is_null() {
            GlobalFree(h);
            return None;
        }
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), p.cast::<u8>(), bytes.len());
        GlobalUnlock(h);
        Some(h)
    }
}

/// DROPFILES block (wide characters) for one file.
fn drop_files(path: &Path) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend(20u32.to_le_bytes()); // pFiles: offset of the file list
    out.extend([0u8; 8]); // pt
    out.extend(0u32.to_le_bytes()); // fNC
    out.extend(1u32.to_le_bytes()); // fWide
    for c in win::wide(path) {
        out.extend(c.to_le_bytes());
    }
    out.extend(0u16.to_le_bytes()); // list terminator
    out
}

fn set(format: u32, bytes: &[u8]) -> bool {
    match alloc_global(bytes) {
        // SAFETY: on success the clipboard owns the memory; on failure we free it.
        Some(h) => unsafe {
            if SetClipboardData(format, h).is_null() {
                GlobalFree(h);
                false
            } else {
                true
            }
        },
        None => false,
    }
}

/// Puts a file on the clipboard as a file drop (works for every attachment dialog) and, for PNG,
/// also as image data. Records the new sequence number so the update is not re-processed.
pub fn put_file(app: &App, file: &Path) -> Result<(), String> {
    let png = (file
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("png")))
    .then(|| std::fs::read(file).ok())
    .flatten();
    let image = png.as_deref().map(|bytes| (png_format(), bytes));
    write_image(app, None, Some(file), image, None).map(|_| ())
}

fn write_image(
    app: &App,
    expected_seq: Option<u32>,
    file: Option<&Path>,
    image: Option<(u32, &[u8])>,
    keep_open: Option<File>,
) -> Result<bool, String> {
    let file = file
        .map(std::path::absolute)
        .transpose()
        .map_err(|e| e.to_string())?;
    let _open = Open::acquire(app.hwnd() as HWND).ok_or("clipboard is busy")?;
    let mut pasted_file = app.pasted_file.lock().unwrap_or_else(|e| e.into_inner());
    // SAFETY: the open clipboard cannot be changed by another program.
    unsafe {
        if expected_seq.is_some_and(|seq| GetClipboardSequenceNumber() != seq) {
            return Ok(false);
        }
        if EmptyClipboard() == 0 {
            return Err("could not empty the clipboard".into());
        }
    }
    let file_ok = file
        .as_deref()
        .is_none_or(|path| set(CF_HDROP, &drop_files(path)));
    let effect_ok = file.is_none() || {
        // SAFETY: the Windows SDK constant is a NUL-terminated format name.
        let format = unsafe { RegisterClipboardFormatW(CFSTR_PREFERREDDROPEFFECT) };
        format != 0 && set(format, &DROPEFFECT_COPY.to_le_bytes())
    };
    let image_ok = image.is_none_or(|(format, bytes)| set(format, bytes));
    // SAFETY: plain query.
    let seq = unsafe { GetClipboardSequenceNumber() };
    app.self_seq
        .store(seq, std::sync::atomic::Ordering::Relaxed);
    *pasted_file = keep_open.filter(|_| file_ok).map(|handle| (seq, handle));
    if file_ok && effect_ok && image_ok {
        Ok(true)
    } else {
        Err("could not set clipboard data".into())
    }
}

pub fn put_text(app: &App, text: &str) -> Result<(), String> {
    let mut bytes: Vec<u8> = Vec::new();
    for c in text.encode_utf16().chain(Some(0)) {
        bytes.extend(c.to_le_bytes());
    }
    let _open = Open::acquire(app.hwnd() as HWND).ok_or("clipboard is busy")?;
    // SAFETY: clipboard is open.
    unsafe { EmptyClipboard() };
    let ok = set(CF_UNICODETEXT, &bytes);
    // SAFETY: plain query.
    app.self_seq.store(
        unsafe { GetClipboardSequenceNumber() },
        std::sync::atomic::Ordering::Relaxed,
    );
    if ok {
        Ok(())
    } else {
        Err("could not set clipboard data".into())
    }
}

/// Publish an optimized image or the original snapshot if the captured image is still current.
pub fn replace_image(
    app: &App,
    expected_seq: u32,
    path: &Path,
    as_file: bool,
) -> Result<bool, String> {
    if !as_file {
        let bytes = std::fs::read(path).map_err(|e| e.to_string())?;
        return write_image(
            app,
            Some(expected_seq),
            None,
            Some((png_format(), &bytes)),
            None,
        );
    }

    // Clipboard file drops reference the cache by path. Deny deletion until the clipboard changes.
    let mut file = OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
        .open(path)
        .map_err(|e| e.to_string())?;
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes).map_err(|e| e.to_string())?;
    let image = if let Some(dib) = bytes.strip_prefix(b"BM").and_then(|bmp| bmp.get(12..)) {
        let format = if dib.starts_with(&124u32.to_le_bytes()) {
            CF_DIBV5
        } else {
            CF_DIB
        };
        (format, dib)
    } else {
        (png_format(), bytes.as_slice())
    };
    write_image(app, Some(expected_seq), Some(path), Some(image), Some(file))
}

#[cfg(test)]
mod tests {
    use super::{
        ClipboardAction, ClipboardAction::*, decide_for_pictures, looks_tabular, utf16_text,
    };
    use crate::config::ClipboardMultiple;

    #[test]
    fn spreadsheet_cells_are_tabular() {
        assert!(looks_tabular("Name\tQty\r\nTea\t2\r\n")); // block of cells
        assert!(looks_tabular("Name\tQty\r\n")); // one row
        assert!(looks_tabular("a,b\r\n1,2\r\n")); // CSV rows
    }

    #[test]
    fn single_values_are_not_tabular() {
        assert!(!looks_tabular("https://example.com/cat.png"));
        assert!(!looks_tabular("42\r\n"));
        assert!(!looks_tabular(""));
        assert!(!looks_tabular("caption\r\n\r\n  \r\n"));
    }

    #[test]
    fn single_picture_is_compressed_automatically() {
        assert_eq!(decide_for_pictures(1, ClipboardMultiple::Ask, 3), Compress);
        assert_eq!(decide_for_pictures(1, ClipboardMultiple::Skip, 3), Compress);
    }

    #[test]
    fn several_pictures_ask_only_for_small_sets() {
        assert_eq!(decide_for_pictures(2, ClipboardMultiple::Ask, 3), Ask);
        assert_eq!(decide_for_pictures(3, ClipboardMultiple::Ask, 3), Ask);
        assert_eq!(
            decide_for_pictures(4, ClipboardMultiple::Ask, 3),
            ClipboardAction::Skip
        );
        assert_eq!(
            decide_for_pictures(50, ClipboardMultiple::Ask, 3),
            ClipboardAction::Skip
        );
    }

    #[test]
    fn skip_and_compress_settings_apply_to_several_pictures() {
        assert_eq!(
            decide_for_pictures(2, ClipboardMultiple::Skip, 3),
            ClipboardAction::Skip
        );
        assert_eq!(
            decide_for_pictures(2, ClipboardMultiple::Compress, 3),
            Compress
        );
        assert_eq!(
            decide_for_pictures(50, ClipboardMultiple::Compress, 3),
            Compress
        );
    }

    #[test]
    fn utf16_text_stops_at_nul() {
        let mut b = Vec::new();
        for u in "a\tb".encode_utf16().chain([0, 0x41]) {
            b.extend(u.to_le_bytes());
        }
        assert_eq!(utf16_text(&b), "a\tb");
    }
}
