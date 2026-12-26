// SPDX-License-Identifier: GPL-3.0-only
//! The window (MainActivity.kt): navigation between the library, the editors and the other
//! screens, toasts, the app lock, and files handed to LumenCtrl by other apps ("Open with",
//! a gallery's "Edit", share), which are imported once the app is unlocked.

use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;

use adw::prelude::*;

use crate::i18n::t;

#[derive(Clone)]
pub struct Window(Rc<Inner>);

struct Inner {
    win: adw::ApplicationWindow,
    nav: adw::NavigationView,
    toasts: adw::ToastOverlay,
    /// Files from other apps waiting for the unlock: (paths, open the first in the editor).
    pending_files: RefCell<Option<(Vec<PathBuf>, bool)>>,
    on_files: RefCell<Option<Rc<dyn Fn(Vec<PathBuf>, bool)>>>,
}

thread_local! {
    static CURRENT: RefCell<Option<Window>> = const { RefCell::new(None) };
}

impl Window {
    pub fn new(app: &adw::Application) -> Self {
        let nav = adw::NavigationView::new();
        let toasts = adw::ToastOverlay::new();
        toasts.set_child(Some(&nav));
        let win = adw::ApplicationWindow::builder()
            .application(app)
            .title("LumenCtrl")
            .default_width(400)
            .default_height(800)
            .width_request(360)
            .height_request(294)
            .build();
        crate::ui::cover::install(&win, &toasts);
        win.connect_close_request(|_| {
            CURRENT.with(|c| c.replace(None));
            gtk::glib::Propagation::Proceed
        });
        win.connect_is_active_notify(|w| {
            if !w.is_active() {
                crate::data::lock::left_app();
            } else {
                if crate::data::lock::needs_unlock() {
                    if let Some(me) = Window::current() {
                        me.show_lock();
                    }
                }
                crate::data::lock::here();
            }
        });
        // Closed screens are freed (release.rs).
        crate::ui::release::watch(&win, &nav);
        let this = Self(Rc::new(Inner { win, nav, toasts, pending_files: RefCell::new(None), on_files: RefCell::new(None) }));
        CURRENT.with(|c| c.replace(Some(this.clone())));
        this
    }

    pub fn current() -> Option<Window> {
        CURRENT.with(|c| c.borrow().clone())
    }

    pub fn present(&self) {
        self.0.win.present();
    }

    pub fn widget(&self) -> &adw::ApplicationWindow {
        &self.0.win
    }

    pub fn nav(&self) -> &adw::NavigationView {
        &self.0.nav
    }

    pub fn push(&self, p: &adw::NavigationPage) {
        push_when_free(&self.0.nav, p.clone(), 0);
    }

    pub fn pop(&self) {
        self.0.nav.pop();
    }

    /// Messages sit above the library's floating bar (and its Import button), not on it.
    fn lift_toasts(&self) {
        if self.0.nav.visible_page().and_then(|p| p.tag()).is_some_and(|t| t == "library") {
            self.0.toasts.add_css_class("above-bar");
        } else {
            self.0.toasts.remove_css_class("above-bar");
        }
    }

    pub fn toast(&self, t: &str) {
        // A long text wraps instead of being cut off at the edge of the message.
        let toast = adw::Toast::new("");
        // Fewer characters a line when the text is large, or the message is measured wider than the
        // screen, too low for its lines, and the first and last line are cut off.
        let chars = (30.0 * 98304.0 / gtk::Settings::default().map_or(98304, |s| s.gtk_xft_dpi()).max(98304) as f64) as i32;
        let label = gtk::Label::builder().label(t).wrap(t.chars().count() > chars as usize).wrap_mode(gtk::pango::WrapMode::WordChar).max_width_chars(chars).justify(gtk::Justification::Center).build();
        toast.set_custom_title(Some(&label));
        toast.set_timeout(3);
        self.lift_toasts();
        self.0.toasts.add_toast(toast);
    }

    pub fn toast_action(&self, t: &str, label: &str, on: impl Fn() + 'static) {
        // Wraps like the plain message does; the button stays beside it.
        let toast = adw::Toast::builder().button_label(label).timeout(5).build();
        let text = gtk::Label::builder().label(t).wrap(true).wrap_mode(gtk::pango::WrapMode::WordChar).max_width_chars(24).xalign(0.0).build();
        toast.set_custom_title(Some(&text));
        self.lift_toasts();
        toast.connect_button_clicked(move |_| on());
        self.0.toasts.add_toast(toast);
    }

    /// The library, then the lock screen on top when the app lock asks for it.
    pub fn start(&self) {
        let me = self.clone();
        crate::saved::on_failure(move || {
            let now = me.0.win.is_visible() && !crate::data::lock::is_locked();
            if now {
                me.toast(t("This couldn't be saved. Is this phone's storage full?"));
            }
            now
        });
        if crate::data::lock::needs_unlock() {
            crate::data::lock::lock();
        }
        self.show_main();
        if crate::data::lock::enabled() && crate::data::lock::is_locked() {
            self.show_lock();
        }
        tell_unreadable(&self.0.win);
        crate::saved::later();
    }

    pub fn show_main(&self) {
        // The screens it replaces are freed (release.rs), like closed ones.
        let old: Vec<gtk::Widget> = self.0.nav.navigation_stack().iter::<gtk::Widget>().flatten().collect();
        self.0.nav.replace(&[crate::ui::library::page(self)]);
        for p in old {
            crate::ui::release::removed(&p);
        }
        self.run_pending_files();
    }

    pub fn show_lock(&self) {
        if crate::ui::cover::shown(&self.0.win) {
            return;
        }
        crate::data::lock::lock();
        crate::ui::lock::lock_screen(self);
    }

    /// After unlocking.
    pub fn unlocked(&self) {
        self.run_pending_files();
    }

    /// Where files from other apps go once the library is showing (set by the library page).
    pub fn set_file_handler(&self, f: impl Fn(Vec<PathBuf>, bool) + 'static) {
        self.0.on_files.replace(Some(Rc::new(f)));
        self.run_pending_files();
    }

    /// Files handed over by another app; `open` opens the first one in the editor ("Edit with").
    pub fn open_files(&self, files: Vec<PathBuf>, open: bool) {
        if files.is_empty() {
            return;
        }
        self.0.pending_files.replace(Some((files, open)));
        self.run_pending_files();
    }

    fn run_pending_files(&self) {
        if crate::data::lock::is_locked() {
            return;
        }
        let Some(handler) = self.0.on_files.borrow().clone() else { return };
        let Some((files, open)) = self.0.pending_files.borrow_mut().take() else { return };
        handler(files, open);
    }
}

/// Pushes `p`, or, while a page with its tag is still leaving (the screen was closed and opened again
/// during the back transition), once that one has gone. AdwNavigationView refuses a second page with
/// the same tag: the screen didn't open, and the refused page was never released (release.rs).
fn push_when_free(nav: &adw::NavigationView, p: adw::NavigationPage, tries: u32) {
    let old = p.tag().and_then(|t| nav.find_page(&t));
    match old {
        None => nav.push(&p),
        Some(old) if old == p => {}
        Some(old) => {
            let in_stack = (0..nav.navigation_stack().n_items()).any(|i| nav.navigation_stack().item(i).as_ref() == Some(old.upcast_ref()));
            if in_stack || tries >= 20 {
                // Still open (or never leaving): this one without the tag.
                p.set_tag(None);
                nav.push(&p);
            } else {
                let nav = nav.clone();
                gtk::glib::timeout_add_local_once(std::time::Duration::from_millis(50), move || push_when_free(&nav, p, tries + 1));
            }
        }
    }
}

/// Says once what of the app's own files couldn't be read.
/// Not behind the app lock: the note stays until it is unlocked (lock.rs asks again then).
pub fn tell_unreadable(win: &adw::ApplicationWindow) {
    if crate::ui::cover::shown(win) {
        return;
    }
    let catalog = crate::data::catalog::Catalog::new();
    crate::ui::unreadable::tell(win, &[
        (crate::data::paths::config_dir().join("settings.json"), t("Settings: they are back to what they were at the start. Check them.")),
        (catalog.unread_file(), t("Photos: they are all still there, but for one or more of them the edits, versions, stars or name couldn't be read.")),
        (catalog.albums_file(), t("Albums: some may be missing. The photos in them are still there.")),
        (crate::data::user_presets::UserPresets::default().file, t("Presets: some of your own may be missing.")),
        (crate::data::luts::index_file(), t("LUTs: some may be missing from the list. Import them again.")),
        (crate::data::lock::lost_file(), t("App lock: what it saved was damaged, so the lock is off now. Set a PIN again.")),
    ]);
}
