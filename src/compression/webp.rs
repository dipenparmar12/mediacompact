//! Lossless WebP: container inspection and libwebp encoding.

use crate::config::Effort;
use image::DynamicImage;

#[derive(Debug, PartialEq, Eq)]
pub enum Kind {
    Lossless,
    Lossy,
    Animated,
}

pub struct Info {
    pub kind: Kind,
    /// ICC profile, EXIF or XMP present (a plain re-encode would drop them).
    pub has_metadata: bool,
}

/// Reads the RIFF container just far enough to classify the file.
pub fn inspect(b: &[u8]) -> Result<Info, String> {
    if b.len() < 20 || &b[0..4] != b"RIFF" || &b[8..12] != b"WEBP" {
        return Err("not a WebP file".into());
    }
    let (fourcc, size) = (
        &b[12..16],
        u32::from_le_bytes(b[16..20].try_into().unwrap()) as usize,
    );
    match fourcc {
        b"VP8L" => Ok(Info {
            kind: Kind::Lossless,
            has_metadata: false,
        }),
        b"VP8 " => Ok(Info {
            kind: Kind::Lossy,
            has_metadata: false,
        }),
        b"VP8X" => {
            let flags = *b.get(20).ok_or("truncated VP8X chunk")?;
            let has_metadata = flags & (0x20 | 0x08 | 0x04) != 0; // ICC, EXIF, XMP
            if flags & 0x02 != 0 {
                return Ok(Info {
                    kind: Kind::Animated,
                    has_metadata,
                });
            }
            // Walk the chunks after VP8X to find the image data type.
            let mut pos = 20 + size + (size & 1);
            while pos + 8 <= b.len() {
                let id = &b[pos..pos + 4];
                let len = u32::from_le_bytes(b[pos + 4..pos + 8].try_into().unwrap()) as usize;
                match id {
                    b"VP8L" => {
                        return Ok(Info {
                            kind: Kind::Lossless,
                            has_metadata,
                        });
                    }
                    b"VP8 " => {
                        return Ok(Info {
                            kind: Kind::Lossy,
                            has_metadata,
                        });
                    }
                    _ => pos = pos.saturating_add(8 + len + (len & 1)),
                }
            }
            Err("WebP has no image data".into())
        }
        _ => Err("unknown WebP chunk".into()),
    }
}

/// Lossless encode of 8-bit RGB or RGBA. `exact` keeps colour values under transparent pixels.
pub fn encode_lossless(img: &DynamicImage, effort: Effort) -> Result<Vec<u8>, String> {
    let mut cfg = webp::WebPConfig::new().map_err(|()| "libwebp config init failed")?;
    cfg.lossless = 1;
    cfg.exact = 1;
    cfg.method = effort.webp_method();
    cfg.quality = match effort {
        Effort::Eco => 60.0,
        Effort::Balanced => 80.0,
        Effort::Maximum => 100.0,
    };
    let (w, h) = (img.width(), img.height());
    let encoder = match img {
        DynamicImage::ImageRgb8(i) => webp::Encoder::from_rgb(i.as_raw(), w, h),
        DynamicImage::ImageRgba8(i) => webp::Encoder::from_rgba(i.as_raw(), w, h),
        _ => return Err("WebP needs an 8-bit RGB or RGBA image".into()),
    };
    encoder
        .encode_advanced(&cfg)
        .map(|m| m.to_vec())
        .map_err(|e| format!("WebP encode failed: {e:?}"))
}
