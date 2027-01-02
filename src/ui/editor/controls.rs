// SPDX-License-Identifier: GPL-3.0-only
//! The editor's small building blocks (ui/ctrl/CtrlComponents.kt as the editor uses them): the
//! labelled slider with its value and double-tap reset, pill chips with an icon or a colour dot,
//! mono section labels, panel headers, colour swatches and the text dialog (ui/Ui.kt TextDialog).

use std::cell::Cell;
use std::rc::Rc;
use std::time::Duration;

use adw::prelude::*;
use gtk::glib;

use crate::i18n::t;

/// A panel's scrolling column with the editor's side padding.
pub fn column() -> gtk::Box {
    let b = gtk::Box::new(gtk::Orientation::Vertical, 0);
    b.set_margin_start(20);
    b.set_margin_end(20);
    b.set_margin_bottom(12);
    b
}

pub fn scroller(child: &impl IsA<gtk::Widget>) -> gtk::ScrolledWindow {
    gtk::ScrolledWindow::builder().hscrollbar_policy(gtk::PolicyType::Never).vexpand(true).child(child).build()
}

/// A horizontally scrolling row of chips (Compose LazyRow).
pub fn chip_scroller(row: &gtk::Box) -> gtk::ScrolledWindow {
    gtk::ScrolledWindow::builder().child(row).vscrollbar_policy(gtk::PolicyType::Never).hscrollbar_policy(gtk::PolicyType::External).propagate_natural_height(true).build()
}

pub fn hbox(spacing: i32) -> gtk::Box {
    gtk::Box::new(gtk::Orientation::Horizontal, spacing)
}

pub fn vbox(spacing: i32) -> gtk::Box {
    gtk::Box::new(gtk::Orientation::Vertical, spacing)
}

/// MonoLabel: upper-case mono caption, muted unless `accent`.
pub fn mono(text: &str, accent: bool) -> gtk::Label {
    let l = gtk::Label::new(Some(&text.to_uppercase()));
    l.add_css_class("ed-mono");
    if accent {
        l.add_css_class("ed-accent-text");
    }
    l.set_xalign(0.0);
    l.set_wrap(true);
    l.set_wrap_mode(gtk::pango::WrapMode::WordChar);
    l
}

/// A section label inside a panel (padding as in Panels.kt paramSections).
pub fn section(text: &str) -> gtk::Label {
    let l = mono(text, false);
    l.set_margin_start(4);
    l.set_margin_top(12);
    l.set_margin_bottom(2);
    l
}

/// PanelHeader: a label left and a count right.
pub fn panel_header(left: &str, right: Option<&str>, right_accent: bool) -> gtk::Box {
    let b = hbox(0);
    b.set_margin_start(24);
    b.set_margin_end(24);
    b.set_margin_top(10);
    b.set_margin_bottom(4);
    let l = mono(left, false);
    l.set_hexpand(true);
    b.append(&l);
    if let Some(r) = right {
        b.append(&mono(r, right_accent));
    }
    b
}

/// Body text in the muted colour.
pub fn muted(text: &str) -> gtk::Label {
    let l = gtk::Label::new(Some(text));
    l.add_css_class("dim-label");
    l.set_wrap(true);
    l.set_xalign(0.0);
    l
}

/// CtrlChip: a 36 px pill; selected = accent fill. `swatch` is a 0xRRGGBB dot before the text.
pub fn chip(text: &str, selected: bool, icon: Option<&str>, swatch: Option<u32>, on: impl Fn() + 'static) -> gtk::Button {
    let b = gtk::Button::new();
    b.add_css_class("chip");
    b.add_css_class("ed-chip");
    if selected {
        b.add_css_class("on");
    }
    let c = hbox(6);
    if let Some(rgb) = swatch {
        let dot = gtk::DrawingArea::new();
        dot.set_content_width(10);
        dot.set_content_height(10);
        dot.set_valign(gtk::Align::Center);
        dot.set_margin_end(2);
        dot.set_draw_func(move |_, cr, w, h| {
            cr.set_source_rgb(((rgb >> 16) & 255) as f64 / 255.0, ((rgb >> 8) & 255) as f64 / 255.0, (rgb & 255) as f64 / 255.0);
            cr.arc(w as f64 / 2.0, h as f64 / 2.0, w.min(h) as f64 / 2.0, 0.0, std::f64::consts::TAU);
            let _ = cr.fill();
        });
        c.append(&dot);
    }
    if let Some(i) = icon {
        let img = gtk::Image::from_icon_name(i);
        img.set_pixel_size(16);
        c.append(&img);
    }
    c.append(&gtk::Label::new(Some(text)));
    b.set_child(Some(&c));
    b.connect_clicked(move |_| on());
    b
}

/// CtrlButton: `accent` = the primary style, `ghost` = flat; otherwise bordered.
pub fn button(text: &str, icon: Option<&str>, accent: bool, ghost: bool, on: impl Fn() + 'static) -> gtk::Button {
    let b = match icon {
        Some(i) => gtk::Button::builder().child(&adw::ButtonContent::builder().can_shrink(true).label(text).icon_name(i).build()).build(),
        None => gtk::Button::with_label(text),
    };
    b.add_css_class("ed-button");
    if accent {
        b.add_css_class("suggested-action");
    } else if ghost {
        b.add_css_class("flat");
    }
    b.connect_clicked(move |_| on());
    b
}

/// A row of buttons or chips that goes on in the next line when the text is large (it was wider than the screen).
pub fn wrap_row(gap: i32) -> adw::WrapBox {
    adw::WrapBox::builder().child_spacing(gap).line_spacing(gap).build()
}

/// A labelled slider (LabeledSlider + CtrlSlider). `on_change` runs while dragging, `on_done`
/// when the finger lifts (or shortly after a keyboard / wheel change), `on_reset` on a
/// double-tap of the label row.
#[derive(Clone)]
pub struct Slider {
    pub root: gtk::Box,
    scale: gtk::Scale,
    value: gtk::Label,
    quiet: Rc<Cell<bool>>,
    fmt: Rc<dyn Fn(f32) -> String>,
}

pub struct SliderSpec {
    pub label: String,
    pub min: f32,
    pub max: f32,
    pub value: f32,
    pub changed: bool,
    pub hue: bool,
}

impl Slider {
    pub fn new(spec: SliderSpec, fmt: impl Fn(f32) -> String + 'static, on_change: impl Fn(f32) + 'static, on_done: impl Fn() + 'static, on_reset: impl Fn() + 'static) -> Slider {
        let root = vbox(0);
        root.set_margin_start(4);
        root.set_margin_end(4);
        let row = hbox(8);
        row.set_margin_top(6);
        let name = gtk::Label::new(Some(&spec.label));
        name.add_css_class("ed-slider-label");
        name.set_hexpand(true);
        name.set_xalign(0.0);
        name.set_ellipsize(gtk::pango::EllipsizeMode::End);
        let value = gtk::Label::new(None);
        value.add_css_class("ed-value");
        row.append(&name);
        row.append(&value);
        root.append(&row);
        let step = ((spec.max - spec.min) / 200.0) as f64;
        let scale = gtk::Scale::with_range(gtk::Orientation::Horizontal, spec.min as f64, spec.max as f64, step);
        scale.set_draw_value(false);
        scale.add_css_class("ed-scale");
        crate::ui::slider::stays(&scale);
        if spec.hue {
            scale.add_css_class("hue");
        }
        scale.set_has_origin(spec.min >= 0.0 && !spec.hue);
        root.append(&scale);
        let fmt: Rc<dyn Fn(f32) -> String> = Rc::new(fmt);
        let s = Slider { root, scale: scale.clone(), value, quiet: Rc::new(Cell::new(false)), fmt };
        s.set(spec.value, spec.changed);

        let on_done: Rc<dyn Fn()> = Rc::new(on_done);
        let pressed = Rc::new(Cell::new(false));
        let pending: Rc<Cell<Option<glib::SourceId>>> = Rc::default();
        // Raw events in the capture phase see the release even though the range claims the drag.
        let legacy = gtk::EventControllerLegacy::new();
        legacy.set_propagation_phase(gtk::PropagationPhase::Capture);
        {
            let (pressed, on_done) = (pressed.clone(), on_done.clone());
            legacy.connect_event(move |_, ev| {
                use gtk::gdk::EventType as E;
                match ev.event_type() {
                    E::ButtonPress | E::TouchBegin => pressed.set(true),
                    E::ButtonRelease | E::TouchEnd | E::TouchCancel => {
                        if pressed.replace(false) {
                            let d = on_done.clone();
                            // After the range has applied the last motion.
                            glib::idle_add_local_once(move || d());
                        }
                    }
                    _ => {}
                }
                glib::Propagation::Proceed
            });
        }
        scale.add_controller(legacy);
        {
            let me = s.clone();
            scale.connect_value_changed(move |sc| {
                if me.quiet.get() {
                    return;
                }
                let v = sc.value() as f32;
                me.value.set_text(&(me.fmt)(v));
                on_change(v);
                if !pressed.get() {
                    // Keyboard or wheel: one history step once it settles.
                    if let Some(id) = pending.take() {
                        id.remove();
                    }
                    let (d, p) = (on_done.clone(), pending.clone());
                    pending.set(Some(glib::timeout_add_local_once(Duration::from_millis(450), move || {
                        p.set(None);
                        d()
                    })));
                }
            });
        }
        let dbl = gtk::GestureClick::new();
        dbl.connect_pressed(move |_, n, _, _| {
            if n == 2 {
                on_reset();
            }
        });
        row.add_controller(dbl);
        s
    }

    /// Shows `v` without calling back.
    pub fn set(&self, v: f32, changed: bool) {
        self.quiet.set(true);
        if (self.scale.value() as f32 - v).abs() > f32::EPSILON {
            self.scale.set_value(v as f64);
        }
        self.quiet.set(false);
        self.value.set_text(&(self.fmt)(v));
        if changed {
            self.value.add_css_class("ed-accent-text");
        } else {
            self.value.remove_css_class("ed-accent-text");
        }
    }
}

/// A row of colour dots; the chosen one has an accent ring (LayersPanel.kt Swatches).
pub fn swatches(selected: u32, on_pick: impl Fn(u32) + 'static) -> gtk::ScrolledWindow {
    let row = hbox(10);
    row.set_margin_top(8);
    let on_pick = Rc::new(on_pick);
    for col in crate::model::overlay::Overlay::COLORS {
        let b = gtk::Button::new();
        b.add_css_class("ed-swatch");
        if col == selected {
            b.add_css_class("on");
        }
        b.set_tooltip_text(Some(&crate::i18n::f("Colour {x}", &[("x", &format!("#{:06X}", col & 0xFFFFFF))])));
        let dot = gtk::DrawingArea::new();
        dot.set_content_width(24);
        dot.set_content_height(24);
        dot.set_draw_func(move |_, cr, w, h| {
            cr.set_source_rgb(((col >> 16) & 255) as f64 / 255.0, ((col >> 8) & 255) as f64 / 255.0, (col & 255) as f64 / 255.0);
            cr.arc(w as f64 / 2.0, h as f64 / 2.0, w.min(h) as f64 / 2.0, 0.0, std::f64::consts::TAU);
            let _ = cr.fill();
        });
        b.set_child(Some(&dot));
        let p = on_pick.clone();
        b.connect_clicked(move |_| p(col));
        row.append(&b);
    }
    chip_scroller(&row)
}

/// TextDialog (ui/Ui.kt): a title, one text field and a confirm button. `max_len` caps the text.
pub fn text_dialog(parent: &impl IsA<gtk::Widget>, title: &str, initial: &str, confirm: &str, placeholder: Option<&str>, max_len: Option<usize>, on: impl Fn(String) + 'static) {
    let d = adw::AlertDialog::new(Some(title), None);
    let entry = gtk::Entry::builder().text(initial).activates_default(true).build();
    entry.update_property(&[gtk::accessible::Property::Label(title)]);
    if let Some(p) = placeholder {
        entry.set_placeholder_text(Some(p));
        crate::ui::hint::fits(&entry);
    }
    if let Some(m) = max_len {
        entry.set_max_length(m as i32);
    }
    d.set_extra_child(Some(&entry));
    d.add_responses(&[("cancel", t("Cancel")), ("ok", confirm)]);
    d.set_response_appearance("ok", adw::ResponseAppearance::Suggested);
    d.set_default_response(Some("ok"));
    d.set_close_response("cancel");
    let e = entry.clone();
    d.connect_response(None, move |_, r| {
        if r == "ok" {
            on(e.text().to_string());
        }
    });
    d.present(Some(parent));
    entry.grab_focus();
}

/// A thin progress bar (LinearProgressIndicator).
pub fn progress() -> gtk::ProgressBar {
    let p = gtk::ProgressBar::new();
    p.set_hexpand(true);
    p.set_valign(gtk::Align::Center);
    p.add_css_class("ed-progress");
    p
}
