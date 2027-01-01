// SPDX-License-Identifier: GPL-3.0-only
//! Edit (Panels.kt EditPanel): the groups of model::params (Light, Curve, Color, Mixer, Grading,
//! Effects, Detail, Optics, Blur) with their sliders in sections, and each group's tools: Auto and
//! HDR (Light), the white-balance eyedropper and LUTs (Color), the blur mode and focus point
//! (Blur), AI Denoise (Detail); the colour mixer's 8 bands × hue / saturation / luminance.

use gtk::prelude::*;

use super::controls::{self, Slider, SliderSpec};
use super::vm::Vm;
use super::{Editor, Panel, UiState};
use crate::ai::denoiser::Model;
use crate::i18n::{f, t};
use crate::model::params::{EditParams, Fmt, Group, MIX_BANDS, Param};

/// The groups shown in Edit (Geometry lives in Crop).
fn edit_groups() -> impl Iterator<Item = Group> {
    Group::ALL.into_iter().filter(|g| *g != Group::Geometry)
}

/// Params shown as sliders for a group (hidden ones excluded).
pub fn slider_params(group: Group) -> Vec<Param> {
    Param::ALL.iter().copied().filter(|p| p.info().group == group && p.info().ui).collect()
}

fn group_changed(p: &EditParams, g: Group) -> bool {
    Param::ALL.iter().any(|q| q.info().group == g && q.info().ui && p.get(*q) != q.default()) || (g == Group::Curve && !p.curves.is_identity())
}

pub fn key(_ed: &Editor, st: &UiState, vm: &Vm) -> String {
    let p = vm.params();
    let dots: String = edit_groups().map(|g| if group_changed(p, g) { '1' } else { '0' }).collect();
    let bands: String = (0..8).map(|b| if (0..3).any(|k| p.get(Param::mixer(k, b)) != 0.0) { '1' } else { '0' }).collect();
    let luts: Vec<String> = vm.luts.iter().map(|l| format!("{}={}", l.id, l.name)).collect();
    format!(
        "{:?}|{dots}|{}|{}|{}|{:?}|{:?}|{}|{}|{}|{}|{}|{bands}|{}|{}|{}",
        st.group,
        p.get(Param::HdrOn) >= 0.5,
        vm.denoised.is_some(),
        vm.denoise_progress.is_some(),
        vm.denoise_model,
        p.lut,
        luts.join(","),
        st.pick_white_balance,
        st.pick_focus,
        p.get(Param::BlurMode) >= 0.5,
        st.viz_hdr,
        st.mix_band,
        st.curve_channel,
        vm.source_gain.is_some(),
    )
}

/// A slider for one param (ParamSlider): live while dragging, a history step on release,
/// double-tap to reset. Registers its sync with the panel.
pub fn param_slider(ed: &Editor, panel: &mut Panel, p: Param) -> Slider {
    let info = p.info();
    let v = ed.params().get(p);
    let (w1, w2, w3) = (ed.downgrade(), ed.downgrade(), ed.downgrade());
    let s = Slider::new(
        SliderSpec { label: t(info.label).to_string(), min: info.min, max: info.max, value: v, changed: v != info.default, hue: info.fmt == Fmt::Hue },
        move |v| crate::i18n::decimal(&p.format(v)),
        move |v| {
            if let Some(ed) = w1.upgrade() {
                ed.set_live(p, v);
            }
        },
        move || {
            if let Some(ed) = w2.upgrade() {
                ed.commit();
            }
        },
        move || {
            if let Some(ed) = w3.upgrade() {
                ed.reset(p);
            }
        },
    );
    let s2 = s.clone();
    panel.sync(move |_, e| {
        let v = e.get(p);
        s2.set(v, v != p.default());
    });
    s
}

/// Sliders with section headers, e.g. Effects -> Presence / Vignette / Grain / Glow.
pub fn param_sections(ed: &Editor, panel: &mut Panel, col: &gtk::Box, params: &[Param]) {
    let mut last: Option<&str> = None;
    for &p in params {
        let sec = p.info().section;
        if last != Some(sec) {
            col.append(&controls::section(t(sec)));
            last = Some(sec);
        }
        col.append(&param_slider(ed, panel, p).root);
    }
}

pub fn build(ed: &Editor) -> Panel {
    let st = ed.st().clone();
    let root = controls::vbox(0);
    let mut panel = Panel::new(&root);
    let p = ed.params();
    let chips = controls::hbox(6);
    chips.set_margin_start(20);
    chips.set_margin_end(20);
    chips.set_margin_top(8);
    chips.set_margin_bottom(8);
    for g in edit_groups() {
        let label = format!("{}{}", t(g.label()), if group_changed(&p, g) { " •" } else { "" });
        let w = ed.downgrade();
        chips.append(&controls::chip(&label, st.group == g, None, None, move || {
            if let Some(ed) = w.upgrade() {
                ed.set_st(|s| {
                    s.group = g;
                    s.pick_white_balance = false;
                    s.pick_focus = false;
                });
            }
        }));
    }
    let chip_scroll = controls::chip_scroller(&chips);
    root.append(&chip_scroll);
    // Keep the chosen group's chip in view.
    {
        let idx = edit_groups().position(|g| g == st.group).unwrap_or(0);
        let sc = chip_scroll.clone();
        let chips = chips.clone();
        gtk::glib::idle_add_local_once(move || {
            let mut c = chips.first_child();
            for _ in 0..idx {
                c = c.and_then(|w| w.next_sibling());
            }
            if let Some(c) = c {
                let x = c.compute_point(&chips, &gtk::graphene::Point::new(0.0, 0.0)).map(|p| p.x() as f64).unwrap_or(0.0);
                let adj = sc.hadjustment();
                if x + c.width() as f64 > adj.value() + adj.page_size() || x < adj.value() {
                    adj.set_value((x - 20.0).max(0.0));
                }
            }
        });
    }

    let col = controls::column();
    let scroll = controls::scroller(&col);
    root.append(&scroll);
    panel.scroll = Some(scroll);
    match st.group {
        Group::Curve => super::curve::build_into(ed, &mut panel, &col),
        Group::Mixer => mixer(ed, &mut panel, &col),
        g => {
            group_tools(ed, &mut panel, &col);
            let hdr_on = p.get(Param::HdrOn) >= 0.5;
            let has_dn = ed.vm().denoised.is_some();
            let list: Vec<Param> = slider_params(g).into_iter().filter(|q| (q.info().section != "HDR" || hdr_on) && (*q != Param::AiDenoise || has_dn)).collect();
            param_sections(ed, &mut panel, &col, &list);
        }
    }
    panel
}

fn tools_row() -> adw::WrapBox {
    let r = controls::wrap_row(8);
    r.set_margin_top(4);
    r
}

fn group_tools(ed: &Editor, panel: &mut Panel, col: &gtk::Box) {
    let st = ed.st().clone();
    let p = ed.params();
    match st.group {
        Group::Light => {
            let row = tools_row();
            let w = ed.downgrade();
            row.append(&controls::button(t("Auto"), Some("lumenctrl-magic-symbolic"), true, false, move || {
                if let Some(ed) = w.upgrade() {
                    ed.auto_tone();
                }
            }));
            let l = controls::mono(t("On-device · no AI service"), false);
            l.set_valign(gtk::Align::Center);
            l.set_hexpand(true);
            row.append(&l);
            col.append(&row);
            hdr_tools(ed, col);
        }
        Group::Color => {
            let row = tools_row();
            let w = ed.downgrade();
            let b = controls::button(
                if st.pick_white_balance { t("Tap the photo") } else { t("Pick white balance") },
                Some("color-select-symbolic"),
                false,
                false,
                move || {
                    if let Some(ed) = w.upgrade() {
                        ed.set_st(|s| s.pick_white_balance = !s.pick_white_balance);
                    }
                },
            );
            if st.pick_white_balance {
                b.add_css_class("on");
            }
            row.append(&b);
            col.append(&row);
            lut_tools(ed, panel, col);
        }
        Group::Blur => {
            let row = tools_row();
            let tilt = p.get(Param::BlurMode) >= 0.5;
            for (label, mode, on) in [(t("Radial"), 0.0, !tilt), (t("Tilt-shift"), 1.0, tilt)] {
                let w = ed.downgrade();
                row.append(&controls::chip(label, on, None, None, move || {
                    if let Some(ed) = w.upgrade() {
                        ed.edit(t("Blur mode"), |e| e.with(Param::BlurMode, mode));
                    }
                }));
            }
            let w = ed.downgrade();
            row.append(&controls::chip(t("Set focus"), st.pick_focus, Some("find-location-symbolic"), None, move || {
                if let Some(ed) = w.upgrade() {
                    ed.set_st(|s| s.pick_focus = !s.pick_focus);
                }
            }));
            col.append(&row);
        }
        Group::Detail => denoise_tools(ed, panel, col),
        _ => {}
    }
}

/// HDR on/off and Visualize, plus what the source and screen support. Phone screens on Linux are
/// SDR (no HDR output in GTK there), so Android's HDR view is not offered; Visualize shows where
/// the picture goes brighter than SDR white, and Ultra HDR export carries the HDR.
fn hdr_tools(ed: &Editor, col: &gtk::Box) {
    let st = ed.st().clone();
    let on = ed.params().get(Param::HdrOn) >= 0.5;
    let b = controls::vbox(6);
    b.set_margin_top(10);
    let row = controls::hbox(6);
    let w = ed.downgrade();
    row.append(&controls::chip(t("HDR"), on, None, None, move || {
        let Some(ed) = w.upgrade() else { return };
        if on {
            ed.set_st_quiet(|s| s.viz_hdr = false);
        }
        ed.edit(if on { t("HDR off") } else { t("HDR on") }, |e| e.with(Param::HdrOn, if on { 0.0 } else { 1.0 }));
    }));
    if on {
        let w = ed.downgrade();
        row.append(&controls::chip(t("Visualize"), st.viz_hdr, None, None, move || {
            if let Some(ed) = w.upgrade() {
                ed.set_st(|s| s.viz_hdr = !s.viz_hdr);
            }
        }));
    }
    b.append(&row);
    let gain = ed.vm().source_gain.as_ref().map(|g| g.full_ratio);
    let mut parts = vec![];
    if let Some(r) = gain {
        parts.push(f("Ultra HDR source · up to {x}×", &[("x", &crate::i18n::one_decimal(r as f64))]));
    }
    parts.push(t("SDR screen").to_string());
    b.append(&controls::mono(&parts.join(" · "), gain.is_some()));
    col.append(&b);
}

/// LUT picker in Edit > Color: your imported .cube LUTs, import, amount, rename and delete.
fn lut_tools(ed: &Editor, panel: &mut Panel, col: &gtk::Box) {
    let current = ed.params().lut;
    let luts = ed.vm().luts.clone();
    let info = luts.iter().find(|l| Some(&l.id) == current.as_ref()).cloned();
    let b = controls::vbox(6);
    b.set_margin_top(12);
    let l = controls::mono(t("LUT"), false);
    l.set_margin_start(4);
    b.append(&l);
    let flow = gtk::FlowBox::builder().selection_mode(gtk::SelectionMode::None).column_spacing(8).row_spacing(8).homogeneous(false).max_children_per_line(12).build();
    let w = ed.downgrade();
    let has = current.is_some();
    flow.append(&controls::chip(t("None"), !has, None, None, move || {
        if let Some(ed) = w.upgrade() {
            if has {
                ed.set_lut(None);
            }
        }
    }));
    for l in &luts {
        let (w, id) = (ed.downgrade(), l.id.clone());
        let on = current.as_deref() == Some(l.id.as_str());
        flow.append(&controls::chip(&l.name, on, None, None, move || {
            if let Some(ed) = w.upgrade() {
                if !on {
                    ed.set_lut(Some(&id));
                }
            }
        }));
    }
    let w = ed.downgrade();
    flow.append(&controls::chip(t("Import .cube"), false, Some("list-add-symbolic"), None, move || {
        let Some(ed) = w.upgrade() else { return };
        let filter = gtk::FileFilter::new();
        filter.set_name(Some(".cube"));
        filter.add_pattern("*.cube");
        filter.add_pattern("*.CUBE");
        let all = gtk::FileFilter::new();
        all.set_name(Some(t("All")));
        all.add_pattern("*");
        let filters = gtk::gio::ListStore::new::<gtk::FileFilter>();
        filters.append(&filter);
        filters.append(&all);
        let dlg = gtk::FileDialog::builder().title(t("Import .cube")).filters(&filters).modal(true).build();
        crate::data::lock::expect_return();
        let w = ed.downgrade();
        dlg.open(Some(ed.app().window().widget()), gtk::gio::Cancellable::NONE, move |r| {
            if let (Ok(file), Some(ed)) = (r, w.upgrade()) {
                ed.import_lut(file);
            }
        });
    }));
    b.append(&flow);
    if current.is_some() && info.is_none() {
        b.append(&controls::mono(t("The LUT this edit used was deleted"), false));
    }
    if let Some(info) = info {
        b.append(&param_slider(ed, panel, Param::LutAmount).root);
        let row = controls::hbox(8);
        let (w, id, name) = (ed.downgrade(), info.id.clone(), info.name.clone());
        row.append(&controls::button(t("Rename"), None, false, true, move || {
            let Some(ed) = w.upgrade() else { return };
            let (w, id) = (ed.downgrade(), id.clone());
            controls::text_dialog(&ed.widget(), t("Rename LUT"), &name, t("Rename"), None, Some(60), move |n| {
                if let Some(ed) = w.upgrade() {
                    ed.rename_lut(&id, &n);
                }
            });
        }));
        let (w, id, name) = (ed.downgrade(), info.id.clone(), info.name.clone());
        row.append(&controls::button(t("Delete LUT"), Some("edit-delete-symbolic"), false, true, move || {
            let Some(ed) = w.upgrade() else { return };
            let (w, id) = (ed.downgrade(), id.clone());
            crate::ui::widgets::confirm(
                &ed.widget(),
                &f("Delete \"{x}\"?", &[("x", &name)]),
                t("Photos and videos that use it lose that look. The LUT is deleted for good."),
                t("Delete"),
                true,
                move || {
                    if let Some(ed) = w.upgrade() {
                        ed.delete_lut(&id);
                    }
                },
            );
        }));
        b.append(&row);
    } else if luts.is_empty() {
        let l = controls::mono(t("Import a 3D LUT (.cube file) from a colour-grading app or LUT pack to use its look here."), false);
        l.set_margin_start(4);
        b.append(&l);
    }
    col.append(&b);
}

/// AI Denoise: pick a model and run it once; the Amount slider then blends it in live.
fn denoise_tools(ed: &Editor, panel: &mut Panel, col: &gtk::Box) {
    let (progress, model, has_dn) = {
        let vm = ed.vm();
        (vm.denoise_progress, vm.denoise_model, vm.denoised.is_some())
    };
    let b = controls::vbox(8);
    b.set_margin_top(6);
    b.append(&controls::mono(t("AI DENOISE"), false));
    if progress.is_some() {
        let row = controls::hbox(10);
        let bar = controls::progress();
        let pct = controls::mono("0%", false);
        pct.set_hexpand(false);
        pct.set_wrap(false);
        pct.set_width_chars(4);
        row.append(&bar);
        row.append(&pct);
        let w = ed.downgrade();
        row.append(&controls::button(t("Cancel"), None, false, false, move || {
            if let Some(ed) = w.upgrade() {
                ed.cancel_denoise();
            }
        }));
        b.append(&row);
        b.append(&controls::mono(&f("{x} model · on device · keep the editor open", &[("x", &model.map(|m| m.label()).unwrap_or(""))]), false));
        panel.sync(move |ed, _| {
            let p = ed.vm().denoise_progress.unwrap_or(0.0);
            bar.set_fraction(p as f64);
            pct.set_text(&format!("{}%", (p * 100.0) as i32));
        });
    } else {
        let row = controls::hbox(8);
        let w = ed.downgrade();
        row.append(&controls::button(if has_dn { t("Redo · Quality") } else { t("Quality") }, Some("lumenctrl-magic-symbolic"), true, false, move || {
            if let Some(ed) = w.upgrade() {
                ed.run_denoise(Model::Quality);
            }
        }));
        let w = ed.downgrade();
        row.append(&controls::button(if has_dn { t("Redo · Fast") } else { t("Fast") }, None, false, false, move || {
            if let Some(ed) = w.upgrade() {
                ed.run_denoise(Model::Fast);
            }
        }));
        if has_dn {
            let w = ed.downgrade();
            row.append(&controls::button(t("Remove"), None, false, false, move || {
                if let Some(ed) = w.upgrade() {
                    ed.remove_denoise();
                }
            }));
        }
        b.append(&row);
        b.append(&controls::mono(
            if has_dn { t("Denoised base ready · blend it with Amount") } else { t("NAFNet (Quality) or U-Net (Fast) · runs offline, up to 4096 px") },
            has_dn,
        ));
    }
    col.append(&b);
}

fn mixer(ed: &Editor, panel: &mut Panel, col: &gtk::Box) {
    let st = ed.st().clone();
    let p = ed.params();
    let row = controls::hbox(6);
    row.set_margin_top(4);
    row.set_margin_bottom(4);
    for (b, (name, _, swatch)) in MIX_BANDS.iter().enumerate() {
        let changed = (0..3).any(|k| p.get(Param::mixer(k, b)) != 0.0);
        let label = format!("{}{}", t(name), if changed { " •" } else { "" });
        let w = ed.downgrade();
        row.append(&controls::chip(&label, st.mix_band == b, None, Some(*swatch), move || {
            if let Some(ed) = w.upgrade() {
                ed.set_st(|s| s.mix_band = b);
            }
        }));
    }
    col.append(&controls::chip_scroller(&row));
    for k in 0..3 {
        col.append(&param_slider(ed, panel, Param::mixer(k, st.mix_band)).root);
    }
}
