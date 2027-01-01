// SPDX-License-Identifier: GPL-3.0-only
//! Settings (ui/SettingsScreen.kt): privacy (app lock with its PIN, fingerprint and "Lock
//! again"; "Hide in screenshots" and "Hide in recent apps" are kept and exported for parity,
//! though Phosh has no way to do either), look (theme and accent), storage, the settings file
//! (export, and import showing every change first), the library backup (export, and import with
//! a summary first), the export defaults, about (with the AI models) and the quick guide.

use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;

use adw::prelude::*;
use gtk::glib;

use crate::data::{fprint, lock};
use crate::data::protected;
use crate::data::settings::{ExportFormat, LockTimeout, MetadataMode};
use crate::i18n::{f, plural, t};
use crate::rt;
use crate::ui::app::App;
use crate::ui::library::{chip, mono};
use crate::ui::widgets::*;

/// Where "Colour from wallpaper" (the system accent) is remembered: Android keeps it outside the
/// settings file too (PulseAccent), so it isn't exported either.
fn pulse_file() -> PathBuf {
    crate::data::paths::config_dir().join("system-accent")
}

/// "Colour from wallpaper" is on: on by default since Ctrl Island (0.9.0); a "0" in the file turns it off.
pub fn system_accent() -> bool {
    std::fs::read(pulse_file()).map(|b| b.trim_ascii() != b"0").unwrap_or(true)
}

fn set_system_accent(on: bool) {
    let _ = std::fs::write(pulse_file(), if on { b"1" } else { b"0" });
    crate::theme::set_wallpaper(on);
}

/// The Android section: a mono label above a 28 px card of rows.
fn section(title: &str) -> (gtk::Box, gtk::ListBox) {
    let b = vbox(8);
    let l = mono(title);
    l.set_margin_start(4);
    b.append(&l);
    let list = gtk::ListBox::builder().selection_mode(gtk::SelectionMode::None).css_classes(["boxed-list"]).build();
    b.append(&list);
    (b, list)
}

/// Explains why a switch exists here without doing anything on this phone.
fn phosh_note() -> &'static str {
    t("Not possible on Phosh: apps can't hide their window from screenshots or the app switcher there. Kept for settings files shared with Android.")
}

fn theme_name(key: &str) -> &'static str {
    match key {
        // "Light" itself is the light in a photo (editor): another word in French and German.
        "light" => match t("Light theme") {
            "Light theme" => "Light",
            s => s,
        },
        "dark" => t("Dark"),
        "black" => t("Black"),
        _ => t("System"),
    }
}

pub fn open(app: &App) {
    let col = vbox(22);
    col.add_css_class("lumen-pad");
    let page_box = vbox(0);
    let head = hbox(8);
    head.add_css_class("lumen-header");
    let win = app.window();
    head.append(&crate::ui::library::icon_button("window-close-symbolic", t("Close settings"), move || win.pop()));
    let title = mono(t("Settings"));
    title.set_hexpand(true);
    title.set_xalign(0.5);
    head.append(&title);
    head.append(&gtk::Box::builder().width_request(44).build());
    page_box.append(&head);
    page_box.append(&scrolled(&col));

    // ---- Privacy ----
    let (privacy, plist) = section(t("Privacy"));
    col.append(&privacy);
    let rebuild_privacy: Rc<RefCell<Option<Rc<dyn Fn()>>>> = Rc::new(RefCell::new(None));
    {
        let (a, pl, rb) = (app.clone(), plist.clone(), rebuild_privacy.clone());
        let f: Rc<dyn Fn()> = Rc::new(move || build_privacy(&a, &pl, &rb));
        rebuild_privacy.replace(Some(f.clone()));
        f();
    }

    // ---- Look ----
    let (look, llist) = section(t("Look"));
    {
        let s = app.settings();
        let tb = hbox(6);
        tb.set_margin_top(8);
        tb.set_margin_bottom(8);
        let cur = Rc::new(RefCell::new(s.theme.clone()));
        let buttons: Rc<RefCell<Vec<(String, gtk::Button)>>> = Rc::new(RefCell::new(vec![]));
        for (key, _) in crate::theme::CHOICES {
            let (a, bs, cur2) = (app.clone(), buttons.clone(), cur.clone());
            let b = chip(theme_name(key), *cur.borrow() == key, None, move || {
                cur2.replace(key.to_string());
                a.update_settings(|s| s.update_theme(key));
                crate::theme::apply(key);
                for (k, b) in bs.borrow().iter() {
                    if k == key {
                        b.add_css_class("lumen-chip-on");
                    } else {
                        b.remove_css_class("lumen-chip-on");
                    }
                }
            });
            tb.append(&b);
            buttons.borrow_mut().push((key.to_string(), b));
        }
        let wrap = vbox(4);
        wrap.set_margin_start(12);
        wrap.set_margin_end(12);
        wrap.set_margin_top(10);
        wrap.append(&gtk::Label::builder().label(t("Appearance")).xalign(0.0).build());
        wrap.append(&gtk::ScrolledWindow::builder().child(&tb).vscrollbar_policy(gtk::PolicyType::Never).hscrollbar_policy(gtk::PolicyType::External).propagate_natural_height(true).build());
        llist.append(&wrap);

        let ab = hbox(6);
        ab.set_margin_start(12);
        ab.set_margin_end(12);
        ab.set_margin_top(8);
        ab.set_margin_bottom(12);
        let abuttons: Rc<RefCell<Vec<(usize, gtk::Button)>>> = Rc::new(RefCell::new(vec![]));
        for (i, acc) in crate::theme::ACCENTS.iter().enumerate() {
            let (a, bs) = (app.clone(), abuttons.clone());
            let content = hbox(6);
            let sw = gtk::Box::builder().css_classes(["lumen-swatch"]).valign(gtk::Align::Center).build();
            let css = gtk::CssProvider::new();
            css.load_from_string(&format!(".lumen-swatch {{ background: {}; }}", acc.1));
            #[allow(deprecated)]
            sw.style_context().add_provider(&css, gtk::STYLE_PROVIDER_PRIORITY_APPLICATION);
            content.append(&sw);
            content.append(&gtk::Label::new(Some(crate::data::settings::accent_name(i).as_str())));
            let b = gtk::Button::builder().child(&content).css_classes(["chip"]).build();
            if s.accent == i {
                b.add_css_class("lumen-chip-on");
            }
            b.connect_clicked(move |_| {
                a.update_settings(|s| s.update_accent(i));
                crate::theme::set_accent(i);
                for (k, b) in bs.borrow().iter() {
                    if *k == i {
                        b.add_css_class("lumen-chip-on");
                    } else {
                        b.remove_css_class("lumen-chip-on");
                    }
                }
                a.refresh();
            });
            ab.append(&b);
            abuttons.borrow_mut().push((i, b));
        }
        let ac = vbox(4);
        ac.set_margin_start(12);
        ac.set_margin_top(4);
        ac.append(&gtk::Label::builder().label(t("Accent colour")).xalign(0.0).build());
        llist.append(&ac);
        llist.append(&gtk::ScrolledWindow::builder().child(&ab).vscrollbar_policy(gtk::PolicyType::Never).hscrollbar_policy(gtk::PolicyType::External).propagate_natural_height(true).build());
        llist.append(&switch_row(t("Colour from wallpaper"), Some(t("Use your wallpaper's colour as the accent instead of this app's own")), None, system_accent(), |on| set_system_accent(on)));
    }
    col.append(&look);

    // ---- Storage ----
    let (storage, slist) = section(t("Storage"));
    {
        let lib_row = row(t("Library"), None, Some("drive-harddisk-symbolic"));
        slist.append(&lib_row);
        let n = app.all_photos().len();
        let r = lib_row.clone();
        app.storage_bytes(move |bytes| {
            let mb = crate::i18n::one_decimal(bytes as f64 / 1e6);
            r.set_subtitle(&plural(n as i64, "{n} photo · {x} MB in private app storage", "{n} photos · {x} MB in private app storage", &[("x", &mb)]));
        });
        slist.append(&row(t("Exports"), Some(t("Pictures/Lumen · location removed by default")), Some("folder-pictures-symbolic")));
    }
    col.append(&storage);

    // ---- Export defaults ----
    let (exp, elist) = section(t("Export"));
    {
        let s = app.settings().export;
        let offered = crate::ui::export_sheet::formats();
        let a = app.clone();
        elist.append(&choice_row(t("Format"), offered.iter().map(|&f| (f, f.label().to_string())).collect(), Some(if offered.contains(&s.format) { s.format } else { ExportFormat::Jpeg }), None, move |v| {
            a.update_settings(|s| s.export.format = v)
        }));
        let q = adw::SpinRow::with_range(50.0, 100.0, 1.0);
        q.set_title(t("Quality"));
        // A text that is no number from 50 to 100 leaves the quality as it is (GTK made 50 of it).
        q.connect_input(|q| Some(Ok(q.text().trim().replace(',', ".").parse::<f64>().ok().filter(|v| (50.0..=100.0).contains(v)).map_or(q.value(), f64::round))));
        q.set_value(s.quality.clamp(50, 100) as f64);
        let a = app.clone();
        q.connect_value_notify(move |r| {
            let v = r.value() as i32;
            a.update_settings(|s| s.export.quality = v)
        });
        elist.append(&q);
        let a = app.clone();
        elist.append(&choice_row(
            t("Long edge"),
            crate::ui::export_sheet::SIZES.iter().map(|&d| (d, d.map(|v| v.to_string()).unwrap_or_else(|| t("Full").to_string()))).collect(),
            Some(s.max_dim),
            None,
            move |v| a.update_settings(|s| s.export.max_dim = v),
        ));
        let a = app.clone();
        elist.append(&choice_row(t("Metadata"), MetadataMode::ALL.iter().map(|&m| (m, m.label().to_string())).collect(), Some(s.metadata), None, move |v| {
            a.update_settings(|s| s.export.metadata = v)
        }));
        let wm = adw::EntryRow::builder().title(t("Watermark")).text(s.watermark.clone().unwrap_or_default()).show_apply_button(true).build();
        crate::ui::hint::fits(&wm);
        wm.set_max_length(60);
        let a = app.clone();
        wm.connect_apply(move |e| {
            let w = e.text().to_string();
            a.update_settings(|s| s.export.watermark = Some(w).filter(|w| !w.trim().is_empty()))
        });
        elist.append(&wm);
        let a = app.clone();
        elist.append(&switch_row(t("Embed edit record"), Some(t("Stores the edit settings in the file's EXIF")), None, s.embed_edit_record, move |on| {
            a.update_settings(|s| s.export.embed_edit_record = on)
        }));
        let a = app.clone();
        elist.append(&switch_row(t("Ultra HDR"), Some(t("Adds a gain map for HDR screens when the edit uses HDR")), None, s.hdr, move |on| a.update_settings(|s| s.export.hdr = on)));
    }
    col.append(&exp);

    // ---- Settings file ----
    let (sf, sflist) = section(t("Settings file"));
    {
        let a = app.clone();
        let r = row(t("Export settings"), Some(t("Privacy switches, accent colour and export defaults, in a small file. Never the app lock or its PIN.")), None);
        let b = button(t("Export"), None, move |_| export_settings(&a));
        b.set_valign(gtk::Align::Center);
        r.add_suffix(&b);
        sflist.append(&r);
        let a = app.clone();
        let r = row(t("Import settings"), Some(t("Shows what would change before anything does. The app lock stays as it is.")), None);
        let b = button(t("Import"), None, move |_| import_settings(&a));
        b.set_valign(gtk::Align::Center);
        r.add_suffix(&b);
        sflist.append(&r);
    }
    col.append(&sf);

    // ---- Library backup ----
    let (lb, lblist) = section(t("Library backup"));
    {
        let a = app.clone();
        let r = row(
            t("Export library"),
            Some(t("Every photo and video with its edits, versions, ratings, albums, AI masks, music, your presets and LUTs, in one file. You choose a password to protect it.")),
            None,
        );
        let b = button(t("Export"), None, move |_| export_library(&a));
        b.set_valign(gtk::Align::Center);
        r.add_suffix(&b);
        lblist.append(&r);
        let a = app.clone();
        let r = row(t("Import library"), Some(t("Adds what's in a LumenCtrl library file. Nothing in your library is replaced or deleted.")), None);
        let b = button(t("Import"), None, move |_| import_library(&a));
        b.set_valign(gtk::Align::Center);
        r.add_suffix(&b);
        lblist.append(&r);
    }
    col.append(&lb);

    // ---- About ----
    let (about, alist) = section(t("About"));
    alist.append(&row(t("Network"), Some(t("None. LumenCtrl never goes online: no update checks, no telemetry, no downloads.")), None));
    alist.append(&row(t("Accounts"), Some(t("None. No sign-in, no cloud, no Adobe or Google services.")), None));
    alist.append(&row(t("AI masks"), Some(t("DeepLab v3 and Selfie Multiclass (MediaPipe, Apache 2.0) on TensorFlow Lite. Bundled; runs on this phone.")), None));
    alist.append(&row(t("AI Denoise"), Some(t("NAFNet and U-Net models from Raspberry Pi's AI_denoise (BSD-2-Clause, © 2025 Raspberry Pi Ltd). Bundled; runs on this phone.")), None));
    alist.append(&models_row());
    alist.append(&row(t("Licence"), Some(t("GPL-3.0 · source at github.com/VoidedKN0X/LumenCtrl-Linux")), None));
    alist.append(&row(t("Version"), Some(&f("LumenCtrl {x} · VKNXWorks Ctrl series", &[("x", &env!("CARGO_PKG_VERSION"))])), None));
    col.append(&about);

    // ---- Quick guide ----
    let (guide, glist) = section(t("Quick guide"));
    {
        let b = vbox(8);
        b.set_margin_start(16);
        b.set_margin_end(16);
        b.set_margin_top(16);
        b.set_margin_bottom(16);
        for s in [
            t("Library: long-press to select · batch rate, flag, album, paste, export, collage"),
            t("Editor: pinch or double-tap to zoom · hold the compare button for the original"),
            t("Sliders: double-tap a label to reset"),
            t("Masks: drag handles on the photo · tap to sample luminance or colour ranges"),
            t("Heal: tap a blemish · drag circles to move source or target"),
            t("Share any image into Lumen from other apps"),
        ] {
            b.append(&label(s, &["dim-label"]));
        }
        glist.append(&b);
    }
    col.append(&guide);
    let foot = mono(t("Offline · telemetry-free · on-device GPU"));
    foot.set_xalign(0.5);
    col.append(&foot);

    let page = adw::NavigationPage::builder().title(t("Settings")).tag("settings").child(&page_box).build();
    // Back from a PIN flow: the lock rows show what changed.
    {
        let rb = rebuild_privacy.clone();
        page.connect_shown(move |_| {
            let f_now = rb.borrow().clone();
            if let Some(f) = f_now {
                f();
            }
        });
    }
    app.window().push(&page);
}

/// The bundled models (README table): file, what it does, size, licence.
pub const MODELS: [(&str, &str, &str); 4] = [
    ("deeplab_v3.tflite", "AI masks: Subject, Background, People", "Apache-2.0 (Google MediaPipe)"),
    ("selfie_multiclass.tflite", "AI masks: Face skin, Body skin, Hair, Clothes", "Apache-2.0 (Google MediaPipe)"),
    ("nafnet_rgb_large.tflite", "AI Denoise: Quality", "BSD-2-Clause (Raspberry Pi AI_denoise)"),
    ("unet_rgb_fast.tflite", "AI Denoise: Fast", "BSD-2-Clause (Raspberry Pi AI_denoise)"),
];

fn models_row() -> gtk::Widget {
    let exp = adw::ExpanderRow::builder().title(t("Licences")).subtitle(t("The bundled AI models")).build();
    for (file, what, licence) in MODELS {
        let size = crate::data::paths::model_file(file).and_then(|p| std::fs::metadata(p).ok()).map(|m| format!(" · {} MB", crate::i18n::one_decimal(m.len() as f64 / 1e6))).unwrap_or_default();
        let r = adw::ActionRow::builder().title(glib::markup_escape_text(file)).subtitle(glib::markup_escape_text(&format!("{what} · {licence}{size}"))).build();
        r.set_subtitle_lines(0);
        r.add_css_class("property");
        exp.add_row(&r);
    }
    exp.upcast()
}

fn build_privacy(app: &App, list: &gtk::ListBox, rebuild: &Rc<RefCell<Option<Rc<dyn Fn()>>>>) {
    while let Some(c) = list.first_child() {
        list.remove(&c);
    }
    let win = app.window();
    let on = lock::enabled();
    {
        let w = win.clone();
        let sw = switch_row(t("App lock"), Some(t("Ask for an app PIN (and optionally your fingerprint) when opening LumenCtrl, so nobody else can see your library")), None, on, move |v| {
            if v == lock::enabled() {
                return;
            }
            if v {
                crate::ui::lock::enable(&w);
            } else {
                crate::ui::lock::disable(&w);
            }
        });
        // Left without a PIN: the switch shows the real state again.
        sw.connect_map(|r| r.set_active(lock::enabled()));
        list.append(&sw);
    }
    if on {
        let w = win.clone();
        list.append(&nav_row(t("Change app PIN"), Some(&f("At least {x} digits, separate from your phone's PIN", &[("x", &lock::PIN_MIN)])), None, move || crate::ui::lock::change(&w)));
        let fp_enabled = lock::fingerprint_enabled();
        let fp = switch_row(t("Unlock with fingerprint"), Some(t("Only strong biometrics such as your fingerprint, checked by the phone's secure hardware. The PIN is still needed after a restart and every 72 hours.")), None, fp_enabled, {
            let (a, rb) = (app.clone(), rebuild.clone());
            move |v| {
                if !v {
                    rt::spawn_local(async { rt::run(lock::disable_fingerprint()).await });
                    return;
                }
                // (Left without the PIN: this page is built again, with the row off.)
                let (a2, rb) = (a.clone(), rb.clone());
                crate::ui::lock::before_fingerprint(&a.window(), Rc::new(move |at| {
                    if lock::locks() != at {
                        return;
                    }
                    // Confirm your fingerprint once before it can unlock.
                    let (a, rb) = (a2.clone(), rb.clone());
                    a.toast(t("Touch the fingerprint sensor"));
                    rt::spawn_local(async move {
                        let front = a.window().widget().clone();
                        let stays = crate::ui::lock::page_stays(&a.window());
                        let matched = fprint::ask(None, || lock::locks() == at && front.is_active() && stays()).await == fprint::Answer::Match;
                        let fingers = if matched { fprint::fingers().await } else { None };
                        let ok = lock::locks() == at && rt::run(lock::enable_fingerprint(fingers)).await;
                        if lock::locks() != at {
                            return;
                        }
                        if !ok {
                            a.toast(t("Couldn't set up fingerprint unlock"));
                        }
                        let f_now = rb.borrow().clone();
                        if let Some(f) = f_now {
                            f();
                        }
                    });
                }));
            }
        });
        if !fp_enabled {
            // fprintd with an enrolled finger is needed.
            let fp2 = fp.clone();
            rt::spawn_local(async move {
                if !fprint::available().await {
                    fp2.set_subtitle(t("Set up a fingerprint on this phone first"));
                    fp2.set_sensitive(false);
                }
            });
        }
        list.append(&fp);
        let a = app.clone();
        list.append(&choice_row(t("Lock again"), LockTimeout::ALL.iter().map(|&l| (l, l.label().to_string())).collect(), Some(app.settings().lock_timeout), None, move |v| {
            a.update_settings(|s| s.update_lock_timeout(v))
        }));
    }
    let s = app.settings();
    let a = app.clone();
    let shots = switch_row(t("Hide in screenshots"), Some(&format!("{}\n{}", t("Blocks screenshots and screen recording"), phosh_note())), None, s.hide_in_screenshots, move |v| {
        a.update_settings(|s| s.update_hide_in_screenshots(v))
    });
    list.append(&shots);
    let a = app.clone();
    let recents = switch_row(t("Hide in recent apps"), Some(&format!("{}\n{}", t("Blanks the app switcher preview"), phosh_note())), None, s.hide_in_recents, move |v| {
        a.update_settings(|s| s.update_hide_in_recents(v))
    });
    list.append(&recents);
}

fn export_settings(app: &App) {
    let d = gtk::FileDialog::builder().title(t("Export settings")).initial_name("LumenCtrl-settings.json").modal(true).build();
    lock::expect_return();
    let a = app.clone();
    d.save(Some(app.window().widget()), gtk::gio::Cancellable::NONE, move |r| {
        let Ok(file) = r else { return };
        let Some(path) = file.path() else { return };
        let json = a.settings().to_file_json();
        match std::fs::write(&path, json) {
            Ok(()) => a.toast(t("Settings exported")),
            Err(e) => a.toast(&f("Couldn't export the settings: {x}", &[("x", &crate::plain::cause(&e.to_string()))])),
        }
    });
}

fn json_filter() -> gtk::gio::ListStore {
    let filter = gtk::FileFilter::new();
    filter.set_name(Some("JSON"));
    filter.add_mime_type("application/json");
    filter.add_mime_type("text/plain");
    filter.add_suffix("json");
    let all = gtk::FileFilter::new();
    all.set_name(Some(t("All")));
    all.add_pattern("*");
    let l = gtk::gio::ListStore::new::<gtk::FileFilter>();
    l.append(&filter);
    l.append(&all);
    l
}

fn import_settings(app: &App) {
    let d = gtk::FileDialog::builder().title(t("Import settings")).modal(true).filters(&json_filter()).build();
    lock::expect_return();
    let a = app.clone();
    d.open(Some(app.window().widget()), gtk::gio::Cancellable::NONE, move |r| {
        let Ok(file) = r else { return };
        let Some(path) = file.path() else { return };
        // At most 256 KB, as on Android.
        let text = std::fs::File::open(&path)
            .ok()
            .and_then(|fh| {
                use std::io::Read;
                let mut b = vec![];
                fh.take(256 * 1024).read_to_end(&mut b).ok()?;
                Some(String::from_utf8_lossy(&b).to_string())
            })
            .unwrap_or_default();
        let incoming = match crate::data::settings::parse_file(&text, crate::theme::ACCENTS.len()) {
            Ok(i) => i,
            Err(_) => {
                a.toast(t("That isn't a LumenCtrl settings file"));
                return;
            }
        };
        let changes = a.settings().changes_from(&incoming);
        if changes.is_empty() {
            a.toast(t("Your settings are already the same as in that file"));
            return;
        }
        let body = format!("{}\n\n{}", t("These settings will be replaced:"), changes.iter().map(|c| format!("{}: {} → {}", c.label, c.from, c.to)).collect::<Vec<_>>().join("\n"));
        let a2 = a.clone();
        confirm(a.window().widget(), t("Import these settings?"), &body, t("Import"), false, move || {
            a2.update_settings(|s| s.apply(&incoming));
            crate::theme::set_accent(a2.settings().accent);
            a2.refresh();
            a2.toast(t("Settings imported"));
            // The settings page shows the new values.
            let w = a2.window();
            if w.nav().visible_page().and_then(|p| p.tag()).as_deref() == Some("settings") {
                w.pop();
                open(&a2);
            }
        });
    });
}

/// First the password (or "Without a password", after a warning), then where to save it.
fn export_library(app: &App) {
    let d = adw::AlertDialog::new(Some(t("Export library")), Some(t("Choose a password for the file, at least 8 characters. Write it down: without it the file can't be opened, not even by you. Only LumenCtrl opens the file (Import library); it isn't an ordinary ZIP.")));
    let col = gtk::Box::new(gtk::Orientation::Vertical, 12);
    let first = gtk::PasswordEntry::builder().show_peek_icon(true).placeholder_text(t("Password")).build();
    crate::ui::hint::fits(&first);
    let second = gtk::PasswordEntry::builder().show_peek_icon(true).placeholder_text(t("Same password again")).build();
    crate::ui::hint::fits(&second);
    first.update_property(&[gtk::accessible::Property::Label(t("Password"))]);
    second.update_property(&[gtk::accessible::Property::Label(t("Same password again"))]);
    let hint = gtk::Label::builder().xalign(0.0).wrap(true).css_classes(["error"]).visible(false).build();
    let plain = button(t("Without a password"), None, |_| {});
    col.append(&first);
    col.append(&second);
    col.append(&hint);
    col.append(&plain);
    d.set_extra_child(Some(&col));
    d.add_responses(&[("cancel", t("Cancel")), ("ok", t("Export"))]);
    d.set_response_appearance("ok", adw::ResponseAppearance::Suggested);
    d.set_response_enabled("ok", false);
    // "Export" once both are the same and long enough; what's missing shows under the fields.
    let check = {
        let (d, first, second, hint) = (d.downgrade(), first.clone(), second.clone(), hint.clone());
        move || {
            let (a, b) = (first.text(), second.text());
            let short = a.chars().count() < protected::MIN_PASSWORD;
            let what = if !a.is_empty() && short {
                Some(t("Use at least 8 characters"))
            } else if !b.is_empty() && a != b {
                Some(t("The passwords don't match"))
            } else {
                None
            };
            hint.set_label(what.unwrap_or_default());
            hint.set_visible(what.is_some());
            if let Some(d) = d.upgrade() {
                d.set_response_enabled("ok", !short && a == b);
            }
        }
    };
    let c2 = check.clone();
    first.connect_changed(move |_| c2());
    second.connect_changed(move |_| check());
    let (a, d2) = (app.clone(), d.downgrade());
    plain.connect_clicked(move |_| {
        if let Some(d) = d2.upgrade() {
            d.close();
        }
        let a2 = a.clone();
        confirm(a.window().widget(), t("Save it unprotected?"), t("The file will be an ordinary ZIP: anyone who gets it can see all your photos, videos and where they were taken. Only do this if you need to open it with another program."), t("Without a password"), true, move || save_library(&a2, None));
    });
    let a = app.clone();
    d.connect_response(Some("ok"), move |_, _| save_library(&a, Some(first.text().to_string())));
    d.present(Some(app.window().widget()));
}

fn save_library(app: &App, password: Option<String>) {
    let date = glib::DateTime::now_local().ok().and_then(|d| d.format("%Y-%m-%d").ok()).map(|s| s.to_string()).unwrap_or_default();
    let name = format!("LumenCtrl-library-{date}.zip{}", if password.is_some() { protected::EXTENSION } else { "" });
    let d = gtk::FileDialog::builder().title(t("Export library")).initial_name(name).modal(true).build();
    lock::expect_return();
    let a = app.clone();
    d.save(Some(app.window().widget()), gtk::gio::Cancellable::NONE, move |r| {
        if let Some(path) = r.ok().and_then(|f| f.path()) {
            a.export_library(path, password);
        }
    });
}

fn import_library(app: &App) {
    let filter = gtk::FileFilter::new();
    filter.set_name(Some("LumenCtrl"));
    filter.add_mime_type("application/zip");
    filter.add_suffix("zip");
    filter.add_suffix("enc");
    let all = gtk::FileFilter::new();
    all.set_name(Some(t("All")));
    all.add_pattern("*");
    let l = gtk::gio::ListStore::new::<gtk::FileFilter>();
    l.append(&filter);
    l.append(&all);
    let d = gtk::FileDialog::builder().title(t("Import library")).modal(true).filters(&l).build();
    lock::expect_return();
    let a = app.clone();
    d.open(Some(app.window().widget()), gtk::gio::Cancellable::NONE, move |r| {
        if let Some(path) = r.ok().and_then(|f| f.path()) {
            read_library(&a, path, None);
        }
    });
}

/// Shows what's in the file and asks before importing; a protected file first asks for its password.
fn read_library(app: &App, path: std::path::PathBuf, password: Option<String>) {
    let (a, p, pw) = (app.clone(), path.clone(), password.clone());
    let (a2, p2) = (app.clone(), path.clone());
    app.inspect_library(
        path,
        password,
        move |sum| {
            let body = f(
                "{a} new photos and videos ({b} you already have are skipped), {c} albums, {d} presets and {e} LUTs, {g} MB. Only what's missing is added; nothing in your library is replaced or deleted.",
                &[("a", &sum.new_photos()), ("b", &sum.already_here), ("c", &sum.albums), ("d", &sum.presets), ("e", &sum.luts), ("g", &crate::i18n::one_decimal(sum.bytes as f64 / 1e6))],
            );
            let a3 = a.clone();
            confirm(a.window().widget(), t("Import this library?"), &body, t("Import"), false, move || a3.import_library(p.clone(), pw.clone()));
        },
        move |wrong| ask_library_password(&a2, p2, wrong),
    );
}

fn ask_library_password(app: &App, path: std::path::PathBuf, wrong: Option<&'static str>) {
    let d = adw::AlertDialog::new(Some(t("Import library")), Some(t("This library file is protected. Type the password it was exported with.")));
    let col = gtk::Box::new(gtk::Orientation::Vertical, 12);
    let pw = gtk::PasswordEntry::builder().show_peek_icon(true).placeholder_text(t("Password")).activates_default(true).build();
    crate::ui::hint::fits(&pw);
    pw.update_property(&[gtk::accessible::Property::Label(t("Password"))]);
    col.append(&pw);
    if let Some(w) = wrong {
        col.append(&gtk::Label::builder().label(w).xalign(0.0).wrap(true).css_classes(["error"]).build());
    }
    d.set_extra_child(Some(&col));
    d.add_responses(&[("cancel", t("Cancel")), ("ok", t("Open"))]);
    d.set_response_appearance("ok", adw::ResponseAppearance::Suggested);
    d.set_default_response(Some("ok"));
    d.set_response_enabled("ok", false);
    let d2 = d.downgrade();
    pw.connect_changed(move |e| {
        if let Some(d) = d2.upgrade() {
            d.set_response_enabled("ok", !e.text().is_empty());
        }
    });
    let a = app.clone();
    let field = pw.clone();
    d.connect_response(Some("ok"), move |_, _| read_library(&a, path.clone(), Some(field.text().to_string())));
    d.present(Some(app.window().widget()));
    pw.grab_focus();
}
