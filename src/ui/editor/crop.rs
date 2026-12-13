// SPDX-License-Identifier: GPL-3.0-only
//! Crop (Panels.kt CropPanel): aspect locks, rotate 90°, flip, auto straighten, reset, and the
//! Geometry sliders (straighten, vertical / horizontal perspective, aspect, scale, offsets). The
//! frame itself is dragged on the picture (image_area).

use gtk::prelude::*;

use super::controls;
use super::edit_panel::{param_sections, slider_params};
use super::geom::{fit_crop, lock_ratio};
use super::vm::Vm;
use super::{Editor, Panel};
use crate::i18n::{f, t};
use crate::model::params::{ASPECTS, CropRect, Group};
use crate::render::geometry;

pub fn key(vm: &Vm) -> String {
    let p = vm.params();
    format!("{}|{}", p.crop_aspect, p.flip_h)
}

pub fn build(ed: &Editor) -> Panel {
    let p = ed.params();
    let col = controls::column();
    col.set_margin_top(8);
    let scroll = controls::scroller(&col);
    let mut panel = Panel::new(&scroll);
    panel.scroll = Some(scroll.clone());

    let row = controls::hbox(6);
    for (key, label, ratio) in ASPECTS {
        let w = ed.downgrade();
        row.append(&controls::chip(t(label), p.crop_aspect == key, None, None, move || {
            let Some(ed) = w.upgrade() else { return };
            let (sw, sh) = ed.preview().source_size();
            if sw == 0 {
                return;
            }
            ed.edit(&f("Aspect {x}", &[("x", &t(label))]), |e| {
                let fr = lock_ratio(ratio, geometry::frame_aspect(e, sw, sh));
                let mut n = e.clone();
                n.crop_aspect = key.to_string();
                n.crop = fit_crop(e.crop, fr);
                n
            });
        }));
    }
    col.append(&controls::chip_scroller(&row));

    let row = controls::hbox(6);
    row.set_margin_top(10);
    let w = ed.downgrade();
    row.append(&controls::chip(t("Rotate"), false, Some("object-rotate-right-symbolic"), None, move || {
        if let Some(ed) = w.upgrade() {
            ed.edit(t("Rotate"), |e| {
                let mut n = e.clone();
                n.quarter_turns = (e.quarter_turns + 1) % 4;
                n.crop = CropRect::FULL;
                n
            });
        }
    }));
    let w = ed.downgrade();
    row.append(&controls::chip(t("Flip"), p.flip_h, Some("object-flip-horizontal-symbolic"), None, move || {
        if let Some(ed) = w.upgrade() {
            ed.edit(t("Flip"), |e| {
                let mut n = e.clone();
                n.flip_h = !e.flip_h;
                n
            });
        }
    }));
    let w = ed.downgrade();
    row.append(&controls::chip(t("Auto"), false, Some("lumenctrl-straighten-symbolic"), None, move || {
        if let Some(ed) = w.upgrade() {
            ed.auto_straighten();
        }
    }));
    let w = ed.downgrade();
    row.append(&controls::chip(t("Reset"), false, None, None, move || {
        if let Some(ed) = w.upgrade() {
            ed.edit(t("Reset geometry"), |e| e.reset_geometry());
        }
    }));
    col.append(&controls::chip_scroller(&row));
    param_sections(ed, &mut panel, &col, &slider_params(Group::Geometry));
    panel
}
