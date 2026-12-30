// SPDX-License-Identifier: GPL-3.0-only
//! Presets (Panels.kt PresetPanel): the built-in looks and your own, with an amount slider for the
//! look the photo wears, and saving the current look, renaming and deleting your presets.

use gtk::prelude::*;

use super::controls::{self, Slider, SliderSpec};
use super::vm::Vm;
use super::{Editor, Panel, UiState};
use crate::i18n::{f, t};
use crate::model::presets::{self, PRESETS};

pub fn key(ed: &Editor, _st: &UiState, vm: &Vm) -> String {
    let p = vm.params();
    let names: Vec<String> = ed.app().user_presets().iter().map(|u| format!("{}={}", u.id, u.name)).collect();
    format!("{:?}|{}|{}", p.preset, p.values.is_empty(), names.join(","))
}

pub fn build(ed: &Editor) -> Panel {
    let p = ed.params();
    let users = ed.app().user_presets();
    let built_in = presets::by_name(p.preset.as_deref());
    let mine = ed.user_preset_for(p.preset.as_deref());
    let root = controls::vbox(0);
    root.append(&controls::panel_header(t("Presets"), Some(&f("{x} looks", &[("x", &(PRESETS.len() + users.len()))])), false));
    let col = controls::column();
    let scroll = controls::scroller(&col);
    root.append(&scroll);
    let mut panel = Panel::new(&root);
    panel.scroll = Some(scroll);

    let amount_slider = |name: String, apply: std::rc::Rc<dyn Fn(&crate::model::params::EditParams, f32) -> crate::model::params::EditParams>| {
        let (w1, w2, w3) = (ed.downgrade(), ed.downgrade(), ed.downgrade());
        let a1 = apply.clone();
        let a2 = apply.clone();
        Slider::new(
            SliderSpec { label: f("{x} amount", &[("x", &name)]), min: 0.0, max: 2.0, value: p.preset_amount, changed: p.preset_amount != 1.0, hue: false },
            |v| format!("{}", (v * 100.0) as i32),
            move |v| {
                if let Some(ed) = w1.upgrade() {
                    let n = a1(&ed.params(), v);
                    ed.set_live_params(n, t("Preset amount"));
                }
            },
            move || {
                if let Some(ed) = w2.upgrade() {
                    ed.commit();
                }
            },
            move || {
                if let Some(ed) = w3.upgrade() {
                    ed.edit(t("Preset amount"), |e| a2(e, 1.0));
                }
            },
        )
    };
    if let Some(b) = built_in.filter(|b| !b.values.is_empty()) {
        let s = amount_slider(b.label().to_string(), std::rc::Rc::new(move |e, v| b.apply_to(e, v)));
        col.append(&s.root);
        panel.sync(move |_, p| s.set(p.preset_amount, p.preset_amount != 1.0));
    }
    if let Some(m) = mine.clone() {
        let mm = m.clone();
        let s = amount_slider(m.name.clone(), std::rc::Rc::new(move |e, v| mm.apply_to(e, v)));
        col.append(&s.root);
        panel.sync(move |_, p| s.set(p.preset_amount, p.preset_amount != 1.0));
    }

    let flow = gtk::FlowBox::builder().selection_mode(gtk::SelectionMode::None).column_spacing(8).row_spacing(8).homogeneous(false).max_children_per_line(12).build();
    flow.set_margin_top(8);
    for preset in PRESETS {
        let selected = p.preset.as_deref() == Some(preset.name) || (preset.values.is_empty() && p.preset.is_none() && p.values.is_empty());
        let w = ed.downgrade();
        flow.append(&controls::chip(preset.label(), selected, None, None, move || {
            if let Some(ed) = w.upgrade() {
                ed.edit(&f("Preset {x}", &[("x", &preset.label())]), |e| preset.apply_to(e, 1.0));
            }
        }));
    }
    col.append(&flow);
    col.append(&{
        let l = controls::mono(t("Your presets"), false);
        l.set_margin_start(4);
        l.set_margin_top(14);
        l.set_margin_bottom(6);
        l
    });
    let flow2 = gtk::FlowBox::builder().selection_mode(gtk::SelectionMode::None).column_spacing(8).row_spacing(8).homogeneous(false).max_children_per_line(12).build();
    for u in users.iter().cloned() {
        let selected = p.preset.as_deref() == Some(u.key().as_str());
        let w = ed.downgrade();
        let name = u.name.clone();
        let b = controls::chip(&name, selected, None, None, move || {
            if let Some(ed) = w.upgrade() {
                ed.edit(&f("Preset {x}", &[("x", &u.name)]), |e| u.apply_to(e, 1.0));
            }
        });
        crate::ui::fit::button(&b);
        flow2.append(&b);
    }
    let w = ed.downgrade();
    let save = controls::chip(t("Save current look"), false, Some("list-add-symbolic"), None, move || {
        let Some(ed) = w.upgrade() else { return };
        let w = ed.downgrade();
        controls::text_dialog(&ed.widget(), t("Save as preset"), "", t("Save"), None, Some(40), move |name| {
            if let Some(ed) = w.upgrade() {
                ed.save_user_preset(&name);
            }
        });
    });
    crate::ui::fit::button(&save);
    flow2.append(&save);
    col.append(&flow2);
    if users.is_empty() {
        let l = controls::mono(t("Saves this photo's sliders, curves and LUT as a preset you can use on other photos. Crop, masks and spots stay with the photo."), false);
        l.set_margin_start(4);
        l.set_margin_top(6);
        col.append(&l);
    }
    if let Some(m) = mine {
        let row = controls::wrap_row(8);
        row.set_margin_top(10);
        let (w, id, name) = (ed.downgrade(), m.id.clone(), m.name.clone());
        row.append(&controls::button(t("Rename"), None, false, true, move || {
            let Some(ed) = w.upgrade() else { return };
            let (w, id) = (ed.downgrade(), id.clone());
            controls::text_dialog(&ed.widget(), t("Rename preset"), &name, t("Rename"), None, Some(40), move |n| {
                if let Some(ed) = w.upgrade() {
                    ed.rename_user_preset(&id, &n);
                }
            });
        }));
        let (w, id, name) = (ed.downgrade(), m.id.clone(), m.name.clone());
        row.append(&controls::button(t("Delete preset"), Some("user-trash-symbolic"), false, true, move || {
            let Some(ed) = w.upgrade() else { return };
            let (w, id) = (ed.downgrade(), id.clone());
            crate::ui::widgets::confirm(
                &ed.widget(),
                &f("Delete \"{x}\"?", &[("x", &name)]),
                t("Photos that use it keep their look. The preset itself is deleted for good."),
                t("Delete"),
                true,
                move || {
                    if let Some(ed) = w.upgrade() {
                        ed.delete_user_preset(&id);
                    }
                },
            );
        }));
        col.append(&row);
    }
    panel
}
