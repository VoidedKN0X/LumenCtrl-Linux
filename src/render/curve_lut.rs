// SPDX-License-Identifier: GPL-3.0-only
//! Bakes the point curves and the parametric curve into a 256x1 RGBA lookup texture
//! (render/CurveLut.kt): R = master (with parametric), G/B/A = red/green/blue channels.

use crate::model::params::{CurvePoint, EditParams, Param};

const PARAMETRIC: [Param; 4] = [Param::CurveShadows, Param::CurveDarks, Param::CurveLights, Param::CurveHighlights];
const CENTRES: [f32; 4] = [0.125, 0.375, 0.625, 0.875];

pub fn is_active(p: &EditParams) -> bool {
    !p.curves.is_identity() || PARAMETRIC.iter().any(|&q| p.get(q) != 0.0)
}

/// Changes whenever the baked table would.
pub fn signature(p: &EditParams) -> String {
    format!("{:?}{:?}", p.curves, PARAMETRIC.map(|q| p.get(q)))
}

pub fn build(p: &EditParams) -> Vec<u8> {
    let master = sample_spline(&p.curves.master);
    let red = sample_spline(&p.curves.red);
    let green = sample_spline(&p.curves.green);
    let blue = sample_spline(&p.curves.blue);
    let amounts = PARAMETRIC.map(|q| p.get(q));
    let mut out = vec![0u8; 256 * 4];
    let mut last = 0f32;
    for i in 0..256 {
        let x = i as f32 / 255.0;
        let mut y = x;
        for k in 0..4 {
            // Smooth bump per region; neighbouring regions overlap.
            let t = 1.0 - ((x - CENTRES[k]).abs() / 0.3).min(1.0);
            y += amounts[k] * 0.18 * t * t * (3.0 - 2.0 * t) * (x * (1.0 - x) * 4.0).powf(0.5);
        }
        y = y.clamp(0.0, 1.0).max(last); // keep monotonic
        last = y;
        let m = master[((y * 255.0).round() as usize).min(255)];
        out[i * 4] = to_byte(m);
        out[i * 4 + 1] = to_byte(red[i]);
        out[i * 4 + 2] = to_byte(green[i]);
        out[i * 4 + 3] = to_byte(blue[i]);
    }
    out
}

fn to_byte(v: f32) -> u8 {
    (v.clamp(0.0, 1.0) * 255.0).round() as u8
}

/// Monotone cubic (Fritsch-Carlson) through the points, sampled at 256 steps.
pub fn sample_spline(pts0: &[CurvePoint]) -> [f32; 256] {
    let mut pts: Vec<CurvePoint> = pts0.to_vec();
    pts.sort_by(|a, b| a.x.total_cmp(&b.x));
    pts.dedup_by(|a, b| a.x == b.x);
    let mut out = [0f32; 256];
    if pts.len() < 2 {
        for (i, o) in out.iter_mut().enumerate() {
            *o = i as f32 / 255.0;
        }
        return out;
    }
    let n = pts.len();
    let dx: Vec<f32> = (0..n - 1).map(|i| pts[i + 1].x - pts[i].x).collect();
    let sl: Vec<f32> = (0..n - 1).map(|i| (pts[i + 1].y - pts[i].y) / dx[i].max(1e-6)).collect();
    let mut m = vec![0f32; n];
    m[0] = sl[0];
    m[n - 1] = sl[n - 2];
    for i in 1..n - 1 {
        m[i] = if sl[i - 1] * sl[i] <= 0.0 { 0.0 } else { (sl[i - 1] + sl[i]) / 2.0 };
    }
    for i in 0..n - 1 {
        if sl[i] == 0.0 {
            m[i] = 0.0;
            m[i + 1] = 0.0;
            continue;
        }
        let a = m[i] / sl[i];
        let b = m[i + 1] / sl[i];
        let s = a * a + b * b;
        if s > 9.0 {
            let t = 3.0 / s.sqrt();
            m[i] = t * a * sl[i];
            m[i + 1] = t * b * sl[i];
        }
    }
    let mut seg = 0;
    for (i, o) in out.iter_mut().enumerate() {
        let x = i as f32 / 255.0;
        *o = if x <= pts[0].x {
            pts[0].y
        } else if x >= pts[n - 1].x {
            pts[n - 1].y
        } else {
            while seg < n - 2 && x > pts[seg + 1].x {
                seg += 1;
            }
            let h = dx[seg];
            let t = (x - pts[seg].x) / h;
            let t2 = t * t;
            let t3 = t2 * t;
            (2.0 * t3 - 3.0 * t2 + 1.0) * pts[seg].y + (t3 - 2.0 * t2 + t) * h * m[seg] + (-2.0 * t3 + 3.0 * t2) * pts[seg + 1].y + (t3 - t2) * h * m[seg + 1]
        }
        .clamp(0.0, 1.0);
    }
    out
}
