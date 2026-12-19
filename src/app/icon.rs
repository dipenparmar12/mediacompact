//! The tray icon, drawn in code (a blue rounded square with a down arrow onto a bar) so the
//! executable needs no resource files. Each tray state adds a small badge in the lower right
//! corner, the way sync tools show what they are doing:
//!
//! * idle: no badge;
//! * working: a green badge with three dots;
//! * paused: the body turns grey, with a grey badge holding two pause bars;
//! * waiting for resources: an amber badge with clock hands;
//! * needs attention: a red badge with an exclamation mark.

use super::TrayState;
use windows_sys::Win32::Graphics::Gdi::{CreateBitmap, DeleteObject};
use windows_sys::Win32::UI::WindowsAndMessaging::{CreateIconIndirect, HICON, ICONINFO};

const N: usize = 32;
/// Badge centre and radius (pixels of the 32 px icon).
const BADGE_C: f32 = 24.0;
const BADGE_R: f32 = 7.5;
/// Width of the transparent ring that separates the badge from the body.
const BADGE_GAP: f32 = 1.5;

const WHITE: [u8; 4] = [255, 255, 255, 255];
const CLEAR: [u8; 4] = [0, 0, 0, 0];
/// BGRA colours.
const BLUE: [u8; 4] = [0xDC, 0x6E, 0x1E, 255];
const GREY: [u8; 4] = [0x8A, 0x84, 0x80, 255];
const GREEN: [u8; 4] = [0x3C, 0x9E, 0x10, 255];
const DARK_GREY: [u8; 4] = [0x5A, 0x55, 0x52, 255];
const AMBER: [u8; 4] = [0x00, 0x9C, 0xE8, 255];
const RED: [u8; 4] = [0x2B, 0x2B, 0xD1, 255];

fn body(x: usize, y: usize, fill: [u8; 4]) -> [u8; 4] {
    let (fx, fy) = (x as f32 + 0.5, y as f32 + 0.5);
    let r = 7.0f32;
    // rounded square body
    let (dx, dy) = (
        (fx - 16.0).abs() - (16.0 - r - 1.0),
        (fy - 16.0).abs() - (16.0 - r - 1.0),
    );
    let outside = dx.max(0.0).hypot(dy.max(0.0)) > r;
    if outside {
        return CLEAR;
    }
    let (xi, yi) = (x as i32, y as i32);
    // arrow shaft, head and base bar
    let shaft = (14..=17).contains(&xi) && (6..=15).contains(&yi);
    let head = (13..=21).contains(&yi) && (xi - 16).abs() <= 8 - (yi - 13);
    let bar = (7..=24).contains(&xi) && (23..=25).contains(&yi);
    if shaft || head || bar { WHITE } else { fill }
}

/// The white symbol inside a badge, in coordinates relative to the badge centre.
fn glyph(state: TrayState, dx: f32, dy: f32) -> bool {
    match state {
        // Three dots: "busy" (an arc would read as a check mark at this size).
        TrayState::Working => [-3.3f32, 0.0, 3.3]
            .iter()
            .any(|c| (dx - c).hypot(dy) <= 1.4),
        // Two vertical bars.
        TrayState::Paused => {
            dy.abs() <= 3.5 && ((-3.0..=-1.2).contains(&dx) || (1.2..=3.0).contains(&dx))
        }
        // Clock hands: up and to the right from the centre.
        TrayState::Waiting => {
            (dx.abs() <= 0.9 && (-4.0..=0.5).contains(&dy))
                || (dy.abs() <= 0.9 && (-0.5..=3.5).contains(&dx))
        }
        // Exclamation mark.
        TrayState::Attention => {
            (dx.abs() <= 0.9 && (-4.2..=1.0).contains(&dy)) || dx.hypot(dy - 3.2) <= 1.0
        }
        TrayState::Idle => false,
    }
}

fn pixel(state: TrayState, x: usize, y: usize) -> [u8; 4] {
    let fill = if state == TrayState::Paused {
        GREY
    } else {
        BLUE
    };
    let badge = match state {
        TrayState::Idle => return body(x, y, fill),
        TrayState::Working => GREEN,
        TrayState::Paused => DARK_GREY,
        TrayState::Waiting => AMBER,
        TrayState::Attention => RED,
    };
    let (dx, dy) = (x as f32 + 0.5 - BADGE_C, y as f32 + 0.5 - BADGE_C);
    let d = dx.hypot(dy);
    if d <= BADGE_R {
        if glyph(state, dx, dy) { WHITE } else { badge }
    } else if d <= BADGE_R + BADGE_GAP {
        CLEAR // the cut-out ring keeps the badge readable on any taskbar colour
    } else {
        body(x, y, fill)
    }
}

pub fn create(state: TrayState) -> HICON {
    let mut color = Vec::with_capacity(N * N * 4);
    for y in 0..N {
        for x in 0..N {
            color.extend(pixel(state, x, y));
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

/// The icon's pixels as RGBA rows (for the notification icon file): `(size, pixels)`.
pub fn rgba(state: TrayState) -> (u32, Vec<u8>) {
    let mut out = Vec::with_capacity(N * N * 4);
    for y in 0..N {
        for x in 0..N {
            let [b, g, r, a] = pixel(state, x, y);
            out.extend([r, g, b, a]);
        }
    }
    (N as u32, out)
}
