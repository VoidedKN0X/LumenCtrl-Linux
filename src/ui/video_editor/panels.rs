// SPDX-License-Identifier: GPL-3.0-only
//! The video editor's four tool panels: Presets, Edit, Crop (ui/editor/Panels.kt PresetPanel,
//! LutTools, EditPanel, GroupTools, MixerPanel, CurvePanel, CurveEditor, CropPanel, as the video
//! editor shows them: no HDR or AI Denoise tools, which are photo-only) and Video
//! (VideoEditorScreen.kt VideoPanel), plus the preset and LUT actions of LumenViewModel.kt.

use std::cell::Cell;
use std::rc::Rc;

use adw::prelude::*;
use gtk::{gio, glib};

use super::canvas::{fit_crop, lock_ratio};
use super::controls::{self, SliderSpec, Touch, button, chip, flow, hscroll, mono, mono_wrap, palette, panel_header, set_chip_text, set_color, slider, touch};
use super::{Ed, TOOL_CROP, TOOL_EDIT, TOOL_PRESETS, fmt_ms};
use crate::i18n::{f, t};
use crate::model::params::{ASPECTS, CurvePoint, CropRect, EditParams, Fmt, Group, IDENTITY_CURVE, MIX_BANDS, Param, SPEEDS};
use crate::model::presets::{PRESETS, USER_PREFIX, UserPreset};
use crate::render::geometry;

/// A 96³ .cube file is about 25 MB of text; anything bigger isn't a LUT LumenCtrl can use.
const MAX_LUT_BYTES: u64 = 32 * 1024 * 1024;

/// The panel for the current tool, and the scrolled window whose position should survive rebuilds.
pub fn build(ed: &Ed) -> (gtk::Widget, Option<gtk::ScrolledWindow>) {
    match ed.0.tool.get() {
        TOOL_PRESETS => {
            let sw = scroll(&preset_panel(ed));
            (sw.clone().upcast(), Some(sw))
        }
        TOOL_EDIT => edit_panel(ed),
        TOOL_CROP => {
            let sw = scroll(&crop_panel(ed));
            (sw.clone().upcast(), Some(sw))
        }
        _ => {
            let sw = scroll(&video_panel(ed));
            (sw.clone().upcast(), Some(sw))
        }
    }
}

fn scroll(child: &impl IsA<gtk::Widget>) -> gtk::ScrolledWindow {
    gtk::ScrolledWindow::builder().child(child).hscrollbar_policy(gtk::PolicyType::Never).vexpand(true).build()
}

fn column(start: i32, top: i32) -> gtk::Box {
    let b = gtk::Box::new(gtk::Orientation::Vertical, 0);
    b.set_margin_start(start);
    b.set_margin_end(start);
    b.set_margin_top(top);
    b.set_margin_bottom(12);
    b
}

fn row(spacing: i32) -> gtk::Box {
    gtk::Box::new(gtk::Orientation::Horizontal, spacing)
}

// ---------------- Sliders ----------------

/// ParamSlider: one global slider of the edit.
fn param_slider(ed: &Ed, p: Param) -> gtk::Box {
    let i = p.info();
    let label = t(i.label);
    let (w1, w2, w3, w4) = (ed.weak(), ed.weak(), ed.weak(), ed.weak());
    let (box_, up) = slider(SliderSpec {
        label: label.to_string(),
        min: i.min,
        max: i.max,
        origin: if i.min < 0.0 { 0.0 } else { i.default },
        hue: i.fmt == Fmt::Hue,
        value: Box::new(move || w1.up().map(|e| e.params().get(p)).unwrap_or(i.default)),
        text: Box::new(move |v| crate::i18n::decimal(&p.format(v))),
        changed: Box::new(move |v| v != i.default),
        on_change: Box::new(move |v| {
            if let Some(e) = w2.up() {
                e.set_live(e.params().with(p, v), label);
            }
        }),
        on_done: Box::new(move || {
            if let Some(e) = w3.up() {
                e.commit();
            }
        }),
        on_reset: Box::new(move || {
            if let Some(e) = w4.up() {
                e.edit(&f("Reset {x}", &[("x", &label)]), |q| q.with(p, i.default));
            }
        }),
    });
    ed.add_updater(up);
    box_
}

/// Sliders with section headers, e.g. Effects -> Presence / Vignette / Grain / Glow.
fn param_sections(ed: &Ed, into: &gtk::Box, params: &[Param]) {
    let mut sections: Vec<(&'static str, Vec<Param>)> = vec![];
    for &p in params {
        let s = p.info().section;
        match sections.iter_mut().find(|(n, _)| *n == s) {
            Some((_, v)) => v.push(p),
            None => sections.push((s, vec![p])),
        }
    }
    for (section, ps) in sections {
        let l = mono(t(section));
        l.set_margin_start(4);
        l.set_margin_top(12);
        l.set_margin_bottom(2);
        into.append(&l);
        for p in ps {
            into.append(&param_slider(ed, p));
        }
    }
}

fn slider_params(g: Group) -> Vec<Param> {
    Param::ALL.iter().copied().filter(|p| p.info().group == g && p.info().ui).collect()
}

// ---------------- Presets ----------------

fn user_preset_for(ed: &Ed, key: Option<&str>) -> Option<UserPreset> {
    let key = key.filter(|k| k.starts_with(USER_PREFIX))?;
    ed.0.app.user_presets().into_iter().find(|u| u.key() == key)
}

/// A preset's amount slider (0..200, Lightroom's amount).
fn amount_slider(ed: &Ed, name: &str, apply: Rc<dyn Fn(&EditParams, f32) -> EditParams>) -> gtk::Box {
    let (w1, w2, w3, w4) = (ed.weak(), ed.weak(), ed.weak(), ed.weak());
    let a2 = apply.clone();
    let (b, up) = slider(SliderSpec {
        label: f("{x} amount", &[("x", &name)]),
        min: 0.0,
        max: 2.0,
        origin: 0.0,
        hue: false,
        value: Box::new(move || w1.up().map(|e| e.params().preset_amount).unwrap_or(1.0)),
        text: Box::new(|v| format!("{}", (v * 100.0) as i32)),
        changed: Box::new(|v| v != 1.0),
        on_change: Box::new(move |v| {
            if let Some(e) = w2.up() {
                e.set_live(apply(&e.params(), v), t("Preset amount"));
            }
        }),
        on_done: Box::new(move || {
            if let Some(e) = w3.up() {
                e.commit();
            }
        }),
        on_reset: Box::new(move || {
            if let Some(e) = w4.up() {
                e.edit(t("Preset amount"), |p| a2(p, 1.0));
            }
        }),
    });
    ed.add_updater(up);
    b
}

fn preset_panel(ed: &Ed) -> gtk::Box {
    let p = ed.params();
    let users = ed.0.app.user_presets();
    let built_in = crate::model::presets::by_name(p.preset.as_deref());
    let mine = user_preset_for(ed, p.preset.as_deref());
    let root = gtk::Box::new(gtk::Orientation::Vertical, 0);
    root.append(&panel_header(t("Presets"), Some(&f("{x} looks", &[("x", &(PRESETS.len() + users.len()))]))));
    let col = column(20, 0);
    if let Some(b) = built_in.filter(|b| !b.values.is_empty()) {
        col.append(&amount_slider(ed, b.label(), Rc::new(move |q, a| b.apply_to(q, a))));
    }
    if let Some(m) = mine.clone() {
        let name = m.name.clone();
        col.append(&amount_slider(ed, &name, Rc::new(move |q, a| m.apply_to(q, a))));
    }
    let fl = flow();
    fl.set_margin_top(8);
    for preset in PRESETS.iter() {
        let selected = p.preset.as_deref() == Some(preset.name) || (preset.values.is_empty() && p.preset.is_none() && p.values.is_empty());
        let w = ed.weak();
        fl.append(&chip(preset.label(), selected, None, None, move || {
            if let Some(e) = w.up() {
                e.edit(&f("Preset {x}", &[("x", &preset.label())]), |q| preset.apply_to(q, 1.0));
            }
        }));
    }
    col.append(&fl);
    let l = mono(t("Your presets"));
    l.set_margin_start(4);
    l.set_margin_top(14);
    l.set_margin_bottom(6);
    col.append(&l);
    let fl = flow();
    for u in users.iter().cloned() {
        let selected = p.preset.as_deref() == Some(u.key().as_str());
        let w = ed.weak();
        let name = u.name.clone();
        let b = chip(&name, selected, None, None, move || {
            if let Some(e) = w.up() {
                e.edit(&f("Preset {x}", &[("x", &u.name)]), |q| u.apply_to(q, 1.0));
            }
        });
        crate::ui::fit::button(&b);
        fl.append(&b);
    }
    let w = ed.weak();
    let save = chip(t("Save current look"), false, Some("list-add-symbolic"), None, move || {
        let Some(e) = w.up() else { return };
        let w = e.weak();
        text_dialog(&e, t("Save as preset"), "", t("Save"), move |name| {
            if let Some(e) = w.up() {
                save_user_preset(&e, &name);
            }
        });
    });
    crate::ui::fit::button(&save);
    fl.append(&save);
    col.append(&fl);
    if users.is_empty() {
        let h = mono_wrap(t("Saves this photo's sliders, curves and LUT as a preset you can use on other photos. Crop, masks and spots stay with the photo."));
        h.set_margin_start(4);
        h.set_margin_top(6);
        col.append(&h);
    }
    if let Some(m) = mine {
        let r = flow();
        r.set_margin_top(10);
        let (w, id, name) = (ed.weak(), m.id.clone(), m.name.clone());
        r.append(&button(t("Rename"), None, "ghost", move || {
            let Some(e) = w.up() else { return };
            let (w, id) = (e.weak(), id.clone());
            text_dialog(&e, t("Rename preset"), &name, t("Rename"), move |n| {
                if let Some(e) = w.up() {
                    rename_user_preset(&e, &id, &n);
                }
            });
        }));
        let (w, id, name) = (ed.weak(), m.id.clone(), m.name.clone());
        r.append(&button(t("Delete preset"), Some("user-trash-symbolic"), "ghost", move || {
            let Some(e) = w.up() else { return };
            let (w, id) = (e.weak(), id.clone());
            crate::ui::widgets::confirm(&e.win(), &f("Delete \"{x}\"?", &[("x", &name)]), t("Photos that use it keep their look. The preset itself is deleted for good."), t("Delete"), true, move || {
                if let Some(e) = w.up() {
                    let list: Vec<UserPreset> = e.0.app.user_presets().into_iter().filter(|u| u.id != id).collect();
                    e.0.app.set_user_presets(list);
                    e.rebuild_panel();
                }
            });
        }));
        col.append(&r);
    }
    root.append(&col);
    root
}

/// Saves the open clip's global look as a preset and puts it on (saveUserPreset).
fn save_user_preset(ed: &Ed, name: &str) {
    let n = name.trim();
    let n: String = if n.is_empty() { t("My preset").to_string() } else { n.chars().take(40).collect() };
    let preset = UserPreset::from_edit(crate::data::paths::uuid(), n.clone(), &ed.params());
    let mut list = ed.0.app.user_presets();
    list.push(preset.clone());
    ed.0.app.set_user_presets(list);
    ed.toast(&f("Saved preset \"{x}\"", &[("x", &n)]));
    let key = preset.key();
    ed.edit(&f("Preset {x}", &[("x", &n)]), |p| {
        let mut p = p.clone();
        p.preset = Some(key);
        p.preset_amount = 1.0;
        p
    });
}

fn rename_user_preset(ed: &Ed, id: &str, name: &str) {
    let list: Vec<UserPreset> = ed
        .0
        .app
        .user_presets()
        .into_iter()
        .map(|mut u| {
            if u.id == id && !name.trim().is_empty() {
                u.name = name.trim().chars().take(40).collect();
            }
            u
        })
        .collect();
    ed.0.app.set_user_presets(list);
    ed.rebuild_panel();
}

/// TextDialog: a title, one text field, Cancel and a confirm button.
fn text_dialog(ed: &Ed, title: &str, initial: &str, confirm: &str, on: impl Fn(String) + 'static) {
    let d = adw::AlertDialog::new(Some(title), None);
    let entry = gtk::Entry::builder().text(initial).activates_default(true).build();
    entry.update_property(&[gtk::accessible::Property::Label(title)]);
    d.set_extra_child(Some(&entry));
    d.add_responses(&[("cancel", t("Cancel")), ("ok", confirm)]);
    d.set_response_appearance("ok", adw::ResponseAppearance::Suggested);
    d.set_default_response(Some("ok"));
    d.connect_response(None, move |_, r| {
        if r == "ok" {
            on(entry.text().to_string());
        }
    });
    d.present(Some(&ed.win()));
}

// ---------------- LUTs ----------------

/// The LUT picker in Edit > Color: imported .cube LUTs, import, amount, rename and delete.
fn lut_tools(ed: &Ed) -> gtk::Box {
    let p = ed.params();
    let current = p.lut.clone();
    let luts = ed.0.luts.borrow().clone();
    let info = luts.iter().find(|l| Some(&l.id) == current.as_ref()).cloned();
    let col = gtk::Box::new(gtk::Orientation::Vertical, 6);
    col.set_margin_top(12);
    let l = mono(t("LUT"));
    l.set_margin_start(4);
    col.append(&l);
    let fl = flow();
    let w = ed.weak();
    let cur = current.clone();
    fl.append(&chip(t("None"), current.is_none(), None, None, move || {
        if let Some(e) = w.up() {
            if cur.is_some() {
                set_lut(&e, None);
            }
        }
    }));
    for l in &luts {
        let (w, id, on) = (ed.weak(), l.id.clone(), current.as_deref() == Some(l.id.as_str()));
        fl.append(&chip(&l.name, on, None, None, move || {
            if let Some(e) = w.up() {
                if !on {
                    set_lut(&e, Some(id.clone()));
                }
            }
        }));
    }
    let w = ed.weak();
    fl.append(&chip(t("Import .cube"), false, Some("list-add-symbolic"), None, move || {
        if let Some(e) = w.up() {
            pick_lut(&e);
        }
    }));
    col.append(&fl);
    if current.is_some() && info.is_none() {
        let m = mono_wrap(t("The LUT this edit used was deleted"));
        col.append(&m);
    }
    if let Some(info) = info {
        col.append(&param_slider(ed, Param::LutAmount));
        let r = row(8);
        let (w, i2) = (ed.weak(), info.clone());
        r.append(&button(t("Rename"), None, "ghost", move || {
            let Some(e) = w.up() else { return };
            let (w, id) = (e.weak(), i2.id.clone());
            text_dialog(&e, t("Rename LUT"), &i2.name, t("Rename"), move |n| {
                if let Some(e) = w.up() {
                    crate::data::luts::rename(&id, &n);
                    e.0.luts.replace(crate::data::luts::list());
                    e.rebuild_panel();
                }
            });
        }));
        let (w, i2) = (ed.weak(), info.clone());
        r.append(&button(t("Delete LUT"), Some("user-trash-symbolic"), "ghost", move || {
            let Some(e) = w.up() else { return };
            let (w, id) = (e.weak(), i2.id.clone());
            crate::ui::widgets::confirm(&e.win(), &f("Delete \"{x}\"?", &[("x", &i2.name)]), t("Photos and videos that use it lose that look. The LUT is deleted for good."), t("Delete"), true, move || {
                let Some(e) = w.up() else { return };
                if e.params().lut.as_deref() == Some(id.as_str()) {
                    e.edit(&f("LUT: {x}", &[("x", &t("none"))]), |p| {
                        let mut p = p.clone();
                        p.lut = None;
                        p
                    });
                }
                crate::data::luts::delete(&id);
                e.0.luts.replace(crate::data::luts::list());
                e.rebuild_panel();
            });
        }));
        col.append(&r);
    } else if luts.is_empty() {
        let h = mono_wrap(t("Import a 3D LUT (.cube file) from a colour-grading app or LUT pack to use its look here."));
        h.set_margin_start(4);
        col.append(&h);
    }
    col
}

/// Puts a LUT on the clip (None takes it off) at full strength.
fn set_lut(ed: &Ed, id: Option<String>) {
    let label = id.as_ref().and_then(|i| ed.0.luts.borrow().iter().find(|l| &l.id == i).map(|l| l.name.clone())).unwrap_or_else(|| t("none").to_string());
    ed.edit(&f("LUT: {x}", &[("x", &label)]), |p| {
        let mut p = p.clone();
        p.lut = id;
        p.with(Param::LutAmount, 1.0)
    });
}

/// Reads a .cube file, stores it and puts it on the clip (importLut).
fn pick_lut(ed: &Ed) {
    let dialog = gtk::FileDialog::builder().title(t("Import .cube")).modal(true).build();
    let w = ed.weak();
    dialog.open(Some(&ed.win()), None::<&gio::Cancellable>, move |res| {
        let Ok(file) = res else { return };
        let Some(path) = file.path() else { return };
        let Some(ed) = w.up() else { return };
        ed.set_busy(Some(t("Importing LUT…")), None, None);
        let (tx, rx) = async_channel::bounded(1);
        std::thread::spawn(move || {
            let _ = tx.send_blocking(import_lut(&path));
        });
        let w = ed.weak();
        glib::spawn_future_local(async move {
            let Ok(res) = rx.recv().await else { return };
            let Some(ed) = w.up() else { return };
            ed.set_busy(None, None, None);
            match res {
                Ok(info) => {
                    ed.0.luts.replace(crate::data::luts::list());
                    ed.toast(&f("Imported LUT \"{x}\"", &[("x", &info.name)]));
                    set_lut(&ed, Some(info.id));
                }
                Err(e) => ed.toast(&e),
            }
        });
    });
}

fn import_lut(path: &std::path::Path) -> Result<crate::data::luts::LutInfo, String> {
    let fail = |e: String| f("Couldn't import the LUT: {x}", &[("x", &e)]);
    let invalid = |e: String| f("Not a usable 3D LUT ({x})", &[("x", &e)]);
    let meta = std::fs::metadata(path).map_err(|e| fail(e.to_string()))?;
    if meta.len() > MAX_LUT_BYTES {
        return Err(invalid(t("the file is too large").into()));
    }
    let bytes = std::fs::read(path).map_err(|e| fail(e.to_string()))?;
    let text = String::from_utf8_lossy(&bytes);
    let lut = crate::model::cube_lut::parse(&text).map_err(invalid)?;
    let stem = path.file_stem().map(|s| s.to_string_lossy().into_owned());
    let name = lut.title.clone().or(stem).unwrap_or_else(|| "LUT".into());
    crate::data::luts::add(lut, &name).map_err(|e| fail(e.to_string()))
}

// ---------------- Edit ----------------

fn edit_groups() -> Vec<Group> {
    Group::ALL.iter().copied().filter(|g| *g != Group::Geometry).collect()
}

fn group_changed(p: &EditParams, g: Group) -> bool {
    Param::ALL.iter().any(|q| q.info().group == g && q.info().ui && p.get(*q) != q.default()) || (g == Group::Curve && !p.curves.is_identity())
}

fn edit_panel(ed: &Ed) -> (gtk::Widget, Option<gtk::ScrolledWindow>) {
    let root = gtk::Box::new(gtk::Orientation::Vertical, 0);
    let chips = row(6);
    chips.set_margin_start(20);
    chips.set_margin_end(20);
    chips.set_margin_top(8);
    chips.set_margin_bottom(8);
    let p = ed.params();
    for g in edit_groups() {
        let label = move |p: &EditParams| format!("{}{}", t(g.label()), if group_changed(p, g) { " •" } else { "" });
        let w = ed.weak();
        let c = chip(&label(&p), ed.0.group.get() == g, None, None, move || {
            if let Some(e) = w.up() {
                e.0.group.set(g);
                e.0.pick_wb.set(false);
                e.0.pick_focus.set(false);
                e.update_hint();
                e.rebuild_panel();
                e.0.overlay.queue_draw();
            }
        });
        let (w, c2) = (ed.weak(), c.clone());
        ed.add_updater(Rc::new(move || {
            if let Some(e) = w.up() {
                set_chip_text(&c2, &label(&e.params()));
            }
        }));
        chips.append(&c);
    }
    let hs = hscroll(&chips);
    root.append(&hs);
    // Keep the selected group chip in view.
    let group = ed.0.group.get();
    let idx = edit_groups().iter().position(|g| *g == group).unwrap_or(0);
    glib::idle_add_local_once(move || {
        if let Some(c) = (0..idx).try_fold(chips.first_child(), |c, _| Some(c.and_then(|c| c.next_sibling()))).flatten() {
            let adj = hs.hadjustment();
            let x = c.compute_point(&chips, &gtk::graphene::Point::new(0.0, 0.0)).map(|p| p.x() as f64).unwrap_or(0.0);
            if x + c.width() as f64 > adj.value() + adj.page_size() {
                adj.set_value(x - 20.0);
            }
        }
    });

    let col = column(20, 0);
    match group {
        Group::Curve => curve_panel(ed, &col),
        Group::Mixer => mixer_panel(ed, &col),
        g => {
            col.append(&group_tools(ed, g));
            let hdr_on = p.get(Param::HdrOn) >= 0.5;
            // HDR export and AI Denoise are photo-only.
            let list: Vec<Param> = slider_params(g).into_iter().filter(|q| (q.info().section != "HDR" || hdr_on) && *q != Param::AiDenoise).collect();
            param_sections(ed, &col, &list);
        }
    }
    let sw = scroll(&col);
    root.append(&sw);
    (root.upcast(), Some(sw))
}

fn group_tools(ed: &Ed, g: Group) -> gtk::Box {
    let b = gtk::Box::new(gtk::Orientation::Vertical, 0);
    let r = row(8);
    r.set_margin_top(4);
    match g {
        Group::Light => {
            let w = ed.weak();
            r.append(&button(t("Auto"), Some("lumenctrl-auto-awesome-symbolic"), "accent", move || {
                if let Some(e) = w.up() {
                    auto_tone(&e);
                }
            }));
            let m = mono_wrap(t("On-device · no AI service"));
            m.set_valign(gtk::Align::Center);
            r.append(&m);
            b.append(&r);
        }
        Group::Color => {
            let on = ed.0.pick_wb.get();
            let w = ed.weak();
            let btn = button(if on { t("Tap the photo") } else { t("Pick white balance") }, Some("color-select-symbolic"), "", move || {
                if let Some(e) = w.up() {
                    e.0.pick_wb.set(!e.0.pick_wb.get());
                    e.0.pick_focus.set(false);
                    e.update_hint();
                    e.rebuild_panel();
                }
            });
            if on {
                btn.add_css_class("vid-chip-on");
            }
            r.append(&btn);
            b.append(&r);
            b.append(&lut_tools(ed));
        }
        Group::Blur => {
            let mode = ed.params().get(Param::BlurMode);
            for (label, v, sel) in [(t("Radial"), 0.0, mode < 0.5), (t("Tilt-shift"), 1.0, mode >= 0.5)] {
                let w = ed.weak();
                r.append(&chip(label, sel, None, None, move || {
                    if let Some(e) = w.up() {
                        e.edit(t("Blur mode"), |p| p.with(Param::BlurMode, v));
                    }
                }));
            }
            let w = ed.weak();
            r.append(&chip(t("Set focus"), ed.0.pick_focus.get(), Some("find-location-symbolic"), None, move || {
                if let Some(e) = w.up() {
                    e.0.pick_focus.set(!e.0.pick_focus.get());
                    e.0.pick_wb.set(false);
                    e.update_hint();
                    e.rebuild_panel();
                    e.0.overlay.queue_draw();
                }
            }));
            b.append(&hscroll(&r));
        }
        _ => {}
    }
    b
}

/// Auto tone from the still frame on screen (autoTone).
fn auto_tone(ed: &Ed) {
    let Some(still) = ed.0.still.borrow().clone() else { return };
    let (tx, rx) = async_channel::bounded(1);
    std::thread::spawn(move || {
        let _ = tx.send_blocking(crate::edit::auto_tools::auto_tone(&still));
    });
    let w = ed.weak();
    glib::spawn_future_local(async move {
        let Ok(values) = rx.recv().await else { return };
        if let Some(e) = w.up() {
            e.edit(t("Auto"), |p| crate::edit::auto_tools::apply_values(p, &values));
        }
    });
}

fn mixer_panel(ed: &Ed, col: &gtk::Box) {
    let r = row(6);
    r.set_margin_top(4);
    r.set_margin_bottom(4);
    let p = ed.params();
    for (b, (name, _, swatch)) in MIX_BANDS.iter().enumerate() {
        let changed = (0..3).any(|k| p.get(Param::mixer(k, b)) != 0.0);
        let w = ed.weak();
        r.append(&chip(&format!("{}{}", t(name), if changed { " •" } else { "" }), ed.0.mix_band.get() == b, None, Some(*swatch), move || {
            if let Some(e) = w.up() {
                e.0.mix_band.set(b);
                e.rebuild_panel();
            }
        }));
    }
    col.append(&hscroll(&r));
    for k in 0..3 {
        col.append(&param_slider(ed, Param::mixer(k, ed.0.mix_band.get())));
    }
}

// ---------------- Curve ----------------

const CURVE_COLORS: [u32; 4] = [0, 0xFF5A5A, 0x4CD964, 0x5A8CFF];

fn curve_panel(ed: &Ed, col: &gtk::Box) {
    let r = row(6);
    let ch = ed.0.curve_channel.get();
    for (i, name) in [t("RGB"), t("Red"), t("Green"), t("Blue")].into_iter().enumerate() {
        let w = ed.weak();
        r.append(&chip(name, ch == i, None, if i == 0 { None } else { Some(CURVE_COLORS[i]) }, move || {
            if let Some(e) = w.up() {
                e.0.curve_channel.set(i);
                e.rebuild_panel();
            }
        }));
    }
    let spacer = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    spacer.set_hexpand(true);
    r.append(&spacer);
    let w = ed.weak();
    r.append(&button(t("Reset"), None, "ghost", move || {
        if let Some(e) = w.up() {
            e.edit(t("Reset curve"), |p| {
                let mut p = p.clone();
                p.curves = p.curves.with_channel(ch, IDENTITY_CURVE.to_vec());
                p
            });
        }
    }));
    col.append(&hscroll(&r));
    col.append(&curve_editor(ed, ch));
    let h = mono_wrap(t("Drag to shape · tap to add · double-tap a point to remove"));
    h.set_margin_top(6);
    col.append(&h);
    param_sections(ed, col, &slider_params(Group::Curve));
}

fn to_pt(x: f64, y: f64, w: f64, h: f64) -> CurvePoint {
    CurvePoint { x: (x / w).clamp(0.0, 1.0) as f32, y: (1.0 - y / h).clamp(0.0, 1.0) as f32 }
}

fn with_curve(p: &EditParams, ch: usize, pts: Vec<CurvePoint>) -> EditParams {
    let mut p = p.clone();
    p.curves = p.curves.with_channel(ch, pts);
    p
}

/// The point curve of one channel: drag to shape, tap to add, double-tap to remove (CurveEditor).
fn curve_editor(ed: &Ed, ch: usize) -> gtk::Widget {
    const PAD: f64 = 10.0;
    let frame = gtk::Box::new(gtk::Orientation::Vertical, 0);
    frame.add_css_class("vid-curve");
    frame.set_margin_top(8);
    let area = gtk::DrawingArea::new();
    area.set_content_height(180);
    area.set_hexpand(true);
    area.add_css_class("vid-accent");
    frame.append(&area);
    let w = ed.weak();
    area.set_draw_func(move |a, cr, width, height| {
        let Some(ed) = w.up() else { return };
        let pal = palette(a);
        let (w, h) = (width as f64 - 2.0 * PAD, height as f64 - 2.0 * PAD);
        cr.translate(PAD, PAD);
        set_color(cr, &pal.track);
        cr.set_line_width(1.0);
        for k in 1..=3 {
            let k = k as f64;
            cr.move_to(w * k / 4.0, 0.0);
            cr.line_to(w * k / 4.0, h);
            cr.move_to(0.0, h * k / 4.0);
            cr.line_to(w, h * k / 4.0);
        }
        let _ = cr.stroke();
        cr.set_source_rgba(pal.text.red() as f64, pal.text.green() as f64, pal.text.blue() as f64, 0.25);
        cr.move_to(0.0, h);
        cr.line_to(w, 0.0);
        let _ = cr.stroke();
        let color = if ch == 0 {
            pal.text
        } else {
            let c = CURVE_COLORS[ch];
            gtk::gdk::RGBA::new(((c >> 16) & 0xFF) as f32 / 255.0, ((c >> 8) & 0xFF) as f32 / 255.0, (c & 0xFF) as f32 / 255.0, 1.0)
        };
        let p = ed.params();
        let pts = p.curves.channel(ch).clone();
        let lut = crate::render::curve_lut::sample_spline(&pts);
        for (i, v) in lut.iter().enumerate() {
            let (x, y) = (i as f64 / 255.0 * w, h - *v as f64 * h);
            if i == 0 {
                cr.move_to(x, y);
            } else {
                cr.line_to(x, y);
            }
        }
        set_color(cr, &color);
        cr.set_line_width(2.5);
        let _ = cr.stroke();
        for q in &pts {
            let (x, y) = (q.x as f64 * w, h - q.y as f64 * h);
            set_color(cr, &color);
            cr.arc(x, y, 6.0, 0.0, std::f64::consts::TAU);
            let _ = cr.fill();
            cr.set_source_rgba(0.07, 0.07, 0.08, 1.0);
            cr.arc(x, y, 3.0, 0.0, std::f64::consts::TAU);
            let _ = cr.fill();
        }
    });
    let a2 = area.clone();
    ed.add_updater(Rc::new(move || a2.queue_draw()));

    let dragging = Rc::new(Cell::new(-1i32));
    let w = ed.weak();
    let a2 = area.clone();
    touch(&area, true, move |ev| {
        let Some(ed) = w.up() else { return };
        let (cw, chh) = ((a2.width() as f64 - 2.0 * PAD).max(1.0), (a2.height() as f64 - 2.0 * PAD).max(1.0));
        let params = ed.params();
        let list = params.curves.channel(ch).clone();
        match ev {
            Touch::Tap(x, y) => {
                let q = to_pt(x - PAD, y - PAD, cw, chh);
                if list.iter().any(|o| (o.x - q.x).abs() < 0.04) || list.len() >= 12 {
                    return;
                }
                let mut next = list.clone();
                next.push(q);
                ed.edit(t("Curve point"), |p| with_curve(p, ch, next));
            }
            Touch::DoubleTap(x, y) => {
                let q = to_pt(x - PAD, y - PAD, cw, chh);
                let Some(i) = (0..list.len()).min_by(|&a, &b| {
                    let da = (list[a].x - q.x).abs() + (list[a].y - q.y).abs();
                    let db = (list[b].x - q.x).abs() + (list[b].y - q.y).abs();
                    da.total_cmp(&db)
                }) else {
                    return;
                };
                if i == 0 || i == list.len() - 1 {
                    return;
                }
                let next: Vec<CurvePoint> = list.iter().enumerate().filter(|(k, _)| *k != i).map(|(_, o)| *o).collect();
                ed.edit(t("Remove curve point"), |p| with_curve(p, ch, next));
            }
            Touch::Start(x, y) => {
                let (x, y) = (x - PAD, y - PAD);
                let dist = |o: &CurvePoint| ((o.x as f64 * cw - x).powi(2) + ((1.0 - o.y as f64) * chh - y).powi(2)).sqrt();
                let near = (0..list.len()).min_by(|&a, &b| dist(&list[a]).total_cmp(&dist(&list[b])));
                let idx = match near {
                    Some(i) if dist(&list[i]) < 40.0 => i as i32,
                    _ => {
                        // Start a new point where the drag began.
                        let q = to_pt(x, y, cw, chh);
                        if list.len() < 12 && list.iter().all(|o| (o.x - q.x).abs() >= 0.04) {
                            let mut next = list.clone();
                            next.push(q);
                            next.sort_by(|a, b| a.x.total_cmp(&b.x));
                            let i = next.iter().position(|o| *o == q).map(|i| i as i32).unwrap_or(-1);
                            ed.set_live(with_curve(&params, ch, next), t("Curve"));
                            i
                        } else {
                            -1
                        }
                    }
                };
                dragging.set(idx);
            }
            Touch::Move(x, y, _, _) => {
                let d = dragging.get();
                if d < 0 || d as usize >= list.len() {
                    return;
                }
                let d = d as usize;
                let mut next = list.clone();
                let q = to_pt(x - PAD, y - PAD, cw, chh);
                let last = next.len() - 1;
                let lo = if d == 0 { 0.0 } else { next[d - 1].x + 0.02 };
                let hi = if d == last { 1.0 } else { next[d + 1].x - 0.02 };
                let nx = if d == 0 {
                    next[0].x
                } else if d == last {
                    next[last].x
                } else {
                    q.x.clamp(lo, hi.max(lo))
                };
                next[d] = CurvePoint { x: nx, y: q.y };
                ed.set_live(with_curve(&params, ch, next), t("Curve"));
            }
            Touch::End => {
                dragging.set(-1);
                ed.commit();
            }
        }
    });
    frame.upcast()
}

// ---------------- Crop ----------------

fn crop_panel(ed: &Ed) -> gtk::Box {
    let col = column(20, 8);
    let p = ed.params();
    let r = row(6);
    for (key, label, _) in ASPECTS.iter() {
        let w = ed.weak();
        r.append(&chip(t(label), p.crop_aspect == *key, None, None, move || {
            let Some(e) = w.up() else { return };
            let (sw, sh) = e.0.preview.source_size();
            if sw == 0 {
                return;
            }
            e.edit(&f("Aspect {x}", &[("x", &t(label))]), |p| {
                let fr = lock_ratio(key, geometry::frame_aspect(p, sw, sh));
                let mut p = p.clone();
                p.crop_aspect = key.to_string();
                p.crop = fit_crop(p.crop, fr);
                p
            });
        }));
    }
    col.append(&hscroll(&r));
    let r = row(6);
    r.set_margin_top(10);
    let w = ed.weak();
    r.append(&chip(t("Rotate"), false, Some("object-rotate-right-symbolic"), None, move || {
        if let Some(e) = w.up() {
            e.edit(t("Rotate"), |p| {
                let mut p = p.clone();
                p.quarter_turns = (p.quarter_turns + 1) % 4;
                p.crop = CropRect::FULL;
                p
            });
        }
    }));
    let w = ed.weak();
    r.append(&chip(t("Flip"), p.flip_h, Some("object-flip-horizontal-symbolic"), None, move || {
        if let Some(e) = w.up() {
            e.edit(t("Flip"), |p| {
                let mut p = p.clone();
                p.flip_h = !p.flip_h;
                p
            });
        }
    }));
    let w = ed.weak();
    r.append(&chip(t("Auto"), false, Some("lumenctrl-straighten-symbolic"), None, move || {
        if let Some(e) = w.up() {
            auto_straighten(&e);
        }
    }));
    let w = ed.weak();
    r.append(&chip(t("Reset"), false, None, None, move || {
        if let Some(e) = w.up() {
            e.edit(t("Reset geometry"), |p| p.reset_geometry());
        }
    }));
    col.append(&hscroll(&r));
    param_sections(ed, &col, &slider_params(Group::Geometry));
    col
}

fn auto_straighten(ed: &Ed) {
    let Some(still) = ed.0.still.borrow().clone() else { return };
    let p = ed.params();
    let (tx, rx) = async_channel::bounded(1);
    std::thread::spawn(move || {
        let _ = tx.send_blocking(crate::edit::auto_tools::auto_straighten(&still, &p));
    });
    let w = ed.weak();
    glib::spawn_future_local(async move {
        let Ok(angle) = rx.recv().await else { return };
        let Some(e) = w.up() else { return };
        match angle {
            None => e.toast(t("No clear horizon or verticals found")),
            Some(a) => e.edit(t("Auto straighten"), |p| p.with(Param::Straighten, a)),
        }
    });
}

// ---------------- Video ----------------

fn video_edit(ed: &Ed, label: &str, f: impl FnOnce(&mut crate::model::params::VideoEdit)) {
    ed.edit(label, |p| {
        let mut p = p.clone();
        f(&mut p.video);
        p
    });
}

/// Speed as Kotlin prints a Float ("0.5", "1.0", "2.0").
fn speed_text(s: f32) -> String {
    format!("{s:?}")
}

fn video_panel(ed: &Ed) -> gtk::Box {
    let col = gtk::Box::new(gtk::Orientation::Vertical, 10);
    col.set_margin_start(20);
    col.set_margin_end(20);
    col.set_margin_top(8);
    col.set_margin_bottom(8);
    let p = ed.params();
    let v = p.video.clone();
    let dur = ed.0.duration.get();
    let has_audio = ed.0.has_audio.get();

    let r = row(8);
    let m = mono_wrap(&f("Trim {x} – {y}", &[("x", &fmt_ms(v.trim_start_ms)), ("y", &fmt_ms(v.end(dur)))]));
    m.set_hexpand(true);
    m.set_valign(gtk::Align::Center);
    r.append(&m);
    let w = ed.weak();
    let reset = button(t("Reset trim"), None, "ghost", move || {
        if let Some(e) = w.up() {
            video_edit(&e, t("Reset trim"), |v| {
                v.trim_start_ms = 0;
                v.trim_end_ms = -1;
            });
        }
    });
    crate::ui::fit::button(&reset);
    r.append(&reset);
    crate::ui::fit::row(&r);
    col.append(&r);
    // The trim label follows the handles while they are dragged.
    let (w, m2) = (ed.weak(), m.clone());
    ed.add_updater(Rc::new(move || {
        if let Some(e) = w.up() {
            let v = e.params().video;
            controls::set_mono(&m2, &f("Trim {x} – {y}", &[("x", &fmt_ms(v.trim_start_ms)), ("y", &fmt_ms(v.end(e.0.duration.get())))]));
        }
    }));

    if has_audio {
        let r = row(12);
        let texts = gtk::Box::new(gtk::Orientation::Vertical, 2);
        texts.set_hexpand(true);
        let title = gtk::Label::new(Some(t("Sound")));
        title.set_xalign(0.0);
        let sub = gtk::Label::new(Some(if v.mute { t("Muted in preview and export") } else { t("Original audio") }));
        sub.set_xalign(0.0);
        sub.add_css_class("dim-label");
        sub.set_wrap(true);
        texts.append(&title);
        texts.append(&sub);
        r.append(&texts);
        let sw = gtk::Switch::builder().active(!v.mute).valign(gtk::Align::Center).tooltip_text(t("Sound")).build();
        let w = ed.weak();
        sw.connect_state_set(move |_, on| {
            crate::haptic::haptic(crate::app_id(), if on { crate::haptic::ON } else { crate::haptic::OFF });
            if let Some(e) = w.up() {
                // After the switch has finished its own handling.
                glib::idle_add_local_once(move || video_edit(&e, if on { t("Unmute") } else { t("Mute") }, |v| v.mute = !on));
            }
            glib::Propagation::Proceed
        });
        r.append(&sw);
        r.add_css_class("vid-row");
        col.append(&r);
    } else {
        col.append(&mono(t("No audio track")));
    }

    let r = flow();
    let l = mono(t("Speed"));
    l.set_margin_end(6);
    l.set_valign(gtk::Align::Center);
    r.append(&l);
    for s in SPEEDS {
        let label = format!("{}×", if s == 0.5 { crate::i18n::decimal("0.5") } else { (s as i32).to_string() });
        let w = ed.weak();
        r.append(&chip(&label, v.speed == s, None, None, move || {
            if let Some(e) = w.up() {
                video_edit(&e, &f("Speed {x}×", &[("x", &crate::i18n::decimal(&speed_text(s)))]), |v| v.speed = s);
            }
        }));
    }
    col.append(&r);
    if v.speed != 1.0 && has_audio {
        col.append(&mono_wrap(t("Audio is left out at other speeds")));
    }

    let l = mono(t("Music"));
    l.set_margin_top(4);
    col.append(&l);
    if v.music_id.is_none() {
        let w = ed.weak();
        let b = button(t("Add music"), Some("audio-x-generic-symbolic"), "", move || {
            if let Some(e) = w.up() {
                e.pick_music();
            }
        });
        b.set_halign(gtk::Align::Start);
        col.append(&b);
        col.append(&mono_wrap(t("Pick a song or sound from your phone. It starts with the clip and fades out at its end.")));
    } else {
        let name = gtk::Label::new(Some(v.music_name.as_deref().unwrap_or(t("Music"))));
        name.set_xalign(0.0);
        name.set_wrap(true);
        col.append(&name);
        let (w1, w2, w3, w4) = (ed.weak(), ed.weak(), ed.weak(), ed.weak());
        let (s, up) = slider(SliderSpec {
            label: t("Music volume").to_string(),
            min: 0.0,
            max: 1.0,
            origin: 0.0,
            hue: false,
            value: Box::new(move || w1.up().map(|e| e.params().video.music_volume).unwrap_or(0.8)),
            text: Box::new(|x| format!("{}", (x * 100.0) as i32)),
            changed: Box::new(|x| x != 0.8),
            on_change: Box::new(move |x| {
                if let Some(e) = w2.up() {
                    let mut p = e.params();
                    p.video.music_volume = x;
                    e.set_live(p, t("Music volume"));
                }
            }),
            on_done: Box::new(move || {
                if let Some(e) = w3.up() {
                    e.commit();
                }
            }),
            on_reset: Box::new(move || {
                if let Some(e) = w4.up() {
                    video_edit(&e, t("Music volume"), |v| v.music_volume = 0.8);
                }
            }),
        });
        ed.add_updater(up);
        col.append(&s);
        let r = row(8);
        let w = ed.weak();
        r.append(&button(t("Change music"), Some("audio-x-generic-symbolic"), "", move || {
            if let Some(e) = w.up() {
                e.pick_music();
            }
        }));
        let w = ed.weak();
        r.append(&button(t("Remove music"), None, "ghost", move || {
            if let Some(e) = w.up() {
                e.remove_music();
            }
        }));
        col.append(&r);
        col.append(&mono_wrap(if v.mute || !has_audio || v.speed != 1.0 { t("In the export you hear only the music") } else { t("In the export the music is mixed with the video's own sound") }));
    }
    col
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn speed_labels_like_kotlin() {
        assert_eq!(speed_text(0.5), "0.5");
        assert_eq!(speed_text(1.0), "1.0");
        assert_eq!(speed_text(2.0), "2.0");
    }

    #[test]
    fn groups_and_sliders() {
        let g = edit_groups();
        assert_eq!(g.len(), 9);
        assert!(!g.contains(&Group::Geometry));
        let mut p = EditParams::default();
        assert!(!group_changed(&p, Group::Light));
        p.set(Param::Exposure, 0.5);
        assert!(group_changed(&p, Group::Light));
        p.curves = p.curves.with_channel(0, vec![CurvePoint { x: 0.0, y: 0.1 }, CurvePoint { x: 1.0, y: 1.0 }]);
        assert!(group_changed(&p, Group::Curve));
        // Hidden params (HDR on, blur focus, LUT amount) are not sliders.
        assert!(!slider_params(Group::Light).contains(&Param::HdrOn));
        assert!(!slider_params(Group::Color).contains(&Param::LutAmount));
        assert_eq!(slider_params(Group::Geometry).len(), 7);
    }

    #[test]
    fn imports_cube_luts() {
        let _g = crate::data::catalog::TEST_ENV.lock().unwrap_or_else(|e| e.into_inner());
        let d = crate::video::testclip::dir();
        unsafe { std::env::set_var("LUMENCTRL_DATA", &d) };
        let f = d.join("Teal.cube");
        let mut text = String::from("LUT_3D_SIZE 2\n");
        for b in 0..2 {
            for g in 0..2 {
                for r in 0..2 {
                    text += &format!("{r} {g} {b}\n");
                }
            }
        }
        std::fs::write(&f, &text).unwrap();
        let info = import_lut(&f).expect("lut");
        assert_eq!(info.name, "Teal");
        assert!(crate::data::luts::list().iter().any(|l| l.id == info.id));
        let bad = d.join("bad.cube");
        std::fs::write(&bad, "hello").unwrap();
        let e = import_lut(&bad).unwrap_err();
        assert!(e.starts_with("Not a usable 3D LUT"), "{e}");
        crate::unhook!("LUMENCTRL_DATA");
        let _ = std::fs::remove_dir_all(d);
    }
}
