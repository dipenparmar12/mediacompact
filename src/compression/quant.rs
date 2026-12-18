//! Colour quantization (the technique behind TinyPNG and pngquant) and the quality metric used to
//! keep every reduced-quality result above the user's chosen floor.
//!
//! Written from scratch (median cut, a few k-means refinement passes, serpentine Floyd-Steinberg
//! dithering) so the project stays MIT-licensed: pngquant's libimagequant is GPL.
//! Pixels are 8-bit RGBA, alpha is kept (as PNG `tRNS`), and fully transparent pixels are ignored
//! when measuring error.

use std::collections::HashMap;

/// Channel weights roughly following how visible an error is: green most, blue least.
const W: [f32; 4] = [3.0, 4.0, 2.0, 3.0];

pub struct Indexed {
    pub width: u32,
    pub height: u32,
    /// Sorted so entries with alpha < 255 come first (a short `tRNS` chunk is enough).
    pub palette: Vec<[u8; 4]>,
    pub indices: Vec<u8>,
}

fn bin_key(p: &[u8]) -> u32 {
    (u32::from(p[0] >> 3) << 14)
        | (u32::from(p[1] >> 3) << 9)
        | (u32::from(p[2] >> 3) << 4)
        | u32::from(p[3] >> 4)
}

/// Weighted squared distance.
fn dist(a: [f32; 4], b: [f32; 4]) -> f32 {
    let mut d = 0.0;
    for i in 0..4 {
        let t = a[i] - b[i];
        d += W[i] * t * t;
    }
    d
}

struct Bin {
    color: [f32; 4],
    weight: f32,
}

fn histogram(rgba: &[u8]) -> Vec<Bin> {
    let mut map: HashMap<u32, (u64, [u64; 4])> = HashMap::new();
    for p in rgba.chunks_exact(4) {
        let e = map.entry(bin_key(p)).or_insert((0, [0; 4]));
        e.0 += 1;
        for i in 0..4 {
            e.1[i] += u64::from(p[i]);
        }
    }
    let mut bins: Vec<(u32, Bin)> = map
        .into_iter()
        .map(|(k, (n, s))| {
            let n_f = n as f32;
            (
                k,
                Bin {
                    color: [
                        s[0] as f32 / n_f,
                        s[1] as f32 / n_f,
                        s[2] as f32 / n_f,
                        s[3] as f32 / n_f,
                    ],
                    weight: n_f,
                },
            )
        })
        .collect();
    bins.sort_by_key(|(k, _)| *k); // deterministic output
    bins.into_iter().map(|(_, b)| b).collect()
}

/// Median cut: split the box with the largest weighted variance until `n` boxes exist.
fn median_cut(bins: &[Bin], n: usize) -> Vec<[f32; 4]> {
    let mut order: Vec<usize> = (0..bins.len()).collect();
    let mut boxes: Vec<(usize, usize)> = vec![(0, bins.len())];
    let stats = |order: &[usize], (lo, hi): (usize, usize)| -> (f32, usize) {
        let (mut total, mut mean) = (0.0f32, [0.0f32; 4]);
        for &i in &order[lo..hi] {
            total += bins[i].weight;
            for c in 0..4 {
                mean[c] += bins[i].color[c] * bins[i].weight;
            }
        }
        let mut var = [0.0f32; 4];
        for &i in &order[lo..hi] {
            for c in 0..4 {
                let d = bins[i].color[c] - mean[c] / total;
                var[c] += bins[i].weight * d * d;
            }
        }
        let (mut best, mut best_c) = (-1.0f32, 0);
        for c in 0..4 {
            if var[c] * W[c] > best {
                best = var[c] * W[c];
                best_c = c;
            }
        }
        (best, best_c)
    };
    while boxes.len() < n {
        // pick the splittable box with the largest weighted variance
        let mut pick: Option<(usize, f32, usize)> = None;
        for (bi, &b) in boxes.iter().enumerate() {
            if b.1 - b.0 < 2 {
                continue;
            }
            let (score, ch) = stats(&order, b);
            if score > 0.0 && pick.is_none_or(|(_, s, _)| score > s) {
                pick = Some((bi, score, ch));
            }
        }
        let Some((bi, _, ch)) = pick else { break };
        let (lo, hi) = boxes[bi];
        order[lo..hi].sort_by(|&a, &b| bins[a].color[ch].total_cmp(&bins[b].color[ch]));
        let half: f32 = order[lo..hi].iter().map(|&i| bins[i].weight).sum::<f32>() / 2.0;
        let (mut acc, mut cut) = (0.0f32, lo + 1);
        for (off, &i) in order[lo..hi].iter().enumerate() {
            acc += bins[i].weight;
            if acc >= half {
                cut = (lo + off + 1).clamp(lo + 1, hi - 1);
                break;
            }
        }
        boxes[bi] = (lo, cut);
        boxes.push((cut, hi));
    }
    boxes
        .iter()
        .map(|&(lo, hi)| {
            let (mut w, mut m) = (0.0f32, [0.0f32; 4]);
            for &i in &order[lo..hi] {
                w += bins[i].weight;
                for c in 0..4 {
                    m[c] += bins[i].color[c] * bins[i].weight;
                }
            }
            [m[0] / w, m[1] / w, m[2] / w, m[3] / w]
        })
        .collect()
}

fn nearest(palette: &[[f32; 4]], c: [f32; 4]) -> usize {
    let (mut best, mut bi) = (f32::MAX, 0);
    for (i, p) in palette.iter().enumerate() {
        let d = dist(*p, c);
        if d < best {
            best = d;
            bi = i;
        }
    }
    bi
}

/// A few Lloyd iterations on the histogram: moves each palette colour to the weighted centre of
/// the colours it serves, which fixes most of median cut's imprecision.
fn refine(bins: &[Bin], palette: &mut [[f32; 4]], rounds: usize) {
    for _ in 0..rounds {
        let mut sum = vec![[0.0f32; 4]; palette.len()];
        let mut weight = vec![0.0f32; palette.len()];
        for b in bins {
            let i = nearest(palette, b.color);
            weight[i] += b.weight;
            for c in 0..4 {
                sum[i][c] += b.color[c] * b.weight;
            }
        }
        for i in 0..palette.len() {
            if weight[i] > 0.0 {
                palette[i] = [
                    sum[i][0] / weight[i],
                    sum[i][1] / weight[i],
                    sum[i][2] / weight[i],
                    sum[i][3] / weight[i],
                ];
            }
        }
    }
}

/// Reduces `rgba` (width x height, 8-bit) to at most `colors` palette entries.
/// `dither` is the error-diffusion strength, 0.0 (none) to 1.0.
pub fn quantize(rgba: &[u8], width: u32, height: u32, colors: usize, dither: f32) -> Indexed {
    let colors = colors.clamp(2, 256);
    let bins = histogram(rgba);
    let mut pal_f = median_cut(&bins, colors);
    refine(&bins, &mut pal_f, 3);
    // Palette in bytes, transparent entries first.
    let mut order: Vec<usize> = (0..pal_f.len()).collect();
    let to_u8 = |c: [f32; 4]| {
        [
            c[0].round() as u8,
            c[1].round() as u8,
            c[2].round() as u8,
            c[3].round() as u8,
        ]
    };
    order.sort_by_key(|&i| to_u8(pal_f[i])[3]);
    let palette_f: Vec<[f32; 4]> = order.iter().map(|&i| pal_f[i]).collect();
    let palette: Vec<[u8; 4]> = palette_f.iter().map(|&c| to_u8(c)).collect();

    let (w, h) = (width as usize, height as usize);
    let mut cache = vec![u16::MAX; 1 << 19];
    let mut lookup = |c: [f32; 4]| -> usize {
        let q = [
            c[0].clamp(0.0, 255.0) as u8,
            c[1].clamp(0.0, 255.0) as u8,
            c[2].clamp(0.0, 255.0) as u8,
            c[3].clamp(0.0, 255.0) as u8,
        ];
        let k = bin_key(&q) as usize;
        if cache[k] == u16::MAX {
            cache[k] = nearest(
                &palette_f,
                [
                    c[0].clamp(0.0, 255.0),
                    c[1].clamp(0.0, 255.0),
                    c[2].clamp(0.0, 255.0),
                    c[3].clamp(0.0, 255.0),
                ],
            ) as u16;
        }
        cache[k] as usize
    };
    let mut indices = vec![0u8; w * h];
    let mut err_cur = vec![[0.0f32; 3]; w + 2];
    let mut err_next = vec![[0.0f32; 3]; w + 2];
    for y in 0..h {
        let ltr = y % 2 == 0;
        for step in 0..w {
            let x = if ltr { step } else { w - 1 - step };
            let p = &rgba[(y * w + x) * 4..(y * w + x) * 4 + 4];
            let e = err_cur[x + 1];
            let c = [
                f32::from(p[0]) + e[0],
                f32::from(p[1]) + e[1],
                f32::from(p[2]) + e[2],
                f32::from(p[3]),
            ];
            let idx = lookup(c);
            indices[y * w + x] = idx as u8;
            if dither > 0.0 && p[3] > 0 {
                let pal = palette_f[idx];
                let d = [
                    (c[0] - pal[0]) * dither,
                    (c[1] - pal[1]) * dither,
                    (c[2] - pal[2]) * dither,
                ];
                let (fwd, back): (isize, isize) = if ltr { (1, -1) } else { (-1, 1) };
                let at = |x: usize, dx: isize| (x as isize + 1 + dx) as usize;
                for ch in 0..3 {
                    err_cur[at(x, fwd)][ch] += d[ch] * 7.0 / 16.0;
                    err_next[at(x, back)][ch] += d[ch] * 3.0 / 16.0;
                    err_next[at(x, 0)][ch] += d[ch] * 5.0 / 16.0;
                    err_next[at(x, fwd)][ch] += d[ch] * 1.0 / 16.0;
                }
            }
        }
        std::mem::swap(&mut err_cur, &mut err_next);
        err_next.iter_mut().for_each(|e| *e = [0.0; 3]);
    }
    Indexed {
        width,
        height,
        palette,
        indices,
    }
}

/// Expands an indexed image back to RGBA8 (what a decoder would show).
pub fn to_rgba(ix: &Indexed) -> Vec<u8> {
    let mut out = Vec::with_capacity(ix.indices.len() * 4);
    for &i in &ix.indices {
        out.extend_from_slice(&ix.palette[usize::from(i)]);
    }
    out
}

/// Peak signal-to-noise ratio in dB between two RGBA8 buffers of the same size, alpha-aware:
/// colour error counts in proportion to how opaque the source pixel is, alpha error counts fully.
/// Identical images give 99.
pub fn psnr_rgba(source: &[u8], other: &[u8]) -> f64 {
    debug_assert_eq!(source.len(), other.len());
    let (mut rgb_err, mut a_weight, mut a_err) = (0.0f64, 0.0f64, 0.0f64);
    for (s, o) in source.chunks_exact(4).zip(other.chunks_exact(4)) {
        let a = f64::from(s[3]) / 255.0;
        let d = |i: usize| {
            let t = f64::from(s[i]) - f64::from(o[i]);
            t * t
        };
        rgb_err += a * (d(0) + d(1) + d(2));
        a_weight += 3.0 * a;
        a_err += d(3);
    }
    let n = (source.len() / 4).max(1) as f64;
    let mse = rgb_err / a_weight.max(1.0) + a_err / n;
    if mse <= 0.0 {
        99.0
    } else {
        (10.0 * (255.0f64 * 255.0 / mse).log10()).min(99.0)
    }
}

/// Encodes an indexed image as a PNG (`PLTE` + `tRNS`, 8-bit; oxipng then packs it to fewer bits).
pub fn encode_png(ix: &Indexed) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    let mut enc = png::Encoder::new(&mut out, ix.width, ix.height);
    enc.set_color(png::ColorType::Indexed);
    enc.set_depth(png::BitDepth::Eight);
    enc.set_compression(png::Compression::Fast);
    enc.set_palette(
        ix.palette
            .iter()
            .flat_map(|c| [c[0], c[1], c[2]])
            .collect::<Vec<u8>>(),
    );
    let transparent = ix
        .palette
        .iter()
        .rposition(|c| c[3] < 255)
        .map_or(0, |i| i + 1);
    if transparent > 0 {
        enc.set_trns(
            ix.palette[..transparent]
                .iter()
                .map(|c| c[3])
                .collect::<Vec<u8>>(),
        );
    }
    let mut w = enc.write_header().map_err(|e| format!("PNG header: {e}"))?;
    w.write_image_data(&ix.indices)
        .map_err(|e| format!("PNG data: {e}"))?;
    w.finish().map_err(|e| format!("PNG finish: {e}"))?;
    Ok(out)
}
