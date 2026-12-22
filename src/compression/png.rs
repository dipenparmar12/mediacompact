//! PNG specifics: chunk scanning and oxipng optimization.

use crate::config::{Effort, Mode};
use std::time::Duration;

pub const SIGNATURE: [u8; 8] = [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];

/// Lists chunk types in file order, validating that chunk lengths stay inside the buffer.
pub fn chunk_types(data: &[u8]) -> Result<Vec<[u8; 4]>, String> {
    if !data.starts_with(&SIGNATURE) {
        return Err("missing PNG signature".into());
    }
    let mut pos = SIGNATURE.len();
    let mut types = Vec::new();
    while pos < data.len() {
        let header = data.get(pos..pos + 8).ok_or("truncated chunk header")?;
        let len = u32::from_be_bytes(header[..4].try_into().unwrap()) as usize;
        let ty: [u8; 4] = header[4..8].try_into().unwrap();
        // length + type + data + crc
        pos = pos
            .checked_add(12)
            .and_then(|p| p.checked_add(len))
            .filter(|&p| p <= data.len())
            .ok_or("chunk extends past end of file")?;
        types.push(ty);
    }
    Ok(types)
}

pub fn is_animated(types: &[[u8; 4]]) -> bool {
    types.iter().any(|t| t == b"acTL")
}

fn is_ancillary(ty: &[u8; 4]) -> bool {
    ty[0] & 0x20 != 0
}

/// An ancillary chunk with its full contents, used to verify strict-mode metadata preservation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AncillaryChunk {
    pub ty: [u8; 4],
    pub data: Vec<u8>,
}

/// Lists ancillary chunks (ICC profile, EXIF, text, physical size, ...) with their full data,
/// validating that every chunk length stays inside the buffer.
pub fn ancillary_chunks(data: &[u8]) -> Result<Vec<AncillaryChunk>, String> {
    if !data.starts_with(&SIGNATURE) {
        return Err("missing PNG signature".into());
    }
    let mut pos = SIGNATURE.len();
    let mut chunks = Vec::new();
    while pos < data.len() {
        let header = data.get(pos..pos + 8).ok_or("truncated chunk header")?;
        let len = u32::from_be_bytes(header[..4].try_into().unwrap()) as usize;
        let ty: [u8; 4] = header[4..8].try_into().unwrap();
        let start = pos + 8;
        let end = start
            .checked_add(len)
            .filter(|&e| e <= data.len())
            .ok_or("chunk extends past end of file")?;
        if is_ancillary(&ty) {
            chunks.push(AncillaryChunk {
                ty,
                data: data[start..end].to_vec(),
            });
        }
        // length + type + data + crc
        pos = end
            .checked_add(4)
            .filter(|&p| p <= data.len())
            .ok_or("chunk extends past end of file")?;
    }
    Ok(chunks)
}

/// Strict mode: every ancillary chunk present in the source must still be present in the
/// output with the same contents, in the same relative order. Checking the type alone would
/// let a changed ICC profile, EXIF block or text chunk pass verification.
pub fn check_ancillary_preserved(
    src: &[AncillaryChunk],
    out: &[AncillaryChunk],
) -> Result<(), String> {
    let mut from = 0usize;
    for s in src {
        let found = out[from..]
            .iter()
            .position(|o| o.ty == s.ty && o.data == s.data);
        if let Some(i) = found {
            from += i + 1;
            continue;
        }
        let name = String::from_utf8_lossy(&s.ty);
        if out.iter().any(|o| o.ty == s.ty) {
            return Err(format!("ancillary chunk {name} content differs"));
        }
        return Err(format!("ancillary chunk {name} would be lost"));
    }
    Ok(())
}

pub fn optimize(
    input: &[u8],
    effort: Effort,
    mode: Mode,
    timeout: Duration,
) -> Result<Vec<u8>, String> {
    let mut opts = oxipng::Options::from_preset(effort.oxipng_level());
    opts.timeout = Some(timeout);
    // Never alter RGB values under transparent pixels.
    opts.optimize_alpha = false;
    match mode {
        Mode::StrictLossless => {
            opts.strip = oxipng::StripChunks::None;
            opts.bit_depth_reduction = false;
            opts.color_type_reduction = false;
            opts.palette_reduction = false;
            opts.grayscale_reduction = false;
        }
        Mode::PixelLossless | Mode::AiOptimized | Mode::Reduced => {
            opts.strip = oxipng::StripChunks::Safe
        }
    }
    // libdeflate level 12 (near-optimal parsing) from Balanced up. Zopfli was measured too: it
    // saved at most 2.5% for a hundred times the work, ignored the time limit and sometimes made
    // files larger, so it is not used.
    if effort != Effort::Eco {
        opts.deflater = oxipng::Deflater::Libdeflater { compression: 12 };
    }
    oxipng::optimize_from_memory(input, &opts).map_err(|e| format!("PNG optimizer: {e}"))
}
