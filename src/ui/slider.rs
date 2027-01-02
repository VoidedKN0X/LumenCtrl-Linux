// SPDX-License-Identifier: GPL-3.0-only
//! A slider on a page or panel that scrolls. The wheel, and a finger that goes up or down, scroll the page and don't change
//! the slider's value on the way past. (From ImmichCtrl's editor.)
use gtk::prelude::*;
use gtk::{gdk::EventType, glib};
use std::cell::{Cell, RefCell};

/// The wheel and a swipe up or down pass `w` by. (A number field's text has its own swipe.)
pub fn no_wheel(w: &impl IsA<gtk::Widget>) {
    for c in w.as_ref().observe_controllers().iter::<glib::Object>().flatten() {
        // (A number field's text has its own swipe up and down.)
        if c.is::<gtk::EventControllerScroll>() || c.is::<gtk::GestureSwipe>() {
            let _ = c.downcast::<gtk::EventController>().map(|c| c.set_propagation_phase(gtk::PropagationPhase::None));
        }
    }
    let mut child = w.as_ref().first_child();
    while let Some(c) = child {
        if c.is::<gtk::Text>() {
            no_wheel(&c);
        }
        child = c.next_sibling();
    }
}

/// The same for a slider. It takes its new value at the touch already and keeps the finger to itself: a finger that then
/// goes up or down gives the old value back, and scrolls the panel from here.
pub fn stays(scale: &gtk::Scale) {
    no_wheel(scale);
    let touch = gtk::EventControllerLegacy::new();
    touch.set_propagation_phase(gtk::PropagationPhase::Capture);
    // Where the finger came down and the value then; the list and where it stood, once the finger goes up or down.
    let from = Cell::new(None::<(f64, f64, f64)>);
    let list = RefCell::new(None::<(gtk::Adjustment, f64)>);
    // (The scale comes from the controller: held in here it would hold itself, and its page with it, for good.)
    touch.connect_event(move |c, e| {
        let Some(scale) = c.widget().and_downcast::<gtk::Scale>() else { return glib::Propagation::Proceed };
        let (kind, at) = (e.event_type(), e.position());
        if kind == EventType::TouchBegin {
            from.set(at.map(|(x, y)| (x, y, scale.value())));
            list.take();
        }
        let (EventType::TouchUpdate, Some((x, y)), Some((x0, y0, was))) = (kind, at, from.get()) else { return glib::Propagation::Proceed };
        if list.borrow().is_none() {
            let (dx, dy) = ((x - x0).abs(), (y - y0).abs());
            if dx.max(dy) < 8.0 {
                return glib::Propagation::Proceed;
            }
            if dx >= dy {
                from.set(None);
                return glib::Propagation::Proceed;
            }
            // (Told as by hand, for who listens to that; it may have been rounded on the way.)
            scale.emit_by_name::<bool>("change-value", &[&gtk::ScrollType::Jump, &was]);
            if scale.value() != was {
                scale.set_value(was);
            }
            let sc = scale.ancestor(gtk::ScrolledWindow::static_type()).and_downcast::<gtk::ScrolledWindow>();
            list.replace(sc.map(|sc| (sc.vadjustment(), sc.vadjustment().value())));
        }
        if let Some((a, top)) = &*list.borrow() {
            a.set_value(top + y0 - y);
        }
        glib::Propagation::Stop
    });
    scale.add_controller(touch);
}
