// SPDX-License-Identifier: GPL-3.0-only
//! Heal (Panels.kt HealPanel + RemovePanel): heal and clone spots with an automatically found
//! source, size, feather and opacity; and Remove object: brush over something, tap Remove, and it
//! is filled in from the rest of the photo on the phone (undoable).

use gtk::prelude::*;

use super::controls::{self, Slider, SliderSpec};
use super::vm::Vm;
use super::{Editor, HealMode, Panel, UiState};
use crate::i18n::{f, plural, t};
use crate::model::params::Spot;

pub fn key(st: &UiState, vm: &Vm) -> String {
    let p = vm.params();
    let sel = usize::try_from(st.selected_spot).ok().and_then(|i| p.spots.get(i));
    format!("{:?}|{}|{}|{:?}|{}|{}|{}", st.heal_mode, p.spots.len(), st.selected_spot, sel.map(|s| s.clone), st.remove_strokes.is_empty(), p.removals.len(), vm.removing)
}

fn update(ed: &Editor, i: usize, label: &str, live: bool, f_: impl FnOnce(&Spot) -> Spot) {
    let p = ed.params();
    let Some(s) = p.spots.get(i) else { return };
    let mut n = p.clone();
    n.spots[i] = f_(s);
    if live { ed.set_live_params(n, label) } else { ed.edit(label, |_| n) }
}

pub fn build(ed: &Editor) -> Panel {
    let st = ed.st().clone();
    let p = ed.params();
    let root = controls::vbox(0);
    let mut panel = Panel::new(&root);
    let row = controls::wrap_row(6);
    row.set_margin_start(20);
    row.set_margin_end(20);
    row.set_margin_top(8);
    row.set_margin_bottom(2);
    let w = ed.downgrade();
    row.append(&controls::chip(t("Spots"), st.heal_mode == HealMode::Spot, None, None, move || {
        if let Some(ed) = w.upgrade() {
            ed.set_st(|s| s.heal_mode = HealMode::Spot);
        }
    }));
    let w = ed.downgrade();
    row.append(&controls::chip(t("Remove object"), st.heal_mode == HealMode::Remove, Some("lumenctrl-magic-symbolic"), None, move || {
        if let Some(ed) = w.upgrade() {
            ed.set_st(|s| s.heal_mode = HealMode::Remove);
        }
    }));
    root.append(&row);
    if st.heal_mode == HealMode::Remove {
        remove_panel(ed, &mut panel, &root);
        return panel;
    }
    let n = p.spots.len();
    root.append(&controls::panel_header(t("Heal & clone"), Some(&plural(n as i64, "{n} spot", "{n} spots", &[])), n > 0));
    let col = controls::column();
    let scroll = controls::scroller(&col);
    root.append(&scroll);
    panel.scroll = Some(scroll);

    let (w1, w2) = (ed.downgrade(), ed.downgrade());
    let brush = Slider::new(
        SliderSpec { label: t("Brush size").into(), min: 0.01, max: 0.15, value: st.heal_radius, changed: false, hue: false },
        |v| format!("{}", (v * 1000.0) as i32),
        move |v| {
            if let Some(ed) = w1.upgrade() {
                ed.set_st_quiet(|s| s.heal_radius = v);
            }
        },
        || {},
        move || {
            if let Some(ed) = w2.upgrade() {
                ed.set_st(|s| s.heal_radius = 0.04);
            }
        },
    );
    col.append(&brush.root);
    panel.sync(move |ed, _| brush.set(ed.st().heal_radius, false));
    let l = controls::mono(t("Tap a spot to heal · drag circles to move source or target"), false);
    l.set_margin_start(4);
    l.set_margin_top(4);
    col.append(&l);

    let i = st.selected_spot;
    if let Some(sel) = usize::try_from(i).ok().and_then(|i| p.spots.get(i)).copied() {
        let i = i as usize;
        let row = controls::wrap_row(6);
        row.set_margin_top(12);
        let w = ed.downgrade();
        row.append(&controls::chip(t("Heal"), !sel.clone, None, None, move || {
            if let Some(ed) = w.upgrade() {
                update(&ed, i, t("Heal mode"), false, |s| Spot { clone: false, ..*s });
            }
        }));
        let w = ed.downgrade();
        row.append(&controls::chip(t("Clone"), sel.clone, None, None, move || {
            if let Some(ed) = w.upgrade() {
                update(&ed, i, t("Clone mode"), false, |s| Spot { clone: true, ..*s });
            }
        }));
        let w = ed.downgrade();
        row.append(&controls::chip(t("Delete"), false, Some("edit-delete-symbolic"), None, move || {
            if let Some(ed) = w.upgrade() {
                ed.set_st_quiet(|s| s.selected_spot = -1);
                ed.edit(t("Delete spot"), |e| {
                    let mut n = e.clone();
                    if i < n.spots.len() {
                        n.spots.remove(i);
                    }
                    n
                });
            }
        }));
        col.append(&row);
        type Get = fn(&Spot) -> f32;
        type Set = fn(&Spot, f32) -> Spot;
        let sliders: [(&str, f32, f32, Get, Set, &'static str, f32); 3] = [
            (t("Size"), 0.005, 0.2, |s| s.radius, |s, v| Spot { radius: v, ..*s }, "Spot size", 1000.0),
            (t("Feather"), 0.0, 1.0, |s| s.feather, |s, v| Spot { feather: v, ..*s }, "Spot feather", 100.0),
            (t("Opacity"), 0.0, 1.0, |s| s.opacity, |s, v| Spot { opacity: v, ..*s }, "Spot opacity", 100.0),
        ];
        for (label, min, max, get, set, step, k) in sliders {
            let (w1, w2) = (ed.downgrade(), ed.downgrade());
            let s = Slider::new(
                SliderSpec { label: label.into(), min, max, value: get(&sel), changed: true, hue: false },
                move |v| format!("{}", (v * k) as i32),
                move |v| {
                    if let Some(ed) = w1.upgrade() {
                        update(&ed, i, t(step), true, |s| set(s, v));
                    }
                },
                move || {
                    if let Some(ed) = w2.upgrade() {
                        ed.commit();
                    }
                },
                || {},
            );
            col.append(&s.root);
            panel.sync(move |_, p| {
                if let Some(sp) = p.spots.get(i) {
                    s.set(get(sp), true);
                }
            });
        }
    }
    if n > 0 {
        let w = ed.downgrade();
        let b = controls::button(t("Clear all spots"), None, false, true, move || {
            if let Some(ed) = w.upgrade() {
                ed.set_st_quiet(|s| s.selected_spot = -1);
                ed.edit(t("Clear spots"), |e| {
                    let mut n = e.clone();
                    n.spots.clear();
                    n
                });
            }
        });
        b.set_margin_top(8);
        b.set_halign(gtk::Align::Start);
        col.append(&b);
    }
    panel
}

/// Object removal: brush over something, tap Remove, and it's filled in from the rest of the photo.
fn remove_panel(ed: &Editor, panel: &mut Panel, root: &gtk::Box) {
    use gtk::prelude::*;
    let st = ed.st().clone();
    let p = ed.params();
    let col = controls::column();
    let scroll = controls::scroller(&col);
    root.append(&scroll);
    panel.scroll = Some(scroll);
    let (w1, w2) = (ed.downgrade(), ed.downgrade());
    let brush = Slider::new(
        SliderSpec { label: t("Brush size").into(), min: 0.005, max: 0.12, value: st.remove_radius, changed: false, hue: false },
        |v| format!("{}", (v * 1000.0) as i32),
        move |v| {
            if let Some(ed) = w1.upgrade() {
                ed.set_st_quiet(|s| s.remove_radius = v);
                ed.redraw_overlay();
            }
        },
        || {},
        move || {
            if let Some(ed) = w2.upgrade() {
                ed.set_st(|s| s.remove_radius = 0.03);
            }
        },
    );
    col.append(&brush.root);
    panel.sync(move |ed, _| brush.set(ed.st().remove_radius, false));
    let row = controls::wrap_row(8);
    row.set_margin_top(6);
    let w = ed.downgrade();
    let rm = controls::button(t("Remove"), Some("lumenctrl-magic-symbolic"), true, false, move || {
        let Some(ed) = w.upgrade() else { return };
        let (strokes, radius) = {
            let s = ed.st();
            (s.remove_strokes.clone(), s.remove_radius)
        };
        if strokes.is_empty() {
            ed.toast(t("Brush over what you want to remove"));
        } else {
            ed.remove_object(strokes, radius, |ed| ed.set_st(|s| s.remove_strokes.clear()));
        }
    });
    rm.set_sensitive(!ed.vm().removing);
    row.append(&rm);
    if !st.remove_strokes.is_empty() {
        let w = ed.downgrade();
        row.append(&controls::button(t("Clear brush"), None, false, true, move || {
            if let Some(ed) = w.upgrade() {
                ed.set_st(|s| s.remove_strokes.clear());
            }
        }));
    }
    col.append(&row);
    let l = controls::mono(
        t("Paint over the object, a little past its edges, then tap Remove. LumenCtrl fills it in from the rest of the photo, on this phone. Works best on objects against grass, sky, water, walls and other plain or repeating backgrounds."),
        false,
    );
    l.set_margin_start(4);
    l.set_margin_top(8);
    col.append(&l);
    if !p.removals.is_empty() {
        let row = controls::hbox(0);
        row.set_margin_top(10);
        let l = controls::mono(&f("{x} removed", &[("x", &p.removals.len())]), false);
        l.set_hexpand(true);
        l.set_margin_start(4);
        l.set_valign(gtk::Align::Center);
        row.append(&l);
        let w = ed.downgrade();
        row.append(&controls::button(t("Undo last removal"), None, false, true, move || {
            if let Some(ed) = w.upgrade() {
                ed.edit(t("Undo last removal"), |e| {
                    let mut n = e.clone();
                    n.removals.pop();
                    n
                });
            }
        }));
        col.append(&row);
    }
}
