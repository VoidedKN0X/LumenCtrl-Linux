// SPDX-License-Identifier: GPL-3.0-only
//! The export sheet (ui/ExportSheet.kt), for one photo from the editor or many from the library:
//! format (formats this system can't write are hidden, as Android hides AVIF without an AV1
//! encoder), quality, long edge, metadata policy, watermark, edit record and Ultra HDR. "Save to
//! gallery" writes to Pictures/Lumen; "Share" renders into the cache and hands the file to the
//! "Open with" app chooser. Videos in the batch are exported like Android's exportVideos.
//!
//! Also the video export sheet used for reels (VideoExportSheet in VideoEditorScreen.kt).

use std::cell::RefCell;
use std::rc::Rc;

use adw::prelude::*;

use crate::data::settings::{ExportFormat, ExportOptions, MetadataMode};
use crate::i18n::{f, t};
use crate::ui::app::App;
use crate::ui::library::{chip, mono};
use crate::ui::widgets::*;

/// "Save to gallery" beside "Share". When their labels don't fit side by side on this screen
/// (French), Share shows its icon alone, so "Save to gallery" isn't cut short. Measured once the
/// sheet shows, when the buttons have their real style.
fn action_row(save: &gtk::Button, share: &gtk::Button) -> gtk::Box {
    let row = hbox(8);
    row.append(save);
    row.append(share);
    let (save, share, whole) = (save.clone(), share.clone(), share.child());
    let short = std::cell::Cell::new(false);
    crate::ui::fit::when_sized(&row, move |_, width| {
        // (Measured with its words, which it gets back when the phone is turned on its side.)
        if short.replace(false) {
            share.set_child(whole.as_ref());
        }
        let natural = |b: &gtk::Button| b.measure(gtk::Orientation::Horizontal, -1).1;
        if natural(&save) + natural(&share) + 8 > width - 40 {
            short.set(true);
            share.set_tooltip_text(Some(t("Share")));
            share.update_property(&[gtk::accessible::Property::Label(t("Share"))]);
            share.set_child(Some(&gtk::Image::from_icon_name("lumenctrl-share-symbolic")));
        }
    });
    row
}

/// The long edge choices (ExportSheet.SIZES): Full, 4096, 2048, 1080.
pub const SIZES: [Option<i32>; 4] = [None, Some(4096), Some(2048), Some(1080)];

/// Whether this system can write `f` (libwebp, libheif with an HEVC / AV1 encoder).
pub fn available(f: ExportFormat) -> bool {
    crate::media::encode::ExportFormat::from_key(f.as_str()).is_some_and(|m| m.available())
}

/// The formats offered, in menu order.
pub fn formats() -> Vec<ExportFormat> {
    ExportFormat::ALL.into_iter().filter(|&f| available(f)).collect()
}

/// The starting options: the saved defaults, JPEG if the saved format can't be written here.
pub fn initial(saved: &ExportOptions, offered: &[ExportFormat]) -> ExportOptions {
    let mut o = saved.clone();
    if !offered.contains(&o.format) {
        o.format = ExportFormat::Jpeg;
    }
    o
}

fn chip_row<T: Copy + PartialEq + 'static>(items: Vec<(T, String)>, state: &Rc<RefCell<ExportOptions>>, get: fn(&ExportOptions) -> T, set: fn(&mut ExportOptions, T), after: Rc<dyn Fn()>) -> gtk::ScrolledWindow {
    let b = hbox(6);
    let buttons: Rc<RefCell<Vec<(T, gtk::Button)>>> = Rc::new(RefCell::new(vec![]));
    for (v, name) in items {
        let (st, bs, after) = (state.clone(), buttons.clone(), after.clone());
        let btn = chip(&name, get(&state.borrow()) == v, None, move || {
            set(&mut st.borrow_mut(), v);
            for (x, b) in bs.borrow().iter() {
                if *x == v {
                    b.add_css_class("lumen-chip-on");
                } else {
                    b.remove_css_class("lumen-chip-on");
                }
            }
            after();
        });
        b.append(&btn);
        buttons.borrow_mut().push((v, btn));
    }
    gtk::ScrolledWindow::builder().child(&b).vscrollbar_policy(gtk::PolicyType::Never).hscrollbar_policy(gtk::PolicyType::External).propagate_natural_height(true).build()
}

/// Opens the export sheet for library ids (photos, and videos which export at 1080p).
pub fn show(app: &App, ids: Vec<String>) {
    if ids.is_empty() {
        return;
    }
    let offered = formats();
    let state = Rc::new(RefCell::new(initial(&app.settings().export, &offered)));
    let watermark_on = Rc::new(std::cell::Cell::new(state.borrow().watermark.is_some()));
    let content = vbox(10);
    content.add_css_class("lumen-sheet");

    let heif_note = mono(t("HEIC and AVIF are saved without metadata: no camera details, date, location or edit record"));
    let missing = crate::needs::save_formats();
    let none_missing = missing.is_empty();
    let needs_note = crate::ui::widgets::label(&missing.join("\n"), &["dim-label", "caption"]);
    let quality_box = vbox(4);
    let meta_box = vbox(6);
    let record_row = adw::SwitchRow::builder().title(t("Embed edit record")).subtitle(t("Stores the edit settings in the file's EXIF")).active(state.borrow().embed_edit_record).build();
    let hdr_row = adw::SwitchRow::builder().title(t("Ultra HDR")).subtitle(t("Adds a gain map for HDR screens when the edit uses HDR")).active(state.borrow().hdr).build();

    let refresh: Rc<dyn Fn()> = {
        let (st, hn, an, qb, mb, rr, hr) = (state.clone(), heif_note.clone(), needs_note.clone(), quality_box.clone(), meta_box.clone(), record_row.clone(), hdr_row.clone());
        Rc::new(move || {
            let o = st.borrow();
            let heif = o.format.heif();
            hn.set_visible(heif);
            an.set_visible(!heif && !none_missing);
            qb.set_visible(o.format != ExportFormat::Png);
            mb.set_visible(!heif);
            rr.set_visible(!heif);
            hr.set_visible(o.format == ExportFormat::Jpeg);
        })
    };

    content.append(&mono(t("Format")));
    content.append(&chip_row(offered.iter().map(|&f| (f, f.label().to_string())).collect(), &state, |o| o.format, |o, v| o.format = v, refresh.clone()));
    content.append(&heif_note);
    content.append(&needs_note);

    // Quality (LabeledSlider: double-tap the label to reset to 92).
    {
        let head = hbox(8);
        let name = gtk::Label::builder().label(t("Quality")).xalign(0.0).hexpand(true).build();
        let value = gtk::Label::builder().label(state.borrow().quality.to_string()).css_classes(["mono-label"]).build();
        head.append(&name);
        head.append(&value);
        let scale = gtk::Scale::with_range(gtk::Orientation::Horizontal, 50.0, 100.0, 1.0);
        scale.set_value(state.borrow().quality.clamp(50, 100) as f64);
        crate::ui::slider::stays(&scale);
        scale.update_property(&[gtk::accessible::Property::Label(t("Quality"))]);
        let (st, v) = (state.clone(), value.clone());
        scale.connect_value_changed(move |s| {
            let q = s.value().round() as i32;
            st.borrow_mut().quality = q;
            v.set_label(&q.to_string());
        });
        let dbl = gtk::GestureClick::new();
        let sc = scale.clone();
        dbl.connect_pressed(move |_, n, _, _| {
            if n == 2 {
                sc.set_value(92.0);
            }
        });
        head.add_controller(dbl);
        quality_box.append(&head);
        quality_box.append(&scale);
    }
    content.append(&quality_box);

    content.append(&mono(t("Long edge")));
    content.append(&chip_row(SIZES.iter().map(|&s| (s, s.map(|v| v.to_string()).unwrap_or_else(|| t("Full").to_string()))).collect(), &state, |o| o.max_dim, |o, v| o.max_dim = v, Rc::new(|| {})));

    meta_box.append(&mono(t("Metadata")));
    meta_box.append(&chip_row(MetadataMode::ALL.iter().map(|&m| (m, m.label().to_string())).collect(), &state, |o| o.metadata, |o, v| o.metadata = v, Rc::new(|| {})));
    content.append(&meta_box);

    // Watermark, edit record, Ultra HDR.
    let list = gtk::ListBox::builder().selection_mode(gtk::SelectionMode::None).css_classes(["boxed-list"]).build();
    let wm_row = adw::SwitchRow::builder().title(t("Watermark")).subtitle(t("Text in the bottom-right corner")).active(watermark_on.get()).build();
    let wm_entry = adw::EntryRow::builder().title(t("© Your name")).text(state.borrow().watermark.clone().unwrap_or_default()).visible(watermark_on.get()).build();
    crate::ui::hint::fits(&wm_entry);
    wm_entry.set_max_length(60);
    {
        let (on, e) = (watermark_on.clone(), wm_entry.clone());
        wm_row.connect_active_notify(move |r| {
        crate::haptic::haptic(crate::app_id(), if r.is_active() { crate::haptic::ON } else { crate::haptic::OFF });
            on.set(r.is_active());
            e.set_visible(r.is_active());
        });
    }
    let st = state.clone();
    record_row.connect_active_notify(move |r| {
            crate::haptic::haptic(crate::app_id(), if r.is_active() { crate::haptic::ON } else { crate::haptic::OFF });
            st.borrow_mut().embed_edit_record = r.is_active();
        });
    let st = state.clone();
    hdr_row.connect_active_notify(move |r| {
            crate::haptic::haptic(crate::app_id(), if r.is_active() { crate::haptic::ON } else { crate::haptic::OFF });
            st.borrow_mut().hdr = r.is_active();
        });
    list.append(&wm_row);
    list.append(&wm_entry);
    list.append(&record_row);
    list.append(&hdr_row);
    content.append(&list);
    refresh();

    let n = ids.len();
    let title = if n == 1 { t("Export").to_string() } else { f("Export {x} photos", &[("x", &n)]) };
    let save = button(t("Save to gallery"), Some("folder-download-symbolic"), |_| {});
    save.add_css_class("suggested-action");
    save.add_css_class("pill");
    save.set_hexpand(true);
    whole_words(&save, 0);
    let share = button(t("Share"), Some("lumenctrl-share-symbolic"), |_| {});
    share.add_css_class("pill");
    content.append(&action_row(&save, &share));
    let foot = mono(t("Rendered on this device · nothing is uploaded"));
    content.append(&foot);

    let dialog = sheet(app.window().widget(), &title, &content);
    let go = {
        let (app, st, on, e, d) = (app.clone(), state.clone(), watermark_on.clone(), wm_entry.clone(), dialog.clone());
        Rc::new(move |share: bool| {
            let mut o = st.borrow().clone();
            let text = e.text().to_string();
            o.watermark = Some(text).filter(|w| on.get() && !w.trim().is_empty());
            let saved = o.clone();
            app.update_settings(move |s| s.update_export(saved));
            d.close();
            app.export_photos(ids.clone(), o, share);
        })
    };
    let g = go.clone();
    save.connect_clicked(move |_| g(false));
    share.connect_clicked(move |_| go(true));
}

/// The video export sheet (VideoExportSheet): 720p / 1080p / 4K, save or share. Used for reels.
pub fn video_sheet(app: &App, title: &str, on: impl Fn(u32, bool) + 'static) {
    let content = vbox(10);
    content.add_css_class("lumen-sheet");
    content.append(&mono(t("Resolution")));
    let edge = Rc::new(std::cell::Cell::new(crate::video::export::DEFAULT_EDGE));
    let row = hbox(6);
    let buttons: Rc<RefCell<Vec<(u32, gtk::Button)>>> = Rc::new(RefCell::new(vec![]));
    for (name, e) in crate::video::export::RESOLUTIONS {
        let (edge2, bs) = (edge.clone(), buttons.clone());
        let b = chip(name, e == edge.get(), None, move || {
            edge2.set(e);
            for (x, b) in bs.borrow().iter() {
                if *x == e {
                    b.add_css_class("lumen-chip-on");
                } else {
                    b.remove_css_class("lumen-chip-on");
                }
            }
        });
        row.append(&b);
        buttons.borrow_mut().push((e, b));
    }
    content.append(&row);
    content.append(&mono(t("Frame rate")));
    content.append(&fps_row(app));
    content.append(&label(t("H.264 MP4. Edits, trim and speed are applied; original audio is copied when the speed is normal."), &["dim-label"]));
    let save = button(t("Save to gallery"), Some("folder-download-symbolic"), |_| {});
    save.add_css_class("suggested-action");
    save.add_css_class("pill");
    save.set_hexpand(true);
    whole_words(&save, 0);
    let share = button(t("Share"), Some("lumenctrl-share-symbolic"), |_| {});
    share.add_css_class("pill");
    content.append(&action_row(&save, &share));
    content.append(&mono(t("Rendered on this device · nothing is uploaded")));
    let d = sheet(app.window().widget(), title, &content);
    let on = Rc::new(on);
    let (o, e, d2) = (on.clone(), edge.clone(), d.clone());
    save.connect_clicked(move |_| {
        d2.close();
        o(e.get(), false);
    });
    share.connect_clicked(move |_| {
        d.close();
        on(edge.get(), true);
    });
}

/// "Make reel": the video sheet for the selected videos, then one MP4 of them all.
pub fn reel_sheet(app: &App, ids: Vec<String>) {
    if ids.len() < crate::video::reel::MIN_CLIPS {
        return;
    }
    let a = app.clone();
    video_sheet(app, &f("Make reel · {x} clips", &[("x", &ids.len())]), move |edge, share| a.export_videos(ids.clone(), edge, share, true));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn jpeg_and_png_always_offered() {
        let f = formats();
        assert!(f.contains(&ExportFormat::Jpeg) && f.contains(&ExportFormat::Png));
    }

    #[test]
    fn unavailable_format_falls_back_to_jpeg() {
        let saved = ExportOptions { format: ExportFormat::Avif, ..Default::default() };
        assert_eq!(initial(&saved, &[ExportFormat::Jpeg, ExportFormat::Png]).format, ExportFormat::Jpeg);
        assert_eq!(initial(&saved, &[ExportFormat::Jpeg, ExportFormat::Avif]).format, ExportFormat::Avif);
    }

    #[test]
    fn settings_formats_map_to_encoders() {
        for f in ExportFormat::ALL {
            assert!(crate::media::encode::ExportFormat::from_key(f.as_str()).is_some(), "{f:?}");
        }
    }
}

/// "30 fps" or "Same as source" for video exports (both video sheets); the choice is remembered.
/// Same as source: what the clip was filmed at, up to 60 frames a second (larger files).
pub fn fps_row(app: &App) -> adw::WrapBox {
    let keep = app.settings().video_keep_fps;
    crate::video::export::KEEP_SOURCE_FPS.store(keep, std::sync::atomic::Ordering::Relaxed);
    // (Below each other in large text: beside each other they made the sheet wider than the screen.)
    let row = adw::WrapBox::builder().child_spacing(6).line_spacing(6).build();
    let buttons: Rc<RefCell<Vec<(bool, gtk::Button)>>> = Rc::new(RefCell::new(vec![]));
    for (name, k) in [(t("30 fps"), false), (t("Same as source"), true)] {
        let (a, bs) = (app.clone(), buttons.clone());
        let b = chip(name, k == keep, None, move || {
            a.update_settings(|s| s.video_keep_fps = k);
            crate::video::export::KEEP_SOURCE_FPS.store(k, std::sync::atomic::Ordering::Relaxed);
            for (x, b) in bs.borrow().iter() {
                if *x == k {
                    b.add_css_class("lumen-chip-on");
                } else {
                    b.remove_css_class("lumen-chip-on");
                }
            }
        });
        row.append(&b);
        buttons.borrow_mut().push((k, b));
    }
    row
}
