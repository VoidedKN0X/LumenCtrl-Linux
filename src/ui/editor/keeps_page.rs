// SPDX-License-Identifier: GPL-3.0-only
//! By finger the page's "back" takes every drag to the right, also one that moves the crop, a mask, a spot, a line that is
//! drawn or a zoomed picture. So the page's own swipe rests while a finger is on something that moves. The same as
//! mapdrag.rs, which the apps with a map share, but the picture decides at each touch. (Taking the finger for the drag
//! would break zooming with two fingers; can_pop alone still lets the swipe take the finger.)

use std::cell::RefCell;
use std::rc::Rc;

use adw::prelude::*;
use gtk::{gdk, glib};

/// What rests, and who hears the fingers go up: the outermost NavigationView. (The area itself doesn't, when something
/// around it, such as a page that scrolls, has taken the finger meanwhile.)
#[derive(Default)]
struct Resting {
    swipes: Vec<(glib::WeakRef<gtk::GestureDrag>, gtk::PropagationPhase)>,
    ear: Option<(adw::NavigationView, gtk::EventControllerLegacy)>,
}

/// Once, for the area with the picture. `ours`: whether a finger that goes down here (in the area) is for the picture.
pub fn keep(area: &impl IsA<gtk::Widget>, ours: impl Fn(f32, f32) -> bool + 'static) {
    let resting = Rc::new(RefCell::new(Resting::default()));
    let c = gtk::EventControllerLegacy::builder().propagation_phase(gtk::PropagationPhase::Capture).build();
    let r = resting.clone();
    c.connect_event(move |c, e| {
        if e.event_type() == gdk::EventType::TouchBegin && r.borrow().ear.is_none() && place(c, e).is_some_and(|(x, y)| ours(x, y)) {
            rest(c.widget(), e.event_sequence(), &r);
        }
        glib::Propagation::Proceed
    });
    area.add_controller(c);
    // The page went away under the finger.
    area.connect_unmap(move |_| back(&resting));
}

fn rest(area: Option<gtk::Widget>, first: gdk::EventSequence, resting: &Rc<RefCell<Resting>>) {
    let mut outer = None;
    let mut at = area.and_then(|w| w.parent());
    while let Some(w) = at {
        at = w.parent();
        let Ok(nav) = w.downcast::<adw::NavigationView>() else { continue };
        for g in nav.observe_controllers().iter::<glib::Object>().flatten().filter_map(|c| c.downcast::<gtk::GestureDrag>().ok()) {
            resting.borrow_mut().swipes.push((g.downgrade(), g.propagation_phase()));
            g.set_propagation_phase(gtk::PropagationPhase::None);
        }
        outer = Some(nav);
    }
    let Some(nav) = outer else { return };
    let ear = gtk::EventControllerLegacy::builder().propagation_phase(gtk::PropagationPhase::Capture).build();
    let fingers = RefCell::new(vec![first]);
    let r = Rc::downgrade(resting);
    ear.connect_event(move |_, e| {
        // (Only a touch has a sequence.)
        match e.event_type() {
            gdk::EventType::TouchBegin => fingers.borrow_mut().push(e.event_sequence()),
            gdk::EventType::TouchEnd | gdk::EventType::TouchCancel => {
                let up = e.event_sequence();
                fingers.borrow_mut().retain(|x| *x != up);
                if let Some(r) = r.upgrade().filter(|_| fingers.borrow().is_empty()) {
                    back(&r);
                }
            }
            _ => {}
        }
        glib::Propagation::Proceed
    });
    nav.add_controller(ear.clone());
    resting.borrow_mut().ear = Some((nav, ear));
}

fn back(resting: &RefCell<Resting>) {
    let was = resting.take();
    for (g, phase) in was.swipes {
        if let Some(g) = g.upgrade() {
            g.set_propagation_phase(phase);
        }
    }
    if let Some((nav, ear)) = was.ear {
        nav.remove_controller(&ear);
    }
}

/// Where in the area this touch is.
fn place(c: &gtk::EventControllerLegacy, e: &gdk::Event) -> Option<(f32, f32)> {
    let w = c.widget()?;
    let n = w.native()?;
    let ((x, y), (dx, dy)) = (e.position()?, n.surface_transform());
    let p = n.compute_point(&w, &gtk::graphene::Point::new((x - dx) as f32, (y - dy) as f32))?;
    Some((p.x(), p.y()))
}
