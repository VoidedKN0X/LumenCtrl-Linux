// SPDX-License-Identifier: GPL-3.0-only
//! The library (ui/LibraryScreen.kt): the header with search, sort, filter chips and albums, the
//! grid of thumbnails with rating, flag, video and edited badges, selection by long-press with
//! the selection bar (rate, flag, album, paste settings, export, Create: collage, HDR merge,
//! reel; remove), the empty state, Import (the portal's file chooser, photos and videos), the
//! camera button and USB camera import.
//!
//! The camera: Android hands a file to the camera app and imports it when it comes back. Linux
//! camera apps (Snapshot, Megapixels) save into Pictures / Videos (or their Camera folder) by
//! themselves, so LumenCtrl starts the camera app, and when it gets the focus back it offers to
//! import what appeared there since.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::rc::{Rc, Weak};
use std::sync::{Arc, Condvar, Mutex};

use adw::prelude::*;
use gtk::glib;
use gtk::subclass::prelude::*;

use crate::data::catalog::{Catalog, LibFilter, Photo, SortOrder};
use crate::i18n::{f, plural, t};
use crate::img::Rgba;
use crate::ui::app::App;
use crate::ui::widgets::*;
use crate::ui::window::Window;

// ------------------------------------------------------------------------------------------ square cell

mod square_imp {
    use super::*;

    #[derive(Default)]
    pub struct Square;

    #[glib::object_subclass]
    impl ObjectSubclass for Square {
        const NAME: &'static str = "LumenSquare";
        type Type = super::Square;
        type ParentType = gtk::Widget;
    }

    impl ObjectImpl for Square {
        fn dispose(&self) {
            while let Some(c) = self.obj().first_child() {
                c.unparent();
            }
        }
    }

    impl WidgetImpl for Square {
        fn request_mode(&self) -> gtk::SizeRequestMode {
            gtk::SizeRequestMode::HeightForWidth
        }
        fn measure(&self, orientation: gtk::Orientation, for_size: i32) -> (i32, i32, i32, i32) {
            if orientation == gtk::Orientation::Vertical && for_size > 0 {
                (for_size, for_size, -1, -1)
            } else {
                // Android: GridCells.Adaptive(108.dp); a little less so a 360 px phone gets 3 columns.
                (96, 108, -1, -1)
            }
        }
        fn size_allocate(&self, width: i32, height: i32, baseline: i32) {
            if let Some(c) = self.obj().first_child() {
                c.allocate(width, height, baseline, None);
            }
        }
    }
}

glib::wrapper! {
    /// A square tile (thumbnails): as tall as it is wide.
    pub struct Square(ObjectSubclass<square_imp::Square>) @extends gtk::Widget, @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget;
}

impl Square {
    pub fn new(child: &impl IsA<gtk::Widget>) -> Square {
        let s: Square = glib::Object::new();
        child.set_parent(&s);
        s.set_overflow(gtk::Overflow::Hidden);
        s
    }
}

// ------------------------------------------------------------------------------------------ thumbnails

/// Loads grid thumbnails on two worker threads, newest request first (the rows on screen), and
/// keeps the textures of the last few hundred (ImageLoader.thumbnail).
pub struct Thumbs {
    cache: RefCell<HashMap<String, gtk::gdk::Texture>>,
    pending: RefCell<HashSet<String>>,
    queue: Arc<(Mutex<Vec<(String, Photo)>>, Condvar)>,
    on_ready: RefCell<Vec<Rc<dyn Fn(&str, &gtk::gdk::Texture)>>>,
}

const THUMB_CACHE: usize = 600;
const THUMB_EDGE: u32 = 384;

/// The key of a photo's current thumbnail: its id, whether it has an edit thumbnail (and when it
/// was made), and the app's thumbnail version.
pub fn thumb_key(p: &Photo, version: u64) -> String {
    let t = std::fs::metadata(&p.thumb).and_then(|m| m.modified()).ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map(|d| d.as_millis()).unwrap_or(0);
    format!("{}:{t}:{version}", p.id)
}

/// The picture shown in the grid: the edit's thumbnail, a video frame, or the photo (cached small
/// in the grid cache). Worker thread.
pub fn load_thumb(catalog: &Catalog, p: &Photo) -> Option<Rgba> {
    if p.thumb.exists() {
        if let Ok(t) = crate::media::decode::decode(&p.thumb, THUMB_EDGE) {
            return Some(t);
        }
    }
    let cached = catalog.grid_cache_path(p);
    if let Ok(t) = crate::media::decode::decode(&cached, THUMB_EDGE) {
        return Some(t);
    }
    let pic = if p.is_video() { crate::video::frames::frame_at(&p.original, 1000, THUMB_EDGE)? } else { crate::media::decode::decode(&p.original, THUMB_EDGE).ok()? };
    let _ = std::fs::create_dir_all(catalog.grid_cache_dir());
    let _ = crate::media::encode::save_jpeg(&pic, &cached, 85);
    Some(pic)
}

impl Thumbs {
    pub fn new(catalog: Arc<Catalog>) -> Rc<Thumbs> {
        let queue: Arc<(Mutex<Vec<(String, Photo)>>, Condvar)> = Arc::new((Mutex::new(vec![]), Condvar::new()));
        let (tx, rx) = async_channel::unbounded::<(String, Option<Rgba>)>();
        for _ in 0..2 {
            let (q, tx, cat) = (queue.clone(), tx.clone(), catalog.clone());
            std::thread::spawn(move || {
                loop {
                    let job = {
                        let (m, cv) = &*q;
                        let mut g = m.lock().unwrap();
                        while g.is_empty() {
                            g = cv.wait(g).unwrap();
                        }
                        g.pop()
                    };
                    let Some((key, photo)) = job else { continue };
                    let pic = load_thumb(&cat, &photo);
                    if tx.send_blocking((key, pic)).is_err() {
                        return;
                    }
                }
            });
        }
        let me = Rc::new(Thumbs { cache: RefCell::new(HashMap::new()), pending: RefCell::new(HashSet::new()), queue, on_ready: RefCell::new(vec![]) });
        let weak = Rc::downgrade(&me);
        glib::spawn_future_local(async move {
            while let Ok((key, pic)) = rx.recv().await {
                let Some(me) = weak.upgrade() else { return };
                me.pending.borrow_mut().remove(&key);
                let Some(pic) = pic else { continue };
                let tex = pic.to_texture();
                {
                    let mut c = me.cache.borrow_mut();
                    if c.len() > THUMB_CACHE {
                        c.clear();
                    }
                    c.insert(key.clone(), tex.clone());
                }
                // Not borrowed while they run (one may add another).
                let fs: Vec<_> = me.on_ready.borrow().clone();
                for f in fs {
                    f(&key, &tex);
                }
            }
        });
        me
    }

    /// The texture when it's ready; otherwise it is loaded and `on_ready` is called.
    pub fn get(&self, key: &str, photo: &Photo) -> Option<gtk::gdk::Texture> {
        if let Some(t) = self.cache.borrow().get(key) {
            return Some(t.clone());
        }
        if self.pending.borrow_mut().insert(key.to_string()) {
            let (m, cv) = &*self.queue;
            m.lock().unwrap().push((key.to_string(), photo.clone()));
            cv.notify_one();
        }
        None
    }

    pub fn on_ready(&self, f: impl Fn(&str, &gtk::gdk::Texture) + 'static) {
        self.on_ready.borrow_mut().push(Rc::new(f));
    }
}

// ------------------------------------------------------------------------------------------ grid cell

struct Cell_ {
    root: Square,
    picture: gtk::Picture,
    rating: gtk::Box,
    rating_label: gtk::Label,
    pick: gtk::Image,
    reject: gtk::Image,
    video: gtk::Box,
    video_label: gtk::Label,
    edited: gtk::Box,
    check: gtk::Image,
    ring: gtk::Box,
    id: RefCell<String>,
    key: RefCell<String>,
}

fn badge() -> gtk::Box {
    let b = hbox(3);
    b.add_css_class("lumen-badge");
    b.set_can_target(false);
    b
}

impl Cell_ {
    fn new() -> Rc<Cell_> {
        let picture = gtk::Picture::builder().content_fit(gtk::ContentFit::Cover).can_shrink(true).hexpand(true).vexpand(true).build();
        let ov = gtk::Overlay::builder().child(&picture).css_classes(["lumen-thumb"]).build();
        let rating = badge();
        rating.set_halign(gtk::Align::Start);
        rating.set_valign(gtk::Align::End);
        let pick = gtk::Image::from_icon_name("lumenctrl-check-symbolic");
        pick.add_css_class("accent");
        pick.set_pixel_size(12);
        let reject = gtk::Image::from_icon_name("window-close-symbolic");
        reject.add_css_class("dim-label");
        reject.set_pixel_size(12);
        let rating_label = gtk::Label::new(None);
        rating_label.add_css_class("lumen-badge-text");
        rating.append(&pick);
        rating.append(&reject);
        rating.append(&rating_label);
        let video = badge();
        video.set_halign(gtk::Align::Start);
        video.set_valign(gtk::Align::Start);
        let play = gtk::Image::from_icon_name("media-playback-start-symbolic");
        play.set_pixel_size(12);
        let video_label = gtk::Label::new(None);
        video_label.add_css_class("lumen-badge-text");
        video.append(&play);
        video.append(&video_label);
        let edited = badge();
        edited.set_halign(gtk::Align::End);
        edited.set_valign(gtk::Align::End);
        let dot = gtk::Box::builder().css_classes(["lumen-dot"]).build();
        edited.append(&dot);
        let check = gtk::Image::from_icon_name("lumenctrl-check-symbolic");
        check.add_css_class("lumen-check");
        check.set_pixel_size(18);
        check.set_halign(gtk::Align::End);
        check.set_valign(gtk::Align::Start);
        check.set_can_target(false);
        let ring = gtk::Box::builder().css_classes(["lumen-ring"]).can_target(false).build();
        for w in [rating.upcast_ref::<gtk::Widget>(), video.upcast_ref(), edited.upcast_ref(), ring.upcast_ref(), check.upcast_ref()] {
            ov.add_overlay(w);
        }
        let root = Square::new(&ov);
        root.add_css_class("lumen-thumb");
        Rc::new(Cell_ {
            root,
            picture,
            rating,
            rating_label,
            pick,
            reject,
            video,
            video_label,
            edited,
            check,
            ring,
            id: RefCell::new(String::new()),
            key: RefCell::new(String::new()),
        })
    }

    fn show(&self, p: &Photo, key: String, tex: Option<gtk::gdk::Texture>, selected: bool) {
        self.id.replace(p.id.clone());
        self.key.replace(key);
        self.picture.set_paintable(tex.as_ref());
        self.picture.set_alternative_text(Some(&p.meta.name));
        let m = &p.meta;
        self.rating.set_visible(m.flag != 0 || m.rating > 0);
        self.pick.set_visible(m.flag == 1);
        self.reject.set_visible(m.flag == -1);
        self.rating_label.set_visible(m.rating > 0);
        self.rating_label.set_label(&"★".repeat(m.rating.clamp(0, 5) as usize));
        self.video.set_visible(p.is_video());
        let s = m.duration_ms / 1000;
        self.video_label.set_label(&format!("{}:{:02}", s / 60, s % 60));
        self.edited.set_visible(p.edited);
        self.set_selected(selected);
    }

    fn set_selected(&self, on: bool) {
        self.check.set_visible(on);
        self.ring.set_visible(on);
    }
}

// ------------------------------------------------------------------------------------------ menus

/// One entry of a CtrlMenu.
pub struct MenuItem {
    pub label: String,
    pub icon: Option<&'static str>,
    pub enabled: bool,
    pub on: Box<dyn Fn()>,
}

pub fn item(label: impl Into<String>, icon: Option<&'static str>, enabled: bool, on: impl Fn() + 'static) -> MenuItem {
    MenuItem { label: label.into(), icon, enabled, on: Box::new(on) }
}

/// A button with a menu (CtrlMenu) whose entries are built each time it opens.
pub fn menu_button(icon: &str, tooltip: &str, items: impl Fn() -> Vec<MenuItem> + 'static) -> gtk::MenuButton {
    let pop = gtk::Popover::builder().has_arrow(false).css_classes(["menu", "lumen-menu"]).build();
    let mb = gtk::MenuButton::builder().icon_name(icon).tooltip_text(tooltip).popover(&pop).css_classes(["flat", "circular", "lumen-icon-btn"]).build();
    mb.update_property(&[gtk::accessible::Property::Label(tooltip)]);
    // A ghost icon button (CtrlButtonStyle.Ghost): the inner button is flat too, so the tile fill of
    // bordered buttons doesn't apply to it.
    if let Some(inner) = mb.first_child() {
        inner.add_css_class("flat");
    }
    pop.connect_show(move |pop| {
        let b = vbox(0);
        for it in items() {
            let content = hbox(10);
            if let Some(i) = it.icon {
                content.append(&gtk::Image::from_icon_name(i));
            }
            content.append(&gtk::Label::builder().label(&it.label).xalign(0.0).build());
            let btn = gtk::Button::builder().child(&content).css_classes(["flat", "lumen-menu-item"]).sensitive(it.enabled).build();
            let (on, p) = (it.on, pop.clone());
            btn.connect_clicked(move |_| {
                p.popdown();
                on();
            });
            b.append(&btn);
        }
        crate::ui::menus::fill(pop, &b);
        lines_fit(&b, pop.root().map_or(0, |r| r.width()));
    });
    mb
}

/// Lines of a menu that would be wider than the window (large text, the long name of an album) get smaller letters, and an
/// end in "…" where that isn't enough: the beginning of the lines was off the screen.
fn lines_fit(b: &gtk::Box, width: i32) {
    let mut c = b.first_child();
    while let Some(x) = c {
        c = x.next_sibling();
        let Some(inner) = x.first_child() else { continue };
        let (l, icon) = match inner.downcast::<gtk::Label>() {
            Ok(l) => (Some(l), 0),
            Err(content) => (content.last_child().and_downcast::<gtk::Label>(), if content.first_child() == content.last_child() { 0 } else { 26 }),
        };
        let Some(l) = l else { continue };
        l.set_attributes(None);
        let wide = |l: &gtk::Label| l.measure(gtk::Orientation::Horizontal, -1).1;
        // (The menu's own edges and the button's.)
        let room = width - 72 - icon;
        if width <= 0 || wide(&l) <= room {
            continue;
        }
        let small = gtk::pango::AttrList::new();
        small.insert(gtk::pango::AttrFloat::new_scale(f64::max(room as f64 / wide(&l) as f64, 0.55)));
        l.set_attributes(Some(&small));
        let whole = l.label().to_string();
        let mut part: Vec<char> = whole.chars().take(200).collect();
        while wide(&l) > room && part.len() > 1 {
            part.pop();
            l.set_label(&format!("{}…", part.iter().collect::<String>().trim_end()));
        }
        if l.label() != whole {
            x.set_tooltip_text(Some(&whole));
            x.update_property(&[gtk::accessible::Property::Label(&whole)]);
        }
    }
}

pub fn icon_button(icon: &str, tooltip: &str, on: impl Fn() + 'static) -> gtk::Button {
    let b = gtk::Button::builder().icon_name(icon).tooltip_text(tooltip).css_classes(["flat", "circular", "lumen-icon-btn"]).build();
    b.update_property(&[gtk::accessible::Property::Label(tooltip)]);
    b.connect_clicked(move |_| on());
    b
}

/// The Ctrl mono label (MonoLabel): small caps text in the muted colour.
pub fn mono(text: &str) -> gtk::Label {
    let l = gtk::Label::builder().label(text.to_uppercase()).xalign(0.0).wrap(true).css_classes(["mono-label"]).build();
    l
}

/// The floating pill bar at the bottom of a screen (Island / Tonal bar).
pub fn floating_bar() -> gtk::Box {
    // No gaps between the buttons, as on Android (a Row of 44 dp icon buttons): room for the
    // longer Import labels (Importeren, Importieren).
    let b = hbox(0);
    b.add_css_class("ctrl-tabbar");
    b.add_css_class("lumen-bar");
    b.set_valign(gtk::Align::End);
    b
}

/// TextDialog (LibraryScreen.kt): one line of text, at most `max_len` characters.
pub fn text_dialog(parent: &impl IsA<gtk::Widget>, title: &str, initial: &str, confirm: &str, on: impl Fn(String) + 'static) {
    let entry = gtk::Entry::builder().text(initial).placeholder_text(t("Name")).max_length(40).activates_default(true).build();
    crate::ui::hint::fits(&entry);
    entry.update_property(&[gtk::accessible::Property::Label(t("Name"))]);
    let d = adw::AlertDialog::new(Some(title), None);
    d.set_extra_child(Some(&entry));
    d.add_responses(&[("cancel", t("Cancel")), ("ok", confirm)]);
    d.set_response_appearance("ok", adw::ResponseAppearance::Suggested);
    d.set_default_response(Some("ok"));
    d.set_close_response("cancel");
    let e = entry.clone();
    d.connect_response(None, move |_, r| {
        if r == "ok" {
            on(e.text().to_string());
        }
    });
    d.present(Some(parent));
    entry.grab_focus();
}

// ------------------------------------------------------------------------------------------ page

struct Lib {
    app: App,
    thumbs: Rc<Thumbs>,
    model: gtk::StringList,
    shown: RefCell<HashMap<String, Photo>>,
    cells: RefCell<Vec<Weak<Cell_>>>,
    header_box: gtk::Box,
    sel_header: gtk::Box,
    sel_count: gtk::Label,
    kicker: gtk::Label,
    title: gtk::Label,
    count: gtk::Label,
    filters: gtk::Box,
    albums: gtk::Box,
    stack: gtk::Stack,
    bar: gtk::Box,
    sel_bar: gtk::Box,
    paste_btn: gtk::Button,
    slideshow_btn: gtk::Button,
    /// When the camera app was started (seconds since 1970), until LumenCtrl gets the focus back.
    camera_since: Cell<Option<std::time::SystemTime>>,
    _watcher: RefCell<Option<crate::data::camera_import::CameraWatcher>>,
}

pub fn page(win: &Window) -> adw::NavigationPage {
    let app = App::new(win);
    let thumbs = Thumbs::new(app.catalog());
    let model = gtk::StringList::new(&[]);

    // Header (Header in LibraryScreen.kt).
    let header_box = vbox(16);
    header_box.add_css_class("lumen-header");
    let top = hbox(8);
    // Wordmark: "LUMEN/CTRL", the slash in the accent text colour (it follows the theme by itself).
    let wordmark = hbox(0);
    wordmark.set_hexpand(true);
    for (part, accent) in [("LUMEN", false), ("/", true), ("CTRL", false)] {
        let l = gtk::Label::builder().label(part).css_classes(["lumen-wordmark"]).build();
        if accent {
            l.add_css_class("ed-accent-text");
        }
        wordmark.append(&l);
    }
    top.append(&wordmark);
    top.append(&gtk::Box::builder().css_classes(["lumen-dot"]).valign(gtk::Align::Center).build());
    let off = mono(t("Offline"));
    // One line beside the wordmark ("HORS LIGNE" broke in two).
    off.set_wrap(false);
    off.add_css_class("lumen-strong");
    top.append(&off);
    header_box.append(&top);
    let titles = vbox(6);
    let kicker = mono(t("Library · originals untouched"));
    let title = gtk::Label::builder().label(t("Photos")).xalign(0.0).ellipsize(gtk::pango::EllipsizeMode::End).css_classes(["lumen-display"]).build();
    let count = gtk::Label::builder().xalign(0.0).css_classes(["lumen-value", "dim-label"]).build();
    titles.append(&kicker);
    titles.append(&title);
    titles.append(&count);
    header_box.append(&titles);
    let search_row = hbox(8);
    let search = gtk::SearchEntry::builder().placeholder_text(t("Name, camera, date")).hexpand(true).css_classes(["lumen-search"]).build();
    crate::ui::hint::fits(&search);
    search.update_property(&[gtk::accessible::Property::Label(t("Search name, camera, date"))]);
    search_row.append(&search);
    let filters = hbox(6);
    let albums = hbox(6);
    let scroll_row = |b: &gtk::Box| gtk::ScrolledWindow::builder().child(b).vscrollbar_policy(gtk::PolicyType::Never).hscrollbar_policy(gtk::PolicyType::External).propagate_natural_height(true).build();
    header_box.append(&search_row);
    for chips in [&filters, &albums] {
        let row = scroll_row(chips);
        header_box.append(&row);
        crate::ui::room::only_with(win.widget(), &row);
    }

    // Selection header.
    let sel_header = hbox(14);
    sel_header.add_css_class("lumen-header");
    sel_header.set_visible(false);
    let sel_count = gtk::Label::builder().xalign(0.0).css_classes(["lumen-title"]).build();

    // (A page that is not shown says nothing about how wide the shown one is.)
    let stack = gtk::Stack::builder().vexpand(true).hhomogeneous(false).vhomogeneous(false).transition_type(gtk::StackTransitionType::None).build();
    let bar = floating_bar();
    let sel_bar = floating_bar();
    sel_bar.set_visible(false);
    let paste_btn = icon_button("edit-paste-symbolic", t("Paste settings"), || {});
    let slideshow_btn = icon_button("x-office-presentation-symbolic", t("Slideshow"), || {});

    let lib = Rc::new(Lib {
        app: app.clone(),
        thumbs: thumbs.clone(),
        model: model.clone(),
        shown: RefCell::new(HashMap::new()),
        cells: RefCell::new(vec![]),
        header_box: header_box.clone(),
        sel_header: sel_header.clone(),
        sel_count: sel_count.clone(),
        kicker,
        title,
        count,
        filters,
        albums,
        stack: stack.clone(),
        bar: bar.clone(),
        sel_bar: sel_bar.clone(),
        paste_btn: paste_btn.clone(),
        slideshow_btn: slideshow_btn.clone(),
        camera_since: Cell::new(None),
        _watcher: RefCell::new(None),
    });

    // Sort menu.
    {
        let a = app.clone();
        let sort = menu_button("view-sort-descending-symbolic", &f("Sort: {x}", &[("x", &app.sort().label())]), move || {
            SortOrder::ALL
                .iter()
                .map(|&s| {
                    let a = a.clone();
                    let label = if a.sort() == s { format!("{}  ✓", s.label()) } else { s.label().to_string() };
                    item(label, None, true, move || a.set_sort(s))
                })
                .collect()
        });
        sort.add_css_class("lumen-tile-btn");
        let sb = sort.clone();
        let a2 = app.clone();
        app.on_view(move || sb.set_tooltip_text(Some(&f("Sort: {x}", &[("x", &a2.sort().label())]))));
        search_row.append(&sort);
    }
    {
        let a = app.clone();
        search.connect_search_changed(move |e| {
            if a.query() != e.text().as_str() {
                a.set_query(&e.text());
            }
        });
    }

    // Selection header content.
    {
        let a = app.clone();
        sel_header.append(&icon_button("window-close-symbolic", t("Clear selection"), move || a.clear_selection()));
        let col = vbox(2);
        col.set_hexpand(true);
        let selected = mono(t("Selected"));
        crate::ui::fit::number(&selected, 270);
        col.append(&selected);
        col.append(&sel_count);
        sel_header.append(&col);
        let a = app.clone();
        let all = button(t("Select all"), Some("edit-select-all-symbolic"), move |_| a.select_all());
        all.add_css_class("flat");
        whole_words(&all, 285);
        all.set_valign(gtk::Align::Center);
        sel_header.append(&all);
    }

    // Grid.
    let factory = gtk::SignalListItemFactory::new();
    {
        let lib2 = Rc::downgrade(&lib);
        factory.connect_setup(move |_, li| {
            let Some(lib) = lib2.upgrade() else { return };
            let li = li.downcast_ref::<gtk::ListItem>().unwrap();
            let cell = Cell_::new();
            attach_gestures(&lib, &cell);
            li.set_child(Some(&cell.root));
            li.set_activatable(false);
            // (Else a press takes the focus and brings a photo that is half in sight wholly into it, and that move ends the long press.
            // The photo gets the focus when the press has counted: attach_gestures.)
            li.set_selectable(false);
            unsafe { cell.root.set_data("cell", cell.clone()) };
            lib.cells.borrow_mut().retain(|w| w.strong_count() > 0);
            lib.cells.borrow_mut().push(Rc::downgrade(&cell));
        });
        let lib2 = Rc::downgrade(&lib);
        factory.connect_bind(move |_, li| {
            let Some(lib) = lib2.upgrade() else { return };
            let li = li.downcast_ref::<gtk::ListItem>().unwrap();
            let Some(id) = li.item().and_downcast::<gtk::StringObject>().map(|s| s.string().to_string()) else { return };
            let Some(root) = li.child() else { return };
            let Some(cell) = (unsafe { root.data::<Rc<Cell_>>("cell").map(|p| p.as_ref().clone()) }) else { return };
            let Some(p) = lib.shown.borrow().get(&id).cloned() else { return };
            let key = thumb_key(&p, lib.app.thumb_version());
            let tex = lib.thumbs.get(&key, &p);
            let sel = lib.app.selection().contains(&id);
            cell.show(&p, key, tex, sel);
        });
    }
    let grid = gtk::GridView::builder().model(&gtk::NoSelection::new(Some(model.clone()))).factory(&factory).min_columns(2).max_columns(12).css_classes(["lumen-grid"]).build();
    let scroller = gtk::ScrolledWindow::builder().child(&grid).hscrollbar_policy(gtk::PolicyType::Never).vexpand(true).build();
    stack.add_named(&scroller, Some("grid"));
    {
        let l = Rc::downgrade(&lib);
        thumbs.on_ready(move |key, tex| {
            let Some(lib) = l.upgrade() else { return };
            for c in lib.cells.borrow().iter().filter_map(|w| w.upgrade()) {
                if *c.key.borrow() == key {
                    c.picture.set_paintable(Some(tex));
                }
            }
        });
    }

    // Empty state.
    {
        let card = vbox(12);
        card.add_css_class("ctrl-card");
        card.append(&mono(t("Empty")));
        card.append(&gtk::Label::builder().label(t("No photos yet")).xalign(0.0).wrap(true).css_classes(["lumen-title"]).build());
        card.append(&label(t("Import from your gallery, take a photo, or share images into Lumen from any app. Originals are copied into private storage and never modified."), &["dim-label"]));
        let a = app.clone();
        let imp = button(t("Import photos"), Some("insert-image-symbolic"), move |_| pick_files(&a));
        imp.add_css_class("suggested-action");
        imp.add_css_class("pill");
        imp.set_halign(gtk::Align::Start);
        card.append(&imp);
        let col = vbox(24);
        col.append(&card);
        let foot = mono(t("Offline · telemetry-free · on-device GPU"));
        foot.set_xalign(0.5);
        col.append(&foot);
        col.add_css_class("lumen-pad");
        // (Room for the floating bar under it. In a scroller: at large text the card is higher than what the header leaves,
        // and the stack is as high as its highest page, so the bar was below the screen, with photos too.)
        col.set_margin_bottom(72);
        stack.add_named(&gtk::ScrolledWindow::builder().child(&col).hscrollbar_policy(gtk::PolicyType::Never).build(), Some("empty"));
        let none = mono(t("No photos match"));
        none.set_valign(gtk::Align::Start);
        none.set_margin_top(24);
        none.set_margin_start(20);
        stack.add_named(&none, Some("nomatch"));
        stack.add_named(&vbox(0), Some("loading"));
        stack.set_visible_child_name("loading");
    }

    // Bottom bar.
    {
        let a = app.clone();
        let imp = button(t("Import"), Some("insert-image-symbolic"), move |_| pick_files(&a));
        imp.add_css_class("suggested-action");
        imp.add_css_class("pill");
        imp.add_css_class("lumen-bar-main");
        whole_words(&imp, 285);
        bar.append(&imp);
        bar.append(&gtk::Box::builder().hexpand(true).build());
        let l = Rc::downgrade(&lib);
        bar.append(&icon_button("camera-photo-symbolic", t("Take a photo"), move || {
            if let Some(lib) = l.upgrade() {
                launch_camera(&lib);
            }
        }));
        let a = app.clone();
        bar.append(&icon_button("lumenctrl-usb-symbolic", t("Import from USB camera"), move || crate::ui::camera_import::open(&a)));
        let a = app.clone();
        slideshow_btn.connect_clicked(move |_| {
            let ids: Vec<String> = a.photos().into_iter().map(|p| p.id).collect();
            crate::ui::slideshow::open(&a, ids);
        });
        bar.append(&slideshow_btn);
        let a = app.clone();
        bar.append(&icon_button("emblem-system-symbolic", t("Settings"), move || crate::ui::settings::open(&a)));
    }
    build_selection_bar(&lib);

    // Layout: header (collapses while scrolling down), the grid, the floating bar on top.
    let revealer = gtk::Revealer::builder().child(&header_box).reveal_child(true).transition_type(gtk::RevealerTransitionType::SlideDown).build();
    {
        let r = revealer.clone();
        let l = Rc::downgrade(&lib);
        scroller.vadjustment().connect_value_changed(move |adj| {
            let selecting = l.upgrade().is_some_and(|lib| lib.app.selecting());
            if adj.value() > 160.0 && r.reveals_child() && !selecting {
                r.set_reveal_child(false);
            } else if adj.value() < 1.0 && !r.reveals_child() {
                r.set_reveal_child(true);
            }
        });
    }
    let main = vbox(0);
    main.append(&revealer);
    main.append(&sel_header);
    main.append(&stack);
    let overlay = gtk::Overlay::builder().child(&main).css_classes(["lumen-page"]).build();
    // The bars float over the photos with the photos blurred behind them (blurbar.rs).
    // What the bars blur gets the page colour, so nothing sharp shows through the blur.
    main.add_css_class("ctrl-blur-source");
    for b in [&bar, &sel_bar] {
        let blur = crate::ui::blurbar::BlurBar::new(b, &main, 999.0, false);
        blur.set_valign(gtk::Align::End);
        b.bind_property("visible", &blur, "visible").sync_create().build();
        overlay.add_overlay(&blur);
        crate::ui::room::bar(win.widget(), &blur);
    }
    // LUMENCTRL_TEST_FRAMES=12 (test instances): after 12 s, scrolls the library for 4 s and prints
    // the frame times (with or without blur: CTRL_BLUR=0).
    #[cfg(feature = "testhooks")]
    crate::ui::frametest::schedule(&main, "LUMENCTRL_TEST_FRAMES");
    let page = adw::NavigationPage::builder().title("LumenCtrl").tag("library").child(&overlay).build();
    // Sideways the header alone was as high as the screen (at large text higher: the bar was below it), so the big
    // title goes there; the search and the filters stay.
    page.connect_realize(move |p| {
        let titles = titles.clone();
        if let Some(surface) = p.native().and_then(|n| n.surface()) {
            surface.connect_layout(move |_, w, h| titles.set_visible(w < h || h > 600));
        }
    });

    // Escape (or Back) leaves the selection.
    {
        let a = app.clone();
        let keys = gtk::EventControllerKey::new();
        keys.connect_key_pressed(move |_, k, _, _| {
            if k == gtk::gdk::Key::Escape && a.selecting() {
                a.clear_selection();
                return glib::Propagation::Stop;
            }
            glib::Propagation::Proceed
        });
        page.add_controller(keys);
    }

    // State → widgets.
    {
        let l = Rc::downgrade(&lib);
        app.on_refresh(move || {
            if let Some(lib) = l.upgrade() {
                update(&lib, true);
            }
        });
        let l = Rc::downgrade(&lib);
        app.on_view(move || {
            if let Some(lib) = l.upgrade() {
                update(&lib, false);
            }
        });
    }
    update(&lib, true);

    // Files from other apps ("Open with", command line): imported, the first opened in its editor.
    {
        let a = app.clone();
        win.set_file_handler(move |files, open| {
            if open {
                a.import_and_open(files);
            } else {
                a.import(files);
            }
        });
    }

    // The camera app came back: offer what it saved. A USB camera plugged in: offer the import.
    {
        let l = Rc::downgrade(&lib);
        win.widget().connect_is_active_notify(move |w| {
            if w.is_active() {
                if let Some(lib) = l.upgrade() {
                    camera_returned(&lib);
                }
            }
        });
        let a = app.clone();
        let watcher = crate::data::camera_import::CameraWatcher::new(move |plugged| {
            let on_camera_page = a.window().nav().visible_page().and_then(|p| p.tag()).as_deref() == Some("camera");
            if plugged && !on_camera_page && !crate::data::lock::is_locked() {
                camera_there(&a);
            }
        });
        lib._watcher.replace(Some(watcher));
    }

    // LUMENCTRL_SHOT=<file.png>: saves a picture of the window after a few seconds (layout checks
    // without a screenshot tool), LUMENCTRL_SHOT_SECS sets the wait.
    if let Ok(path) = crate::hook!("LUMENCTRL_SHOT") {
        let secs = crate::hook!("LUMENCTRL_SHOT_SECS").ok().and_then(|s| s.parse().ok()).unwrap_or(5);
        let w = win.widget().clone();
        glib::timeout_add_local_once(std::time::Duration::from_secs(secs), move || {
            let paintable = gtk::WidgetPaintable::new(Some(&w));
            let (pw, ph) = (w.width() as f64, w.height() as f64);
            let snap = gtk::Snapshot::new();
            paintable.snapshot(&snap, pw, ph);
            if let (Some(node), Some(native)) = (snap.to_node(), w.native()) {
                if let Some(r) = native.renderer() {
                    let tex = r.render_texture(&node, None);
                    let _ = tex.save_to_png(&path);
                }
            }
        });
    }

    // Keep the page state alive as long as the page.
    unsafe { page.set_data("lib", lib.clone()) };

    // LUMENCTRL_PAGE=<select|settings|camera|slideshow|collage|export|reel> opens a screen directly (device checks).
    if let Ok(p) = crate::hook!("LUMENCTRL_PAGE") {
        let a = app.clone();
        let done = Rc::new(Cell::new(false));
        app.on_refresh(move || {
            if done.replace(true) {
                return;
            }
            let ids: Vec<String> = a.photos().into_iter().map(|p| p.id).collect();
            match p.as_str() {
                "select" => a.select_all(),
                "settings" => crate::ui::settings::open(&a),
                "toast" => a.window().toast("A message that is long enough to wrap over two lines"),
                "toast-camera" => camera_there(&a),
                "toast-action" => a.window().toast_action("A camera with a rather long name was plugged in", "Open", || {}),
                "camera" => crate::ui::camera_import::open(&a),
                "slideshow" => crate::ui::slideshow::open(&a, ids),
                "collage" => crate::ui::collage::open(&a, ids.into_iter().take(4).collect()),
                "export" => crate::ui::export_sheet::show(&a, ids.into_iter().take(1).collect()),
                "reel" => {
                    let v: Vec<String> = a.photos().into_iter().filter(|p| p.is_video()).map(|p| p.id).collect();
                    crate::ui::export_sheet::reel_sheet(&a, v);
                }
                // LUMENCTRL_PAGE=editor|video LUMENCTRL_OPEN=<library id>
                "editor" => {
                    crate::ui::editor::open_from_env(&a);
                }
                "video" => {
                    // LUMENCTRL_DO=export:<path> exports the video with its edit at 1080p (device check of the encoders).
                    // LUMENCTRL_OPEN=first-video: the first video in the library; video:<part of its name>: that one.
                    let named = |part: &str| a.photos().into_iter().find(|p| p.is_video() && p.meta.name.contains(part)).map(|p| p.id).unwrap_or_default();
                    let open = crate::hook!("LUMENCTRL_OPEN").map(|id| if id == "first-video" { named("") } else if let Some(n) = id.strip_prefix("video:") { named(n) } else { id });
                    if let (Ok(id), Ok(out)) = (open.clone(), crate::hook!("LUMENCTRL_DO")) {
                        if let Some(out) = out.strip_prefix("export:").map(std::path::PathBuf::from) {
                            let photo = a.catalog().photo(&id);
                            let params = a.catalog().load_params(&photo);
                            std::thread::spawn(move || {
                                let t0 = std::time::Instant::now();
                                let r = crate::video::export::Clip::open(&photo.original, params)
                                    .and_then(|c| crate::video::export::export(&[c], &out, 1920, &|_| {}, &std::sync::atomic::AtomicBool::new(false)));
                                eprintln!("lumenctrl: video export {r:?} after {:?}", t0.elapsed());
                            });
                        }
                    }
                    if let Ok(id) = open {
                        let photo = a.catalog().photo(&id);
                        a.open(&photo);
                    }
                }
                _ => {}
            }
        });
    }
    // LUMENCTRL_TEST_SOAK=<secs> (test builds): every few seconds the next screen or action, for long runs.
    #[cfg(feature = "testhooks")]
    {
        use crate::ui::soak::Step;
        let n = Rc::new(Cell::new(0usize));
        let ids = |a: &App| a.photos().into_iter().map(|p| p.id).collect::<Vec<String>>();
        let mut steps: Vec<Step> = vec![];
        let a = app.clone();
        steps.push(("select", Rc::new(move || a.select_all())));
        let a = app.clone();
        steps.push(("clear", Rc::new(move || a.clear_selection())));
        let a = app.clone();
        steps.push(("settings", Rc::new(move || crate::ui::settings::open(&a))));
        let (a, n2) = (app.clone(), n.clone());
        steps.push(("open", Rc::new(move || {
            let p = a.photos();
            if !p.is_empty() {
                n2.set(n2.get() + 1);
                a.open(&p[n2.get() % p.len()]);
            }
        })));
        let a = app.clone();
        steps.push(("slideshow", Rc::new(move || crate::ui::slideshow::open(&a, ids(&a)))));
        let a = app.clone();
        steps.push(("collage", Rc::new(move || crate::ui::collage::open(&a, ids(&a).into_iter().take(4).collect()))));
        let a = app.clone();
        steps.push(("export", Rc::new(move || crate::ui::export_sheet::show(&a, ids(&a).into_iter().take(1).collect()))));
        let (a, n2) = (app.clone(), n.clone());
        steps.push(("rate", Rc::new(move || a.rate(ids(&a).into_iter().take(2).collect(), (n2.get() % 6) as i32))));
        let (a, n2) = (app.clone(), n.clone());
        steps.push(("search", Rc::new(move || a.set_query(if n2.get() % 2 == 0 { "synth" } else { "" }))));
        let a = app.clone();
        steps.push(("search-clear", Rc::new(move || a.set_query(""))));
        // The camera's page, both editors in every tool, and the sheet for several videos.
        for (name, open) in [("camera", false), ("camera-open", true)] {
            let a = app.clone();
            steps.push((name, Rc::new(move || {
                if open {
                    unsafe { std::env::set_var("LUMENCTRL_TEST_CAMERA_OPEN", "1") };
                }
                crate::ui::camera_import::open(&a);
                unsafe { std::env::remove_var("LUMENCTRL_TEST_CAMERA_OPEN") };
            })));
        }
        {
            use crate::model::params::Group;
            use crate::ui::editor::{LayerMode, Tool, walk};
            let mut tools: Vec<(&'static str, Tool, Group, LayerMode)> = vec![
                ("photo-presets", Tool::Presets, Group::Light, LayerMode::Text),
                ("photo-masks", Tool::Masks, Group::Light, LayerMode::Text),
                ("photo-heal", Tool::Heal, Group::Light, LayerMode::Text),
                ("photo-remove", Tool::Heal, Group::Light, LayerMode::Draw),
                ("photo-layers", Tool::Layers, Group::Light, LayerMode::Text),
                ("photo-draw", Tool::Layers, Group::Light, LayerMode::Draw),
                ("photo-crop", Tool::Crop, Group::Light, LayerMode::Text),
            ];
            let groups = ["photo-light", "photo-curve", "photo-color", "photo-mixer", "photo-grading", "photo-effects", "photo-detail", "photo-optics", "photo-blur", "photo-geometry"];
            tools.extend(groups.into_iter().zip(Group::ALL).map(|(n, g)| (n, Tool::Edit, g, LayerMode::Text)));
            for (name, tool, group, mode) in tools {
                let a = app.clone();
                steps.push((name, Rc::new(move || walk(&a, tool, group, mode))));
            }
        }
        for (i, name) in ["video-presets", "video-edit", "video-crop", "video-cut"].into_iter().enumerate() {
            let a = app.clone();
            steps.push((name, Rc::new(move || crate::ui::video_editor::walk(&a, i))));
        }
        let a = app.clone();
        steps.push(("reel", Rc::new(move || crate::ui::export_sheet::reel_sheet(&a, a.photos().into_iter().filter(|p| p.is_video()).map(|p| p.id).collect()))));
        crate::ui::soak::start(app.window().widget(), "LUMENCTRL_TEST_SOAK", "LUMENCTRL_TEST_FONT", steps);
    }
    page
}

fn attach_gestures(lib: &Rc<Lib>, cell: &Rc<Cell_>) {
    let long = Rc::new(Cell::new(false));
    let lp = gtk::GestureLongPress::new();
    {
        let (l, c, long) = (Rc::downgrade(lib), Rc::downgrade(cell), long.clone());
        lp.connect_pressed(move |g, _, _| {
            crate::haptic::haptic(crate::app_id(), crate::haptic::FIRM);
            let (Some(lib), Some(cell)) = (l.upgrade(), c.upgrade()) else { return };
            long.set(true);
            g.set_state(gtk::EventSequenceState::Claimed);
            lib.app.toggle_select(&cell.id.borrow());
            cell.root.grab_focus();
        });
    }
    cell.root.add_controller(lp);
    let click = gtk::GestureClick::builder().button(0).build();
    {
        let long2 = long.clone();
        click.connect_pressed(move |_, _, _, _| long2.set(false));
        let (l, c) = (Rc::downgrade(lib), Rc::downgrade(cell));
        click.connect_released(move |g, n, _, _| {
            let (Some(lib), Some(cell)) = (l.upgrade(), c.upgrade()) else { return };
            if long.get() || n != 1 {
                return;
            }
            cell.root.grab_focus();
            let id = cell.id.borrow().clone();
            if g.current_button() == 3 || lib.app.selecting() {
                lib.app.toggle_select(&id);
            } else if let Some(p) = lib.app.find(&id) {
                lib.app.open(&p);
            }
        });
    }
    cell.root.add_controller(click);
    cell.root.set_focusable(true);
    let keys = gtk::EventControllerKey::new();
    {
        let (l, c) = (Rc::downgrade(lib), Rc::downgrade(cell));
        keys.connect_key_pressed(move |_, k, _, _| {
            let (Some(lib), Some(cell)) = (l.upgrade(), c.upgrade()) else { return glib::Propagation::Proceed };
            let id = cell.id.borrow().clone();
            match k {
                gtk::gdk::Key::Return | gtk::gdk::Key::KP_Enter if !lib.app.selecting() => {
                    if let Some(p) = lib.app.find(&id) {
                        lib.app.open(&p);
                    }
                }
                gtk::gdk::Key::space | gtk::gdk::Key::Return => lib.app.toggle_select(&id),
                _ => return glib::Propagation::Proceed,
            }
            glib::Propagation::Stop
        });
    }
    cell.root.add_controller(keys);
}

/// Brings the widgets up to date; `data` when the library itself changed (not only the view).
fn update(lib: &Rc<Lib>, data: bool) {
    let app = &lib.app;
    let photos = app.photos();
    let selecting = app.selecting();
    let sel = app.selection();

    // Header texts.
    let album = app.album_filter().and_then(|id| app.albums().into_iter().find(|a| a.id == id));
    lib.kicker.set_label(&if album.is_some() { t("Album") } else { t("Library · originals untouched") }.to_uppercase());
    lib.title.set_label(album.as_ref().map(|a| a.name.as_str()).unwrap_or(t("Photos")));
    let (total, edited) = app.photo_count();
    lib.count.set_label(&if album.is_some() { plural(photos.len() as i64, "{n} photo", "{n} photos", &[]) } else { f("{x} total · {y} edited", &[("x", &total), ("y", &edited)]) });
    if !selecting && lib.sel_bar.get_visible() {
        keep_place(lib);
    }
    lib.header_box.set_visible(!selecting);
    lib.sel_header.set_visible(selecting);
    lib.sel_count.set_label(&sel.len().to_string());
    lib.bar.set_visible(!selecting);
    lib.sel_bar.set_visible(selecting);
    lib.paste_btn.set_sensitive(app.clipboard().is_some());
    lib.slideshow_btn.set_sensitive(!photos.is_empty());

    // Filter chips.
    clear(&lib.filters);
    for fl in LibFilter::ALL {
        let a = app.clone();
        lib.filters.append(&chip(fl.label(), app.filter() == fl, None, move || a.set_filter(fl)));
    }
    // Album chips.
    clear(&lib.albums);
    {
        let a = app.clone();
        lib.albums.append(&chip(t("All photos"), app.album_filter().is_none(), Some("folder-symbolic"), move || a.set_album_filter(None)));
        for al in app.albums() {
            let selected = app.album_filter().as_deref() == Some(al.id.as_str());
            if selected {
                // The open album's chip opens its menu (rename, delete).
                let a = app.clone();
                let (id, name) = (al.id.clone(), al.name.clone());
                let mb = gtk::MenuButton::builder().label(&al.name).css_classes(["chip", "lumen-chip-on"]).build();
                let pop = gtk::Popover::builder().has_arrow(false).css_classes(["menu", "lumen-menu"]).build();
                let b = vbox(0);
                let (a1, id1, name1, p1) = (a.clone(), id.clone(), name.clone(), pop.clone());
                let rename = gtk::Button::builder().label(t("Rename album")).css_classes(["flat", "lumen-menu-item"]).build();
                rename.connect_clicked(move |_| {
                    p1.popdown();
                    let (a2, id2) = (a1.clone(), id1.clone());
                    text_dialog(a1.window().widget(), t("Rename album"), &name1, t("Rename"), move |n| a2.rename_album(id2.clone(), n));
                });
                let (a1, id1, p1) = (a.clone(), id.clone(), pop.clone());
                let del = gtk::Button::builder().label(t("Delete album")).css_classes(["flat", "lumen-menu-item"]).build();
                del.connect_clicked(move |_| {
                    p1.popdown();
                    a1.delete_album(id1.clone());
                });
                b.append(&rename);
                b.append(&del);
                pop.set_child(Some(&b));
                pop.connect_map(move |p| lines_fit(&b, p.root().map_or(0, |r| r.width())));
                mb.set_popover(Some(&pop));
                lib.albums.append(&mb);
            } else {
                let (a, id) = (app.clone(), al.id.clone());
                lib.albums.append(&chip(&al.name, false, None, move || a.set_album_filter(Some(id.clone()))));
            }
        }
        let a = app.clone();
        lib.albums.append(&chip(t("New"), false, Some("folder-new-symbolic"), move || {
            let a2 = a.clone();
            text_dialog(a.window().widget(), t("New album"), "", t("Create"), move |n| a2.create_album(n, a2.selection().into_iter().collect()));
        }));
    }

    // Grid content.
    let ids: Vec<String> = photos.iter().map(|p| p.id.clone()).collect();
    let current: Vec<String> = (0..lib.model.n_items()).filter_map(|i| lib.model.string(i).map(|s| s.to_string())).collect();
    if data || ids != current {
        lib.shown.replace(photos.iter().map(|p| (p.id.clone(), p.clone())).collect());
        // Only what changed: a list filled anew starts at its top again.
        for (at, gone, come) in changes(&current, &ids) {
            let strs: Vec<&str> = ids[come].iter().map(|s| s.as_str()).collect();
            lib.model.splice(at as u32, gone as u32, &strs);
        }
        // Of the photos that stay, the facts (rating, flag, thumbnail) may have changed.
        for c in lib.cells.borrow().iter().filter_map(|w| w.upgrade()) {
            let id = c.id.borrow().clone();
            if let Some(p) = lib.shown.borrow().get(&id) {
                let key = thumb_key(p, app.thumb_version());
                let tex = lib.thumbs.get(&key, p).or_else(|| c.picture.paintable().and_downcast::<gtk::gdk::Texture>());
                c.show(p, key, tex, sel.contains(&id));
            }
        }
    } else {
        for c in lib.cells.borrow().iter().filter_map(|w| w.upgrade()) {
            c.set_selected(sel.contains(c.id.borrow().as_str()));
        }
    }
    let page = if !app.loaded() {
        "loading"
    } else if total == 0 {
        "empty"
    } else if photos.is_empty() {
        "nomatch"
    } else {
        "grid"
    };
    lib.stack.set_visible_child_name(page);
}

/// The selection ends: its buttons go away, and GTK gives their focus to the first photo, with the list back at its top.
/// So a photo in view gets it, one that stays when the selected ones are being removed.
fn keep_place(lib: &Rc<Lib>) {
    let height = lib.stack.height() as f32;
    let cells: Vec<Rc<Cell_>> = lib.cells.borrow().iter().filter_map(|w| w.upgrade()).collect();
    let in_view = cells.iter().filter(|c| c.root.is_mapped() && c.root.compute_bounds(&lib.stack).is_some_and(|b| b.y() >= 0.0 && b.y() + b.height() <= height));
    if let Some(c) = in_view.min_by_key(|c| c.ring.get_visible()) {
        c.root.grab_focus();
    }
}

/// A USB camera was connected: its page is one tap away.
fn camera_there(app: &App) {
    let a = app.clone();
    app.window().toast_action(t("USB camera"), t("Open"), move || crate::ui::camera_import::open(&a));
}

/// What turns the `old` list into the `new` one, the last change first: where, how many go, which ones of `new` come.
fn changes(old: &[String], new: &[String]) -> Vec<(usize, usize, std::ops::Range<usize>)> {
    if old == new {
        return vec![];
    }
    // Some were taken out and the rest is as it was: each run on its own, so that the photos in view stay in view.
    let mut runs: Vec<(usize, usize, std::ops::Range<usize>)> = vec![];
    let mut kept = 0;
    for (i, id) in old.iter().enumerate() {
        if new.get(kept) == Some(id) {
            kept += 1;
        } else if let Some(r) = runs.last_mut().filter(|r| r.0 + r.1 == i) {
            r.1 += 1;
        } else {
            runs.push((i, 1, 0..0));
        }
    }
    if kept == new.len() && runs.len() <= 100 {
        runs.reverse();
        return runs;
    }
    // Else the part between what is the same at the start and at the end.
    let start = old.iter().zip(new).take_while(|(a, b)| a == b).count();
    let end = old[start..].iter().rev().zip(new[start..].iter().rev()).take_while(|(a, b)| a == b).count();
    vec![(start, old.len() - start - end, start..new.len() - end)]
}

/// CtrlChip: a pill toggle (not a radio group: the app state decides which one is on).
pub fn chip(text: &str, on: bool, icon: Option<&str>, click: impl Fn() + 'static) -> gtk::Button {
    let b = match icon {
        // (Its rows scroll sideways, so a long name keeps its whole width.)
        Some(i) => gtk::Button::builder().child(&adw::ButtonContent::builder().label(text).icon_name(i).build()).build(),
        None => gtk::Button::with_label(text),
    };
    b.add_css_class("chip");
    if on {
        b.add_css_class("lumen-chip-on");
    }
    b.connect_clicked(move |_| click());
    b
}

fn build_selection_bar(lib: &Rc<Lib>) {
    let app = &lib.app;
    let bar = &lib.sel_bar;
    // Seven buttons spread over the pill (Arrangement.SpaceBetween), narrow enough for 360 px.
    bar.set_homogeneous(true);
    bar.set_spacing(0);
    bar.add_css_class("lumen-selbar");
    let a = app.clone();
    bar.append(&menu_button("starred-symbolic", t("Rate"), move || {
        (0..=5)
            .map(|r| {
                let a = a.clone();
                item(if r == 0 { t("No rating").to_string() } else { "★".repeat(r as usize) }, None, true, move || a.rate(a.selection().into_iter().collect(), r))
            })
            .collect()
    }));
    let a = app.clone();
    bar.append(&menu_button("lumenctrl-flag-symbolic", t("Flag"), move || {
        let (a1, a2, a3) = (a.clone(), a.clone(), a.clone());
        vec![
            item(t("Pick"), Some("lumenctrl-check-symbolic"), true, move || a1.flag(a1.selection().into_iter().collect(), 1)),
            item(t("Reject"), Some("window-close-symbolic"), true, move || a2.flag(a2.selection().into_iter().collect(), -1)),
            item(t("Clear flag"), None, true, move || a3.flag(a3.selection().into_iter().collect(), 0)),
        ]
    }));
    let a = app.clone();
    bar.append(&menu_button("folder-symbolic", t("Add to album"), move || {
        let mut v: Vec<MenuItem> = a
            .albums()
            .into_iter()
            .map(|al| {
                let a = a.clone();
                item(al.name.clone(), None, true, move || a.add_to_album(a.selection().into_iter().collect(), al.id.clone()))
            })
            .collect();
        if let Some(cur) = a.album_filter() {
            let a = a.clone();
            v.push(item(t("Remove from this album"), None, true, move || a.remove_from_album(a.selection().into_iter().collect(), cur.clone())));
        }
        let a = a.clone();
        v.push(item(t("New album…"), Some("folder-new-symbolic"), true, move || {
            let a2 = a.clone();
            text_dialog(a.window().widget(), t("New album"), "", t("Create"), move |n| a2.create_album(n, a2.selection().into_iter().collect()));
        }));
        v
    }));
    let a = app.clone();
    lib.paste_btn.connect_clicked(move |_| a.paste_to_selected());
    bar.append(&lib.paste_btn);
    let a = app.clone();
    bar.append(&icon_button("folder-download-symbolic", t("Export"), move || crate::ui::export_sheet::show(&a, a.selected_in_order())));
    // Create: collage, HDR merge, reel.
    {
        let a = app.clone();
        let create = menu_button("lumenctrl-collage-symbolic", t("Create collage or HDR"), move || {
            let sel = a.selection();
            let photos: Vec<Photo> = a.photos().into_iter().filter(|p| sel.contains(&p.id)).collect();
            let ordered: Vec<String> = photos.iter().map(|p| p.id.clone()).collect();
            let stills: Vec<String> = photos.iter().filter(|p| !p.is_video()).map(|p| p.id.clone()).collect();
            let videos: Vec<String> = photos.iter().filter(|p| p.is_video()).map(|p| p.id.clone()).collect();
            let (a1, a2, a3) = (a.clone(), a.clone(), a.clone());
            let (ns, nv) = (stills.len(), videos.len());
            vec![
                item(t("Collage"), Some("lumenctrl-collage-symbolic"), (2..=6).contains(&sel.len()), move || crate::ui::collage::open(&a1, ordered.clone())),
                item(f("Merge to HDR ({x} photos)", &[("x", &ns)]), Some("lumenctrl-hdr-symbolic"), (2..=7).contains(&ns), move || a2.merge_hdr(stills.clone())),
                item(f("Make reel ({x} videos)", &[("x", &nv)]), Some("lumenctrl-reel-symbolic"), nv >= 2, move || crate::ui::export_sheet::reel_sheet(&a3, videos.clone())),
            ]
        });
        bar.append(&create);
        let c = create.clone();
        let a = app.clone();
        app.on_view(move || c.set_sensitive(a.selection().len() >= 2));
        create.set_sensitive(false);
    }
    let a = app.clone();
    bar.append(&icon_button("user-trash-symbolic", t("Remove"), move || {
        let n = a.selection().len();
        let a2 = a.clone();
        confirm(a.window().widget(), &f("Remove {x} photo(s)?", &[("x", &n)]), t("This removes them and their edits from Lumen. Copies in your gallery are not affected."), t("Remove"), true, move || {
            a2.delete_photos(a2.selection().into_iter().collect())
        });
    }));
}

// ------------------------------------------------------------------------------------------ import

/// Import: the system's file chooser (through the portal), photos and videos, several at once.
pub fn pick_files(app: &App) {
    let filter = gtk::FileFilter::new();
    filter.set_name(Some(t("Photos")));
    filter.add_mime_type("image/*");
    filter.add_mime_type("video/*");
    let filters = gtk::gio::ListStore::new::<gtk::FileFilter>();
    filters.append(&filter);
    let d = gtk::FileDialog::builder().title(t("Import photos")).modal(true).filters(&filters).default_filter(&filter).build();
    crate::data::lock::expect_return();
    let a = app.clone();
    d.open_multiple(Some(app.window().widget()), gtk::gio::Cancellable::NONE, move |r| {
        if let Ok(list) = r {
            let files: Vec<PathBuf> = (0..list.n_items()).filter_map(|i| list.item(i).and_downcast::<gtk::gio::File>()).filter_map(|f| f.path()).collect();
            a.import(files);
        }
    });
}

// ------------------------------------------------------------------------------------------ camera

/// Desktop ids of the phone camera apps, best first.
const CAMERA_APPS: [&str; 6] = ["org.gnome.Snapshot.desktop", "org.postmarketos.Megapixels.desktop", "megapixels.desktop", "org.kde.kamoso.desktop", "org.gnome.Cheese.desktop", "cheese.desktop"];

fn camera_app() -> Option<gtk::gio::AppInfo> {
    let all = gtk::gio::AppInfo::all();
    for id in CAMERA_APPS {
        if let Some(a) = all.iter().find(|a| a.id().as_deref() == Some(id)) {
            return Some(a.clone());
        }
    }
    all.into_iter().find(|a| {
        let s = format!("{} {}", a.id().unwrap_or_default(), a.name()).to_lowercase();
        a.should_show() && (s.contains("camera") || s.contains("snapshot") || s.contains("megapixels"))
    })
}

fn launch_camera(lib: &Rc<Lib>) {
    let Some(info) = camera_app() else {
        lib.app.toast(t("No camera app available"));
        return;
    };
    crate::data::lock::expect_return();
    let ctx = gtk::gdk::Display::default().map(|d| d.app_launch_context());
    match info.launch(&[], ctx.as_ref()) {
        Ok(()) => lib.camera_since.set(Some(std::time::SystemTime::now() - std::time::Duration::from_secs(2))),
        Err(_) => lib.app.toast(t("No camera app available")),
    }
}

/// Where camera apps save: Pictures, Videos, and their Camera folders (Snapshot, Megapixels).
fn camera_dirs() -> Vec<PathBuf> {
    let home = glib::home_dir();
    let pics = glib::user_special_dir(glib::UserDirectory::Pictures).unwrap_or_else(|| home.join("Pictures"));
    let vids = glib::user_special_dir(glib::UserDirectory::Videos).unwrap_or_else(|| home.join("Videos"));
    let mut v = vec![];
    for base in [pics, vids] {
        for sub in ["", "Camera", "camera", "Megapixels"] {
            let d = if sub.is_empty() { base.clone() } else { base.join(sub) };
            if d.is_dir() && !v.contains(&d) {
                v.push(d);
            }
        }
    }
    v
}

/// Photos and videos in `dirs` changed since `since` (newest first). Not Pictures/Lumen: that's
/// where LumenCtrl itself exports.
pub fn new_camera_files(dirs: &[PathBuf], since: std::time::SystemTime) -> Vec<PathBuf> {
    let mut out: Vec<(std::time::SystemTime, PathBuf)> = vec![];
    for d in dirs {
        let Ok(rd) = std::fs::read_dir(d) else { continue };
        for e in rd.flatten() {
            let p = e.path();
            let Ok(m) = e.metadata() else { continue };
            if !m.is_file() || !crate::ui::app::is_media_name(&p.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default()) {
                continue;
            }
            let t = m.modified().unwrap_or(std::time::UNIX_EPOCH);
            if t >= since && !out.iter().any(|(_, q)| q == &p) {
                out.push((t, p));
            }
        }
    }
    out.sort_by(|a, b| b.0.cmp(&a.0));
    out.into_iter().map(|(_, p)| p).collect()
}

fn camera_returned(lib: &Rc<Lib>) {
    let Some(since) = lib.camera_since.get() else { return };
    if crate::data::lock::is_locked() {
        // After the lock screen.
        let l = Rc::downgrade(lib);
        glib::timeout_add_local_once(std::time::Duration::from_millis(700), move || {
            if let Some(lib) = l.upgrade() {
                camera_returned(&lib);
            }
        });
        return;
    }
    lib.camera_since.set(None);
    let files = new_camera_files(&camera_dirs(), since);
    if files.is_empty() {
        return;
    }
    let names: Vec<String> = files.iter().take(6).filter_map(|p| p.file_name().map(|n| n.to_string_lossy().to_string())).collect();
    let mut body = names.join("\n");
    if files.len() > names.len() {
        body.push_str("\n…");
    }
    let d = adw::AlertDialog::new(Some(t("Take a photo")), Some(&body));
    d.add_responses(&[("cancel", t("Cancel")), ("ok", &f("Import {x}", &[("x", &files.len())]))]);
    d.set_response_appearance("ok", adw::ResponseAppearance::Suggested);
    d.set_default_response(Some("ok"));
    d.set_close_response("cancel");
    let a = lib.app.clone();
    d.connect_response(None, move |_, r| {
        if r == "ok" {
            a.import(files.clone());
        }
    });
    d.present(Some(lib.app.window().widget()));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_what_changed() {
        let l = |s: &str| s.chars().map(|c| c.to_string()).collect::<Vec<_>>();
        assert_eq!(changes(&l("abcdef"), &l("abcdef")), vec![]);
        assert_eq!(changes(&l("abcdef"), &l("adf")), vec![(4, 1, 0..0), (1, 2, 0..0)]);
        assert_eq!(changes(&l("bc"), &l("abc")), vec![(0, 0, 0..1)]);
        for (a, b) in [("abcdef", "adf"), ("abcdef", "fedcba"), ("", "abc"), ("abc", ""), ("abc", "xbc"), ("abc", "abxc"), ("abcd", "acbd"), ("aab", "ab")] {
            let (mut now, new) = (l(a), l(b));
            for (at, gone, come) in changes(&now.clone(), &new) {
                now.splice(at..at + gone, new[come].iter().cloned());
            }
            assert_eq!(now, new, "{a} -> {b}");
        }
    }

    #[test]
    fn finds_new_camera_files() {
        let d = std::env::temp_dir().join(format!("lumen-camret-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("Camera")).unwrap();
        let since = std::time::SystemTime::now() - std::time::Duration::from_secs(1);
        std::fs::write(d.join("Camera/IMG_1.jpg"), b"x").unwrap();
        std::fs::write(d.join("VID_1.mp4"), b"x").unwrap();
        std::fs::write(d.join("notes.txt"), b"x").unwrap();
        let found = new_camera_files(&[d.clone(), d.join("Camera")], since);
        assert_eq!(found.len(), 2);
        assert!(new_camera_files(&[d.clone()], std::time::SystemTime::now() + std::time::Duration::from_secs(60)).is_empty());
        let _ = std::fs::remove_dir_all(&d);
    }
}
