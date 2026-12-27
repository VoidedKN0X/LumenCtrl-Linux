// SPDX-License-Identifier: GPL-3.0-only
//! The slideshow (ui/SlideshowScreen.kt): the photos with their edits, rendered on the fly
//! (current and next, a small window kept in memory), full screen on black, cross-fading every
//! 2, 4 or 8 seconds. Tap the left or right quarter to go back or forward, the middle to show
//! or hide the controls. Videos are left out, as on Android.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

use adw::prelude::*;
use gtk::glib;

use crate::i18n::t;
use crate::ui::app::{self, App};
use crate::ui::library::{chip, icon_button};
use crate::ui::widgets::*;

/// Renders at most this long edge (SlideshowScreen: renderEdited(id, 2048)).
const EDGE: u32 = 2048;

/// The ids to keep rendered around `index`: previous, current and next.
pub fn window(len: usize, index: usize) -> [usize; 3] {
    [(index + len - 1) % len, index, (index + 1) % len]
}

struct Show {
    app: App,
    ids: Vec<String>,
    index: Cell<usize>,
    playing: Cell<bool>,
    seconds: Cell<u32>,
    cache: RefCell<HashMap<String, gtk::gdk::Texture>>,
    loading: RefCell<std::collections::HashSet<String>>,
    stack: gtk::Stack,
    pics: [gtk::Picture; 2],
    front: Cell<usize>,
    counter: gtk::Label,
    play: gtk::Button,
    timer: RefCell<Option<glib::SourceId>>,
    alive: Cell<bool>,
    /// In front of you: not behind the app lock or another app.
    seen: Cell<bool>,
}

impl Show {
    fn show_current(self: &Rc<Self>) {
        let n = self.ids.len();
        let i = self.index.get();
        self.counter.set_label(&format!("{} / {}", i + 1, n));
        let id = &self.ids[i];
        match self.cache.borrow().get(id) {
            Some(tex) => {
                // Cross-fade: the new picture goes on the page in the back, which then comes forward.
                let back = 1 - self.front.get();
                self.pics[back].set_paintable(Some(tex));
                self.stack.set_visible_child(&self.pics[back]);
                self.front.set(back);
            }
            None => self.stack.set_visible_child_name("loading"),
        }
        // Render current and next; keep a small window.
        let keep: Vec<String> = window(n, i).iter().map(|&k| self.ids[k].clone()).collect();
        self.cache.borrow_mut().retain(|k, _| keep.contains(k));
        for k in [i, (i + 1) % n] {
            self.load(&self.ids[k]);
        }
        self.schedule();
    }

    fn load(self: &Rc<Self>, id: &str) {
        if self.cache.borrow().contains_key(id) || !self.loading.borrow_mut().insert(id.to_string()) {
            return;
        }
        let (cat, me, id2) = (self.app.catalog(), self.clone(), id.to_string());
        let idc = id.to_string();
        app::spawn(
            move || app::render_edited(&cat, &id2, EDGE),
            move |pic| {
                me.loading.borrow_mut().remove(&idc);
                if !me.alive.get() {
                    return;
                }
                if let Some(p) = pic {
                    me.cache.borrow_mut().insert(idc.clone(), p.to_texture());
                    if me.ids[me.index.get()] == idc {
                        me.show_current();
                    }
                }
            },
        );
    }

    fn step(self: &Rc<Self>, d: i32) {
        let n = self.ids.len() as i32;
        self.index.set(((self.index.get() as i32 + d).rem_euclid(n)) as usize);
        self.show_current();
    }

    fn schedule(self: &Rc<Self>) {
        if let Some(s) = self.timer.borrow_mut().take() {
            s.remove();
        }
        if !self.seen.get() || !self.playing.get() || self.ids.len() < 2 || !self.alive.get() {
            return;
        }
        let me = Rc::downgrade(self);
        let id = glib::timeout_add_local_once(std::time::Duration::from_secs(self.seconds.get() as u64), move || {
            if let Some(me) = me.upgrade() {
                me.timer.borrow_mut().take();
                me.step(1);
            }
        });
        self.timer.replace(Some(id));
    }
}

/// Opens the slideshow of `ids` (videos are skipped).
pub fn open(app: &App, ids: Vec<String>) {
    let all = app.all_photos();
    let ids: Vec<String> = ids.into_iter().filter(|id| all.iter().find(|p| &p.id == id).is_none_or(|p| !p.is_video())).collect();
    if ids.is_empty() {
        return;
    }
    let stack = gtk::Stack::builder().transition_type(gtk::StackTransitionType::Crossfade).transition_duration(600).hexpand(true).vexpand(true).build();
    let pics = [0, 1].map(|_| gtk::Picture::builder().content_fit(gtk::ContentFit::Contain).can_shrink(true).build());
    stack.add_child(&pics[0]);
    stack.add_child(&pics[1]);
    let sp = adw::Spinner::new();
    sp.set_size_request(36, 36);
    sp.set_halign(gtk::Align::Center);
    sp.set_valign(gtk::Align::Center);
    stack.add_named(&sp, Some("loading"));
    stack.set_visible_child_name("loading");

    let counter = gtk::Label::builder().css_classes(["mono-label", "lumen-on-black"]).build();
    crate::ui::fit::number(&counter, 345);
    let play = gtk::Button::builder().icon_name("media-playback-pause-symbolic").tooltip_text(t("Pause")).css_classes(["circular", "suggested-action", "lumen-icon-btn"]).build();
    let show = Rc::new(Show {
        app: app.clone(),
        ids,
        index: Cell::new(0),
        playing: Cell::new(true),
        seconds: Cell::new(4),
        cache: RefCell::new(HashMap::new()),
        loading: RefCell::new(Default::default()),
        stack: stack.clone(),
        pics,
        front: Cell::new(0),
        counter: counter.clone(),
        play: play.clone(),
        timer: RefCell::new(None),
        alive: Cell::new(true), seen: Cell::new(false),
    });

    // Controls (top row).
    // Tight enough for its controls at large text sizes.
    let bar = hbox(4);
    bar.add_css_class("lumen-slideshow-bar");
    bar.set_valign(gtk::Align::Start);
    let win = app.window();
    let back = icon_button("go-previous-symbolic", t("Close slideshow"), move || win.pop());
    back.add_css_class("lumen-on-black");
    bar.append(&back);
    bar.append(&counter);
    bar.append(&gtk::Box::builder().hexpand(true).build());
    let secs_box = hbox(6);
    let chips: Rc<RefCell<Vec<(u32, gtk::Button)>>> = Rc::new(RefCell::new(vec![]));
    for s in [2u32, 4, 8] {
        let (sh, cs) = (Rc::downgrade(&show), chips.clone());
        let b = chip(&format!("{s}s"), s == 4, None, move || {
            if let Some(sh) = sh.upgrade() {
                sh.seconds.set(s);
                sh.schedule();
            }
            for (x, b) in cs.borrow().iter() {
                if *x == s {
                    b.add_css_class("lumen-chip-on");
                } else {
                    b.remove_css_class("lumen-chip-on");
                }
            }
        });
        secs_box.append(&b);
        chips.borrow_mut().push((s, b));
    }
    bar.append(&secs_box);
    {
        let sh = Rc::downgrade(&show);
        play.connect_clicked(move |b| {
            let Some(sh) = sh.upgrade() else { return };
            sh.playing.set(!sh.playing.get());
            let p = sh.playing.get();
            b.set_icon_name(if p { "media-playback-pause-symbolic" } else { "media-playback-start-symbolic" });
            b.set_tooltip_text(Some(if p { t("Pause") } else { t("Play") }));
            sh.schedule();
        });
    }
    bar.append(&play);

    let overlay = gtk::Overlay::builder().child(&stack).css_classes(["lumen-slideshow"]).build();
    overlay.add_overlay(&bar);
    let tap = gtk::GestureClick::new();
    {
        let (sh, bar2) = (Rc::downgrade(&show), bar.clone());
        tap.connect_released(move |g, _, x, _| {
            let Some(sh) = sh.upgrade() else { return };
            let w = g.widget().map(|w| w.width() as f64).unwrap_or(1.0);
            if x < w * 0.25 {
                sh.step(-1);
            } else if x > w * 0.75 {
                sh.step(1);
            } else {
                bar2.set_visible(!bar2.is_visible());
            }
        });
    }
    stack.add_controller(tap);
    let keys = gtk::EventControllerKey::new();
    {
        let sh = Rc::downgrade(&show);
        keys.connect_key_pressed(move |_, k, _, _| {
            let Some(sh) = sh.upgrade() else { return glib::Propagation::Proceed };
            match k {
                gtk::gdk::Key::Left => sh.step(-1),
                gtk::gdk::Key::Right => sh.step(1),
                gtk::gdk::Key::space => sh.play.emit_clicked(),
                _ => return glib::Propagation::Proceed,
            }
            glib::Propagation::Stop
        });
    }
    overlay.add_controller(keys);
    overlay.set_focusable(true);

    let page = adw::NavigationPage::builder().title(t("Slideshow")).child(&overlay).build();
    let w = app.window().widget().clone();
    {
        let w = w.clone();
        page.connect_shown(move |_| w.fullscreen());
    }
    {
        let sh = show.clone();
        page.connect_hidden(move |_| {
            sh.alive.set(false);
            if let Some(s) = sh.timer.borrow_mut().take() {
                s.remove();
            }
            w.unfullscreen();
        });
    }
    {
        let sh = Rc::downgrade(&show);
        crate::ui::in_front::watch(&stack, move |on| {
            if let Some(sh) = sh.upgrade() {
                sh.seen.set(on);
                sh.schedule();
            }
        });
    }
    // Test builds say when the page is really gone, not only closed.
    #[cfg(feature = "testhooks")]
    stack.add_weak_ref_notify_local(|| eprintln!("TEST slideshow: freed"));
    app.window().push(&page);
    overlay.grab_focus();
    show.show_current();
}

#[cfg(test)]
mod tests {
    #[test]
    fn keeps_neighbours() {
        assert_eq!(super::window(5, 0), [4, 0, 1]);
        assert_eq!(super::window(5, 4), [3, 4, 0]);
        assert_eq!(super::window(1, 0), [0, 0, 0]);
    }
}
