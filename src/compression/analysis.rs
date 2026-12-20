//! Lightweight content classification for the adaptive effort setting.
//!
//! The image is sampled on a fixed grid (at most about 65,536 pixels), so this costs little time
//! and no extra image-sized memory. It uses only colour diversity, colour entropy and
//! transparency; there is no model and no external service.

use crate::config::Effort;
use image::{DynamicImage, GenericImageView};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContentClass {
    /// Text, code, terminal and application UI: few colours or low colour entropy.
    Screenshot,
    /// Photographs and other continuous-tone images.
    Photo,
    /// Noise-like images with nearly uniform colour distribution.
    HighEntropy,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Analysis {
    pub class: ContentClass,
    pub transparent: bool,
    pub entropy: f32,
    pub distinct_bins: usize,
    pub samples: usize,
}

impl Analysis {
    /// Encoding effort chosen for this content. Screenshots benefit from a stronger lossless
    /// pass; photographs and noise-like images use the fast pass.
    pub fn effort(&self) -> Effort {
        match self.class {
            ContentClass::Screenshot => Effort::Balanced,
            ContentClass::Photo | ContentClass::HighEntropy => Effort::Eco,
        }
    }

    /// Lossless WebP usually beats PNG for UI and photographs; for noise-like images, skip the
    /// expensive WebP attempt and use the cheap PNG pass.
    pub fn prefer_webp(&self) -> bool {
        self.class != ContentClass::HighEntropy
    }
}

const MAX_SAMPLES: u64 = 65_536;

pub fn analyze(img: &DynamicImage) -> Analysis {
    let (w, h) = (img.width(), img.height());
    if w == 0 || h == 0 {
        return Analysis {
            class: ContentClass::Screenshot,
            transparent: false,
            entropy: 0.0,
            distinct_bins: 0,
            samples: 0,
        };
    }
    let total = u64::from(w) * u64::from(h);
    let step = (((total + MAX_SAMPLES - 1) / MAX_SAMPLES) as f64)
        .sqrt()
        .ceil()
        .max(1.0) as u32;
    // 12-bit quantized colour histogram: 4 bits for each of red, green and blue.
    let mut hist = [0u32; 4096];
    let mut transparent = false;
    let mut samples = 0usize;
    let mut y = 0u32;
    while y < h {
        let mut x = 0u32;
        while x < w {
            let p = img.get_pixel(x, y);
            if p[3] < 255 {
                transparent = true;
            }
            let bin =
                ((p[0] >> 4) as usize) << 8 | ((p[1] >> 4) as usize) << 4 | (p[2] >> 4) as usize;
            hist[bin] += 1;
            samples += 1;
            x = x.saturating_add(step);
        }
        y = y.saturating_add(step);
    }
    if samples == 0 {
        return Analysis {
            class: ContentClass::Screenshot,
            transparent,
            entropy: 0.0,
            distinct_bins: 0,
            samples: 0,
        };
    }
    let distinct_bins = hist.iter().filter(|&&c| c > 0).count();
    let total = samples as f32;
    let entropy: f32 = hist
        .iter()
        .filter(|&&c| c > 0)
        .map(|&c| {
            let p = c as f32 / total;
            -p * p.log2()
        })
        .sum();
    let class = if distinct_bins <= 1500 || entropy < 8.5 {
        ContentClass::Screenshot
    } else if entropy >= 11.5 {
        ContentClass::HighEntropy
    } else {
        ContentClass::Photo
    };
    Analysis {
        class,
        transparent,
        entropy,
        distinct_bins,
        samples,
    }
}
