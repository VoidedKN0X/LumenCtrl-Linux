// SPDX-License-Identifier: GPL-3.0-only
//! The Ctrl building blocks (Ctrl.kt, Ui.kt): grouped rows, switches, choices, cards, chips,
//! dialogs and bottom sheets, on libadwaita.

use adw::prelude::*;
use gtk::glib;

use crate::i18n::t;

pub fn label(text: &str, classes: &[&str]) -> gtk::Label {
    let l = gtk::Label::builder().label(text).wrap(true).wrap_mode(gtk::pango::WrapMode::WordChar).xalign(0.0).build();
    for c in classes {
        l.add_css_class(c);
    }
    l
}

pub fn vbox(spacing: i32) -> gtk::Box {
    gtk::Box::new(gtk::Orientation::Vertical, spacing)
}

pub fn hbox(spacing: i32) -> gtk::Box {
    gtk::Box::new(gtk::Orientation::Horizontal, spacing)
}

/// A page's scrolling column, clamped to a readable width, with room for the tab bar.
pub fn scrolled(child: &impl IsA<gtk::Widget>) -> gtk::ScrolledWindow {
    let clamp = adw::Clamp::builder().maximum_size(640).child(child).build();
    gtk::ScrolledWindow::builder().hscrollbar_policy(gtk::PolicyType::Never).vexpand(true).child(&clamp).build()
}

pub fn clear(b: &gtk::Box) {
    while let Some(c) = b.first_child() {
        b.remove(&c);
        crate::ui::release::removed(&c);
    }
}

fn icon(row: &adw::ActionRow, name: Option<&str>, class: Option<&str>) {
    if let Some(n) = name {
        let i = gtk::Image::from_icon_name(n);
        if let Some(c) = class {
            i.add_css_class(c);
        }
        row.add_prefix(&i);
    }
}

/// A row: title, subtitle, optional icon; [on] makes it tappable (with a chevron when [chevron]).
pub fn row(title: &str, subtitle: Option<&str>, icon_name: Option<&str>) -> adw::ActionRow {
    let r = adw::ActionRow::builder().title(glib::markup_escape_text(title)).use_markup(true).build();
    r.set_title_lines(0);
    if let Some(s) = subtitle.filter(|s| !s.is_empty()) {
        r.set_subtitle(&glib::markup_escape_text(s));
        r.set_subtitle_lines(0);
    }
    icon(&r, icon_name, None);
    r
}

pub fn nav_row(title: &str, subtitle: Option<&str>, icon_name: Option<&str>, on: impl Fn() + 'static) -> adw::ActionRow {
    let r = row(title, subtitle, icon_name);
    r.set_activatable(true);
    r.add_suffix(&gtk::Image::from_icon_name("go-next-symbolic"));
    r.connect_activated(move |_| on());
    r
}

/// A switch row that only calls [on] when the user flips it (not when set from code).
pub fn switch_row(title: &str, subtitle: Option<&str>, icon_name: Option<&str>, active: bool, on: impl Fn(bool) + 'static) -> adw::SwitchRow {
    let r = adw::SwitchRow::builder().title(glib::markup_escape_text(title)).active(active).build();
    r.set_title_lines(0);
    if let Some(s) = subtitle.filter(|s| !s.is_empty()) {
        r.set_subtitle(&glib::markup_escape_text(s));
        r.set_subtitle_lines(0);
    }
    if let Some(n) = icon_name {
        r.add_prefix(&gtk::Image::from_icon_name(n));
    }
    r.connect_active_notify(move |r| {
        if r.widget_name() != "quiet" {
            crate::haptic::haptic(crate::app_id(), if r.is_active() { crate::haptic::ON } else { crate::haptic::OFF });
            on(r.is_active());
        }
    });
    r
}

/// Letters in one line of an opened choice. The list's height is worked out before its width is known, so
/// a name that needs two lines has to need them from the start, or the last one is cut off.
const LIST_CHARS: i32 = 22;

/// A choice from a list (GroupChoice): shows the current one, picks from a popover list.
pub fn choice_row<T: Clone + PartialEq + 'static>(title: &str, options: Vec<(T, String)>, selected: Option<T>, icon_name: Option<&str>, on: impl Fn(T) + 'static) -> adw::ComboRow {
    let names: Vec<&str> = options.iter().map(|(_, n)| n.as_str()).collect();
    let model = gtk::StringList::new(&names);
    let r = adw::ComboRow::builder().title(glib::markup_escape_text(title)).model(&model).use_subtitle(true).build();
    r.set_title_lines(0);
    r.set_subtitle_lines(0);
    // (The first value isn't put there by itself. This subtitle is plain text, not markup as the title is.)
    let said = |r: &adw::ComboRow, name: Option<&(T, String)>| r.set_subtitle(name.map_or("", |(_, n)| n));
    // The list with every name whole (the row's own cuts them off at large text).
    let factory = gtk::SignalListItemFactory::new();
    let row = r.downgrade();
    factory.connect_bind(move |_, i| {
        let Some(i) = i.downcast_ref::<gtk::ListItem>() else { return };
        let Some(name) = i.item().and_downcast::<gtk::StringObject>() else { return };
        let b = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        b.append(&gtk::Label::builder().label(name.string()).xalign(0.0).hexpand(true).wrap(true).width_chars(LIST_CHARS.min(name.string().chars().count() as i32)).max_width_chars(LIST_CHARS).build());
        let check = gtk::Image::from_icon_name("object-select-symbolic");
        if let Some(r) = row.upgrade() {
            let at = i.position();
            r.bind_property("selected", &check, "opacity").transform_to(move |_, n: u32| Some(if n == at { 1.0f64 } else { 0.0 })).sync_create().build();
        }
        b.append(&check);
        i.set_child(Some(&b));
    });
    r.set_list_factory(Some(&factory));
    if let Some(n) = icon_name {
        r.add_prefix(&gtk::Image::from_icon_name(n));
    }
    let idx = selected.and_then(|s| options.iter().position(|(v, _)| *v == s)).unwrap_or(gtk::INVALID_LIST_POSITION as usize);
    r.set_selected(idx as u32);
    said(&r, options.get(idx));
    r.connect_selected_notify(move |r| {
        said(r, options.get(r.selected() as usize));
        if let Some((v, _)) = options.get(r.selected() as usize) {
            on(v.clone());
        }
    });
    r
}

pub fn button(text: &str, icon_name: Option<&str>, on: impl Fn(&gtk::Button) + 'static) -> gtk::Button {
    let b = match icon_name {
        Some(i) => {
            let c = adw::ButtonContent::builder().can_shrink(true).label(text).icon_name(i).can_shrink(true).build();
            gtk::Button::builder().child(&c).build()
        }
        None => gtk::Button::with_label(text),
    };
    b.connect_clicked(on);
    b
}

/// The words of a button with an icon stay whole with large text: smaller when they don't fit beside what else is in the
/// row (`outer`, as in [crate::ui::fit::number]), or with 0 on more lines. Without it they ended in "…".
pub fn whole_words(b: &gtk::Button, outer: i32) {
    let Some(c) = b.child().and_downcast::<adw::ButtonContent>() else { return };
    c.set_can_shrink(false);
    if outer == 0 {
        return crate::ui::fit::button(b);
    }
    fn label(w: &gtk::Widget) -> Option<gtk::Label> {
        if let Some(l) = w.downcast_ref::<gtk::Label>() {
            return Some(l.clone());
        }
        let mut c = w.first_child();
        while let Some(x) = c {
            if let Some(l) = label(&x) {
                return Some(l);
            }
            c = x.next_sibling();
        }
        None
    }
    if let Some(l) = label(c.upcast_ref()) {
        crate::ui::fit::number(&l, outer);
    }
}

pub fn flat(text: &str, on: impl Fn(&gtk::Button) + 'static) -> gtk::Button {
    let b = gtk::Button::builder().label(text).css_classes(["flat"]).build();
    b.connect_clicked(on);
    b
}

/// The buttons of a question show their whole text, on two lines when it's long in large text.
fn whole_buttons(w: &gtk::Widget) {
    if let Some(l) = w.downcast_ref::<gtk::Button>().and_then(|b| b.child()).and_downcast::<gtk::Label>() {
        l.set_ellipsize(gtk::pango::EllipsizeMode::None);
        l.set_wrap(true);
        l.set_justify(gtk::Justification::Center);
        // (The dialog counts with one line: the room for a second one is asked for when its width is known.)
        l.add_tick_callback(|l, _| {
            if l.width() == 0 {
                return glib::ControlFlow::Continue;
            }
            l.set_height_request(l.measure(gtk::Orientation::Vertical, l.width()).1);
            glib::ControlFlow::Break
        });
        return;
    }
    let mut c = w.first_child();
    while let Some(ch) = c {
        whole_buttons(&ch);
        c = ch.next_sibling();
    }
}

/// A confirmation dialog (ConfirmDialog in Ui.kt).
pub fn confirm(parent: &impl IsA<gtk::Widget>, title: &str, body: &str, confirm_label: &str, danger: bool, on: impl Fn() + 'static) {
    let d = adw::AlertDialog::new(Some(title), Some(body));
    d.add_responses(&[("cancel", t("Cancel")), ("ok", confirm_label)]);
    d.set_response_appearance("ok", if danger { adw::ResponseAppearance::Destructive } else { adw::ResponseAppearance::Suggested });
    d.set_default_response(Some("cancel"));
    d.connect_response(None, move |_, r| {
        if r == "ok" {
            on();
        }
    });
    d.connect_map(|d| whole_buttons(d.upcast_ref()));
    d.present(Some(parent));
    auto_respond(&d);
}

/// A bottom sheet on the phone (CtrlSheet): a dialog with a title and scrolling content.
pub fn sheet(parent: &impl IsA<gtk::Widget>, title: &str, content: &impl IsA<gtk::Widget>) -> adw::Dialog {
    let tv = adw::ToolbarView::new();
    let hb = adw::HeaderBar::new();
    hb.set_title_widget(Some(&adw::WindowTitle::new(title, "")));
    tv.add_top_bar(&hb);
    let s = gtk::ScrolledWindow::builder().hscrollbar_policy(gtk::PolicyType::Never).propagate_natural_height(true).child(content).build();
    tv.set_content(Some(&s));
    let d = adw::Dialog::builder().child(&tv).content_width(480).build();
    // The scroller asks for the height of texts on one long line: on a phone, where they wrap, the
    // last line was hidden. Measured at the sheet's real width instead.
    {
        let (parent, content) = (parent.clone().upcast::<gtk::Widget>(), content.clone().upcast::<gtk::Widget>());
        // (Again when the phone is turned: the height it had upright is more than there is on its side.)
        crate::ui::fit::when_sized(&s, move |s, _| {
            let (w, h) = (parent.width().min(480), parent.height());
            if w > 0 {
                let need = content.measure(gtk::Orientation::Vertical, w).1;
                s.set_min_content_height(need.min(h - 160).max(-1));
            }
        });
    }
    d.present(Some(parent));
    d
}

/// For checking flows on a device: LUMENCTRL_AUTO=ok answers the next dialog with "ok" after 3 seconds.
pub fn auto_respond(d: &adw::AlertDialog) {
    if crate::hook!("LUMENCTRL_AUTO").as_deref() != Ok("ok") {
        return;
    }
    crate::unhook!("LUMENCTRL_AUTO");
    let d = d.clone();
    glib::timeout_add_local_once(std::time::Duration::from_secs(3), move || {
        d.emit_by_name::<()>("response", &[&"ok"]);
        d.close();
    });
}

/// Smaller letters when the widest word of `l` is wider than `room`.
pub fn word_fits(l: &gtk::Label, room: i32) {
    l.set_attributes(None);
    l.set_wrap_mode(gtk::pango::WrapMode::Word);
    let mut scale = 1.0;
    for _ in 0..3 {
        let word = l.measure(gtk::Orientation::Horizontal, -1).0;
        if word <= room || room <= 0 {
            break;
        }
        scale = f64::max(scale * room as f64 / word as f64 * 0.98, 0.65);
        let small = gtk::pango::AttrList::new();
        small.insert(gtk::pango::AttrFloat::new_scale(scale));
        l.set_attributes(Some(&small));
    }
    l.set_wrap_mode(gtk::pango::WrapMode::WordChar);
}

/// The name in the tab bar's pill: smaller letters when the bar, with the icons beside it, would be wider than the window.
pub fn tab_fits(bar: &gtk::Box, name: &gtk::Label) {
    let bar = bar.downgrade();
    crate::ui::fit::when_sized(name, move |l, width| {
        let Some(bar) = bar.upgrade() else { return };
        l.set_attributes(None);
        l.set_ellipsize(gtk::pango::EllipsizeMode::None);
        let wide = |w: &gtk::Widget| w.measure(gtk::Orientation::Horizontal, -1).0;
        word_fits(l, width - 24 - (wide(bar.upcast_ref()) - wide(l.upcast_ref())));
        l.set_ellipsize(gtk::pango::EllipsizeMode::End);
    });
}

/// A row for a whole number: one that can't be is said below its title, and the last good one stays saved.
pub fn says_range(row: &adw::SpinRow) -> crate::ui::number::Field<adw::SpinRow> {
    let field = crate::ui::number::guard(row, 1);
    // (The row is no number field itself: it holds one.)
    if let Some(spin) = row.delegate().and_downcast::<gtk::SpinButton>() {
        crate::ui::passing::by(&spin);
    }
    // (GTK takes a typed number over only when the cursor leaves the field: closing the app before that lost it.)
    let take = {
        let (n, r) = (field.clone(), row.downgrade());
        move || {
            if let (Some(v), Some(r)) = (n.number(), r.upgrade())
                && r.value() != v
            {
                r.set_value(v);
            }
        }
    };
    let t = take.clone();
    row.connect_unmap(move |_| t());
    let typed = std::rc::Rc::new(std::cell::Cell::new(0u32));
    let (n, r, usual) = (field.clone(), row.downgrade(), row.subtitle().unwrap_or_default());
    field.on_change(move || {
        if let Some(r) = r.upgrade() {
            let a = r.adjustment();
            let range = crate::i18n::f("A number from {lowest} to {highest}", &[("lowest", &(a.lower() as i64)), ("highest", &(a.upper() as i64))]);
            r.set_subtitle(if n.number().is_some() { &usual } else { &range });
            // (Once typing has stopped: "500" isn't 5 first.)
            typed.set(typed.get().wrapping_add(1));
            let (now, typed, take) = (typed.get(), typed.clone(), take.clone());
            let (n, r) = (n.clone(), r.downgrade());
            gtk::glib::timeout_add_local_once(std::time::Duration::from_millis(700), move || {
                // (Written as the field writes it, else the text would change under the cursor: "05" waits until it leaves.)
                if typed.get() == now && n.number().is_some_and(|v| n.typed() == v.to_string()) && r.upgrade().is_some_and(|r| r.is_mapped()) {
                    take();
                }
            });
        }
    });
    field
}
