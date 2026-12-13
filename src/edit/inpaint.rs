// SPDX-License-Identifier: GPL-3.0-only
//! Object removal without a model (edit/Inpaint.kt): fills a hole with texture copied from the rest
//! of the picture, the way content-aware fill works. A coarse-to-fine pyramid; at every level
//! PatchMatch (Barnes et al. 2009) finds, for each 7×7 patch that touches the hole, the most similar
//! patch fully outside it, and every hole pixel then takes the average of what the overlapping
//! patches propose (Wexler et al. 2007). Known pixels are never changed.
//!
//! Same constants, steps and random generator as the Kotlin code. Two things run in parallel:
//! voting (a gather in the same summation order, so bit-identical) and the PatchMatch sweeps of
//! big levels, which are split into horizontal bands with their own random streams drawn from the
//! main one (deterministic for a given picture and seed, whatever the core count). Levels with fewer
//! than [BAND_ROWS] rows run as a single band, exactly like the Kotlin loop.

use std::sync::atomic::{AtomicBool, Ordering};

use super::{Cancelled, KotlinRandom};
use crate::img::Rgba;

/// Patch radius: 7×7 patches.
const R: i32 = 3;
/// Stop shrinking below this.
const MIN_LEVEL_SIZE: usize = 24;
/// Rows per PatchMatch band at least; at most [MAX_BANDS] bands.
const BAND_ROWS: usize = 48;
const MAX_BANDS: usize = 8;

/// `img` is the picture, `hole` marks the pixels to fill (true = fill), one per pixel. Returns a
/// new picture with the hole filled (opaque) and everything else unchanged. `cancel` is checked
/// between steps. Kotlin's default seed is 7.
pub fn fill(img: &Rgba, hole: &[bool], seed: i32, cancel: &AtomicBool) -> Result<Rgba, Cancelled> {
    let w = img.w as usize;
    let h = img.h as usize;
    assert_eq!(hole.len(), w * h, "hole mask size");
    if !hole.iter().any(|&b| b) {
        return Ok(img.clone());
    }
    let mut rnd = KotlinRandom::new(seed);

    // Level 0 = full size; each next level is half as big.
    let mut imgs: Vec<Vec<f32>> = vec![];
    let mut masks: Vec<Vec<bool>> = vec![];
    let mut ws: Vec<usize> = vec![w];
    let mut hs: Vec<usize> = vec![h];
    let mut f = vec![0f32; w * h * 3];
    for i in 0..w * h {
        f[i * 3] = img.px[i * 4] as f32;
        f[i * 3 + 1] = img.px[i * 4 + 1] as f32;
        f[i * 3 + 2] = img.px[i * 4 + 2] as f32;
    }
    imgs.push(f);
    masks.push(hole.to_vec());
    loop {
        let (lw, lh) = (*ws.last().unwrap(), *hs.last().unwrap());
        if !(lw.min(lh) / 2 >= MIN_LEVEL_SIZE && hole_extent(masks.last().unwrap(), lw, lh) > 2 * R as usize + 1) {
            break;
        }
        let (ni, nm) = down(imgs.last().unwrap(), masks.last().unwrap(), lw, lh);
        imgs.push(ni);
        masks.push(nm);
        ws.push(lw / 2);
        hs.push(lh / 2);
    }

    // Coarsest level: start from a smooth guess grown in from the hole's edge.
    let mut level = imgs.len() - 1;
    let mut cur = imgs[level].clone();
    diffuse(&mut cur, &masks[level], ws[level], hs[level]);
    let mut nnf: Option<Vec<i32>> = None;
    loop {
        let (lw, lh) = (ws[level], hs[level]);
        let m = &masks[level];
        let em_steps = if level == 0 { 2 } else { 4 };
        for _ in 0..em_steps {
            if cancel.load(Ordering::Relaxed) {
                return Err(Cancelled);
            }
            let field = patch_match(&cur, m, lw, lh, nnf.as_deref(), &mut rnd, if level == 0 { 3 } else { 5 });
            vote(&mut cur, m, lw, lh, &field);
            nnf = Some(field);
        }
        if level == 0 {
            break;
        }
        // Up one level: the known pixels come from the real picture, the hole from this level's result.
        let up = level - 1;
        let (uw, uh) = (ws[up], hs[up]);
        let mut next = imgs[up].clone();
        let um = &masks[up];
        for y in 0..uh {
            for x in 0..uw {
                let i = y * uw + x;
                if !um[i] {
                    continue;
                }
                let sx = (x / 2).min(lw - 1);
                let sy = (y / 2).min(lh - 1);
                let j = sy * lw + sx;
                next[i * 3..i * 3 + 3].copy_from_slice(&cur[j * 3..j * 3 + 3]);
            }
        }
        nnf = Some(up_nnf(nnf.as_deref().unwrap(), lw, lh, uw, uh));
        cur = next;
        level = up;
    }

    let mut out = img.clone();
    for i in 0..w * h {
        if hole[i] {
            // Float.toInt() truncates, then coerceIn(0, 255).
            let c = |v: f32| (v as i32).clamp(0, 255) as u8;
            out.px[i * 4..i * 4 + 4].copy_from_slice(&[c(cur[i * 3]), c(cur[i * 3 + 1]), c(cur[i * 3 + 2]), 255]);
        }
    }
    Ok(out)
}

/// Largest side of the hole's bounding box.
fn hole_extent(m: &[bool], w: usize, h: usize) -> usize {
    let (mut x0, mut y0, mut x1, mut y1) = (w as i64, h as i64, -1i64, -1i64);
    for y in 0..h {
        for x in 0..w {
            if m[y * w + x] {
                x0 = x0.min(x as i64);
                x1 = x1.max(x as i64);
                y0 = y0.min(y as i64);
                y1 = y1.max(y as i64);
            }
        }
    }
    if x1 < 0 { 0 } else { ((x1 - x0).max(y1 - y0) + 1) as usize }
}

/// Half size: average of known pixels; a pixel is a hole if any of its four was.
fn down(img: &[f32], m: &[bool], w: usize, h: usize) -> (Vec<f32>, Vec<bool>) {
    let nw = w / 2;
    let nh = h / 2;
    let mut o = vec![0f32; nw * nh * 3];
    let mut om = vec![false; nw * nh];
    for y in 0..nh {
        for x in 0..nw {
            let (mut r, mut g, mut b, mut n, mut any_hole) = (0f32, 0f32, 0f32, 0, false);
            for dy in 0..2 {
                for dx in 0..2 {
                    let i = (2 * y + dy) * w + 2 * x + dx;
                    if m[i] {
                        any_hole = true;
                        continue;
                    }
                    r += img[i * 3];
                    g += img[i * 3 + 1];
                    b += img[i * 3 + 2];
                    n += 1;
                }
            }
            let j = y * nw + x;
            om[j] = any_hole;
            if n > 0 {
                let n = n as f32;
                o[j * 3] = r / n;
                o[j * 3 + 1] = g / n;
                o[j * 3 + 2] = b / n;
            }
        }
    }
    (o, om)
}

/// Fills the hole layer by layer from its edge with the mean of already-known neighbours.
fn diffuse(img: &mut [f32], m: &[bool], w: usize, h: usize) {
    let mut known: Vec<bool> = m.iter().map(|&b| !b).collect();
    let mut remaining = m.iter().filter(|&&b| b).count();
    if remaining == w * h {
        img.fill(128.0);
        return;
    }
    let mut fill_now = vec![];
    while remaining > 0 {
        fill_now.clear();
        for y in 0..h {
            for x in 0..w {
                let i = y * w + x;
                if known[i] {
                    continue;
                }
                let (mut r, mut g, mut b, mut n) = (0f32, 0f32, 0f32, 0);
                for dy in -1i64..=1 {
                    for dx in -1i64..=1 {
                        let xx = x as i64 + dx;
                        let yy = y as i64 + dy;
                        if xx < 0 || yy < 0 || xx >= w as i64 || yy >= h as i64 {
                            continue;
                        }
                        let j = yy as usize * w + xx as usize;
                        if !known[j] {
                            continue;
                        }
                        r += img[j * 3];
                        g += img[j * 3 + 1];
                        b += img[j * 3 + 2];
                        n += 1;
                    }
                }
                if n > 0 {
                    let n = n as f32;
                    img[i * 3] = r / n;
                    img[i * 3 + 1] = g / n;
                    img[i * 3 + 2] = b / n;
                    fill_now.push(i);
                }
            }
        }
        if fill_now.is_empty() {
            break;
        }
        for &i in &fill_now {
            known[i] = true;
        }
        remaining -= fill_now.len();
    }
}

/// Pixels whose patch fits in the picture and contains no hole pixel: the places patches may be copied from.
fn valid_sources(m: &[bool], w: usize, h: usize) -> Vec<bool> {
    // Summed-area table of the hole.
    let mut sat = vec![0i32; (w + 1) * (h + 1)];
    for y in 0..h {
        let mut row = 0;
        for x in 0..w {
            if m[y * w + x] {
                row += 1;
            }
            sat[(y + 1) * (w + 1) + x + 1] = sat[y * (w + 1) + x + 1] + row;
        }
    }
    let r = R as usize;
    let mut v = vec![false; w * h];
    if w > 2 * r && h > 2 * r {
        for y in r..h - r {
            for x in r..w - r {
                let (x0, y0, x1, y1) = (x - r, y - r, x + r + 1, y + r + 1);
                let holes = sat[y1 * (w + 1) + x1] - sat[y0 * (w + 1) + x1] - sat[y1 * (w + 1) + x0] + sat[y0 * (w + 1) + x0];
                v[y * w + x] = holes == 0;
            }
        }
    }
    v
}

/// Targets: patch centres whose patch touches the hole, in index order.
fn targets(m: &[bool], w: usize, h: usize) -> Vec<usize> {
    let r = R as usize;
    let mut t = vec![false; w * h];
    for y in 0..h {
        for x in 0..w {
            if m[y * w + x] {
                for yy in y.saturating_sub(r)..=(y + r).min(h - 1) {
                    for xx in x.saturating_sub(r)..=(x + r).min(w - 1) {
                        t[yy * w + xx] = true;
                    }
                }
            }
        }
    }
    (0..w * h).filter(|&i| t[i]).collect()
}

/// Patch distance (sum of squared differences), stopping early once it passes `best`. Off-picture pixels are skipped.
#[inline]
fn dist(img: &[f32], w: i32, h: i32, tx: i32, ty: i32, sx: i32, sy: i32, best: f32) -> f32 {
    let mut d = 0f32;
    for dy in -R..=R {
        let y = ty + dy;
        if y < 0 || y >= h {
            continue;
        }
        let srow = (sy + dy) * w;
        let trow = y * w;
        for dx in -R..=R {
            let x = tx + dx;
            if x < 0 || x >= w {
                continue;
            }
            let a = ((trow + x) * 3) as usize;
            let b = ((srow + sx + dx) * 3) as usize;
            let dr = img[a] - img[b];
            let dg = img[a + 1] - img[b + 1];
            let db = img[a + 2] - img[b + 2];
            d += dr * dr + dg * dg + db * db;
        }
        if d >= best {
            return d;
        }
    }
    d
}

/// Read-only state of one PatchMatch sweep.
struct Sweep<'a> {
    img: &'a [f32],
    valid: &'a [bool],
    is_target: &'a [bool],
    /// The field as it was before this sweep: read for neighbours outside the band.
    before: &'a [i32],
    w: i32,
    h: i32,
    max_radius: i32,
    forward: bool,
}

impl Sweep<'_> {
    /// One propagation + random-search pass over `tg` (targets of rows `row0..`), updating the
    /// band's slice of the field and costs (which start at row `row0`).
    fn run(&self, tg: &[usize], row0: usize, nnf: &mut [i32], cost: &mut [f32], rnd: &mut KotlinRandom) {
        let w = self.w;
        let base = row0 * w as usize;
        let band_end = base + nnf.len();
        let step = if self.forward { 1 } else { -1 };
        let mut one = |t: usize, nnf: &mut [i32], cost: &mut [f32]| {
            let tx = (t % w as usize) as i32;
            let ty = (t / w as usize) as i32;
            let mut best = nnf[t - base];
            let mut best_cost = cost[t - base];
            // Propagation: shift the neighbour's match by one pixel.
            for (nx, ny) in [(tx - step, ty), (tx, ty - step)] {
                if nx < 0 || ny < 0 || nx >= w || ny >= self.h {
                    continue;
                }
                let n = (ny * w + nx) as usize;
                let nn = if n >= base && n < band_end { nnf[n - base] } else { self.before[n] };
                if !self.is_target[n] || nn < 0 {
                    continue;
                }
                let cx = nn % w + (tx - nx);
                let cy = nn / w + (ty - ny);
                if cx < 0 || cy < 0 || cx >= w || cy >= self.h {
                    continue;
                }
                let c = cy * w + cx;
                if !self.valid[c as usize] || c == best {
                    continue;
                }
                let d = dist(self.img, w, self.h, tx, ty, cx, cy, best_cost);
                if d < best_cost {
                    best_cost = d;
                    best = c;
                }
            }
            // Random search in shrinking windows around the current best.
            let mut radius = self.max_radius;
            while radius >= 1 {
                let cx = (best % w + rnd.next_range(-radius, radius + 1)).clamp(0, w - 1);
                let cy = (best / w + rnd.next_range(-radius, radius + 1)).clamp(0, self.h - 1);
                let c = cy * w + cx;
                if self.valid[c as usize] && c != best {
                    let d = dist(self.img, w, self.h, tx, ty, cx, cy, best_cost);
                    if d < best_cost {
                        best_cost = d;
                        best = c;
                    }
                }
                radius /= 2;
            }
            nnf[t - base] = best;
            cost[t - base] = best_cost;
        };
        if self.forward {
            for &t in tg {
                one(t, nnf, cost);
            }
        } else {
            for &t in tg.iter().rev() {
                one(t, nnf, cost);
            }
        }
    }
}

/// Nearest-neighbour field for every target: index of the source centre. Starts from `prev` where
/// it is still valid, else from random sources; then propagation and random search.
fn patch_match(img: &[f32], m: &[bool], w: usize, h: usize, prev: Option<&[i32]>, rnd: &mut KotlinRandom, iterations: usize) -> Vec<i32> {
    let valid = valid_sources(m, w, h);
    let sources: Vec<i32> = (0..w * h).filter(|&i| valid[i]).map(|i| i as i32).collect();
    let mut nnf = vec![-1i32; w * h];
    if sources.is_empty() {
        return nnf;
    }
    let tg = targets(m, w, h);
    let mut cost = vec![f32::MAX; w * h];
    for &t in &tg {
        let p = match prev.and_then(|p| p.get(t)).copied() {
            Some(p) if p >= 0 && valid[p as usize] => p,
            _ => sources[rnd.next_below(sources.len() as i32) as usize],
        };
        nnf[t] = p;
    }
    // Initial costs: independent per target.
    {
        let (wi, hi) = (w as i32, h as i32);
        let nnf_ref = &nnf;
        super::par_rows(&mut cost, w, |row0, rows| {
            let base = row0 * w;
            for (k, c) in rows.iter_mut().enumerate() {
                let t = base + k;
                let p = nnf_ref[t];
                if p >= 0 {
                    *c = dist(img, wi, hi, (t % w) as i32, (t / w) as i32, p % wi, p / wi, f32::MAX);
                }
            }
        });
    }
    let mut is_target = vec![false; w * h];
    for &t in &tg {
        is_target[t] = true;
    }

    // Bands: contiguous row ranges, each with the slice of targets that lies in it.
    let bands = (h / BAND_ROWS).clamp(1, MAX_BANDS);
    let rows_per = h.div_ceil(bands);
    let mut band_tg: Vec<(usize, &[usize])> = vec![];
    {
        let mut start = 0;
        for b in 0..bands {
            let row0 = b * rows_per;
            let end_idx = ((b + 1) * rows_per).min(h) * w;
            let mut end = start;
            while end < tg.len() && tg[end] < end_idx {
                end += 1;
            }
            band_tg.push((row0, &tg[start..end]));
            start = end;
        }
    }

    for it in 0..iterations {
        let forward = it % 2 == 0;
        if bands == 1 {
            // The Kotlin loop exactly: one sweep, the main random stream.
            let before = vec![];
            let sw = Sweep { img, valid: &valid, is_target: &is_target, before: &before, w: w as i32, h: h as i32, max_radius: w.max(h) as i32, forward };
            sw.run(&tg, 0, &mut nnf, &mut cost, rnd);
            continue;
        }
        let before = nnf.clone();
        let mut streams: Vec<KotlinRandom> = (0..bands).map(|_| KotlinRandom::new(rnd.next_int())).collect();
        let sw = Sweep { img, valid: &valid, is_target: &is_target, before: &before, w: w as i32, h: h as i32, max_radius: w.max(h) as i32, forward };
        std::thread::scope(|s| {
            let mut nrest: &mut [i32] = &mut nnf;
            let mut crest: &mut [f32] = &mut cost;
            for ((row0, tgs), stream) in band_tg.iter().zip(streams.iter_mut()) {
                let rows = rows_per.min(h - row0);
                let (nb, nr) = std::mem::take(&mut nrest).split_at_mut(rows * w);
                let (cb, cr) = std::mem::take(&mut crest).split_at_mut(rows * w);
                nrest = nr;
                crest = cr;
                if tgs.is_empty() {
                    continue;
                }
                let sw = &sw;
                let row0 = *row0;
                let tgs: &[usize] = tgs;
                s.spawn(move || sw.run(tgs, row0, nb, cb, stream));
            }
        });
    }
    nnf
}

/// Each hole pixel becomes the weighted mean of what every overlapping patch's match says it should
/// be. Written as a gather over the targets around each pixel, visited in increasing target index
/// like Kotlin's scatter, so the sums come out the same.
fn vote(img: &mut Vec<f32>, m: &[bool], w: usize, h: usize, nnf: &[i32]) {
    let src = img.clone();
    let (wi, hi) = (w as i32, h as i32);
    super::par_rows(img, w * 3, |row0, rows| {
        let nrows = rows.len() / (w * 3);
        for ry in 0..nrows {
            let y = (row0 + ry) as i32;
            for x in 0..wi {
                let i = (y * wi + x) as usize;
                if !m[i] {
                    continue;
                }
                let (mut ar, mut ag, mut ab, mut ws) = (0f32, 0f32, 0f32, 0f32);
                // Target t = pixel − (dx, dy); increasing t means dy and dx going down.
                for dy in (-R..=R).rev() {
                    let ty = y - dy;
                    if ty < 0 || ty >= hi {
                        continue;
                    }
                    for dx in (-R..=R).rev() {
                        let tx = x - dx;
                        if tx < 0 || tx >= wi {
                            continue;
                        }
                        let s = nnf[(ty * wi + tx) as usize];
                        if s < 0 {
                            continue;
                        }
                        let j = (((s / wi + dy) * wi + s % wi + dx) * 3) as usize;
                        // Patch centres count more than their edges, which keeps edges crisp.
                        let wt = 1.0 / (1.0 + (dx * dx) as f32 + (dy * dy) as f32);
                        ar += src[j] * wt;
                        ag += src[j + 1] * wt;
                        ab += src[j + 2] * wt;
                        ws += wt;
                    }
                }
                if ws > 0.0 {
                    let o = (ry * w + x as usize) * 3;
                    rows[o] = ar / ws;
                    rows[o + 1] = ag / ws;
                    rows[o + 2] = ab / ws;
                }
            }
        }
    });
}

/// Doubles a field's resolution: each target takes its parent's match, scaled.
fn up_nnf(nnf: &[i32], w: usize, h: usize, uw: usize, uh: usize) -> Vec<i32> {
    let mut out = vec![-1i32; uw * uh];
    for y in 0..uh {
        for x in 0..uw {
            let px = (x / 2).min(w - 1);
            let py = (y / 2).min(h - 1);
            let s = nnf[py * w + px];
            if s < 0 {
                continue;
            }
            let s = s as usize;
            let sx = (s % w) * 2 + (x % 2);
            let sy = (s / w) * 2 + (y % 2);
            if sx < uw && sy < uh {
                out[y * uw + x] = (sy * uw + sx) as i32;
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Vertical stripes with a gentle vertical gradient, so the fill has structure to continue.
    fn striped(w: u32, h: u32) -> Rgba {
        let mut img = Rgba::new(w, h);
        for y in 0..h {
            for x in 0..w {
                let stripe = if (x / 8) % 2 == 0 { 200u8 } else { 40u8 };
                let g = (60 + y * 120 / h) as u8;
                img.put(x, y, [stripe, g, 255 - stripe, 255]);
            }
        }
        img
    }

    fn square_hole(w: u32, h: u32, x0: u32, y0: u32, s: u32) -> Vec<bool> {
        let mut m = vec![false; (w * h) as usize];
        for y in y0..y0 + s {
            for x in x0..x0 + s {
                m[(y * w + x) as usize] = true;
            }
        }
        m
    }

    #[test]
    fn fills_hole_plausibly_and_keeps_the_rest() {
        let (w, h) = (160, 120);
        let img = striped(w, h);
        let hole = square_hole(w, h, 60, 40, 30);
        let mut holed = img.clone();
        for (i, &b) in hole.iter().enumerate() {
            if b {
                holed.px[i * 4..i * 4 + 3].copy_from_slice(&[255, 0, 255]); // garbage the fill must not use
            }
        }
        let out = fill(&holed, &hole, 7, &AtomicBool::new(false)).unwrap();
        // Outside the hole: untouched, byte for byte.
        for (i, &b) in hole.iter().enumerate() {
            if !b {
                assert_eq!(&out.px[i * 4..i * 4 + 4], &holed.px[i * 4..i * 4 + 4]);
            }
        }
        // Inside: close to the real picture on average (stripes continue, gradient follows), and only
        // colours that exist in the picture.
        let mut err = 0f64;
        let mut n = 0f64;
        for (i, &b) in hole.iter().enumerate() {
            if b {
                let r = out.px[i * 4];
                assert!(r < 230 && r > 20, "red {r} not from the stripes");
                assert_eq!(out.px[i * 4 + 3], 255);
                for k in 0..3 {
                    err += (out.px[i * 4 + k] as f64 - img.px[i * 4 + k] as f64).abs();
                }
                n += 3.0;
            }
        }
        let mae = err / n;
        assert!(mae < 30.0, "mean abs error {mae}");
    }

    #[test]
    fn deterministic_and_cancellable() {
        let (w, h) = (128, 128);
        let img = striped(w, h);
        let hole = square_hole(w, h, 40, 50, 24);
        let a = fill(&img, &hole, 7, &AtomicBool::new(false)).unwrap();
        let b = fill(&img, &hole, 7, &AtomicBool::new(false)).unwrap();
        assert_eq!(a.px, b.px);
        assert_eq!(fill(&img, &hole, 7, &AtomicBool::new(true)).unwrap_err(), Cancelled);
        // No hole: the same picture back.
        assert_eq!(fill(&img, &vec![false; (w * h) as usize], 7, &AtomicBool::new(false)).unwrap().px, img.px);
    }

    #[test]
    fn gradient_fill_is_smooth() {
        let (w, h) = (96, 96);
        let mut img = Rgba::new(w, h);
        for y in 0..h {
            for x in 0..w {
                img.put(x, y, [(x * 2) as u8, (y * 2) as u8, 128, 255]);
            }
        }
        let hole = square_hole(w, h, 36, 36, 20);
        let out = fill(&img, &hole, 7, &AtomicBool::new(false)).unwrap();
        for (i, &b) in hole.iter().enumerate() {
            if b {
                for k in 0..3 {
                    let d = (out.px[i * 4 + k] as i32 - img.px[i * 4 + k] as i32).abs();
                    assert!(d < 40, "channel {k} off by {d}");
                }
            }
        }
    }

    /// Host timing of a typical removal work area: `cargo test --release inpaint_timing -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn inpaint_timing() {
        for (w, h, s) in [(640u32, 480u32, 90u32), (1024, 768, 160), (1024, 1024, 300)] {
            let img = striped(w, h);
            let hole = square_hole(w, h, w / 3, h / 3, s);
            let t = std::time::Instant::now();
            fill(&img, &hole, 7, &AtomicBool::new(false)).unwrap();
            println!("inpaint {w}x{h}, hole {s}x{s}: {:?}", t.elapsed());
        }
    }
}
