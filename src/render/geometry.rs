// SPDX-License-Identifier: GPL-3.0-only
//! All framing as one 3x3 homography H (row-major) mapping output uv -> source uv (render/Geometry.kt).
//! Steps, output to source: crop -> centre (aspect-correct units) -> offset -> scale (with auto-fill
//! for straighten) -> aspect -> rotate -> perspective -> uncentre -> flip -> quarter turns. The
//! shader samples at H * (u, v, 1), and the UI uses the inverse to draw crop handles, masks and spots.

use crate::model::params::{CropRect, EditParams, Param};

pub type Mat3 = [f32; 9];

pub const IDENTITY: Mat3 = [1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0];

pub fn oriented_size(w: u32, h: u32, quarter_turns: i32) -> (u32, u32) {
    if quarter_turns.rem_euclid(2) == 1 { (h, w) } else { (w, h) }
}

/// Width / height of the oriented, uncropped frame.
pub fn frame_aspect(p: &EditParams, w: u32, h: u32) -> f32 {
    let (ow, oh) = oriented_size(w, h, p.quarter_turns);
    ow as f32 / oh as f32
}

pub fn output_aspect(p: &EditParams, w: u32, h: u32, ignore_crop: bool) -> f32 {
    let c = if ignore_crop { CropRect::FULL } else { p.crop };
    frame_aspect(p, w, h) * c.w() / c.h()
}

pub fn output_to_source(p: &EditParams, w: u32, h: u32, ignore_crop: bool) -> Mat3 {
    let a = frame_aspect(p, w, h);
    let c = if ignore_crop { CropRect::FULL } else { p.crop };
    let crop = [c.w(), 0.0, c.l, 0.0, c.h(), c.t, 0.0, 0.0, 1.0];
    let centre = [a, 0.0, -0.5 * a, 0.0, 1.0, -0.5, 0.0, 0.0, 1.0];
    let off = [1.0, 0.0, -p.get(Param::OffsetX) * 0.5 * a, 0.0, 1.0, -p.get(Param::OffsetY) * 0.5, 0.0, 0.0, 1.0];
    let th = (p.get(Param::Straighten) as f64).to_radians();
    let cs = th.cos() as f32;
    let sn = th.sin() as f32;
    let fill = cs.abs() + sn.abs() * a.max(1.0 / a);
    let s = 1.0 / (p.get(Param::Scale) * fill);
    let scale = [s, 0.0, 0.0, 0.0, s, 0.0, 0.0, 0.0, 1.0];
    let e = (0.3 * p.get(Param::Aspect)).exp();
    let aspect = [1.0 / e, 0.0, 0.0, 0.0, e, 0.0, 0.0, 0.0, 1.0];
    let rot = [cs, -sn, 0.0, sn, cs, 0.0, 0.0, 0.0, 1.0];
    let persp = [1.0, 0.0, 0.0, 0.0, 1.0, 0.0, p.get(Param::Horizontal) * 0.5, p.get(Param::Vertical) * 0.5, 1.0];
    let uncentre = [1.0 / a, 0.0, 0.5, 0.0, 1.0, 0.5, 0.0, 0.0, 1.0];
    let flip = if p.flip_h { [-1.0, 0.0, 1.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0] } else { IDENTITY };
    let quarter = match p.quarter_turns.rem_euclid(4) {
        1 => [0.0, 1.0, 0.0, -1.0, 0.0, 1.0, 0.0, 0.0, 1.0],
        2 => [-1.0, 0.0, 1.0, 0.0, -1.0, 1.0, 0.0, 0.0, 1.0],
        3 => [0.0, -1.0, 1.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0],
        _ => IDENTITY,
    };
    [quarter, flip, uncentre, persp, rot, aspect, scale, off, centre, crop].into_iter().reduce(|x, y| mul(&x, &y)).unwrap()
}

pub fn mul(a: &Mat3, b: &Mat3) -> Mat3 {
    let mut r = [0f32; 9];
    for i in 0..3 {
        for j in 0..3 {
            r[i * 3 + j] = a[i * 3] * b[j] + a[i * 3 + 1] * b[3 + j] + a[i * 3 + 2] * b[6 + j];
        }
    }
    r
}

/// Applies m to (x, y, 1) and divides by w.
pub fn apply(m: &Mat3, x: f32, y: f32) -> (f32, f32) {
    let xx = m[0] * x + m[1] * y + m[2];
    let yy = m[3] * x + m[4] * y + m[5];
    let ww = m[6] * x + m[7] * y + m[8];
    (xx / ww, yy / ww)
}

pub fn invert(m: &Mat3) -> Mat3 {
    let [a, b, c, d, e, f, g, h, i] = *m;
    let aa = e * i - f * h;
    let bb = -(d * i - f * g);
    let cc = d * h - e * g;
    let det = a * aa + b * bb + c * cc;
    let inv = 1.0 / det;
    [
        aa * inv,
        -(b * i - c * h) * inv,
        (b * f - c * e) * inv,
        bb * inv,
        (a * i - c * g) * inv,
        -(a * f - c * d) * inv,
        cc * inv,
        -(a * h - b * g) * inv,
        (a * e - b * d) * inv,
    ]
}

/// Output size for an export: the cropped frame at source pixel density, long edge capped at `cap`.
pub fn output_size(p: &EditParams, src_w: u32, src_h: u32, cap: u32) -> (u32, u32) {
    let aspect = output_aspect(p, src_w, src_h, false);
    let (ow, oh) = oriented_size(src_w, src_h, p.quarter_turns);
    let mut out_h = oh as f32 * p.crop.h();
    let mut out_w = out_h * aspect;
    if out_w > ow as f32 * p.crop.w() * 1.01 {
        out_w = ow as f32 * p.crop.w();
        out_h = out_w / aspect;
    }
    let cap = cap as f32;
    if out_w.max(out_h) > cap {
        let s = cap / out_w.max(out_h);
        out_w *= s;
        out_h *= s;
    }
    ((out_w.round() as u32).max(1), (out_h.round() as u32).max(1))
}
