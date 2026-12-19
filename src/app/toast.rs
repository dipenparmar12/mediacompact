//! "Image optimized" notifications with a picture of the result, the way the Snipping Tool shows
//! what it captured: a native Windows toast with an inline image, the sizes before and after and
//! what was saved.
//!
//! Only this one notification carries a picture, and only when notifications are on. The
//! preview is a small PNG made from the optimized file right after the job (off the UI thread)
//! and kept in `<data>\previews`. Toasts share one tag, so the notification centre holds only
//! the latest result, and only the two newest previews are kept; the folder is emptied when the
//! app starts. Any failure (no preview, no toast support) falls back to the plain tray balloon.
//!
//! An unpackaged program needs an app identity to send toasts: a per-user
//! `HKCU\Software\Classes\AppUserModelId\MediaCompact.App` key with its display name and icon,
//! written the first time a toast is shown. The uninstaller removes it.

use crate::storage::log;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

pub const APP_ID: &str = "MediaCompact.App";
pub const APP_ID_KEY: &str = r"Software\Classes\AppUserModelId\MediaCompact.App";
pub const PREVIEW_DIR: &str = "previews";
pub const ICON_FILE: &str = "notification-icon.png";
/// The preview fits this box: about twice the toast's width, so it stays sharp at 200% scaling.
pub const PREVIEW_MAX: (u32, u32) = (728, 546);
/// Pictures above this many pixels get no preview: decoding them would cost too much memory.
pub const PREVIEW_MAX_PIXELS: u64 = 50_000_000;
const PREVIEW_PREFIX: &str = "preview-";
const PREVIEWS_KEPT: usize = 2;
/// Every result toast replaces the previous one in the notification centre.
const TAG: &str = "result";

/// A toast ready to show: its words and the preview file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Toast {
    pub title: String,
    /// Body lines under the title (Windows shows up to two).
    pub lines: Vec<String>,
    /// Small grey line at the bottom: the file name.
    pub attribution: String,
    pub image: PathBuf,
}

/// "1.2 MB → 300.0 KB · 75% smaller, saved 900.0 KB"
pub fn size_line(original: u64, optimized: u64, percent: f64) -> String {
    let human = super::win::human;
    format!(
        "{} → {} · {:.0}% smaller, saved {}",
        human(original),
        human(optimized),
        percent,
        human(original.saturating_sub(optimized)),
    )
}

pub fn xml_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            // Control characters other than tab and newline are not allowed in XML.
            c if c.is_control() && c != '\n' && c != '\t' => {}
            c => out.push(c),
        }
    }
    out
}

/// `C:\Users\Zoë\a b.png` → `file:///C:/Users/Zo%C3%AB/a%20b.png`
pub fn file_uri(path: &Path) -> String {
    let mut out = String::from("file:///");
    for b in path.to_string_lossy().bytes() {
        match b {
            b'\\' => out.push('/'),
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' | b'/' | b':' => {
                out.push(b as char)
            }
            b => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

/// The toast's XML: generic template, title, body lines, file name and the inline picture.
pub fn toast_xml(t: &Toast) -> String {
    let mut xml = String::from(r#"<toast><visual><binding template="ToastGeneric">"#);
    for line in std::iter::once(&t.title).chain(t.lines.iter().take(2)) {
        xml += &format!("<text>{}</text>", xml_escape(line));
    }
    if !t.attribution.is_empty() {
        xml += &format!(
            r#"<text placement="attribution">{}</text>"#,
            xml_escape(&t.attribution)
        );
    }
    xml += &format!(r#"<image src="{}"/>"#, xml_escape(&file_uri(&t.image)));
    xml += "</binding></visual></toast>";
    xml
}

pub fn preview_dir(data: &Path) -> PathBuf {
    data.join(PREVIEW_DIR)
}

/// Removes every preview (at start-up: no toast from an earlier run needs them any more).
pub fn clear_previews(data: &Path) {
    let _ = fs::remove_dir_all(preview_dir(data));
}

/// Keeps the `keep` newest previews in `dir` and deletes the rest. Only `preview-*.png` files
/// are touched. Names hold the time and a counter, so they sort oldest first.
pub fn prune_previews(dir: &Path, keep: usize) {
    let Ok(rd) = fs::read_dir(dir) else {
        return;
    };
    let mut names: Vec<String> = rd
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.starts_with(PREVIEW_PREFIX) && n.ends_with(".png"))
        .collect();
    names.sort_unstable_by(|a, b| b.cmp(a));
    for name in names.into_iter().skip(keep) {
        let _ = fs::remove_file(dir.join(name));
    }
}

/// Decodes `source`, shrinks it into [`PREVIEW_MAX`] and writes it as a PNG in `dir`.
/// Returns the preview's path. Older previews beyond the newest two are removed.
pub fn make_preview(source: &Path, dir: &Path) -> Result<PathBuf, String> {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    // The full-size picture is dropped as soon as the small one exists.
    let small = {
        let img = image::ImageReader::open(source)
            .and_then(|r| r.with_guessed_format())
            .map_err(|e| format!("cannot open the picture: {e}"))?
            .decode()
            .map_err(|e| format!("cannot read the picture: {e}"))?;
        if img.width() > PREVIEW_MAX.0 || img.height() > PREVIEW_MAX.1 {
            img.thumbnail(PREVIEW_MAX.0, PREVIEW_MAX.1)
        } else {
            img
        }
    };
    fs::create_dir_all(dir).map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis());
    let n = NEXT.fetch_add(1, Ordering::Relaxed);
    let path = dir.join(format!("{PREVIEW_PREFIX}{stamp:015}-{n:06}.png"));
    let mut out = Vec::new();
    {
        use image::ImageEncoder;
        let rgba = small.to_rgba8();
        image::codecs::png::PngEncoder::new_with_quality(
            &mut out,
            image::codecs::png::CompressionType::Fast,
            image::codecs::png::FilterType::Adaptive,
        )
        .write_image(
            rgba.as_raw(),
            rgba.width(),
            rgba.height(),
            image::ExtendedColorType::Rgba8,
        )
        .map_err(|e| format!("cannot encode the preview: {e}"))?;
    }
    fs::write(&path, out).map_err(|e| format!("cannot write the preview: {e}"))?;
    prune_previews(dir, PREVIEWS_KEPT);
    Ok(path)
}

/// Writes the app identity Windows needs before it accepts toasts from this program: display
/// name and icon under `HKCU\Software\Classes\AppUserModelId`. Done once per run.
fn register(data: &Path) -> Result<(), String> {
    static DONE: OnceLock<Result<(), String>> = OnceLock::new();
    DONE.get_or_init(|| {
        let icon = data.join(ICON_FILE);
        if let Err(e) = write_icon(&icon) {
            log::warn(&format!("notification icon not written: {e}"));
        }
        let mut values = vec![("DisplayName", "MediaCompact".to_string())];
        if icon.exists() {
            values.push(("IconUri", icon.display().to_string()));
        }
        set_key(APP_ID_KEY, &values)
    })
    .clone()
}

fn write_icon(path: &Path) -> Result<(), String> {
    let (size, rgba) = super::icon::rgba(super::TrayState::Idle);
    image::save_buffer(path, &rgba, size, size, image::ExtendedColorType::Rgba8)
        .map_err(|e| e.to_string())
}

fn set_key(path: &str, values: &[(&str, String)]) -> Result<(), String> {
    use super::win::wide;
    use windows_sys::Win32::System::Registry::{
        HKEY, HKEY_CURRENT_USER, KEY_WRITE, REG_OPTION_NON_VOLATILE, REG_SZ, RegCloseKey,
        RegCreateKeyExW, RegSetValueExW,
    };
    let p = wide(path);
    let mut h: HKEY = std::ptr::null_mut();
    // SAFETY: NUL-terminated key path, valid out-pointer; optional arguments are null.
    let code = unsafe {
        RegCreateKeyExW(
            HKEY_CURRENT_USER,
            p.as_ptr(),
            0,
            std::ptr::null(),
            REG_OPTION_NON_VOLATILE,
            KEY_WRITE,
            std::ptr::null(),
            &mut h,
            std::ptr::null_mut(),
        )
    };
    if code != 0 {
        return Err(format!("cannot create the app identity key (error {code})"));
    }
    let mut result = Ok(());
    for (name, value) in values {
        let (n, v) = (wide(name), wide(value));
        // SAFETY: valid key handle; data is a NUL-terminated UTF-16 string of the stated length.
        let code = unsafe {
            RegSetValueExW(
                h,
                n.as_ptr(),
                0,
                REG_SZ,
                v.as_ptr().cast(),
                (v.len() * 2) as u32,
            )
        };
        if code != 0 {
            result = Err(format!("cannot write {name} (error {code})"));
        }
    }
    // SAFETY: the handle was opened above.
    unsafe { RegCloseKey(h) };
    result
}

/// What became of a toast.
#[derive(Debug, PartialEq, Eq)]
pub enum Shown {
    Shown,
    /// The user (or a policy) turned this app's notifications off in Windows: show nothing.
    TurnedOff,
}

/// Shows the toast. Call on a thread with COM initialised (the tray's UI thread).
pub fn show(t: &Toast, data: &Path) -> Result<Shown, String> {
    use windows::Data::Xml::Dom::XmlDocument;
    use windows::UI::Notifications::{
        NotificationSetting, ToastNotification, ToastNotificationManager,
    };
    use windows::core::HSTRING;
    register(data)?;
    fn e(what: &'static str) -> impl Fn(windows::core::Error) -> String {
        move |err| format!("{what}: {err}")
    }
    let notifier = ToastNotificationManager::CreateToastNotifierWithId(&HSTRING::from(APP_ID))
        .map_err(e("no toast notifier"))?;
    if let Ok(setting) = notifier.Setting()
        && setting != NotificationSetting::Enabled
    {
        return Ok(Shown::TurnedOff);
    }
    let doc = XmlDocument::new().map_err(e("no XML document"))?;
    doc.LoadXml(&HSTRING::from(toast_xml(t)))
        .map_err(e("toast XML rejected"))?;
    let toast = ToastNotification::CreateToastNotification(&doc).map_err(e("toast not created"))?;
    let _ = toast.SetTag(&HSTRING::from(TAG));
    notifier.Show(&toast).map_err(e("toast not shown"))?;
    Ok(Shown::Shown)
}
