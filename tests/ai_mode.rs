//! The opt-in AI-optimized mode: shrinks large images, keeps its own suffix, is never lossless.

use image::codecs::png::{CompressionType, FilterType, PngEncoder};
use image::{DynamicImage, ImageEncoder, RgbImage, RgbaImage};
use mediacompact::compression::{self, OutFormat, Reject};
use mediacompact::config::{Config, Mode};
use mediacompact::job::{JobOptions, process_file};
use std::fs;

fn cfg() -> Config {
    let mut c = Config {
        mode: Mode::AiOptimized,
        ..Config::default()
    };
    c.eligibility.min_input_kb = 0;
    c.eligibility.min_savings_kb = 0;
    c
}

fn png(img: &DynamicImage) -> Vec<u8> {
    let mut buf = Vec::new();
    PngEncoder::new_with_quality(&mut buf, CompressionType::Fast, FilterType::NoFilter)
        .write_image(
            img.as_bytes(),
            img.width(),
            img.height(),
            img.color().into(),
        )
        .unwrap();
    buf
}

fn big() -> DynamicImage {
    DynamicImage::ImageRgb8(RgbImage::from_fn(3000, 2000, |x, y| {
        image::Rgb([(x / 12) as u8, (y / 8) as u8, ((x + y) / 20) as u8])
    }))
}

#[test]
fn large_images_are_shrunk_to_the_configured_edge_keeping_the_aspect_ratio() {
    let out = compression::compress(&png(&big()), &cfg()).unwrap();
    assert_eq!(out.format, OutFormat::Png);
    assert_eq!((out.width, out.height), (1568, 1045));
    let decoded = image::load_from_memory(&out.data).unwrap();
    assert_eq!((decoded.width(), decoded.height()), (1568, 1045));

    let mut c = cfg();
    c.ai.max_edge = 800;
    let small = compression::compress(&png(&big()), &c).unwrap();
    assert_eq!((small.width, small.height), (800, 533));
    assert!(small.data.len() < out.data.len());
}

#[test]
fn images_that_already_fit_are_left_alone_and_alpha_survives() {
    let fits = DynamicImage::ImageRgb8(RgbImage::from_fn(1200, 800, |x, _| {
        image::Rgb([(x / 5) as u8, 9, 9])
    }));
    assert!(
        matches!(compression::compress(&png(&fits), &cfg()), Err(Reject::Skipped(r)) if r.contains("already within"))
    );

    let rgba = DynamicImage::ImageRgba8(RgbaImage::from_fn(2400, 1600, |x, y| {
        image::Rgba([
            (x / 10) as u8,
            (y / 7) as u8,
            50,
            if x < 800 { 0 } else { 255 },
        ])
    }));
    let out = compression::compress(&png(&rgba), &cfg()).unwrap();
    let decoded = image::load_from_memory(&out.data).unwrap();
    assert!(decoded.color().has_alpha(), "transparency is kept");
    assert_eq!(decoded.width(), 1568);
}

#[test]
fn outputs_carry_the_ai_suffix_and_never_the_lossless_one_and_the_original_is_untouched() {
    let dir = std::env::temp_dir().join(format!("mediacompact-ai-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let src = dir.join("screenshot.png");
    let bytes = png(&big());
    fs::write(&src, &bytes).unwrap();
    let c = cfg();
    let report = process_file(
        &src,
        &JobOptions {
            cfg: &c,
            out_dir: None,
            dry_run: false,
            force: false,
        },
    );
    assert_eq!(report.status, "compressed", "{:?}", report.reason);
    assert!(dir.join("screenshot_ai_optimized.png").exists());
    assert!(!dir.join("screenshot_compressed.png").exists());
    assert_eq!(fs::read(&src).unwrap(), bytes);
    // An AI output is never fed back in.
    let again = process_file(
        &dir.join("screenshot_ai_optimized.png"),
        &JobOptions {
            cfg: &c,
            out_dir: None,
            dry_run: false,
            force: false,
        },
    );
    assert_eq!(again.status, "skipped");
    // and a lossless run of the same file is a different settings fingerprint
    assert_ne!(Config::default().fingerprint(), c.fingerprint());
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn ai_mode_parses_from_config_cli_and_rules() {
    let cfg = Config::parse(r#"{"mode": "ai_optimized", "ai": {"max_edge": 1024}}"#).unwrap();
    assert_eq!((cfg.mode, cfg.ai.max_edge), (Mode::AiOptimized, 1024));
    assert!(Config::parse(r#"{"ai": {"max_edge": 10}}"#).is_err());
    assert_eq!(Mode::parse("ai"), Some(Mode::AiOptimized));
    assert_eq!(Mode::parse("strict"), Some(Mode::StrictLossless));
    let rule =
        Config::parse(r#"{"folders": [{"path": "D:\\x", "mode": "ai_optimized"}]}"#).unwrap();
    assert_eq!(rule.folders[0].apply(&rule).mode, Mode::AiOptimized);
}
