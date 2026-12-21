//! Reduced-quality mode: trade a chosen amount of quality for much smaller files.
//!
//! For each output format the smallest setting that still reaches the quality floor
//! (`config::target_psnr(reduction)`) is found by a bounded search:
//!
//! * PNG: colour quantization to a palette (the technique TinyPNG uses), fewest colours that pass;
//! * JPEG: lowest quality setting that passes, re-encoded with mozjpeg, metadata copied;
//! * WebP: lowest lossy quality that passes.
//!
//! Every candidate (including one from the optional online service) is decoded again by an
//! independent decoder and measured against the original pixels before it can be used.

use super::{Compressed, Kind, OutFormat, Reject, jpeg, png, quant, sniff, webp};
use crate::config::{self, Config, Effort, Mode};
use crate::storage::log;
use image::{DynamicImage, ImageFormat};
use std::time::{Duration, Instant};

struct Cand {
    data: Vec<u8>,
    format: OutFormat,
    external: bool,
}

/// How many encode-and-measure rounds each search may spend.
fn rounds(effort: Effort) -> usize {
    match effort {
        Effort::Eco => 4,
        Effort::Balanced | Effort::Adaptive => 6,
        Effort::Maximum => 8,
    }
}

fn decode_rgba(data: &[u8], fmt: ImageFormat, w: u32, h: u32) -> Option<Vec<u8>> {
    let img = image::load_from_memory_with_format(data, fmt).ok()?;
    (img.width() == w && img.height() == h).then(|| img.into_rgba8().into_raw())
}

/// Fewest palette colours that still reach `target` dB.
fn search_png(
    rgba: &[u8],
    w: u32,
    h: u32,
    target: f64,
    cfg: &Config,
    deadline: Instant,
) -> Option<(Vec<u8>, f64)> {
    const LADDER: [usize; 13] = [256, 192, 128, 96, 64, 48, 32, 24, 16, 12, 8, 6, 4];
    let eval = |n: usize| {
        let ix = quant::quantize(rgba, w, h, n, 0.85);
        let p = quant::psnr_rgba(rgba, &quant::to_rgba(&ix));
        (ix, p)
    };
    let (mut best, mut best_p) = eval(LADDER[0]);
    if best_p < target {
        return None;
    }
    let (mut lo, mut hi, mut used) = (0usize, LADDER.len(), 1);
    while hi - lo > 1
        && used < rounds(cfg.effort)
        && Instant::now() < deadline
        && !super::is_cancelled()
    {
        let mid = (lo + hi) / 2;
        let (ix, p) = eval(LADDER[mid]);
        used += 1;
        if p >= target {
            (lo, best, best_p) = (mid, ix, p);
        } else {
            hi = mid;
        }
    }
    let png_bytes = quant::encode_png(&best).ok()?;
    let remaining = deadline.saturating_duration_since(Instant::now());
    if remaining.is_zero() {
        return None;
    }
    let packed =
        png::optimize(&png_bytes, cfg.effort, Mode::PixelLossless, remaining).ok()?;
    Some((packed, best_p))
}

/// Lowest quality setting in 20..=95 for which `encode` still reaches `target` dB.
fn search_quality(
    rgba: &[u8],
    target: f64,
    cfg: &Config,
    deadline: Instant,
    fmt: ImageFormat,
    (w, h): (u32, u32),
    mut encode: impl FnMut(u8) -> Option<Vec<u8>>,
) -> Option<(Vec<u8>, f64)> {
    let mut eval = |q: u8| {
        let bytes = encode(q)?;
        let p = quant::psnr_rgba(rgba, &decode_rgba(&bytes, fmt, w, h)?);
        Some((bytes, p))
    };
    let (mut best, mut best_p) = eval(95)?;
    if best_p < target {
        return None;
    }
    let (mut lo, mut hi, mut used) = (20u8, 95u8, 1);
    while lo < hi
        && used < rounds(cfg.effort)
        && Instant::now() < deadline
        && !super::is_cancelled()
    {
        let mid = lo + (hi - lo) / 2;
        used += 1;
        match eval(mid) {
            Some((b, p)) if p >= target => (hi, best, best_p) = (mid, b, p),
            _ => lo = mid + 1,
        }
    }
    Some((best, best_p))
}

/// Asks the optional online service for a result and keeps it only if it keeps the quality floor.
fn online(
    cfg: &Config,
    kind: Kind,
    input: &[u8],
    rgba: &[u8],
    (w, h): (u32, u32),
    target: f64,
) -> Option<Cand> {
    let ex = &cfg.external;
    if input.len() as u64 > u64::from(ex.max_upload_mb) * 1024 * 1024 {
        log::info("online service skipped: file is larger than the upload limit");
        return None;
    }
    let (mime, upload) = match kind {
        Kind::Png => ("image/png", input.to_vec()),
        Kind::Jpeg => ("image/jpeg", input.to_vec()),
        Kind::Webp => ("image/webp", input.to_vec()),
        Kind::Bmp => {
            use image::ImageEncoder;
            let mut buf = Vec::new();
            image::codecs::png::PngEncoder::new(&mut buf)
                .write_image(rgba, w, h, image::ExtendedColorType::Rgba8)
                .ok()?;
            ("image/png", buf)
        }
    };
    let got = match crate::external::shrink(ex, &upload, mime) {
        Ok(g) => g,
        Err(e) => {
            log::warn(&format!(
                "online service failed, using the local result: {e}"
            ));
            return None;
        }
    };
    let format = match sniff(&got) {
        Some(Kind::Png) => OutFormat::Png,
        Some(Kind::Jpeg) => OutFormat::Jpeg,
        Some(Kind::Webp) => OutFormat::Webp,
        _ => {
            log::warn("online service returned something that is not PNG, JPEG or WebP");
            return None;
        }
    };
    let img_fmt = match format {
        OutFormat::Png => ImageFormat::Png,
        OutFormat::Jpeg => ImageFormat::Jpeg,
        OutFormat::Webp => ImageFormat::WebP,
    };
    let psnr = quant::psnr_rgba(rgba, &decode_rgba(&got, img_fmt, w, h)?);
    if psnr < target {
        log::info(&format!(
            "online result discarded: {psnr:.1} dB is below the {target:.1} dB floor"
        ));
        return None;
    }
    Some(Cand {
        data: got,
        format,
        external: true,
    })
}

/// `Ok(None)` means no reduced-quality result beat the original: the caller falls back to lossless.
pub(super) fn compress_reduced(
    img: DynamicImage,
    kind: Kind,
    input: &[u8],
    len: u64,
    cfg: &Config,
    formats: &[OutFormat],
) -> Result<Option<Compressed>, Reject> {
    let (w, h) = (img.width(), img.height());
    let target = config::target_psnr(cfg.quality.reduction_percent);
    let deadline =
        Instant::now() + Duration::from_secs(u64::from(cfg.resources.timeout_seconds)) * 7 / 10;
    let rgba = img.into_rgba8().into_raw();
    let opaque = rgba.chunks_exact(4).all(|p| p[3] == 255);
    let mut cands: Vec<Cand> = Vec::new();

    for &fmt in formats {
        if super::is_cancelled() {
            return Err(Reject::Cancelled);
        }
        let found = match fmt {
            OutFormat::Png => search_png(&rgba, w, h, target, cfg, deadline),
            OutFormat::Jpeg => {
                let rgb: Vec<u8> = rgba
                    .chunks_exact(4)
                    .flat_map(|p| [p[0], p[1], p[2]])
                    .collect();
                let markers = jpeg::metadata_segments(input).unwrap_or_default();
                search_quality(
                    &rgba,
                    target,
                    cfg,
                    deadline,
                    ImageFormat::Jpeg,
                    (w, h),
                    |q| jpeg::encode_lossy(&rgb, w, h, q, &markers).ok(),
                )
            }
            OutFormat::Webp => search_quality(
                &rgba,
                target,
                cfg,
                deadline,
                ImageFormat::WebP,
                (w, h),
                |q| webp::encode_lossy(&rgba, w, h, opaque, f32::from(q), cfg.effort).ok(),
            ),
        };
        if let Some((data, _psnr)) = found {
            cands.push(Cand {
                data,
                format: fmt,
                external: false,
            });
        }
    }

    if super::is_cancelled() {
        return Err(Reject::Cancelled);
    }
    let ex = &cfg.external;
    if ex.enabled && ex.consent {
        let local_saving = cands
            .iter()
            .map(|c| c.data.len())
            .min()
            .map_or(0.0, |m| 100.0 * (1.0 - m as f64 / len as f64));
        if local_saving < f64::from(ex.skip_if_local_saves_percent)
            && let Some(c) = online(cfg, kind, input, &rgba, (w, h), target)
        {
            cands.push(c);
        }
    }

    // Independent check of the winner: decode what will be written and measure it against the source.
    cands.sort_by_key(|c| c.data.len());
    for c in cands {
        if c.data.len() as u64 >= len {
            continue;
        }
        let fmt = match c.format {
            OutFormat::Png => ImageFormat::Png,
            OutFormat::Jpeg => ImageFormat::Jpeg,
            OutFormat::Webp => ImageFormat::WebP,
        };
        let Some(decoded) = decode_rgba(&c.data, fmt, w, h) else {
            continue;
        };
        let psnr = quant::psnr_rgba(&rgba, &decoded);
        if psnr + 0.05 < target {
            continue;
        }
        return Ok(Some(Compressed {
            data: c.data,
            format: c.format,
            width: w,
            height: h,
            psnr: Some(psnr),
            lossy: true,
            external: c.external,
        }));
    }
    Ok(None)
}
