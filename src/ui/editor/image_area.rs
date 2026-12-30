// SPDX-License-Identifier: GPL-3.0-only
//! The picture and everything drawn and done on it (ui/editor/ImageArea.kt): the live preview
//! (GtkGLArea, ui/preview.rs) with an overlay on top for the crop frame and its handles, mask
//! handles, heal spots, the removal brush, text and drawing layers (painted live with
//! media::overlay_paint), the lens-blur focus point and the white-balance eyedropper; pinch,
//! wheel and double-tap zoom with pan; the histogram; hints; and "hold to compare".

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use gtk::prelude::*;
use gtk::{cairo, glib};

use super::geom::{self, CropHandle, Mapping, dist, in_unit};
use super::{Change, Editor, HealMode, LayerMode, Tool};
use crate::i18n::{f, t};
use crate::media::overlay_paint;
use crate::model::overlay::{Kind, Overlay};
use crate::model::params::{CropRect, EditParams, Group, MaskType, Param};
use crate::render::geometry;
use crate::render::program::DrawOptions;

/// Finger distance before a press becomes a drag (Compose's touch slop).
const SLOP: f32 = 8.0;

#[derive(Default)]
struct Drag {
    start: (f32, f32),
    last: (f32, f32),
    started: bool,
    zooming: bool,
    crop_handle: Option<CropHandle>,
    index: i32,
    last_src: (f32, f32),
    stroke: Option<String>,
    last_step: (f32, f32),
}

pub struct Area {
    pub root: gtk::Overlay,
    draw: gtk::DrawingArea,
    hint: gtk::Label,
    hist: gtk::DrawingArea,
    spinner: adw::Spinner,
    busy: gtk::Box,
    busy_label: gtk::Label,
    hist_on: Cell<bool>,
}

impl Area {
    pub fn new(ed: &Editor) -> Area {
        let root = gtk::Overlay::new();
        root.set_child(Some(ed.preview().widget()));
        let draw = gtk::DrawingArea::new();
        draw.add_css_class("ed-overlay");
        draw.set_hexpand(true);
        draw.set_vexpand(true);
        root.add_overlay(&draw);

        let hist = gtk::DrawingArea::new();
        hist.add_css_class("ed-histogram");
        hist.set_content_width(136);
        hist.set_content_height(64);
        hist.set_halign(gtk::Align::Start);
        hist.set_valign(gtk::Align::Start);
        hist.set_margin_start(12);
        hist.set_margin_top(12);
        hist.set_can_target(false);
        hist.set_visible(false);
        root.add_overlay(&hist);

        let hint = gtk::Label::new(None);
        hint.add_css_class("ed-hint");
        hint.set_halign(gtk::Align::Center);
        hint.set_valign(gtk::Align::Start);
        hint.set_margin_top(8);
        hint.set_can_target(false);
        hint.set_visible(false);
        hint.set_wrap(true);
        hint.set_justify(gtk::Justification::Center);
        root.add_overlay(&hint);

        let spinner = adw::Spinner::new();
        spinner.set_size_request(32, 32);
        spinner.set_halign(gtk::Align::Center);
        spinner.set_valign(gtk::Align::Center);
        spinner.set_can_target(false);
        root.add_overlay(&spinner);

        let busy = gtk::Box::new(gtk::Orientation::Horizontal, 10);
        busy.add_css_class("ed-busy");
        busy.set_halign(gtk::Align::Center);
        busy.set_valign(gtk::Align::Center);
        busy.set_can_target(false);
        let bs = adw::Spinner::new();
        bs.set_size_request(20, 20);
        busy.append(&bs);
        let busy_label = gtk::Label::new(None);
        busy_label.set_wrap(true);
        busy.append(&busy_label);
        busy.set_visible(false);
        root.add_overlay(&busy);

        // Press and hold to see the original.
        let cmp = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        cmp.add_css_class("ed-compare");
        cmp.set_size_request(44, 44);
        cmp.set_halign(gtk::Align::End);
        cmp.set_valign(gtk::Align::End);
        cmp.set_margin_end(12);
        cmp.set_margin_bottom(12);
        cmp.set_tooltip_text(Some(t("Hold to compare with original")));
        cmp.update_property(&[gtk::accessible::Property::Label(t("Hold to compare with original"))]);
        let icon = gtk::Image::from_icon_name("lumenctrl-compare-symbolic");
        icon.set_hexpand(true);
        icon.set_halign(gtk::Align::Center);
        cmp.append(&icon);
        let press = gtk::GestureClick::new();
        let w = ed.downgrade();
        press.connect_pressed(move |_, _, _, _| {
            if let Some(ed) = w.upgrade() {
                ed.set_st(|s| s.show_before = true);
            }
        });
        for sig in [0, 1] {
            let w = ed.downgrade();
            let off = move || {
                if let Some(ed) = w.upgrade() {
                    if ed.st().show_before {
                        ed.set_st(|s| s.show_before = false);
                    }
                }
            };
            if sig == 0 {
                press.connect_released(move |_, _, _, _| off());
            } else {
                press.connect_stopped(move |_| off());
            }
        }
        cmp.add_controller(press);
        root.add_overlay(&cmp);

        let area = Area { root, draw: draw.clone(), hint, hist: hist.clone(), spinner, busy, busy_label, hist_on: Cell::new(false) };

        let w = ed.downgrade();
        draw.set_draw_func(move |a, cr, _, _| {
            if let Some(ed) = w.upgrade() {
                paint(&ed, a, cr);
            }
        });
        let w = ed.downgrade();
        hist.set_draw_func(move |_, cr, wd, ht| {
            if let Some(ed) = w.upgrade() {
                paint_histogram(&ed, cr, wd as f64, ht as f64);
            }
        });
        gestures(ed, &draw);
        area
    }

    /// Brings preview options, hints and overlays up to date with the editor state.
    pub fn update(&self, ed: &Editor) {
        let st = ed.st().clone();
        let vm = ed.vm();
        let p = vm.params();
        let crop_mode = st.tool == Tool::Crop;
        let ground = if adw::StyleManager::default().is_dark() { [0.0, 0.0, 0.0] } else { [0xF3 as f32 / 255.0, 0xF4 as f32 / 255.0, 0xF7 as f32 / 255.0] };
        let o = DrawOptions {
            before: st.show_before,
            ignore_crop: crop_mode,
            show_mask: if st.tool == Tool::Masks && st.show_mask_overlay { st.selected_mask } else { -1 },
            ground,
            viz_hdr: st.viz_hdr && st.tool == Tool::Edit,
            ..ed.preview().options()
        };
        ed.preview().set_options(o);
        if !zoomable(&st) {
            let (z, x, y) = ed.preview().zoom_pan();
            if z != 1.0 || x != 0.0 || y != 0.0 {
                ed.preview().set_zoom_pan(1.0, (0.0, 0.0));
            }
        }
        let show_hist = st.tool == Tool::Edit && (st.group == Group::Light || st.group == Group::Curve);
        if show_hist != self.hist_on.get() {
            self.hist_on.set(show_hist);
            if show_hist {
                let w = ed.downgrade();
                ed.preview().on_histogram(move |h| {
                    if let Some(ed) = w.upgrade() {
                        ed.0.vm.borrow_mut().histogram = Some(h);
                        ed.histogram_changed();
                    }
                });
                ed.preview().redraw();
            } else {
                ed.preview().clear_histogram();
            }
        }
        self.hist.set_visible(show_hist && vm.histogram.is_some());
        let sel_mask = usize::try_from(st.selected_mask).ok().and_then(|i| p.masks.get(i)).map(|m| m.kind);
        let hint = if st.pick_white_balance {
            Some(t("Tap something neutral gray"))
        } else if st.pick_focus {
            Some(t("Tap the point to keep sharp"))
        } else if st.tool == Tool::Heal && st.heal_mode == HealMode::Remove && st.remove_strokes.is_empty() {
            Some(t("Brush over what you want to remove"))
        } else if st.tool == Tool::Heal && st.heal_mode == HealMode::Spot && p.spots.is_empty() {
            Some(t("Tap a blemish to heal it"))
        } else if st.tool == Tool::Layers && st.layer_mode == LayerMode::Draw {
            Some(t("Draw on the photo with one finger"))
        } else if st.tool == Tool::Layers && !p.layers.iter().any(|l| l.kind == Kind::Text) {
            Some(t("Add text with the button below"))
        } else if st.tool == Tool::Masks && sel_mask == Some(MaskType::Luma) {
            Some(t("Tap to pick a brightness range"))
        } else if st.tool == Tool::Masks && sel_mask == Some(MaskType::Color) {
            Some(t("Tap to pick a colour"))
        } else if st.show_before {
            Some(t("Before · original"))
        } else {
            None
        };
        match hint {
            Some(h) => {
                self.hint.set_text(&h.to_uppercase());
                self.hint.set_visible(true);
            }
            None => self.hint.set_visible(false),
        }
        self.spinner.set_visible(vm.preview.is_none());
        match &vm.busy {
            Some(b) => {
                self.busy_label.set_text(b);
                self.busy.set_visible(true);
            }
            None => self.busy.set_visible(false),
        }
        drop(vm);
        self.draw.queue_draw();
    }

    pub fn histogram_changed(&self) {
        if self.hist_on.get() {
            // Called from inside the preview's render: change the layout on the next turn.
            let h = self.hist.clone();
            gtk::glib::idle_add_local_once(move || {
                h.set_visible(true);
                h.queue_draw();
            });
        }
    }
}

fn zoomable(st: &super::UiState) -> bool {
    st.tool == Tool::Edit || st.tool == Tool::Presets
}

/// The current screen <-> image mapping, or None before the picture is there.
fn mapping(ed: &Editor) -> Option<Mapping> {
    let (sw, sh) = ed.preview().source_size();
    if sw == 0 || sh == 0 {
        return None;
    }
    let ignore = ed.st().tool == Tool::Crop;
    let p = ed.params();
    Some(Mapping::new(ed.preview().image_rect(), &p, sw, sh, ignore))
}

fn frame_ratio(ed: &Editor, p: &EditParams) -> Option<f32> {
    let (sw, sh) = ed.preview().source_size();
    geom::lock_ratio(geom::aspect_ratio(&p.crop_aspect), geometry::frame_aspect(p, sw, sh))
}

/// The topmost text layer under `pos`, or None.
fn text_layer_at(p: &EditParams, m: &Mapping, pos: (f32, f32)) -> Option<String> {
    p.layers
        .iter()
        .rev()
        .find(|o| {
            o.kind == Kind::Text && {
                let (x0, y0, x1, y1) = overlay_paint::text_bounds(o, m.left as f64, m.top as f64, m.w as f64, m.h as f64);
                (pos.0 as f64) >= x0 && (pos.0 as f64) <= x1 && (pos.1 as f64) >= y0 && (pos.1 as f64) <= y1
            }
        })
        .map(|o| o.id.clone())
}

// ------------------------------------------------------------------------------------ gestures

/// Whether a drag that starts here is for the picture. At the left side of the screen it's "back", but not on a handle.
fn moves_something(ed: &Editor, pos: (f32, f32)) -> bool {
    let tool = ed.st().tool;
    if tool == Tool::Crop && mapping(ed).is_some_and(|m| geom::crop_handle_at(&m, &ed.params().crop, pos, 36.0).is_some()) {
        return true;
    }
    pos.0 >= 24.0 && (!zoomable(&ed.st()) || ed.preview().zoom_pan().0 > 1.0)
}

fn gestures(ed: &Editor, draw: &gtk::DrawingArea) {
    let w = ed.downgrade();
    super::keeps_page::keep(draw, move |x, y| w.upgrade().is_some_and(|ed| moves_something(&ed, (x, y))));
    let drag_state: Rc<RefCell<Drag>> = Rc::default();

    let click = gtk::GestureClick::new();
    {
        let (w, ds) = (ed.downgrade(), drag_state.clone());
        click.connect_released(move |_, n, x, y| {
            let Some(ed) = w.upgrade() else { return };
            if ds.borrow().started || ds.borrow().zooming {
                return;
            }
            if n == 1 {
                on_tap(&ed, (x as f32, y as f32));
            } else if n == 2 {
                on_double_tap(&ed, (x as f32, y as f32));
            }
        });
    }
    draw.add_controller(click);

    let drag = gtk::GestureDrag::new();
    {
        let ds = drag_state.clone();
        drag.connect_drag_begin(move |_, x, y| {
            let mut d = ds.borrow_mut();
            let zooming = d.zooming;
            *d = Drag { start: (x as f32, y as f32), last: (x as f32, y as f32), index: -1, zooming, ..Default::default() };
        });
    }
    {
        let (w, ds) = (ed.downgrade(), drag_state.clone());
        drag.connect_drag_update(move |_, dx, dy| {
            let Some(ed) = w.upgrade() else { return };
            let (start, started, zooming) = {
                let d = ds.borrow();
                (d.start, d.started, d.zooming)
            };
            if zooming {
                return;
            }
            let pos = (start.0 + dx as f32, start.1 + dy as f32);
            if !started {
                if dist(pos, start) < SLOP {
                    return;
                }
                ds.borrow_mut().started = true;
                on_drag_start(&ed, &ds, start);
            }
            let last = ds.borrow().last;
            ds.borrow_mut().last = pos;
            on_drag(&ed, &ds, pos, (pos.0 - last.0, pos.1 - last.1));
        });
    }
    {
        let (w, ds) = (ed.downgrade(), drag_state.clone());
        drag.connect_drag_end(move |_, _, _| {
            let Some(ed) = w.upgrade() else { return };
            if ds.borrow().started {
                on_drag_end(&ed, &ds);
            }
            // A click that follows is not a tap.
            let ds = ds.clone();
            glib::idle_add_local_once(move || ds.borrow_mut().started = false);
        });
    }
    draw.add_controller(drag);

    // Two-finger pinch zoom (Edit and Presets), zooming around the fingers and following them.
    let zoom = gtk::GestureZoom::new();
    let pinch: Rc<Cell<(f64, (f32, f32))>> = Rc::new(Cell::new((1.0, (0.0, 0.0))));
    {
        let (w, ds, pinch) = (ed.downgrade(), drag_state.clone(), pinch.clone());
        zoom.connect_begin(move |g, _| {
            let Some(ed) = w.upgrade() else { return };
            if !zoomable(&ed.st()) {
                return;
            }
            ds.borrow_mut().zooming = true;
            let c = g.bounding_box_center().map(|(x, y)| (x as f32, y as f32)).unwrap_or((0.0, 0.0));
            pinch.set((1.0, c));
        });
    }
    {
        let (w, pinch) = (ed.downgrade(), pinch.clone());
        zoom.connect_scale_changed(move |g, scale| {
            let Some(ed) = w.upgrade() else { return };
            if !zoomable(&ed.st()) {
                return;
            }
            let (last_scale, last_c) = pinch.get();
            let c = g.bounding_box_center().map(|(x, y)| (x as f32, y as f32)).unwrap_or(last_c);
            let factor = (scale / last_scale.max(1e-6)) as f32;
            pinch.set((scale, c));
            apply_zoom(&ed, factor, c, (c.0 - last_c.0, c.1 - last_c.1));
        });
    }
    {
        let ds = drag_state.clone();
        zoom.connect_end(move |_, _| {
            let ds = ds.clone();
            glib::idle_add_local_once(move || ds.borrow_mut().zooming = false);
        });
    }
    draw.add_controller(zoom);

    // Mouse wheel zoom around the pointer.
    let pointer = Rc::new(Cell::new((0f32, 0f32)));
    let motion = gtk::EventControllerMotion::new();
    let p2 = pointer.clone();
    motion.connect_motion(move |_, x, y| p2.set((x as f32, y as f32)));
    draw.add_controller(motion);
    let scroll = gtk::EventControllerScroll::new(gtk::EventControllerScrollFlags::VERTICAL);
    let w = ed.downgrade();
    scroll.connect_scroll(move |_, _, dy| {
        let Some(ed) = w.upgrade() else { return glib::Propagation::Proceed };
        if !zoomable(&ed.st()) {
            return glib::Propagation::Proceed;
        }
        apply_zoom(&ed, 1.15f32.powf(-dy as f32), pointer.get(), (0.0, 0.0));
        glib::Propagation::Stop
    });
    draw.add_controller(scroll);
}

fn apply_zoom(ed: &Editor, factor: f32, centroid: (f32, f32), pan_change: (f32, f32)) {
    let pv = ed.preview();
    let (z, px, py) = pv.zoom_pan();
    let view = (pv.widget().width() as f32, pv.widget().height() as f32);
    let (_, _, fw, fh) = pv.fit_rect();
    let (nz, np) = geom::zoom_pan(z, (px, py), factor, centroid, pan_change, view, (fw, fh));
    pv.set_zoom_pan(nz, np);
    ed.redraw_overlay();
}

fn on_double_tap(ed: &Editor, pos: (f32, f32)) {
    if !zoomable(&ed.st()) || ed.vm().preview.is_none() {
        return;
    }
    let pv = ed.preview();
    let (z, _, _) = pv.zoom_pan();
    if z > 1.01 {
        pv.set_zoom_pan(1.0, (0.0, 0.0));
    } else {
        let (w, h) = (pv.widget().width() as f32, pv.widget().height() as f32);
        pv.set_zoom_pan(2.5, ((w / 2.0 - pos.0) * 1.5, (h / 2.0 - pos.1) * 1.5));
    }
    ed.redraw_overlay();
}

fn on_tap(ed: &Editor, pos: (f32, f32)) {
    let Some(img) = ed.vm().preview.clone() else { return };
    let Some(m) = mapping(ed) else { return };
    let st = ed.st().clone();
    let p = ed.params();
    match st.tool {
        Tool::Edit if st.pick_white_balance || st.pick_focus => {
            let (u, v) = m.to_source(pos.0, pos.1);
            if !in_unit(u, v) {
                return;
            }
            if st.pick_white_balance {
                ed.set_st_quiet(|s| s.pick_white_balance = false);
                ed.pick_white_balance(u, v);
                ed.changed(Change::Full);
            } else {
                ed.set_st_quiet(|s| s.pick_focus = false);
                ed.edit(t("Blur focus"), |e| e.with(Param::BlurFocusX, u).with(Param::BlurFocusY, v));
            }
        }
        Tool::Masks => {
            let Some(i) = usize::try_from(st.selected_mask).ok().filter(|i| *i < p.masks.len()) else { return };
            let mask = &p.masks[i];
            let (u, v) = m.to_source(pos.0, pos.1);
            if !in_unit(u, v) {
                return;
            }
            let mut n = mask.clone();
            match mask.kind {
                MaskType::Luma => {
                    let l = geom::sample_luma(&img, u, v);
                    n.x1 = (l - 0.15).max(0.0);
                    n.x2 = (l + 0.15).min(1.0);
                }
                MaskType::Color => n.x1 = geom::sample_hue(&img, u, v),
                MaskType::Radial => {
                    n.x1 = u;
                    n.y1 = v;
                }
                MaskType::Linear | MaskType::Ai => return,
            }
            ed.edit(t("Mask"), |e| {
                let mut e = e.clone();
                e.masks[i] = n;
                e
            });
        }
        Tool::Heal if st.heal_mode == HealMode::Remove => {
            let (u, v) = m.to_source(pos.0, pos.1);
            if !in_unit(u, v) {
                return;
            }
            ed.set_st(|s| s.remove_strokes.push(vec![u, v]));
        }
        Tool::Heal => {
            let hit = p.spots.iter().position(|s| {
                let c = m.to_screen(s.tx, s.ty);
                dist(c, pos) < dist(m.to_screen(s.tx, s.ty + s.radius), c) + 12.0
            });
            if let Some(h) = hit {
                ed.set_st(|s| s.selected_spot = h as i32);
                return;
            }
            let (u, v) = m.to_source(pos.0, pos.1);
            if !in_unit(u, v) {
                return;
            }
            let n = p.spots.len() as i32;
            ed.set_st_quiet(|s| s.selected_spot = n);
            ed.add_spot(u, v, st.heal_radius);
        }
        Tool::Layers if st.layer_mode == LayerMode::Text => {
            let hit = text_layer_at(&p, &m, pos);
            ed.set_st(|s| s.selected_layer = hit);
        }
        _ => {}
    }
}

fn on_drag_start(ed: &Editor, ds: &Rc<RefCell<Drag>>, pos: (f32, f32)) {
    if ed.vm().preview.is_none() {
        return;
    }
    let Some(m) = mapping(ed) else { return };
    let st = ed.st().clone();
    let p = ed.params();
    if st.tool == Tool::Edit && (st.pick_white_balance || st.pick_focus) {
        return;
    }
    match st.tool {
        Tool::Crop => ds.borrow_mut().crop_handle = geom::crop_handle_at(&m, &p.crop, pos, 36.0),
        Tool::Masks => {
            let Some(mask) = usize::try_from(st.selected_mask).ok().and_then(|i| p.masks.get(i)) else { return };
            let handles = geom::mask_handles(mask, &m);
            let best = handles.iter().enumerate().map(|(i, h)| (i, dist(*h, pos))).min_by(|a, b| a.1.total_cmp(&b.1));
            let mut d = ds.borrow_mut();
            d.index = best.filter(|b| b.1 < 40.0).map(|b| b.0 as i32).unwrap_or(-1);
            d.last_src = m.to_source(pos.0, pos.1);
        }
        Tool::Heal if st.heal_mode == HealMode::Remove => {
            let (u, v) = m.to_source(pos.0, pos.1);
            ds.borrow_mut().last_step = pos;
            ed.set_st_quiet(|s| s.remove_strokes.push(vec![u, v]));
            ed.redraw_overlay();
        }
        Tool::Heal => {
            // Target handles as 2i, source handles as 2i+1.
            let (mut best, mut best_d) = (-1, 40.0);
            for (i, s) in p.spots.iter().enumerate() {
                let dt = dist(m.to_screen(s.tx, s.ty), pos);
                let dsrc = dist(m.to_screen(s.sx, s.sy), pos);
                if dt < best_d {
                    best_d = dt;
                    best = 2 * i as i32;
                }
                if dsrc < best_d {
                    best_d = dsrc;
                    best = 2 * i as i32 + 1;
                }
            }
            ds.borrow_mut().index = best;
            if best >= 0 {
                ed.set_st_quiet(|s| s.selected_spot = best / 2);
            }
        }
        Tool::Layers if st.layer_mode == LayerMode::Draw => {
            // One finger draws a stroke; it becomes a layer when the finger lifts.
            if p.layers.len() >= Overlay::MAX_LAYERS {
                ed.toast(&f("Up to {x} text and drawing layers per photo", &[("x", &Overlay::MAX_LAYERS)]));
                return;
            }
            let (u, v) = m.to_output(pos.0, pos.1);
            let id: String = crate::data::paths::uuid().chars().take(8).collect();
            {
                let mut d = ds.borrow_mut();
                d.stroke = Some(id.clone());
                d.last_step = pos;
            }
            let mut n = p.clone();
            n.layers.push(Overlay::new_stroke(id, st.draw_color, st.draw_width, vec![u, v]));
            ed.set_live_params(n, t("Draw"));
        }
        Tool::Layers => {
            let hit = text_layer_at(&p, &m, pos);
            ds.borrow_mut().index = if hit.is_some() { 0 } else { -1 };
            if hit.is_some() {
                ed.set_st_quiet(|s| s.selected_layer = hit);
            }
        }
        _ => {}
    }
}

fn on_drag(ed: &Editor, ds: &Rc<RefCell<Drag>>, pos: (f32, f32), delta: (f32, f32)) {
    let st = ed.st().clone();
    if zoomable(&st) && !(st.tool == Tool::Edit && (st.pick_white_balance || st.pick_focus)) {
        apply_zoom(ed, 1.0, pos, delta);
        return;
    }
    let Some(m) = mapping(ed) else { return };
    let p = ed.params();
    match st.tool {
        Tool::Crop => {
            let Some(h) = ds.borrow().crop_handle else { return };
            let fr = frame_ratio(ed, &p);
            let mut n = p.clone();
            n.crop = geom::drag_crop(p.crop, h, delta.0 / m.w, delta.1 / m.h, fr);
            ed.set_live_params(n, t("Crop"));
        }
        Tool::Masks => {
            let index = ds.borrow().index;
            if index < 0 {
                return;
            }
            let Some(i) = usize::try_from(st.selected_mask).ok().filter(|i| *i < p.masks.len()) else { return };
            let (u, v) = m.to_source(pos.0, pos.1);
            let last = ds.borrow().last_src;
            ds.borrow_mut().last_src = (u, v);
            let next = geom::drag_mask(&p.masks[i], index as usize, u, v, u - last.0, v - last.1, m.src_aspect);
            let mut n = p.clone();
            n.masks[i] = next;
            ed.set_live_params(n, t("Move mask"));
        }
        Tool::Heal if st.heal_mode == HealMode::Remove => {
            if dist(pos, ds.borrow().last_step) < 3.0 || st.remove_strokes.is_empty() {
                return;
            }
            ds.borrow_mut().last_step = pos;
            let (u, v) = m.to_source(pos.0, pos.1);
            ed.set_st_quiet(|s| {
                if let Some(last) = s.remove_strokes.last_mut() {
                    if last.len() < 4000 {
                        last.push(u);
                        last.push(v);
                    }
                }
            });
            ed.redraw_overlay();
        }
        Tool::Heal => {
            let index = ds.borrow().index;
            if index < 0 {
                return;
            }
            let i = (index / 2) as usize;
            let Some(s) = p.spots.get(i).copied() else { return };
            let (u, v) = m.to_source(pos.0, pos.1);
            let mut next = s;
            if index % 2 == 0 {
                next.tx = u;
                next.ty = v;
            } else {
                next.sx = u;
                next.sy = v;
            }
            let mut n = p.clone();
            n.spots[i] = next;
            ed.set_live_params(n, t("Move spot"));
        }
        Tool::Layers if st.layer_mode == LayerMode::Draw => {
            let Some(id) = ds.borrow().stroke.clone() else { return };
            if dist(pos, ds.borrow().last_step) < 2.0 {
                return;
            }
            ds.borrow_mut().last_step = pos;
            let (u, v) = m.to_output(pos.0, pos.1);
            let mut n = p.clone();
            for o in n.layers.iter_mut() {
                if o.id == id && o.points.len() < Overlay::MAX_POINTS * 2 {
                    o.points.push(u);
                    o.points.push(v);
                }
            }
            ed.set_live_params(n, t("Draw"));
        }
        Tool::Layers => {
            let Some(id) = st.selected_layer.clone() else { return };
            if ds.borrow().index < 0 {
                return;
            }
            let mut n = p.clone();
            for o in n.layers.iter_mut() {
                if o.id == id {
                    o.x = (o.x + delta.0 / m.w).clamp(0.0, 1.0);
                    o.y = (o.y + delta.1 / m.h).clamp(0.0, 1.0);
                }
            }
            ed.set_live_params(n, t("Move text"));
        }
        _ => {}
    }
}

fn on_drag_end(ed: &Editor, ds: &Rc<RefCell<Drag>>) {
    let st = ed.st().clone();
    let d = std::mem::take(&mut *ds.borrow_mut());
    match st.tool {
        Tool::Crop => ed.commit(),
        Tool::Masks if d.index >= 0 => ed.commit(),
        Tool::Heal if st.heal_mode == HealMode::Remove => ed.changed(Change::Full),
        Tool::Heal if d.index >= 0 => ed.commit(),
        Tool::Layers if st.layer_mode == LayerMode::Draw && d.stroke.is_some() => ed.commit(),
        Tool::Layers if d.index >= 0 => ed.commit(),
        _ => ed.changed(Change::Full),
    }
    ds.borrow_mut().started = true;
}

// ------------------------------------------------------------------------------------ drawing

type Rgb = (f64, f64, f64);

fn set(cr: &cairo::Context, c: Rgb, a: f64) {
    cr.set_source_rgba(c.0, c.1, c.2, a);
}

const WHITE: Rgb = (1.0, 1.0, 1.0);

fn handle(cr: &cairo::Context, p: (f32, f32), fill: Rgb) {
    let (x, y) = (p.0 as f64, p.1 as f64);
    cr.set_source_rgba(0.0, 0.0, 0.0, 0.5);
    cr.arc(x, y, 11.0, 0.0, std::f64::consts::TAU);
    let _ = cr.fill();
    set(cr, fill, 1.0);
    cr.arc(x, y, 8.0, 0.0, std::f64::consts::TAU);
    let _ = cr.fill();
    set(cr, WHITE, 1.0);
    cr.set_line_width(2.0);
    cr.arc(x, y, 8.0, 0.0, std::f64::consts::TAU);
    let _ = cr.stroke();
}

fn line(cr: &cairo::Context, a: (f32, f32), b: (f32, f32), width: f64) {
    cr.set_line_width(width);
    cr.move_to(a.0 as f64, a.1 as f64);
    cr.line_to(b.0 as f64, b.1 as f64);
    let _ = cr.stroke();
}

fn paint(ed: &Editor, area: &gtk::DrawingArea, cr: &cairo::Context) {
    let Some(m) = mapping(ed) else { return };
    let c = area.color();
    let accent: Rgb = (c.red() as f64, c.green() as f64, c.blue() as f64);
    let st = ed.st().clone();
    let p = ed.params();
    let crop_mode = st.tool == Tool::Crop;
    // Text and drawing layers sit on the finished picture (not while cropping or comparing).
    if !crop_mode && !st.show_before && !p.layers.is_empty() {
        overlay_paint::draw(cr, &p.layers, m.left as f64, m.top as f64, m.w as f64, m.h as f64);
    }
    if st.tool == Tool::Layers {
        if let Some(o) = p.layers.iter().find(|o| Some(&o.id) == st.selected_layer.as_ref() && o.kind == Kind::Text) {
            let (x0, y0, x1, y1) = overlay_paint::text_bounds(o, m.left as f64, m.top as f64, m.w as f64, m.h as f64);
            set(cr, accent, 1.0);
            cr.set_line_width(1.5);
            cr.set_dash(&[10.0, 8.0], 0.0);
            cr.rectangle(x0, y0, x1 - x0, y1 - y0);
            let _ = cr.stroke();
            cr.set_dash(&[], 0.0);
        }
    }
    match st.tool {
        Tool::Crop => draw_crop(cr, &m, &p.crop, accent),
        Tool::Masks => {
            let Some(mask) = usize::try_from(st.selected_mask).ok().and_then(|i| p.masks.get(i)) else { return };
            let hs = geom::mask_handles(mask, &m);
            set(cr, WHITE, 1.0);
            if mask.kind == MaskType::Linear {
                line(cr, hs[0], hs[1], 2.0);
            } else if mask.kind == MaskType::Radial {
                cr.set_line_width(2.0);
                for k in 0..=48 {
                    let ang = k as f32 / 48.0 * std::f32::consts::TAU;
                    let q = m.to_screen(mask.x1 + ang.cos() * mask.x2 / m.src_aspect, mask.y1 + ang.sin() * mask.y2);
                    if k == 0 {
                        cr.move_to(q.0 as f64, q.1 as f64);
                    } else {
                        cr.line_to(q.0 as f64, q.1 as f64);
                    }
                }
                let _ = cr.stroke();
            }
            for (i, h) in hs.iter().enumerate() {
                handle(cr, *h, if i == 0 { accent } else { WHITE });
            }
        }
        Tool::Heal if st.heal_mode == HealMode::Remove => {
            // What you've brushed over, in a see-through accent colour.
            set(cr, accent, 0.45);
            cr.set_line_cap(cairo::LineCap::Round);
            cr.set_line_join(cairo::LineJoin::Round);
            for s in &st.remove_strokes {
                if s.len() < 2 {
                    continue;
                }
                let first = m.to_screen(s[0], s[1]);
                let rad = dist(m.to_screen(s[0], s[1] + st.remove_radius), first) as f64;
                if s.len() == 2 {
                    cr.arc(first.0 as f64, first.1 as f64, rad, 0.0, std::f64::consts::TAU);
                    let _ = cr.fill();
                    continue;
                }
                cr.move_to(first.0 as f64, first.1 as f64);
                for q in s[2..].chunks_exact(2) {
                    let pt = m.to_screen(q[0], q[1]);
                    cr.line_to(pt.0 as f64, pt.1 as f64);
                }
                cr.set_line_width(rad * 2.0);
                let _ = cr.stroke();
            }
        }
        Tool::Heal => {
            for (i, s) in p.spots.iter().enumerate() {
                let tg = m.to_screen(s.tx, s.ty);
                let src = m.to_screen(s.sx, s.sy);
                let r = dist(m.to_screen(s.tx, s.ty + s.radius), tg) as f64;
                let sel = i as i32 == st.selected_spot;
                let (col, a) = if sel { (accent, 1.0) } else { (WHITE, 0.75) };
                set(cr, col, a * 0.6);
                line(cr, tg, src, 1.5);
                set(cr, col, a);
                cr.set_line_width(2.0);
                cr.arc(tg.0 as f64, tg.1 as f64, r, 0.0, std::f64::consts::TAU);
                let _ = cr.stroke();
                set(cr, WHITE, 0.7);
                cr.set_line_width(1.5);
                cr.set_dash(&[10.0, 8.0], 0.0);
                cr.arc(src.0 as f64, src.1 as f64, r, 0.0, std::f64::consts::TAU);
                let _ = cr.stroke();
                cr.set_dash(&[], 0.0);
            }
        }
        Tool::Edit if st.group == Group::Blur && (p.get(Param::BlurAmount) > 0.0 || st.pick_focus) => {
            let (fx, fy) = (p.get(Param::BlurFocusX), p.get(Param::BlurFocusY));
            let fp = m.to_screen(fx, fy);
            handle(cr, fp, accent);
            let r = dist(m.to_screen(fx, fy + p.get(Param::BlurFocusSize) * 0.6), fp) as f64;
            set(cr, WHITE, 0.7);
            cr.set_line_width(1.0);
            cr.set_dash(&[12.0, 10.0], 0.0);
            if p.get(Param::BlurMode) > 0.5 {
                let wd = area.width() as f64;
                for o in [-r, r] {
                    cr.move_to(0.0, fp.1 as f64 + o);
                    cr.line_to(wd, fp.1 as f64 + o);
                    let _ = cr.stroke();
                }
            } else {
                cr.arc(fp.0 as f64, fp.1 as f64, r, 0.0, std::f64::consts::TAU);
                let _ = cr.stroke();
            }
            cr.set_dash(&[], 0.0);
        }
        _ => {}
    }
}

/// The crop frame: shade outside, thirds, a white border and accent corners.
fn draw_crop(cr: &cairo::Context, m: &Mapping, c: &CropRect, accent: Rgb) {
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
    set(cr, accent, 1.0);
    cr.set_line_width(4.0);
    for (p, d) in [(tl, (1.0, 1.0)), ((br.0, tl.1), (-1.0, 1.0)), ((tl.0, br.1), (1.0, -1.0)), (br, (-1.0, -1.0))] {
        cr.move_to(p.0, p.1);
        cr.line_to(p.0 + d.0 * len, p.1);
        cr.move_to(p.0, p.1);
        cr.line_to(p.0, p.1 + d.1 * len);
    }
    let _ = cr.stroke();
}

fn paint_histogram(ed: &Editor, cr: &cairo::Context, w: f64, h: f64) {
    let Some(hist) = ed.vm().histogram.clone() else { return };
    let (w, h) = (w - 12.0, h - 12.0);
    cr.translate(6.0, 6.0);
    let max_v = (0..64).map(|i| hist.r[i].max(hist.g[i]).max(hist.b[i])).max().unwrap_or(1).max(1) as f64;
    for (bins, col) in [(&hist.r, (1.0, 0.302, 0.302)), (&hist.g, (0.302, 1.0, 0.416)), (&hist.b, (0.302, 0.486, 1.0))] {
        cr.move_to(0.0, h);
        for (i, v) in bins.iter().enumerate() {
            cr.line_to(i as f64 / 63.0 * w, h - (*v as f64 / max_v).min(1.0) * h);
        }
        cr.line_to(w, h);
        cr.close_path();
        cr.set_source_rgba(col.0, col.1, col.2, 0x88 as f64 / 255.0);
        let _ = cr.fill();
    }
}
