//! A stop request must end a job even when it arrives during worker start-up.

use image::codecs::png::{CompressionType, FilterType, PngEncoder};
use image::{DynamicImage, ImageEncoder, RgbImage};
use mediacompact::config::Config;
use mediacompact::worker::{self, Registry, Request};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Once;
use std::time::{Duration, Instant};

fn init() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        let _ = worker::EXE_OVERRIDE.set(PathBuf::from(env!("CARGO_BIN_EXE_mediacompact")));
    });
}

fn png_file(dir: &Path) -> PathBuf {
    let img = DynamicImage::ImageRgb8(RgbImage::from_fn(600, 300, |x, y| {
        image::Rgb([(x / 30 * 20) as u8, (y / 30 * 20) as u8, 100])
    }));
    let mut buf = Vec::new();
    PngEncoder::new_with_quality(&mut buf, CompressionType::Fast, FilterType::NoFilter)
        .write_image(img.as_bytes(), 600, 300, img.color().into())
        .unwrap();
    let p = dir.join("a.png");
    fs::write(&p, buf).unwrap();
    p
}

fn request(path: &Path) -> Request {
    let mut cfg = Config::default();
    cfg.eligibility.min_input_kb = 0;
    cfg.eligibility.min_savings_kb = 0;
    cfg.resources.cpu_defer_percent = 100;
    Request {
        path: path.to_path_buf(),
        cfg,
        out_dir: None,
        dry_run: false,
        force: false,
    }
}

#[test]
fn a_stop_before_the_worker_registers_cancels_the_run() {
    init();
    let dir = std::env::temp_dir().join(format!("mediacompact-cancel-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let src = png_file(&dir);
    let before = fs::read(&src).unwrap();
    let registry = Registry::default();

    // The stop arrives while the job is between the queue and its worker.
    assert!(!registry.cancel(&src));
    let started = Instant::now();
    let report = worker::run(&request(&src), &registry);
    assert_eq!(report.status, "cancelled", "{report:?}");
    assert!(started.elapsed() < Duration::from_secs(5));
    assert_eq!(fs::read(&src).unwrap(), before, "the source is untouched");

    // The stop applied only to that run: forgetting it lets the next run work.
    registry.forget(&src);
    let ok = worker::run(&request(&src), &registry);
    assert_eq!(ok.status, "compressed", "{:?}", ok.reason);

    let _ = fs::remove_dir_all(dir);
}
