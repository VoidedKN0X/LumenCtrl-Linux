// SPDX-License-Identifier: GPL-3.0-only
//! A picture with its controls below it; beside it when the phone is sideways, where the controls took all of the
//! height and nothing of the picture was left. The space it gets decides, so turning the phone needs nothing more.

use gtk::prelude::*;
use gtk::subclass::prelude::*;
use gtk::{glib, gsk};
use std::rc::Rc;

/// Wider than this and lower than that: sideways.
const WIDE: i32 = 600;
const LOW: i32 = 540;

mod imp {
    use super::*;
    use std::cell::{Cell, OnceCell};

    #[derive(Default)]
    pub struct Beside {
        /// How high the controls are below the picture; 0: as high as they want to be.
        pub height: Cell<i32>,
        pub on_turn: OnceCell<Rc<dyn Fn()>>,
        was: Cell<Option<bool>>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for Beside {
        const NAME: &'static str = "LumenBeside";
        type Type = super::Beside;
        type ParentType = gtk::LayoutManager;
    }

    impl ObjectImpl for Beside {}

    impl LayoutManagerImpl for Beside {
        fn request_mode(&self, _: &gtk::Widget) -> gtk::SizeRequestMode {
            gtk::SizeRequestMode::HeightForWidth
        }

        fn measure(&self, w: &gtk::Widget, o: gtk::Orientation, size: i32) -> (i32, i32, i32, i32) {
            let Some((picture, controls)) = two(w) else { return (0, 0, -1, -1) };
            if o == gtk::Orientation::Horizontal {
                let (a, b) = (picture.measure(o, -1), controls.measure(o, -1));
                return (a.0.max(b.0), a.1.max(b.1), -1, -1);
            }
            // (Beside the picture the controls are as wide as below in allocate().)
            let c = if size > WIDE { (size * 4 / 9).max(controls.measure(gtk::Orientation::Horizontal, -1).0) } else { size };
            let (a, b) = (picture.measure(o, if size > WIDE { size - c } else { size }), controls.measure(o, c));
            let high = self.height.get();
            // (The wanted height is no minimum: the window asks for the least height at its least width, also sideways. There the
            // texts of the controls wrap to many lines, more than a phone on its side has, so only the picture's height is asked for.)
            let min = if size > WIDE { a.0.max(b.0) } else { a.0 };
            (min, min.max(a.1 + b.1.max(high)), -1, -1)
        }

        fn allocate(&self, w: &gtk::Widget, width: i32, height: i32, _: i32) {
            let Some((picture, controls)) = two(w) else { return };
            let to = |x: i32, y: i32| Some(gsk::Transform::new().translate(&gtk::graphene::Point::new(x as f32, y as f32)));
            let sideways = width > WIDE && height < LOW;
            if self.was.replace(Some(sideways)).is_some_and(|was| was != sideways)
                && let Some(f) = self.on_turn.get().cloned()
            {
                glib::idle_add_local_once(move || f());
            }
            if sideways {
                let least = controls.measure(gtk::Orientation::Horizontal, -1).0;
                let c = (width * 4 / 9).max(least);
                picture.allocate(width - c, height, -1, None);
                controls.allocate(c, height, -1, to(width - c, 0));
                return;
            }
            let (min, natural, ..) = controls.measure(gtk::Orientation::Vertical, width);
            let want = match self.height.get() {
                0 => natural,
                h => h,
            };
            let c = want.min(height - picture.measure(gtk::Orientation::Vertical, width).0).max(min).min(height);
            picture.allocate(width, height - c, -1, None);
            controls.allocate(width, c, -1, to(0, height - c));
        }
    }

    fn two(w: &gtk::Widget) -> Option<(gtk::Widget, gtk::Widget)> {
        let a = w.first_child()?;
        let b = a.next_sibling()?;
        Some((a, b))
    }
}

glib::wrapper! {
    pub struct Beside(ObjectSubclass<imp::Beside>) @extends gtk::LayoutManager;
}

/// `height`: how high the controls are below the picture; 0: as high as they want to be. `on_turn` runs after every
/// turn of the phone: a slider or handle that is held then never hears that it was let go, so its change is kept there.
pub fn picture_and_controls(picture: &gtk::Box, controls: &impl IsA<gtk::Widget>, height: i32, on_turn: impl Fn() + 'static) -> gtk::Box {
    let layout: Beside = glib::Object::new();
    layout.imp().height.set(height);
    let _ = layout.imp().on_turn.set(Rc::new(on_turn));
    let both = gtk::Box::builder().vexpand(true).hexpand(true).build();
    both.append(picture);
    both.append(controls);
    both.set_layout_manager(Some(layout));
    both
}
