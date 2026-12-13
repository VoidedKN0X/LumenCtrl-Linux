// SPDX-License-Identifier: GPL-3.0-only
//! Screen <-> image mapping and the on-image handle math of the photo editor (the pure parts of
//! ui/editor/ImageArea.kt): the crop frame's handles and aspect locks, mask handles, and sampling
//! the preview for the luminance and colour range masks.

use crate::img::Rgba;
use crate::model::params::{ASPECTS, CropRect, EditParams, LocalMask, MaskType};
use crate::render::geometry::{self, Mat3};

/// Screen <-> image mapping for overlays; mirrors the preview's viewport math (ImageArea.Mapping).
/// `left/top/w/h` is the displayed output frame in widget pixels.
#[derive(Clone, Copy, Debug)]
pub struct Mapping {
    pub left: f32,
    pub top: f32,
    pub w: f32,
    pub h: f32,
    h_mat: Mat3,
    h_inv: Mat3,
    pub src_aspect: f32,
}

impl Mapping {
    pub fn new(rect: (f32, f32, f32, f32), p: &EditParams, tex_w: u32, tex_h: u32, ignore_crop: bool) -> Mapping {
        let m = geometry::output_to_source(p, tex_w, tex_h, ignore_crop);
        Mapping { left: rect.0, top: rect.1, w: rect.2.max(1.0), h: rect.3.max(1.0), h_mat: m, h_inv: geometry::invert(&m), src_aspect: tex_w as f32 / tex_h.max(1) as f32 }
    }
    /// Widget point -> output uv.
    pub fn to_output(&self, x: f32, y: f32) -> (f32, f32) {
        ((x - self.left) / self.w, (y - self.top) / self.h)
    }
    /// Widget point -> source uv.
    pub fn to_source(&self, x: f32, y: f32) -> (f32, f32) {
        let (u, v) = self.to_output(x, y);
        geometry::apply(&self.h_mat, u, v)
    }
    /// Source uv -> widget point.
    pub fn to_screen(&self, u: f32, v: f32) -> (f32, f32) {
        let (a, b) = geometry::apply(&self.h_inv, u, v);
        (self.left + a * self.w, self.top + b * self.h)
    }
    /// Output uv -> widget point.
    pub fn output_to_screen(&self, u: f32, v: f32) -> (f32, f32) {
        (self.left + u * self.w, self.top + v * self.h)
    }
}

pub fn dist(a: (f32, f32), b: (f32, f32)) -> f32 {
    ((a.0 - b.0).powi(2) + (a.1 - b.1).powi(2)).sqrt()
}

pub fn in_unit(u: f32, v: f32) -> bool {
    (0.0..=1.0).contains(&u) && (0.0..=1.0).contains(&v)
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum CropHandle {
    TL,
    TR,
    BL,
    BR,
    L,
    R,
    T,
    B,
    Move,
}

/// The ratio of an aspect-lock key (None = free, 0 = original).
pub fn aspect_ratio(key: &str) -> Option<f32> {
    ASPECTS.iter().find(|a| a.0 == key).and_then(|a| a.2)
}

/// Frame-space width/height ratio for an aspect lock (pixel ratio divided by frame aspect).
pub fn lock_ratio(ratio: Option<f32>, frame_aspect: f32) -> Option<f32> {
    match ratio {
        None => None,
        Some(r) if r == 0.0 => Some(1.0),
        Some(r) => Some(r / frame_aspect),
    }
}

/// Largest crop of frame-ratio `fr` centred on the current crop's centre.
pub fn fit_crop(c: CropRect, fr: Option<f32>) -> CropRect {
    let Some(fr) = fr else { return c };
    let mut w = 1.0;
    let mut h = w / fr;
    if h > 1.0 {
        h = 1.0;
        w = fr;
    }
    let cx = ((c.l + c.r) / 2.0).clamp(w / 2.0, 1.0 - w / 2.0);
    let cy = ((c.t + c.b) / 2.0).clamp(h / 2.0, 1.0 - h / 2.0);
    CropRect { l: cx - w / 2.0, t: cy - h / 2.0, r: cx + w / 2.0, b: cy + h / 2.0 }
}

/// Kotlin's coerceIn, which doesn't panic when the range is empty (it returns the bound).
fn coerce(v: f32, lo: f32, hi: f32) -> f32 {
    if v < lo {
        lo
    } else if v > hi {
        hi
    } else {
        v
    }
}

/// Moves one edge, corner or the whole crop by (dx, dy) in output uv, keeping an aspect lock.
pub fn drag_crop(c: CropRect, handle: CropHandle, dx: f32, dy: f32, fr: Option<f32>) -> CropRect {
    let min_s = 0.05;
    if handle == CropHandle::Move {
        let l = coerce(c.l + dx, 0.0, 1.0 - c.w());
        let t = coerce(c.t + dy, 0.0, 1.0 - c.h());
        return CropRect { l, t, r: l + c.w(), b: t + c.h() };
    }
    let (mut l, mut t, mut r, mut b) = (c.l, c.t, c.r, c.b);
    match handle {
        CropHandle::TL => {
            l += dx;
            t += dy
        }
        CropHandle::TR => {
            r += dx;
            t += dy
        }
        CropHandle::BL => {
            l += dx;
            b += dy
        }
        CropHandle::BR => {
            r += dx;
            b += dy
        }
        CropHandle::L => l += dx,
        CropHandle::R => r += dx,
        CropHandle::T => t += dy,
        CropHandle::B => b += dy,
        CropHandle::Move => {}
    }
    l = coerce(l, 0.0, c.r - min_s);
    r = coerce(r, c.l + min_s, 1.0);
    t = coerce(t, 0.0, c.b - min_s);
    b = coerce(b, c.t + min_s, 1.0);
    if let Some(fr) = fr {
        match handle {
            CropHandle::T | CropHandle::B => {
                let w = (b - t) * fr;
                let cx = (c.l + c.r) / 2.0;
                l = cx - w / 2.0;
                r = cx + w / 2.0;
            }
            CropHandle::L | CropHandle::R => {
                let h = (r - l) / fr;
                let cy = (c.t + c.b) / 2.0;
                t = cy - h / 2.0;
                b = cy + h / 2.0;
            }
            CropHandle::TL | CropHandle::TR => t = b - (r - l) / fr,
            _ => b = t + (r - l) / fr,
        }
        if l < -1e-4 || t < -1e-4 || r > 1.0001 || b > 1.0001 || r - l < min_s || b - t < min_s {
            return c;
        }
    }
    CropRect { l: l.clamp(0.0, 1.0), t: t.clamp(0.0, 1.0), r: r.clamp(0.0, 1.0), b: b.clamp(0.0, 1.0) }
}

/// Which crop handle a press at `pos` grabs (36 px tolerance), or None outside the frame.
pub fn crop_handle_at(m: &Mapping, cr: &CropRect, pos: (f32, f32), tol: f32) -> Option<CropHandle> {
    let tl = m.output_to_screen(cr.l, cr.t);
    let br = m.output_to_screen(cr.r, cr.b);
    let near_l = (pos.0 - tl.0).abs() < tol;
    let near_r = (pos.0 - br.0).abs() < tol;
    let near_t = (pos.1 - tl.1).abs() < tol;
    let near_b = (pos.1 - br.1).abs() < tol;
    let in_x = pos.0 >= tl.0 && pos.0 <= br.0;
    let in_y = pos.1 >= tl.1 && pos.1 <= br.1;
    Some(if near_l && near_t {
        CropHandle::TL
    } else if near_r && near_t {
        CropHandle::TR
    } else if near_l && near_b {
        CropHandle::BL
    } else if near_r && near_b {
        CropHandle::BR
    } else if near_l && in_y {
        CropHandle::L
    } else if near_r && in_y {
        CropHandle::R
    } else if near_t && in_x {
        CropHandle::T
    } else if near_b && in_x {
        CropHandle::B
    } else if in_x && in_y {
        CropHandle::Move
    } else {
        return None;
    })
}

/// The draggable handles of a linear (start, end, middle) or radial (centre, x radius, y radius) mask.
pub fn mask_handles(mask: &LocalMask, m: &Mapping) -> Vec<(f32, f32)> {
    match mask.kind {
        MaskType::Linear => {
            let a = m.to_screen(mask.x1, mask.y1);
            let b = m.to_screen(mask.x2, mask.y2);
            vec![a, b, ((a.0 + b.0) / 2.0, (a.1 + b.1) / 2.0)]
        }
        MaskType::Radial => vec![m.to_screen(mask.x1, mask.y1), m.to_screen(mask.x1 + mask.x2 / m.src_aspect, mask.y1), m.to_screen(mask.x1, mask.y1 + mask.y2)],
        _ => vec![],
    }
}

/// A mask after dragging handle `index` to source uv (u, v); (du, dv) is the move since the last step.
pub fn drag_mask(mask: &LocalMask, index: usize, u: f32, v: f32, du: f32, dv: f32, src_aspect: f32) -> LocalMask {
    let mut n = mask.clone();
    match mask.kind {
        MaskType::Linear => match index {
            0 => {
                n.x1 = u;
                n.y1 = v
            }
            1 => {
                n.x2 = u;
                n.y2 = v
            }
            _ => {
                n.x1 += du;
                n.y1 += dv;
                n.x2 += du;
                n.y2 += dv
            }
        },
        MaskType::Radial => match index {
            0 => {
                n.x1 = u;
                n.y1 = v
            }
            1 => n.x2 = ((u - mask.x1).abs() * src_aspect).max(0.01),
            _ => n.y2 = (v - mask.y1).abs().max(0.01),
        },
        _ => {}
    }
    n
}

fn pixel(bmp: &Rgba, u: f32, v: f32) -> [u8; 4] {
    let x = ((u * bmp.w as f32) as i64).clamp(0, bmp.w as i64 - 1) as u32;
    let y = ((v * bmp.h as f32) as i64).clamp(0, bmp.h as i64 - 1) as u32;
    bmp.get(x, y)
}

/// Rec. 709 luma of the preview at source uv, 0..1.
pub fn sample_luma(bmp: &Rgba, u: f32, v: f32) -> f32 {
    let c = pixel(bmp, u, v);
    (c[0] as f32 * 0.2126 + c[1] as f32 * 0.7152 + c[2] as f32 * 0.0722) / 255.0
}

/// Hue of the preview at source uv, 0..1 (Android's Color.colorToHSV / 360).
pub fn sample_hue(bmp: &Rgba, u: f32, v: f32) -> f32 {
    let c = pixel(bmp, u, v);
    let (r, g, b) = (c[0] as f32 / 255.0, c[1] as f32 / 255.0, c[2] as f32 / 255.0);
    let max = r.max(g).max(b);
    let min = r.min(g).min(b);
    let d = max - min;
    if d <= 0.0 {
        return 0.0;
    }
    let mut h = if max == r {
        (g - b) / d
    } else if max == g {
        2.0 + (b - r) / d
    } else {
        4.0 + (r - g) / d
    } * 60.0;
    if h < 0.0 {
        h += 360.0;
    }
    h / 360.0
}

/// Pinch zoom around `centroid` (widget px, relative to nothing) with a pan change, clamped so the
/// picture never leaves the view (ImageArea's transform gesture). Returns the new (zoom, pan).
pub fn zoom_pan(zoom: f32, pan: (f32, f32), factor: f32, centroid: (f32, f32), pan_change: (f32, f32), view: (f32, f32), fit: (f32, f32)) -> (f32, (f32, f32)) {
    let nz = (zoom * factor).clamp(1.0, 6.0);
    let k = nz / zoom;
    let (cx, cy) = (view.0 / 2.0, view.1 / 2.0);
    let mut np = ((pan.0 - (centroid.0 - cx)) * k + (centroid.0 - cx) + pan_change.0, (pan.1 - (centroid.1 - cy)) * k + (centroid.1 - cy) + pan_change.1);
    if nz <= 1.001 {
        np = (0.0, 0.0);
    }
    let max_x = ((fit.0 * nz - view.0) / 2.0).max(0.0);
    let max_y = ((fit.1 * nz - view.1) / 2.0).max(0.0);
    (nz, (np.0.clamp(-max_x, max_x), np.1.clamp(-max_y, max_y)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mapping_round_trip() {
        let mut p = EditParams::default();
        p.set(crate::model::params::Param::Straighten, 7.0);
        p.crop = CropRect { l: 0.1, t: 0.2, r: 0.8, b: 0.9 };
        let m = Mapping::new((10.0, 20.0, 300.0, 200.0), &p, 400, 300, false);
        let (u, v) = m.to_source(120.0, 90.0);
        let (x, y) = m.to_screen(u, v);
        assert!((x - 120.0).abs() < 1e-2 && (y - 90.0).abs() < 1e-2, "{x} {y}");
        assert_eq!(m.to_output(160.0, 120.0), (0.5, 0.5));
    }

    #[test]
    fn crop_locks() {
        assert_eq!(lock_ratio(aspect_ratio("free"), 1.5), None);
        assert_eq!(lock_ratio(aspect_ratio("original"), 1.5), Some(1.0));
        assert!((lock_ratio(aspect_ratio("3:2"), 1.5).unwrap() - 1.0).abs() < 1e-6);
        let c = fit_crop(CropRect::FULL, Some(0.5));
        assert!((c.w() - 0.5).abs() < 1e-6 && (c.h() - 1.0).abs() < 1e-6 && (c.l - 0.25).abs() < 1e-6);
        let c = fit_crop(CropRect::FULL, Some(2.0));
        assert!((c.w() - 1.0).abs() < 1e-6 && (c.h() - 0.5).abs() < 1e-6);
    }

    #[test]
    fn crop_drags() {
        let c = CropRect { l: 0.2, t: 0.2, r: 0.8, b: 0.8 };
        let m = drag_crop(c, CropHandle::Move, 0.5, -0.5, None);
        assert!((m.r - 1.0).abs() < 1e-6 && m.t.abs() < 1e-6 && (m.w() - 0.6).abs() < 1e-6);
        let r = drag_crop(c, CropHandle::BR, 0.1, 0.0, Some(1.0));
        assert!((r.w() - r.h()).abs() < 1e-5, "{r:?}");
        // Out of bounds with a lock: unchanged.
        let low = CropRect { l: 0.2, t: 0.4, r: 0.8, b: 0.8 };
        assert_eq!(drag_crop(low, CropHandle::BR, 0.3, 0.0, Some(1.0)), low);
        // Never thinner than 5 %.
        let s = drag_crop(c, CropHandle::L, 0.9, 0.0, None);
        assert!((s.w() - 0.05).abs() < 1e-5);
    }

    #[test]
    fn handles_and_masks() {
        let p = EditParams::default();
        let m = Mapping::new((0.0, 0.0, 200.0, 100.0), &p, 200, 100, false);
        let cr = CropRect::FULL;
        assert_eq!(crop_handle_at(&m, &cr, (2.0, 3.0), 36.0), Some(CropHandle::TL));
        assert_eq!(crop_handle_at(&m, &cr, (100.0, 98.0), 36.0), Some(CropHandle::B));
        assert_eq!(crop_handle_at(&m, &cr, (100.0, 50.0), 36.0), Some(CropHandle::Move));
        assert_eq!(crop_handle_at(&m, &cr, (300.0, 50.0), 36.0), None);
        let mask = LocalMask { id: "a".into(), kind: MaskType::Radial, x1: 0.5, y1: 0.5, x2: 0.25, y2: 0.25, feather: 0.6, invert: false, adj: Default::default(), ai: None };
        let h = mask_handles(&mask, &m);
        assert_eq!(h.len(), 3);
        assert!((h[1].0 - 125.0).abs() < 1e-3);
        let d = drag_mask(&mask, 2, 0.5, 0.9, 0.0, 0.0, 2.0);
        assert!((d.y2 - 0.4).abs() < 1e-5);
    }

    #[test]
    fn samples() {
        let mut img = Rgba::new(2, 1);
        img.put(0, 0, [255, 0, 0, 255]);
        img.put(1, 0, [0, 0, 255, 255]);
        assert!(sample_hue(&img, 0.1, 0.5).abs() < 1e-6);
        assert!((sample_hue(&img, 0.9, 0.5) - 240.0 / 360.0).abs() < 1e-5);
        assert!((sample_luma(&img, 0.1, 0.5) - 0.2126).abs() < 1e-3);
    }

    #[test]
    fn zooming() {
        let (z, p) = zoom_pan(1.0, (0.0, 0.0), 2.0, (200.0, 150.0), (0.0, 0.0), (400.0, 300.0), (400.0, 300.0));
        assert_eq!(z, 2.0);
        assert_eq!(p, (0.0, 0.0));
        let (z, p) = zoom_pan(2.0, (0.0, 0.0), 0.3, (0.0, 0.0), (50.0, 0.0), (400.0, 300.0), (400.0, 300.0));
        assert_eq!((z, p), (1.0, (0.0, 0.0)));
    }
}
