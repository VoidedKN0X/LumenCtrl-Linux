// SPDX-License-Identifier: GPL-3.0-only
//! Masks (Panels.kt MasksPanel): add linear, radial, luminance and colour range masks, or AI
//! selections made on the phone (subject, sky, background, people and their parts); each mask
//! has its own range, feather, invert, overlay and the ten local sliders.

use gtk::prelude::*;

use super::controls::{self, Slider, SliderSpec};
use super::vm::Vm;
use super::{Editor, Panel, UiState};
use crate::i18n::{f, t};
use crate::model::params::{AiKind, EditParams, LocalMask, MASK_ADJ, MaskType, mask_adj_format};

pub fn key(st: &UiState, vm: &Vm) -> String {
    let p = vm.params();
    let labels: Vec<String> = p.masks.iter().map(|m| format!("{}:{}", m.id, m.label())).collect();
    let sel = usize::try_from(st.selected_mask).ok().and_then(|i| p.masks.get(i));
    format!("{}|{}|{:?}|{:?}|{}", labels.join(","), st.selected_mask, sel.map(|m| m.kind), sel.map(|m| m.invert), st.show_mask_overlay)
}

/// Changes the selected mask, live (while dragging) or as a step.
fn update(ed: &Editor, i: usize, label: &str, live: bool, t_: impl FnOnce(&LocalMask) -> LocalMask) {
    let p = ed.params();
    let Some(m) = p.masks.get(i) else { return };
    let mut n = p.clone();
    n.masks[i] = t_(m);
    if live { ed.set_live_params(n, label) } else { ed.edit(label, |_| n) }
}

fn mask_slider(ed: &Editor, panel: &mut Panel, i: usize, label: &str, min: f32, max: f32, get: fn(&LocalMask) -> f32, fmt: fn(f32) -> String, step_label: &'static str, set: fn(&LocalMask, f32) -> LocalMask, hue: bool) -> Slider {
    let p = ed.params();
    let v = p.masks.get(i).map(get).unwrap_or(0.0);
    let (w1, w2) = (ed.downgrade(), ed.downgrade());
    let s = Slider::new(
        SliderSpec { label: label.to_string(), min, max, value: v, changed: true, hue },
        fmt,
        move |v| {
            if let Some(ed) = w1.upgrade() {
                update(&ed, i, t(step_label), true, |m| set(m, v));
            }
        },
        move || {
            if let Some(ed) = w2.upgrade() {
                ed.commit();
            }
        },
        || {},
    );
    let s2 = s.clone();
    panel.sync(move |_, p: &EditParams| {
        if let Some(m) = p.masks.get(i) {
            s2.set(get(m), true);
        }
    });
    s
}

pub fn build(ed: &Editor) -> Panel {
    let p = ed.params();
    let mut sel_i = ed.st().selected_mask;
    if sel_i > p.masks.len() as i32 - 1 {
        sel_i = p.masks.len() as i32 - 1;
        ed.set_st_quiet(|s| s.selected_mask = sel_i);
    }
    let st = ed.st().clone();
    let root = controls::vbox(0);
    let mut panel = Panel::new(&root);

    let row = controls::hbox(6);
    for (i, m) in p.masks.iter().enumerate() {
        let w = ed.downgrade();
        row.append(&controls::chip(&format!("{} {}", i + 1, t(m.label())), sel_i == i as i32, None, None, move || {
            if let Some(ed) = w.upgrade() {
                ed.set_st(|s| s.selected_mask = i as i32);
            }
        }));
    }
    for kind in MaskType::ALL.into_iter().filter(|k| *k != MaskType::Ai) {
        let w = ed.downgrade();
        row.append(&controls::chip(t(kind.label()), false, Some("list-add-symbolic"), None, move || {
            if let Some(ed) = w.upgrade() {
                let i = ed.add_mask(kind);
                ed.set_st(|s| s.selected_mask = i);
            }
        }));
    }
    let sc = controls::chip_scroller(&row);
    sc.set_margin_start(20);
    sc.set_margin_end(20);
    sc.set_margin_top(8);
    sc.set_margin_bottom(4);
    root.append(&sc);
    // Offline AI selections (bundled models, run on this phone).
    let row = controls::hbox(6);
    for kind in AiKind::ALL {
        let w = ed.downgrade();
        row.append(&controls::chip(t(kind.label()), false, Some("lumenctrl-presets-symbolic"), None, move || {
            if let Some(ed) = w.upgrade() {
                ed.add_ai_mask(kind, |ed, i| ed.set_st(|s| s.selected_mask = i));
            }
        }));
    }
    let sc = controls::chip_scroller(&row);
    sc.set_margin_start(20);
    sc.set_margin_end(20);
    sc.set_margin_bottom(4);
    root.append(&sc);

    let Some(sel) = usize::try_from(sel_i).ok().and_then(|i| p.masks.get(i)).cloned() else {
        let b = controls::vbox(6);
        b.set_margin_start(24);
        b.set_margin_end(24);
        b.set_margin_top(8);
        let title = gtk::Label::new(Some(t("Local adjustments")));
        title.add_css_class("title-4");
        title.set_xalign(0.0);
        b.append(&title);
        b.append(&controls::muted(t(
            "Select a subject, sky, background or people parts with on-device AI, or add a gradient, luminance or colour range. Each mask has its own exposure, colour and detail sliders.",
        )));
        // (On its side, with large text, it pushed the tabs off the screen.)
        let scroll = controls::scroller(&b);
        root.append(&scroll);
        panel.scroll = Some(scroll);
        return panel;
    };
    let i = sel_i as usize;
    let col = controls::column();
    let scroll = controls::scroller(&col);
    root.append(&scroll);
    panel.scroll = Some(scroll);

    let row = controls::wrap_row(6);
    let w = ed.downgrade();
    row.append(&controls::chip(t("Invert"), sel.invert, Some("lumenctrl-invert-symbolic"), None, move || {
        if let Some(ed) = w.upgrade() {
            update(&ed, i, t("Invert mask"), false, |m| LocalMask { invert: !m.invert, ..m.clone() });
        }
    }));
    let w = ed.downgrade();
    row.append(&controls::chip(t("Overlay"), st.show_mask_overlay, Some(if st.show_mask_overlay { "view-reveal-symbolic" } else { "view-conceal-symbolic" }), None, move || {
        if let Some(ed) = w.upgrade() {
            ed.set_st(|s| s.show_mask_overlay = !s.show_mask_overlay);
        }
    }));
    let w = ed.downgrade();
    row.append(&controls::chip(t("Delete"), false, Some("edit-delete-symbolic"), None, move || {
        if let Some(ed) = w.upgrade() {
            ed.set_st_quiet(|s| s.selected_mask = -1);
            ed.edit(t("Delete mask"), |e| {
                let mut n = e.clone();
                if i < n.masks.len() {
                    n.masks.remove(i);
                }
                n
            });
        }
    }));
    col.append(&row);
    col.append(&controls::section(t("Mask")));
    let pct = |v: f32| format!("{}", (v * 100.0) as i32);
    match sel.kind {
        MaskType::Luma => {
            col.append(&mask_slider(ed, &mut panel, i, t("Range low"), 0.0, 1.0, |m| m.x1, pct, "Mask range", |m, v| LocalMask { x1: v.min(m.x2), ..m.clone() }, false).root);
            col.append(&mask_slider(ed, &mut panel, i, t("Range high"), 0.0, 1.0, |m| m.x2, pct, "Mask range", |m, v| LocalMask { x2: v.max(m.x1), ..m.clone() }, false).root);
        }
        MaskType::Color => {
            col.append(&mask_slider(ed, &mut panel, i, t("Hue"), 0.0, 1.0, |m| m.x1, |v| format!("{}°", (v * 360.0) as i32), "Mask hue", |m, v| LocalMask { x1: v, ..m.clone() }, true).root);
            col.append(&mask_slider(ed, &mut panel, i, t("Range"), 0.01, 0.5, |m| m.x2, pct, "Mask range", |m, v| LocalMask { x2: v, ..m.clone() }, false).root);
        }
        _ => {}
    }
    if sel.kind != MaskType::Linear {
        col.append(&mask_slider(ed, &mut panel, i, t("Feather"), 0.0, 1.0, |m| m.feather, pct, "Mask feather", |m, v| LocalMask { feather: v, ..m.clone() }, false).root);
    }
    col.append(&controls::section(t("Adjust")));
    for (a, (_, label, min, max)) in MASK_ADJ.iter().enumerate() {
        let v = sel.get(a);
        let (w1, w2, w3) = (ed.downgrade(), ed.downgrade(), ed.downgrade());
        let label: &'static str = label;
        let s = Slider::new(
            SliderSpec { label: t(label).to_string(), min: *min, max: *max, value: v, changed: v != 0.0, hue: false },
            move |v| mask_adj_format(a, v),
            move |v| {
                if let Some(ed) = w1.upgrade() {
                    update(&ed, i, t(label), true, |m| m.with(a, v));
                }
            },
            move || {
                if let Some(ed) = w2.upgrade() {
                    ed.commit();
                }
            },
            move || {
                if let Some(ed) = w3.upgrade() {
                    update(&ed, i, &f("Reset {x}", &[("x", &t(label))]), false, |m| m.with(a, 0.0));
                }
            },
        );
        col.append(&s.root);
        panel.sync(move |_, p| {
            if let Some(m) = p.masks.get(i) {
                let v = m.get(a);
                s.set(v, v != 0.0);
            }
        });
    }
    panel
}
