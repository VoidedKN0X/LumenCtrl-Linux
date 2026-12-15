// SPDX-License-Identifier: GPL-3.0-only
//! The window (MainActivity.kt): navigation between the library, the editors and the other
//! screens, toasts, the app lock, and files handed to LumenCtrl by other apps ("Open with",
//! a gallery's "Edit", share), which are imported once the app is unlocked.

use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;

use adw::prelude::*;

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
            .content(&toasts)
            .build();
        win.connect_close_request(|_| {
            CURRENT.with(|c| c.replace(None));
            gtk::glib::Propagation::Proceed
        });
        win.connect_is_active_notify(|w| {
            if !w.is_active() {
                crate::data::lock::left_app();
            } else if crate::data::lock::needs_unlock() {
                if let Some(me) = Window::current() {
                    me.show_lock();
                }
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
        self.0.nav.push(p);
    }

    pub fn pop(&self) {
        self.0.nav.pop();
    }

    pub fn toast(&self, t: &str) {
        let toast = adw::Toast::new(t);
        toast.set_timeout(3);
        self.0.toasts.add_toast(toast);
    }

    pub fn toast_action(&self, t: &str, label: &str, on: impl Fn() + 'static) {
        let toast = adw::Toast::builder().title(t).button_label(label).timeout(5).build();
        toast.connect_button_clicked(move |_| on());
        self.0.toasts.add_toast(toast);
    }

    /// The library, then the lock screen on top when the app lock asks for it.
    pub fn start(&self) {
        if crate::data::lock::needs_unlock() {
            crate::data::lock::lock();
        }
        self.show_main();
        if crate::data::lock::enabled() && crate::data::lock::is_locked() {
            self.show_lock();
        }
    }

    pub fn show_main(&self) {
        self.0.nav.replace(&[crate::ui::library::page(self)]);
        self.run_pending_files();
    }

    pub fn show_lock(&self) {
        if self.0.nav.visible_page().and_then(|p| p.tag()).as_deref() == Some("lock") {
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
