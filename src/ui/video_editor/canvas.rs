// SPDX-License-Identifier: GPL-3.0-only
//! What sits on and under the video: the crop frame (ImageArea.kt CropOverlay / drawCrop with
//! lockRatio, fitCrop and dragCrop), the white balance and focus taps with the focus handle, and
//! the trim timeline (VideoEditorScreen.kt Timeline): the film strip, the trim handles and the
//! playhead; drag a handle to trim, tap to seek.

use std::cell::Cell;
use std::rc::Rc;

use gtk::prelude::*;
use gtk::{gdk, glib};

use super::controls::{Touch, palette, set_color, touch};
use super::{Ed, TOOL_CROP, TOOL_EDIT};
use crate::i18n::t;
use crate::model::params::{ASPECTS, CropRect, EditParams, Group, Param};
use crate::render::geometry;

// ---------------- Crop math (ImageArea.kt) ----------------

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum CropHandle {
    Tl,
    Tr,
    Bl,
    Br,
    L,
    R,
    T,
    B,
    Move,
}

/// Frame-space width/height ratio for an aspect lock (pixel ratio divided by frame aspect);
/// None = free.
pub fn lock_ratio(aspect_key: &str, frame_aspect: f32) -> Option<f32> {
    let r = ASPECTS.iter().find(|a| a.0 == aspect_key).and_then(|a| a.2)?;
    Some(if r == 0.0 { 1.0 } else { r / frame_aspect })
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

/// Moves one handle (or the whole box) by (dx, dy) in frame units, keeping a locked ratio.
pub fn drag_crop(c: CropRect, handle: CropHandle, dx: f32, dy: f32, fr: Option<f32>) -> CropRect {
    let min_s = 0.05;
    if handle == CropHandle::Move {
        let l = (c.l + dx).clamp(0.0, 1.0 - c.w());
        let t = (c.t + dy).clamp(0.0, 1.0 - c.h());
        return CropRect { l, t, r: l + c.w(), b: t + c.h() };
    }
    let (mut l, mut t, mut r, mut b) = (c.l, c.t, c.r, c.b);
    match handle {
        CropHandle::Tl => {
            l += dx;
            t += dy
        }
        CropHandle::Tr => {
            r += dx;
            t += dy
        }
        CropHandle::Bl => {
            l += dx;
            b += dy
        }
        CropHandle::Br => {
            r += dx;
            b += dy
        }
        CropHandle::L => l += dx,
        CropHandle::R => r += dx,
        CropHandle::T => t += dy,
        CropHandle::B => b += dy,
        CropHandle::Move => {}
    }
    // Kotlin's coerceIn(min, max) with min > max throws; the bounds here never cross.
    l = l.clamp(0.0, (c.r - min_s).max(0.0));
    r = r.clamp((c.l + min_s).min(1.0), 1.0);
    t = t.clamp(0.0, (c.b - min_s).max(0.0));
    b = b.clamp((c.t + min_s).min(1.0), 1.0);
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
            CropHandle::Tl | CropHandle::Tr => t = b - (r - l) / fr,
            _ => b = t + (r - l) / fr,
        }
        if l < -1e-4 || t < -1e-4 || r > 1.0001 || b > 1.0001 || r - l < min_s || b - t < min_s {
            return c;
        }
    }
    CropRect { l: l.clamp(0.0, 1.0), t: t.clamp(0.0, 1.0), r: r.clamp(0.0, 1.0), b: b.clamp(0.0, 1.0) }
}

/// Which handle a press at (x, y) grabs, given the crop's screen corners (tolerance 36 px).
pub fn handle_at(x: f32, y: f32, tl: (f32, f32), br: (f32, f32)) -> Option<CropHandle> {
    let tol = 36.0;
    let near_l = (x - tl.0).abs() < tol;
    let near_r = (x - br.0).abs() < tol;
    let near_t = (y - tl.1).abs() < tol;
    let near_b = (y - br.1).abs() < tol;
    let in_x = x >= tl.0 && x <= br.0;
    let in_y = y >= tl.1 && y <= br.1;
    Some(match () {
        _ if near_l && near_t => CropHandle::Tl,
        _ if near_r && near_t => CropHandle::Tr,
        _ if near_l && near_b => CropHandle::Bl,
        _ if near_r && near_b => CropHandle::Br,
        _ if near_l && in_y => CropHandle::L,
        _ if near_r && in_y => CropHandle::R,
        _ if near_t && in_x => CropHandle::T,
        _ if near_b && in_x => CropHandle::B,
        _ if in_x && in_y => CropHandle::Move,
        _ => return None,
    })
}

// ---------------- Screen mapping (ImageArea.kt Mapping) ----------------

/// Screen <-> image mapping for the overlay; mirrors the preview's viewport.
struct Mapping {
    left: f32,
    top: f32,
    w: f32,
    h: f32,
    m: geometry::Mat3,
    inv: geometry::Mat3,
}

impl Mapping {
    fn of(ed: &Ed) -> Option<Mapping> {
        let pv = &ed.0.preview;
        let (sw, sh) = pv.source_size();
        if sw == 0 || sh == 0 {
            return None;
        }
        let (left, top, w, h) = pv.image_rect();
        let m = geometry::output_to_source(&pv.params(), sw, sh, pv.options().ignore_crop);
        Some(Mapping { left, top, w, h, m, inv: geometry::invert(&m) })
    }
    fn output_to_screen(&self, u: f32, v: f32) -> (f32, f32) {
        (self.left + u * self.w, self.top + v * self.h)
    }
    fn to_source(&self, x: f32, y: f32) -> (f32, f32) {
        geometry::apply(&self.m, (x - self.left) / self.w, (y - self.top) / self.h)
    }
    fn to_screen(&self, u: f32, v: f32) -> (f32, f32) {
        let (a, b) = geometry::apply(&self.inv, u, v);
        (self.left + a * self.w, self.top + b * self.h)
    }
}

fn frame_ratio(ed: &Ed, p: &EditParams) -> Option<f32> {
    let (w, h) = ed.0.preview.source_size();
    if w == 0 {
        return None;
    }
    lock_ratio(&p.crop_aspect, geometry::frame_aspect(p, w, h))
}

/// The overlay over the video: crop frame in Crop, focus handle in Edit > Blur, taps for the
/// eyedropper and the focus point.
pub fn setup_overlay(ed: &Ed) {
    let area = &ed.0.overlay;
    let w = ed.weak();
    area.set_draw_func(move |a, cr, _, _| {
        let Some(ed) = w.up() else { return };
        let Some(m) = Mapping::of(&ed) else { return };
        let p = ed.params();
        let pal = palette(a);
        let tool = ed.0.tool.get();
        if tool == TOOL_CROP {
            draw_crop(cr, &m, &p.crop, &pal.accent);
        } else if tool == TOOL_EDIT && ed.0.group.get() == Group::Blur && (p.get(Param::BlurAmount) > 0.0 || ed.0.pick_focus.get()) {
            let (fx, fy) = (p.get(Param::BlurFocusX), p.get(Param::BlurFocusY));
            let f = m.to_screen(fx, fy);
            let o = m.to_screen(fx, fy + p.get(Param::BlurFocusSize) * 0.6);
            let d = ((o.0 - f.0).powi(2) + (o.1 - f.1).powi(2)).sqrt() as f64;
            cr.set_source_rgba(1.0, 1.0, 1.0, 0.7);
            cr.set_line_width(1.0);
            cr.set_dash(&[12.0, 10.0], 0.0);
            if p.get(Param::BlurMode) > 0.5 {
                for dy in [-d, d] {
                    cr.move_to(0.0, f.1 as f64 + dy);
                    cr.line_to(a.width() as f64, f.1 as f64 + dy);
                    let _ = cr.stroke();
                }
            } else {
                cr.arc(f.0 as f64, f.1 as f64, d, 0.0, std::f64::consts::TAU);
                let _ = cr.stroke();
            }
            cr.set_dash(&[], 0.0);
            draw_handle(cr, f, &pal.accent);
        }
    });

    // Crop drags.
    let handle: Rc<Cell<Option<CropHandle>>> = Rc::default();
    let w = ed.weak();
    touch(area, false, move |ev| {
        let Some(ed) = w.up() else { return };
        match ev {
            Touch::Tap(x, y) => tap(&ed, x as f32, y as f32),
            Touch::Start(x, y) => {
                if ed.0.tool.get() != TOOL_CROP {
                    return;
                }
                let Some(m) = Mapping::of(&ed) else { return };
                let c = ed.params().crop;
                handle.set(handle_at(x as f32, y as f32, m.output_to_screen(c.l, c.t), m.output_to_screen(c.r, c.b)));
            }
            Touch::Move(_, _, dx, dy) => {
                let Some(h) = handle.get() else { return };
                let Some(m) = Mapping::of(&ed) else { return };
                let mut p = ed.params();
                let fr = frame_ratio(&ed, &p);
                p.crop = drag_crop(p.crop, h, dx as f32 / m.w, dy as f32 / m.h, fr);
                ed.set_live(p, t("Crop"));
            }
            Touch::End => {
                if handle.replace(None).is_some() {
                    ed.commit();
                }
            }
            Touch::DoubleTap(..) => {}
        }
    });
}

/// The eyedropper and the focus point (ImageArea's pickWhiteBalance / pickFocus taps).
fn tap(ed: &Ed, x: f32, y: f32) {
    if ed.0.tool.get() != TOOL_EDIT || !(ed.0.pick_wb.get() || ed.0.pick_focus.get()) {
        return;
    }
    let Some(m) = Mapping::of(ed) else { return };
    let (u, v) = m.to_source(x, y);
    if !(0.0..=1.0).contains(&u) || !(0.0..=1.0).contains(&v) {
        return;
    }
    if ed.0.pick_wb.replace(false) {
        ed.update_hint();
        let Some(still) = ed.0.still.borrow().clone() else {
            ed.rebuild_panel();
            return;
        };
        let (tx, rx) = async_channel::bounded(1);
        std::thread::spawn(move || {
            let _ = tx.send_blocking(crate::edit::auto_tools::neutral_white_balance(&still, u, v));
        });
        let w = ed.weak();
        glib::spawn_future_local(async move {
            let Ok((tmp, tint)) = rx.recv().await else { return };
            if let Some(ed) = w.up() {
                ed.edit(t("White balance"), |p| p.with(Param::Temperature, tmp).with(Param::Tint, tint));
            }
        });
        ed.rebuild_panel();
    } else if ed.0.pick_focus.replace(false) {
        ed.update_hint();
        ed.edit(t("Blur focus"), |p| p.with(Param::BlurFocusX, u).with(Param::BlurFocusY, v));
    }
}

fn draw_handle(cr: &gtk::cairo::Context, p: (f32, f32), fill: &gdk::RGBA) {
    let (x, y) = (p.0 as f64, p.1 as f64);
    cr.set_source_rgba(0.0, 0.0, 0.0, 0.5);
    cr.arc(x, y, 11.0, 0.0, std::f64::consts::TAU);
    let _ = cr.fill();
    set_color(cr, fill);
    cr.arc(x, y, 8.0, 0.0, std::f64::consts::TAU);
    let _ = cr.fill_preserve();
    cr.set_source_rgb(1.0, 1.0, 1.0);
    cr.set_line_width(2.0);
    let _ = cr.stroke();
}

fn draw_crop(cr: &gtk::cairo::Context, m: &Mapping, c: &CropRect, accent: &gdk::RGBA) {
    let tl = m.output_to_screen(c.l, c.t);
    let br = m.output_to_screen(c.r, c.b);
    let f0 = m.output_to_screen(0.0, 0.0);
    let f1 = m.output_to_screen(1.0, 1.0);
    let (tl, br, f0, f1) = ((tl.0 as f64, tl.1 as f64), (br.0 as f64, br.1 as f64), (f0.0 as f64, f0.1 as f64), (f1.0 as f64, f1.1 as f64));
    cr.set_source_rgba(0.0, 0.0, 0.0, 0.55);
    cr.rectangle(f0.0, f0.1, f1.0 - f0.0, tl.1 - f0.1);
    cr.rectangle(f0.0, br.1, f1.0 - f0.0, f1.1 - br.1);
    cr.rectangle(f0.0, tl.1, tl.0 - f0.0, br.1 - tl.1);
    cr.rectangle(br.0, tl.1, f1.0 - br.0, br.1 - tl.1);
    let _ = cr.fill();
    let (w, h) = (br.0 - tl.0, br.1 - tl.1);
    cr.set_source_rgba(1.0, 1.0, 1.0, 0.4);
    cr.set_line_width(1.0);
    for k in 1..=2 {
        let k = k as f64;
        cr.move_to(tl.0 + w * k / 3.0, tl.1);
        cr.line_to(tl.0 + w * k / 3.0, br.1);
        cr.move_to(tl.0, tl.1 + h * k / 3.0);
        cr.line_to(br.0, tl.1 + h * k / 3.0);
    }
    let _ = cr.stroke();
    cr.set_source_rgb(1.0, 1.0, 1.0);
    cr.set_line_width(1.5);
    cr.rectangle(tl.0, tl.1, w, h);
    let _ = cr.stroke();
    let len = 24f64.min(w.min(h) / 3.0);
    set_color(cr, accent);
    cr.set_line_width(4.0);
    for ((px, py), (dx, dy)) in [(tl, (1.0, 1.0)), ((br.0, tl.1), (-1.0, 1.0)), ((tl.0, br.1), (1.0, -1.0)), (br, (-1.0, -1.0))] {
        cr.move_to(px + dx * len, py);
        cr.line_to(px, py);
        cr.line_to(px, py + dy * len);
    }
    let _ = cr.stroke();
}

// ---------------- Timeline ----------------

/// The filmstrip with trim handles and a playhead.
pub fn timeline(ed: &Ed) -> gtk::Box {
    let me = &ed.0;
    let col = gtk::Box::new(gtk::Orientation::Vertical, 4);
    col.set_margin_start(20);
    col.set_margin_end(20);
    col.set_margin_top(6);
    col.set_margin_bottom(6);
    let row = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    me.pos_label.add_css_class("vid-mono");
    me.dur_label.add_css_class("vid-mono");
    me.pos_label.set_hexpand(true);
    me.pos_label.set_xalign(0.0);
    row.append(&me.pos_label);
    row.append(&me.dur_label);
    col.append(&row);

    let ov = gtk::Overlay::new();
    ov.add_css_class("vid-timeline");
    ov.set_overflow(gtk::Overflow::Hidden);
    ov.set_size_request(-1, 48);
    me.strip.set_homogeneous(true);
    me.strip.set_hexpand(true);
    ov.set_child(Some(&me.strip));
    let area = &me.trim_area;
    area.add_css_class("vid-accent");
    area.set_hexpand(true);
    area.set_vexpand(true);
    ov.add_overlay(area);
    col.append(&ov);

    let w = ed.weak();
    area.set_draw_func(move |a, cr, width, height| {
        let Some(ed) = w.up() else { return };
        let pal = palette(a);
        let d = ed.0.duration.get().max(1) as f64;
        let v = ed.params().video;
        let (wf, hf) = (width as f64, height as f64);
        let sx = v.trim_start_ms as f64 / d * wf;
        let ex = v.end(ed.0.duration.get()) as f64 / d * wf;
        cr.set_source_rgba(0.0, 0.0, 0.0, 0.6);
        cr.rectangle(0.0, 0.0, sx, hf);
        cr.rectangle(ex, 0.0, wf - ex, hf);
        let _ = cr.fill();
        set_color(cr, &pal.accent);
        let hw = 6.0;
        cr.rectangle(sx, 0.0, hw, hf);
        cr.rectangle(ex - hw, 0.0, hw, hf);
        cr.rectangle(sx, 0.0, ex - sx, 2.0);
        cr.rectangle(sx, hf - 2.0, ex - sx, 2.0);
        let _ = cr.fill();
        let px = ed.0.position.get() as f64 / d * wf;
        cr.set_source_rgb(1.0, 1.0, 1.0);
        cr.rectangle(px - 1.0, 0.0, 2.0, hf);
        let _ = cr.fill();
    });

    // 1 = start handle, 2 = end handle.
    let dragging = Rc::new(Cell::new(0u8));
    let w = ed.weak();
    let a2 = area.clone();
    touch(area, false, move |ev| {
        let Some(ed) = w.up() else { return };
        let width = a2.width().max(1) as f64;
        let dur = ed.0.duration.get().max(1);
        let at = |x: f64| ((x / width * dur as f64) as i64).clamp(0, dur);
        match ev {
            Touch::Tap(x, _) => ed.seek(at(x)),
            Touch::Start(x, _) => {
                let v = ed.params().video;
                let sx = v.trim_start_ms as f64 / dur as f64 * width;
                let ex = v.end(dur) as f64 / dur as f64 * width;
                dragging.set(if (x - sx).abs() < (x - ex).abs() { 1 } else { 2 });
                ed.pause();
            }
            Touch::Move(x, _, _, _) => {
                let which = dragging.get();
                if which == 0 {
                    return;
                }
                let mut p = ed.params();
                let (start, end) = trim_to(p.video.trim_start_ms, p.video.trim_end_ms, dur, which, at(x));
                p.video.trim_start_ms = start;
                p.video.trim_end_ms = end;
                let seek_to = if which == 1 { start } else { p.video.end(dur) };
                ed.set_live(p, t("Trim"));
                ed.seek(seek_to);
            }
            Touch::End => {
                if dragging.replace(0) != 0 {
                    ed.commit();
                }
            }
            Touch::DoubleTap(..) => {}
        }
    });
    col
}

/// A trim handle dragged to `ms` (Timeline onDrag): (trimStartMs, trimEndMs), at least 0.5 s
/// apart; an end within 50 ms of the clip's end means "until the end" (-1).
pub fn trim_to(start: i64, end_ms: i64, duration: i64, which: u8, ms: i64) -> (i64, i64) {
    let end = if end_ms < 0 { duration } else { end_ms.min(duration) };
    if which == 1 {
        (ms.min(end - 500), end_ms)
    } else {
        let e = ms.max(start + 500);
        (start, if e >= duration - 50 { -1 } else { e })
    }
}

/// The eight strip frames, read on a worker thread.
pub fn load_strip(ed: &Ed) {
    let path = ed.0.photo.original.clone();
    let dur = ed.0.duration.get();
    let (tx, rx) = async_channel::bounded(1);
    std::thread::spawn(move || {
        let _ = tx.send_blocking(crate::video::frames::strip(&path, dur));
    });
    let w = ed.weak();
    glib::spawn_future_local(async move {
        let Ok(frames) = rx.recv().await else { return };
        let Some(ed) = w.up() else { return };
        for f in frames {
            let pic = gtk::Picture::for_paintable(&f.to_texture());
            pic.set_content_fit(gtk::ContentFit::Cover);
            pic.set_can_shrink(true);
            pic.set_hexpand(true);
            ed.0.strip.append(&pic);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn close(a: CropRect, b: CropRect) -> bool {
        (a.l - b.l).abs() < 1e-4 && (a.t - b.t).abs() < 1e-4 && (a.r - b.r).abs() < 1e-4 && (a.b - b.b).abs() < 1e-4
    }

    #[test]
    fn aspect_locks() {
        assert_eq!(lock_ratio("free", 1.5), None);
        assert_eq!(lock_ratio("original", 1.5), Some(1.0));
        assert!((lock_ratio("1:1", 16.0 / 9.0).unwrap() - 9.0 / 16.0).abs() < 1e-6);
        assert_eq!(lock_ratio("nonsense", 1.0), None);
        // 1:1 on a 16:9 frame: full height, centred.
        let c = fit_crop(CropRect::FULL, lock_ratio("1:1", 16.0 / 9.0));
        assert!(close(c, CropRect { l: 0.5 - 9.0 / 32.0, t: 0.0, r: 0.5 + 9.0 / 32.0, b: 1.0 }), "{c:?}");
    }

    #[test]
    fn crop_drags() {
        let c = CropRect { l: 0.2, t: 0.2, r: 0.8, b: 0.8 };
        // Move stays inside the frame.
        assert!(close(drag_crop(c, CropHandle::Move, 0.5, -0.5, None), CropRect { l: 0.4, t: 0.0, r: 1.0, b: 0.6 }));
        // A corner can't cross the opposite side (min 0.05).
        assert!(close(drag_crop(c, CropHandle::Tl, 0.9, 0.0, None), CropRect { l: 0.75, t: 0.2, r: 0.8, b: 0.8 }));
        // Locked 1:1: dragging the right edge grows the height around the centre.
        let d = drag_crop(c, CropHandle::R, 0.1, 0.0, Some(1.0));
        assert!(close(d, CropRect { l: 0.2, t: 0.15, r: 0.9, b: 0.85 }), "{d:?}");
        // A locked drag that would leave the frame is refused.
        let edge = CropRect { l: 0.6, t: 0.2, r: 1.0, b: 0.6 };
        assert!(close(drag_crop(edge, CropHandle::T, 0.0, -0.2, Some(1.0)), edge));
    }

    #[test]
    fn handles() {
        let (tl, br) = ((100.0, 100.0), (300.0, 300.0));
        assert_eq!(handle_at(105.0, 95.0, tl, br), Some(CropHandle::Tl));
        assert_eq!(handle_at(300.0, 200.0, tl, br), Some(CropHandle::R));
        assert_eq!(handle_at(200.0, 200.0, tl, br), Some(CropHandle::Move));
        assert_eq!(handle_at(10.0, 10.0, tl, br), None);
    }

    #[test]
    fn trimming() {
        // Start handle: at most 0.5 s before the end.
        assert_eq!(trim_to(0, -1, 10_000, 1, 9_900), (9_500, -1));
        assert_eq!(trim_to(0, 6_000, 10_000, 1, 2_000), (2_000, 6_000));
        // End handle: at least 0.5 s after the start; near the clip's end means "to the end".
        assert_eq!(trim_to(2_000, -1, 10_000, 2, 1_000), (2_000, 2_500));
        assert_eq!(trim_to(2_000, -1, 10_000, 2, 9_960), (2_000, -1));
        assert_eq!(trim_to(2_000, -1, 10_000, 2, 7_000), (2_000, 7_000));
    }
}
