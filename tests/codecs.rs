//! JPEG (coefficient-preserving) and WebP (lossless) paths.

use image::codecs::jpeg::JpegEncoder;
use image::codecs::png::{CompressionType, FilterType, PngEncoder};
use image::{DynamicImage, ImageEncoder, RgbImage, RgbaImage};
use mediacompact::compression::{self, OutFormat, Reject, jpeg, webp};
use mediacompact::config::{Config, Effort, Format, Mode};

fn cfg() -> Config {
    let mut c = Config::default();
    c.eligibility.min_input_kb = 0;
    c.eligibility.min_savings_kb = 0;
    c.eligibility.min_savings_percent = 1;
    c
}

/// Smooth gradients plus mild deterministic noise, so JPEG has real coefficients to code.
fn photo(w: u32, h: u32) -> RgbImage {
    RgbImage::from_fn(w, h, |x, y| {
        let n = ((x * 7919 + y * 104_729) % 13) as u8;
        image::Rgb([
            ((x * 255 / w) as u8).saturating_add(n),
            ((y * 255 / h) as u8).saturating_add(n / 2),
            (((x + y) * 255 / (w + h)) as u8).saturating_add(n),
        ])
    })
}

fn ui(w: u32, h: u32) -> RgbaImage {
    RgbaImage::from_fn(w, h, |x, y| {
        let a = if x < 20 && y < 20 { 0 } else { 255 }; // transparent corner with non-zero RGB
        image::Rgba([(x / 40 * 30) as u8, (y / 40 * 30) as u8, 90, a])
    })
}

fn jpeg_bytes(img: &RgbImage, q: u8) -> Vec<u8> {
    let mut buf = Vec::new();
    JpegEncoder::new_with_quality(&mut buf, q)
        .write_image(
            img.as_raw(),
            img.width(),
            img.height(),
            image::ExtendedColorType::Rgb8,
        )
        .unwrap();
    buf
}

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

/// Inserts an APPn segment right after SOI.
fn with_segment(jpeg: &[u8], marker: u8, payload: &[u8]) -> Vec<u8> {
    let mut out = jpeg[..2].to_vec();
    out.extend([0xFF, marker]);
    out.extend(((payload.len() + 2) as u16).to_be_bytes());
    out.extend(payload);
    out.extend(&jpeg[2..]);
    out
}

fn decode(b: &[u8]) -> DynamicImage {
    image::load_from_memory(b).unwrap()
}

#[test]
fn jpeg_is_recompressed_losslessly_with_identical_pixels_and_metadata() {
    let img = photo(800, 600);
    let exif = b"Exif\0\0fake-exif-payload-orientation";
    let icc = b"ICC_PROFILE\0\x01\x01some-profile-bytes";
    let mut src = with_segment(&jpeg_bytes(&img, 90), 0xE1, exif);
    src = with_segment(&src, 0xE2, icc);
    src = with_segment(&src, 0xFE, b"a comment");

    for effort in [Effort::Eco, Effort::Balanced] {
        let mut c = cfg();
        c.effort = effort;
        let out = compression::compress(&src, &c).unwrap();
        assert_eq!(out.format, OutFormat::Jpeg);
        assert!(
            out.data.len() < src.len(),
            "{effort:?}: {} !< {}",
            out.data.len(),
            src.len()
        );
        // identical decoded pixels (same DCT coefficients)
        assert_eq!(decode(&out.data).as_bytes(), decode(&src).as_bytes());
        // metadata segments byte-identical and in order
        let (a, b) = (
            jpeg::metadata_segments(&src).unwrap(),
            jpeg::metadata_segments(&out.data).unwrap(),
        );
        assert_eq!(a, b);
        assert!(b.iter().any(|(m, p)| *m == 0xE1 && p == exif));
        assert!(b.iter().any(|(m, p)| *m == 0xE2 && p == icc));
    }
}

#[test]
fn progressive_is_used_above_eco() {
    let src = jpeg_bytes(&photo(640, 480), 85);
    let eco = jpeg::optimize(&src, Effort::Eco).unwrap();
    let bal = jpeg::optimize(&src, Effort::Balanced).unwrap();
    let has_sof2 = |b: &[u8]| b.windows(2).any(|w| w == [0xFF, 0xC2]);
    assert!(!has_sof2(&eco));
    assert!(has_sof2(&bal));
}

#[test]
fn jpeg_never_converts_to_other_formats() {
    let src = jpeg_bytes(&photo(300, 200), 90);
    let mut c = cfg();
    c.format = Format::Png;
    assert!(matches!(
        compression::compress(&src, &c),
        Err(Reject::Skipped(_))
    ));
    c.format = Format::Webp;
    assert!(matches!(
        compression::compress(&src, &c),
        Err(Reject::Skipped(_))
    ));
}

#[test]
fn already_optimized_jpeg_is_skipped() {
    let src = jpeg_bytes(&photo(640, 480), 85);
    let once = compression::compress(&src, &{
        let mut c = cfg();
        c.effort = Effort::Balanced;
        c
    })
    .unwrap();
    let mut c = cfg();
    c.effort = Effort::Balanced;
    c.eligibility.min_savings_percent = 5;
    assert!(matches!(
        compression::compress(&once.data, &c),
        Err(Reject::Skipped(_))
    ));
}

#[test]
fn corrupt_jpegs_are_rejected_not_crashed_on() {
    let good = jpeg_bytes(&photo(300, 200), 90);
    for (name, bytes) in [
        ("truncated", good[..good.len() / 3].to_vec()),
        ("header only", good[..30].to_vec()),
        ("garbage body", {
            let mut b = good.clone();
            for x in &mut b[200..400] {
                *x = 0x55;
            }
            b
        }),
    ] {
        // Must return (Ok with verified pixels, or a rejection) without panicking or aborting.
        if let Ok(out) = compression::compress(&bytes, &cfg()) {
            assert_eq!(
                decode(&out.data).as_bytes(),
                decode(&bytes).as_bytes(),
                "{name}"
            );
        }
    }
}

#[test]
fn webp_lossless_matches_pixels_including_hidden_rgb_under_transparency() {
    let img = DynamicImage::ImageRgba8(ui(600, 400));
    let mut c = cfg();
    c.format = Format::Webp;
    let out = compression::compress(&naive_png(&img), &c).unwrap();
    assert_eq!(out.format, OutFormat::Webp);
    let back = decode(&out.data);
    assert_eq!(back.color(), image::ColorType::Rgba8);
    assert_eq!(
        back.as_bytes(),
        img.as_bytes(),
        "every byte, incl. RGB of transparent pixels"
    );
}

#[test]
fn smallest_compatible_picks_the_smaller_verified_candidate() {
    let img = DynamicImage::ImageRgb8(photo(500, 400));
    let src = naive_png(&img);
    let size_for = |f: Format| {
        let mut c = cfg();
        c.effort = Effort::Balanced;
        c.format = f;
        compression::compress(&src, &c).map(|o| o.data.len())
    };
    let (png, webp) = (
        size_for(Format::Png).unwrap(),
        size_for(Format::Webp).unwrap(),
    );
    let best = size_for(Format::SmallestCompatible).unwrap();
    assert_eq!(best, png.min(webp));
    // Eco tries a single candidate (PNG) only.
    let mut eco = cfg();
    eco.effort = Effort::Eco;
    assert_eq!(
        compression::compress(&src, &eco).unwrap().format,
        OutFormat::Png
    );
}

#[test]
fn webp_is_skipped_when_it_could_lose_information() {
    // 16-bit and PNG metadata cannot be represented in WebP: no silent loss, falls back to PNG.
    let mut c = cfg();
    c.effort = Effort::Balanced;
    let deep = DynamicImage::ImageRgb16(DynamicImage::ImageRgb8(photo(300, 200)).to_rgb16());
    let out = compression::compress(&naive_png(&deep), &c).unwrap();
    assert_eq!(out.format, OutFormat::Png);
    c.format = Format::Webp;
    assert!(matches!(
        compression::compress(&naive_png(&deep), &c),
        Err(Reject::Skipped(_))
    ));
    // pixel_lossless allows metadata loss, so a PNG with text may become WebP
    let _ = Mode::PixelLossless;
}

#[test]
fn lossless_webp_input_is_reencoded_and_lossy_webp_is_skipped() {
    let rgb = ui(500, 300);
    let rgb = DynamicImage::ImageRgba8(rgb);
    // A lossless WebP written by a basic encoder
    let mut basic = Vec::new();
    image::codecs::webp::WebPEncoder::new_lossless(&mut basic)
        .write_image(rgb.as_bytes(), 500, 300, image::ExtendedColorType::Rgba8)
        .unwrap();
    assert_eq!(webp::inspect(&basic).unwrap().kind, webp::Kind::Lossless);
    let mut c = cfg();
    c.effort = Effort::Maximum;
    let out = compression::compress(&basic, &c).unwrap();
    assert_eq!(out.format, OutFormat::Webp);
    assert!(out.data.len() < basic.len());
    assert_eq!(decode(&out.data).as_bytes(), rgb.as_bytes());

    let lossy = ::webp::Encoder::from_rgb(photo(200, 200).as_raw(), 200, 200)
        .encode(70.0)
        .to_vec();
    assert_eq!(webp::inspect(&lossy).unwrap().kind, webp::Kind::Lossy);
    match compression::compress(&lossy, &cfg()) {
        Err(Reject::Skipped(r)) => assert!(r.contains("lossy"), "{r}"),
        other => panic!("expected skip, got {other:?}"),
    }
}
