// SPDX-License-Identifier: GPL-3.0-only
//! Text & draw (ui/editor/LayersPanel.kt): text layers you place, resize, recolour and box, and
//! freehand drawing with one finger, on top of the photo. Each drawn line is its own layer.

use gtk::prelude::*;

use super::controls::{self, Slider, SliderSpec};
use super::vm::Vm;
use super::{Editor, LayerMode, Panel, UiState};
use crate::i18n::{f, plural, t};
use crate::model::overlay::{Kind, Overlay};

pub fn key(st: &UiState, vm: &Vm) -> String {
    let p = vm.params();
    let sel = p.layers.iter().find(|o| Some(&o.id) == st.selected_layer.as_ref() && o.kind == Kind::Text);
    format!(
        "{:?}|{}|{:?}|{:?}|{:?}|{}|{}",
        st.layer_mode,
        p.layers.len(),
        sel.map(|o| o.id.clone()),
        sel.map(|o| o.color),
        sel.map(|o| o.r#box),
        p.layers.iter().any(|o| o.kind == Kind::Draw),
        st.draw_color
    )
}

fn selected(ed: &Editor) -> Option<Overlay> {
    let id = ed.st().selected_layer.clone()?;
    ed.params().layers.into_iter().find(|o| o.id == id && o.kind == Kind::Text)
}

fn update(ed: &Editor, label: &str, live: bool, f_: impl Fn(&Overlay) -> Overlay) {
    let Some(sel) = selected(ed) else { return };
    let mut n = ed.params();
    for o in n.layers.iter_mut() {
        if o.id == sel.id {
            *o = f_(o);
        }
    }
    if live { ed.set_live_params(n, label) } else { ed.edit(label, |_| n) }
}

pub fn build(ed: &Editor) -> Panel {
    let st = ed.st().clone();
    let p = ed.params();
    let sel = selected(ed);
    let root = controls::vbox(0);
    let mut panel = Panel::new(&root);
    let row = controls::wrap_row(6);
    row.set_margin_start(20);
    row.set_margin_end(20);
    row.set_margin_top(8);
    row.set_margin_bottom(4);
    let w = ed.downgrade();
    row.append(&controls::chip(t("Text"), st.layer_mode == LayerMode::Text, Some("lumenctrl-text-symbolic"), None, move || {
        if let Some(ed) = w.upgrade() {
            ed.set_st(|s| s.layer_mode = LayerMode::Text);
        }
    }));
    let w = ed.downgrade();
    row.append(&controls::chip(t("Draw"), st.layer_mode == LayerMode::Draw, Some("lumenctrl-brush-symbolic"), None, move || {
        if let Some(ed) = w.upgrade() {
            ed.set_st(|s| {
                s.layer_mode = LayerMode::Draw;
                s.selected_layer = None;
            });
        }
    }));
    let n = controls::mono(&plural(p.layers.len() as i64, "{n} layer", "{n} layers", &[]), false);
    n.set_margin_start(6);
    n.set_valign(gtk::Align::Center);
    n.set_wrap(false);
    row.append(&n);
    root.append(&row);
    let col = controls::column();
    let scroll = controls::scroller(&col);
    root.append(&scroll);
    panel.scroll = Some(scroll);

    if st.layer_mode == LayerMode::Text {
        let row = controls::wrap_row(8);
        row.set_margin_top(4);
        let w = ed.downgrade();
        row.append(&controls::button(t("Add text"), Some("list-add-symbolic"), true, false, move || {
            let Some(ed) = w.upgrade() else { return };
            let w = ed.downgrade();
            controls::text_dialog(&ed.widget(), t("Add text"), "", t("Add"), Some(t("Your text")), Some(Overlay::MAX_TEXT), move |text| {
                let Some(ed) = w.upgrade() else { return };
                if text.trim().is_empty() {
                    return;
                }
                if ed.params().layers.len() >= Overlay::MAX_LAYERS {
                    ed.toast(&f("Up to {x} text and drawing layers per photo", &[("x", &Overlay::MAX_LAYERS)]));
                    return;
                }
                let id: String = crate::data::paths::uuid().chars().take(8).collect();
                let layer = Overlay::new_text(id.clone(), text.trim().to_string());
                ed.set_st_quiet(|s| s.selected_layer = Some(id));
                ed.edit(t("Add text"), |e| {
                    let mut n = e.clone();
                    n.layers.push(layer);
                    n
                });
            });
        }));
        if let Some(sel) = sel.clone() {
            let w = ed.downgrade();
            let text = sel.text.clone();
            row.append(&controls::button(t("Edit text"), Some("document-edit-symbolic"), false, false, move || {
                let Some(ed) = w.upgrade() else { return };
                let w = ed.downgrade();
                controls::text_dialog(&ed.widget(), t("Edit text"), &text, t("Save"), Some(t("Your text")), Some(Overlay::MAX_TEXT), move |s| {
                    if let Some(ed) = w.upgrade() {
                        if !s.trim().is_empty() {
                            update(&ed, t("Edit text"), false, |o| Overlay { text: s.trim().to_string(), ..o.clone() });
                        }
                    }
                });
            }));
            let (w, id) = (ed.downgrade(), sel.id.clone());
            row.append(&controls::button(t("Delete"), Some("edit-delete-symbolic"), false, true, move || {
                if let Some(ed) = w.upgrade() {
                    ed.set_st_quiet(|s| s.selected_layer = None);
                    ed.edit(t("Delete text"), |e| {
                        let mut n = e.clone();
                        n.layers.retain(|o| o.id != id);
                        n
                    });
                }
            }));
        }
        col.append(&row);
        match sel {
            None => {
                let l = controls::mono(t("Add text, then drag it into place on the photo. Tap a text to change it."), false);
                l.set_margin_start(4);
                l.set_margin_top(8);
                col.append(&l);
            }
            Some(sel) => {
                let (w1, w2) = (ed.downgrade(), ed.downgrade());
                let s = Slider::new(
                    SliderSpec { label: t("Size").into(), min: Overlay::TEXT_SIZES.0, max: Overlay::TEXT_SIZES.1, value: sel.size, changed: true, hue: false },
                    |v| format!("{}", (v * 1000.0) as i32),
                    move |v| {
                        if let Some(ed) = w1.upgrade() {
                            update(&ed, t("Text size"), true, |o| Overlay { size: v, ..o.clone() });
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
                let id = sel.id.clone();
                panel.sync(move |_, p| {
                    if let Some(o) = p.layers.iter().find(|o| o.id == id) {
                        s.set(o.size, true);
                    }
                });
                let w = ed.downgrade();
                col.append(&controls::swatches(sel.color, move |c| {
                    if let Some(ed) = w.upgrade() {
                        update(&ed, t("Text colour"), false, |o| Overlay { color: c, ..o.clone() });
                    }
                }));
                let row = controls::hbox(6);
                row.set_margin_top(8);
                let w = ed.downgrade();
                row.append(&controls::chip(t("Background box"), sel.r#box, None, None, move || {
                    if let Some(ed) = w.upgrade() {
                        update(&ed, t("Background box"), false, |o| Overlay { r#box: !o.r#box, ..o.clone() });
                    }
                }));
                col.append(&row);
                let l = controls::mono(t("Drag the text on the photo to move it"), false);
                l.set_margin_start(4);
                l.set_margin_top(8);
                col.append(&l);
            }
        }
    } else {
        let w = ed.downgrade();
        col.append(&controls::swatches(st.draw_color, move |c| {
            if let Some(ed) = w.upgrade() {
                ed.set_st(|s| s.draw_color = c);
            }
        }));
        let (w1, w2) = (ed.downgrade(), ed.downgrade());
        let s = Slider::new(
            SliderSpec { label: t("Line width").into(), min: Overlay::LINE_WIDTHS.0, max: Overlay::LINE_WIDTHS.1, value: st.draw_width, changed: false, hue: false },
            |v| format!("{}", (v * 1000.0) as i32),
            move |v| {
                if let Some(ed) = w1.upgrade() {
                    ed.set_st_quiet(|s| s.draw_width = v);
                }
            },
            || {},
            move || {
                if let Some(ed) = w2.upgrade() {
                    ed.set_st(|s| s.draw_width = 0.008);
                }
            },
        );
        col.append(&s.root);
        panel.sync(move |ed, _| s.set(ed.st().draw_width, false));
        if p.layers.iter().any(|o| o.kind == Kind::Draw) {
            let w = ed.downgrade();
            let b = controls::button(t("Clear drawing"), Some("edit-delete-symbolic"), false, true, move || {
                let Some(ed) = w.upgrade() else { return };
                let w = ed.downgrade();
                crate::ui::widgets::confirm(
                    &ed.widget(),
                    t("Clear the drawing?"),
                    t("Removes every line you drew on this photo. Text stays. You can undo this."),
                    t("Clear"),
                    true,
                    move || {
                        if let Some(ed) = w.upgrade() {
                            ed.edit(t("Clear drawing"), |e| {
                                let mut n = e.clone();
                                n.layers.retain(|o| o.kind != Kind::Draw);
                                n
                            });
                        }
                    },
                );
            });
            b.set_margin_top(8);
            b.set_halign(gtk::Align::Start);
            col.append(&b);
        }
        let l = controls::mono(t("Each line you draw is its own layer: Undo takes away the last one."), false);
        l.set_margin_start(4);
        l.set_margin_top(8);
        col.append(&l);
    }
    panel
}


