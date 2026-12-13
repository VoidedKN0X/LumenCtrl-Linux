// SPDX-License-Identifier: GPL-3.0-only
//! Object removal on the phone, with no model and nothing downloaded (edit/Removals.kt): you brush
//! over something, [compute] fills that area from the rest of the picture with [inpaint::fill]
//! and returns a small patch; [apply] draws the patches over the source picture wherever LumenCtrl
//! renders the photo (editor, export, thumbnails, AI Denoise).
//!
//! Patches are PNG files beside the original, `<name without extension>.rm-<id>.png` (in the
//! library: `<photo id>.rm-<removal id>.png`), straight-alpha RGBA, exactly as Android writes them.

use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

use super::{Cancelled, inpaint, round_i};
use crate::img::Rgba;
use crate::model::params::Removal;

/// The fill is worked out at up to this many pixels across the area around the brush.
const WORK_MAX: f32 = 1024.0;

/// Why [compute] made no removal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RemoveError {
    /// Nothing brushed, brushed off the picture, or the hole is (nearly) everything.
    NothingToRemove,
    /// The cancel flag was raised.
    Cancelled,
}

impl From<Cancelled> for RemoveError {
    fn from(_: Cancelled) -> Self {
        RemoveError::Cancelled
    }
}

impl RemoveError {
    /// What the editor shows (Kotlin's removeObject): nothing when cancelled.
    pub fn message(self) -> Option<&'static str> {
        match self {
            RemoveError::NothingToRemove => Some(crate::i18n::t("Brush over what you want to remove")),
            RemoveError::Cancelled => None,
        }
    }
}

/// `<original without extension>.rm-<id>.png` beside the original.
pub fn file_for(original: &Path, id: &str) -> PathBuf {
    // Kotlin's nameWithoutExtension: everything before the last dot.
    let name = original.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let stem = match name.rfind('.') {
        Some(i) => &name[..i],
        None => &name[..],
    };
    original.with_file_name(format!("{stem}.rm-{id}.png"))
}

/// `source` with the patches of `list` drawn in (bilinear, anti-aliased edges, source-over), as
/// done before every render, AI Denoise and thumbnail. Without removals it is a plain copy.
/// Patches whose file is missing or unreadable are skipped.
pub fn apply(source: &Rgba, original: &Path, list: &[Removal]) -> Rgba {
    let mut out = source.clone();
    for r in list {
        let Some(patch) = load_patch(&file_for(original, &r.id)) else { continue };
        draw_patch(&mut out, &patch, r);
    }
    out
}

/// Like [apply] but takes the picture by value: no copy when there are no removals.
pub fn apply_owned(source: Rgba, original: &Path, list: &[Removal]) -> Rgba {
    if list.is_empty() { source } else { apply(&source, original, list) }
}

/// Reads a patch PNG as straight-alpha RGBA.
pub fn load_patch(path: &Path) -> Option<Rgba> {
    let file = std::fs::File::open(path).ok()?;
    decode_png(std::io::BufReader::new(file))
}

/// Saves a patch as PNG next to the photo's original (through a temporary file and a rename).
pub fn save(original: &Path, id: &str, patch: &Rgba) -> std::io::Result<()> {
    let bytes = encode_png(patch).map_err(std::io::Error::other)?;
    crate::data::paths::write_atomic(&file_for(original, id), &bytes)
}

/// Fills what the `strokes` cover in `picture` (the source picture as the editor shows it, earlier
/// removals included). Strokes are lists of x, y pairs in source uv; `radius` is the brush radius
/// in picture heights. Returns the new removal and its patch (not yet saved: see [save]).
pub fn compute(picture: &Rgba, strokes: &[Vec<f32>], radius: f32, cancel: &AtomicBool) -> Result<(Removal, Rgba), RemoveError> {
    let pw = picture.w as i32;
    let ph = picture.h as i32;
    let r_px = radius * ph as f32;
    let pts: Vec<&Vec<f32>> = strokes.iter().filter(|s| s.len() >= 2).collect();
    if pts.is_empty() {
        return Err(RemoveError::NothingToRemove);
    }
    // Brushed area in picture pixels.
    let (mut x0, mut y0, mut x1, mut y1) = (f32::MAX, f32::MAX, -f32::MAX, -f32::MAX);
    for s in &pts {
        let mut i = 0;
        while i + 1 < s.len() {
            let x = s[i] * pw as f32;
            let y = s[i + 1] * ph as f32;
            x0 = x0.min(x);
            x1 = x1.max(x);
            y0 = y0.min(y);
            y1 = y1.max(y);
            i += 2;
        }
    }
    x0 -= r_px;
    y0 -= r_px;
    x1 += r_px;
    y1 += r_px;
    if x1 < 0.0 || y1 < 0.0 || x0 >= pw as f32 || y0 >= ph as f32 {
        return Err(RemoveError::NothingToRemove);
    }
    // The area the fill may copy from: generously around the brushed part.
    let margin = ((x1 - x0).max(y1 - y0) * 0.75).max(48.0);
    let rx0 = ((x0 - margin) as i32).clamp(0, pw - 1);
    let ry0 = ((y0 - margin) as i32).clamp(0, ph - 1);
    let rx1 = round_i(x1 + margin).clamp(rx0 + 1, pw);
    let ry1 = round_i(y1 + margin).clamp(ry0 + 1, ph);
    let rw = rx1 - rx0;
    let rh = ry1 - ry0;
    let s = (WORK_MAX / rw.max(rh) as f32).min(1.0);
    let ww = round_i(rw as f32 * s).max(8);
    let wh = round_i(rh as f32 * s).max(8);

    let work = crop(picture, rx0 as u32, ry0 as u32, rw as u32, rh as u32).resized(ww as u32, wh as u32);
    let (wwu, whu) = (ww as usize, wh as usize);

    // The hole: the brush strokes, a little wider so the object's soft edge goes too.
    let strokes_px: Vec<(Vec<(f32, f32)>, bool)> = pts
        .iter()
        .map(|st| {
            let mut v = vec![];
            let mut i = 0;
            while i + 1 < st.len() {
                v.push(((st[i] * pw as f32 - rx0 as f32) * s, (st[i + 1] * ph as f32 - ry0 as f32) * s));
                i += 2;
            }
            // Exactly one x, y pair is drawn as a dot; Android's paths need two points.
            (v, st.len() == 2)
        })
        .collect();
    let cover = brush_coverage(wwu, whu, &strokes_px, (2.0 * r_px * s + 4.0) / 2.0, r_px * s + 2.0);
    let hole: Vec<bool> = cover.iter().map(|&a| a > 20).collect();
    // Nothing to copy from if the hole is (nearly) everything.
    let n_hole = hole.iter().filter(|&&b| b).count();
    if n_hole as f64 > (wwu * whu) as f64 * 0.85 || n_hole == 0 {
        return Err(RemoveError::NothingToRemove);
    }

    let filled = inpaint::fill(&work, &hole, 7, cancel)?;

    // The patch: the hole's bounding box plus a few pixels, opaque over the hole and fading out around it.
    let feather: i32 = 3;
    let (mut hx0, mut hy0, mut hx1, mut hy1) = (ww, wh, -1, -1);
    for y in 0..wh {
        for x in 0..ww {
            if hole[(y * ww + x) as usize] {
                hx0 = hx0.min(x);
                hx1 = hx1.max(x);
                hy0 = hy0.min(y);
                hy1 = hy1.max(y);
            }
        }
    }
    hx0 = (hx0 - feather).max(0);
    hy0 = (hy0 - feather).max(0);
    hx1 = (hx1 + feather).min(ww - 1);
    hy1 = (hy1 + feather).min(wh - 1);
    let qw = hx1 - hx0 + 1;
    let qh = hy1 - hy0 + 1;
    let mut patch = Rgba::new(qw as u32, qh as u32);
    for y in 0..qh {
        for x in 0..qw {
            // Fraction of hole pixels nearby: 1 well inside, falling off over `feather` pixels outside.
            let (mut n, mut k) = (0, 0);
            for dy in -feather..=feather {
                for dx in -feather..=feather {
                    let xx = hx0 + x + dx;
                    let yy = hy0 + y + dy;
                    if xx < 0 || yy < 0 || xx >= ww || yy >= wh {
                        continue;
                    }
                    k += 1;
                    if hole[(yy * ww + xx) as usize] {
                        n += 1;
                    }
                }
            }
            let in_hole = hole[((hy0 + y) * ww + hx0 + x) as usize];
            let alpha = if in_hole { 1.0 } else { (n as f32 / k as f32 * 2.0).clamp(0.0, 1.0) };
            let a = round_i(alpha * 255.0) as u8;
            let c = filled.get((hx0 + x) as u32, (hy0 + y) as u32);
            // Android stores the patch premultiplied, so fully clear pixels lose their colour in the PNG.
            let px = if a == 0 { [0, 0, 0, 0] } else { [c[0], c[1], c[2], a] };
            patch.put(x as u32, y as u32, px);
        }
    }
    let removal = Removal {
        id: crate::data::paths::hex_id(8),
        l: (rx0 as f32 + hx0 as f32 / s) / pw as f32,
        t: (ry0 as f32 + hy0 as f32 / s) / ph as f32,
        r: (rx0 as f32 + (hx1 + 1) as f32 / s) / pw as f32,
        b: (ry0 as f32 + (hy1 + 1) as f32 / s) / ph as f32,
    };
    Ok((removal, patch))
}

/// `Bitmap.createBitmap(src, x, y, w, h)`.
fn crop(src: &Rgba, x: u32, y: u32, w: u32, h: u32) -> Rgba {
    let mut out = Rgba::new(w, h);
    for row in 0..h {
        let s = ((y + row) as usize * src.w as usize + x as usize) * 4;
        let d = row as usize * w as usize * 4;
        out.px[d..d + w as usize * 4].copy_from_slice(&src.px[s..s + w as usize * 4]);
    }
    out
}

/// Anti-aliased coverage (0..255) of round-capped, round-joined polylines of half width `half`
/// (Android's STROKE paint) and of single-point strokes as filled dots of radius `dot` — what the
/// Kotlin code draws on its mask canvas. Pixel centres are at +0.5, coverage falls off over one
/// pixel around the exact edge, like Skia's analytic anti-aliasing; overlaps take the maximum.
fn brush_coverage(w: usize, h: usize, strokes: &[(Vec<(f32, f32)>, bool)], half: f32, dot: f32) -> Vec<u8> {
    let mut cov = vec![0u8; w * h];
    let mut stamp = |ax: f32, ay: f32, bx: f32, by: f32, rad: f32| {
        let xs = ((ax.min(bx) - rad - 1.0).floor().max(0.0)) as usize;
        let xe = ((ax.max(bx) + rad + 1.0).ceil().min(w as f32)).max(0.0) as usize;
        let ys = ((ay.min(by) - rad - 1.0).floor().max(0.0)) as usize;
        let ye = ((ay.max(by) + rad + 1.0).ceil().min(h as f32)).max(0.0) as usize;
        let (dx, dy) = (bx - ax, by - ay);
        let len2 = dx * dx + dy * dy;
        for y in ys..ye {
            for x in xs..xe {
                let (px, py) = (x as f32 + 0.5, y as f32 + 0.5);
                let t = if len2 > 0.0 { (((px - ax) * dx + (py - ay) * dy) / len2).clamp(0.0, 1.0) } else { 0.0 };
                let (qx, qy) = (ax + t * dx - px, ay + t * dy - py);
                let d = (qx * qx + qy * qy).sqrt();
                let c = (rad + 0.5 - d).clamp(0.0, 1.0);
                let v = (c * 255.0).round() as u8;
                let i = y * w + x;
                if v > cov[i] {
                    cov[i] = v;
                }
            }
        }
    };
    for (st, is_dot) in strokes {
        if *is_dot {
            stamp(st[0].0, st[0].1, st[0].0, st[0].1, dot);
        } else {
            // A path of a single moveTo (an odd float count) draws nothing, as on Android.
            for seg in st.windows(2) {
                stamp(seg[0].0, seg[0].1, seg[1].0, seg[1].1, half);
            }
        }
    }
    cov
}

/// Draws `patch` into the removal's rectangle of `out` (Canvas.drawBitmap with FILTER_BITMAP and
/// ANTI_ALIAS: bilinear sampling of premultiplied colour, edge pixels weighted by how much of them
/// the rectangle covers, source-over).
fn draw_patch(out: &mut Rgba, patch: &Rgba, r: &Removal) {
    if patch.w == 0 || patch.h == 0 {
        return;
    }
    let (w, h) = (out.w as f32, out.h as f32);
    let (l, t, rr, b) = (r.l * w, r.t * h, r.r * w, r.b * h);
    if rr <= l || b <= t {
        return;
    }
    let sx = patch.w as f32 / (rr - l);
    let sy = patch.h as f32 / (b - t);
    let xs = l.floor().max(0.0) as u32;
    let xe = (rr.ceil().min(w)).max(0.0) as u32;
    let ys = t.floor().max(0.0) as u32;
    let ye = (b.ceil().min(h)).max(0.0) as u32;
    let (pw, ph) = (patch.w as i32, patch.h as i32);
    let texel = |x: i32, y: i32| -> [f32; 4] {
        let c = patch.get(x.clamp(0, pw - 1) as u32, y.clamp(0, ph - 1) as u32);
        let a = c[3] as f32 / 255.0;
        [c[0] as f32 * a, c[1] as f32 * a, c[2] as f32 * a, a]
    };
    for y in ys..ye {
        let cy = ((y + 1) as f32).min(b) - (y as f32).max(t);
        if cy <= 0.0 {
            continue;
        }
        let v = (y as f32 + 0.5 - t) * sy - 0.5;
        let y0 = v.floor() as i32;
        let fy = v - y0 as f32;
        for x in xs..xe {
            let cx = ((x + 1) as f32).min(rr) - (x as f32).max(l);
            if cx <= 0.0 {
                continue;
            }
            let u = (x as f32 + 0.5 - l) * sx - 0.5;
            let x0 = u.floor() as i32;
            let fx = u - x0 as f32;
            let (p00, p10, p01, p11) = (texel(x0, y0), texel(x0 + 1, y0), texel(x0, y0 + 1), texel(x0 + 1, y0 + 1));
            let mut s = [0f32; 4];
            for k in 0..4 {
                let top = p00[k] * (1.0 - fx) + p10[k] * fx;
                let bot = p01[k] * (1.0 - fx) + p11[k] * fx;
                s[k] = top * (1.0 - fy) + bot * fy;
            }
            let cov = (cx * cy).clamp(0.0, 1.0);
            let sa = s[3] * cov;
            if sa <= 0.0 {
                continue;
            }
            let d = out.get(x, y);
            let da = d[3] as f32 / 255.0;
            let oa = sa + da * (1.0 - sa);
            let mut o = [0u8; 4];
            for k in 0..3 {
                let premul = s[k] * cov + d[k] as f32 * da * (1.0 - sa);
                o[k] = if oa > 0.0 { (premul / oa).round().clamp(0.0, 255.0) as u8 } else { 0 };
            }
            o[3] = (oa * 255.0).round().clamp(0.0, 255.0) as u8;
            out.put(x, y, o);
        }
    }
}

fn encode_png(img: &Rgba) -> Result<Vec<u8>, png::EncodingError> {
    let mut buf = Vec::new();
    {
        let mut enc = png::Encoder::new(&mut buf, img.w, img.h);
        enc.set_color(png::ColorType::Rgba);
        enc.set_depth(png::BitDepth::Eight);
        let mut wr = enc.write_header()?;
        wr.write_image_data(&img.px)?;
    }
    Ok(buf)
}

fn decode_png<R: std::io::BufRead + std::io::Seek>(r: R) -> Option<Rgba> {
    let mut dec = png::Decoder::new(r);
    dec.set_transformations(png::Transformations::normalize_to_color8());
    let mut reader = dec.read_info().ok()?;
    let mut buf = vec![0u8; reader.output_buffer_size()?];
    let info = reader.next_frame(&mut buf).ok()?;
    let (w, h) = (info.width, info.height);
    let n = w as usize * h as usize;
    let data = &buf[..info.buffer_size()];
    let px: Vec<u8> = match info.color_type {
        png::ColorType::Rgba => data.to_vec(),
        png::ColorType::Rgb => data.chunks_exact(3).flat_map(|c| [c[0], c[1], c[2], 255]).collect(),
        png::ColorType::GrayscaleAlpha => data.chunks_exact(2).flat_map(|c| [c[0], c[0], c[0], c[1]]).collect(),
        png::ColorType::Grayscale => data.iter().flat_map(|&g| [g, g, g, 255]).collect(),
        png::ColorType::Indexed => return None,
    };
    (px.len() == n * 4).then_some(Rgba { w, h, px })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("lumen-rm-test-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn scene(w: u32, h: u32) -> Rgba {
        let mut img = Rgba::new(w, h);
        for y in 0..h {
            for x in 0..w {
                img.put(x, y, [(80 + (x * 100 / w)) as u8, (90 + y * 60 / h) as u8, 120, 255]);
            }
        }
        img
    }

    #[test]
    fn file_naming_like_android() {
        let p = Path::new("/lib/abc123.img");
        assert_eq!(file_for(p, "deadbeef"), PathBuf::from("/lib/abc123.rm-deadbeef.png"));
        assert_eq!(file_for(Path::new("/x/a.b.jpg"), "01234567"), PathBuf::from("/x/a.b.rm-01234567.png"));
    }

    #[test]
    fn compute_save_apply_round_trip() {
        let dir = temp_dir("rt");
        let original = dir.join("0123abcd.img");
        std::fs::write(&original, b"x").unwrap();
        let (w, h) = (200, 150);
        let mut pic = scene(w, h);
        // A dark "object" to remove.
        for y in 60..80 {
            for x in 90..110 {
                pic.put(x, y, [10, 10, 10, 255]);
            }
        }
        let stroke = vec![0.45, 0.45, 0.55, 0.45, 0.55, 0.52, 0.45, 0.52];
        let (removal, patch) = compute(&pic, &[stroke], 0.06, &AtomicBool::new(false)).unwrap();
        assert_eq!(removal.id.len(), 8);
        assert!(removal.l < 0.45 && removal.r > 0.55 && removal.t < 0.40 && removal.b > 0.55, "{removal:?}");
        // The patch is opaque in the middle and clear at its corner.
        assert_eq!(patch.get(patch.w / 2, patch.h / 2)[3], 255);
        assert_eq!(patch.get(0, 0)[3], 0);

        save(&original, &removal.id, &patch).unwrap();
        let f = file_for(&original, &removal.id);
        assert!(f.is_file());
        let back = load_patch(&f).unwrap();
        assert_eq!((back.w, back.h), (patch.w, patch.h));
        assert_eq!(back.px, patch.px);

        let out = apply(&pic, &original, std::slice::from_ref(&removal));
        // The object is gone: the middle now looks like its surroundings.
        let c = out.get(100, 70);
        assert!(c[0] > 60 && c[1] > 60 && c[2] > 90, "still dark: {c:?}");
        // Far away nothing changed.
        assert_eq!(out.get(5, 5), pic.get(5, 5));
        assert_eq!(out.get(195, 145), pic.get(195, 145));
        // A missing patch file is skipped; no removals is the picture itself.
        let ghost = Removal { id: "ffffffff".into(), ..removal.clone() };
        assert_eq!(apply(&pic, &original, &[ghost]).px, pic.px);
        assert_eq!(apply_owned(pic.clone(), &original, &[]).px, pic.px);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn nothing_to_remove() {
        let pic = scene(100, 100);
        let c = AtomicBool::new(false);
        assert_eq!(compute(&pic, &[], 0.05, &c).unwrap_err(), RemoveError::NothingToRemove);
        assert_eq!(compute(&pic, &[vec![0.5]], 0.05, &c).unwrap_err(), RemoveError::NothingToRemove);
        assert_eq!(compute(&pic, &[vec![3.0, 3.0]], 0.05, &c).unwrap_err(), RemoveError::NothingToRemove);
        // Brushing over everything leaves nothing to copy from.
        assert_eq!(compute(&pic, &[vec![0.5, 0.5]], 2.0, &c).unwrap_err(), RemoveError::NothingToRemove);
        assert_eq!(compute(&pic, &[vec![0.5, 0.5]], 0.05, &AtomicBool::new(true)).unwrap_err(), RemoveError::Cancelled);
    }

    #[test]
    fn brush_dot_and_line() {
        let cov = brush_coverage(20, 20, &[(vec![(10.0, 10.0)], true)], 2.0, 3.0);
        assert_eq!(cov[10 * 20 + 10], 255);
        assert_eq!(cov[0], 0);
        let cov = brush_coverage(20, 20, &[(vec![(2.0, 10.0), (18.0, 10.0)], false)], 1.5, 0.0);
        assert_eq!(cov[10 * 20 + 10], 255);
        assert_eq!(cov[2 * 20 + 10], 0);
    }
}
