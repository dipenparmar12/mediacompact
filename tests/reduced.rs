//! Reduced-quality mode, the quantizer and quality metric, and name-based skipping.
#![allow(clippy::chunks_exact_to_as_chunks)]

use image::codecs::jpeg::JpegEncoder;
use image::codecs::png::{CompressionType, FilterType, PngEncoder};
use image::{DynamicImage, ImageEncoder, RgbImage, RgbaImage};
use mediacompact::compression::{self, OutFormat, jpeg, quant};
use mediacompact::config::{Config, Mode, target_psnr};
use mediacompact::job::{JobOptions, process_file};
use mediacompact::storage::output::{find_marker, generated_markers};
use std::fs;
use std::path::Path;

fn cfg(reduction: u32) -> Config {
    let mut c = Config {
        mode: Mode::Reduced,
        ..Config::default()
    };
    c.quality.reduction_percent = reduction;
    c.eligibility.min_input_kb = 0;
    c.eligibility.min_savings_kb = 0;
    c.eligibility.min_savings_percent = 1;
    c.resources.memory_mb = 512;
    c
}

/// Smooth colour with mild noise, like a photograph or a gradient-heavy screenshot.
fn photo(w: u32, h: u32) -> RgbImage {
    RgbImage::from_fn(w, h, |x, y| {
        // hash noise: a regular pattern would be trivially compressible losslessly
        let n = (x.wrapping_mul(2_654_435_761) ^ y.wrapping_mul(40_503))
            .wrapping_mul(2_246_822_519)
            >> 29;
        let n = n as u8;
        image::Rgb([
            ((x * 255 / w) as u8).saturating_add(n),
            ((y * 255 / h) as u8).saturating_add(n),
            (((x + y) * 255 / (w + h)) as u8).saturating_add(n),
        ])
    })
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

fn rgba_of(bytes: &[u8]) -> Vec<u8> {
    image::load_from_memory(bytes)
        .unwrap()
        .into_rgba8()
        .into_raw()
}

// ---------- quantizer and metric ----------

#[test]
fn psnr_is_99_for_identical_images_and_drops_as_error_grows() {
    let a: Vec<u8> = (0..4000).map(|i| (i * 7) as u8).collect();
    assert_eq!(quant::psnr_rgba(&a, &a), 99.0);
    let mut b = a.clone();
    b.iter_mut()
        .step_by(4)
        .for_each(|v| *v = v.saturating_add(3));
    let mut c = a.clone();
    c.iter_mut()
        .step_by(4)
        .for_each(|v| *v = v.saturating_add(30));
    assert!(quant::psnr_rgba(&a, &b) > quant::psnr_rgba(&a, &c));
    // fully transparent pixels: colour differences do not count
    let t1 = [10u8, 20, 30, 0, 50, 60, 70, 255];
    let t2 = [200u8, 100, 5, 0, 50, 60, 70, 255];
    assert_eq!(quant::psnr_rgba(&t1, &t2), 99.0);
}

#[test]
fn quantizer_respects_the_colour_limit_keeps_alpha_and_few_colour_images_stay_exact() {
    // two flat colours: lossless even with a tiny palette
    let mut flat = Vec::new();
    for i in 0..64 * 64 {
        flat.extend(if i % 64 < 32 {
            [200, 30, 30, 255]
        } else {
            [20, 40, 200, 255]
        });
    }
    let ix = quant::quantize(&flat, 64, 64, 4, 0.9);
    assert!(ix.palette.len() <= 4);
    assert!(quant::psnr_rgba(&flat, &quant::to_rgba(&ix)) > 60.0);

    // a gradient with transparency: palette limit holds, alpha survives, quality is sensible
    let mut grad = Vec::new();
    for y in 0..64u32 {
        for x in 0..64u32 {
            grad.extend([
                (x * 4) as u8,
                (y * 4) as u8,
                128,
                if x < 8 { 0 } else { 255 },
            ]);
        }
    }
    let ix = quant::quantize(&grad, 64, 64, 32, 0.85);
    assert!(ix.palette.len() <= 32);
    let back = quant::to_rgba(&ix);
    assert!(
        back.chunks_exact(4).take(8).all(|p| p[3] == 0),
        "transparent pixels stay transparent"
    );
    assert!(quant::psnr_rgba(&grad, &back) > 22.0);
    // more colours is never worse
    let p16 = quant::psnr_rgba(
        &grad,
        &quant::to_rgba(&quant::quantize(&grad, 64, 64, 16, 0.85)),
    );
    let p128 = quant::psnr_rgba(
        &grad,
        &quant::to_rgba(&quant::quantize(&grad, 64, 64, 128, 0.85)),
    );
    assert!(p128 > p16, "{p128} vs {p16}");
    // the palette PNG decodes to exactly what the quantizer says
    let decoded = rgba_of(&quant::encode_png(&ix).unwrap());
    assert_eq!(decoded, back);
}

#[test]
fn target_quality_floor_follows_the_reduction_percentage() {
    assert!((target_psnr(10) - 41.0).abs() < 1e-9);
    assert!((target_psnr(25) - 36.5).abs() < 1e-9);
    assert!((target_psnr(50) - 29.0).abs() < 1e-9);
    assert!(target_psnr(10) > target_psnr(30) && target_psnr(30) > target_psnr(90));
}

// ---------- the mode itself ----------

#[test]
fn reduced_png_is_much_smaller_and_never_below_the_quality_floor() {
    let img = DynamicImage::ImageRgb8(photo(640, 400));
    let src = png(&img);
    let src_px = img.to_rgba8().into_raw();
    let mut sizes = Vec::new();
    for reduction in [25, 50] {
        let out = compression::compress(&src, &cfg(reduction)).unwrap();
        assert!(
            out.lossy,
            "reduction {reduction} should have used a lossy method"
        );
        assert!(
            out.data.len() * 3 < src.len(),
            "{} vs {}",
            out.data.len(),
            src.len()
        );
        let psnr = quant::psnr_rgba(&src_px, &rgba_of(&out.data));
        assert!(
            psnr + 0.1 >= target_psnr(reduction),
            "{psnr} dB < floor at {reduction}%"
        );
        assert_eq!(
            out.psnr.map(|p| (p * 10.0).round()),
            Some((psnr * 10.0).round())
        );
        let decoded = image::load_from_memory(&out.data).unwrap();
        assert_eq!((decoded.width(), decoded.height()), (640, 400));
        sizes.push(out.data.len());
    }
    assert!(
        sizes[1] <= sizes[0],
        "a bigger reduction is never larger: {sizes:?}"
    );
}

#[test]
fn when_the_floor_cannot_be_met_the_result_falls_back_to_lossless_and_is_never_bigger() {
    // pure noise: no palette or lossy codec reaches 41 dB with fewer bytes
    let noise = RgbImage::from_fn(300, 300, |x, y| {
        let v =
            (x.wrapping_mul(2_654_435_761) ^ y.wrapping_mul(40_503)).wrapping_mul(2_246_822_519);
        image::Rgb([(v >> 8) as u8, (v >> 16) as u8, (v >> 24) as u8])
    });
    let img = DynamicImage::ImageRgb8(noise);
    let src = png(&img);
    match compression::compress(&src, &cfg(10)) {
        Ok(out) => {
            assert!(!out.lossy, "fell back to lossless");
            assert_eq!(
                image::load_from_memory(&out.data)
                    .unwrap()
                    .to_rgb8()
                    .as_raw(),
                img.to_rgb8().as_raw()
            );
            assert!(out.data.len() < src.len());
        }
        Err(compression::Reject::Skipped(_)) => {} // nothing smaller exists: also fine
        Err(e) => panic!("{e:?}"),
    }
}

#[test]
fn reduced_jpeg_keeps_exif_dimensions_and_the_floor() {
    let img = photo(800, 600);
    let mut buf = Vec::new();
    JpegEncoder::new_with_quality(&mut buf, 95)
        .write_image(img.as_raw(), 800, 600, image::ExtendedColorType::Rgb8)
        .unwrap();
    let exif = b"Exif\0\0orientation-marker";
    let mut src = buf[..2].to_vec();
    src.extend([0xFF, 0xE1]);
    src.extend(((exif.len() + 2) as u16).to_be_bytes());
    src.extend(exif);
    src.extend(&buf[2..]);
    let out = compression::compress(&src, &cfg(25)).unwrap();
    assert_eq!(out.format, OutFormat::Jpeg);
    assert!(
        out.lossy && out.data.len() * 2 < src.len(),
        "{} vs {}",
        out.data.len(),
        src.len()
    );
    let segs = jpeg::metadata_segments(&out.data).unwrap();
    assert!(
        segs.iter().any(|(m, p)| *m == 0xE1 && p == exif),
        "EXIF copied"
    );
    let psnr = quant::psnr_rgba(&rgba_of(&src), &rgba_of(&out.data));
    assert!(psnr + 0.1 >= target_psnr(25), "{psnr}");
}

#[test]
fn reduced_outputs_get_their_own_suffix_and_are_never_fed_back() {
    let dir = std::env::temp_dir().join(format!("mediacompact-red-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let src = dir.join("shot.png");
    let bytes = png(&DynamicImage::ImageRgb8(photo(640, 400)));
    fs::write(&src, &bytes).unwrap();
    let c = cfg(30);
    let opts = |force| JobOptions {
        cfg: &c,
        out_dir: None,
        dry_run: false,
        force,
    };
    let r = process_file(&src, &opts(false));
    assert_eq!(r.status, "compressed", "{:?}", r.reason);
    assert!(r.lossy && r.psnr.is_some());
    assert!(dir.join("shot_reduced.png").exists() || dir.join("shot_reduced.webp").exists());
    assert!(!dir.join("shot_compressed.png").exists());
    assert_eq!(fs::read(&src).unwrap(), bytes, "original untouched");
    let out = fs::read_dir(&dir)
        .unwrap()
        .flatten()
        .map(|e| e.path())
        .find(|p| p.to_string_lossy().contains("_reduced"))
        .unwrap();
    assert_eq!(process_file(&out, &opts(false)).status, "skipped");
    // a custom template without {suffix} still marks lossy output
    let mut c2 = cfg(30);
    c2.template = "{name}.small.{ext}".into();
    let r2 = process_file(
        &src,
        &JobOptions {
            cfg: &c2,
            out_dir: None,
            dry_run: false,
            force: false,
        },
    );
    assert!(
        r2.output.unwrap().contains("_reduced"),
        "lossy output keeps a distinguishing suffix"
    );
    let _ = fs::remove_dir_all(dir);
}

// ---------- "already compressed" names ----------

#[test]
fn names_that_say_compressed_are_recognized_as_whole_words() {
    let m = generated_markers(&Config::default());
    for yes in [
        "shot_compressed.png",
        "Shot_Compressed.PNG",
        "shot_compressed (1).png",
        "compressed_shot.png",
        "shot-compressed.png",
        "shot_compressed_final.png",
        "shot_ai_optimized.png",
        "shot_reduced.webp",
    ] {
        assert!(
            find_marker(Path::new(yes), &m).is_some(),
            "{yes} should be recognized"
        );
    }
    for no in [
        "shot.png",
        "Screenshot 2026-12-18 004042.png",
        "decompressed_data.png",
        "uncompressed.png",
        "recompressed.png",
        "reducedx.png",
    ] {
        assert!(
            find_marker(Path::new(no), &m).is_none(),
            "{no} must not be flagged"
        );
    }
}

#[test]
fn custom_templates_add_their_own_marker_words() {
    let mut c = Config {
        template: "{name}.optimized.{ext}".into(),
        ..Config::default()
    };
    c.folders.push(mediacompact::config::FolderRule {
        template: "small_{name}.{ext}".into(),
        ..mediacompact::config::FolderRule::new("D:\\x")
    });
    let m = generated_markers(&c);
    assert!(find_marker(Path::new("a.optimized.png"), &m).is_some());
    assert!(find_marker(Path::new("small_a.png"), &m).is_some());
    assert!(find_marker(Path::new("a.png"), &m).is_none());
}

#[test]
fn a_file_named_compressed_is_skipped_unless_forced() {
    let dir = std::env::temp_dir().join(format!("mediacompact-name-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let f = dir.join("report_compressed_v2.png");
    fs::write(&f, png(&DynamicImage::ImageRgb8(photo(500, 300)))).unwrap();
    let mut c = Config::default();
    c.eligibility.min_input_kb = 0;
    c.eligibility.min_savings_kb = 0;
    let r = process_file(
        &f,
        &JobOptions {
            cfg: &c,
            out_dir: None,
            dry_run: false,
            force: false,
        },
    );
    assert_eq!(r.status, "skipped");
    assert!(r.reason.unwrap().contains("compressed"));
    assert_eq!(
        fs::read_dir(&dir).unwrap().count(),
        1,
        "nothing was written"
    );
    let forced = process_file(
        &f,
        &JobOptions {
            cfg: &c,
            out_dir: None,
            dry_run: false,
            force: true,
        },
    );
    assert_eq!(forced.status, "compressed", "{:?}", forced.reason);
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn rgba_source_with_transparency_keeps_it_in_reduced_mode() {
    let img = DynamicImage::ImageRgba8(RgbaImage::from_fn(400, 300, |x, y| {
        image::Rgba([
            (x / 2) as u8,
            (y / 2) as u8,
            90,
            if x < 100 { 0 } else { 255 },
        ])
    }));
    let out = compression::compress(&png(&img), &cfg(30)).unwrap();
    let decoded = image::load_from_memory(&out.data).unwrap().into_rgba8();
    assert_eq!(decoded.get_pixel(10, 10)[3], 0);
    assert_eq!(decoded.get_pixel(300, 10)[3], 255);
}
