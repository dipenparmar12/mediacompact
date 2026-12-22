//! Compression pipeline for PNG, BMP, JPEG and lossless WebP inputs. Independent of any Windows
//! UI or event code.
//!
//! `compress` never touches the filesystem: it takes the source bytes and returns a verified
//! candidate, or the reason no output should be produced.

pub mod analysis;
pub mod jpeg;
pub mod png;
pub mod quant;
pub mod reduced;
pub mod verifier;
pub mod webp;

use crate::config::{Config, Effort, Format, Mode};
use image::{ColorType, DynamicImage, ImageEncoder, ImageFormat};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

static CANCELLED: AtomicBool = AtomicBool::new(false);

/// Called by the worker's cancel-event monitor; stages check it between steps.
pub fn request_cancel() {
    CANCELLED.store(true, Ordering::Relaxed);
}

pub fn is_cancelled() -> bool {
    CANCELLED.load(Ordering::Relaxed)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Reject {
    /// Valid input, but no output is warranted (too small, too large, no savings, unsupported feature).
    Skipped(String),
    /// Resources do not allow the job right now.
    Deferred(String),
    /// Malformed input, internal error or failed verification.
    Failed(String),
    /// The user stopped this job; no output is published.
    Cancelled,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OutFormat {
    Png,
    Webp,
    Jpeg,
}

impl OutFormat {
    pub fn ext(self) -> &'static str {
        match self {
            Self::Png => "png",
            Self::Webp => "webp",
            Self::Jpeg => "jpg",
        }
    }
}

#[derive(Debug)]
pub struct Compressed {
    pub data: Vec<u8>,
    pub format: OutFormat,
    pub width: u32,
    pub height: u32,
    /// Measured quality against the source for lossy results (dB); `None` for lossless output.
    pub psnr: Option<f64>,
    /// True when pixels were deliberately changed (reduced-quality and AI-optimized modes).
    pub lossy: bool,
    /// True when the online service produced the result.
    pub external: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    Png,
    Bmp,
    Jpeg,
    Webp,
}

pub fn sniff(bytes: &[u8]) -> Option<Kind> {
    if bytes.starts_with(&png::SIGNATURE) {
        Some(Kind::Png)
    } else if bytes.starts_with(b"BM") {
        Some(Kind::Bmp)
    } else if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        Some(Kind::Jpeg)
    } else if bytes.len() > 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        Some(Kind::Webp)
    } else {
        None
    }
}

fn image_format(kind: Kind) -> ImageFormat {
    match kind {
        Kind::Png => ImageFormat::Png,
        Kind::Bmp => ImageFormat::Bmp,
        Kind::Jpeg => ImageFormat::Jpeg,
        Kind::Webp => ImageFormat::WebP,
    }
}

/// BMP colour profiles (V5 embedded or linked) cannot be carried into PNG/WebP by this build,
/// so those files are skipped rather than silently losing the profile.
fn bmp_has_colour_profile(bytes: &[u8]) -> bool {
    const MBED: u32 = 0x4D42_4544;
    const LINK: u32 = 0x4C49_4E4B;
    let dib_size = bytes
        .get(14..18)
        .map(|b| u32::from_le_bytes(b.try_into().unwrap()));
    match (dib_size, bytes.get(70..74)) {
        (Some(size), Some(cs)) if size >= 108 => {
            let cs = u32::from_le_bytes(cs.try_into().unwrap());
            cs == MBED || cs == LINK
        }
        _ => false,
    }
}

/// Which output formats to try, in order, bounded by effort (Eco: one; others: up to two).
fn plan(kind: Kind, cfg: &Config) -> Result<Vec<OutFormat>, Reject> {
    use OutFormat::{Jpeg, Png, Webp};
    let list: Vec<OutFormat> = match (kind, cfg.format) {
        (Kind::Jpeg, Format::Webp) if cfg.mode == Mode::Reduced => vec![Webp],
        (Kind::Jpeg, Format::Png | Format::Webp) => {
            return Err(Reject::Skipped(
                "JPEG is only optimized as JPEG: lossless PNG/WebP would be larger".into(),
            ));
        }
        (Kind::Jpeg, _) => vec![Jpeg],
        (_, Format::Png) | (Kind::Png | Kind::Bmp, Format::Original) => vec![Png],
        (_, Format::Webp) | (Kind::Webp, Format::Original) => vec![Webp],
        (_, Format::SmallestCompatible) => vec![Png, Webp],
    };
    let mut list = list;
    // Reduced mode always compares the palette and WebP methods: either may be the only one that
    // can reach the quality floor, and Eco bounds the work per method instead.
    if cfg.mode != Mode::Reduced {
        list.truncate(cfg.effort.max_candidates());
    }
    Ok(list)
}

pub fn compress(input: &[u8], cfg: &Config) -> Result<Compressed, Reject> {
    // Untrusted input: turn any decoder panic into a rejection instead of crashing the host.
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| compress_inner(input, cfg)))
        .unwrap_or_else(|_| Err(Reject::Failed("decoder crashed on this input".into())))
}

fn compress_inner(input: &[u8], cfg: &Config) -> Result<Compressed, Reject> {
    if is_cancelled() {
        return Err(Reject::Cancelled);
    }
    let e = &cfg.eligibility;
    let len = input.len() as u64;
    if len < u64::from(e.min_input_kb) * 1024 {
        return Err(Reject::Skipped(format!(
            "smaller than {} KB",
            e.min_input_kb
        )));
    }
    if len > u64::from(e.max_input_mb) * 1024 * 1024 {
        return Err(Reject::Skipped(format!(
            "larger than {} MB",
            e.max_input_mb
        )));
    }
    let kind =
        sniff(input).ok_or_else(|| Reject::Skipped("not a PNG, BMP, JPEG or WebP file".into()))?;
    let mut formats = plan(kind, cfg)?;
    let strict = cfg.mode == Mode::StrictLossless;

    let mut src_chunks = None;
    match kind {
        Kind::Png => {
            let chunks = png::chunk_types(input)
                .map_err(|e| Reject::Failed(format!("corrupted or incomplete PNG: {e}")))?;
            if png::is_animated(&chunks) {
                return Err(Reject::Skipped(
                    "animated PNG: frame and timing verification is not implemented".into(),
                ));
            }
            src_chunks = Some(chunks);
        }
        Kind::Bmp if bmp_has_colour_profile(input) => {
            return Err(Reject::Skipped(
                "BMP colour profile cannot be preserved".into(),
            ));
        }
        Kind::Webp => {
            let info = webp::inspect(input)
                .map_err(|e| Reject::Failed(format!("corrupted or incomplete WebP: {e}")))?;
            match info.kind {
                webp::Kind::Lossy if cfg.mode != Mode::Reduced => {
                    return Err(Reject::Skipped(
                        "lossy WebP cannot be improved losslessly".into(),
                    ));
                }
                webp::Kind::Lossy => {}
                webp::Kind::Animated => {
                    return Err(Reject::Skipped(
                        "animated WebP: frame and timing verification is not implemented".into(),
                    ));
                }
                webp::Kind::Lossless if info.has_metadata && strict => {
                    return Err(Reject::Skipped(
                        "WebP metadata cannot be preserved on re-encode".into(),
                    ));
                }
                webp::Kind::Lossless => {}
            }
        }
        Kind::Bmp | Kind::Jpeg => {}
    }

    if is_cancelled() {
        return Err(Reject::Cancelled);
    }
    let img = verifier::decode_checked(input, image_format(kind), cfg)?;
    if is_cancelled() {
        return Err(Reject::Cancelled);
    }
    if cfg.mode == Mode::AiOptimized {
        return compress_ai(img, len, cfg);
    }
    if cfg.mode == Mode::Reduced {
        return match reduced::compress_reduced(img, kind, input, len, cfg, &formats)? {
            Some(c) => {
                // Never return something bigger than the lossless result: when the lossy saving is
                // modest, compare with it (UI screenshots with few colours often win losslessly).
                let c = if (c.data.len() as u64) * 5 > len {
                    let mut lossless = cfg.clone();
                    lossless.mode = Mode::PixelLossless;
                    match compress_inner(input, &lossless) {
                        Ok(l) if l.data.len() < c.data.len() => l,
                        _ => c,
                    }
                } else {
                    c
                };
                let min_saved = (len * u64::from(e.min_savings_percent))
                    .div_ceil(100)
                    .max(u64::from(e.min_savings_kb) * 1024);
                let saved = len.saturating_sub(c.data.len() as u64);
                if saved < min_saved {
                    return Err(Reject::Skipped(format!(
                        "savings of {saved} bytes are below the minimum of {min_saved} bytes"
                    )));
                }
                Ok(c)
            }
            // Nothing reached the quality floor with fewer bytes: keep the user's pixels and
            // fall back to the best lossless result.
            None => {
                let mut lossless = cfg.clone();
                lossless.mode = Mode::PixelLossless;
                compress_inner(input, &lossless)
            }
        };
    }
    let source = verifier::fingerprint(&img, cfg.mode);
    let timeout = Duration::from_secs(u64::from(cfg.resources.timeout_seconds));
    let compress_start = Instant::now();
    let deadline = compress_start + timeout;

    // Adaptive picks one content-appropriate effort and format instead of trying every option.
    let mut effort = cfg.effort;
    let adaptive = cfg.effort == Effort::Adaptive;
    if adaptive {
        let a = analysis::analyze(&img);
        effort = a.effort();
        if formats.len() > 1 {
            if a.prefer_webp() && formats.contains(&OutFormat::Webp) {
                // Try WebP first; keep PNG as a fallback in case WebP is not applicable.
                formats = vec![OutFormat::Webp, OutFormat::Png];
            } else {
                // Skip the expensive WebP attempt; optimize PNG only.
                formats = vec![OutFormat::Png];
            }
        }
    }
    // Very large pictures get a cheaper plan so one slow file cannot hold a worker for long:
    // one format only, and Maximum is reduced to Balanced above 8 MP. Quality and losslessness
    // are not changed by this.
    if cfg.mode != Mode::Reduced {
        let pixels = u64::from(img.width()) * u64::from(img.height());
        let huge = pixels > 20_000_000 || len > 20 * 1024 * 1024;
        let large = pixels > 8_000_000 || len > 8 * 1024 * 1024;
        if huge {
            formats.truncate(1);
            effort = Effort::Eco;
        } else if large {
            formats.truncate(1);
            if effort == Effort::Maximum {
                effort = Effort::Balanced;
            }
        }
    }

    // First pass, while the decoded image is alive: produce bytes that need pixels.
    // `png_in` is a PNG to hand to the optimizer; `webp_out` a finished WebP candidate.
    let mut png_in: Option<std::borrow::Cow<[u8]>> = None;
    let mut webp_out: Option<Result<Vec<u8>, String>> = None;
    if formats.contains(&OutFormat::Png) {
        png_in = Some(match kind {
            Kind::Png => input.into(),
            _ => encode_png(&img).map_err(Reject::Failed)?.into(),
        });
    }
    if formats.contains(&OutFormat::Webp) {
        webp_out = Some(webp_candidate(&img, &src_chunks, strict, cfg, effort));
    }
    drop(img);

    let mut best: Option<(Vec<u8>, OutFormat)> = None;
    let mut last_err: Option<Reject> = None;
    for fmt in formats {
        if is_cancelled() {
            return Err(Reject::Cancelled);
        }
        // After one good candidate, do not spend the rest of the time budget on a second format.
        if best.is_some() && Instant::now() >= deadline {
            break;
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        let produced = match fmt {
            OutFormat::Png => {
                if remaining.is_zero() {
                    Err(Reject::Failed("timeout budget used up".into()))
                } else {
                    let png_in = png_in.as_deref().unwrap_or_default();
                    png::optimize(png_in, effort, cfg.mode, remaining).map_err(Reject::Failed)
                }
            }
            OutFormat::Webp => webp_out
                .take()
                .unwrap_or(Err("no WebP candidate".into()))
                .map_err(Reject::Skipped),
            OutFormat::Jpeg => jpeg::optimize(input, effort).map_err(Reject::Failed),
        };
        if is_cancelled() {
            return Err(Reject::Cancelled);
        }
        let data = match produced {
            Ok(d) => d,
            Err(r) => {
                last_err = Some(r);
                continue;
            }
        };
        // Cheap size test first; only candidates that could win are verified.
        if best.as_ref().is_some_and(|(b, _)| data.len() >= b.len()) || data.len() as u64 >= len {
            continue;
        }
        if is_cancelled() {
            return Err(Reject::Cancelled);
        }
        let verified = verify(&data, fmt, &source, &src_chunks, input, cfg);
        match verified {
            Ok(()) => {
                best = Some((data, fmt));
                // Adaptive stops at the first valid candidate instead of paying for a second pass.
                if adaptive {
                    break;
                }
            }
            Err(r) => last_err = Some(r),
        }
    }

    let Some((data, format)) = best else {
        return Err(last_err.unwrap_or_else(|| {
            Reject::Skipped("no candidate was smaller than the original".into())
        }));
    };
    let saved = len - data.len() as u64;
    let min_saved = (len * u64::from(e.min_savings_percent))
        .div_ceil(100)
        .max(u64::from(e.min_savings_kb) * 1024);
    if saved < min_saved {
        return Err(Reject::Skipped(format!(
            "savings of {saved} bytes are below the minimum of {min_saved} bytes"
        )));
    }
    Ok(Compressed {
        data,
        format,
        width: source.width,
        height: source.height,
        psnr: None,
        lossy: false,
        external: false,
    })
}

/// AI-optimized mode: shrink to `ai.max_edge` and store the smaller picture as PNG. This is NOT
/// lossless with respect to the source; the verifier checks that the output decodes to exactly the
/// resized pixels. JPEG, WebP, PNG and BMP inputs are all accepted.
fn compress_ai(img: DynamicImage, len: u64, cfg: &Config) -> Result<Compressed, Reject> {
    let max = cfg.ai.max_edge;
    let (w, h) = (img.width(), img.height());
    if w.max(h) <= max {
        return Err(Reject::Skipped(format!("already within {max} px")));
    }
    let scale = f64::from(max) / f64::from(w.max(h));
    let (nw, nh) = (
        ((f64::from(w) * scale).round() as u32).max(1),
        ((f64::from(h) * scale).round() as u32).max(1),
    );
    let small = img.resize_exact(nw, nh, image::imageops::FilterType::Lanczos3);
    drop(img);
    // 8-bit RGB(A): what screenshots and AI clients use.
    let small = if small.color().has_alpha() {
        DynamicImage::ImageRgba8(small.to_rgba8())
    } else {
        DynamicImage::ImageRgb8(small.to_rgb8())
    };
    let mut vcfg = cfg.clone();
    vcfg.mode = Mode::PixelLossless; // the resized pixels must survive PNG optimization exactly
    let expected = verifier::fingerprint(&small, Mode::PixelLossless);
    let png_in = encode_png(&small).map_err(Reject::Failed)?;
    drop(small);
    if is_cancelled() {
        return Err(Reject::Cancelled);
    }
    let timeout = Duration::from_secs(u64::from(cfg.resources.timeout_seconds));
    let data =
        png::optimize(&png_in, cfg.effort, Mode::PixelLossless, timeout).map_err(Reject::Failed)?;
    if is_cancelled() {
        return Err(Reject::Cancelled);
    }
    let e = &cfg.eligibility;
    let min_saved = (len * u64::from(e.min_savings_percent))
        .div_ceil(100)
        .max(u64::from(e.min_savings_kb) * 1024);
    let saved = len.saturating_sub(data.len() as u64);
    if data.len() as u64 >= len || saved < min_saved {
        return Err(Reject::Skipped(format!(
            "savings of {saved} bytes are below the minimum of {min_saved} bytes"
        )));
    }
    verifier::verify_candidate(&data, ImageFormat::Png, &expected, &vcfg)?;
    Ok(Compressed {
        data,
        format: OutFormat::Png,
        width: nw,
        height: nh,
        psnr: None,
        lossy: true,
        external: false,
    })
}

fn encode_png(img: &DynamicImage) -> Result<Vec<u8>, String> {
    let mut buf = Vec::new();
    image::codecs::png::PngEncoder::new(&mut buf)
        .write_image(
            img.as_bytes(),
            img.width(),
            img.height(),
            img.color().into(),
        )
        .map_err(|e| format!("PNG encode failed: {e}"))?;
    Ok(buf)
}

/// A WebP candidate, or the reason it is not applicable (reported as a skip, not a failure).
fn webp_candidate(
    img: &DynamicImage,
    src_chunks: &Option<Vec<[u8; 4]>>,
    strict: bool,
    cfg: &Config,
    effort: Effort,
) -> Result<Vec<u8>, String> {
    if !matches!(img.color(), ColorType::Rgb8 | ColorType::Rgba8) {
        return Err("WebP stores only 8-bit RGB or RGBA".into());
    }
    if strict
        && src_chunks
            .as_ref()
            .is_some_and(|c| c.iter().any(|t| t[0] & 0x20 != 0))
    {
        return Err("PNG metadata cannot be preserved in WebP".into());
    }
    let _ = cfg;
    webp::encode_lossless(img, effort)
}

/// Decodes the candidate independently and requires identical pixels (and, in strict mode,
/// identical metadata) before it may be published.
fn verify(
    data: &[u8],
    fmt: OutFormat,
    source: &verifier::Fingerprint,
    src_chunks: &Option<Vec<[u8; 4]>>,
    input: &[u8],
    cfg: &Config,
) -> Result<(), Reject> {
    let image_fmt = match fmt {
        OutFormat::Png => ImageFormat::Png,
        OutFormat::Webp => ImageFormat::WebP,
        OutFormat::Jpeg => ImageFormat::Jpeg,
    };
    verifier::verify_candidate(data, image_fmt, source, cfg)?;
    if cfg.mode != Mode::StrictLossless {
        return Ok(());
    }
    match (fmt, src_chunks) {
        (OutFormat::Png, Some(_)) => {
            let src = png::ancillary_chunks(input).map_err(Reject::Failed)?;
            let out = png::ancillary_chunks(data).map_err(Reject::Failed)?;
            png::check_ancillary_preserved(&src, &out).map_err(Reject::Failed)
        }
        (OutFormat::Jpeg, _) => {
            let a = jpeg::metadata_segments(input).map_err(Reject::Failed)?;
            let b = jpeg::metadata_segments(data).map_err(Reject::Failed)?;
            if a == b {
                Ok(())
            } else {
                Err(Reject::Failed(
                    "verification failed: JPEG metadata differs".into(),
                ))
            }
        }
        _ => Ok(()),
    }
}
