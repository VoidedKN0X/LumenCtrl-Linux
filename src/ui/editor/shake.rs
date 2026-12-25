// SPDX-License-Identifier: GPL-3.0-only
//! The shake easter egg (ui/editor/ShakePreview.kt, the ShakeDetector in EditorScreen.kt and the
//! Disco egg of ui/ctrl/EasterEgg.kt): shake the phone while editing and a random look shows as a
//! preview with Keep / Discard; a burst of colour and a line of text play over the screen.
//!
//! Android reads the accelerometer. On Linux phones the raw accelerometer is read from IIO sysfs
//! when the kernel exposes it; otherwise iio-sensor-proxy (D-Bus net.hadess.SensorProxy) is used,
//! which only reports the orientation, so a shake there is the orientation flipping back and
//! forth quickly.

use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::rc::Rc;
use std::time::{Duration, Instant};

use gtk::prelude::*;
use gtk::{gio, glib};

/// The shake look, shown as a preview only: it is never part of the edit (nothing saved, no
/// history step) until the user taps Keep. `base` is the edit the look was made from and `look`
/// that edit with the random colours. The moment the edit changes in any other way (a slider,
/// undo, another photo) the preview no longer applies and the real edit shows again.
#[derive(Clone, Debug, PartialEq)]
pub struct ShakePreview<T> {
    pub base: T,
    pub look: T,
}

impl<T: PartialEq + Clone> ShakePreview<T> {
    /// Whether the preview still belongs to `current`.
    pub fn applies_to(&self, current: &T) -> bool {
        *current == self.base
    }
    /// What the image shows: the look while it applies, otherwise the real edit.
    pub fn shown_for(&self, current: &T) -> T {
        if self.applies_to(current) { self.look.clone() } else { current.clone() }
    }
    /// What Keep turns the edit into: the look, but only if the edit hasn't changed since the shake.
    pub fn kept(&self, current: &T) -> T {
        self.shown_for(current)
    }
}

/// A firm shake is about 2.7 g; at most one every two seconds.
const SHAKE_G: f32 = 2.7;
const MIN_GAP: Duration = Duration::from_millis(2000);

/// The accelerometer and what a shake calls.
type Poll = (Rc<IioAccel>, Rc<dyn Fn()>);

/// Calls `on_shake` on a firm shake while alive. Drop it (or call `stop`) to release the sensor.
pub struct ShakeDetector {
    timer: RefCell<Option<glib::SourceId>>,
    proxy: RefCell<Option<gio::DBusProxy>>,
    /// The IIO accelerometer and what a shake calls: read only while the editor is on screen in the
    /// active window ([ShakeDetector::follow]), so it doesn't wake the phone 20 times a second otherwise.
    poll: RefCell<Option<Poll>>,
    window: RefCell<Option<(glib::WeakRef<gtk::Window>, glib::SignalHandlerId)>>,
}

impl ShakeDetector {
    pub fn start(on_shake: impl Fn() + 'static) -> Rc<ShakeDetector> {
        let me = Rc::new(ShakeDetector { timer: RefCell::new(None), proxy: RefCell::new(None), poll: RefCell::new(None), window: RefCell::new(None) });
        let on_shake: Rc<dyn Fn()> = Rc::new(on_shake);
        let last = Rc::new(Cell::new(None::<Instant>));
        let fire = {
            let last = last.clone();
            move || {
                let now = Instant::now();
                if last.get().is_none_or(|t| now.duration_since(t) > MIN_GAP) {
                    last.set(Some(now));
                    on_shake();
                }
            }
        };
        if let Some(dev) = iio_accel() {
            me.poll.replace(Some((Rc::new(dev), Rc::new(fire))));
            me.resume();
        } else {
            let weak = Rc::downgrade(&me);
            gio::DBusProxy::for_bus(
                gio::BusType::System,
                gio::DBusProxyFlags::NONE,
                None,
                "net.hadess.SensorProxy",
                "/net/hadess/SensorProxy",
                "net.hadess.SensorProxy",
                gio::Cancellable::NONE,
                move |res| {
                    let (Ok(proxy), Some(me)) = (res, weak.upgrade()) else { return };
                    let has = proxy.cached_property("HasAccelerometer").and_then(|v| v.get::<bool>()).unwrap_or(false);
                    if !has {
                        return;
                    }
                    proxy.call("ClaimAccelerometer", None, gio::DBusCallFlags::NONE, 2000, gio::Cancellable::NONE, |_| {});
                    let flips: Rc<RefCell<Vec<Instant>>> = Rc::default();
                    let fire = Rc::new(fire);
                    proxy.connect_local("g-properties-changed", false, move |args| {
                        let changed = args.get(1).and_then(|v| v.get::<glib::Variant>().ok());
                        if changed.is_some_and(|c| c.iter().any(|e| e.try_child_value(0).and_then(|k| k.str().map(|s| s == "AccelerometerOrientation")).unwrap_or(false))) {
                            let now = Instant::now();
                            let mut f = flips.borrow_mut();
                            f.retain(|t| now.duration_since(*t) < Duration::from_millis(1500));
                            f.push(now);
                            if f.len() >= 3 {
                                f.clear();
                                fire();
                            }
                        }
                        None
                    });
                    me.proxy.replace(Some(proxy));
                },
            );
        }
        me
    }

    /// Reads the accelerometer only while `page` is shown in the active window.
    pub fn follow(self: &Rc<Self>, page: &impl IsA<gtk::Widget>) {
        let update = {
            let weak = Rc::downgrade(self);
            move |w: &gtk::Widget| {
                let Some(me) = weak.upgrade() else { return };
                let active = w.is_mapped() && w.root().and_downcast::<gtk::Window>().is_some_and(|r| r.is_active());
                if active { me.resume() } else { me.pause() }
            }
        };
        let page = page.as_ref().clone();
        let (u, weak) = (update.clone(), Rc::downgrade(self));
        page.connect_map(move |p| {
            u(p);
            // The window it's in: following whether it's the active one.
            let Some(me) = weak.upgrade() else { return };
            let none = me.window.borrow().is_none();
            if let (true, Some(win)) = (none, p.root().and_downcast::<gtk::Window>()) {
                let (u, pw) = (u.clone(), p.downgrade());
                let id = win.connect_is_active_notify(move |_| {
                    if let Some(p) = pw.upgrade() {
                        u(&p);
                    }
                });
                me.window.replace(Some((win.downgrade(), id)));
            }
        });
        page.connect_unmap(move |p| update(p));
    }

    fn resume(&self) {
        if self.timer.borrow().is_some() {
            return;
        }
        let Some((dev, fire)) = self.poll.borrow().clone() else { return };
        // 20 Hz is plenty for a shake, and reading three small sysfs files is cheap.
        let id = glib::timeout_add_local(Duration::from_millis(50), move || {
            if dev.read_g().is_some_and(|g| g > SHAKE_G) {
                fire();
            }
            glib::ControlFlow::Continue
        });
        self.timer.replace(Some(id));
    }

    fn pause(&self) {
        if let Some(id) = self.timer.take() {
            id.remove();
        }
    }

    pub fn stop(&self) {
        self.pause();
        self.poll.replace(None);
        if let Some((w, id)) = self.window.take().and_then(|(w, id)| Some((w.upgrade()?, id))) {
            w.disconnect(id);
        }
        if let Some(p) = self.proxy.take() {
            p.call("ReleaseAccelerometer", None, gio::DBusCallFlags::NONE, 2000, gio::Cancellable::NONE, |_| {});
        }
    }
}

impl Drop for ShakeDetector {
    fn drop(&mut self) {
        self.stop();
    }
}

struct IioAccel {
    axes: [PathBuf; 3],
    scale: f32,
}

impl IioAccel {
    fn read_g(&self) -> Option<f32> {
        let mut s = 0f32;
        for a in &self.axes {
            let v: f32 = std::fs::read_to_string(a).ok()?.trim().parse().ok()?;
            let ms2 = v * self.scale;
            s += ms2 * ms2;
        }
        Some(s.sqrt() / 9.80665)
    }
}

/// An IIO accelerometer with raw x/y/z readings (scale in m/s² per unit), if the kernel has one.
fn iio_accel() -> Option<IioAccel> {
    for e in std::fs::read_dir("/sys/bus/iio/devices").ok()?.flatten() {
        let d = e.path();
        let axes = ["x", "y", "z"].map(|a| d.join(format!("in_accel_{a}_raw")));
        if !axes.iter().all(|a| a.exists()) {
            continue;
        }
        let scale = ["in_accel_scale", "in_accel_x_scale"].iter().find_map(|f| std::fs::read_to_string(d.join(f)).ok()?.trim().parse::<f32>().ok()).unwrap_or(1.0);
        return Some(IioAccel { axes, scale });
    }
    None
}

/// The random look of a shake (EditorScreen.kt): temperature, tint, saturation and contrast.
pub fn random_look(p: &crate::model::params::EditParams) -> crate::model::params::EditParams {
    use crate::model::params::Param;
    use rand::Rng;
    let mut r = rand::thread_rng();
    p.with(Param::Temperature, r.r#gen::<f32>() * 1.2 - 0.6)
        .with(Param::Tint, r.r#gen::<f32>() * 0.8 - 0.4)
        .with(Param::Saturation, r.r#gen::<f32>() * 1.0 - 0.4)
        .with(Param::Contrast, r.r#gen::<f32>() * 0.6 - 0.1)
}

/// The Disco egg over the whole editor: a colour wash that cycles hue, with a line of text in a
/// bubble at the top, for 2.8 s (fading out over the last half second). It takes no input.
pub fn egg_overlay() -> (gtk::Widget, Rc<dyn Fn(&str)>) {
    let ov = gtk::Overlay::new();
    ov.set_can_target(false);
    ov.set_visible(false);
    let wash = gtk::DrawingArea::new();
    wash.set_hexpand(true);
    wash.set_vexpand(true);
    ov.set_child(Some(&wash));
    let bubble = gtk::Label::new(None);
    bubble.add_css_class("egg-bubble");
    bubble.set_halign(gtk::Align::Center);
    bubble.set_valign(gtk::Align::Start);
    bubble.set_margin_top(18);
    bubble.set_wrap(true);
    ov.add_overlay(&bubble);
    let start: Rc<Cell<Option<Instant>>> = Rc::default();
    let s = start.clone();
    wash.set_draw_func(move |_, cr, w, h| {
        let Some(t0) = s.get() else { return };
        let t = t0.elapsed().as_secs_f32();
        let hue = (t * 360.0 * 1.5) % 360.0;
        let (r, g, b) = hsv(hue, 0.8, 1.0);
        cr.set_source_rgba(r as f64, g as f64, b as f64, 0.28);
        cr.rectangle(0.0, 0.0, w as f64, h as f64);
        let _ = cr.fill();
    });
    let o = ov.clone();
    let fire: Rc<dyn Fn(&str)> = Rc::new(move |text: &str| {
        bubble.set_text(text);
        crate::haptic::haptic(crate::app_id(), crate::haptic::FIRM);
        start.set(Some(Instant::now()));
        o.set_opacity(1.0);
        o.set_visible(true);
        let start = start.clone();
        let o2 = o.clone();
        let mine = start.get();
        o.add_tick_callback(move |w, _| {
            let Some(t0) = start.get() else { return glib::ControlFlow::Break };
            if Some(t0) != mine {
                return glib::ControlFlow::Break;
            }
            let t = t0.elapsed().as_secs_f32();
            if t > 2.8 {
                o2.set_visible(false);
                start.set(None);
                return glib::ControlFlow::Break;
            }
            o2.set_opacity(if t > 2.2 { (1.0 - (t - 2.2) / 0.5).max(0.0) as f64 } else { 1.0 });
            if let Some(d) = w.downcast_ref::<gtk::Overlay>().and_then(|o| o.child()) {
                d.queue_draw();
            }
            glib::ControlFlow::Continue
        });
    });
    (ov.upcast(), fire)
}

fn hsv(h: f32, s: f32, v: f32) -> (f32, f32, f32) {
    let c = v * s;
    let x = c * (1.0 - ((h / 60.0) % 2.0 - 1.0).abs());
    let m = v - c;
    let (r, g, b) = match (h / 60.0) as i32 {
        0 => (c, x, 0.0),
        1 => (x, c, 0.0),
        2 => (0.0, c, x),
        3 => (0.0, x, c),
        4 => (x, 0.0, c),
        _ => (c, 0.0, x),
    };
    (r + m, g + m, b + m)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::params::{EditParams, Param};

    #[test]
    fn preview_applies_only_to_its_base() {
        let base = EditParams::default();
        let look = random_look(&base);
        let sp = ShakePreview { base: base.clone(), look: look.clone() };
        assert!(sp.applies_to(&base));
        assert_eq!(sp.shown_for(&base), look);
        assert_eq!(sp.kept(&base), look);
        let other = base.with(Param::Exposure, 1.0);
        assert!(!sp.applies_to(&other));
        assert_eq!(sp.shown_for(&other), other);
        assert_eq!(sp.kept(&other), other);
        let t = look.get(Param::Temperature);
        assert!((-0.6..=0.6).contains(&t));
    }

    #[test]
    fn hsv_primaries() {
        assert_eq!(hsv(0.0, 1.0, 1.0), (1.0, 0.0, 0.0));
        let (r, g, b) = hsv(240.0, 1.0, 1.0);
        assert!(r.abs() < 1e-6 && g.abs() < 1e-6 && (b - 1.0).abs() < 1e-6);
    }
}
