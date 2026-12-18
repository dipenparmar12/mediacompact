//! Lossless JPEG optimization (what `jpegtran -optimize [-progressive] -copy all` does):
//! DCT coefficients are read and written back untouched, only the entropy coding changes.
//!
//! Uses libjpeg (mozjpeg) through FFI. libjpeg reports fatal errors by calling `error_exit`,
//! which here unwinds into `catch_unwind`. The whole job also runs in an isolated worker process.

use crate::config::Effort;
use mozjpeg_sys::*;
use std::ffi::{c_int, c_ulong, c_void};
use std::mem::{size_of, zeroed};
use std::panic::{AssertUnwindSafe, catch_unwind};

unsafe extern "C" {
    fn free(p: *mut c_void);
}

unsafe extern "C-unwind" fn error_exit(cinfo: &mut jpeg_common_struct) {
    // SAFETY: libjpeg guarantees `err` points at our error manager for the lifetime of the call.
    let code = unsafe { (*cinfo.err).msg_code };
    std::panic::resume_unwind(Box::new(format!("libjpeg error {code}")));
}

unsafe extern "C-unwind" fn silent(_: &mut jpeg_common_struct, _: c_int) {}

struct Decompress(Box<jpeg_decompress_struct>);
struct Compress(Box<jpeg_compress_struct>);

impl Drop for Decompress {
    fn drop(&mut self) {
        // SAFETY: created with jpeg_CreateDecompress; destroy is valid in any state.
        unsafe { jpeg_destroy_decompress(&mut self.0) }
    }
}

impl Drop for Compress {
    fn drop(&mut self) {
        // SAFETY: created with jpeg_CreateCompress; destroy is valid in any state.
        unsafe { jpeg_destroy_compress(&mut self.0) }
    }
}

/// Losslessly re-encodes `input`. Balanced and Maximum also switch to progressive scans.
pub fn optimize(input: &[u8], effort: Effort) -> Result<Vec<u8>, String> {
    let progressive = effort != Effort::Eco;
    catch_unwind(AssertUnwindSafe(|| unsafe {
        transcode(input, progressive)
    }))
    .unwrap_or_else(|p| {
        Err(p
            .downcast_ref::<String>()
            .cloned()
            .unwrap_or_else(|| "JPEG library failure".into()))
    })
}

/// SAFETY: single-threaded use of libjpeg objects created and destroyed inside this function.
unsafe fn transcode(input: &[u8], progressive: bool) -> Result<Vec<u8>, String> {
    unsafe {
        let mut err: jpeg_error_mgr = zeroed();
        let err_ptr: *mut jpeg_error_mgr = jpeg_std_error(&mut err);
        (*err_ptr).error_exit = Some(error_exit);
        (*err_ptr).emit_message = Some(silent);

        let mut d = Decompress(Box::new(zeroed()));
        d.0.common.err = err_ptr;
        jpeg_CreateDecompress(
            &mut *d.0,
            JPEG_LIB_VERSION,
            size_of::<jpeg_decompress_struct>(),
        );
        jpeg_mem_src(&mut d.0, input.as_ptr(), input.len() as c_ulong);
        // Keep every APPn (EXIF, ICC, XMP, ...) and comment so they can be copied across.
        for m in 0..16 {
            jpeg_save_markers(&mut d.0, 0xE0 + m, 0xFFFF);
        }
        jpeg_save_markers(&mut d.0, 0xFE, 0xFFFF);
        jpeg_read_header(&mut d.0, 1);
        let coefficients = jpeg_read_coefficients(&mut d.0);

        let mut c = Compress(Box::new(zeroed()));
        c.0.common.err = err_ptr;
        jpeg_CreateCompress(
            &mut *c.0,
            JPEG_LIB_VERSION,
            size_of::<jpeg_compress_struct>(),
        );
        let mut out_ptr: *mut u8 = std::ptr::null_mut();
        let mut out_len: c_ulong = 0;
        jpeg_mem_dest(&mut c.0, &mut out_ptr, &mut out_len);
        // mozjpeg defaults to progressive; start from plain libjpeg behaviour and opt in below.
        jpeg_c_set_int_param(
            &mut c.0,
            J_INT_PARAM::JINT_COMPRESS_PROFILE,
            JCP_FASTEST as c_int,
        );
        jpeg_copy_critical_parameters(&d.0, &mut c.0);
        c.0.optimize_coding = 1;
        if progressive {
            jpeg_simple_progression(&mut c.0);
        }
        jpeg_write_coefficients(&mut c.0, coefficients);

        // libjpeg regenerates its own JFIF and Adobe headers; copy everything else verbatim.
        let mut m = d.0.marker_list;
        while !m.is_null() {
            let marker = &*m;
            let data = std::slice::from_raw_parts(marker.data, marker.data_length as usize);
            let regenerated =
                (marker.marker == 0xE0 && data.starts_with(b"JFIF\0") && data.len() >= 14)
                    || (marker.marker == 0xEE && data.starts_with(b"Adobe") && data.len() >= 12);
            if !regenerated {
                jpeg_write_marker(
                    &mut c.0,
                    c_int::from(marker.marker),
                    marker.data,
                    marker.data_length,
                );
            }
            m = marker.next;
        }
        jpeg_finish_compress(&mut c.0);
        jpeg_finish_decompress(&mut d.0);

        let result = if out_ptr.is_null() {
            Err("JPEG library produced no output".to_string())
        } else {
            Ok(std::slice::from_raw_parts(out_ptr, out_len as usize).to_vec())
        };
        if !out_ptr.is_null() {
            free(out_ptr.cast());
        }
        result
    }
}

/// Encodes 8-bit RGB pixels as a JPEG at `quality` (1-100) with mozjpeg's defaults (progressive,
/// trellis, optimized Huffman tables), and writes the given metadata segments (EXIF, ICC, ...).
pub fn encode_lossy(
    rgb: &[u8],
    width: u32,
    height: u32,
    quality: u8,
    markers: &[(u8, &[u8])],
) -> Result<Vec<u8>, String> {
    if rgb.len() != width as usize * height as usize * 3 {
        return Err("pixel buffer has the wrong size".into());
    }
    catch_unwind(AssertUnwindSafe(|| unsafe {
        encode(rgb, width, height, quality, markers)
    }))
    .unwrap_or_else(|p| {
        Err(p
            .downcast_ref::<String>()
            .cloned()
            .unwrap_or_else(|| "JPEG library failure".into()))
    })
}

/// SAFETY: single-threaded use of a libjpeg object created and destroyed inside this function.
unsafe fn encode(
    rgb: &[u8],
    width: u32,
    height: u32,
    quality: u8,
    markers: &[(u8, &[u8])],
) -> Result<Vec<u8>, String> {
    unsafe {
        let mut err: jpeg_error_mgr = zeroed();
        let err_ptr: *mut jpeg_error_mgr = jpeg_std_error(&mut err);
        (*err_ptr).error_exit = Some(error_exit);
        (*err_ptr).emit_message = Some(silent);
        let mut c = Compress(Box::new(zeroed()));
        c.0.common.err = err_ptr;
        jpeg_CreateCompress(
            &mut *c.0,
            JPEG_LIB_VERSION,
            size_of::<jpeg_compress_struct>(),
        );
        let mut out_ptr: *mut u8 = std::ptr::null_mut();
        let mut out_len: c_ulong = 0;
        jpeg_mem_dest(&mut c.0, &mut out_ptr, &mut out_len);
        c.0.image_width = width;
        c.0.image_height = height;
        c.0.input_components = 3;
        c.0.in_color_space = J_COLOR_SPACE::JCS_RGB;
        jpeg_set_defaults(&mut c.0);
        jpeg_set_quality(&mut c.0, c_int::from(quality.clamp(1, 100)), 1);
        jpeg_start_compress(&mut c.0, 1);
        for (marker, data) in markers {
            jpeg_write_marker(
                &mut c.0,
                c_int::from(*marker),
                data.as_ptr(),
                data.len() as std::ffi::c_uint,
            );
        }
        let stride = width as usize * 3;
        while c.0.next_scanline < height {
            let row = rgb.as_ptr().add(c.0.next_scanline as usize * stride);
            jpeg_write_scanlines(&mut c.0, &row, 1);
        }
        jpeg_finish_compress(&mut c.0);
        let result = if out_ptr.is_null() {
            Err("JPEG library produced no output".to_string())
        } else {
            Ok(std::slice::from_raw_parts(out_ptr, out_len as usize).to_vec())
        };
        if !out_ptr.is_null() {
            free(out_ptr.cast());
        }
        result
    }
}

/// Metadata segments (`APPn`, `COM`) before the first scan, as (marker, payload), in file order.
/// JFIF and Adobe headers are excluded because the encoder regenerates them.
pub fn metadata_segments(b: &[u8]) -> Result<Vec<(u8, &[u8])>, String> {
    if !b.starts_with(&[0xFF, 0xD8]) {
        return Err("missing JPEG SOI".into());
    }
    let (mut pos, mut out) = (2, Vec::new());
    while pos + 4 <= b.len() {
        if b[pos] != 0xFF {
            return Err("bad JPEG marker".into());
        }
        let marker = b[pos + 1];
        if marker == 0xFF {
            pos += 1; // fill byte
            continue;
        }
        if marker == 0xDA {
            return Ok(out); // start of scan: metadata is finished
        }
        let len = usize::from(u16::from_be_bytes([b[pos + 2], b[pos + 3]]));
        let payload = b
            .get(pos + 4..pos + 2 + len)
            .ok_or("truncated JPEG segment")?;
        let regenerated = (marker == 0xE0 && payload.starts_with(b"JFIF\0"))
            || (marker == 0xEE && payload.starts_with(b"Adobe"));
        if ((0xE0..=0xEF).contains(&marker) || marker == 0xFE) && !regenerated {
            out.push((marker, payload));
        }
        pos += 2 + len;
    }
    Err("JPEG has no scan data".into())
}
