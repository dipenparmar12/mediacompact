//! The tray icon, drawn in code (a blue rounded square with a down arrow onto a bar) so the
//! executable needs no resource files.

use windows_sys::Win32::Graphics::Gdi::{CreateBitmap, DeleteObject};
use windows_sys::Win32::UI::WindowsAndMessaging::{CreateIconIndirect, HICON, ICONINFO};

const N: usize = 32;

fn pixel(x: usize, y: usize) -> [u8; 4] {
    // BGRA
    let (fx, fy) = (x as f32 + 0.5, y as f32 + 0.5);
    let r = 7.0f32;
    // rounded square body
    let (dx, dy) = (
        (fx - 16.0).abs() - (16.0 - r - 1.0),
        (fy - 16.0).abs() - (16.0 - r - 1.0),
    );
    let outside = dx.max(0.0).hypot(dy.max(0.0)) > r;
    if outside {
        return [0, 0, 0, 0];
    }
    let (xi, yi) = (x as i32, y as i32);
    // arrow shaft, head and base bar
    let shaft = (14..=17).contains(&xi) && (6..=15).contains(&yi);
    let head = (13..=21).contains(&yi) && (xi - 16).abs() <= 8 - (yi - 13);
    let bar = (7..=24).contains(&xi) && (23..=25).contains(&yi);
    if shaft || head || bar {
        [255, 255, 255, 255]
    } else {
        [0xDC, 0x6E, 0x1E, 255]
    }
}

pub fn create() -> HICON {
    let mut color = Vec::with_capacity(N * N * 4);
    for y in 0..N {
        for x in 0..N {
            color.extend(pixel(x, y));
        }
    }
    let mask = [0u8; N * N / 8];
    // SAFETY: bitmaps are created from correctly sized buffers; the icon copies them.
    unsafe {
        let hbm_color = CreateBitmap(N as i32, N as i32, 1, 32, color.as_ptr().cast());
        let hbm_mask = CreateBitmap(N as i32, N as i32, 1, 1, mask.as_ptr().cast());
        let info = ICONINFO {
            fIcon: 1,
            xHotspot: 0,
            yHotspot: 0,
            hbmMask: hbm_mask,
            hbmColor: hbm_color,
        };
        let icon = CreateIconIndirect(&info);
        DeleteObject(hbm_color);
        DeleteObject(hbm_mask);
        icon
    }
}
