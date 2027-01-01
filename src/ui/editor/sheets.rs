// SPDX-License-Identifier: GPL-3.0-only
//! The editor's sheets (ui/editor/Sheets.kt): Versions (save snapshots of the edit and switch
//! between them), History (tap a step to go back to it) and Info (the photo's facts).

use adw::prelude::*;

use super::controls;
use super::Editor;
use crate::i18n::{f, t};

fn date_time(ms: i64) -> String {
    gtk::glib::DateTime::from_unix_local(ms / 1000)
        .ok()
        .map(|d| crate::i18n::format_date(&d, "%e %b %Y, %H:%M").trim().to_string())
        .unwrap_or_default()
}

fn content() -> gtk::Box {
    let b = controls::vbox(12);
    b.set_margin_start(20);
    b.set_margin_end(20);
    b.set_margin_top(8);
    b.set_margin_bottom(20);
    b
}

pub fn versions(ed: &Editor) {
    let b = content();
    b.append(&controls::muted(t("Save snapshots of this edit and switch between them. Restoring is undoable.")));
    let list = controls::vbox(8);
    let dialog: std::rc::Rc<std::cell::RefCell<Option<adw::Dialog>>> = Default::default();
    let fill: std::rc::Rc<dyn Fn()> = {
        let (w, list, dialog) = (ed.downgrade(), list.clone(), dialog.clone());
        std::rc::Rc::new(move || fill_versions(&w, &list, &dialog))
    };
    let w = ed.downgrade();
    let f2 = fill.clone();
    let save = controls::button(t("Save current as version"), Some("list-add-symbolic"), true, false, move || {
        if let Some(ed) = w.upgrade() {
            ed.save_version();
            f2();
        }
    });
    save.set_halign(gtk::Align::Start);
    b.append(&save);
    b.append(&list);
    fill();
    let d = crate::ui::widgets::sheet(&ed.widget(), t("Versions"), &b);
    dialog.replace(Some(d));
}

fn fill_versions(w: &super::WeakEditor, list: &gtk::Box, dialog: &std::rc::Rc<std::cell::RefCell<Option<adw::Dialog>>>) {
    let Some(ed) = w.upgrade() else { return };
    crate::ui::widgets::clear(list);
    let versions = ed.vm().versions.clone();
    if versions.is_empty() {
        list.append(&controls::mono(t("No saved versions yet"), false));
    }
    for v in versions {
        let row = controls::hbox(6);
        row.add_css_class("ed-card");
        row.add_css_class("ed-version");
        let text = controls::vbox(2);
        text.set_hexpand(true);
        let name = gtk::Label::new(Some(&v.name));
        name.set_xalign(0.0);
        text.append(&name);
        text.append(&controls::mono(&date_time(v.created_at), false));
        let open = gtk::Button::builder().child(&text).css_classes(["flat"]).hexpand(true).build();
        let (w2, v2, d2) = (w.clone(), v.clone(), dialog.clone());
        open.connect_clicked(move |_| {
            if let Some(ed) = w2.upgrade() {
                ed.restore_version(&v2);
            }
            let d_now = d2.borrow().clone();
            if let Some(d) = d_now.as_ref() {
                d.close();
            }
        });
        row.append(&open);
        let del = gtk::Button::from_icon_name("edit-delete-symbolic");
        del.add_css_class("flat");
        del.set_valign(gtk::Align::Center);
        del.set_tooltip_text(Some(&f("Delete {x}", &[("x", &v.name)])));
        let (w2, l2, d2) = (w.clone(), list.clone(), dialog.clone());
        del.connect_clicked(move |_| {
            if let Some(ed) = w2.upgrade() {
                ed.delete_version(&v);
            }
            fill_versions(&w2, &l2, &d2);
        });
        row.append(&del);
        list.append(&row);
    }
}

pub fn history(ed: &Editor) {
    let b = content();
    let hist = ed.vm().hist.history();
    if hist.is_empty() {
        b.append(&controls::mono(t("No changes in this session"), false));
    }
    let list = gtk::ListBox::new();
    list.add_css_class("ed-history");
    list.set_selection_mode(gtk::SelectionMode::None);
    let row = |num: String, label: &str, current: bool| {
        let r = controls::hbox(14);
        r.set_margin_top(14);
        r.set_margin_bottom(14);
        let short = |text: &str, on: bool| {
            let m = controls::mono(text, on);
            m.set_wrap(false);
            m
        };
        r.append(&short(&num, current));
        let l = gtk::Label::new(Some(label));
        l.set_xalign(0.0);
        l.set_hexpand(true);
        l.set_wrap(true);
        if !current {
            l.add_css_class("dim-label");
        }
        r.append(&l);
        if current {
            r.append(&short(t("Current"), true));
        }
        let lr = gtk::ListBoxRow::new();
        lr.set_child(Some(&r));
        lr.set_activatable(true);
        lr
    };
    list.append(&row("00".into(), t("Opened"), false));
    let n = hist.len();
    for (i, label) in hist.iter().enumerate() {
        list.append(&row(format!("{:02}", i + 1), label, i + 1 == n));
    }
    b.append(&list);
    b.append(&controls::mono(t("Tap a step to go back to it"), false));
    let d = crate::ui::widgets::sheet(&ed.widget(), t("History"), &b);
    let w = ed.downgrade();
    list.connect_row_activated(move |_, r| {
        if let Some(ed) = w.upgrade() {
            ed.undo_to(r.index().max(0) as usize);
        }
        d.close();
    });
}

pub fn info(ed: &Editor) {
    let m = ed.photo().meta.clone();
    let b = content();
    let title = gtk::Label::new(Some(&m.name));
    title.add_css_class("title-3");
    title.set_xalign(0.0);
    title.set_wrap(true);
    title.set_wrap_mode(gtk::pango::WrapMode::WordChar);
    b.append(&title);
    // Fresh facts from the file where the library's are missing.
    let fresh = crate::media::exif::photo_info(&ed.photo().original);
    let camera = m.camera.clone().or_else(|| fresh.as_ref().and_then(|i| i.camera.clone()));
    let lens = m.lens.clone().or_else(|| fresh.as_ref().and_then(|i| i.lens.clone()));
    let exposure: Vec<String> = [m.shutter.as_deref().map(crate::i18n::decimal), m.aperture.as_deref().map(crate::i18n::decimal), m.iso.clone(), m.focal.clone()].into_iter().flatten().collect();
    let mut rows: Vec<(&str, String)> = vec![
        (t("Taken"), m.taken_at.map(date_time).unwrap_or_else(|| t("Unknown").to_string())),
        (t("Imported"), date_time(m.imported_at)),
    ];
    if let Some(c) = camera {
        rows.push((t("Camera"), c));
    }
    if let Some(l) = lens {
        rows.push((t("Lens"), l));
    }
    if !exposure.is_empty() {
        rows.push((t("Exposure"), exposure.join(" · ")));
    }
    if m.width > 0 {
        rows.push((t("Size"), format!("{} × {} · {} MP", m.width, m.height, crate::i18n::one_decimal(m.width as f64 * m.height as f64 / 1e6))));
    }
    rows.push((t("File"), format!("{} MB", crate::i18n::one_decimal(m.bytes as f64 / 1e6))));
    rows.push((t("Rating"), if m.rating == 0 { t("None").to_string() } else { "★".repeat(m.rating.clamp(0, 5) as usize) }));
    rows.push((
        t("Flag"),
        match m.flag {
            1 => t("Pick").to_string(),
            -1 => t("Reject").to_string(),
            _ => t("None").to_string(),
        },
    ));
    let card = controls::vbox(0);
    card.add_css_class("ed-card");
    for (k, v) in rows {
        let r = controls::hbox(8);
        r.set_margin_start(16);
        r.set_margin_end(16);
        r.set_margin_top(10);
        r.set_margin_bottom(10);
        r.set_homogeneous(false);
        let kl = controls::mono(k, false);
        kl.set_width_chars(10);
        kl.set_valign(gtk::Align::Start);
        r.append(&kl);
        let vl = gtk::Label::new(Some(&v));
        vl.set_xalign(0.0);
        vl.set_hexpand(true);
        vl.set_wrap(true);
        vl.set_wrap_mode(gtk::pango::WrapMode::WordChar);
        vl.add_css_class("ed-info-value");
        vl.set_selectable(true);
        r.append(&vl);
        card.append(&r);
    }
    b.append(&card);
    b.append(&controls::mono(t("Stored privately on this device · originals untouched"), false));
    crate::ui::widgets::sheet(&ed.widget(), t("Info"), &b);
}
