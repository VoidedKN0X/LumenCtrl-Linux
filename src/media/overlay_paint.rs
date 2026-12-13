// SPDX-License-Identifier: GPL-3.0-only
//! Draws text and drawing layers (render/OverlayPainter.kt) and the export watermark
//! (Exporter.drawWatermark) with cairo and pango. The editor can draw the layers over its preview with
//! [`draw`] on its own cairo context; exports, thumbnails and video frames paint them into the picture with
//! [`paint`], which uses the very same code, so what you see is what you get.
//!
//! Android's Paint maps to: bold sans face, text size in pixels = font em size, centred on its point,
//! a soft shadow (Paint.setShadowLayer) as a blurred copy of the glyphs, round-capped strokes.

use crate::img::Rgba;
use crate::model::overlay::{Kind, Overlay};
use gtk::{cairo, pango};

/// The font: Android's Typeface.DEFAULT in bold.
const FAMILY: &str = "Sans";

fn argb(c: u32) -> (f64, f64, f64, f64) {
    (((c >> 16) & 0xFF) as f64 / 255.0, ((c >> 8) & 0xFF) as f64 / 255.0, (c & 0xFF) as f64 / 255.0, ((c >> 24) & 0xFF) as f64 / 255.0)
}

/// A one-line text layout with Android-like font metrics.
struct Text {
    layout: pango::Layout,
    /// Font ascent (negative, as Paint.FontMetrics.ascent) and descent, in pixels.
    ascent: f64,
    descent: f64,
    /// Advance width (Paint.measureText) and the layout's logical left edge and baseline.
    width: f64,
    logical_x: f64,
    baseline: f64,
}

fn font_options() -> cairo::FontOptions {
    let mut fo = cairo::FontOptions::new().expect("cairo font options");
    // Unhinted metrics: text scales exactly with the frame, like Android's export at any size.
    fo.set_hint_metrics(cairo::HintMetrics::Off);
    fo.set_hint_style(cairo::HintStyle::None);
    fo.set_antialias(cairo::Antialias::Gray);
    fo
}

fn text_layout(cr: &cairo::Context, text: &str, px: f64) -> Text {
    let layout = pangocairo::functions::create_layout(cr);
    let ctx = layout.context();
    pangocairo::functions::context_set_font_options(&ctx, Some(&font_options()));
    layout.context_changed();
    let mut fd = pango::FontDescription::new();
    fd.set_family(FAMILY);
    fd.set_weight(pango::Weight::Bold);
    fd.set_absolute_size(px.max(0.01) * pango::SCALE as f64);
    layout.set_font_description(Some(&fd));
    // Canvas.drawText draws one line.
    layout.set_text(&text.replace(['\n', '\r'], " "));
    let m = ctx.metrics(Some(&fd), None);
    let s = pango::SCALE as f64;
    let (_, logical) = layout.extents();
    Text {
        ascent: -(m.ascent() as f64) / s,
        descent: m.descent() as f64 / s,
        width: logical.width() as f64 / s,
        logical_x: logical.x() as f64 / s,
        baseline: layout.baseline() as f64 / s,
        layout,
    }
}

/// A measuring context when there's no drawing one.
fn scratch_context() -> cairo::Context {
    let s = cairo::ImageSurface::create(cairo::Format::A8, 1, 1).expect("cairo surface");
    cairo::Context::new(&s).expect("cairo context")
}

/// The text is centred vertically on its point (OverlayPainter.baseline).
fn baseline(o: &Overlay, top: f64, h: f64, t: &Text) -> f64 {
    top + o.y as f64 * h - (t.ascent * 0.8 + t.descent) / 2.0
}

/// The text layer's box (x0, y0, x1, y1) in pixels of a `w`×`h` frame starting at (`left`, `top`)
/// (OverlayPainter.textBounds): for the box behind the text and for hit-testing in the editor.
pub fn text_bounds(o: &Overlay, left: f64, top: f64, w: f64, h: f64) -> (f64, f64, f64, f64) {
    let t = text_layout(&scratch_context(), &o.text, o.size as f64 * h);
    bounds_of(o, &t, left, top, w, h)
}

fn bounds_of(o: &Overlay, t: &Text, left: f64, top: f64, w: f64, h: f64) -> (f64, f64, f64, f64) {
    let cx = left + o.x as f64 * w;
    let base = baseline(o, top, h, t);
    let pad = o.size as f64 * h * 0.25;
    (cx - t.width / 2.0 - pad, base + t.ascent * 0.8 - pad, cx + t.width / 2.0 + pad, base + t.descent + pad)
}

/// Draws `layers` into the frame (`left`, `top`, `w`, `h`) of `cr` (OverlayPainter.draw).
pub fn draw(cr: &cairo::Context, layers: &[Overlay], left: f64, top: f64, w: f64, h: f64) {
    if layers.is_empty() || w <= 0.0 || h <= 0.0 {
        return;
    }
    let _ = cr.save();
    cr.rectangle(left, top, w, h);
    cr.clip();
    for o in layers {
        match o.kind {
            Kind::Draw => {
                if o.points.len() < 2 {
                    continue;
                }
                let (r, g, b, a) = argb(o.color);
                cr.set_source_rgba(r, g, b, a);
                cr.set_line_cap(cairo::LineCap::Round);
                cr.set_line_join(cairo::LineJoin::Round);
                cr.set_line_width((o.size as f64 * h).max(1.0));
                let p = &o.points;
                cr.new_path();
                cr.move_to(left + p[0] as f64 * w, top + p[1] as f64 * h);
                // A lone point still shows as a dot.
                if p.len() == 2 {
                    cr.line_to(left + p[0] as f64 * w + 0.01, top + p[1] as f64 * h);
                }
                for q in p[2..].chunks_exact(2) {
                    cr.line_to(left + q[0] as f64 * w, top + q[1] as f64 * h);
                }
                let _ = cr.stroke();
            }
            Kind::Text => {
                if o.text.trim().is_empty() {
                    continue;
                }
                let px = o.size as f64 * h;
                let t = text_layout(cr, &o.text, px);
                let x = left + o.x as f64 * w - t.width / 2.0 - t.logical_x;
                let y = baseline(o, top, h, &t) - t.baseline;
                if o.r#box {
                    let (x0, y0, x1, y1) = bounds_of(o, &t, left, top, w, h);
                    // Black box behind light text, white behind dark text.
                    if luma(o.color) > 0.5 {
                        cr.set_source_rgba(0.0, 0.0, 0.0, 170.0 / 255.0);
                    } else {
                        cr.set_source_rgba(1.0, 1.0, 1.0, 200.0 / 255.0);
                    }
                    round_rect(cr, x0, y0, x1, y1, px * 0.2);
                    let _ = cr.fill();
                } else {
                    shadow(cr, &t, x, y, px * 0.08, 0.0, px * 0.03, (0.0, 0.0, 0.0, 140.0 / 255.0));
                }
                let (r, g, b, a) = argb(o.color);
                cr.set_source_rgba(r, g, b, a);
                cr.move_to(x, y);
                pangocairo::functions::show_layout(cr, &t.layout);
            }
        }
    }
    let _ = cr.restore();
}

fn round_rect(cr: &cairo::Context, x0: f64, y0: f64, x1: f64, y1: f64, r: f64) {
    let r = r.min((x1 - x0) / 2.0).min((y1 - y0) / 2.0).max(0.0);
    use std::f64::consts::PI;
    cr.new_sub_path();
    cr.arc(x1 - r, y0 + r, r, -PI / 2.0, 0.0);
    cr.arc(x1 - r, y1 - r, r, 0.0, PI / 2.0);
    cr.arc(x0 + r, y1 - r, r, PI / 2.0, PI);
    cr.arc(x0 + r, y0 + r, r, PI, 1.5 * PI);
    cr.close_path();
}

fn luma(c: u32) -> f64 {
    let (r, g, b, _) = argb(c);
    r * 0.2126 + g * 0.7152 + b * 0.0722
}

/// Paint.setShadowLayer(radius, dx, dy, color) for text drawn with its layout's top-left at (x, y): the
/// glyphs rendered into a mask, blurred (Skia's radius-to-sigma: 0.57735 r + 0.5) and painted offset.
#[allow(clippy::too_many_arguments)]
fn shadow(cr: &cairo::Context, t: &Text, x: f64, y: f64, radius: f64, dx: f64, dy: f64, color: (f64, f64, f64, f64)) {
    if radius <= 0.0 {
        return;
    }
    let sigma = radius * 0.57735 + 0.5;
    // Mask in device pixels, so the blur is right whatever transform `cr` has.
    let (sx, sy) = cr.user_to_device_distance(1.0, 1.0).unwrap_or((1.0, 1.0));
    let scale = sx.abs().max(sy.abs()).max(1e-6);
    let sigma_dev = sigma * scale;
    let margin = (sigma_dev * 3.0).ceil() + 2.0;
    let (_, logical) = t.layout.pixel_extents();
    let (ink, _) = t.layout.pixel_extents();
    let lx0 = (ink.x().min(logical.x())) as f64;
    let ly0 = (ink.y().min(logical.y())) as f64;
    let lx1 = ((ink.x() + ink.width()).max(logical.x() + logical.width())) as f64;
    let ly1 = ((ink.y() + ink.height()).max(logical.y() + logical.height())) as f64;
    let mw = ((lx1 - lx0) * scale + 2.0 * margin).ceil() as i32;
    let mh = ((ly1 - ly0) * scale + 2.0 * margin).ceil() as i32;
    if mw <= 0 || mh <= 0 || mw as i64 * mh as i64 > 64_000_000 {
        return;
    }
    let Ok(mut mask) = cairo::ImageSurface::create(cairo::Format::A8, mw, mh) else { return };
    {
        let Ok(mc) = cairo::Context::new(&mask) else { return };
        mc.translate(margin, margin);
        mc.scale(scale, scale);
        mc.translate(-lx0, -ly0);
        mc.set_source_rgba(0.0, 0.0, 0.0, 1.0);
        mc.move_to(0.0, 0.0);
        pangocairo::functions::update_layout(&mc, &t.layout);
        pangocairo::functions::show_layout(&mc, &t.layout);
    }
    mask.flush();
    let stride = mask.stride() as usize;
    if let Ok(mut d) = mask.data() {
        blur_a8(&mut d, mw as usize, mh as usize, stride, sigma_dev);
    }
    mask.mark_dirty();
    // Back to the caller's context for the drawing that follows.
    pangocairo::functions::update_layout(cr, &t.layout);
    let _ = cr.save();
    cr.translate(x + lx0 + dx, y + ly0 + dy);
    cr.scale(1.0 / scale, 1.0 / scale);
    cr.translate(-margin, -margin);
    cr.set_source_rgba(color.0, color.1, color.2, color.3);
    let _ = cr.mask_surface(&mask, 0.0, 0.0);
    let _ = cr.restore();
}

/// Gaussian blur approximated by three box blurs, horizontally then vertically.
fn blur_a8(d: &mut [u8], w: usize, h: usize, stride: usize, sigma: f64) {
    let r = ((((12.0 * sigma * sigma / 3.0) + 1.0).sqrt() - 1.0) / 2.0).round().max(1.0) as usize;
    let mut line = vec![0u8; w.max(h)];
    let mut tmp = vec![0u8; w.max(h)];
    for _ in 0..3 {
        for y in 0..h {
            for x in 0..w {
                line[x] = d[y * stride + x];
            }
            box1(&line[..w], &mut tmp[..w], r);
            for x in 0..w {
                d[y * stride + x] = tmp[x];
            }
        }
        for x in 0..w {
            for y in 0..h {
                line[y] = d[y * stride + x];
            }
            box1(&line[..h], &mut tmp[..h], r);
            for y in 0..h {
                d[y * stride + x] = tmp[y];
            }
        }
    }
}

fn box1(src: &[u8], dst: &mut [u8], r: usize) {
    let n = src.len();
    let win = (2 * r + 1) as u32;
    let mut acc: u32 = 0;
    // Zero outside the edges (the mask has a transparent margin).
    for i in 0..=r.min(n.saturating_sub(1)) {
        acc += src[i] as u32;
    }
    for i in 0..n {
        dst[i] = ((acc + win / 2) / win) as u8;
        let add = i + r + 1;
        if add < n {
            acc += src[add] as u32;
        }
        if i >= r {
            acc -= src[i - r] as u32;
        }
    }
}

/// Runs `f` with a cairo context drawing straight into `img`.
pub fn with_cairo(img: &mut Rgba, f: impl FnOnce(&cairo::Context)) -> Result<(), String> {
    let (w, h) = (img.w as i32, img.h as i32);
    let mut surf = cairo::ImageSurface::create(cairo::Format::ARgb32, w, h).map_err(|e| e.to_string())?;
    let stride = surf.stride() as usize;
    {
        let mut d = surf.data().map_err(|e| e.to_string())?;
        for y in 0..h as usize {
            for x in 0..w as usize {
                let p = &img.px[(y * w as usize + x) * 4..][..4];
                let a = p[3] as u32;
                let pm = |c: u8| (c as u32 * a + 127) / 255;
                let v = (a << 24) | (pm(p[0]) << 16) | (pm(p[1]) << 8) | pm(p[2]);
                d[y * stride + x * 4..][..4].copy_from_slice(&v.to_ne_bytes());
            }
        }
    }
    {
        let cr = cairo::Context::new(&surf).map_err(|e| e.to_string())?;
        f(&cr);
    }
    surf.flush();
    let d = surf.data().map_err(|e| e.to_string())?;
    for y in 0..h as usize {
        for x in 0..w as usize {
            let v = u32::from_ne_bytes(d[y * stride + x * 4..][..4].try_into().unwrap());
            let a = v >> 24;
            let un = |c: u32| if a == 0 { 0 } else { ((c * 255 + a / 2) / a).min(255) as u8 };
            img.px[(y * w as usize + x) * 4..][..4].copy_from_slice(&[un((v >> 16) & 0xFF), un((v >> 8) & 0xFF), un(v & 0xFF), a as u8]);
        }
    }
    Ok(())
}

/// Paints `layers` into the whole of `img` (the output frame), as the exporter does after rendering.
pub fn paint(img: &mut Rgba, layers: &[Overlay]) -> Result<(), String> {
    if layers.is_empty() {
        return Ok(());
    }
    let (w, h) = (img.w as f64, img.h as f64);
    with_cairo(img, |cr| draw(cr, layers, 0.0, 0.0, w, h))
}

/// Exporter.drawWatermark: bold text at 2.8% of the height, bottom-right with a 3% margin, white at
/// alpha 220 over a soft dark shadow.
pub fn draw_watermark(img: &mut Rgba, text: &str) -> Result<(), String> {
    if text.trim().is_empty() {
        return Ok(());
    }
    let (w, h) = (img.w as f64, img.h as f64);
    with_cairo(img, |cr| {
        let t = text_layout(cr, text, h * 0.028);
        let margin = h * 0.03;
        let x = w - margin - t.width - t.logical_x;
        let y = h - margin - t.baseline;
        shadow(cr, &t, x, y, h * 0.004, 0.0, 0.0, (0.0, 0.0, 0.0, 160.0 / 255.0));
        cr.set_source_rgba(1.0, 1.0, 1.0, 220.0 / 255.0);
        cr.move_to(x, y);
        pangocairo::functions::show_layout(cr, &t.layout);
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn changed(a: &Rgba, b: &Rgba, x0: u32, y0: u32, x1: u32, y1: u32) -> usize {
        let mut n = 0;
        for y in y0..y1 {
            for x in x0..x1 {
                if a.get(x, y) != b.get(x, y) {
                    n += 1;
                }
            }
        }
        n
    }

    #[test]
    fn text_paints_where_the_text_is() {
        let base = Rgba::filled(400, 200, [20, 40, 60, 255]);
        let mut img = base.clone();
        let mut o = Overlay::new_text("t".into(), "HELLO".into());
        o.x = 0.25;
        o.y = 0.5;
        o.size = 0.2;
        paint(&mut img, &[o.clone()]).unwrap();
        let (x0, y0, x1, y1) = text_bounds(&o, 0.0, 0.0, 400.0, 200.0);
        assert!(x0 < 100.0 && x1 > 100.0 && y0 < 100.0 && y1 > 100.0, "{x0} {y0} {x1} {y1}");
        // Inside the text's box: white glyph pixels.
        let inside = changed(&base, &img, x0.max(0.0) as u32, y0.max(0.0) as u32, x1.min(400.0) as u32, y1.min(200.0) as u32);
        assert!(inside > 200, "{inside}");
        let whites = (0..200).flat_map(|y| (0..200).map(move |x| (x, y))).filter(|&(x, y)| img.get(x, y)[0] > 230).count();
        assert!(whites > 100);
        // Far right half untouched.
        assert_eq!(changed(&base, &img, 260, 0, 400, 200), 0);
        // Still opaque.
        assert!(img.px.chunks_exact(4).all(|p| p[3] == 255));
    }

    #[test]
    fn box_and_strokes() {
        let base = Rgba::filled(200, 100, [255, 255, 255, 255]);
        let mut img = base.clone();
        let mut t = Overlay::new_text("t".into(), "x".into());
        t.r#box = true;
        t.color = 0xFF000000;
        t.x = 0.2;
        let s = Overlay::new_stroke("s".into(), 0xFFE5484D, 0.05, vec![0.6, 0.5, 0.9, 0.5]);
        paint(&mut img, &[t, s]).unwrap();
        let p = img.get(150, 50);
        assert!(p[0] > 200 && p[1] < 100, "{p:?}");
        // Round cap beyond the end point by about half the width.
        assert!(img.get(182, 50) != [255, 255, 255, 255]);
        assert_eq!(img.get(195, 50), [255, 255, 255, 255]);
        // A dark text's box is white (alpha 200 on white: still white); the glyph is dark.
        assert!(changed(&base, &img, 20, 30, 60, 70) > 0);
    }

    #[test]
    fn watermark_bottom_right() {
        let base = Rgba::filled(600, 400, [0, 0, 0, 255]);
        let mut img = base.clone();
        draw_watermark(&mut img, "Lumen").unwrap();
        assert!(changed(&base, &img, 450, 360, 600, 400) > 20);
        assert_eq!(changed(&base, &img, 0, 0, 400, 300), 0);
    }
}
