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

/// Strict mode: every ancillary chunk type present in the source (ICC profile, EXIF,
/// text, physical size, ...) must still be present in the output.
pub fn check_ancillary_preserved(src: &[[u8; 4]], out: &[[u8; 4]]) -> Result<(), String> {
    for ty in src.iter().filter(|t| is_ancillary(t)) {
        if !out.contains(ty) {
            return Err(format!(
                "ancillary chunk {} would be lost",
                String::from_utf8_lossy(ty)
            ));
        }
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
