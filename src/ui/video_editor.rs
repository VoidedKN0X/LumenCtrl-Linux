// SPDX-License-Identifier: GPL-3.0-only
//! The video editor (ui/editor/VideoEditorScreen.kt: VideoEditorScreen, VideoPanel, Timeline,
//! VideoCanvas, VideoExportSheet) with the video half of LumenViewModel.kt (openVideo,
//! refreshVideoFrame, setMusic / removeMusic, exportVideos, the edit history and close()).
//!
//! The clip plays through [`crate::video::player::Player`]; every decoded frame goes into a
//! [`Preview`] (the GtkGLArea that grades it with the develop shader, like VideoRenderer), with a
//! crop frame overlay, the trim timeline with its film strip below, then the tool panel (Presets,
//! Edit, Crop, Video) and the floating tool bar. A still frame at the playhead stands in for the
//! photo where Android uses `preview`: Auto, the white balance eyedropper and auto straighten.
//!
//! Split up: [`controls`] (slider, chips, gestures), [`panels`] (the four tool panels and the
//! curve editor), [`canvas`] (crop math, the overlay, the timeline), [`export`] (the export
//! sheet and the export job, also used by the library for batch exports and reels).

mod canvas;
mod controls;
pub(crate) mod export;
mod panels;

use std::cell::{Cell, RefCell};
use std::io::{Read, Write};
use std::path::PathBuf;
use std::rc::{Rc, Weak};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use adw::prelude::*;
use gtk::{gio, glib};

use crate::data::catalog::{EditHistory, Photo, Version};
use crate::data::luts::LutInfo;
use crate::i18n::{f, t};
use crate::img::Rgba;
use crate::model::params::{EditParams, Group};
use crate::render::program::DrawOptions;
use crate::ui::app::App;
use crate::ui::preview::Preview;
use crate::video::player::{PREVIEW_EDGE, Player, Say};

#[allow(unused_imports)]
pub use export::export_videos;

/// Music copied into the library: generous for long songs in lossless formats (MAX_MUSIC_BYTES).
const MAX_MUSIC_BYTES: u64 = 300 * 1024 * 1024;
/// The still frame Auto and the eyedropper look at (ImageLoader.videoFrame at 1600 px).
const STILL_EDGE: u32 = 1600;

/// The four tools of the bottom bar, in Android's order.
pub(super) const TOOL_PRESETS: usize = 0;
pub(super) const TOOL_EDIT: usize = 1;
pub(super) const TOOL_CROP: usize = 2;

/// "m:ss.d" (VideoEditorScreen.fmt).
pub(super) fn fmt_ms(ms: i64) -> String {
    let ms = ms.max(0);
    let s = ms / 1000;
    format!("{}:{:02}.{}", s / 60, s % 60, (ms % 1000) / 100)
}

thread_local! {
    /// The open video editor, if any (one at a time, like Android's single editor screen).
    static OPEN: RefCell<Option<Ed>> = const { RefCell::new(None) };
}

/// Opens library video `id` in the video editor (pushes the page).
pub fn open(app: &App, id: &str) {
    if let Some(old) = OPEN.with(|o| o.borrow().clone()) {
        old.close();
    }
    let catalog = app.catalog();
    let photo = catalog.photo(id);
    if !photo.is_video() {
        crate::ui::editor::open(app, id);
        return;
    }
    let params = catalog.load_params(&photo);
    let versions = catalog.versions(&photo);
    let ed = Ed::new(app, photo, params, versions);
    OPEN.with(|o| o.replace(Some(ed.clone())));
    app.window().push(&ed.0.page);
    ed.start();
}

/// A step of the walk through the pages (LUMENCTRL_TEST_SOAK): the first video in tool number `tool`.
#[cfg(feature = "testhooks")]
pub fn walk(app: &App, tool: usize) {
    let Some(v) = app.photos().into_iter().find(|p| p.is_video()) else { return };
    open(app, &v.id);
    if let Some(ed) = OPEN.with(|o| o.borrow().clone()) {
        ed.set_tool(tool);
    }
}

/// The editor's shared state; cheap to clone. Signal handlers hold a [`WeakEd`].
#[derive(Clone)]
pub(super) struct Ed(Rc<Inner>);

#[derive(Clone)]
pub(super) struct WeakEd(Weak<Inner>);

impl WeakEd {
    pub fn up(&self) -> Option<Ed> {
        self.0.upgrade().map(Ed).filter(|e| !e.0.closed.get())
    }
}

pub(super) struct Inner {
    pub app: App,
    pub photo: Photo,
    pub duration: Cell<i64>,
    pub has_audio: Cell<bool>,
    pub hist: RefCell<EditHistory>,
    pub versions: Vec<Version>,
    pub preview: Preview,
    pub player: RefCell<Option<Player>>,
    /// The still frame at the playhead (Android's `preview` for a video).
    pub still: RefCell<Option<Rgba>>,
    still_gen: Cell<u32>,
    still_timer: RefCell<Option<glib::SourceId>>,
    got_frame: Cell<bool>,
    pub position: Cell<i64>,
    pub tool: Cell<usize>,
    pub group: Cell<Group>,
    pub curve_channel: Cell<usize>,
    pub mix_band: Cell<usize>,
    pub pick_wb: Cell<bool>,
    pub pick_focus: Cell<bool>,
    pub luts: RefCell<Vec<LutInfo>>,
    updaters: RefCell<Vec<Rc<dyn Fn()>>>,
    closed: Cell<bool>,
    // Widgets.
    pub page: adw::NavigationPage,
    title: gtk::Label,
    undo: gtk::Button,
    redo: gtk::Button,
    play: gtk::Button,
    pub overlay: gtk::DrawingArea,
    hint: gtk::Label,
    pub pos_label: gtk::Label,
    pub dur_label: gtk::Label,
    pub strip: gtk::Box,
    pub trim_area: gtk::DrawingArea,
    panel: gtk::Box,
    /// Scroll position of the panel, kept across rebuilds of the same panel.
    panel_scroll: RefCell<Option<((usize, Group), gtk::Adjustment)>>,
    tabs: RefCell<Vec<gtk::Button>>,
    busy: gtk::Box,
    busy_label: gtk::Label,
    busy_bar: gtk::ProgressBar,
    busy_cancel: gtk::Button,
    busy_flag: RefCell<Option<Arc<AtomicBool>>>,
    signals: RefCell<Vec<(glib::Object, glib::SignalHandlerId)>>,
}

impl Ed {
    fn new(app: &App, photo: Photo, params: EditParams, versions: Vec<Version>) -> Ed {
        let preview = Preview::new();
        let title = gtk::Label::builder().wrap(true).natural_wrap_mode(gtk::NaturalWrapMode::None).justify(gtk::Justification::Center).build();
        title.add_css_class("vid-mono");
        let undo = gtk::Button::from_icon_name("edit-undo-symbolic");
        undo.set_tooltip_text(Some(t("Undo")));
        undo.add_css_class("flat");
        let redo = gtk::Button::from_icon_name("edit-redo-symbolic");
        redo.set_tooltip_text(Some(t("Redo")));
        redo.add_css_class("flat");
        let play = gtk::Button::from_icon_name("media-playback-start-symbolic");
        play.add_css_class("suggested-action");
        play.add_css_class("vid-play");
        play.set_halign(gtk::Align::Center);
        play.set_valign(gtk::Align::End);
        play.set_margin_bottom(12);
        play.set_tooltip_text(Some(t("Play")));
        let overlay = gtk::DrawingArea::new();
        overlay.add_css_class("vid-accent");
        overlay.set_hexpand(true);
        overlay.set_vexpand(true);
        let hint = gtk::Label::new(None);
        hint.add_css_class("vid-hint");
        hint.set_halign(gtk::Align::Center);
        hint.set_valign(gtk::Align::Start);
        hint.set_margin_top(8);
        hint.set_visible(false);
        let busy = gtk::Box::new(gtk::Orientation::Vertical, 8);
        busy.add_css_class("vid-busy");
        busy.set_halign(gtk::Align::Center);
        busy.set_valign(gtk::Align::Center);
        busy.set_visible(false);
        let busy_label = gtk::Label::new(None);
        busy_label.set_wrap(true);
        let busy_bar = gtk::ProgressBar::new();
        let busy_cancel = gtk::Button::with_label(t("Cancel"));
        busy_cancel.add_css_class("flat");
        busy.append(&busy_label);
        busy.append(&busy_bar);
        busy.append(&busy_cancel);
        let page = adw::NavigationPage::builder().title(t("Video")).build();
        let duration = photo.meta.duration_ms.max(1);
        let has_audio = photo.meta.has_audio;
        let ed = Ed(Rc::new(Inner {
            app: app.clone(),
            photo,
            duration: Cell::new(duration),
            has_audio: Cell::new(has_audio),
            hist: RefCell::new(EditHistory::new(params)),
            versions,
            preview,
            player: RefCell::new(None),
            still: RefCell::new(None),
            still_gen: Cell::new(0),
            still_timer: RefCell::new(None),
            got_frame: Cell::new(false),
            position: Cell::new(0),
            tool: Cell::new(TOOL_EDIT),
            group: Cell::new(Group::Light),
            curve_channel: Cell::new(0),
            mix_band: Cell::new(0),
            pick_wb: Cell::new(false),
            pick_focus: Cell::new(false),
            luts: RefCell::new(crate::data::luts::list()),
            updaters: RefCell::new(vec![]),
            closed: Cell::new(false),
            page,
            title,
            undo,
            redo,
            play,
            overlay,
            hint,
            pos_label: gtk::Label::new(None),
            dur_label: gtk::Label::new(None),
            strip: gtk::Box::new(gtk::Orientation::Horizontal, 0),
            trim_area: gtk::DrawingArea::new(),
            panel: gtk::Box::new(gtk::Orientation::Vertical, 0),
            panel_scroll: RefCell::new(None),
            tabs: RefCell::new(vec![]),
            busy,
            busy_label,
            busy_bar,
            busy_cancel,
            busy_flag: RefCell::new(None),
            signals: RefCell::new(vec![]),
        }));
        ed.layout();
        ed
    }

    pub fn weak(&self) -> WeakEd {
        WeakEd(Rc::downgrade(&self.0))
    }

    pub fn params(&self) -> EditParams {
        self.0.hist.borrow().params().clone()
    }

    pub fn win(&self) -> gtk::Window {
        self.0.app.window().widget().clone().upcast()
    }

    pub fn toast(&self, text: &str) {
        self.0.app.toast(text);
    }

    // ---- Layout ----

    fn layout(&self) {
        let me = &self.0;
        let root = gtk::Box::new(gtk::Orientation::Vertical, 0);
        root.add_css_class("vid-editor");

        // Header: back (from the navigation view), "VIDEO · 0:12.3", undo, redo, export.
        let hb = adw::HeaderBar::new();
        hb.set_title_widget(Some(&me.title));
        let export = gtk::Button::from_icon_name("folder-download-symbolic");
        export.add_css_class("suggested-action");
        export.set_tooltip_text(Some(t("Export video")));
        export.update_property(&[gtk::accessible::Property::Label(t("Export video"))]);
        let actions = gtk::Box::new(gtk::Orientation::Horizontal, 2);
        actions.append(&me.undo);
        actions.append(&me.redo);
        actions.append(&export);
        hb.pack_end(&actions);
        // Round beside a title of two lines (large text) too, the back button as well, which the bar makes itself.
        hb.connect_map(|hb| {
            fn round(w: &gtk::Widget) {
                if w.is::<gtk::Button>() {
                    w.set_valign(gtk::Align::Center);
                    return;
                }
                let mut c = w.first_child();
                while let Some(x) = c {
                    round(&x);
                    c = x.next_sibling();
                }
            }
            round(hb.upcast_ref());
        });
        root.append(&hb);
        let w = self.weak();
        me.undo.connect_clicked(move |_| {
            if let Some(ed) = w.up() {
                ed.undo();
            }
        });
        let w = self.weak();
        me.redo.connect_clicked(move |_| {
            if let Some(ed) = w.up() {
                ed.redo();
            }
        });
        let w = self.weak();
        export.connect_clicked(move |_| {
            if let Some(ed) = w.up() {
                ed.pause();
                export::sheet(&ed);
            }
        });

        // The canvas: the graded frame, the crop / focus overlay, a hint, the play button.
        let ov = gtk::Overlay::new();
        ov.set_vexpand(true);
        ov.set_margin_top(8);
        ov.set_child(Some(me.preview.widget()));
        ov.add_overlay(&me.overlay);
        ov.add_overlay(&me.hint);
        ov.add_overlay(&me.play);
        ov.add_overlay(&me.busy);
        let picture = gtk::Box::new(gtk::Orientation::Vertical, 0);
        picture.append(&ov);
        canvas::setup_overlay(self);
        let w = self.weak();
        me.play.connect_clicked(move |_| {
            if let Some(ed) = w.up() {
                ed.toggle_play();
            }
        });
        let w = self.weak();
        me.busy_cancel.connect_clicked(move |_| {
            if let Some(ed) = w.up() {
                let c_now = ed.0.busy_flag.borrow().clone();
                if let Some(c) = c_now.as_ref() {
                    c.store(true, std::sync::atomic::Ordering::Relaxed);
                }
            }
        });

        picture.append(&canvas::timeline(self));

        me.panel.set_vexpand(false);
        let w = self.weak();
        root.append(&crate::ui::beside::picture_and_controls(&picture, &me.panel, 200, move || {
            if let Some(ed) = w.up() {
                let live = ed.0.hist.borrow().is_live();
                if live {
                    ed.commit();
                }
            }
        }));

        // CtrlNavPill: Presets, Edit, Crop, Video.
        let bar = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        bar.add_css_class("ctrl-tabbar");
        bar.add_css_class("vid-navpill");
        bar.set_margin_top(6);
        let items = [
            (t("Presets"), "lumenctrl-auto-awesome-symbolic"),
            (t("Edit"), "lumenctrl-tune-symbolic"),
            (t("Crop"), "lumenctrl-crop-symbolic"),
            (t("Video"), "camera-video-symbolic"),
        ];
        let mut tabs = vec![];
        for (i, (label, icon)) in items.into_iter().enumerate() {
            let b = gtk::Button::new();
            b.add_css_class("vid-tab");
            b.set_tooltip_text(Some(label));
            let row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
            row.set_halign(gtk::Align::Center);
            row.append(&gtk::Image::from_icon_name(icon));
            // (Large text: a long name gets smaller, and at last ends in "…", instead of pushing the last tabs off the screen.)
            let l = gtk::Label::builder().label(label).ellipsize(gtk::pango::EllipsizeMode::End).build();
            row.append(&l);
            b.set_child(Some(&row));
            let w = self.weak();
            b.connect_clicked(move |_| {
                if let Some(ed) = w.up() {
                    ed.set_tool(i);
                }
            });
            bar.append(&b);
            crate::ui::widgets::tab_fits(&bar, &l);
            tabs.push(b);
        }
        me.tabs.replace(tabs);
        root.append(&bar);

        me.page.set_child(Some(&root));
        self.update_tabs();
    }

    fn update_tabs(&self) {
        let tool = self.0.tool.get();
        for (i, b) in self.0.tabs.borrow().iter().enumerate() {
            let on = i == tool;
            b.set_hexpand(!on);
            if on {
                b.add_css_class("vid-tab-on");
            } else {
                b.remove_css_class("vid-tab-on");
            }
            if let Some(l) = b.child().and_then(|r| r.last_child()) {
                l.set_visible(on);
            }
        }
    }

    pub fn set_tool(&self, tool: usize) {
        if self.0.tool.get() == tool {
            return;
        }
        self.0.tool.set(tool);
        self.0.pick_wb.set(false);
        self.0.pick_focus.set(false);
        self.update_tabs();
        self.update_options();
        self.rebuild_panel();
        self.update_hint();
        self.0.overlay.queue_draw();
    }

    /// The draw options: the whole frame while cropping (VideoCanvas ignoreCrop), the page's ground.
    fn update_options(&self) {
        let dark = adw::StyleManager::default().is_dark();
        let ground = if dark { [0.0, 0.0, 0.0] } else { [0.953, 0.957, 0.969] };
        self.0.preview.set_options(DrawOptions { ignore_crop: self.0.tool.get() == TOOL_CROP, ground, ..Default::default() });
    }

    // ---- Start / stop ----

    fn start(&self) {
        let me = &self.0;
        self.update_options();
        let w = self.weak();
        let sm = adw::StyleManager::default();
        let id = sm.connect_dark_notify(move |_| {
            if let Some(ed) = w.up() {
                ed.update_options();
            }
        });
        me.signals.borrow_mut().push((sm.upcast(), id));
        // Back (the header's back button, Escape, a swipe) closes the editor and saves.
        let nav = me.app.window().nav().clone();
        let w = self.weak();
        let id = nav.connect_popped(move |_, page| {
            if let Some(ed) = w.up() {
                if page == &ed.0.page {
                    ed.close();
                }
            }
        });
        me.signals.borrow_mut().push((nav.clone().upcast(), id));
        // The whole stack replaced (e.g. the library shown again after an import): close too.
        let w = self.weak();
        let id = nav.connect_replaced(move |nav| {
            if let Some(ed) = w.up() {
                let stack = nav.navigation_stack();
                let present = (0..stack.n_items()).any(|i| stack.item(i).as_ref() == Some(ed.0.page.upcast_ref()));
                if !present {
                    ed.close();
                }
            }
        });
        me.signals.borrow_mut().push((nav.upcast(), id));
        // Leaving the app pauses playback (Android ON_PAUSE).
        let win = me.app.window().widget().clone();
        let w = self.weak();
        let id = win.connect_is_active_notify(move |win| {
            if !win.is_active() {
                if let Some(ed) = w.up() {
                    ed.pause();
                }
            }
        });
        me.signals.borrow_mut().push((win.upcast(), id));

        let p = self.params();
        // The player: frames into the preview; the playhead follows its ticks.
        let (w, w2) = (self.weak(), self.weak());
        match Player::new(&me.photo.original, PREVIEW_EDGE, move |frame| {
            if let Some(ed) = w.up() {
                ed.0.got_frame.set(true);
                ed.0.preview.set_image(Some(frame));
            }
        }, move |say| {
            let Some(ed) = w2.up() else { return };
            match say {
                Say::At(pos) => {
                    // (One from just before a pause or a seek is late.)
                    if ed.is_playing() {
                        ed.set_position(pos);
                    }
                }
                Say::NoSound => ed.toast(t("This phone's sound service doesn't answer, so the video plays without sound.")),
            }
        }) {
            Ok(player) => {
                let info = player.info();
                me.duration.set(me.duration.get().max(info.duration_ms).max(1));
                if info.has_audio() {
                    me.has_audio.set(true);
                }
                player.set_edit(&p.video);
                player.seek(p.video.trim_start_ms);
                me.player.replace(Some(player));
            }
            Err(e) => {
                let why = crate::plain::cause(&e.to_string());
                // (The player itself may know no more than that.)
                self.toast(&if why == t("Can't play this video") { why } else { f("Can't play this video: {x}", &[("x", &why)]) });
            }
        }
        self.set_position(p.video.trim_start_ms);
        me.preview.set_params(&p);
        self.load_still(p.video.trim_start_ms + 500, true);
        canvas::load_strip(self);
        self.refresh_header();
        self.rebuild_panel();
    }

    /// Leaves the editor (LumenViewModel.close): saves the edit, deletes music no version uses,
    /// renders the thumbnail and refreshes the library.
    pub fn close(&self) {
        let me = &self.0;
        if me.closed.replace(true) {
            return;
        }
        OPEN.with(|o| {
            let mine = o.borrow().as_ref().map(|e| Rc::ptr_eq(&e.0, &self.0)).unwrap_or(false);
            if mine {
                o.replace(None);
            }
        });
        for (obj, id) in me.signals.borrow_mut().drain(..) {
            obj.disconnect(id);
        }
        if let Some(t) = me.still_timer.borrow_mut().take() {
            t.remove();
        }
        drop(me.player.borrow_mut().take());
        me.updaters.borrow_mut().clear();
        while let Some(c) = me.panel.first_child() {
            me.panel.remove(&c);
        }
        let photo = me.photo.clone();
        let params = self.params();
        let now: Vec<_> = std::iter::once(params.clone()).chain(me.versions.iter().map(|v| v.params.clone())).collect();
        let catalog = me.app.catalog();
        let app = me.app.clone();
        let (tx, rx) = async_channel::bounded::<()>(1);
        std::thread::spawn(move || {
            crate::saved::tell(catalog.save_params(&photo, &params));
            catalog.prune_side_files(&photo, &now);
            catalog.refresh_thumb(&photo, &params, &|ph, p| render_thumb(ph, p));
            let _ = tx.send_blocking(());
        });
        glib::spawn_future_local(async move {
            let _ = rx.recv().await;
            app.refresh();
        });
        // If the page is still showing (closed for another reason), take it away.
        let nav = me.app.window().nav().clone();
        if nav.visible_page().as_ref() == Some(&me.page) {
            nav.pop();
        }
    }

    // ---- Playback ----

    pub fn is_playing(&self) -> bool {
        self.0.player.borrow().as_ref().map(|p| p.is_playing()).unwrap_or(false)
    }

    fn update_play_icon(&self) {
        let playing = self.is_playing();
        self.0.play.set_icon_name(if playing { "media-playback-pause-symbolic" } else { "media-playback-start-symbolic" });
        self.0.play.set_tooltip_text(Some(if playing { t("Pause") } else { t("Play") }));
    }

    fn toggle_play(&self) {
        if self.is_playing() {
            self.pause();
        } else {
            if let Some(p) = self.0.player.borrow().as_ref() {
                p.play();
            }
            self.update_play_icon();
        }
    }

    /// Pauses, and makes the still frame what's on screen (refreshVideoFrame).
    pub fn pause(&self) {
        let was = self.is_playing();
        let pos = {
            let pl = self.0.player.borrow();
            let Some(p) = pl.as_ref() else { return };
            p.pause();
            p.position_ms()
        };
        self.update_play_icon();
        if was {
            self.set_position(pos);
            self.load_still(pos, false);
        }
    }

    pub fn set_position(&self, ms: i64) {
        self.0.position.set(ms);
        self.0.pos_label.set_text(&fmt_ms(ms));
        self.0.trim_area.queue_draw();
    }

    /// Tap on the timeline / a trim handle moved: seek there.
    pub fn seek(&self, ms: i64) {
        if let Some(p) = self.0.player.borrow().as_ref() {
            p.seek(ms);
        }
        self.set_position(ms);
        if !self.is_playing() {
            self.schedule_still(ms);
        }
    }

    fn schedule_still(&self, ms: i64) {
        if let Some(t) = self.0.still_timer.borrow_mut().take() {
            t.remove();
        }
        let w = self.weak();
        let id = glib::timeout_add_local_once(std::time::Duration::from_millis(250), move || {
            if let Some(ed) = w.up() {
                ed.0.still_timer.borrow_mut().take();
                ed.load_still(ms, false);
            }
        });
        self.0.still_timer.replace(Some(id));
    }

    /// Reads the still frame at `ms` on a worker thread. `show`: also put it on screen until the
    /// player's first frame arrives (or when the player can't play the file).
    fn load_still(&self, ms: i64, show: bool) {
        let generation = self.0.still_gen.get().wrapping_add(1);
        self.0.still_gen.set(generation);
        let path = self.0.photo.original.clone();
        let dur = self.0.duration.get();
        let (tx, rx) = async_channel::bounded::<Option<Rgba>>(1);
        std::thread::spawn(move || {
            let at = ms.clamp(0, (dur - 1).max(0));
            let img = crate::video::frames::frame_at(&path, at, STILL_EDGE).or_else(|| crate::video::frames::frame_at(&path, 0, STILL_EDGE));
            let _ = tx.send_blocking(img);
        });
        let w = self.weak();
        glib::spawn_future_local(async move {
            let Ok(Some(img)) = rx.recv().await else { return };
            let Some(ed) = w.up() else { return };
            if ed.0.still_gen.get() != generation {
                return;
            }
            if show && !ed.0.got_frame.get() {
                ed.0.preview.set_image(Some(img.fit(PREVIEW_EDGE)));
                ed.0.overlay.queue_draw();
            }
            ed.0.still.replace(Some(img));
        });
    }

    // ---- Edits & history (LumenViewModel's editing part) ----

    pub fn add_updater(&self, f: Rc<dyn Fn()>) {
        self.0.updaters.borrow_mut().push(f);
    }

    /// A live change (a slider or handle being dragged): no history step until [`Ed::commit`].
    pub fn set_live(&self, p: EditParams, label: &str) {
        self.0.hist.borrow_mut().set_live(p, label);
        self.changed(false);
    }

    pub fn commit(&self) {
        let did = self.0.hist.borrow_mut().commit();
        if did {
            self.persist();
        }
        self.changed(false);
    }

    /// A discrete edit with its own history step.
    pub fn edit(&self, label: &str, transform: impl FnOnce(&EditParams) -> EditParams) {
        let did = self.0.hist.borrow_mut().edit(label, transform);
        if did {
            self.persist();
        }
        self.changed(true);
    }

    pub fn undo(&self) {
        if self.0.hist.borrow_mut().undo() {
            self.persist();
            self.changed(true);
        }
    }

    pub fn redo(&self) {
        if self.0.hist.borrow_mut().redo() {
            self.persist();
            self.changed(true);
        }
    }

    fn persist(&self) {
        crate::saved::tell(self.0.app.catalog().save_params(&self.0.photo, &self.params()));
    }

    /// After any change: the preview, the player (trim, mute, speed, music), header and overlays;
    /// `rebuild` remakes the panel (discrete edits), else its sliders just follow.
    pub fn changed(&self, rebuild: bool) {
        let p = self.params();
        self.0.preview.set_params(&p);
        if let Some(pl) = self.0.player.borrow().as_ref() {
            pl.set_edit(&p.video);
        }
        self.refresh_header();
        self.0.overlay.queue_draw();
        self.0.trim_area.queue_draw();
        if rebuild {
            self.rebuild_panel();
        } else {
            let ups: Vec<Rc<dyn Fn()>> = self.0.updaters.borrow().clone();
            for u in ups {
                u();
            }
        }
    }

    fn refresh_header(&self) {
        let p = self.params();
        let d = self.0.duration.get();
        controls::set_mono(&self.0.title, &f("Video · {x}", &[("x", &fmt_ms(p.video.end(d) - p.video.trim_start_ms))]));
        self.0.dur_label.set_text(&fmt_ms(d));
        let h = self.0.hist.borrow();
        self.0.undo.set_sensitive(h.can_undo());
        self.0.redo.set_sensitive(h.can_redo());
    }

    pub fn update_hint(&self) {
        let text = if self.0.pick_wb.get() {
            Some(t("Tap something neutral gray"))
        } else if self.0.pick_focus.get() {
            Some(t("Tap the point to keep sharp"))
        } else {
            None
        };
        self.0.hint.set_visible(text.is_some());
        if let Some(s) = text {
            self.0.hint.set_text(&s.to_uppercase());
        }
    }

    /// Remakes the tool panel, keeping its scroll position when it is the same panel.
    pub fn rebuild_panel(&self) {
        let me = &self.0;
        let key = (me.tool.get(), me.group.get());
        let keep = me.panel_scroll.borrow().as_ref().filter(|(k, _)| *k == key).map(|(_, a)| a.value());
        me.updaters.borrow_mut().clear();
        while let Some(c) = me.panel.first_child() {
            me.panel.remove(&c);
        }
        let (w, scroll) = panels::build(self);
        w.set_vexpand(true);
        me.panel.append(&w);
        match scroll {
            Some(sw) => {
                let adj = sw.vadjustment();
                if let Some(v) = keep.filter(|v| *v > 0.0) {
                    // The new content's height is only known after layout: restore once it fits.
                    let done = Rc::new(Cell::new(false));
                    adj.connect_changed(move |a| {
                        if !done.get() && a.upper() - a.page_size() >= v {
                            done.set(true);
                            a.set_value(v);
                        }
                    });
                }
                me.panel_scroll.replace(Some((key, adj)));
            }
            None => {
                me.panel_scroll.replace(None);
            }
        }
    }

    // ---- Busy card (progress, optional cancel) ----

    pub fn set_busy(&self, text: Option<&str>, fraction: Option<f64>, cancel: Option<Arc<AtomicBool>>) {
        let me = &self.0;
        me.busy.set_visible(text.is_some());
        if let Some(s) = text {
            me.busy_label.set_text(s);
        }
        me.busy_bar.set_visible(fraction.is_some());
        if let Some(x) = fraction {
            me.busy_bar.set_fraction(x.clamp(0.0, 1.0));
        }
        me.busy_cancel.set_visible(cancel.is_some());
        me.busy_flag.replace(cancel);
    }

    // ---- Music (setMusic / removeMusic) ----

    pub fn pick_music(&self) {
        let filter = gtk::FileFilter::new();
        filter.add_mime_type("audio/*");
        filter.set_name(Some(t("Music")));
        let filters = gio::ListStore::new::<gtk::FileFilter>();
        filters.append(&filter);
        let dialog = gtk::FileDialog::builder().title(t("Add music")).modal(true).filters(&filters).default_filter(&filter).build();
        let w = self.weak();
        dialog.open(Some(&self.win()), None::<&gio::Cancellable>, move |res| {
            let Ok(file) = res else { return };
            let Some(path) = file.path() else { return };
            if let Some(ed) = w.up() {
                ed.set_music(path);
            }
        });
    }

    /// Copies an audio file beside the video as its music (checked to have sound) and puts it on the edit.
    pub fn set_music(&self, src: PathBuf) {
        let video = self.0.photo.original.clone();
        self.set_busy(Some(t("Adding music…")), None, None);
        let (tx, rx) = async_channel::bounded::<Result<(String, String), String>>(1);
        std::thread::spawn(move || {
            let _ = tx.send_blocking(copy_music(&src, &video));
        });
        let w = self.weak();
        let app = self.0.app.clone();
        glib::spawn_future_local(async move {
            let res = rx.recv().await.unwrap_or_else(|_| Err("cancelled".into()));
            let Some(ed) = w.up() else {
                if let Err(e) = res {
                    app.toast(&f("Couldn't add the music: {x}", &[("x", &crate::plain::cause(&e))]));
                }
                return;
            };
            ed.set_busy(None, None, None);
            match res {
                Ok((id, name)) => ed.edit(t("Add music"), |p| {
                    let mut p = p.clone();
                    p.video.music_id = Some(id);
                    p.video.music_name = Some(name);
                    p
                }),
                Err(e) => ed.toast(&f("Couldn't add the music: {x}", &[("x", &crate::plain::cause(&e))])),
            }
        });
    }

    pub fn remove_music(&self) {
        self.edit(t("Remove music"), |p| {
            let mut p = p.clone();
            p.video.music_id = None;
            p.video.music_name = None;
            p
        });
    }
}

/// The copy for [`Ed::set_music`]: `<video>.music-<id>` through a `.part` file, at most
/// [`MAX_MUSIC_BYTES`], and only if it has an audio track. Returns (music id, shown name).
fn copy_music(src: &std::path::Path, video: &std::path::Path) -> Result<(String, String), String> {
    let name: String = src.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default().chars().take(80).collect();
    let id = crate::data::paths::hex_id(8);
    let dst = crate::video::music_file(video, &id);
    let tmp = PathBuf::from(format!("{}.part", dst.display()));
    let r = (|| -> Result<(), String> {
        let mut input = std::fs::File::open(src).map_err(|e| e.to_string())?;
        let mut out = std::fs::File::create(&tmp).map_err(|e| e.to_string())?;
        let mut buf = vec![0u8; 64 * 1024];
        let mut total = 0u64;
        loop {
            let n = input.read(&mut buf).map_err(|e| e.to_string())?;
            if n == 0 {
                break;
            }
            total += n as u64;
            if total > MAX_MUSIC_BYTES {
                return Err(t("the file is too large").into());
            }
            out.write_all(&buf[..n]).map_err(|e| e.to_string())?;
        }
        out.sync_all().map_err(|e| e.to_string())?;
        drop(out);
        // It must be something we can play.
        if !crate::video::probe::has_audio(&tmp) {
            return Err(t("there's no audio in this file").into());
        }
        std::fs::rename(&tmp, &dst).map_err(|_| t("couldn't save the music").to_string())
    })();
    let _ = std::fs::remove_file(&tmp);
    r.map(|_| (id, if name.trim().is_empty() { t("Music").to_string() } else { name }))
}

/// The edited thumbnail of a video (renderThumb): the frame half a second into the trim, graded.
pub(crate) fn render_thumb(photo: &Photo, p: &EditParams) -> Option<Rgba> {
    let src = crate::video::frames::frame_at(&photo.original, p.video.trim_start_ms + 500, 1024).or_else(|| crate::video::frames::frame_at(&photo.original, p.video.trim_start_ms, 1024))?;
    crate::render::export::render(src, p, Some(512), &crate::render::export::Extras::default(), None, false, None).ok().map(|r| r.image)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_times() {
        assert_eq!(fmt_ms(0), "0:00.0");
        assert_eq!(fmt_ms(12_345), "0:12.3");
        assert_eq!(fmt_ms(61_999), "1:01.9");
        assert_eq!(fmt_ms(-5), "0:00.0");
    }

    #[test]
    fn copies_music_beside_the_video() {
        let d = crate::video::testclip::dir();
        let video = d.join("abc.vid");
        std::fs::write(&video, b"x").unwrap();
        let song = d.join("song.wav");
        crate::video::testclip::make_music(&song, 1);
        let (id, name) = copy_music(&song, &video).expect("music");
        assert_eq!(id.len(), 8);
        assert_eq!(name, "song.wav");
        assert!(crate::video::music_file(&video, &id).exists());
        // Not audio: refused, nothing left behind.
        let junk = d.join("junk.bin");
        std::fs::write(&junk, vec![7u8; 4096]).unwrap();
        assert!(copy_music(&junk, &video).is_err());
        let left: Vec<_> = std::fs::read_dir(&d).unwrap().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).filter(|n| n.contains(".music-")).collect();
        assert_eq!(left.len(), 1, "{left:?}");
        let _ = std::fs::remove_dir_all(d);
    }
}
