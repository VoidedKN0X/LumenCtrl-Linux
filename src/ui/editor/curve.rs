// SPDX-License-Identifier: GPL-3.0-only
//! Curve (Panels.kt CurvePanel + CurveEditor): point curves for RGB, red, green and blue over the
//! luminance histogram (drag a point, tap to add one, double-tap to remove one), and the
//! parametric curve sliders.

use std::cell::Cell;
use std::rc::Rc;
use std::time::Duration;

use gtk::glib;
use gtk::prelude::*;

use super::controls;
use super::edit_panel::{param_sections, slider_params};
use super::{Editor, Panel};
use crate::i18n::t;
use crate::model::params::{CurvePoint, Group, IDENTITY_CURVE};
use crate::render::curve_lut;

const MAX_POINTS: usize = 12;

/// Channel colours: the text colour for RGB, then red, green and blue.
const CHANNEL_RGB: [u32; 3] = [0xFF5A5A, 0x4CD964, 0x5A8CFF];

fn rgb(c: u32) -> (f64, f64, f64) {
    (((c >> 16) & 255) as f64 / 255.0, ((c >> 8) & 255) as f64 / 255.0, (c & 255) as f64 / 255.0)
}

pub fn build_into(ed: &Editor, panel: &mut Panel, col: &gtk::Box) {
    let ch = ed.st().curve_channel;
    let row = controls::hbox(6);
    for (i, name) in [t("RGB"), t("Red"), t("Green"), t("Blue")].into_iter().enumerate() {
        let w = ed.downgrade();
        row.append(&controls::chip(name, ch == i, None, if i == 0 { None } else { Some(CHANNEL_RGB[i - 1]) }, move || {
            if let Some(ed) = w.upgrade() {
                ed.set_st(|s| s.curve_channel = i);
            }
        }));
    }
    let spacer = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    spacer.set_hexpand(true);
    row.append(&spacer);
    let w = ed.downgrade();
    row.append(&controls::button(t("Reset"), None, false, true, move || {
        if let Some(ed) = w.upgrade() {
            ed.edit(t("Reset curve"), |e| {
                let mut n = e.clone();
                n.curves = e.curves.with_channel(ch, IDENTITY_CURVE.to_vec());
                n
            });
        }
    }));
    col.append(&controls::chip_scroller(&row));

    let card = gtk::Box::new(gtk::Orientation::Vertical, 0);
    card.add_css_class("ed-card");
    card.set_margin_top(8);
    let area = gtk::DrawingArea::new();
    area.set_content_height(160);
    area.set_hexpand(true);
    area.set_margin_start(10);
    area.set_margin_end(10);
    area.set_margin_top(10);
    area.set_margin_bottom(10);
    card.append(&area);
    col.append(&card);
    let hint = controls::mono(t("Drag to shape · tap to add · double-tap a point to remove"), false);
    hint.set_margin_top(6);
    col.append(&hint);

    let w = ed.downgrade();
    area.set_draw_func(move |a, cr, w_, h_| {
        if let Some(ed) = w.upgrade() {
            draw(&ed, a, cr, w_ as f64, h_ as f64, ch);
        }
    });
    gestures(ed, &area, ch);
    let a = area.clone();
    panel.sync(move |_, _| a.queue_draw());
    param_sections(ed, panel, col, &slider_params(Group::Curve));
}

fn to_pt(x: f64, y: f64, w: f64, h: f64) -> CurvePoint {
    CurvePoint { x: (x / w).clamp(0.0, 1.0) as f32, y: (1.0 - y / h).clamp(0.0, 1.0) as f32 }
}

fn gestures(ed: &Editor, area: &gtk::DrawingArea, ch: usize) {
    let dragging = Rc::new(Cell::new(-1i32));
    let moved = Rc::new(Cell::new(false));
    let pending: Rc<Cell<Option<glib::SourceId>>> = Rc::default();

    let click = gtk::GestureClick::new();
    {
        let (w, a, moved, pending) = (ed.downgrade(), area.clone(), moved.clone(), pending.clone());
        click.connect_released(move |_, n, x, y| {
            if moved.get() {
                return;
            }
            let Some(ed) = w.upgrade() else { return };
            let (wd, ht) = (a.width() as f64, a.height() as f64);
            if n == 1 {
                // Wait to see whether this is a double tap.
                let ms = a.settings().gtk_double_click_time().max(150) as u64;
                let w = ed.downgrade();
                let p2 = pending.clone();
                pending.set(Some(glib::timeout_add_local_once(Duration::from_millis(ms), move || {
                    p2.set(None);
                    let Some(ed) = w.upgrade() else { return };
                    let list = ed.params().curves.channel(ch).clone();
                    let p = to_pt(x, y, wd, ht);
                    if list.iter().any(|q| (q.x - p.x).abs() < 0.04) || list.len() >= MAX_POINTS {
                        return;
                    }
                    ed.edit(t("Curve point"), |e| {
                        let mut l = list.clone();
                        l.push(p);
                        let mut n = e.clone();
                        n.curves = e.curves.with_channel(ch, l);
                        n
                    });
                })));
            } else if n == 2 {
                if let Some(id) = pending.take() {
                    id.remove();
                }
                let list = ed.params().curves.channel(ch).clone();
                let p = to_pt(x, y, wd, ht);
                let Some(i) = (0..list.len()).min_by(|a, b| {
                    let da = (list[*a].x - p.x).abs() + (list[*a].y - p.y).abs();
                    let db = (list[*b].x - p.x).abs() + (list[*b].y - p.y).abs();
                    da.total_cmp(&db)
                }) else {
                    return;
                };
                if i == 0 || i == list.len() - 1 {
                    return;
                }
                ed.edit(t("Remove curve point"), |e| {
                    let l: Vec<CurvePoint> = list.iter().enumerate().filter(|(k, _)| *k != i).map(|(_, q)| *q).collect();
                    let mut n = e.clone();
                    n.curves = e.curves.with_channel(ch, l);
                    n
                });
            }
        });
    }
    area.add_controller(click.clone());

    let drag = gtk::GestureDrag::new();
    let start = Rc::new(Cell::new((0f64, 0f64)));
    {
        let (start, moved, dragging) = (start.clone(), moved.clone(), dragging.clone());
        drag.connect_drag_begin(move |g, x, y| {
            // By finger the panel's scrolling or the page's "back" takes a drag otherwise, before it gets here.
            g.set_state(gtk::EventSequenceState::Claimed);
            start.set((x, y));
            moved.set(false);
            dragging.set(-1);
        });
    }
    {
        let (w, a, start, moved, dragging) = (ed.downgrade(), area.clone(), start.clone(), moved.clone(), dragging.clone());
        drag.connect_drag_update(move |_, dx, dy| {
            let Some(ed) = w.upgrade() else { return };
            let (sx, sy) = start.get();
            let (wd, ht) = (a.width() as f64, a.height() as f64);
            if !moved.get() {
                if (dx * dx + dy * dy).sqrt() < 8.0 {
                    return;
                }
                moved.set(true);
                let p = ed.params();
                let list = p.curves.channel(ch).clone();
                let near = (0..list.len())
                    .map(|i| (i, ((list[i].x as f64 * wd - sx).powi(2) + ((1.0 - list[i].y as f64) * ht - sy).powi(2)).sqrt()))
                    .min_by(|a, b| a.1.total_cmp(&b.1));
                match near {
                    Some((i, d)) if d < 40.0 => dragging.set(i as i32),
                    _ => {
                        // Start a new point where the drag began.
                        let np = to_pt(sx, sy, wd, ht);
                        if list.len() < MAX_POINTS && !list.iter().any(|q| (q.x - np.x).abs() < 0.04) {
                            let mut next = list.clone();
                            next.push(np);
                            next.sort_by(|a, b| a.x.total_cmp(&b.x));
                            let idx = next.iter().position(|q| *q == np).map(|i| i as i32).unwrap_or(-1);
                            let mut n = p.clone();
                            n.curves = p.curves.with_channel(ch, next);
                            ed.set_live_params(n, t("Curve"));
                            dragging.set(idx);
                        }
                    }
                }
            }
            let i = dragging.get();
            if i < 0 {
                return;
            }
            let i = i as usize;
            let p = ed.params();
            let mut list = p.curves.channel(ch).clone();
            if i >= list.len() {
                return;
            }
            let np = to_pt(sx + dx, sy + dy, wd, ht);
            let last = list.len() - 1;
            let lo = if i == 0 { 0.0 } else { list[i - 1].x + 0.02 };
            let hi = if i == last { 1.0 } else { list[i + 1].x - 0.02 };
            let x = if i == 0 || i == last { list[i].x } else { np.x.max(lo).min(hi.max(lo)) };
            list[i] = CurvePoint { x, y: np.y };
            let mut n = p.clone();
            n.curves = p.curves.with_channel(ch, list);
            ed.set_live_params(n, t("Curve"));
            a.queue_draw();
        });
    }
    {
        let (w, dragging, moved) = (ed.downgrade(), dragging.clone(), moved.clone());
        drag.connect_drag_end(move |_, _, _| {
            if let Some(ed) = w.upgrade() {
                if moved.get() {
                    dragging.set(-1);
                    ed.commit();
                }
            }
            let m = moved.clone();
            glib::idle_add_local_once(move || m.set(false));
        });
    }
    area.add_controller(drag.clone());
    // (A tap stays a tap.)
    click.group_with(&drag);
}

fn draw(ed: &Editor, a: &gtk::DrawingArea, cr: &gtk::cairo::Context, w: f64, h: f64, ch: usize) {
    let fg = a.color();
    let (fr, fg_, fb) = (fg.red() as f64, fg.green() as f64, fg.blue() as f64);
    let dark = adw::StyleManager::default().is_dark();
    let surface = if dark { rgb(0x111215) } else { rgb(0xFFFFFF) };
    cr.set_source_rgba(fr, fg_, fb, 0.12);
    cr.set_line_width(1.0);
    for k in 1..=3 {
        let k = k as f64;
        cr.move_to(w * k / 4.0, 0.0);
        cr.line_to(w * k / 4.0, h);
        cr.move_to(0.0, h * k / 4.0);
        cr.line_to(w, h * k / 4.0);
    }
    let _ = cr.stroke();
    if let Some(hist) = ed.vm().histogram.as_ref() {
        let max_v = hist.l.iter().copied().max().unwrap_or(1).max(1) as f64;
        cr.move_to(0.0, h);
        for (i, v) in hist.l.iter().enumerate() {
            cr.line_to(i as f64 / 63.0 * w, h - (*v as f64 / max_v).min(1.0) * h * 0.8);
        }
        cr.line_to(w, h);
        cr.close_path();
        cr.set_source_rgba(fr, fg_, fb, 0.15);
        let _ = cr.fill();
    }
    cr.set_source_rgba(fr, fg_, fb, 0.25);
    cr.move_to(0.0, h);
    cr.line_to(w, 0.0);
    let _ = cr.stroke();
    let pts = ed.params().curves.channel(ch).clone();
    let col = if ch == 0 { (fr, fg_, fb) } else { rgb(CHANNEL_RGB[ch - 1]) };
    let lut = curve_lut::sample_spline(&pts);
    cr.set_source_rgb(col.0, col.1, col.2);
    cr.set_line_width(2.5);
    for (i, v) in lut.iter().enumerate() {
        let (x, y) = (i as f64 / 255.0 * w, h - *v as f64 * h);
        if i == 0 {
            cr.move_to(x, y);
        } else {
            cr.line_to(x, y);
        }
    }
    let _ = cr.stroke();
    for p in &pts {
        let (x, y) = (p.x as f64 * w, h - p.y as f64 * h);
        cr.set_source_rgb(col.0, col.1, col.2);
        cr.arc(x, y, 6.0, 0.0, std::f64::consts::TAU);
        let _ = cr.fill();
        cr.set_source_rgb(surface.0, surface.1, surface.2);
        cr.arc(x, y, 3.0, 0.0, std::f64::consts::TAU);
        let _ = cr.fill();
    }
}
