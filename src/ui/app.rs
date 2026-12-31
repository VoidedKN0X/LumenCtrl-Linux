// SPDX-License-Identifier: GPL-3.0-only
//! App-wide state shared by every screen (the library half of LumenViewModel.kt): the catalog,
//! settings, the edit clipboard, presets and LUTs, the busy indicator, the library's view state
//! (search, filter chips, album, sort, selection) and the library's jobs (import, rate, flag,
//! albums, delete, paste settings, export and share, video export and reels, HDR merge, collage,
//! library backup, settings file). The editors keep their own session state (ui/editor,
//! ui/video_editor) and talk to the rest through this.
//!
//! Contract used by the editors (keep these signatures): catalog(), settings(),
//! update_settings(), window(), refresh(), clipboard(), set_clipboard(), user_presets(),
//! set_user_presets(), toast(), busy(). Also for them: `extras_for()`, `render_thumb()` (refresh
//! the grid thumbnail after an edit), `render_edited()`, `export_photos()`, `export_videos()`.
//!
//! Heavy work runs on worker threads ([`spawn`]); results come back to the GTK main thread.

use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use adw::prelude::*;
use gtk::glib;

use crate::data::catalog::{Album, Catalog, LibFilter, Photo, SortOrder};
use crate::data::paths;
use crate::data::settings::{ExportOptions, Settings};
use crate::i18n::{f, t};
use crate::img::Rgba;
use crate::model::params::{EditParams, MaskType};
use crate::model::presets::UserPreset;
use crate::render::export::{self as rexport, Extras};
use crate::ui::window::Window;

/// Runs `work` on a worker thread and hands its result to `done` on the GTK main thread.
pub fn spawn<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static, done: impl FnOnce(T) + 'static) {
    let (tx, rx) = async_channel::bounded::<T>(1);
    std::thread::spawn(move || {
        let _ = tx.send_blocking(work());
    });
    glib::spawn_future_local(async move {
        if let Ok(v) = rx.recv().await {
            done(v);
        }
    });
}

/// Sends progress text from a worker thread to the busy indicator (only when it changed).
#[derive(Clone)]
pub struct Progress(async_channel::Sender<String>);

impl Progress {
    pub fn set(&self, text: String) {
        let _ = self.0.try_send(text);
    }
}

/// Files that are neither a photo nor a video by their name: skipped by the picker filter and the
/// camera scan (the catalog sniffs the content anyway).
pub fn is_media_name(name: &str) -> bool {
    let ext = name.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase()).unwrap_or_default();
    const EXT: [&str; 21] = [
        "jpg", "jpeg", "png", "webp", "heic", "heif", "hif", "avif", "tif", "tiff", "gif", "bmp", "dng", "mp4", "mov", "m4v", "3gp", "webm", "mkv", "avi", "mts",
    ];
    EXT.contains(&ext.as_str())
}

/// The library file name Android uses for exports: the photo's name without extension (only
/// letters, digits, _ and -, at most 40), a time stamp and the position in a batch.
pub fn export_base_name(name: &str, stamp: &str, index: usize, count: usize) -> String {
    let stem = name.rsplit_once('.').map(|(s, _)| s).unwrap_or(name);
    let stem = if stem.trim().is_empty() { "Lumen" } else { stem };
    let clean: String = stem.chars().map(|c| if c.is_ascii_alphanumeric() || c == '_' || c == '-' { c } else { '_' }).take(40).collect();
    let mut s = format!("{clean}_{stamp}");
    if count > 1 {
        s.push_str(&format!("_{}", index + 1));
    }
    s
}

/// Android's sentences name Movies/Lumen; on Linux videos go to Videos/Lumen.
pub(crate) fn videos_folder(s: String) -> String {
    s.replace("Movies/Lumen", "Videos/Lumen")
}

/// What one photo needs to render besides its edit: the AI mask atlas and the denoised base.
pub fn extras_for(photo: &Photo, params: &EditParams) -> Extras {
    let ai_atlas = if params.masks.iter().any(|m| m.kind == MaskType::Ai) {
        crate::ai::segmenter::build_atlas(&params.masks, &crate::ai::segmenter::load_ai_masks(&photo.id))
    } else {
        None
    };
    Extras { ai_atlas, denoised_file: Some(crate::ai::denoiser::file_for(&photo.original)) }
}

/// A photo (or a video's frame) with its edit, long edge `max_dim` (LumenViewModel.renderEdited:
/// slideshow, collage). Worker thread.
pub fn render_edited(catalog: &Catalog, id: &str, max_dim: u32) -> Option<Rgba> {
    let p = catalog.photo(id);
    let params = catalog.load_params(&p);
    if p.is_video() {
        let src = crate::video::frames::frame_at(&p.original, params.video.trim_start_ms + 500, max_dim)?;
        if params.is_default() {
            return Some(src);
        }
        return rexport::render(src, &params, Some(max_dim), &Extras::default(), None, false, None).ok().map(|r| r.image);
    }
    if params.is_default() {
        return rexport::load_source(&p.original, &params, max_dim).ok();
    }
    rexport::render_photo(&p.original, &params, max_dim, &extras_for(&p, &params)).ok()
}

/// Refreshes a photo's grid thumbnail after its edit changed (LumenViewModel.renderThumb):
/// decoded at 1024, rendered at 512. Worker thread.
pub fn render_thumb(catalog: &Catalog, photo: &Photo, params: &EditParams) {
    catalog.refresh_thumb(photo, params, &|ph, p| {
        let src = if ph.is_video() {
            crate::video::frames::frame_at(&ph.original, p.video.trim_start_ms + 500, 1024)?
        } else {
            rexport::load_source(&ph.original, p, 1024).ok()?
        };
        let extras = if ph.is_video() { Extras::default() } else { extras_for(ph, p) };
        let dn = if ph.is_video() { None } else { rexport::load_denoised(&ph.original, p, &extras, src.long_edge()) };
        let gain = if ph.is_video() { None } else { crate::media::ultrahdr::read_source_gain(&ph.original) };
        rexport::render(src, p, Some(512), &extras, gain, false, dn).ok().map(|r| r.image)
    });
}

#[derive(Clone)]
pub struct App(Rc<Inner>);

struct Lib {
    all: Vec<Photo>,
    albums: Vec<Album>,
    query: String,
    filter: LibFilter,
    album: Option<String>,
    sort: SortOrder,
    selection: HashSet<String>,
    loaded: bool,
}

struct Inner {
    win: Window,
    catalog: Arc<Catalog>,
    settings: RefCell<Settings>,
    clipboard: RefCell<Option<EditParams>>,
    user_presets: RefCell<Vec<UserPreset>>,
    lib: RefCell<Lib>,
    /// Bumped when thumbnails were re-rendered (paste settings), so the grid reloads them.
    thumb_version: Cell<u64>,
    /// Called after the library changed (imports, deletes, edits saved): the library page reloads.
    on_refresh: RefCell<Vec<Rc<dyn Fn()>>>,
    /// Called when the library's view changed (search, filter, album, sort, selection).
    on_view: RefCell<Vec<Rc<dyn Fn()>>>,
    /// Busy text shown over the library ("Exporting…"), or None.
    on_busy: RefCell<Vec<Rc<dyn Fn(Option<&str>)>>>,
    busy_box: gtk::Box,
    busy_label: gtk::Label,
}

thread_local! {
    static CURRENT: RefCell<Option<App>> = const { RefCell::new(None) };
}

impl App {
    pub fn new(win: &Window) -> App {
        // The busy veil goes over the whole window (library and editors), like Android's.
        let busy_label = gtk::Label::builder().wrap(true).justify(gtk::Justification::Center).css_classes(["mono-label"]).build();
        let busy_box = gtk::Box::builder().orientation(gtk::Orientation::Vertical).spacing(16).valign(gtk::Align::Fill).halign(gtk::Align::Fill).css_classes(["lumen-busy"]).visible(false).build();
        let inner = gtk::Box::builder().orientation(gtk::Orientation::Vertical).spacing(16).valign(gtk::Align::Center).halign(gtk::Align::Center).vexpand(true).build();
        let sp = adw::Spinner::new();
        sp.set_size_request(36, 36);
        inner.append(&sp);
        inner.append(&busy_label);
        busy_box.append(&inner);
        if let Some(content) = win.widget().content() {
            if content.downcast_ref::<gtk::Overlay>().is_none_or(|o| o.widget_name() != "lumen-root") {
                win.widget().set_content(None::<&gtk::Widget>);
                let ov = gtk::Overlay::builder().name("lumen-root").child(&content).build();
                ov.add_overlay(&busy_box);
                win.widget().set_content(Some(&ov));
            } else if let Some(ov) = content.downcast_ref::<gtk::Overlay>() {
                ov.add_overlay(&busy_box);
            }
        }
        let settings = Settings::load();
        // Video exports started without a sheet use the remembered frame-rate choice too.
        crate::video::export::KEEP_SOURCE_FPS.store(settings.video_keep_fps, std::sync::atomic::Ordering::Relaxed);
        let app = App(Rc::new(Inner {
            win: win.clone(),
            catalog: Arc::new(Catalog::new()),
            settings: RefCell::new(settings),
            clipboard: RefCell::new(None),
            user_presets: RefCell::new(crate::data::user_presets::UserPresets::default().load()),
            lib: RefCell::new(Lib {
                all: vec![],
                albums: vec![],
                query: String::new(),
                filter: LibFilter::All,
                album: None,
                sort: SortOrder::Newest,
                selection: HashSet::new(),
                loaded: false,
            }),
            thumb_version: Cell::new(0),
            on_refresh: RefCell::new(vec![]),
            on_view: RefCell::new(vec![]),
            on_busy: RefCell::new(vec![]),
            busy_box,
            busy_label,
        }));
        // Edited copies made for sharing, and exports that failed part-way, never stay behind
        // (LumenViewModel.init). The capture folder of the camera is not touched.
        std::thread::spawn(|| {
            let _ = std::fs::remove_dir_all(paths::cache_dir().join("share"));
            let _ = std::fs::remove_dir_all(paths::cache_dir().join("export"));
        });
        CURRENT.with(|c| c.replace(Some(app.clone())));
        app.refresh();
        app
    }

    pub fn window(&self) -> Window {
        self.0.win.clone()
    }

    pub fn catalog(&self) -> Arc<Catalog> {
        self.0.catalog.clone()
    }

    pub fn settings(&self) -> Settings {
        self.0.settings.borrow().clone()
    }

    /// Changes and saves the settings.
    pub fn update_settings(&self, f: impl FnOnce(&mut Settings)) {
        let mut s = self.0.settings.borrow_mut();
        f(&mut s);
        // Settings saves all of its fields on any update: this stores whatever `f` changed.
        let e = s.export.clone();
        s.update_export(e);
    }

    pub fn toast(&self, text: &str) {
        self.0.win.toast(text);
    }

    /// Reloads the library from disk, then tells every page.
    pub fn refresh(&self) {
        let cat = self.catalog();
        let me = self.clone();
        spawn(
            move || (cat.photos(), cat.albums()),
            move |(all, albums)| {
                {
                    let mut l = me.0.lib.borrow_mut();
                    let present: HashSet<&str> = all.iter().map(|p| p.id.as_str()).collect();
                    l.selection.retain(|id| present.contains(id.as_str()));
                    if l.album.as_ref().is_some_and(|a| !albums.iter().any(|x| &x.id == a)) {
                        l.album = None;
                    }
                    l.all = all;
                    l.albums = albums;
                    l.loaded = true;
                }
                let fs: Vec<_> = me.0.on_refresh.borrow().clone();
                for f in fs {
                    f();
                }
                crate::ui::window::tell_unreadable(me.0.win.widget());
            },
        );
    }

    pub fn on_refresh(&self, f: impl Fn() + 'static) {
        self.0.on_refresh.borrow_mut().push(Rc::new(f));
    }

    pub fn on_view(&self, f: impl Fn() + 'static) {
        self.0.on_view.borrow_mut().push(Rc::new(f));
    }

    fn view_changed(&self) {
        let fs: Vec<_> = self.0.on_view.borrow().clone();
        for f in fs {
            f();
        }
    }

    pub fn busy(&self, text: Option<&str>) {
        self.0.busy_box.set_visible(text.is_some());
        if let Some(t) = text {
            self.0.busy_label.set_label(&t.to_uppercase());
        }
        let fs: Vec<_> = self.0.on_busy.borrow().clone();
        for f in fs {
            f(text);
        }
    }

    pub fn is_busy(&self) -> bool {
        self.0.busy_box.is_visible()
    }

    /// A channel whose messages become the busy text (for workers).
    pub fn progress(&self) -> Progress {
        let (tx, rx) = async_channel::unbounded::<String>();
        let me = self.clone();
        glib::spawn_future_local(async move {
            while let Ok(mut s) = rx.recv().await {
                // Only the newest one matters.
                while let Ok(n) = rx.try_recv() {
                    s = n;
                }
                if me.is_busy() {
                    me.busy(Some(&s));
                }
            }
        });
        Progress(tx)
    }

    pub fn clipboard(&self) -> Option<EditParams> {
        self.0.clipboard.borrow().clone()
    }

    pub fn set_clipboard(&self, p: Option<EditParams>) {
        self.0.clipboard.replace(p);
        self.view_changed();
    }

    pub fn user_presets(&self) -> Vec<UserPreset> {
        self.0.user_presets.borrow().clone()
    }

    /// Replaces and saves the user's presets.
    pub fn set_user_presets(&self, list: Vec<UserPreset>) -> bool {
        let ok = crate::saved::tell(crate::data::user_presets::UserPresets::default().save(&list));
        self.0.user_presets.replace(list);
        ok
    }

    // ---- Library view state ----

    pub fn loaded(&self) -> bool {
        self.0.lib.borrow().loaded
    }
    pub fn all_photos(&self) -> Vec<Photo> {
        self.0.lib.borrow().all.clone()
    }
    pub fn photo_count(&self) -> (usize, usize) {
        let l = self.0.lib.borrow();
        (l.all.len(), l.all.iter().filter(|p| p.edited).count())
    }
    pub fn find(&self, id: &str) -> Option<Photo> {
        self.0.lib.borrow().all.iter().find(|p| p.id == id).cloned()
    }
    pub fn albums(&self) -> Vec<Album> {
        self.0.lib.borrow().albums.clone()
    }
    /// What the grid shows (LumenViewModel.photos).
    pub fn photos(&self) -> Vec<Photo> {
        let l = self.0.lib.borrow();
        crate::data::catalog::filter_photos(&l.all, &l.query, l.filter, l.album.as_deref(), l.sort)
    }
    pub fn query(&self) -> String {
        self.0.lib.borrow().query.clone()
    }
    pub fn set_query(&self, q: &str) {
        self.0.lib.borrow_mut().query = q.to_string();
        self.view_changed();
    }
    pub fn filter(&self) -> LibFilter {
        self.0.lib.borrow().filter
    }
    pub fn set_filter(&self, f: LibFilter) {
        self.0.lib.borrow_mut().filter = f;
        self.view_changed();
    }
    pub fn sort(&self) -> SortOrder {
        self.0.lib.borrow().sort
    }
    pub fn set_sort(&self, s: SortOrder) {
        self.0.lib.borrow_mut().sort = s;
        self.view_changed();
    }
    pub fn album_filter(&self) -> Option<String> {
        self.0.lib.borrow().album.clone()
    }
    pub fn set_album_filter(&self, a: Option<String>) {
        self.0.lib.borrow_mut().album = a;
        self.view_changed();
    }
    pub fn selection(&self) -> HashSet<String> {
        self.0.lib.borrow().selection.clone()
    }
    pub fn selecting(&self) -> bool {
        !self.0.lib.borrow().selection.is_empty()
    }
    /// The selected ids in grid order.
    pub fn selected_in_order(&self) -> Vec<String> {
        let sel = self.selection();
        self.photos().into_iter().filter(|p| sel.contains(&p.id)).map(|p| p.id).collect()
    }
    pub fn toggle_select(&self, id: &str) {
        {
            let mut l = self.0.lib.borrow_mut();
            if !l.selection.remove(id) {
                l.selection.insert(id.to_string());
            }
        }
        self.view_changed();
    }
    pub fn select_all(&self) {
        let ids: HashSet<String> = self.photos().into_iter().map(|p| p.id).collect();
        self.0.lib.borrow_mut().selection = ids;
        self.view_changed();
    }
    pub fn clear_selection(&self) {
        self.0.lib.borrow_mut().selection.clear();
        self.view_changed();
    }
    pub fn thumb_version(&self) -> u64 {
        self.0.thumb_version.get()
    }

    // ---- Opening ----

    /// Opens a photo in the editor, a video in the video editor.
    pub fn open(&self, photo: &Photo) {
        if photo.is_video() {
            crate::ui::video_editor::open(self, &photo.id);
        } else {
            crate::ui::editor::open(self, &photo.id);
        }
    }

    // ---- Import ----

    /// Copies files into the library (the originals are never changed); into the album shown.
    pub fn import(&self, files: Vec<PathBuf>) {
        if files.is_empty() {
            return;
        }
        let n = files.len();
        self.busy(Some(&f("Importing {x} photo(s)", &[("x", &n)])));
        let (cat, album, me) = (self.catalog(), self.album_filter(), self.clone());
        spawn(
            move || {
                let ids = cat.import(&files);
                if let Some(a) = album {
                    cat.add_to_album(&ids, &a);
                }
                (ids.len(), if ids.len() < n { Catalog::why_not(&files) } else { None })
            },
            move |(done, why)| {
                me.busy(None);
                me.refresh();
                me.toast(&if done == n {
                    f("Imported {x} photo(s)", &[("x", &done)])
                } else {
                    let some = f("Imported {x} of {y}", &[("x", &done), ("y", &n)]);
                    why.map_or(some.clone(), |w| format!("{some}. {w}"))
                });
            },
        );
    }

    /// "Open with" / "Edit with": imports the files and opens the first in its editor.
    pub fn import_and_open(&self, files: Vec<PathBuf>) {
        if files.is_empty() {
            return;
        }
        self.busy(Some(t("Opening for editing…")));
        let (cat, me) = (self.catalog(), self.clone());
        spawn(
            move || {
                let first = cat.import(&files[..1]).into_iter().next().map(|id| cat.photo(&id));
                cat.import(&files[1..]);
                let why = if first.is_none() { Catalog::why_not(&files[..1]) } else { None };
                (first, why)
            },
            move |(photo, why)| {
                me.busy(None);
                me.refresh();
                match photo {
                    Some(p) => {
                        me.clear_selection();
                        me.open(&p);
                    }
                    None => me.toast(why.as_deref().unwrap_or(t("Couldn't open this file for editing"))),
                }
            },
        );
    }

    // ---- Batch: rating, flags, albums ----

    fn meta_job(&self, work: impl FnOnce(&Catalog) + Send + 'static) {
        let (cat, me) = (self.catalog(), self.clone());
        spawn(move || work(&cat), move |_| me.refresh());
    }

    pub fn rate(&self, ids: Vec<String>, rating: i32) {
        self.meta_job(move |c| c.rate(&ids, rating));
    }
    pub fn flag(&self, ids: Vec<String>, flag: i32) {
        self.meta_job(move |c| c.flag(&ids, flag));
    }
    pub fn add_to_album(&self, ids: Vec<String>, album: String) {
        self.meta_job(move |c| {
            c.add_to_album(&ids, &album);
        });
    }
    pub fn remove_from_album(&self, ids: Vec<String>, album: String) {
        self.meta_job(move |c| c.remove_from_album(&ids, &album));
    }

    pub fn create_album(&self, name: String, add: Vec<String>) {
        let (cat, me) = (self.catalog(), self.clone());
        spawn(
            move || {
                let a = cat.create_album(&name)?;
                (add.is_empty() || cat.add_to_album(&add, &a.id)).then_some((a, add.len()))
            },
            move |r| {
                me.refresh();
                // (saved.rs says when it couldn't be saved.)
                let Some((a, n)) = r else { return };
                me.toast(&if n == 0 { t("Album created").to_string() } else { f("Added {x} to {y}", &[("x", &n), ("y", &a.name)]) });
            },
        );
    }
    pub fn rename_album(&self, id: String, name: String) {
        self.meta_job(move |c| c.rename_album(&id, &name));
    }
    pub fn delete_album(&self, id: String) {
        if self.album_filter().as_deref() == Some(id.as_str()) {
            self.set_album_filter(None);
        }
        self.meta_job(move |c| c.delete_album(&id));
    }

    pub fn delete_photos(&self, ids: Vec<String>) {
        let n = ids.len();
        let (cat, me) = (self.catalog(), self.clone());
        let photos: Vec<Photo> = self.all_photos().into_iter().filter(|p| ids.contains(&p.id)).collect();
        spawn(
            move || {
                let left: Vec<&Photo> = photos.iter().filter(|p| !cat.delete(p)).collect();
                for p in &left {
                    // Its edit may be gone, or only the small picture of it: the list shows it as it is now.
                    let now = cat.photo(&p.id);
                    render_thumb(&cat, &now, &cat.load_params(&now));
                }
                left.len()
            },
            move |left| {
                if left > 0 {
                    me.0.thumb_version.set(me.0.thumb_version.get() + 1);
                }
                me.clear_selection();
                me.refresh();
                me.toast(&if left == 0 { f("Removed {x} photo(s)", &[("x", &n)]) } else { t("Couldn't delete everything. Is this phone's storage full or read-only?").to_string() });
            },
        );
    }

    /// Pastes the copied settings onto the selected photos (and re-renders their thumbnails).
    pub fn paste_to_selected(&self) {
        let Some(c) = self.clipboard() else { return };
        let ids = self.selection();
        let n = ids.len();
        let photos: Vec<Photo> = self.all_photos().into_iter().filter(|p| ids.contains(&p.id)).collect();
        self.busy(Some(t("Pasting settings")));
        let (cat, me) = (self.catalog(), self.clone());
        spawn(
            move || {
                let mut ok = true;
                for p in &photos {
                    let merged = cat.load_params(p).paste_adjustments_from(&c);
                    if !crate::saved::tell(cat.save_params(p, &merged)) {
                        ok = false;
                        continue;
                    }
                    let p2 = cat.photo(&p.id);
                    render_thumb(&cat, &p2, &merged);
                }
                ok
            },
            move |ok| {
                me.busy(None);
                me.0.thumb_version.set(me.0.thumb_version.get() + 1);
                me.refresh();
                if !ok {
                    return;
                }
                me.toast(&f("Pasted settings to {x} photo(s)", &[("x", &n)]));
            },
        );
    }

    // ---- Export and share ----

    /// Exports photos with their edits to Pictures/Lumen, or renders them for sharing. Videos in
    /// the list go through the video exporter at 1080p (LumenViewModel.exportPhotos).
    pub fn export_photos(&self, all_ids: Vec<String>, options: ExportOptions, share: bool) {
        let all = self.all_photos();
        let is_video = |id: &String| all.iter().find(|p| &p.id == id).is_some_and(|p| p.is_video());
        let videos: Vec<String> = all_ids.iter().filter(|id| is_video(id)).cloned().collect();
        let ids: Vec<String> = all_ids.into_iter().filter(|id| !videos.contains(id)).collect();
        if !videos.is_empty() {
            self.export_videos(videos, crate::video::export::DEFAULT_EDGE, share, false);
        }
        if ids.is_empty() {
            return;
        }
        let n = ids.len();
        self.busy(Some(&if n == 1 { t("Exporting").to_string() } else { f("Exporting {x} photos", &[("x", &n)]) }));
        let (cat, me) = (self.catalog(), self.clone());
        spawn(
            move || -> Result<Vec<PathBuf>, String> {
                let out_dir = if share { paths::cache_dir().join("share") } else { paths::gallery_dir(false) };
                if share {
                    let _ = std::fs::remove_dir_all(&out_dir);
                }
                let stamp = rexport::stamp();
                let mut files = vec![];
                for (i, id) in ids.iter().enumerate() {
                    let p = cat.photo(id);
                    let params = cat.load_params(&p);
                    let base = export_base_name(&p.meta.name, &stamp, i, n);
                    files.push(rexport::render_to_file(&p.original, &params, &options, &out_dir, &base, &extras_for(&p, &params))?);
                }
                Ok(files)
            },
            move |r| {
                me.busy(None);
                match r {
                    Ok(files) if share => me.share(files),
                    Ok(_) => me.toast(&f("Saved {x} to Pictures/Lumen", &[("x", &n)])),
                    Err(e) => me.toast(&f("Export failed: {x}", &[("x", &crate::plain::cause(&e))])),
                }
            },
        );
    }

    /// Exports videos (each with its edit) to Videos/Lumen or for sharing; `reel` joins them into
    /// one video, which is also added to the library (LumenViewModel.exportVideos).
    pub fn export_videos(&self, ids: Vec<String>, max_edge: u32, share: bool, reel: bool) {
        let (cat, me) = (self.catalog(), self.clone());
        let progress = self.progress();
        self.busy(Some(if reel { t("Rendering reel") } else { t("Exporting") }));
        spawn(
            move || -> Result<(Vec<PathBuf>, usize, bool), String> {
                let clips: Vec<(PathBuf, EditParams)> = ids
                    .iter()
                    .map(|id| cat.photo(id))
                    .filter(|p| p.is_video())
                    .map(|p| {
                        let params = cat.load_params(&p);
                        (p.original, params)
                    })
                    .collect();
                if clips.is_empty() {
                    return Ok((vec![], 0, false));
                }
                let jobs: Vec<Vec<(PathBuf, EditParams)>> = if reel { vec![clips] } else { clips.into_iter().map(|c| vec![c]).collect() };
                // Not in the gallery until it is whole: closing the app halfway left a broken video there.
                let out_dir = paths::cache_dir().join(if share { "share" } else { "export" });
                if share {
                    let _ = std::fs::remove_dir_all(&out_dir);
                }
                std::fs::create_dir_all(&out_dir).map_err(|e| e.to_string())?;
                let cancel = AtomicBool::new(false);
                let mut files = vec![];
                let mut audio_dropped = false;
                let total = jobs.len();
                for (j, job) in jobs.iter().enumerate() {
                    let label = if reel { t("Rendering reel").to_string() } else { f("Exporting video {x} of {y}", &[("x", &(j + 1)), ("y", &total)]) };
                    progress.set(label.clone());
                    let out = out_dir.join(crate::video::export::output_name(reel, j + 1));
                    let last = std::cell::Cell::new(-1i32);
                    let on = |fr: f32| {
                        let pc = (fr * 100.0) as i32;
                        if pc != last.get() {
                            last.set(pc);
                            progress.set(format!("{label} · {pc}%"));
                        }
                    };
                    let r = if reel {
                        crate::video::reel::make_reel(job, &out, max_edge, &on, &cancel)
                    } else {
                        let clip = crate::video::export::Clip::open(&job[0].0, job[0].1.clone())?;
                        crate::video::export::export(&[clip], &out, max_edge, &on, &cancel)
                    };
                    match r {
                        Ok(audio_ok) => {
                            audio_dropped |= !audio_ok;
                            let out = if share { out } else { crate::ui::video_editor::export::into_gallery(&out)? };
                            if reel && !share {
                                cat.import(std::slice::from_ref(&out));
                            }
                            files.push(out);
                        }
                        Err(e) => {
                            let _ = std::fs::remove_file(&out);
                            return Err(e);
                        }
                    }
                }
                Ok((files, total, audio_dropped))
            },
            move |r| {
                me.busy(None);
                me.refresh();
                match r {
                    Ok((files, _, _)) if files.is_empty() => {}
                    Ok((files, _, _)) if share => me.share(files),
                    Ok((_, n, dropped)) => {
                        let mut s = if reel { t("Reel saved to Movies/Lumen and your library").to_string() } else { f("Saved {x} video(s) to Movies/Lumen", &[("x", &n)]) };
                        if dropped {
                            s.push_str(t(" · audio left out (speed change, mixed formats or one that can't be read)"));
                        }
                        me.toast(&videos_folder(s));
                    }
                    Err(e) => me.toast(&f("Video export failed: {x}", &[("x", &crate::plain::cause(&e.to_string()))])),
                }
            },
        );
    }

    /// Hands rendered files to another app: Linux's nearest thing to Android's share sheet is the
    /// "Open with" chooser (the portal's app chooser). Several files: their folder is opened, so
    /// they can be sent from the file manager.
    pub fn share(&self, files: Vec<PathBuf>) {
        let Some(first) = files.first() else { return };
        crate::data::lock::expect_return();
        let file = gtk::gio::File::for_path(first);
        let launcher = gtk::FileLauncher::new(Some(&file));
        let me = self.clone();
        let win = self.0.win.widget().clone();
        if files.len() == 1 {
            launcher.set_always_ask(true);
            launcher.launch(Some(&win), gtk::gio::Cancellable::NONE, move |r| {
                if let Err(e) = r {
                    if !e.matches(gtk::DialogError::Dismissed) && !e.matches(gtk::DialogError::Cancelled) {
                        me.toast(e.message());
                    }
                }
            });
        } else {
            launcher.open_containing_folder(Some(&win), gtk::gio::Cancellable::NONE, move |r| {
                if let Err(e) = r {
                    me.toast(e.message());
                }
            });
        }
    }

    // ---- Create: HDR merge, collage ----

    /// Merges 2-7 bracketed exposures into a new Ultra HDR photo in the library.
    pub fn merge_hdr(&self, ids: Vec<String>) {
        if ids.len() < 2 {
            return;
        }
        self.busy(Some(&f("Merging {x} exposures to HDR", &[("x", &ids.len())])));
        let (cat, me) = (self.catalog(), self.clone());
        spawn(
            move || -> Result<(), String> {
                let files: Vec<PathBuf> = ids.iter().map(|id| cat.photo(id)).filter(|p| !p.is_video()).map(|p| p.original).collect();
                merge_hdr_files(&cat, &files).map(|_| ())
            },
            move |r| {
                me.busy(None);
                match r {
                    Ok(()) => {
                        me.clear_selection();
                        me.toast(t("HDR photo added to your library"));
                    }
                    Err(e) => me.toast(&f("HDR merge failed: {x}", &[("x", &crate::plain::cause(&e.to_string()))])),
                }
                me.refresh();
            },
        );
    }

    /// Saves a collage to Pictures/Lumen and adds it to the library.
    pub fn save_collage(&self, picture: Rgba) {
        self.busy(Some(t("Saving collage")));
        let (cat, me) = (self.catalog(), self.clone());
        spawn(
            move || -> Result<(), String> {
                let stamp = rexport::stamp();
                let file = rexport::unique(&paths::gallery_dir(false), &format!("Lumen_collage_{stamp}"), "jpg");
                crate::media::encode::save_jpeg(&picture, &file, 94)?;
                cat.import_rgba(&picture, &f("Collage {x}", &[("x", &stamp)])).map_err(|e| e.to_string())?;
                Ok(())
            },
            move |r| {
                me.busy(None);
                match r {
                    Ok(()) => me.toast(t("Collage saved to Pictures/Lumen and your library")),
                    Err(e) => me.toast(&f("Couldn't save collage: {x}", &[("x", &crate::plain::cause(&e.to_string()))])),
                }
                me.refresh();
            },
        );
    }

    // ---- Library backup ----

    pub fn export_library(&self, dest: PathBuf, password: Option<String>) {
        self.busy(Some(t("Exporting library…")));
        let progress = self.progress();
        let me = self.clone();
        spawn(
            move || {
                let cancel = AtomicBool::new(false);
                crate::data::archive::export(&dest, password.as_deref(), &|done, total| progress.set(f("Exporting library · {x} of {y}", &[("x", &done), ("y", &total)])), &cancel)
            },
            move |r| {
                me.busy(None);
                match r {
                    Ok(()) => me.toast(t("Library exported")),
                    Err(e) => me.toast(&f("Library export failed: {x}", &[("x", &crate::plain::cause(&e.to_string()))])),
                }
            },
        );
    }

    /// Reads a library file and hands its summary to `then` (nothing changes yet). A protected file
    /// goes to `ask` instead when the password is missing or doesn't open it, with what was wrong.
    pub fn inspect_library(&self, src: PathBuf, password: Option<String>, then: impl FnOnce(crate::data::archive::Summary) + 'static, ask: impl FnOnce(Option<&'static str>) + 'static) {
        self.busy(Some(t("Reading the library file…")));
        let me = self.clone();
        spawn(
            move || crate::data::archive::inspect(&src, password.as_deref(), &AtomicBool::new(false)),
            move |r| {
                me.busy(None);
                match r {
                    Ok(s) => then(s),
                    Err(crate::data::archive::ArchiveError::NeedsPassword) => ask(None),
                    Err(crate::data::archive::ArchiveError::WrongPassword) => ask(Some(t("Wrong password"))),
                    Err(crate::data::archive::ArchiveError::Damaged) => me.toast(t("This file is damaged or incomplete")),
                    Err(crate::data::archive::ArchiveError::NotALibrary) => me.toast(t("That isn't a LumenCtrl library file")),
                    Err(e) => me.toast(&f("Couldn't read the file: {x}", &[("x", &crate::plain::cause(&e.to_string()))])),
                }
            },
        );
    }

    pub fn import_library(&self, src: PathBuf, password: Option<String>) {
        self.busy(Some(t("Importing library…")));
        let progress = self.progress();
        let me = self.clone();
        spawn(
            move || crate::data::archive::import(&src, password.as_deref(), &|n, _| progress.set(f("Importing library · {x} files", &[("x", &n)])), &AtomicBool::new(false)),
            move |r| {
                me.busy(None);
                match r {
                    Ok(r) => me.toast(&f(
                        "Imported {x} photos and videos, {y} albums, {z} presets and {w} LUTs",
                        &[("x", &r.photos), ("y", &r.albums), ("z", &r.presets), ("w", &r.luts)],
                    )),
                    Err(crate::data::archive::ArchiveError::NotALibrary) => me.toast(t("That isn't a LumenCtrl library file")),
                    Err(e) => me.toast(&f("Library import failed, nothing was added: {x}", &[("x", &crate::plain::cause(&e.to_string()))])),
                }
                me.0.user_presets.replace(crate::data::user_presets::UserPresets::default().load());
                me.0.thumb_version.set(me.0.thumb_version.get() + 1);
                me.refresh();
            },
        );
    }

    /// What the library takes on disk (bytes). Worker thread inside.
    pub fn storage_bytes(&self, then: impl FnOnce(u64) + 'static) {
        let cat = self.catalog();
        spawn(move || cat.storage_bytes(), then);
    }
}

/// Merges bracketed exposures into an Ultra HDR JPEG and adds it to the library as a new photo
/// (LumenViewModel.mergeHdr + Catalog.importBitmap); returns its id. Worker thread.
pub fn merge_hdr_files(cat: &Catalog, files: &[PathBuf]) -> Result<String, String> {
    let mut frames = vec![];
    let mut exposures = vec![];
    for f in files {
        frames.push(crate::media::decode::decode(f, crate::edit::hdr_merge::MAX_DIM)?);
        exposures.push(exposure_of(f));
    }
    let r = crate::edit::hdr_merge::merge(&frames, &exposures)?;
    drop(frames);
    let name = format!("HDR merge {}.jpg", glib::DateTime::now_local().ok().and_then(|d| d.format("%Y-%m-%d %H.%M").ok()).map(|s| s.to_string()).unwrap_or_default());
    let target = cat.dir().join(format!("{}.part.jpg", paths::uuid()));
    crate::media::ultrahdr::write(&r.sdr, &r.gain_map.to_rgba(), crate::edit::hdr_merge::HEADROOM_STOPS, 95, &target)?;
    let id = cat.import_file(&target, &name, None);
    let _ = std::fs::remove_file(&target);
    id.ok_or_else(|| t("Couldn't open this file for editing").to_string())
}

/// Relative exposure of a bracketed frame from its EXIF (HdrMerge.exposureFromExif).
fn exposure_of(file: &Path) -> Option<f32> {
    use crate::media::exif::Ifd;
    let e = crate::media::exif::read(file)?;
    let time = e.number(Ifd::Exif, 0x829A).unwrap_or(0.0);
    let fnum = e.number(Ifd::Exif, 0x829D).unwrap_or(0.0);
    let iso = e.number(Ifd::Exif, 0x8827).unwrap_or(0.0) as i32;
    crate::edit::hdr_merge::exposure_from_exif(time, fnum, iso)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn export_names_like_android() {
        assert_eq!(export_base_name("IMG 2024.jpg", "20250101_120000", 0, 1), "IMG_2024_20250101_120000");
        assert_eq!(export_base_name(".jpg", "S", 1, 3), "Lumen_S_2");
        assert_eq!(export_base_name("été/x.y.png", "S", 0, 1), "_t__x_y_S");
        assert_eq!(export_base_name(&"a".repeat(60), "S", 0, 1).len(), 42);
    }

    #[test]
    fn media_names() {
        assert!(is_media_name("a.JPG"));
        assert!(is_media_name("clip.mp4"));
        assert!(!is_media_name("notes.txt"));
        assert!(!is_media_name("noext"));
    }

    /// A photo through the library path: import, grid thumbnail (cached), edited thumbnail,
    /// slideshow render and an export file, on a private test library.
    #[test]
    fn photo_through_the_library() {
        use crate::model::params::Param;
        let d = std::env::temp_dir().join(format!("lumen-app-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("lib")).unwrap();
        let mut pic = Rgba::new(96, 64);
        for y in 0..64 {
            for x in 0..96 {
                pic.put(x, y, [(x * 2) as u8, (y * 3) as u8, 120, 255]);
            }
        }
        let src = d.join("IMG 1.jpg");
        std::fs::write(&src, crate::media::encode::encode_jpeg(&pic, 90).unwrap()).unwrap();
        let cat = Catalog::at(d.join("lib"), d.join("thumbs"));
        let ids = cat.import(std::slice::from_ref(&src));
        assert_eq!(ids.len(), 1);
        let p = cat.photo(&ids[0]);
        let t = crate::ui::library::load_thumb(&cat, &p).unwrap();
        assert_eq!((t.w, t.h), (96, 64));
        assert!(cat.grid_cache_path(&p).exists());
        let params = cat.load_params(&p).with(Param::Exposure, 1.0);
        cat.save_params(&p, &params).unwrap();
        let p = cat.photo(&ids[0]);
        render_thumb(&cat, &p, &params);
        assert!(p.thumb.exists());
        let shown = render_edited(&cat, &p.id, 48).unwrap();
        assert_eq!(shown.long_edge(), 48);
        let out = rexport::render_to_file(&p.original, &params, &ExportOptions::default(), &d.join("out"), &export_base_name(&p.meta.name, "S", 0, 1), &extras_for(&p, &params)).unwrap();
        assert!(out.file_name().unwrap().to_string_lossy().starts_with("IMG_1_S"));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn hdr_merge_adds_an_ultra_hdr_photo() {
        let d = std::env::temp_dir().join(format!("lumen-hdr-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("lib")).unwrap();
        let mut files = vec![];
        for (i, gain) in [0.25f32, 1.0, 4.0].iter().enumerate() {
            let mut pic = Rgba::new(80, 60);
            for y in 0..60 {
                for x in 0..80 {
                    let v = ((x as f32 / 80.0 * 200.0 + 20.0) * gain).min(255.0) as u8;
                    pic.put(x, y, [v, v, (v / 2), 255]);
                }
            }
            let f = d.join(format!("b{i}.jpg"));
            std::fs::write(&f, crate::media::encode::encode_jpeg(&pic, 95).unwrap()).unwrap();
            files.push(f);
        }
        let cat = Catalog::at(d.join("lib"), d.join("thumbs"));
        let id = merge_hdr_files(&cat, &files).unwrap();
        let p = cat.photo(&id);
        assert!(p.meta.name.starts_with("HDR merge "));
        assert!(crate::media::ultrahdr::read_source_gain(&p.original).is_some());
        assert!(merge_hdr_files(&cat, &files[..1]).is_err());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn video_folder_name() {
        assert_eq!(videos_folder("Saved 2 video(s) to Movies/Lumen".into()), "Saved 2 video(s) to Videos/Lumen");
    }
}
