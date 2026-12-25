// SPDX-License-Identifier: GPL-3.0-only
//! For what films, listens, streams or follows your position while its page is open: whether that page is
//! really in front of you. It isn't while the app is locked (cover.rs hides the page), behind another app,
//! minimised, or on another page. The same file in every app that needs it.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use gtk::glib;
use gtk::prelude::*;

/// Calls `f` with true when `w` comes in front, and with false when it no longer is; only on a change.
pub fn watch(w: &impl IsA<gtk::Widget>, f: impl Fn(bool) + 'static) {
    let last = Cell::new(false);
    let tell: Rc<dyn Fn(bool)> = Rc::new(move |on| {
        if last.replace(on) != on {
            f(on);
        }
    });
    let held: Rc<RefCell<Option<(glib::WeakRef<gtk::Window>, glib::SignalHandlerId)>>> = Rc::default();
    let shown = {
        let (tell, held) = (tell.clone(), held.clone());
        move |w: &gtk::Widget| {
            let Some(win) = w.root().and_downcast::<gtk::Window>() else { return };
            let t = tell.clone();
            let id = win.connect_is_active_notify(move |win| t(win.is_active()));
            if let Some((old, id)) = held.replace(Some((win.downgrade(), id))) {
                if let Some(old) = old.upgrade() {
                    old.disconnect(id);
                }
            }
            tell(win.is_active());
        }
    };
    let w = w.upcast_ref::<gtk::Widget>();
    if w.is_mapped() {
        shown(w);
    }
    w.connect_map(shown);
    // (Told as false right away: GTK still calls the widget mapped while this signal runs.)
    w.connect_unmap(move |_| {
        if let Some((win, id)) = held.take() {
            if let Some(win) = win.upgrade() {
                win.disconnect(id);
            }
        }
        tell(false);
    });
}
