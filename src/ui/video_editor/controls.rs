// SPDX-License-Identifier: GPL-3.0-only
//! The small Ctrl controls the video editor's panels are made of (ui/ctrl/CtrlComponents.kt):
//! LabeledSlider / CtrlSlider (label + mono value over a track filled from its origin; drag, tap,
//! double-click the label to reset), CtrlChip, MonoLabel, the panel header, plus a tap-or-drag
//! gesture helper that tells a tap from a drag the way Compose's gesture detectors do.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use gtk::prelude::*;
use gtk::{gdk, glib};

/// Colors of the Ctrl palette for custom drawing: the accent, the text and the track.
pub struct Palette {
    pub accent: gdk::RGBA,
    pub text: gdk::RGBA,
    pub track: gdk::RGBA,
}

/// The palette as the widget sees it: `.vid-accent` widgets carry the accent as their `color`.
pub fn palette(w: &impl IsA<gtk::Widget>) -> Palette {
    let accent = w.as_ref().color();
    let dark = adw::StyleManager::default().is_dark();
    let text = if dark { gdk::RGBA::new(0.953, 0.957, 0.969, 1.0) } else { gdk::RGBA::new(0.067, 0.071, 0.086, 1.0) };
    let track = gdk::RGBA::new(text.red(), text.green(), text.blue(), 0.14);
    Palette { accent, text, track }
}

pub fn set_color(cr: &gtk::cairo::Context, c: &gdk::RGBA) {
    cr.set_source_rgba(c.red() as f64, c.green() as f64, c.blue() as f64, c.alpha() as f64);
}

pub fn rounded_rect(cr: &gtk::cairo::Context, x: f64, y: f64, w: f64, h: f64, r: f64) {
    let r = r.min(w / 2.0).min(h / 2.0).max(0.0);
    cr.new_sub_path();
    cr.arc(x + w - r, y + r, r, -std::f64::consts::FRAC_PI_2, 0.0);
    cr.arc(x + w - r, y + h - r, r, 0.0, std::f64::consts::FRAC_PI_2);
    cr.arc(x + r, y + h - r, r, std::f64::consts::FRAC_PI_2, std::f64::consts::PI);
    cr.arc(x + r, y + r, r, std::f64::consts::PI, 1.5 * std::f64::consts::PI);
    cr.close_path();
}

/// MonoLabel: small, upper-case, muted; one line.
pub fn mono(text: &str) -> gtk::Label {
    let l = gtk::Label::new(Some(&text.to_uppercase()));
    l.add_css_class("vid-mono");
    l.set_xalign(0.0);
    l
}

/// A MonoLabel for longer hints: wraps at word boundaries and takes the row's width.
pub fn mono_wrap(text: &str) -> gtk::Label {
    let l = mono(text);
    l.set_wrap(true);
    l.set_wrap_mode(gtk::pango::WrapMode::WordChar);
    l.set_natural_wrap_mode(gtk::NaturalWrapMode::Word);
    l.set_hexpand(true);
    l
}

pub fn set_mono(l: &gtk::Label, text: &str) {
    l.set_text(&text.to_uppercase());
}

/// PanelHeader: a mono label left and an optional one right.
pub fn panel_header(left: &str, right: Option<&str>) -> gtk::Box {
    let b = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    b.set_margin_start(24);
    b.set_margin_end(24);
    b.set_margin_top(10);
    b.set_margin_bottom(4);
    let l = mono(left);
    l.set_hexpand(true);
    b.append(&l);
    if let Some(r) = right {
        b.append(&mono(r));
    }
    b
}

/// CtrlChip: a 36 px pill, accent-filled when selected, with an optional icon or color swatch.
pub fn chip(text: &str, selected: bool, icon: Option<&str>, swatch: Option<u32>, on: impl Fn() + 'static) -> gtk::Button {
    let b = gtk::Button::new();
    b.add_css_class("chip");
    b.add_css_class("vid-chip");
    if selected {
        b.add_css_class("vid-chip-on");
    }
    let row = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    if let Some(rgb) = swatch {
        let dot = gtk::DrawingArea::new();
        dot.set_content_width(10);
        dot.set_content_height(10);
        dot.set_valign(gtk::Align::Center);
        dot.set_draw_func(move |_, cr, w, h| {
            cr.set_source_rgb(((rgb >> 16) & 0xFF) as f64 / 255.0, ((rgb >> 8) & 0xFF) as f64 / 255.0, (rgb & 0xFF) as f64 / 255.0);
            cr.arc(w as f64 / 2.0, h as f64 / 2.0, w.min(h) as f64 / 2.0, 0.0, std::f64::consts::TAU);
            let _ = cr.fill();
        });
        row.append(&dot);
    }
    if let Some(i) = icon {
        row.append(&gtk::Image::from_icon_name(i));
    }
    let l = gtk::Label::new(Some(text));
    row.append(&l);
    b.set_child(Some(&row));
    b.connect_clicked(move |_| on());
    b
}

/// Changes a chip's text (the "•" marker of a changed group).
pub fn set_chip_text(b: &gtk::Button, text: &str) {
    if let Some(row) = b.child().and_downcast::<gtk::Box>() {
        if let Some(l) = row.last_child().and_downcast::<gtk::Label>() {
            l.set_text(text);
        }
    }
}

/// A row of chips that wraps (FlowRow).
pub fn flow() -> adw::WrapBox {
    let w = adw::WrapBox::new();
    w.set_child_spacing(8);
    w.set_line_spacing(8);
    w
}

/// A horizontally scrolling row (LazyRow).
pub fn hscroll(child: &impl IsA<gtk::Widget>) -> gtk::ScrolledWindow {
    gtk::ScrolledWindow::builder()
        .child(child)
        .vscrollbar_policy(gtk::PolicyType::Never)
        .hscrollbar_policy(gtk::PolicyType::External)
        .propagate_natural_height(true)
        .build()
}

/// CtrlButton: bordered, ghost (flat) or accent, with an optional icon.
pub fn button(text: &str, icon: Option<&str>, style: &str, on: impl Fn() + 'static) -> gtk::Button {
    let b = match icon {
        Some(i) => gtk::Button::builder().child(&adw::ButtonContent::builder().can_shrink(true).label(text).icon_name(i).build()).build(),
        None => gtk::Button::with_label(text),
    };
    match style {
        "accent" => b.add_css_class("suggested-action"),
        "ghost" => b.add_css_class("flat"),
        _ => {}
    }
    b.add_css_class("vid-button");
    b.connect_clicked(move |_| on());
    b
}

/// What a tap-or-drag surface reports.
pub enum Touch {
    /// A press and release without moving (x, y).
    Tap(f64, f64),
    /// Two quick taps (x, y).
    DoubleTap(f64, f64),
    /// A drag started at (x, y) (after moving past the slop).
    Start(f64, f64),
    /// The drag moved: current (x, y) and the change since the last report (dx, dy).
    Move(f64, f64, f64, f64),
    /// The drag ended or was cancelled.
    End,
}

/// Tap / double tap / drag on a widget, like Compose's detectTapGestures + detectDragGestures:
/// a drag only starts after the finger moved past a small slop, so a tap never moves anything.
/// With `double` false, taps are reported at once (no wait for a second tap).
pub fn touch(w: &impl IsA<gtk::Widget>, double: bool, on: impl Fn(Touch) + 'static) {
    const SLOP: f64 = 6.0;
    let on = Rc::new(on);
    let g = gtk::GestureDrag::new();
    g.set_button(0);
    let start = Rc::new(Cell::new((0.0, 0.0)));
    let last = Rc::new(Cell::new((0.0, 0.0)));
    let dragging = Rc::new(Cell::new(false));
    let pending_tap: Rc<RefCell<Option<glib::SourceId>>> = Rc::default();
    {
        let (start, dragging) = (start.clone(), dragging.clone());
        g.connect_drag_begin(move |_, x, y| {
            start.set((x, y));
            dragging.set(false);
        });
    }
    {
        let (start, last, dragging, on) = (start.clone(), last.clone(), dragging.clone(), on.clone());
        g.connect_drag_update(move |g, ox, oy| {
            let (sx, sy) = start.get();
            if !dragging.get() {
                if ox.hypot(oy) < SLOP {
                    return;
                }
                dragging.set(true);
                g.set_state(gtk::EventSequenceState::Claimed);
                on(Touch::Start(sx, sy));
                last.set((0.0, 0.0));
            }
            let (lx, ly) = last.get();
            last.set((ox, oy));
            on(Touch::Move(sx + ox, sy + oy, ox - lx, oy - ly));
        });
    }
    {
        let on = on.clone();
        let dragging = dragging.clone();
        g.connect_drag_end(move |_, _, _| {
            if dragging.replace(false) {
                on(Touch::End);
                return;
            }
            let (x, y) = start.get();
            if !double {
                on(Touch::Tap(x, y));
                return;
            }
            if let Some(id) = pending_tap.borrow_mut().take() {
                id.remove();
                on(Touch::DoubleTap(x, y));
                return;
            }
            let on = on.clone();
            let slot = pending_tap.clone();
            let id = glib::timeout_add_local_once(std::time::Duration::from_millis(280), move || {
                slot.borrow_mut().take();
                on(Touch::Tap(x, y));
            });
            pending_tap.borrow_mut().replace(id);
        });
    }
    {
        let on = on.clone();
        g.connect_cancel(move |_, _| {
            if dragging.replace(false) {
                on(Touch::End);
            }
        });
    }
    w.as_ref().add_controller(g);
}

/// What a [`slider`] shows and does.
pub struct SliderSpec {
    pub label: String,
    pub min: f32,
    pub max: f32,
    /// Where the accent fill starts (0 for signed sliders, else the default).
    pub origin: f32,
    /// A hue gradient track instead of the fill (Hue sliders).
    pub hue: bool,
    pub value: Box<dyn Fn() -> f32>,
    pub text: Box<dyn Fn(f32) -> String>,
    pub changed: Box<dyn Fn(f32) -> bool>,
    pub on_change: Box<dyn Fn(f32)>,
    pub on_done: Box<dyn Fn()>,
    pub on_reset: Box<dyn Fn()>,
}

/// LabeledSlider. Returns the widget and an updater that re-reads the value (call after any change).
pub fn slider(spec: SliderSpec) -> (gtk::Box, Rc<dyn Fn()>) {
    let spec = Rc::new(spec);
    let root = gtk::Box::new(gtk::Orientation::Vertical, 0);
    root.set_margin_start(4);
    root.set_margin_end(4);
    let head = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    head.set_margin_top(6);
    let name = gtk::Label::new(Some(&spec.label));
    name.set_xalign(0.0);
    name.set_hexpand(true);
    name.add_css_class("vid-slider-label");
    let val = gtk::Label::new(None);
    val.add_css_class("vid-value");
    head.append(&name);
    head.append(&val);
    root.append(&head);
    // Double-click the label row to reset (Android: double-tap).
    let dbl = gtk::GestureClick::new();
    {
        let spec = spec.clone();
        dbl.connect_pressed(move |_, n, _, _| {
            if n == 2 {
                (spec.on_reset)();
            }
        });
    }
    head.add_controller(dbl);

    let area = gtk::DrawingArea::new();
    area.set_content_height(36);
    area.set_hexpand(true);
    area.add_css_class("vid-accent");
    let current = Rc::new(Cell::new((spec.value)()));
    {
        let (spec, current) = (spec.clone(), current.clone());
        area.set_draw_func(move |a, cr, w, h| {
            let pal = palette(a);
            let pad = 3.0;
            let tw = w as f64 - 2.0 * pad;
            let th = 6.0;
            let y = (h as f64 - th) / 2.0;
            let span = (spec.max - spec.min).max(1e-6);
            let frac = |v: f32| (((v - spec.min) / span).clamp(0.0, 1.0)) as f64;
            if spec.hue {
                let grad = gtk::cairo::LinearGradient::new(pad, 0.0, pad + tw, 0.0);
                for (i, c) in [0xFF4D4D, 0xFFD84D, 0x5CFF6A, 0x4DE1FF, 0x5C6BFF, 0xE14DFF, 0xFF4D4D].iter().enumerate() {
                    grad.add_color_stop_rgb(i as f64 / 6.0, ((c >> 16) & 0xFF) as f64 / 255.0, ((c >> 8) & 0xFF) as f64 / 255.0, (c & 0xFF) as f64 / 255.0);
                }
                rounded_rect(cr, pad, y, tw, th, th / 2.0);
                let _ = cr.set_source(&grad);
                let _ = cr.fill();
            } else {
                rounded_rect(cr, pad, y, tw, th, th / 2.0);
                set_color(cr, &pal.track);
                let _ = cr.fill();
                let a0 = pad + tw * frac(spec.origin);
                let b0 = pad + tw * frac(current.get());
                if (b0 - a0).abs() > 0.5 {
                    rounded_rect(cr, a0.min(b0), y, (b0 - a0).abs(), th, th / 2.0);
                    set_color(cr, &pal.accent);
                    let _ = cr.fill();
                }
            }
            let (kw, kh) = (4.0, 22.0);
            let kx = pad + tw * frac(current.get()) - kw / 2.0;
            rounded_rect(cr, kx, (h as f64 - kh) / 2.0, kw, kh, 2.0);
            set_color(cr, &pal.text);
            let _ = cr.fill();
        });
    }
    let at = {
        let (spec, area) = (spec.clone(), area.clone());
        move |x: f64| {
            let pad = 3.0;
            let w = (area.width() as f64 - 2.0 * pad).max(1.0);
            spec.min + (((x - pad) / w).clamp(0.0, 1.0) as f32) * (spec.max - spec.min)
        }
    };
    // Tap: jump there; horizontal drag: follow; release: one history step (CtrlSlider's
    // detectTapGestures + detectHorizontalDragGestures). A vertical swipe is left to the panel's
    // scrolling, so scrolling through the sliders never moves one.
    let g = gtk::GestureDrag::new();
    let state = Rc::new(Cell::new(0u8)); // 0 = undecided, 1 = dragging, 2 = scrolling
    {
        let state = state.clone();
        g.connect_drag_begin(move |_, _, _| state.set(0));
    }
    {
        let (spec, at, state) = (spec.clone(), at.clone(), state.clone());
        g.connect_drag_update(move |g, ox, oy| {
            if state.get() == 0 && ox.hypot(oy) >= 6.0 {
                if ox.abs() >= oy.abs() {
                    state.set(1);
                    g.set_state(gtk::EventSequenceState::Claimed);
                } else {
                    state.set(2);
                    g.set_state(gtk::EventSequenceState::Denied);
                }
            }
            if state.get() == 1 {
                if let Some((sx, _)) = g.start_point() {
                    (spec.on_change)(at(sx + ox));
                }
            }
        });
    }
    {
        let (spec, at, state) = (spec.clone(), at.clone(), state.clone());
        g.connect_drag_end(move |g, _, _| match state.replace(0) {
            0 => {
                if let Some((sx, _)) = g.start_point() {
                    (spec.on_change)(at(sx));
                }
                (spec.on_done)();
            }
            1 => (spec.on_done)(),
            _ => {}
        });
    }
    {
        let spec = spec.clone();
        g.connect_cancel(move |_, _| {
            if state.replace(0) == 1 {
                (spec.on_done)();
            }
        });
    }
    area.add_controller(g);
    root.append(&area);

    let update: Rc<dyn Fn()> = {
        let (spec, area, val, current) = (spec.clone(), area.clone(), val.clone(), current.clone());
        Rc::new(move || {
            let v = (spec.value)();
            current.set(v);
            val.set_text(&(spec.text)(v));
            if (spec.changed)(v) {
                val.add_css_class("vid-value-changed");
            } else {
                val.remove_css_class("vid-value-changed");
            }
            area.queue_draw();
        })
    };
    update();
    (root, update)
}
