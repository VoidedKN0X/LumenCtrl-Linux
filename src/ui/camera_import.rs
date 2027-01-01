// SPDX-License-Identifier: GPL-3.0-only
//! Import from a camera connected over USB (ui/CameraImportScreen.kt), through GVfs (see
//! data/camera_import.rs): the cameras found, opening one (mounting it), the photos and videos on
//! its card with thumbnails streaming in, "already in the library" marks, New / All / None, and
//! the import. Follows plugging and unplugging while open.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use adw::prelude::*;
use gtk::glib;

use crate::data::camera_import::{self as cam, CamPhoto, Camera};
use crate::i18n::{f, plural, t};
use crate::ui::app::{self, App};
use crate::ui::library::{Square, chip, floating_bar, icon_button, mono};
use crate::ui::widgets::*;

/// Thumbnails are read for the first 400, as on Android.
const MAX_THUMBS: usize = 400;

struct Screen {
    app: App,
    devices: RefCell<Vec<Camera>>,
    connected: RefCell<Option<String>>,
    photos: RefCell<Vec<CamPhoto>>,
    selected: RefCell<HashSet<String>>,
    thumbs: RefCell<HashMap<String, gtk::gdk::Texture>>,
    status: RefCell<Option<String>>,
    busy_status: Cell<bool>,
    cancel: RefCell<Arc<AtomicBool>>,
    subtitle: gtk::Label,
    body: gtk::Box,
    import_btn: gtk::Button,
    tiles: RefCell<HashMap<String, (gtk::Picture, gtk::Box, gtk::Image)>>,
    chips: gtk::Box,
}

pub fn open(app: &App) {
    if app.window().nav().visible_page().and_then(|p| p.tag()).as_deref() == Some("camera") {
        return;
    }
    let root = vbox(0);
    root.add_css_class("lumen-page");
    let head = vbox(16);
    head.add_css_class("lumen-header");
    let top = hbox(8);
    let win = app.window();
    top.append(&icon_button("go-previous-symbolic", t("Back to library"), move || win.pop()));
    top.append(&gtk::Box::builder().hexpand(true).build());
    head.append(&top);
    let titles = vbox(6);
    titles.append(&mono(t("USB · PTP / MTP")));
    titles.append(&gtk::Label::builder().label(t("Camera")).xalign(0.0).wrap(true).css_classes(["lumen-display"]).build());
    let subtitle = gtk::Label::builder().xalign(0.0).wrap(true).css_classes(["lumen-value", "dim-label"]).build();
    titles.append(&subtitle);
    root.append(&head);
    // The name of the page scrolls with what is under it: on its side, with large text, it left no place for that.
    let page = vbox(0);
    let name = vbox(16);
    name.add_css_class("lumen-header-rest");
    name.append(&titles);
    let chips = hbox(6);
    name.append(&chips);
    page.append(&name);
    let body = vbox(10);
    body.add_css_class("lumen-pad");
    body.set_margin_bottom(88);
    let scroller = gtk::ScrolledWindow::builder().child(&page).hscrollbar_policy(gtk::PolicyType::Never).vexpand(true).build();
    page.append(&body);
    root.append(&scroller);

    let bar = floating_bar();
    let import_btn = button(t("Import"), Some("folder-download-symbolic"), |_| {});
    import_btn.add_css_class("pill");
    import_btn.add_css_class("lumen-bar-main");
    // Beside each other, or with large text the note under the button (it squeezed "Import" to a letter or two).
    let line = adw::WrapBox::builder().child_spacing(8).line_spacing(4).wrap_policy(adw::WrapPolicy::Minimum).justify(adw::JustifyMode::Spread).justify_last_line(true).hexpand(true).build();
    line.append(&import_btn);
    let note = mono(t("Copied to private library"));
    note.set_margin_start(6);
    note.set_margin_end(6);
    note.set_margin_top(4);
    note.set_margin_bottom(4);
    note.set_wrap(true);
    note.set_width_chars(16);
    note.set_justify(gtk::Justification::Center);
    note.set_xalign(0.5);
    line.append(&note);
    bar.append(&line);
    let overlay = gtk::Overlay::builder().child(&root).build();
    // The bar floats over the camera's photos with them blurred behind it (blurbar.rs).
    // What the bar blurs gets the page colour, so nothing sharp shows through the blur.
    root.add_css_class("ctrl-blur-source");
    let blur = crate::ui::blurbar::BlurBar::new(&bar, &root, 999.0, false);
    blur.set_valign(gtk::Align::End);
    overlay.add_overlay(&blur);

    let s = Rc::new(Screen {
        app: app.clone(),
        devices: RefCell::new(vec![]),
        connected: RefCell::new(None),
        photos: RefCell::new(vec![]),
        selected: RefCell::new(HashSet::new()),
        thumbs: RefCell::new(HashMap::new()),
        status: RefCell::new(None),
        busy_status: Cell::new(false),
        cancel: RefCell::new(Arc::new(AtomicBool::new(false))),
        subtitle,
        body,
        import_btn: import_btn.clone(),
        tiles: RefCell::new(HashMap::new()),
        chips,
    });
    {
        let sw = Rc::downgrade(&s);
        top.append(&icon_button("view-refresh-symbolic", t("Look for cameras again"), move || {
            if let Some(s) = sw.upgrade() {
                refresh_cameras(&s);
            }
        }));
    }
    {
        let sw = Rc::downgrade(&s);
        import_btn.connect_clicked(move |_| {
            if let Some(s) = sw.upgrade() {
                import(&s);
            }
        });
    }
    // Follow plug and unplug while this screen is open.
    let watcher = {
        let sw = Rc::downgrade(&s);
        cam::CameraWatcher::new(move |_| {
            if let Some(s) = sw.upgrade() {
                refresh_cameras(&s);
            }
        })
    };
    let page = adw::NavigationPage::builder().title(t("Camera")).tag("camera").child(&overlay).build();
    {
        let s2 = s.clone();
        let w = RefCell::new(Some(watcher));
        page.connect_hidden(move |_| {
            // Leaving: stop reading the card (LumenViewModel.leaveCameraImport).
            s2.cancel.borrow().store(true, Ordering::Relaxed);
            s2.connected.replace(None);
            w.borrow_mut().take();
        });
    }
    app.window().push(&page);
    refresh_cameras(&s);
    // (Test builds: straight to the pictures on the card.)
    if crate::hook!("LUMENCTRL_TEST_CAMERA_OPEN").is_ok() {
        let first = s.devices.borrow().first().cloned();
        if let Some(c) = first {
            connect(&s, c);
        }
    }
}

fn refresh_cameras(s: &Rc<Screen>) {
    let devices = cam::cameras();
    if devices.is_empty() {
        s.cancel.borrow().store(true, Ordering::Relaxed);
        s.connected.replace(None);
        s.photos.borrow_mut().clear();
        s.thumbs.borrow_mut().clear();
    } else {
        // The open camera was unplugged. (Read out of the cell first: the block writes to it, which
        // crashed while it was still borrowed.)
        let open = s.connected.borrow().clone();
        if open.is_some_and(|c| !devices.iter().any(|d| d.label == c && d.is_mounted())) {
            s.cancel.borrow().store(true, Ordering::Relaxed);
            s.connected.replace(None);
            s.photos.borrow_mut().clear();
            s.thumbs.borrow_mut().clear();
        }
    }
    s.devices.replace(devices);
    render(s);
}

fn set_status(s: &Rc<Screen>, text: Option<String>, working: bool) {
    s.status.replace(text);
    s.busy_status.set(working);
    render(s);
}

fn connect(s: &Rc<Screen>, c: Camera) {
    let label = c.label.clone();
    set_status(s, Some(f("Connecting to {x}", &[("x", &label)])), true);
    let sw = Rc::downgrade(s);
    cam::mount(&c, move |r| {
        let Some(s) = sw.upgrade() else { return };
        match r {
            Err(_) => set_status(&s, Some(t("Couldn't open the camera. Set it to PTP/MTP (PC connection) mode.").to_string()), false),
            Ok(root) => {
                s.connected.replace(Some(label.clone()));
                set_status(&s, Some(t("Reading the card").to_string()), true);
                let cancel = Arc::new(AtomicBool::new(false));
                s.cancel.replace(cancel.clone());
                let cat = s.app.catalog();
                let sw = Rc::downgrade(&s);
                let c2 = cancel.clone();
                app::spawn(
                    move || {
                        let imported = cat.imported_keys();
                        cam::list_photos(&root, &|n, b| imported.contains(&(n.to_string(), b)), &c2)
                    },
                    move |list| {
                        let Some(s) = sw.upgrade() else { return };
                        if cancel.load(Ordering::Relaxed) {
                            return;
                        }
                        s.selected.replace(cam::default_selection(&list));
                        s.photos.replace(list.clone());
                        s.status.replace(None);
                        s.busy_status.set(false);
                        render(&s);
                        load_thumbs(&s, list, cancel);
                    },
                );
            }
        }
    });
}

/// Thumbnails stream in after the list is shown, one at a time.
fn load_thumbs(s: &Rc<Screen>, list: Vec<CamPhoto>, cancel: Arc<AtomicBool>) {
    let (tx, rx) = async_channel::unbounded::<(String, crate::img::Rgba)>();
    let c2 = cancel.clone();
    std::thread::spawn(move || {
        for p in list.iter().take(MAX_THUMBS) {
            if c2.load(Ordering::Relaxed) {
                break;
            }
            if let Some(t) = cam::thumbnail(&p.uri) {
                if tx.send_blocking((p.uri.clone(), t)).is_err() {
                    break;
                }
            }
        }
    });
    let sw = Rc::downgrade(s);
    glib::spawn_future_local(async move {
        while let Ok((uri, pic)) = rx.recv().await {
            let Some(s) = sw.upgrade() else { return };
            if cancel.load(Ordering::Relaxed) {
                return;
            }
            let tex = pic.to_texture();
            if let Some((p, _, _)) = s.tiles.borrow().get(&uri) {
                p.set_paintable(Some(&tex));
            }
            s.thumbs.borrow_mut().insert(uri, tex);
        }
    });
}

fn import(s: &Rc<Screen>) {
    let sel = s.selected.borrow().clone();
    let chosen: Vec<CamPhoto> = s.photos.borrow().iter().filter(|p| sel.contains(&p.uri)).cloned().collect();
    if chosen.is_empty() {
        return;
    }
    let app = s.app.clone();
    app.busy(Some(&f("Importing {x} of {y}", &[("x", &1), ("y", &chosen.len())])));
    let progress = app.progress();
    let cat = app.catalog();
    let cancel = s.cancel.borrow().clone();
    let sw = Rc::downgrade(s);
    app::spawn(
        move || cam::import_selected(&cat, &chosen, &|i, n| progress.set(f("Importing {x} of {y}", &[("x", &i), ("y", &n)])), &cancel),
        move |r| {
            app.busy(None);
            app.refresh();
            if let Some(s) = sw.upgrade() {
                for p in s.photos.borrow_mut().iter_mut() {
                    if r.imported.contains(&p.uri) {
                        p.already_imported = true;
                    }
                }
                s.selected.borrow_mut().clear();
                render(&s);
            }
            let done = r.ids.len();
            app.toast(&if r.skipped == 0 {
                f("Imported {x} from camera", &[("x", &done)])
            } else {
                f("Imported {x} · {y} not readable on this phone", &[("x", &done), ("y", &r.skipped)])
            });
        },
    );
}

fn update_selection(s: &Rc<Screen>) {
    let sel = s.selected.borrow();
    for (uri, (_, ring, check)) in s.tiles.borrow().iter() {
        let on = sel.contains(uri);
        ring.set_visible(on);
        check.set_visible(on);
    }
    let n = sel.len();
    s.import_btn.set_child(Some(&adw::ButtonContent::builder().label(if n == 0 { t("Import").to_string() } else { f("Import {x}", &[("x", &n)]) }).icon_name("folder-download-symbolic").build()));
    if n == 0 {
        s.import_btn.remove_css_class("suggested-action");
    } else {
        s.import_btn.add_css_class("suggested-action");
    }
    s.import_btn.set_sensitive(n > 0);
    drop(sel);
    render_chips(s);
}

fn render_chips(s: &Rc<Screen>) {
    clear(&s.chips);
    if s.connected.borrow().is_none() {
        s.chips.set_visible(false);
        return;
    }
    s.chips.set_visible(true);
    let photos = s.photos.borrow();
    let sel = s.selected.borrow();
    let new: HashSet<String> = photos.iter().filter(|p| !p.already_imported).map(|p| p.uri.clone()).collect();
    // The camera's name and the three chips; with large text the chips go to the next line.
    let line = adw::WrapBox::builder().child_spacing(6).line_spacing(6).hexpand(true).build();
    s.chips.append(&line);
    let camera = hbox(6);
    camera.append(&gtk::Box::builder().css_classes(["lumen-dot"]).valign(gtk::Align::Center).build());
    let name = mono(&s.connected.borrow().clone().unwrap_or_default());
    name.add_css_class("lumen-strong");
    // (All of it in the tooltip.)
    name.set_wrap(false);
    name.set_ellipsize(gtk::pango::EllipsizeMode::End);
    name.set_tooltip_text(s.connected.borrow().as_deref());
    camera.append(&name);
    line.append(&camera);
    let sw = Rc::downgrade(s);
    let new2 = new.clone();
    line.append(&chip(t("New"), *sel == new && !new.is_empty(), None, move || {
        if let Some(s) = sw.upgrade() {
            s.selected.replace(new2.clone());
            update_selection(&s);
        }
    }));
    let sw = Rc::downgrade(s);
    let all: HashSet<String> = photos.iter().map(|p| p.uri.clone()).collect();
    line.append(&chip(t("All"), sel.len() == photos.len() && !photos.is_empty(), None, move || {
        if let Some(s) = sw.upgrade() {
            s.selected.replace(all.clone());
            update_selection(&s);
        }
    }));
    let sw = Rc::downgrade(s);
    line.append(&chip(t("None"), sel.is_empty(), None, move || {
        if let Some(s) = sw.upgrade() {
            s.selected.borrow_mut().clear();
            update_selection(&s);
        }
    }));
}

fn short_date(ms: i64) -> String {
    glib::DateTime::from_unix_local(ms / 1000).ok().map(|d| crate::i18n::format_date(&d, "%x")).unwrap_or_default()
}

fn render(s: &Rc<Screen>) {
    clear(&s.body);
    s.tiles.borrow_mut().clear();
    let photos = s.photos.borrow().clone();
    let new_count = photos.iter().filter(|p| !p.already_imported).count();
    let n_dev = s.devices.borrow().len();
    s.subtitle.set_label(&if s.connected.borrow().is_some() {
        plural(photos.len() as i64, "{n} photo · {y} new", "{n} photos · {y} new", &[("y", &new_count)])
    } else if n_dev > 0 {
        plural(n_dev as i64, "{n} device found", "{n} devices found", &[])
    } else {
        t("No camera connected").to_string()
    });

    if s.connected.borrow().is_none() || s.status.borrow().is_some() {
        // Device list (DeviceList).
        let st_now = s.status.borrow().clone();
        if let Some(st) = st_now {
            let row = hbox(10);
            if s.busy_status.get() {
                let sp = adw::Spinner::new();
                sp.set_size_request(16, 16);
                row.append(&sp);
            }
            let l = mono(&st);
            l.add_css_class("lumen-strong");
            l.set_wrap_mode(gtk::pango::WrapMode::WordChar);
            row.append(&l);
            s.body.append(&row);
        }
        if n_dev == 0 {
            let card = vbox(10);
            card.add_css_class("ctrl-card");
            let i = gtk::Image::from_icon_name("lumenctrl-usb-symbolic");
            i.set_pixel_size(28);
            i.set_halign(gtk::Align::Start);
            i.add_css_class("accent");
            card.append(&i);
            card.append(&gtk::Label::builder().label(t("Connect your camera")).xalign(0.0).wrap(true).css_classes(["lumen-title"]).build());
            let text = format!("{}{}", t("Use a USB-C cable or an OTG adapter, switch the camera on, and set its USB mode to PTP, MTP or \"PC connection\". "), t("LumenCtrl offers the import when one is plugged in while it is open. SD card readers show up in Import instead."));
            // Without GVfs's packages for it no camera shows up here, whatever its USB mode.
            let missing = crate::needs::camera_modes();
            if missing.len() < 2 {
                card.append(&label(&text, &["dim-label"]));
            }
            for (mode, package) in missing {
                card.append(&label(&crate::needs::package(&crate::i18n::f("A camera in {x} mode", &[("x", &mode)]), package), &["dim-label"]));
            }
            s.body.append(&card);
        }
        if s.connected.borrow().is_none() {
            for d in s.devices.borrow().iter() {
                let card = hbox(14);
                card.add_css_class("ctrl-card");
                card.append(&gtk::Image::from_icon_name("camera-photo-symbolic"));
                let col = vbox(2);
                col.set_hexpand(true);
                col.append(&gtk::Label::builder().label(&d.label).xalign(0.0).wrap(true).wrap_mode(gtk::pango::WrapMode::WordChar).build());
                col.append(&mono(t("Tap to open the card")));
                card.append(&col);
                let (sw, d2) = (Rc::downgrade(s), d.clone());
                let open = button(t("Open"), None, move |_| {
                    if let Some(s) = sw.upgrade() {
                        connect(&s, d2.clone());
                    }
                });
                open.add_css_class("suggested-action");
                open.add_css_class("pill");
                open.set_valign(gtk::Align::Center);
                card.append(&open);
                let click = gtk::GestureClick::new();
                let (sw, d2) = (Rc::downgrade(s), d.clone());
                click.connect_released(move |_, _, _, _| {
                    if let Some(s) = sw.upgrade() {
                        connect(&s, d2.clone());
                    }
                });
                card.add_controller(click);
                s.body.append(&card);
            }
        }
    }

    if s.connected.borrow().is_some() && s.status.borrow().is_none() {
        let flow = gtk::FlowBox::builder().selection_mode(gtk::SelectionMode::None).column_spacing(8).row_spacing(8).homogeneous(true).min_children_per_line(3).max_children_per_line(12).build();
        let sel = s.selected.borrow().clone();
        for p in &photos {
            let pic = gtk::Picture::builder().content_fit(gtk::ContentFit::Cover).can_shrink(true).hexpand(true).vexpand(true).build();
            pic.set_alternative_text(Some(&p.name));
            if let Some(tex) = s.thumbs.borrow().get(&p.uri) {
                pic.set_paintable(Some(tex));
            }
            let ov = gtk::Overlay::builder().child(&pic).build();
            if !s.thumbs.borrow().contains_key(&p.uri) {
                let ext = mono(p.name.rsplit_once('.').map(|(_, e)| e).unwrap_or(""));
                ext.set_halign(gtk::Align::Center);
                ext.set_valign(gtk::Align::Center);
                ov.add_overlay(&ext);
            }
            let badge = hbox(4);
            badge.add_css_class("lumen-badge");
            badge.set_halign(gtk::Align::Start);
            badge.set_valign(gtk::Align::End);
            if p.raw {
                let l = gtk::Label::builder().label(t("RAW")).css_classes(["lumen-badge-text", "accent"]).build();
                badge.append(&l);
            }
            if p.already_imported {
                badge.append(&gtk::Label::builder().label(t("IN LIBRARY")).wrap(true).xalign(0.0).css_classes(["lumen-badge-text", "dim-label"]).build());
            } else if p.taken_at > 0 {
                badge.append(&gtk::Label::builder().label(short_date(p.taken_at)).css_classes(["lumen-badge-text"]).build());
            }
            if badge.first_child().is_some() {
                ov.add_overlay(&badge);
            }
            let ring = gtk::Box::builder().css_classes(["lumen-ring"]).can_target(false).visible(sel.contains(&p.uri)).build();
            let check = gtk::Image::from_icon_name("lumenctrl-check-symbolic");
            check.add_css_class("lumen-check");
            check.set_pixel_size(18);
            check.set_halign(gtk::Align::End);
            check.set_valign(gtk::Align::Start);
            check.set_visible(sel.contains(&p.uri));
            ov.add_overlay(&ring);
            ov.add_overlay(&check);
            let tile = Square::new(&ov);
            tile.add_css_class("lumen-thumb");
            let click = gtk::GestureClick::new();
            let (sw, uri) = (Rc::downgrade(s), p.uri.clone());
            click.connect_released(move |_, _, _, _| {
                if let Some(s) = sw.upgrade() {
                    {
                        let mut sel = s.selected.borrow_mut();
                        if !sel.remove(&uri) {
                            sel.insert(uri.clone());
                        }
                    }
                    update_selection(&s);
                }
            });
            tile.add_controller(click);
            tile.update_property(&[gtk::accessible::Property::Label(&p.name)]);
            s.tiles.borrow_mut().insert(p.uri.clone(), (pic, ring, check));
            flow.append(&tile);
        }
        s.body.append(&flow);
    }
    update_selection(s);
}
