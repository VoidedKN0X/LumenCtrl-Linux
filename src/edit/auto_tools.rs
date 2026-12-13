// SPDX-License-Identifier: GPL-3.0-only
//! On-device analysis behind Auto, the white-balance eyedropper, auto straighten and heal-source
//! picking (edit/AutoTools.kt). Plain statistics, no ML model and no network: Lumen's own version
//! of Lightroom's "edit suggestions" and upright. All inputs are the upright preview picture
//! (source uv space).

use super::round_i;
use crate::img::Rgba;
use crate::model::params::{EditParams, Param};

fn lin(v: f32) -> f32 {
    v.clamp(0.0, 1.0).powf(2.2)
}

fn srgb(v: f32) -> f32 {
    v.clamp(0.0, 1.0).powf(1.0 / 2.2)
}

/// Rec. 601 luma of an 8-bit pixel, 0..1.
#[inline]
fn luma601(c: [u8; 4]) -> f32 {
    (c[0] as f32 * 0.299 + c[1] as f32 * 0.587 + c[2] as f32 * 0.114) / 255.0
}

/// White balance (temperature, tint) that makes linear (r, g, b) neutral under the shader's model.
pub fn neutralize(r: f32, g: f32, b: f32) -> (f32, f32) {
    let t = ((b - r) / (0.3 * (r + b)).max(1e-4)).clamp(-1.0, 1.0);
    let a = (1.0 + 0.3 * t) * r;
    let i = ((g - a) / (0.15 * a + 0.2 * g).max(1e-4)).clamp(-1.0, 1.0);
    (t, i)
}

/// Eyedropper: average a small patch at source uv (`u`, `v`) and neutralize it. Returns
/// (Temperature, Tint).
pub fn neutral_white_balance(img: &Rgba, u: f32, v: f32) -> (f32, f32) {
    let (w, h) = (img.w as i32, img.h as i32);
    let cx = round_i(u * w as f32);
    let cy = round_i(v * h as f32);
    let rad = (w / 200).max(2);
    let (mut r, mut g, mut b, mut n) = (0f32, 0f32, 0f32, 0);
    for y in cy - rad..=cy + rad {
        for x in cx - rad..=cx + rad {
            if x < 0 || x >= w || y < 0 || y >= h {
                continue;
            }
            let c = img.get(x as u32, y as u32);
            r += lin(c[0] as f32 / 255.0);
            g += lin(c[1] as f32 / 255.0);
            b += lin(c[2] as f32 / 255.0);
            n += 1;
        }
    }
    if n == 0 {
        return (0.0, 0.0);
    }
    let n = n as f32;
    neutralize(r / n, g / n, b / n)
}

/// Auto tone: exposure, contrast, highlights, shadows, whites, blacks, white balance, vibrance, in
/// this order (Kotlin's map order). Apply with [apply_values].
pub fn auto_tone(img: &Rgba) -> Vec<(Param, f32)> {
    let s = img.fit(256);
    let total = s.w as usize * s.h as usize;
    let mut hist = [0i32; 256];
    let (mut rs, mut gs, mut bs, mut ns) = (0f64, 0f64, 0f64, 0);
    for c in s.px.chunks_exact(4) {
        let (r, g, b) = (c[0] as f32 / 255.0, c[1] as f32 / 255.0, c[2] as f32 / 255.0);
        let l = 0.2126 * r + 0.7152 * g + 0.0722 * b;
        hist[round_i(l * 255.0).clamp(0, 255) as usize] += 1;
        if (0.15..=0.85).contains(&l) {
            rs += lin(r) as f64;
            gs += lin(g) as f64;
            bs += lin(b) as f64;
            ns += 1;
        }
    }
    let pct = |q: f32| -> f32 {
        let target = q * total as f32;
        let mut acc = 0;
        for (i, &n) in hist.iter().enumerate() {
            acc += n;
            if acc as f32 >= target {
                return i as f32 / 255.0;
            }
        }
        1.0
    };
    let p50 = pct(0.5).clamp(0.02, 0.98);
    let exposure = ((lin(0.46) / lin(p50)).ln() / 2f32.ln() * 0.8).clamp(-2.0, 2.0);
    let k = 2f32.powf(exposure);
    let after = |p: f32| srgb(lin(p) * k);
    let p005 = after(pct(0.005));
    let p10 = after(pct(0.1));
    let p95 = after(pct(0.95));
    let p995 = after(pct(0.995));

    let mut out = vec![(Param::Exposure, exposure)];
    out.push((Param::Whites, ((0.97 - p995) * 2.5).clamp(-0.6, 0.8)));
    out.push((Param::Blacks, (-(p005 - 0.02) * 4.0).clamp(-0.8, 0.4)));
    out.push((Param::Highlights, if p95 > 0.85 { -((p95 - 0.85) * 4.0).clamp(0.0, 0.6) } else { 0.0 }));
    out.push((Param::Shadows, if p10 < 0.12 { ((0.12 - p10) * 4.0).clamp(0.0, 0.5) } else { 0.0 }));
    out.push((Param::Contrast, ((0.55 - (p95 - p10)) * 0.6).clamp(-0.2, 0.3)));
    out.push((Param::Vibrance, 0.12));
    if ns > 100 {
        let n = ns as f64;
        let (t, i) = neutralize((rs / n) as f32, (gs / n) as f32, (bs / n) as f32);
        // Gray-world is a guess; apply half.
        out.push((Param::Temperature, t * 0.5));
        out.push((Param::Tint, i * 0.5));
    }
    out
}

/// `params` with the given values set (how the editor applies [auto_tone]'s result).
pub fn apply_values(params: &EditParams, values: &[(Param, f32)]) -> EditParams {
    values.iter().fold(params.clone(), |acc, &(p, v)| acc.with(p, v))
}

/// Auto straighten: dominant near-horizontal/vertical edge angle from a Sobel pass, returned as
/// the Straighten value (degrees) for the current orientation, or None if no confident line is
/// found ("No clear horizon or verticals found").
pub fn auto_straighten(img: &Rgba, p: &EditParams) -> Option<f32> {
    let s = img.fit(480);
    let (w, h) = (s.w as usize, s.h as usize);
    let gray: Vec<f32> = s.px.chunks_exact(4).map(|c| luma601([c[0], c[1], c[2], c[3]])).collect();
    let mut bins = [0f32; 161]; // -20..+20 degrees in 0.25 steps
    for y in 1..h.saturating_sub(1) {
        for x in 1..w - 1 {
            let i = y * w + x;
            let gx = gray[i - w + 1] + 2.0 * gray[i + 1] + gray[i + w + 1] - gray[i - w - 1] - 2.0 * gray[i - 1] - gray[i + w - 1];
            let gy = gray[i + w - 1] + 2.0 * gray[i + w] + gray[i + w + 1] - gray[i - w - 1] - 2.0 * gray[i - w] - gray[i - w + 1];
            let mag = gx.hypot(gy);
            if mag < 0.35 {
                continue;
            }
            let line_deg = (gy as f64).atan2(gx as f64).to_degrees() as f32 + 90.0;
            let a = ((line_deg + 45.0) % 90.0 + 90.0) % 90.0 - 45.0;
            if a.abs() > 20.0 {
                continue;
            }
            bins[round_i((a + 20.0) * 4.0).clamp(0, 160) as usize] += mag * mag;
        }
    }
    let smooth: Vec<f32> = (0..161usize).map(|i| (i.saturating_sub(2)..=(i + 2).min(160)).map(|k| bins[k] as f64).sum::<f64>() as f32).collect();
    // maxByOrNull keeps the first of equal maxima.
    let mut peak = 0;
    for i in 1..161 {
        if smooth[i] > smooth[peak] {
            peak = i;
        }
    }
    let total: f32 = bins.iter().sum();
    if total <= 0.0 || smooth[peak] / total < 0.06 {
        return None;
    }
    let (mut num, mut den) = (0f32, 0f32);
    for (i, &b) in bins.iter().enumerate().take((peak + 4).min(160) + 1).skip(peak.saturating_sub(4)) {
        num += (i as f32 / 4.0 - 20.0) * b;
        den += b;
    }
    let phi = if den > 0.0 { num / den } else { peak as f32 / 4.0 - 20.0 };
    // Quarter turns keep the angle mod 90; a horizontal flip mirrors it.
    let oriented = if p.flip_h { -phi } else { phi };
    Some(oriented.clamp(-45.0, 45.0))
}

/// Picks a clean source patch near a heal target (`tx`, `ty` in uv, `radius` in picture heights):
/// similar surroundings, low texture difference. Returns the source centre in uv.
pub fn find_heal_source(img: &Rgba, tx: f32, ty: f32, radius: f32) -> (f32, f32) {
    let (w, h) = (img.w as i32, img.h as i32);
    let a = w as f32 / h as f32;
    let stats = |cx: f32, cy: f32, ring_only: bool| -> (f32, f32) {
        let (mut sum, mut sq, mut n) = (0f32, 0f32, 0);
        let rings: &[f32] = if ring_only { &[1.2, 1.45] } else { &[0.3, 0.65, 0.95] };
        for k in 0..24 {
            let ang = k as f32 * 0.2618;
            for &rr in rings {
                let u = cx + ang.cos() * radius * rr / a;
                let v = cy + ang.sin() * radius * rr;
                let x = round_i(u * w as f32);
                let y = round_i(v * h as f32);
                if x < 0 || x >= w || y < 0 || y >= h {
                    continue;
                }
                let l = luma601(img.get(x as u32, y as u32));
                sum += l;
                sq += l * l;
                n += 1;
            }
        }
        if n == 0 {
            return (0.0, 0.0);
        }
        let m = sum / n as f32;
        (m, (sq / n as f32 - m * m).max(0.0).sqrt())
    };
    let (tm, ts) = stats(tx, ty, true);
    let mut best = (tx + 2.4 * radius / a, ty);
    let mut best_cost = f32::MAX;
    for k in 0..16 {
        let ang = k as f32 * 0.3927;
        for dist in [2.4f32, 3.2] {
            let sx = tx + ang.cos() * radius * dist / a;
            let sy = ty + ang.sin() * radius * dist;
            if sx - radius / a < 0.0 || sx + radius / a > 1.0 || sy - radius < 0.0 || sy + radius > 1.0 {
                continue;
            }
            let (m, sd) = stats(sx, sy, false);
            let cost = (m - tm).abs() + 1.5 * (sd - ts).abs() + 0.02 * dist;
            if cost < best_cost {
                best_cost = cost;
                best = (sx, sy);
            }
        }
    }
    best
}

#[cfg(test)]
mod tests {
    use super::*;

    fn noise_scene(w: u32, h: u32, level: f32) -> Rgba {
        // A textured scene at a given brightness (0..1): deterministic pseudo-noise around `level`.
        let mut img = Rgba::new(w, h);
        let mut s = 12345u32;
        for y in 0..h {
            for x in 0..w {
                s = s.wrapping_mul(1664525).wrapping_add(1013904223);
                let n = ((s >> 24) as f32 / 255.0 - 0.5) * 0.3;
                let v = ((level + n + (x as f32 / w as f32 - 0.5) * 0.2).clamp(0.0, 1.0) * 255.0) as u8;
                img.put(x, y, [v, v, v, 255]);
            }
        }
        img
    }

    fn get(v: &[(Param, f32)], p: Param) -> f32 {
        v.iter().find(|(q, _)| *q == p).map(|x| x.1).unwrap()
    }

    #[test]
    fn auto_tone_moves_exposure_the_right_way() {
        let dark = auto_tone(&noise_scene(300, 200, 0.15));
        let bright = auto_tone(&noise_scene(300, 200, 0.85));
        let mid = auto_tone(&noise_scene(300, 200, 0.46));
        assert!(get(&dark, Param::Exposure) > 0.5, "{dark:?}");
        assert!(get(&bright, Param::Exposure) < -0.3, "{bright:?}");
        assert!(get(&mid, Param::Exposure).abs() < 0.2, "{mid:?}");
        assert_eq!(get(&dark, Param::Vibrance), 0.12);
        // A gray picture needs no white balance correction.
        assert!(get(&mid, Param::Temperature).abs() < 0.02 && get(&mid, Param::Tint).abs() < 0.02);
        let p = apply_values(&EditParams::default(), &dark);
        assert_eq!(p.get(Param::Exposure), get(&dark, Param::Exposure).clamp(-5.0, 5.0));
    }

    #[test]
    fn eyedropper_neutralizes_a_cast() {
        // A neutral patch needs nothing; a bluish one gives a positive temperature (b > r), the
        // same as neutralizing its linear average directly.
        let mut img = Rgba::filled(100, 100, [128, 128, 128, 255]);
        assert_eq!(neutral_white_balance(&img, 0.5, 0.5), (0.0, 0.0));
        img = Rgba::filled(100, 100, [100, 128, 170, 255]);
        let (t, i) = neutral_white_balance(&img, 0.5, 0.5);
        assert!(t > 0.0);
        let (t2, i2) = neutralize(lin(100.0 / 255.0), lin(128.0 / 255.0), lin(170.0 / 255.0));
        assert!((t - t2).abs() < 1e-5 && (i - i2).abs() < 1e-5);
        // Off the picture: no change.
        assert_eq!(neutral_white_balance(&img, 5.0, 5.0), (0.0, 0.0));
    }

    #[test]
    fn straighten_finds_a_tilted_horizon() {
        // Upper half bright sky, lower half dark ground, boundary tilted by about 5 degrees.
        let (w, h) = (400u32, 300u32);
        let tilt = 5f32.to_radians().tan();
        let mut img = Rgba::new(w, h);
        for y in 0..h {
            for x in 0..w {
                let edge = h as f32 / 2.0 + (x as f32 - w as f32 / 2.0) * tilt;
                // Anti-aliased like a real photo's edge (a hard staircase reads as 0° and 45° steps).
                let t = ((y as f32 + 0.5 - edge) / 4.0 + 0.5).clamp(0.0, 1.0);
                let v = (220.0 - 180.0 * t) as u8;
                img.put(x, y, [v, v, v, 255]);
            }
        }
        let a = auto_straighten(&img, &EditParams::default()).expect("a line");
        assert!((a.abs() - 5.0).abs() < 0.6, "angle {a}");
        let mut flipped = EditParams::default();
        flipped.flip_h = true;
        assert_eq!(auto_straighten(&img, &flipped).unwrap(), -a);
        // A flat picture has no line.
        assert_eq!(auto_straighten(&Rgba::filled(200, 100, [90, 90, 90, 255]), &EditParams::default()), None);
    }

    #[test]
    fn heal_source_stays_inside_and_near() {
        let img = noise_scene(300, 200, 0.5);
        let (sx, sy) = find_heal_source(&img, 0.5, 0.5, 0.05);
        let a = 1.5;
        assert!(sx - 0.05 / a >= 0.0 && sx + 0.05 / a <= 1.0 && sy >= 0.05 && sy <= 0.95);
        let d = (((sx - 0.5) * a).powi(2) + (sy - 0.5).powi(2)).sqrt();
        assert!(d > 0.1 && d < 0.17, "distance {d}");
    }
}
