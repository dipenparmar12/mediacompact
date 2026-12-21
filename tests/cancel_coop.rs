//! Cooperative cancellation inside the compression pipeline: once the cancel flag is set,
//! compression stops before producing output and the original file stays untouched.

use image::ImageEncoder;
use mediacompact::compression::{self, Reject};
use mediacompact::config::Config;
use std::fs;

#[test]
fn compression_stops_before_producing_output_when_cancelled() {
    let dir = std::env::temp_dir().join(format!("mediacompact-coop-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let src = dir.join("a.png");
    let img = image::DynamicImage::ImageRgb8(image::RgbImage::from_fn(600, 300, |x, y| {
        image::Rgb([(x / 30 * 20) as u8, (y / 30 * 20) as u8, 100])
    }));
    let mut buf = Vec::new();
    image::codecs::png::PngEncoder::new(&mut buf)
        .write_image(img.as_bytes(), 600, 300, img.color().into())
        .unwrap();
    fs::write(&src, &buf).unwrap();
    let mut cfg = Config::default();
    cfg.eligibility.min_input_kb = 0;
    cfg.eligibility.min_savings_kb = 0;

    compression::request_cancel();
    let result = compression::compress(&buf, &cfg);
    assert!(matches!(result, Err(Reject::Cancelled)), "{result:?}");
    // The source bytes are unchanged and no output exists.
    assert_eq!(fs::read(&src).unwrap(), buf);
    let names: Vec<String> = fs::read_dir(&dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(names, vec!["a.png".to_string()]);
    let _ = fs::remove_dir_all(dir);
}
