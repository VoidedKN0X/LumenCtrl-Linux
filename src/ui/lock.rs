// SPDX-License-Identifier: GPL-3.0-only
//! The app lock screens (AppLock.kt): the lock screen with PIN pad and fingerprint, choosing,
//! changing and turning off the app PIN, "Forgot PIN?", and the "Confirm changes" prompt.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use adw::prelude::*;
use gtk::glib;

use crate::data::fprint::{self, Answer};
use crate::data::lock::{self, PinResult, PIN_MAX, PIN_MIN};
use crate::i18n::{f, t};
use crate::rt;
use crate::ui::cover::own;
use crate::ui::widgets::*;
use crate::ui::window::Window;

struct Pad {
    root: gtk::Box,
    message: gtk::Label,
    /// A PIN is being checked and the keyring takes its time: the message says so, whatever the fingerprint reader reports.
    waits: Cell<bool>,
    room: gtk::Stack,
    dots: gtk::Label,
    pin: RefCell<String>,
    ok: gtk::Button,
    finger: gtk::Button,
    keys: RefCell<Vec<gtk::Button>>,
    bottom: gtk::Box,
}

impl Pad {
    fn show_pin(&self) {
        let n = self.pin.borrow().len();
        // (Dots that don't fit beside each other are drawn smaller: fit::number.)
        self.dots.set_label(&if n == 0 { "·".repeat(PIN_MIN) } else { "●".repeat(n) });
        self.ok.set_visible(n >= PIN_MIN);
        self.finger.set_visible(n < PIN_MIN && self.finger.widget_name() == "on");
    }
    /// Keeps the room of the longest of [texts] above the digits, so the keys stay where they are when the text goes
    /// or changes. (Only the page of a stack that shows is seen or read aloud; its size is that of the largest.)
    fn keep_room(&self, texts: &[&str]) {
        for x in texts {
            let l = gtk::Label::builder().label(*x).wrap(true).justify(gtk::Justification::Center).max_width_chars(32).accessible_role(gtk::AccessibleRole::Presentation).build();
            l.update_state(&[gtk::accessible::State::Hidden(true)]);
            self.room.add_child(&l);
        }
    }
    fn set_message(&self, text: &str, error: bool) {
        if self.waits.get() {
            return;
        }
        self.message.set_label(text);
        if error {
            self.message.add_css_class("error");
            self.message.remove_css_class("dim-label");
        } else {
            self.message.remove_css_class("error");
            self.message.add_css_class("dim-label");
        }
    }
    /// Back to where the text is: on its side the page is longer than the window, and who had scrolled down to the last digits
    /// saw neither the dots nor "Wrong PIN". (Once after a try and at a new step, never from the countdown: the page would go
    /// up every second.)
    fn to_top(&self) {
        if let Some(v) = self.root.ancestor(gtk::Viewport::static_type()).and_downcast::<gtk::Viewport>() {
            v.set_scroll_to_focus(false);
            if let Some(a) = v.vadjustment() {
                a.set_value(0.0);
            }
        }
    }
    fn set_enabled(&self, on: bool) {
        for k in self.keys.borrow().iter() {
            k.set_sensitive(on);
        }
        self.ok.set_sensitive(on);
    }
    fn clear(&self) {
        self.pin.borrow_mut().clear();
        self.show_pin();
    }
}

/// The Ctrl lock layout: badge, "VKNXWORKS · CTRL", the title, PIN dots and a 3-column keypad.
fn pad(title: &str, on_submit: Rc<dyn Fn(String)>, fingerprint: Option<Rc<dyn Fn()>>) -> Rc<Pad> {
    let root = vbox(14);
    root.set_valign(gtk::Align::Center);
    root.set_halign(gtk::Align::Center);
    root.set_margin_top(24);
    root.set_margin_start(20);
    root.set_margin_end(20);
    root.set_margin_bottom(24);
    let badge = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    badge.add_css_class("lock-badge");
    badge.set_halign(gtk::Align::Center);
    let img = gtk::Image::from_icon_name("system-lock-screen-symbolic");
    img.set_pixel_size(32);
    img.set_hexpand(true);
    badge.append(&img);
    root.append(&badge);
    let brand = gtk::Label::builder().label("VKNXWORKS · CTRL").css_classes(["brand"]).build();
    root.append(&brand);
    let tl = gtk::Label::builder().label(title).css_classes(["title-2"]).wrap(true).justify(gtk::Justification::Center).build();
    root.append(&tl);
    let message = gtk::Label::builder().wrap(true).justify(gtk::Justification::Center).max_width_chars(32).margin_start(12).margin_end(12).css_classes(["dim-label"]).build();
    message.set_valign(gtk::Align::Start);
    let room = gtk::Stack::new();
    room.add_child(&message);
    room.set_visible_child(&message);
    root.append(&room);
    let dots = gtk::Label::builder().css_classes(["pin-dots"]).build();
    crate::ui::fit::number(&dots, 40);
    root.append(&dots);
    let grid = gtk::Grid::builder().row_spacing(10).column_spacing(18).halign(gtk::Align::Center).build();
    let ok = gtk::Button::builder().label(t("OK")).css_classes(["pin-key", "suggested-action"]).build();
    let finger = gtk::Button::builder().icon_name("auth-fingerprint-symbolic").css_classes(["pin-key"]).tooltip_text(t("Use fingerprint")).build();
    finger.set_widget_name(if fingerprint.is_some() { "on" } else { "" });
    let p = Rc::new(Pad { root, message, waits: Cell::new(false), room, dots, pin: RefCell::new(String::new()), ok: ok.clone(), finger: finger.clone(), keys: RefCell::new(vec![]), bottom: vbox(0) });
    for (i, d) in ["1", "2", "3", "4", "5", "6", "7", "8", "9", "", "0", "⌫"].iter().enumerate() {
        let (r, c) = ((i / 3) as i32, (i % 3) as i32);
        if d.is_empty() {
            let cell = gtk::Box::new(gtk::Orientation::Horizontal, 0);
            cell.append(&finger);
            cell.append(&ok);
            grid.attach(&cell, c, r, 1, 1);
            continue;
        }
        let b = gtk::Button::builder().label(*d).css_classes(["pin-key", "flat"]).build();
        if *d == "⌫" {
            b.set_tooltip_text(Some(t("Delete")));
            // (Its name for a screen reader. Without the first line the button goes on pointing to its sign.)
            b.reset_relation(gtk::AccessibleRelation::LabelledBy);
            b.update_property(&[gtk::accessible::Property::Label(t("Delete"))]);
        }
        let (p2, d2) = (p.clone(), d.to_string());
        b.connect_clicked(move |_| {
            if d2 == "⌫" {
                p2.pin.borrow_mut().pop();
            } else if p2.pin.borrow().len() < PIN_MAX {
                p2.pin.borrow_mut().push_str(&d2);
                crate::haptic::haptic(crate::app_id(), crate::haptic::TOUCH);
            }
            p2.set_message("", false);
            p2.show_pin();
        });
        p.keys.borrow_mut().push(b.clone());
        grid.attach(&b, c, r, 1, 1);
    }
    p.root.append(&grid);
    p.root.append(&p.bottom);
    {
        let (p2, s) = (p.clone(), on_submit.clone());
        ok.connect_clicked(move |_| {
            let pin = p2.pin.borrow().clone();
            if pin.len() >= PIN_MIN {
                s(pin);
            }
        });
    }
    if let Some(fp) = fingerprint {
        finger.connect_clicked(move |_| fp());
    }
    // A hardware keyboard works too.
    let keys = gtk::EventControllerKey::new();
    // (Before the button that has the focus: Enter typed that digit instead of giving the PIN.)
    keys.set_propagation_phase(gtk::PropagationPhase::Capture);
    let (p2, s) = (p.clone(), on_submit);
    keys.connect_key_pressed(move |_, key, _, _| {
        // (Off while a PIN is checked and after too many tries, as the buttons are.)
        let on = p2.ok.is_sensitive();
        if let Some(c) = key.to_unicode().filter(|c| c.is_ascii_digit()) {
            if on && p2.pin.borrow().len() < PIN_MAX {
                p2.pin.borrow_mut().push(c);
                p2.show_pin();
                // (After "Forgot PIN?" and Cancel that button has the focus: Enter is for the PIN again.)
                if p2.bottom.focus_child().is_some() {
                    p2.root.grab_focus();
                }
            }
        } else if key == gtk::gdk::Key::BackSpace {
            if on {
                p2.pin.borrow_mut().pop();
                p2.show_pin();
            }
        } else if key == gtk::gdk::Key::Return || key == gtk::gdk::Key::KP_Enter {
            if p2.finger.has_focus() || p2.bottom.focus_child().is_some() {
                return glib::Propagation::Proceed;
            }
            let pin = p2.pin.borrow().clone();
            if on && pin.len() >= PIN_MIN {
                s(pin);
            }
        } else {
            if matches!(key, gtk::gdk::Key::Tab | gtk::gdk::Key::ISO_Left_Tab | gtk::gdk::Key::Up | gtk::gdk::Key::Down | gtk::gdk::Key::Left | gtk::gdk::Key::Right) {
                if let Some(v) = p2.root.ancestor(gtk::Viewport::static_type()).and_downcast::<gtk::Viewport>() {
                    v.set_scroll_to_focus(true);
                }
            }
            return glib::Propagation::Proceed;
        }
        glib::Propagation::Stop
    });
    p.root.add_controller(keys);
    p.root.set_focusable(true);
    keep_keys(&p.root);
    p.show_pin();
    p
}

/// A hardware keyboard goes on typing here when nothing has the focus any more: a button that can't be pressed for a while
/// loses it, and the pages that open under the lock take it away.
fn keep_keys(root: &gtk::Box) {
    let watched: Rc<Cell<Option<(gtk::Window, glib::SignalHandlerId)>>> = Rc::default();
    let w2 = watched.clone();
    root.connect_map(move |root| {
        let Some(win) = root.root().and_downcast::<gtk::Window>() else { return };
        let root = root.downgrade();
        let id = win.connect_focus_widget_notify(move |_| {
            let root = root.clone();
            glib::idle_add_local_once(move || {
                if let Some(root) = root.upgrade().filter(|r| r.is_mapped() && r.root().is_some_and(|w| w.focus().is_none())) {
                    root.grab_focus();
                }
            });
        });
        w2.set(Some((win, id)));
    });
    root.connect_unmap(move |_| {
        if let Some((win, id)) = watched.take() {
            win.disconnect(id);
        }
    });
}

/// Turned on its side while locked the page went to its end: it had followed the focus, which is on the whole page. The dots
/// and "Wrong PIN" were out of sight. (The first Tab or arrow key makes it follow again: "Forgot PIN?" is at the end.)
fn still_page(root: &gtk::Box) -> gtk::ScrolledWindow {
    let s = scrolled(root);
    if let Some(v) = s.child().and_downcast::<gtk::Viewport>() {
        v.set_scroll_to_focus(false);
    }
    s
}

fn lockout_ticker(p: &Rc<Pad>) {
    let p2 = p.clone();
    glib::timeout_add_local(std::time::Duration::from_millis(500), move || {
        let left = lock::lockout_remaining();
        if left > 0 {
            p2.set_message(&f("Too many tries. Try again in {seconds} s", &[("seconds", &left)]), true);
            p2.set_enabled(false);
            glib::ControlFlow::Continue
        } else {
            p2.set_enabled(true);
            p2.set_message("", false);
            glib::ControlFlow::Break
        }
    });
}

/// Removes [page] from the navigation (a visible page can't simply be removed: it's popped).
fn close_page(nav: &adw::NavigationView, page: &adw::NavigationPage) {
    if nav.visible_page().as_ref() == Some(page) {
        nav.pop();
    } else {
        nav.remove(page);
    }
}

/// Why the PIN didn't open the lock.
fn refused(r: PinResult) -> &'static str {
    match r {
        PinResult::NoKeyring => t("This phone's keyring didn't answer, so the PIN couldn't be checked. Try again."),
        PinResult::KeyGone => t("What this phone kept to check your PIN with is gone, so no PIN can be checked. Your PIN isn't wrong. \"Forgot PIN?\" starts over."),
        _ => t("Wrong PIN"),
    }
}

thread_local! {
    /// The page that waits for the keyring shows; the number tells one from the next.
    static WAITING: Cell<u32> = const { Cell::new(0) };
    static LAST: Cell<u32> = const { Cell::new(0) };
}

/// It can't be read whether there is a lock, and only the keyring knows: nothing of the app until it says so.
fn waiting(win: &Window) {
    let page = adw::StatusPage::builder()
        .icon_name("system-lock-screen-symbolic")
        .title(t("Waiting for the keyring"))
        .description(t("It isn't clear whether the app lock is on, because its file couldn't be read. This phone's keyring knows, and LumenCtrl goes on by itself as soon as it answers."))
        .build();
    let again = gtk::Button::builder().label(t("Try again")).css_classes(["pill", "suggested-action"]).halign(gtk::Align::Center).build();
    page.set_child(Some(&again));
    let nr = LAST.with(|l| l.replace(l.get() + 1)) + 1;
    WAITING.with(|w| w.set(nr));
    again.connect_clicked(move |b| {
        b.set_sensitive(false);
        let b = b.clone();
        rt::spawn_local(async move {
            crate::data::guard::ask_again();
            ask_keyring(nr).await;
            b.set_sensitive(true);
        });
    });
    crate::ui::cover::show(win.widget(), &page);
    rt::spawn_local(async move {
        let mut wait = 3;
        while WAITING.with(|w| w.get()) == nr {
            glib::timeout_future_seconds(wait).await;
            wait = (wait * 2).min(15);
            ask_keyring(nr).await;
        }
    });
}

/// Asks the keyring about the lock, while page [nr] still waits.
async fn ask_keyring(nr: u32) {
    if WAITING.with(|w| w.get()) == nr {
        settled(gtk::gio::spawn_blocking(lock::reconcile).await.unwrap_or(false));
    }
}

/// The keyring was asked about the lock; [turned_on]: it is on because of what the keyring said.
pub fn settled(turned_on: bool) {
    let Some(win) = Window::current() else {
        if turned_on {
            lock::lock();
        }
        return;
    };
    let win = &win;
    if !lock::asking() && WAITING.with(|w| w.replace(0)) != 0 {
        if lock::enabled() {
            lock_screen(win);
        } else {
            unlock(win);
        }
    } else if turned_on {
        win.show_lock();
    }
    // (The lock's file may have turned out to be damaged only now.)
    if lock::lost() {
        crate::ui::window::tell_unreadable(win.widget());
    }
}

fn unlock(win: &Window) {
    lock::unlocked();
    crate::ui::cover::hide(win.widget());
    win.unlocked();
    crate::ui::window::tell_unreadable(win.widget());
    if lock::take_unsaved() {
        win.toast(t("Unlocked, but this couldn't be saved. Is this phone's storage full?"));
    }
    crate::saved::later();
}

/// The lock screen over the whole window, until the PIN or a fingerprint unlocks it.
pub fn lock_screen(win: &Window) {
    if lock::asking() {
        return waiting(win);
    }
    let done = {
        let w = win.clone();
        Rc::new(move || unlock(&w))
    };
    let pad_cell: Rc<RefCell<Option<Rc<Pad>>>> = Rc::new(RefCell::new(None));
    let submit: Rc<dyn Fn(String)> = {
        let (pc, done) = (pad_cell.clone(), done.clone());
        Rc::new(move |pin: String| {
            let Some(p) = pc.borrow().clone() else { return };
            p.set_enabled(false);
            p.set_message(t("Checking…"), false);
            let (p2, done) = (p.clone(), done.clone());
            rt::spawn_local(async move {
                let mut check = Box::pin(rt::run(lock::unlock_with_pin(pin)));
                let r = match glib::future_with_timeout(std::time::Duration::from_secs(3), &mut check).await {
                    Ok(r) => r,
                    // Its password question may be up for two minutes: the page says what it waits for.
                    Err(_) => {
                        p2.set_message(t("Waiting for the keyring"), false);
                        p2.waits.set(true);
                        let r = check.await;
                        p2.waits.set(false);
                        r
                    }
                };
                match r {
                    PinResult::Ok => {
                        done();
                        if lock::fingerprint_enabled() && lock::known_fingers().is_empty() {
                            if let Some(f) = fprint::fingers().await {
                                lock::note_fingers(&f);
                            }
                        }
                    }
                    r => {
                        p2.clear();
                        p2.set_enabled(true);
                        p2.set_message(refused(r), true);
                        crate::haptic::haptic(crate::app_id(), crate::haptic::FIRM);
                        p2.to_top();
                        if lock::lockout_remaining() > 0 {
                            lockout_ticker(&p2);
                        }
                    }
                }
            });
        })
    };
    let use_fp = lock::enabled() && lock::fingerprint_enabled() && !lock::pin_required() && !lock::known_fingers().is_empty();
    let ask: Rc<RefCell<Option<Rc<dyn Fn()>>>> = Rc::default();
    let fingerprint: Option<Rc<dyn Fn()>> = use_fp.then(|| {
        let ask = ask.clone();
        Rc::new(move || {
            let a = ask.borrow().clone();
            if let Some(a) = a {
                a();
            }
        }) as Rc<dyn Fn()>
    });
    let p = pad(t("Unlock LumenCtrl"), submit, fingerprint);
    pad_cell.replace(Some(p.clone()));
    // (Not of the one for a key that is gone: no PIN helps then.)
    p.keep_room(&[&f("Too many tries. Try again in {seconds} s", &[("seconds", &99999)]), refused(PinResult::NoKeyring)]);
    if lock::fingerprint_enabled() {
        p.keep_room(&[t("Couldn't unlock with your fingerprint. Use your PIN."), t("Enter your PIN. It's needed after a restart and every 72 hours.")]);
    }
    p.set_message(if lock::fingerprint_enabled() && lock::pin_required() { t("Enter your PIN. It's needed after a restart and every 72 hours.") } else { t("Enter your PIN") }, false);
    let w = win.clone();
    let pc = pad_cell.clone();
    p.bottom.append(&flat(t("Forgot PIN?"), move |_| forgot(&w, pc.borrow().clone())));
    if lock::lockout_remaining() > 0 {
        lockout_ticker(&p);
    }
    crate::ui::cover::show(win.widget(), &still_page(&p.root));
    p.root.grab_focus();
    if use_fp {
        // Asked on every lock, while this page shows in the window in front (weak: the page holds this).
        let (weak, weak2) = (Rc::downgrade(&p), Rc::downgrade(&p));
        ask.replace(Some(fprint::offer(&p.root, fprint::Page {
            fingers: Box::new(|| Some(lock::known_fingers()).filter(|_| lock::fingerprint_enabled() && !lock::pin_required() && lock::lockout_remaining() == 0)),
            asking: Box::new(move |on| {
                let Some(p) = weak.upgrade() else { return };
                if on {
                    p.set_message(t("Use fingerprint"), false);
                } else if p.message.label() == t("Use fingerprint") {
                    p.set_message(t("Enter your PIN"), false);
                }
            }),
            answer: Box::new(move |a| {
                let (weak, done) = (weak2.clone(), done.clone());
                rt::spawn_local(async move {
                    if a == Answer::Busy {
                        return;
                    }
                    // (Unlocked with the PIN meanwhile: nothing left to open.)
                    if a == Answer::Match && lock::is_locked() && rt::run(lock::unlock_with_fingerprint()).await {
                        if weak.upgrade().is_some_and(|p| p.root.is_mapped()) {
                            done();
                        }
                        return;
                    }
                    let Some(p) = weak.upgrade() else { return };
                    if a == Answer::Changed {
                        rt::run(lock::disable_fingerprint()).await;
                        p.finger.set_widget_name("");
                        p.show_pin();
                        p.set_message(t("A fingerprint was added or removed. Unlock with your PIN, then turn fingerprint unlock on again."), true);
                    } else {
                        p.set_message(t("Couldn't unlock with your fingerprint. Use your PIN."), true);
                    }
                });
            }),
        })));
    }
}

/// "Forgot PIN?" erases only for the phone's owner: asks for the phone's own password (its polkit prompt). False: nothing
/// may be erased. It was refused or closed, the phone can't ask, or the app was unlocked meanwhile.
async fn owner_agrees(win: &Window, pad: &Pad) -> bool {
    pad.set_enabled(false);
    pad.set_message(t("Confirm with your phone's password"), false);
    let at = lock::locks();
    let yes = crate::data::guard::phone_password().await;
    pad.set_enabled(lock::lockout_remaining() == 0);
    // (A finger or the PIN may have opened it while the prompt was there; locked again, it asks anew.)
    if !crate::ui::cover::shown(win.widget()) || lock::locks() != at || !pad.root.is_mapped() {
        return false;
    }
    if !yes {
        pad.set_message(t("Couldn't confirm it's you. Nothing was deleted."), true);
        pad.to_top();
    }
    yes
}

/// The lock can only go when the keyring is open, and its password question can take two minutes: asked before anything is
/// deleted. False: it stayed shut, or the app was unlocked meanwhile; nothing may be erased.
async fn keyring_opens(win: &Window, pad: &Pad) -> bool {
    pad.set_enabled(false);
    pad.set_message(t("Waiting for the keyring"), false);
    pad.waits.set(true);
    let at = lock::locks();
    let open = rt::run(lock::keyring_opens()).await;
    pad.waits.set(false);
    pad.set_enabled(lock::lockout_remaining() == 0);
    if !crate::ui::cover::shown(win.widget()) || lock::locks() != at || !pad.root.is_mapped() {
        return false;
    }
    if !open {
        pad.set_message(t("This phone's keyring didn't answer, so the lock is still on. Try again."), true);
        pad.to_top();
    }
    open
}

/// "Forgot PIN?": deletes everything kept in LumenCtrl (library, presets, LUTs), resets the
/// settings and turns the app lock off. Exports in Pictures/Lumen and Videos/Lumen stay.
fn forgot(win: &Window, pad: Option<Rc<Pad>>) {
    let w = win.clone();
    own(|| confirm(win.widget(), t("Forgot your PIN?"), &crate::ui::app::videos_folder(t("The PIN can't be recovered. LumenCtrl will delete everything kept in the app (your library of photos and videos with their edits, your presets and LUTs), reset its settings and turn the app lock off. Copies you exported to Pictures/Lumen or Movies/Lumen and the originals in your gallery are not deleted. If your phone has a screen lock, you'll confirm with it first.").into()), t("Delete everything and reset"), true, move || {
        let w2 = w.clone();
        let pad = pad.clone();
        rt::spawn_local(async move {
            // Only the phone's owner may reset it: the phone's own password, through its polkit prompt.
            let Some(pad) = pad else { return };
            if !owner_agrees(&w2, &pad).await || !keyring_opens(&w2, &pad).await {
                return;
            }
            pad.set_enabled(false);
            pad.set_message(t("Deleting…"), false);
            // Written down first, then the data, the lock last: cut off halfway, it is finished at the
            // next start.
            if !rt::run(crate::data::reset::run()).await {
                pad.set_enabled(true);
                pad.set_message(t("Couldn't delete everything, so the app lock stays on. Try again."), true);
                return;
            }
            crate::theme::set_accent(0);
            w2.show_main();
            crate::ui::cover::hide(w2.widget());
        });
    }));
}

/// Whether this page is the one that shows (and wasn't left with the back button).
fn in_front(page: &adw::NavigationPage) -> bool {
    page.ancestor(adw::NavigationView::static_type()).and_downcast::<adw::NavigationView>().is_some_and(|v| v.visible_page().as_ref() == Some(page))
}

/// The page can't be left while this lives: what was confirmed is being done.
struct Stay(adw::NavigationPage, Option<adw::NavigationView>);

impl Stay {
    fn new(page: &adw::NavigationPage) -> Self {
        let s = Self(page.clone(), page.ancestor(adw::NavigationView::static_type()).and_downcast());
        s.can_leave(false);
        s
    }

    // (can-pop is for keys and swipes only: a back button uses the action.)
    fn can_leave(&self, yes: bool) {
        self.0.set_can_pop(yes);
        if let Some(v) = &self.1 {
            v.action_set_enabled("navigation.pop", yes);
        }
    }
}

impl Drop for Stay {
    fn drop(&mut self) {
        self.can_leave(true);
    }
}

/// A PIN flow page: [steps] decides what happens with each PIN entered.
fn flow_page(win: &Window, title: &str, intro: String, verify_current: bool, verify_only: bool, finish: Rc<dyn Fn(String, u32) -> std::pin::Pin<Box<dyn std::future::Future<Output = bool>>>>) {
    // 0 = current PIN, 1 = new PIN, 2 = repeat
    let step = Rc::new(Cell::new(if verify_current { 0 } else { 1 }));
    let first = Rc::new(RefCell::new(String::new()));
    // How often the app had been locked before the PIN was checked: what was asked ends when it locks.
    let at = Rc::new(Cell::new(lock::locks()));
    let pad_cell: Rc<RefCell<Option<Rc<Pad>>>> = Rc::new(RefCell::new(None));
    let page_cell: Rc<RefCell<Option<adw::NavigationPage>>> = Rc::new(RefCell::new(None));
    let intro2 = intro.clone();
    let submit: Rc<dyn Fn(String)> = {
        let (step, first, pc, pgc, w, finish, at) = (step.clone(), first.clone(), pad_cell.clone(), page_cell.clone(), win.clone(), finish.clone(), at.clone());
        Rc::new(move |pin: String| {
            let Some(p) = pc.borrow().clone() else { return };
            let close = {
                let (pgc, w) = (pgc.clone(), w.clone());
                move || {
                    let pg_now = pgc.borrow().clone();
                    if let Some(pg) = pg_now.as_ref() {
                        close_page(w.nav(), pg);
                    }
                }
            };
            let do_finish = {
                let (p, finish, pgc, at, step, w) = (p.clone(), finish.clone(), pgc.clone(), at.clone(), step.clone(), w.clone());
                move |pin: String| {
                    p.set_enabled(false);
                    let (p2, finish, close) = (p.clone(), finish.clone(), close.clone());
                    let stay = pgc.borrow().as_ref().map(Stay::new);
                    let (step, w, at) = (step.clone(), w.clone(), at.get());
                    rt::spawn_local(async move {
                        let ok = finish(pin, at).await;
                        drop(stay);
                        if verify_only && ok && !lock::enabled() && crate::ui::cover::shown(w.widget()) {
                            // It locked at the last moment: the lock is gone, and so is its page.
                            unlock(&w);
                        } else if verify_current && !ok && lock::locks() != at {
                            // Locked meanwhile: from the start after the unlock.
                            p2.set_enabled(true);
                            p2.clear();
                            step.set(0);
                            return p2.set_message(t("Enter your current PIN"), false);
                        }
                        if ok {
                            close();
                        } else {
                            p2.set_enabled(true);
                            p2.clear();
                            p2.set_message(if crate::data::guard::full() { t("This couldn't be saved. Is this phone's storage full?") } else if verify_only { t("This phone's keyring didn't answer, so the lock is still on. Try again.") } else if verify_current && lock::pin_unclear() { t("It isn't clear whether the new PIN was saved. Enter it again. Until that works, either PIN may open the app.") } else { t("Couldn't save the PIN. Try again.") }, true);
                        }
                    });
                }
            };
            // Locked since the current PIN was checked (a finger may have opened it again): that one is asked first once more.
            if verify_current && step.get() > 0 && lock::locks() != at.get() {
                first.borrow_mut().clear();
                step.set(0);
                p.clear();
                return p.set_message(t("Enter your current PIN"), false);
            }
            match step.get() {
                0 => {
                    p.set_enabled(false);
                    let (p2, step, intro, do_finish) = (p.clone(), step.clone(), intro2.clone(), do_finish.clone());
                    let pgc = pgc.clone();
                    at.set(lock::locks());
                    let at = at.get();
                    rt::spawn_local(async move {
                        let r = rt::run(lock::confirm_with_pin(pin.clone(), at)).await;
                        p2.set_enabled(true);
                        p2.clear();
                        // Left while the PIN was checked: nothing is turned on or off any more.
                        if !pgc.borrow().as_ref().is_some_and(in_front) {
                            return;
                        }
                        if r == PinResult::Locked {
                            // Asked again after the unlock.
                            p2.set_message(t("Enter your current PIN"), false);
                        } else if r == PinResult::Ok {
                            if verify_only {
                                do_finish(pin);
                            } else {
                                step.set(1);
                                p2.set_message(&intro, false);
                                p2.to_top();
                            }
                        } else {
                            p2.set_message(refused(r), true);
                            crate::haptic::haptic(crate::app_id(), crate::haptic::FIRM);
                            p2.to_top();
                            if lock::lockout_remaining() > 0 {
                                lockout_ticker(&p2);
                            }
                        }
                    });
                }
                1 => {
                    p.clear();
                    if lock::too_easy(&pin) {
                        p.set_message(t("Too easy to guess. Try a less obvious PIN."), true);
                        crate::haptic::haptic(crate::app_id(), crate::haptic::FIRM);
                        p.to_top();
                        return;
                    }
                    first.replace(pin);
                    step.set(2);
                    p.set_message(t("Enter the same PIN again"), false);
                    p.to_top();
                }
                _ => {
                    p.clear();
                    if pin != *first.borrow() {
                        first.borrow_mut().clear();
                        step.set(1);
                        p.set_message(t("The PINs didn't match. Start again."), true);
                        crate::haptic::haptic(crate::app_id(), crate::haptic::FIRM);
                        p.to_top();
                        return;
                    }
                    do_finish(pin);
                }
            }
        })
    };
    let p = pad(title, submit, None);
    p.keep_room(&[&intro, t("Too easy to guess. Try a less obvious PIN."), t("The PINs didn't match. Start again."), t("Couldn't save the PIN. Try again."), if verify_current && !verify_only { t("It isn't clear whether the new PIN was saved. Enter it again. Until that works, either PIN may open the app.") } else { "" }]);
    if verify_current {
        p.keep_room(&[&f("Too many tries. Try again in {seconds} s", &[("seconds", &99999)]), refused(PinResult::NoKeyring), t("This phone's keyring didn't answer, so the lock is still on. Try again.")]);
    }
    p.set_message(if verify_current { t("Enter your current PIN") } else { &intro }, false);
    pad_cell.replace(Some(p.clone()));
    let page = adw::NavigationPage::builder().title(title).child(&{
        let tv = adw::ToolbarView::new();
        tv.add_top_bar(&adw::HeaderBar::new());
        tv.set_content(Some(&still_page(&p.root)));
        tv
    }).build();
    page_cell.replace(Some(page.clone()));
    win.push(&page);
    p.root.grab_focus();
}

pub fn enable(win: &Window) {
    flow_page(win, t("Choose an app PIN"), f("At least {n} digits, different from your phone's PIN. If you forget it, the only way back in is to delete your library and settings and start again.", &[("n", &PIN_MIN)]), false, false, Rc::new(|pin, _| Box::pin(async move { rt::run(lock::set_up(pin)).await })));
}

pub fn change(win: &Window) {
    flow_page(win, t("Change app PIN"), f("At least {n} digits, different from your phone's PIN.", &[("n", &PIN_MIN)]), true, false, Rc::new(|pin, _| Box::pin(async move { rt::run(lock::change_pin(pin)).await })));
}

pub fn disable(win: &Window) {
    flow_page(win, t("Turn off app lock"), t("Enter your app PIN to turn the lock off.").into(), true, true, Rc::new(|_pin, at| Box::pin(async move {
        rt::run(lock::disable_since(at)).await
    })));
}

/// True while the page that shows now stays in front: a question to the reader belongs to that page, and ends with it.
pub fn page_stays(win: &Window) -> impl Fn() -> bool + 'static {
    let nav = win.nav().clone();
    let page = nav.visible_page();
    move || nav.visible_page() == page
}

/// The PIN before a finger can open the app: only who knows it decides that. `then` runs after the right one, with how
/// often the app had been locked before it was checked.
pub fn before_fingerprint(win: &Window, then: Rc<dyn Fn(u32)>) {
    flow_page(win, t("Unlock with fingerprint"), t("Enter your current PIN").into(), true, true, Rc::new(move |_pin, at| {
        // (After the page has closed.)
        gtk::glib::idle_add_local_once({
            let then = then.clone();
            move || then(at)
        });
        Box::pin(async { true })
    }));
}
