use image::codecs::bmp::BmpEncoder;
use image::codecs::png::{CompressionType, FilterType, PngEncoder};
use image::{DynamicImage, ImageEncoder, RgbImage, RgbaImage};
use mediacompact::compression::{self, OutFormat, Reject};
use mediacompact::config::{Config, Effort, Mode};
use mediacompact::job::{JobOptions, process_file};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};

struct TempDir(PathBuf);

impl TempDir {
    fn new(name: &str) -> Self {
        let p =
            std::env::temp_dir().join(format!("mediacompact-test-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&p);
        fs::create_dir_all(&p).unwrap();
        Self(p)
    }
    fn path(&self, f: &str) -> PathBuf {
        self.0.join(f)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// Eligibility thresholds relaxed so small synthetic images qualify.
fn test_cfg() -> Config {
    let mut c = Config::default();
    c.eligibility.min_input_kb = 0;
    c.eligibility.min_savings_kb = 0;
    // These tests exercise the PNG path and expect .png names; Balanced and other profiles
    // are selected explicitly where tested.
    c.effort = Effort::Eco;
    c
}

fn rgb_image(w: u32, h: u32) -> RgbImage {
    RgbImage::from_fn(w, h, |x, y| {
        // Flat UI-like regions with some gradient, as in a screenshot.
        let band = ((x / 40) + (y / 40)) % 3;
        image::Rgb([(band * 80) as u8, (x / 4) as u8, (y / 4) as u8])
    })
}

fn rgba_image(w: u32, h: u32) -> RgbaImage {
    RgbaImage::from_fn(w, h, |x, y| {
        let a = if (x / 50 + y / 50) % 2 == 0 { 255 } else { 128 };
        image::Rgba([(x / 3) as u8, (y / 3) as u8, ((x + y) / 6) as u8, a])
    })
}

/// A deliberately unoptimized PNG (no filtering, fast deflate).
fn naive_png(img: &DynamicImage) -> Vec<u8> {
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

fn decode(bytes: &[u8]) -> DynamicImage {
    image::load_from_memory(bytes).unwrap()
}

fn crc32(data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &b in data {
        crc ^= u32::from(b);
        for _ in 0..8 {
            crc = if crc & 1 != 0 {
                (crc >> 1) ^ 0xEDB8_8320
            } else {
                crc >> 1
            };
        }
    }
    !crc
}

/// Inserts a chunk right after IHDR.
fn insert_chunk(png: &[u8], ty: &[u8; 4], data: &[u8]) -> Vec<u8> {
    let at = 8 + 12 + 13;
    let mut out = png[..at].to_vec();
    out.extend((data.len() as u32).to_be_bytes());
    let mut body = ty.to_vec();
    body.extend(data);
    out.extend(&body);
    out.extend(crc32(&body).to_be_bytes());
    out.extend(&png[at..]);
    out
}

fn chunk_types(png: &[u8]) -> Vec<String> {
    mediacompact::compression::png::chunk_types(png)
        .unwrap()
        .iter()
        .map(|t| String::from_utf8_lossy(t).into_owned())
        .collect()
}

fn run(
    path: &Path,
    cfg: &Config,
    out_dir: Option<&Path>,
    dry_run: bool,
) -> mediacompact::job::Report {
    process_file(
        path,
        &JobOptions {
            cfg,
            out_dir,
            dry_run,
            force: false,
        },
    )
}

#[test]
fn png_rgb_is_compressed_verified_and_original_untouched() {
    let dir = TempDir::new("png-rgb");
    let src = dir.path("shot.png");
    let img = DynamicImage::ImageRgb8(rgb_image(600, 400));
    fs::write(&src, naive_png(&img)).unwrap();
    let before = fs::read(&src).unwrap();

    let report = run(&src, &test_cfg(), None, false);
    assert_eq!(report.status, "compressed", "{:?}", report.reason);
    assert!(report.verified);

    assert_eq!(
        fs::read(&src).unwrap(),
        before,
        "original must stay byte-identical"
    );
    let out = fs::read(dir.path("shot_compressed.png")).unwrap();
    assert!(out.len() < before.len());
    let decoded = decode(&out);
    assert_eq!(decoded.color(), img.color());
    assert_eq!(decoded.as_bytes(), img.as_bytes());
    assert!(!fs::read_dir(&dir.0).unwrap().any(|e| {
        e.unwrap()
            .file_name()
            .to_string_lossy()
            .ends_with(".mediacompact-tmp")
    }));
}

#[test]
fn png_rgba_alpha_is_preserved() {
    let img = DynamicImage::ImageRgba8(rgba_image(500, 300));
    let out = compression::compress(&naive_png(&img), &test_cfg()).unwrap();
    let decoded = decode(&out.data);
    assert_eq!(decoded.color(), img.color());
    assert_eq!(decoded.as_bytes(), img.as_bytes());
}

#[test]
fn png_16_bit_is_preserved() {
    let img = DynamicImage::ImageRgb16(DynamicImage::ImageRgb8(rgb_image(300, 200)).to_rgb16());
    let out = compression::compress(&naive_png(&img), &test_cfg()).unwrap();
    let decoded = decode(&out.data);
    assert_eq!(decoded.color(), img.color());
    assert_eq!(decoded.as_bytes(), img.as_bytes());
}

#[test]
fn bmp_24_bit_converts_to_identical_png() {
    let img = DynamicImage::ImageRgb8(rgb_image(400, 300));
    let mut bmp = Vec::new();
    BmpEncoder::new(&mut bmp)
        .write_image(img.as_bytes(), 400, 300, img.color().into())
        .unwrap();
    let out = compression::compress(&bmp, &test_cfg()).unwrap();
    assert!(out.data.len() < bmp.len());
    let decoded = decode(&out.data);
    assert_eq!((decoded.width(), decoded.height()), (400, 300));
    assert_eq!(decoded.as_bytes(), img.as_bytes());
}

#[test]
fn bmp_32_bit_alpha_handling_matches_source() {
    // Whatever the BMP decoder reports for a 32-bit BMP, the PNG must show the same pixels.
    for alpha in [0u8, 255] {
        let mut rgba = rgba_image(300, 200);
        rgba.pixels_mut().for_each(|p| p.0[3] = alpha);
        let img = DynamicImage::ImageRgba8(rgba);
        let mut bmp = Vec::new();
        BmpEncoder::new(&mut bmp)
            .write_image(img.as_bytes(), 300, 200, img.color().into())
            .unwrap();
        let source = image::load_from_memory_with_format(&bmp, image::ImageFormat::Bmp).unwrap();
        let out = compression::compress(&bmp, &test_cfg()).unwrap();
        let decoded = decode(&out.data);
        assert_eq!(decoded.color(), source.color(), "alpha={alpha}");
        assert_eq!(decoded.as_bytes(), source.as_bytes(), "alpha={alpha}");
    }
}

#[test]
fn already_optimized_output_is_skipped() {
    let img = DynamicImage::ImageRgb8(rgb_image(600, 400));
    let first = compression::compress(&naive_png(&img), &test_cfg()).unwrap();
    match compression::compress(&first.data, &test_cfg()) {
        Err(Reject::Skipped(_)) => {}
        other => panic!("expected skip, got {other:?}"),
    }
}

#[test]
fn default_eligibility_skips_small_files() {
    let img = DynamicImage::ImageRgb8(rgb_image(64, 64));
    match compression::compress(&naive_png(&img), &Config::default()) {
        Err(Reject::Skipped(r)) => assert!(r.contains("smaller than"), "{r}"),
        other => panic!("expected skip, got {other:?}"),
    }
}

#[test]
fn output_never_overwrites_existing_files() {
    let dir = TempDir::new("collision");
    let src = dir.path("shot.png");
    fs::write(
        &src,
        naive_png(&DynamicImage::ImageRgb8(rgb_image(600, 400))),
    )
    .unwrap();
    // An unrelated file already occupies the default output name.
    fs::write(dir.path("shot_compressed.png"), b"unrelated").unwrap();

    let report = run(&src, &test_cfg(), None, false);
    assert_eq!(report.status, "compressed", "{:?}", report.reason);
    assert_eq!(
        fs::read(dir.path("shot_compressed.png")).unwrap(),
        b"unrelated"
    );
    assert!(dir.path("shot_compressed (1).png").exists());
    assert!(report.output.unwrap().ends_with("shot_compressed (1).png"));
}

#[test]
fn own_outputs_are_not_compressed_again() {
    let dir = TempDir::new("own");
    let f = dir.path("shot_compressed.png");
    fs::write(&f, naive_png(&DynamicImage::ImageRgb8(rgb_image(600, 400)))).unwrap();
    assert_eq!(run(&f, &test_cfg(), None, false).status, "skipped");
    let n = dir.path("shot_compressed (2).png");
    fs::write(&n, b"x").unwrap();
    assert_eq!(run(&n, &test_cfg(), None, false).status, "skipped");
}

#[test]
fn dry_run_writes_nothing() {
    let dir = TempDir::new("dry");
    let src = dir.path("shot.png");
    fs::write(
        &src,
        naive_png(&DynamicImage::ImageRgb8(rgb_image(600, 400))),
    )
    .unwrap();
    let report = run(&src, &test_cfg(), None, true);
    assert_eq!(report.status, "compressed");
    assert!(report.output.is_none() && report.output_bytes.is_some());
    assert_eq!(fs::read_dir(&dir.0).unwrap().count(), 1);
}

#[test]
fn dedicated_output_directory_is_created() {
    let dir = TempDir::new("outdir");
    let src = dir.path("shot.png");
    fs::write(
        &src,
        naive_png(&DynamicImage::ImageRgb8(rgb_image(600, 400))),
    )
    .unwrap();
    let out_dir = dir.path("optimized");
    let report = run(&src, &test_cfg(), Some(&out_dir), false);
    assert_eq!(report.status, "compressed", "{:?}", report.reason);
    assert!(out_dir.join("shot_compressed.png").exists());
}

#[test]
fn malformed_inputs_are_rejected_without_touching_the_source() {
    let dir = TempDir::new("malformed");
    let good = naive_png(&DynamicImage::ImageRgb8(rgb_image(600, 400)));

    let cases: Vec<(&str, Vec<u8>)> = vec![
        ("truncated.png", good[..good.len() / 2].to_vec()),
        ("garbage.png", vec![0xAB; 5000]),
        (
            "sig_only.png",
            mediacompact::compression::png::SIGNATURE.to_vec(),
        ),
        (
            "bad_bmp.bmp",
            b"BM\x00\x00\x00\x00garbage garbage garbage".to_vec(),
        ),
    ];
    for (name, bytes) in cases {
        let p = dir.path(name);
        fs::write(&p, &bytes).unwrap();
        let report = run(&p, &test_cfg(), None, false);
        assert!(
            matches!(report.status.as_str(), "error" | "skipped"),
            "{name}: {}",
            report.status
        );
        assert!(report.output.is_none(), "{name}");
        assert_eq!(fs::read(&p).unwrap(), bytes, "{name}");
    }
    assert_eq!(
        fs::read_dir(&dir.0).unwrap().count(),
        4,
        "no outputs or temp files"
    );
}

#[test]
fn dimension_bomb_is_rejected_before_decoding() {
    // A valid-looking header claiming 60000x60000 pixels, followed by almost no data.
    let mut png = naive_png(&DynamicImage::ImageRgb8(rgb_image(100, 100)));
    png[16..20].copy_from_slice(&60_000u32.to_be_bytes());
    png[20..24].copy_from_slice(&60_000u32.to_be_bytes());
    let crc = crc32(&png[12..29]);
    png[29..33].copy_from_slice(&crc.to_be_bytes());
    match compression::compress(&png, &test_cfg()) {
        Err(Reject::Skipped(r)) => assert!(r.contains("MP limit"), "{r}"),
        other => panic!("expected megapixel skip, got {other:?}"),
    }
}

#[test]
fn memory_budget_defers_large_jobs() {
    let mut cfg = test_cfg();
    cfg.resources.memory_mb = 16;
    let img = DynamicImage::ImageRgb8(rgb_image(2000, 1500)); // 9 MB decoded, ~27 MB peak
    match compression::compress(&naive_png(&img), &cfg) {
        Err(Reject::Deferred(r)) => assert!(r.contains("memory budget"), "{r}"),
        other => panic!("expected deferral, got {other:?}"),
    }
}

#[test]
fn strict_mode_keeps_metadata_chunks_and_pixel_mode_may_strip_them() {
    let img = DynamicImage::ImageRgb8(rgb_image(600, 400));
    let with_text = insert_chunk(&naive_png(&img), b"tEXt", b"Comment\0hello");

    let strict = compression::compress(&with_text, &test_cfg()).unwrap();
    assert!(chunk_types(&strict.data).contains(&"tEXt".to_string()));
    assert_eq!(decode(&strict.data).as_bytes(), img.as_bytes());

    let mut cfg = test_cfg();
    cfg.mode = Mode::PixelLossless;
    let relaxed = compression::compress(&with_text, &cfg).unwrap();
    assert!(!chunk_types(&relaxed.data).contains(&"tEXt".to_string()));
    assert_eq!(decode(&relaxed.data).as_bytes(), img.as_bytes());
}

#[test]
fn pixel_lossless_may_change_representation_but_not_pixels() {
    // RGBA with fully opaque alpha can legally become RGB in pixel-lossless mode.
    let mut rgba = rgba_image(500, 300);
    rgba.pixels_mut().for_each(|p| p.0[3] = 255);
    let img = DynamicImage::ImageRgba8(rgba);
    let mut cfg = test_cfg();
    cfg.mode = Mode::PixelLossless;
    let out = compression::compress(&naive_png(&img), &cfg).unwrap();
    assert_eq!(
        decode(&out.data).to_rgba16().as_raw(),
        img.to_rgba16().as_raw()
    );
}

#[test]
fn animated_png_is_skipped_not_flattened() {
    let img = DynamicImage::ImageRgb8(rgb_image(600, 400));
    let apng = insert_chunk(&naive_png(&img), b"acTL", &[0, 0, 0, 2, 0, 0, 0, 0]);
    match compression::compress(&apng, &test_cfg()) {
        Err(Reject::Skipped(r)) => assert!(r.contains("animated"), "{r}"),
        other => panic!("expected skip, got {other:?}"),
    }
}

#[test]
fn bmp_with_embedded_profile_is_skipped() {
    // Minimal V5 header (124 bytes) with bV5CSType = 'MBED'; the decoder never sees it.
    let mut bmp = vec![0u8; 14 + 124 + 16];
    bmp[0..2].copy_from_slice(b"BM");
    bmp[14..18].copy_from_slice(&124u32.to_le_bytes());
    bmp[70..74].copy_from_slice(&0x4D42_4544u32.to_le_bytes());
    match compression::compress(&bmp, &test_cfg()) {
        Err(Reject::Skipped(r)) => assert!(r.contains("colour profile"), "{r}"),
        other => panic!("expected skip, got {other:?}"),
    }
}

#[test]
fn directories_and_missing_files_are_errors() {
    let dir = TempDir::new("notfile");
    let report = run(&dir.0, &test_cfg(), None, false);
    assert_eq!(report.status, "error");
    let missing = run(&dir.path("nope.png"), &test_cfg(), None, false);
    assert_eq!(missing.status, "error");
}

#[test]
fn screenshot_style_32_bit_bmp_with_unused_alpha_stays_opaque() {
    // Windows screenshot tools write 32bpp BI_RGB where the 4th byte is unused (often 0).
    // The PNG must not turn that into transparency.
    let (w, h) = (300u32, 200u32);
    let mut bmp = b"BM".to_vec();
    bmp.extend((14 + 40 + w * h * 4).to_le_bytes());
    bmp.extend([0u8; 4]);
    bmp.extend((14u32 + 40).to_le_bytes());
    bmp.extend(40u32.to_le_bytes());
    bmp.extend((w as i32).to_le_bytes());
    bmp.extend((h as i32).to_le_bytes());
    bmp.extend(1u16.to_le_bytes());
    bmp.extend(32u16.to_le_bytes());
    bmp.extend(0u32.to_le_bytes()); // BI_RGB
    bmp.extend((w * h * 4).to_le_bytes());
    bmp.extend([0u8; 16]);
    for i in 0..w * h {
        bmp.extend([(i % 7) as u8 * 30, 60, ((i / w) % 5) as u8 * 40, 0]);
    }
    let out = compression::compress(&bmp, &test_cfg()).unwrap();
    let decoded = decode(&out.data);
    assert_eq!(
        decoded.color(),
        image::ColorType::Rgb8,
        "unused alpha must not become transparency"
    );
}

#[test]
fn reduced_memory_estimate_counts_forty_bytes_per_pixel() {
    let mut cfg = test_cfg();
    cfg.mode = Mode::Reduced;
    cfg.resources.memory_mb = 50;
    let img = DynamicImage::ImageRgb8(RgbImage::from_pixel(1000, 1000, image::Rgb([80, 120, 160])));
    match compression::compress(&naive_png(&img), &cfg) {
        Err(Reject::Deferred(r)) => assert!(r.contains("memory budget"), "{r}"),
        other => panic!("expected deferral at 40 bytes per pixel, got {other:?}"),
    }
}

#[test]
fn strict_metadata_verification_compares_chunk_contents_and_order() {
    use mediacompact::compression::png;
    let img = DynamicImage::ImageRgb8(rgb_image(600, 400));
    let base = naive_png(&img);
    let one = insert_chunk(&base, b"tEXt", b"Comment\0one");
    let two = insert_chunk(&base, b"tEXt", b"Comment\0two");
    let a = png::ancillary_chunks(&one).unwrap();
    let b = png::ancillary_chunks(&two).unwrap();
    assert!(png::check_ancillary_preserved(&a, &a).is_ok());
    let err = png::check_ancillary_preserved(&a, &b).unwrap_err();
    assert!(err.contains("content differs"), "{err}");
    let missing = png::ancillary_chunks(&base).unwrap();
    assert!(png::check_ancillary_preserved(&a, &missing).is_err());
}

#[test]
fn adaptive_effort_picks_a_format_and_keeps_pixels_exact() {
    let img = DynamicImage::ImageRgb8(rgb_image(600, 400));
    let mut cfg = test_cfg();
    cfg.effort = Effort::Adaptive;
    let out = compression::compress(&naive_png(&img), &cfg).unwrap();
    assert_eq!(out.format, OutFormat::Webp);
    assert_eq!(
        decode(&out.data).to_rgba16().as_raw(),
        img.to_rgba16().as_raw()
    );
    assert_eq!(Effort::parse("adaptive"), Some(Effort::Adaptive));
    assert_eq!(Effort::parse("smart"), Some(Effort::Adaptive));
}

/// Deterministic pseudo-random RGB noise, for the high-entropy classifier test.
fn noise_image(w: u32, h: u32) -> RgbImage {
    static SEED: AtomicU32 = AtomicU32::new(0x9E37_79B9);
    let mut s = SEED.load(Ordering::Relaxed);
    RgbImage::from_fn(w, h, |_, _| {
        s ^= s << 13;
        s ^= s >> 17;
        s ^= s << 5;
        SEED.store(s, Ordering::Relaxed);
        image::Rgb([s as u8, (s >> 8) as u8, (s >> 16) as u8])
    })
}

#[test]
fn content_analysis_separates_ui_screenshots_from_noise() {
    use mediacompact::compression::analysis::{ContentClass, analyze};
    let ui = DynamicImage::ImageRgb8(rgb_image(600, 400));
    let a = analyze(&ui);
    assert_eq!(a.class, ContentClass::Screenshot, "{a:?}");
    assert_eq!(a.effort(), Effort::Balanced);
    assert!(a.prefer_webp());

    let noise = DynamicImage::ImageRgb8(noise_image(256, 256));
    let n = analyze(&noise);
    assert_eq!(n.class, ContentClass::HighEntropy, "{n:?}");
    assert_eq!(n.effort(), Effort::Eco);
    assert!(!n.prefer_webp());
}
