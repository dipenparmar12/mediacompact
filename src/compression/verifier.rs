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
    // working set: measured at up to about 40 bytes per pixel, 32 used.
    let raw = match cfg.mode {
        Mode::StrictLossless | Mode::AiOptimized | Mode::Reduced => decoder.total_bytes(),
        Mode::PixelLossless => decoder.total_bytes().max(pixels.saturating_mul(8)),
    };
    let body = if cfg.mode == Mode::Reduced {
        pixels.saturating_mul(32)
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

pub fn fingerprint(img: &DynamicImage, mode: Mode) -> Fingerprint {
    let (color, pixels) = match mode {
        Mode::StrictLossless | Mode::AiOptimized | Mode::Reduced => {
            (Some(img.color()), blake3::hash(img.as_bytes()))
        }
        Mode::PixelLossless => {
            let rgba = DynamicImage::ImageRgba16(img.to_rgba16());
            (None, blake3::hash(rgba.as_bytes()))
        }
    };
    Fingerprint {
        width: img.width(),
        height: img.height(),
        color,
        pixels: *pixels.as_bytes(),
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
