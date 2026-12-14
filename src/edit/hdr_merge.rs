// SPDX-License-Identifier: GPL-3.0-only
//! Merge bracketed exposures into one Ultra HDR photo (edit/HdrMerge.kt; Lumen's version of
//! Lightroom's HDR capture merge). All on the CPU:
//!  1. Decode each frame upright (the caller does this, at long edge [MAX_DIM]).
//!  2. Relative exposure from EXIF (time × ISO / f², see [exposure_from_exif]), or estimated from mid-tones.
//!  3. Align by translation with median-threshold bitmaps (robust to exposure).
//!  4. Weighted radiance merge (mid-tones trusted, clipped pixels ignored).
//!  5. Tone-map to an SDR base; the extra brightness becomes the gain map.
//!
//! Writing the Ultra HDR JPEG is the media module's job: it takes [HdrResult] as it is.

use super::round_i;
use crate::img::{Gray, Rgba};

/// Headroom of the gain map in stops: HDR highlights reach up to 2³ = 8× SDR white.
pub const HEADROOM_STOPS: f32 = 3.0;
/// Long edge the frames are decoded at (Kotlin's `maxDim` default).
pub const MAX_DIM: u32 = 2560;

/// Gain-map metadata, exactly what Android's `Hdr.attachGainmap(sdr, gain, HEADROOM_STOPS)` sets on
/// `android.graphics.Gainmap` (all three channels equal; the map itself is single channel):
///
/// - `setRatioMin(1, 1, 1)`, `setRatioMax(8, 8, 8)` (linear ratios; ratio = 2^stops). In Ultra HDR
///   XMP terms (log2): `hdrgm:GainMapMin = 0`, `hdrgm:GainMapMax = 3`.
/// - `setGamma(1, 1, 1)`: `hdrgm:Gamma = 1`.
/// - `setEpsilonSdr(0, 0, 0)`, `setEpsilonHdr(0, 0, 0)`: `hdrgm:OffsetSDR = 0`, `hdrgm:OffsetHDR = 0`.
/// - `minDisplayRatioForHdrTransition = 1`, `displayRatioForFullHdr = 8`:
///   `hdrgm:HDRCapacityMin = 0`, `hdrgm:HDRCapacityMax = 3` (log2).
///
/// So a gain map byte `g` means: HDR = SDR (linear) × 2^(g / 255 × 3).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GainMapParams {
    /// Linear ratio for gain byte 0 (per channel).
    pub ratio_min: [f32; 3],
    /// Linear ratio for gain byte 255 (per channel).
    pub ratio_max: [f32; 3],
    pub gamma: [f32; 3],
    pub epsilon_sdr: [f32; 3],
    pub epsilon_hdr: [f32; 3],
    /// Display HDR/SDR ratio where the gain map starts to apply (linear).
    pub min_display_ratio_for_hdr_transition: f32,
    /// Display HDR/SDR ratio where it applies fully (linear).
    pub display_ratio_for_full_hdr: f32,
}

impl GainMapParams {
    /// Hdr.attachApi34 for `stops` of headroom.
    pub fn for_stops(stops: f32) -> Self {
        let ratio = 2f64.powf(stops as f64) as f32;
        GainMapParams {
            ratio_min: [1.0; 3],
            ratio_max: [ratio; 3],
            gamma: [1.0; 3],
            epsilon_sdr: [0.0; 3],
            epsilon_hdr: [0.0; 3],
            min_display_ratio_for_hdr_transition: 1.0,
            display_ratio_for_full_hdr: ratio,
        }
    }
}

/// The merged photo: SDR base (opaque, sRGB), its gain map at half size and the gain map's metadata.
#[derive(Clone, Debug)]
pub struct HdrResult {
    pub sdr: Rgba,
    /// log2(HDR/SDR) / [HEADROOM_STOPS] × 255, (w/2)×(h/2) (at least 1×1), bilinear-downscaled as on Android.
    pub gain_map: Gray,
    #[cfg_attr(not(test), allow(dead_code))]
    pub params: GainMapParams,
}

/// Relative brightness a frame received from its EXIF: exposure time × ISO / f². `f_number` ≤ 0
/// counts as f/1 and `iso` ≤ 0 as ISO 100; no exposure time means unknown (None).
pub fn exposure_from_exif(exposure_time: f64, f_number: f64, iso: i32) -> Option<f32> {
    let n = if f_number > 0.0 { f_number } else { 1.0 };
    let iso = if iso > 0 { iso } else { 100 };
    if exposure_time <= 0.0 { None } else { Some((exposure_time * iso as f64 / (n * n)) as f32) }
}

fn lin_table() -> [f32; 256] {
    let mut t = [0f32; 256];
    for (i, v) in t.iter_mut().enumerate() {
        *v = (i as f32 / 255.0).powf(2.2);
    }
    t
}

/// Merges 2 to 7 upright frames (`exposures[i]` from [exposure_from_exif], None when unknown;
/// missing entries count as None). Frames of another size than the first are scaled to it.
/// Errors carry the user-visible message.
pub fn merge(frames: &[Rgba], exposures: &[Option<f32>]) -> Result<HdrResult, String> {
    if !(2..=7).contains(&frames.len()) {
        return Err(crate::i18n::t("Select 2 to 7 exposures").to_string());
    }
    let lin = lin_table();
    let (w, h) = (frames[0].w as usize, frames[0].h as usize);
    if w == 0 || h == 0 {
        return Err(crate::i18n::t("Select 2 to 7 exposures").to_string());
    }
    let scaled: Vec<std::borrow::Cow<Rgba>> = frames
        .iter()
        .map(|f| if f.w as usize == w && f.h as usize == h { std::borrow::Cow::Borrowed(f) } else { std::borrow::Cow::Owned(f.resized(w as u32, h as u32)) })
        .collect();
    let px: Vec<&[u8]> = scaled.iter().map(|f| &f.px[..]).collect();
    let n = px.len();

    // 1-2: exposure factors. Middle brightness = reference.
    let exif: Vec<Option<f32>> = (0..n).map(|i| exposures.get(i).copied().flatten()).collect();
    let lumas: Vec<f32> = px.iter().map(|p| mean_luma(p)).collect();
    let mut order: Vec<usize> = (0..n).collect();
    order.sort_by(|&a, &b| lumas[a].partial_cmp(&lumas[b]).unwrap_or(std::cmp::Ordering::Equal));
    let reference = order[n / 2];
    let k: Vec<f32> = (0..n)
        .map(|i| match (exif[i], exif[reference]) {
            (Some(e), Some(er)) => e / er,
            _ => estimate_ratio(px[i], px[reference], &lin),
        })
        .collect();

    // 3: alignment against the reference.
    let shifts: Vec<(i32, i32)> = (0..n).map(|i| if i == reference { (0, 0) } else { align(px[reference], px[i], w, h) }).collect();

    // 4: radiance merge: per-pixel weighted average of linear colour / exposure.
    let mut rad = vec![0f32; w * h * 3];
    super::par_rows(&mut rad, w * 3, |row0, rows| {
        let (wi, hi) = (w as i32, h as i32);
        for ry in 0..rows.len() / (w * 3) {
            let y = (row0 + ry) as i32;
            for x in 0..wi {
                let (mut r, mut g, mut b, mut ws) = (0f32, 0f32, 0f32, 0f32);
                let mut fallback: i32 = -1;
                for i in 0..n {
                    let sx = x + shifts[i].0;
                    let sy = y + shifts[i].1;
                    if sx < 0 || sx >= wi || sy < 0 || sy >= hi {
                        continue;
                    }
                    let o = (sy as usize * w + sx as usize) * 4;
                    let (cr, cg, cb) = (px[i][o] as usize, px[i][o + 1] as usize, px[i][o + 2] as usize);
                    let m = cr.max(cg).max(cb);
                    // Hat weight on the brightest channel: trust mid-tones, ignore clipped/black.
                    let t = m as f32 / 255.0;
                    let wgt = if m >= 250 || m <= 4 { 0.0 } else { 1.0 - (2.0 * t - 1.0).powf(12.0) };
                    if wgt > 0.0 {
                        r += wgt * lin[cr] / k[i];
                        g += wgt * lin[cg] / k[i];
                        b += wgt * lin[cb] / k[i];
                        ws += wgt;
                    }
                    // Fallbacks: darkest frame for blown pixels, brightest for black ones.
                    if fallback < 0 || (m >= 250 && k[i] < k[fallback as usize]) || (m <= 4 && k[i] > k[fallback as usize]) {
                        fallback = i as i32;
                    }
                }
                let o = (ry * w + x as usize) * 3;
                if ws > 0.0 {
                    rows[o] = r / ws;
                    rows[o + 1] = g / ws;
                    rows[o + 2] = b / ws;
                } else if fallback >= 0 {
                    // As in Kotlin, the fallback reads the frame's unshifted pixel.
                    let f = fallback as usize;
                    let c = (y as usize * w + x as usize) * 4;
                    rows[o] = lin[px[f][c] as usize] / k[f];
                    rows[o + 1] = lin[px[f][c + 1] as usize] / k[f];
                    rows[o + 2] = lin[px[f][c + 2] as usize] / k[f];
                }
            }
        }
    });
    drop(scaled);

    // 5: tone map. Exposure so the median sits at middle gray, then extended Reinhard.
    let lum: Vec<f32> = rad.chunks_exact(3).map(|c| 0.2126 * c[0] + 0.7152 * c[1] + 0.0722 * c[2]).collect();
    let mut sorted = lum.clone();
    let cnt = sorted.len();
    let (_, med, _) = sorted.select_nth_unstable_by(cnt / 2, f32::total_cmp);
    let median = med.max(1e-5);
    let wi = ((cnt as f32 * 0.995) as usize).min(cnt - 1);
    let (_, hi_v, _) = sorted.select_nth_unstable_by(wi, f32::total_cmp);
    let scale = 0.18 / median;
    let white = (*hi_v * scale).max(1.0);
    drop(sorted);
    let head = 2f32.powf(HEADROOM_STOPS);
    let mut sdr = Rgba::new(w as u32, h as u32);
    let mut gain = Gray::new(w as u32, h as u32);
    // SDR rows and gain rows in lockstep: zip the two buffers into one per-row job list.
    {
        let threads = super::threads();
        let per = h.div_ceil(threads).max(1);
        let lum = &lum;
        let rad = &rad;
        std::thread::scope(|s| {
            for (k, (srows, grows)) in sdr.px.chunks_mut(per * w * 4).zip(gain.px.chunks_mut(per * w)).enumerate() {
                s.spawn(move || {
                    let base = k * per * w;
                    for (j, g) in grows.iter_mut().enumerate() {
                        let i = base + j;
                        let l = lum[i] * scale;
                        let ld = l * (1.0 + l / (white * white)) / (1.0 + l);
                        let f = if l > 1e-6 { ld / l } else { 0.0 };
                        let enc = |v: f32| round_i((v * scale * f).clamp(0.0, 1.0).powf(1.0 / 2.2) * 255.0) as u8;
                        srows[j * 4..j * 4 + 4].copy_from_slice(&[enc(rad[i * 3]), enc(rad[i * 3 + 1]), enc(rad[i * 3 + 2]), 255]);
                        // HDR keeps the un-compressed highlight luminance, up to the headroom.
                        let boost = if ld > 1e-4 { (l.min(head) / ld).clamp(1.0, head) } else { 1.0 };
                        *g = round_i(boost.ln() / 2f32.ln() / HEADROOM_STOPS * 255.0).clamp(0, 255) as u8;
                    }
                });
            }
        });
    }
    let gain_map = gain.resized((w as u32 / 2).max(1), (h as u32 / 2).max(1));
    Ok(HdrResult { sdr, gain_map, params: GainMapParams::for_stops(HEADROOM_STOPS) })
}

fn mean_luma(p: &[u8]) -> f32 {
    let count = p.len() / 4;
    let mut s: i64 = 0;
    let mut i = 0;
    while i < count {
        let o = i * 4;
        s += p[o] as i64 * 54 + p[o + 1] as i64 * 183 + p[o + 2] as i64 * 19;
        i += 7;
    }
    s as f32 / (count / 7).max(1) as f32
}

/// Median brightness ratio over pixels well exposed in both frames (green channel).
fn estimate_ratio(a: &[u8], reference: &[u8], lin: &[f32; 256]) -> f32 {
    let count = a.len() / 4;
    let mut ratios = vec![];
    let mut i = 0;
    while i < count {
        let la = a[i * 4 + 1] as usize;
        let lr = reference[i * 4 + 1] as usize;
        if (20..=235).contains(&la) && (20..=235).contains(&lr) {
            ratios.push(lin[la] / lin[lr]);
        }
        i += 13;
    }
    if ratios.is_empty() {
        return 1.0;
    }
    ratios.sort_by(f32::total_cmp);
    ratios[ratios.len() / 2].clamp(1.0 / 256.0, 256.0)
}

/// Ward's median-threshold-bitmap alignment, translation only, coarse-to-fine. Returns the shift
/// (dx, dy) such that `img(x + dx, y + dy)` matches `reference(x, y)`.
fn align(reference: &[u8], img: &[u8], w: usize, h: usize) -> (i32, i32) {
    let gray = |p: &[u8]| -> Vec<i32> { p.chunks_exact(4).map(|c| (c[0] as i32 * 54 + c[1] as i32 * 183 + c[2] as i32 * 19) >> 8).collect() };
    let mut g1 = gray(reference);
    let mut g2 = gray(img);
    let (mut cw, mut ch) = (w, h);
    let mut levels: Vec<(Vec<i32>, Vec<i32>, usize, usize)> = vec![(g1.clone(), g2.clone(), cw, ch)];
    while cw.min(ch) > 256 && levels.len() < 6 {
        let (nw, nh) = (cw / 2, ch / 2);
        let down = |g: &[i32]| -> Vec<i32> {
            (0..nw * nh)
                .map(|i| {
                    let x = (i % nw) * 2;
                    let y = (i / nw) * 2;
                    (g[y * cw + x] + g[y * cw + x + 1] + g[(y + 1) * cw + x] + g[(y + 1) * cw + x + 1]) / 4
                })
                .collect()
        };
        g1 = down(&g1);
        g2 = down(&g2);
        cw = nw;
        ch = nh;
        levels.push((g1.clone(), g2.clone(), cw, ch));
    }
    let median = |v: &[i32]| -> i32 {
        let mut c = v.to_vec();
        let mid = c.len() / 2;
        *c.select_nth_unstable(mid).1
    };
    let (mut dx, mut dy) = (0i32, 0i32);
    for (a, b, lw, lh) in levels.iter().rev() {
        let (lw, lh) = (*lw as i32, *lh as i32);
        dx *= 2;
        dy *= 2;
        let ma = median(a);
        let mb = median(b);
        // The nine candidate shifts are independent: count their errors in parallel.
        let cands: Vec<(i32, i32)> = (-1..=1).flat_map(|oy| (-1..=1).map(move |ox| (dx + ox, dy + oy))).collect();
        let errs: Vec<i32> = std::thread::scope(|s| {
            let handles: Vec<_> = cands
                .iter()
                .map(|&(sx, sy)| {
                    s.spawn(move || {
                        let mut err = 0;
                        let mut y = 4;
                        while y < lh - 4 {
                            let mut x = 4;
                            while x < lw - 4 {
                                let x2 = x + sx;
                                let y2 = y + sy;
                                if x2 >= 0 && x2 < lw && y2 >= 0 && y2 < lh {
                                    let va = a[(y * lw + x) as usize];
                                    let vb = b[(y2 * lw + x2) as usize];
                                    // Exclude pixels near the median (noise) from the comparison.
                                    if (va - ma).abs() > 4 && (vb - mb).abs() > 4 && ((va > ma) != (vb > mb)) {
                                        err += 1;
                                    }
                                }
                                x += 2;
                            }
                            y += 2;
                        }
                        err
                    })
                })
                .collect();
            handles.into_iter().map(|h| h.join().unwrap()).collect()
        });
        // First minimum in (oy, ox) order, like the Kotlin loop's strict `<`.
        let mut best = i32::MAX;
        let (mut bx, mut by) = (dx, dy);
        for (&(sx, sy), &e) in cands.iter().zip(&errs) {
            if e < best {
                best = e;
                bx = sx;
                by = sy;
            }
        }
        dx = bx;
        dy = by;
    }
    (dx, dy)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A scene in linear radiance (0..~4, a bright "sun" area beyond SDR white), shot at `ev` stops.
    fn radiance(x: u32, y: u32) -> [f32; 3] {
        let base = 0.05 + 0.4 * ((x as f32 * 0.07).sin() * 0.5 + 0.5) * ((y as f32 * 0.05).cos() * 0.5 + 0.5);
        let sun = if (x as i32 - 150).pow(2) + (y as i32 - 60).pow(2) < 400 { 4.0 } else { 0.0 };
        [base + sun, base * 0.9 + sun, base * 0.7 + sun]
    }

    fn shot(w: u32, h: u32, ev: f32, shift: (i32, i32)) -> Rgba {
        let mut img = Rgba::new(w, h);
        let k = 2f32.powf(ev);
        for y in 0..h {
            for x in 0..w {
                let sx = (x as i32 - shift.0).clamp(0, w as i32 - 1) as u32;
                let sy = (y as i32 - shift.1).clamp(0, h as i32 - 1) as u32;
                let r = radiance(sx, sy);
                let e = |v: f32| ((v * k).clamp(0.0, 1.0).powf(1.0 / 2.2) * 255.0).round() as u8;
                img.put(x, y, [e(r[0]), e(r[1]), e(r[2]), 255]);
            }
        }
        img
    }

    #[test]
    fn merges_brackets_into_sdr_and_gain_map() {
        let (w, h) = (240, 160);
        let frames = vec![shot(w, h, -2.0, (0, 0)), shot(w, h, 0.0, (0, 0)), shot(w, h, 2.0, (0, 0))];
        let r = merge(&frames, &[Some(0.25), Some(1.0), Some(4.0)]).unwrap();
        assert_eq!((r.sdr.w, r.sdr.h), (w, h));
        assert_eq!((r.gain_map.w, r.gain_map.h), (w / 2, h / 2));
        assert_eq!(r.params.ratio_max, [8.0; 3]);
        assert_eq!(r.params.display_ratio_for_full_hdr, 8.0);
        // The sun is bright in SDR and boosted far more in the gain map than the rest (which only
        // gets back what the Reinhard curve compressed).
        let sun = r.sdr.get(150, 60);
        assert!(sun[0] > 200, "{sun:?}");
        let (gs, gd) = (r.gain_map.get(75, 30), r.gain_map.get(10, 70));
        assert!(gs > 120 && gs as i32 > gd as i32 + 60, "sun gain {gs}, shadow gain {gd}");
        // Detail survives: the mid-tones are neither clipped nor flat.
        let (mut lo, mut hi) = (255u8, 0u8);
        for x in 0..100 {
            let v = r.sdr.get(x, 120)[1];
            lo = lo.min(v);
            hi = hi.max(v);
        }
        assert!(hi - lo > 40 && hi < 250 && lo > 5, "range {lo}..{hi}");
        // Without EXIF the exposure ratios are estimated: much the same picture.
        let r2 = merge(&frames, &[None, None, None]).unwrap();
        let d: i64 = r.sdr.px.iter().zip(&r2.sdr.px).map(|(a, b)| (*a as i64 - *b as i64).abs()).sum();
        assert!((d as f64 / r.sdr.px.len() as f64) < 6.0);
    }

    #[test]
    fn aligns_shifted_frames() {
        // Big enough for three pyramid levels (each level searches ±1 pixel).
        let (w, h) = (600, 540);
        let a = shot(w, h, 0.0, (0, 0));
        let b = shot(w, h, 1.0, (3, -2));
        // b(x + 3, y - 2) shows what a shows at (x, y).
        assert_eq!(align(&a.px, &b.px, w as usize, h as usize), (3, -2));
    }

    /// Host timing at full size: `cargo test --release hdr_timing -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn hdr_timing() {
        let (w, h) = (2560, 1920);
        let frames = vec![shot(w, h, -2.0, (0, 0)), shot(w, h, 0.0, (2, 1)), shot(w, h, 2.0, (-1, 3))];
        let t = std::time::Instant::now();
        merge(&frames, &[None, None, None]).unwrap();
        println!("hdr merge 3 x {w}x{h}: {:?}", t.elapsed());
    }

    #[test]
    fn rejects_wrong_counts_and_reads_exif() {
        let f = shot(32, 32, 0.0, (0, 0));
        assert!(merge(std::slice::from_ref(&f), &[]).is_err());
        assert!(merge(&vec![f.clone(); 8], &[]).is_err());
        assert_eq!(exposure_from_exif(0.0, 2.0, 100), None);
        assert_eq!(exposure_from_exif(0.01, 0.0, 0), Some(1.0));
        assert_eq!(exposure_from_exif(0.01, 2.0, 400), Some(1.0));
    }
}
