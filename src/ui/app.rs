// SPDX-License-Identifier: GPL-3.0-only
//! App-wide state shared by every screen (the library half of LumenViewModel.kt): the catalog,
//! settings, the edit clipboard, presets and LUTs, and the busy indicator. The editors keep their
//! own session state (ui/editor, ui/video_editor) and talk to the rest through this.
//!
//! Contract used by the editors (keep these signatures): catalog(), settings(),
//! update_settings(), window(), refresh(), clipboard(), set_clipboard(), user_presets(),
//! set_user_presets(), toast(), busy().

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;

use crate::data::catalog::Catalog;
use crate::data::settings::Settings;
use crate::model::params::EditParams;
use crate::model::presets::UserPreset;
use crate::ui::window::Window;

#[derive(Clone)]
pub struct App(Rc<Inner>);

struct Inner {
    win: Window,
    catalog: Arc<Catalog>,
    settings: RefCell<Settings>,
    clipboard: RefCell<Option<EditParams>>,
    user_presets: RefCell<Vec<UserPreset>>,
    /// Called after the library changed (imports, deletes, edits saved): the library page reloads.
    on_refresh: RefCell<Vec<Box<dyn Fn()>>>,
    /// Busy text shown over the library ("Exporting…"), or None.
    on_busy: RefCell<Vec<Box<dyn Fn(Option<&str>)>>>,
}

impl App {
    pub fn new(win: &Window) -> App {
        App(Rc::new(Inner {
            win: win.clone(),
            catalog: Arc::new(Catalog::new()),
            settings: RefCell::new(Settings::load()),
            clipboard: RefCell::new(None),
            user_presets: RefCell::new(crate::data::user_presets::UserPresets::default().load()),
            on_refresh: RefCell::new(vec![]),
            on_busy: RefCell::new(vec![]),
        }))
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
    }

    pub fn toast(&self, text: &str) {
        self.0.win.toast(text);
    }

    pub fn refresh(&self) {
        for f in self.0.on_refresh.borrow().iter() {
            f();
        }
    }

    pub fn on_refresh(&self, f: impl Fn() + 'static) {
        self.0.on_refresh.borrow_mut().push(Box::new(f));
    }

    pub fn busy(&self, text: Option<&str>) {
        for f in self.0.on_busy.borrow().iter() {
            f(text);
        }
    }

    pub fn on_busy(&self, f: impl Fn(Option<&str>) + 'static) {
        self.0.on_busy.borrow_mut().push(Box::new(f));
    }

    pub fn clipboard(&self) -> Option<EditParams> {
        self.0.clipboard.borrow().clone()
    }

    pub fn set_clipboard(&self, p: Option<EditParams>) {
        self.0.clipboard.replace(p);
    }

    pub fn user_presets(&self) -> Vec<UserPreset> {
        self.0.user_presets.borrow().clone()
    }

    /// Replaces and saves the user's presets.
    pub fn set_user_presets(&self, list: Vec<UserPreset>) {
        let _ = crate::data::user_presets::UserPresets::default().save(&list);
        self.0.user_presets.replace(list);
    }
}
