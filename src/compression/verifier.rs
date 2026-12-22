//! Decoding with limits, and pixel fingerprints used to prove a candidate is lossless.
//!
//! The source is decoded once and reduced to a fingerprint (dimensions, colour type,
//! BLAKE3 of the pixel bytes) so its pixel buffer can be freed before optimization runs.
//! The candidate is decoded again and must produce an identical fingerprint.

use super::Reject;
use crate::config::{Config, Mode};
use image::{ColorType, DynamicImage, ImageDecoder, ImageFormat, ImageReader, Limits};
use std::io::Cursor;

#[derive(Debug, PartialEq, Eq)]
pub struct Fingerprint {
    pub width: u32,
    pub height: u32,
    /// Only compared in strict mode; pixel-lossless normalises to RGBA16 first.
    pub color: Option<ColorType>,
    pub pixels: [u8; 32],
}

const MIB: u64 = 1024 * 1024;

/// The configured memory budget is a total for the app: the tray process (about 12-17 MB) uses
/// part of it, so a job is only attempted when its estimate plus this allowance fits.
const HOST_ALLOWANCE: u64 = 16 * MIB;

/// Checks dimensions and estimated memory from the header before any pixel buffer is allocated,
/// then decodes.
pub fn decode_checked(
    bytes: &[u8],
    fmt: ImageFormat,
    cfg: &Config,
) -> Result<DynamicImage, Reject> {
    let budget = u64::from(cfg.resources.memory_mb) * MIB;
    let mut reader = ImageReader::with_format(Cursor::new(bytes), fmt);
    let mut limits = Limits::default();
    limits.max_alloc = Some(budget);
    reader.limits(limits);
    let decoder = reader
        .into_decoder()
        .map_err(|e| Reject::Failed(format!("cannot read image header: {e}")))?;

    let (w, h) = decoder.dimensions();
    let pixels = u64::from(w) * u64::from(h);
    if pixels == 0 {
        return Err(Reject::Failed("image has zero size".into()));
    }
    if pixels > u64::from(cfg.eligibility.max_megapixels) * 1_000_000 {
        return Err(Reject::Skipped(format!(
            "{w}x{h} exceeds the {} MP limit",
            cfg.eligibility.max_megapixels
        )));
    }
    // Peak: decoded source + optimizer working copy + decoded candidate, plus encoded buffers.
    // Reduced mode holds an RGBA copy, palette indices, a candidate decode and the optimizer's
    // working set: measured at up to about 40 bytes per pixel.
    const REDUCED_BYTES_PER_PIXEL: u64 = 40;
    let raw = match cfg.mode {
        Mode::StrictLossless | Mode::AiOptimized | Mode::Reduced => decoder.total_bytes(),
        Mode::PixelLossless => decoder.total_bytes().max(pixels.saturating_mul(8)),
    };
    let body = if cfg.mode == Mode::Reduced {
        pixels.saturating_mul(REDUCED_BYTES_PER_PIXEL)
    } else {
        raw.saturating_mul(3)
    };
    let estimate = body
        .saturating_add((bytes.len() as u64).saturating_mul(2))
        .saturating_add(HOST_ALLOWANCE);
    if estimate > budget {
        return Err(Reject::Deferred(format!(
            "estimated {} MB exceeds the {} MB memory budget",
            estimate.div_ceil(MIB),
            cfg.resources.memory_mb
        )));
    }
    DynamicImage::from_decoder(decoder)
        .map_err(|e| Reject::Failed(format!("cannot decode image: {e}")))
}

/// Pixels converted per hashing step: 8192 * 8 bytes = 64 KiB of reusable buffer.
const HASH_PIXELS: usize = 8192;

/// Streams the same RGBA16 byte sequence as `to_rgba16().as_bytes()` through BLAKE3, using a
/// small reusable buffer instead of allocating a full RGBA16 copy (about 63 MB for a 4K image).
fn hash_rgba16(img: &DynamicImage) -> [u8; 32] {
    use image::ColorType;
    let raw = img.as_bytes();
    let color = img.color();
    if matches!(color, ColorType::Rgba16) {
        // Already stored as native-endian RGBA16: hash it in place, with no copy at all.
        return *blake3::hash(raw).as_bytes();
    }
    let mut hasher = blake3::Hasher::new();
    let mut buf: Vec<u8> = Vec::with_capacity(HASH_PIXELS * 8);
    let max = if matches!(
        color,
        ColorType::L8
            | ColorType::La8
            | ColorType::Rgb8
            | ColorType::Rgba8
            | ColorType::L16
            | ColorType::La16
            | ColorType::Rgb16
            | ColorType::Rgba16
    ) {
        Some(HASH_PIXELS)
    } else {
        None
    };
    let Some(max) = max else {
        // Floating-point and unknown layouts are rare; keep the exact old path for them.
        let rgba = DynamicImage::ImageRgba16(img.to_rgba16());
        return *blake3::hash(rgba.as_bytes()).as_bytes();
    };
    let channels = usize::from(color.channel_count());
    let step = channels
        * if color.bytes_per_pixel() as usize == channels {
            1
        } else {
            2
        };
    let mut pixels = raw.chunks_exact(step);
    loop {
        buf.clear();
        let mut n = 0;
        for p in pixels.by_ref().take(max) {
            let put = |buf: &mut Vec<u8>, v: u16| buf.extend_from_slice(&v.to_ne_bytes());
            let byte = |i: usize| u16::from(p[i]) * 257;
            let word = |i: usize| u16::from_ne_bytes([p[i], p[i + 1]]);
            match color {
                ColorType::L8 => {
                    let l = byte(0);
                    put(&mut buf, l);
                    put(&mut buf, l);
                    put(&mut buf, l);
                    put(&mut buf, u16::MAX);
                }
                ColorType::La8 => {
                    let l = byte(0);
                    put(&mut buf, l);
                    put(&mut buf, l);
                    put(&mut buf, l);
                    put(&mut buf, byte(1));
                }
                ColorType::Rgb8 => {
                    put(&mut buf, byte(0));
                    put(&mut buf, byte(1));
                    put(&mut buf, byte(2));
                    put(&mut buf, u16::MAX);
                }
                ColorType::Rgba8 => {
                    put(&mut buf, byte(0));
                    put(&mut buf, byte(1));
                    put(&mut buf, byte(2));
                    put(&mut buf, byte(3));
                }
                ColorType::L16 => {
                    let l = word(0);
                    put(&mut buf, l);
                    put(&mut buf, l);
                    put(&mut buf, l);
                    put(&mut buf, u16::MAX);
                }
                ColorType::La16 => {
                    let l = word(0);
                    put(&mut buf, l);
                    put(&mut buf, l);
                    put(&mut buf, l);
                    put(&mut buf, word(2));
                }
                ColorType::Rgb16 => {
                    put(&mut buf, word(0));
                    put(&mut buf, word(2));
                    put(&mut buf, word(4));
                    put(&mut buf, u16::MAX);
                }
                _ => {
                    put(&mut buf, word(0));
                    put(&mut buf, word(2));
                    put(&mut buf, word(4));
                    put(&mut buf, word(6));
                }
            }
            n += 1;
        }
        if n == 0 {
            break;
        }
        hasher.update(&buf);
    }
    *hasher.finalize().as_bytes()
}

pub fn fingerprint(img: &DynamicImage, mode: Mode) -> Fingerprint {
    let (color, pixels) = match mode {
        Mode::StrictLossless | Mode::AiOptimized | Mode::Reduced => {
            (Some(img.color()), *blake3::hash(img.as_bytes()).as_bytes())
        }
        Mode::PixelLossless => (None, hash_rgba16(img)),
    };
    Fingerprint {
        width: img.width(),
        height: img.height(),
        color,
        pixels,
    }
}

/// Decodes `candidate` independently and requires it to match the source fingerprint.
pub fn verify_candidate(
    candidate: &[u8],
    fmt: ImageFormat,
    source: &Fingerprint,
    cfg: &Config,
) -> Result<(), Reject> {
    let img = decode_checked(candidate, fmt, cfg)?;
    let got = fingerprint(&img, cfg.mode);
    if got.width != source.width || got.height != source.height {
        return Err(Reject::Failed(
            "verification failed: dimensions differ".into(),
        ));
    }
    if got.color != source.color {
        return Err(Reject::Failed(
            "verification failed: colour type or bit depth differs".into(),
        ));
    }
    if got.pixels != source.pixels {
        return Err(Reject::Failed("verification failed: pixels differ".into()));
    }
    Ok(())
}
