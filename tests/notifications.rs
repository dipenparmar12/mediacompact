//! "Image optimized" notifications: the size line, the toast's XML and the preview pictures.
//! Showing a real toast needs a desktop session, so that part is checked by hand.

use mediacompact::app::toast::{self, Toast};
use std::fs;
use std::path::{Path, PathBuf};

fn temp(name: &str) -> PathBuf {
    let p = std::env::temp_dir().join(format!("mediacompact-toast-{}-{name}", std::process::id()));
    let _ = fs::remove_dir_all(&p);
    fs::create_dir_all(&p).unwrap();
    p
}

fn png(path: &Path, w: u32, h: u32) {
    let img = image::RgbaImage::from_fn(w, h, |x, y| {
        image::Rgba([(x % 256) as u8, (y % 256) as u8, 128, 255])
    });
    img.save(path).unwrap();
}

fn previews(dir: &Path) -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = fs::read_dir(dir)
        .map(|rd| rd.flatten().map(|e| e.path()).collect())
        .unwrap_or_default();
    v.sort();
    v
}

#[test]
fn size_line_shows_both_sizes_percent_and_bytes_saved() {
    assert_eq!(
        toast::size_line(1_258_291, 314_573, 75.0),
        "1.2 MB → 307.2 KB · 75% smaller, saved 921.6 KB"
    );
    // A bigger output never reports a negative saving.
    assert_eq!(
        toast::size_line(100, 120, 0.0),
        "100 B → 120 B · 0% smaller, saved 0 B"
    );
}

#[test]
fn xml_text_is_escaped() {
    assert_eq!(
        toast::xml_escape(r#"a&b <c> "d" 'e'"#),
        "a&amp;b &lt;c&gt; &quot;d&quot; &apos;e&apos;"
    );
    assert_eq!(toast::xml_escape("x\u{1}y\nz"), "xy\nz");
}

#[test]
fn file_uri_encodes_spaces_and_non_ascii() {
    assert_eq!(
        toast::file_uri(Path::new(r"C:\Users\Zoë\My Pics\a#1.png")),
        "file:///C:/Users/Zo%C3%AB/My%20Pics/a%231.png"
    );
}

#[test]
fn toast_xml_has_title_lines_name_and_inline_picture() {
    let t = Toast {
        title: "Image optimized".into(),
        lines: vec![
            "1 MB → 200 KB".into(),
            "Press Ctrl+V".into(),
            "never shown".into(),
        ],
        attribution: "shot <1>.png".into(),
        image: PathBuf::from(r"C:\data\previews\preview-1.png"),
    };
    let xml = toast::toast_xml(&t);
    assert!(xml.starts_with(r#"<toast><visual><binding template="ToastGeneric">"#));
    assert!(xml.contains(
        "<text>Image optimized</text><text>1 MB → 200 KB</text><text>Press Ctrl+V</text>"
    ));
    assert!(
        !xml.contains("never shown"),
        "Windows shows at most two body lines"
    );
    assert!(xml.contains(r#"<text placement="attribution">shot &lt;1&gt;.png</text>"#));
    assert!(xml.contains(r#"<image src="file:///C:/data/previews/preview-1.png"/>"#));
    assert!(xml.ends_with("</binding></visual></toast>"));
}

#[test]
fn preview_fits_the_box_and_keeps_the_aspect_ratio() {
    let dir = temp("fit");
    let src = dir.join("big.png");
    png(&src, 2000, 1000);
    let out = toast::make_preview(&src, &dir.join("previews")).unwrap();
    let (w, h) = image::image_dimensions(&out).unwrap();
    assert!(
        w <= toast::PREVIEW_MAX.0 && h <= toast::PREVIEW_MAX.1,
        "{w}x{h}"
    );
    assert_eq!(w, toast::PREVIEW_MAX.0);
    assert!((h as i64 - (w / 2) as i64).abs() <= 1, "{w}x{h}");
    // The source is left alone.
    assert_eq!(image::image_dimensions(&src).unwrap(), (2000, 1000));
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn small_pictures_are_not_enlarged() {
    let dir = temp("small");
    let src = dir.join("small.png");
    png(&src, 120, 80);
    let out = toast::make_preview(&src, &dir.join("previews")).unwrap();
    assert_eq!(image::image_dimensions(&out).unwrap(), (120, 80));
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn only_the_two_newest_previews_are_kept_and_other_files_are_left_alone() {
    let dir = temp("prune");
    let src = dir.join("s.png");
    png(&src, 50, 50);
    let pdir = dir.join("previews");
    fs::create_dir_all(&pdir).unwrap();
    fs::write(pdir.join("notes.txt"), "not ours").unwrap();
    let mut made = Vec::new();
    for _ in 0..4 {
        made.push(toast::make_preview(&src, &pdir).unwrap());
    }
    let left = previews(&pdir);
    assert!(left.contains(&pdir.join("notes.txt")));
    assert!(
        left.contains(&made[3]) && left.contains(&made[2]),
        "{left:?}"
    );
    assert!(
        !left.contains(&made[0]) && !left.contains(&made[1]),
        "{left:?}"
    );
    assert_eq!(left.len(), 3);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn clearing_removes_the_preview_folder() {
    let dir = temp("clear");
    let src = dir.join("s.png");
    png(&src, 10, 10);
    toast::make_preview(&src, &toast::preview_dir(&dir)).unwrap();
    assert!(toast::preview_dir(&dir).exists());
    toast::clear_previews(&dir);
    assert!(!toast::preview_dir(&dir).exists());
    assert!(src.exists());
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn an_unreadable_picture_gives_an_error_and_no_preview() {
    let dir = temp("bad");
    let src = dir.join("broken.png");
    fs::write(&src, b"not a picture").unwrap();
    let pdir = dir.join("previews");
    assert!(toast::make_preview(&src, &pdir).is_err());
    assert!(previews(&pdir).is_empty());
    assert!(toast::make_preview(&dir.join("missing.png"), &pdir).is_err());
    let _ = fs::remove_dir_all(&dir);
}
