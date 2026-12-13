// SPDX-License-Identifier: GPL-3.0-only
//! LumenCtrl for Linux phones: a private, offline photo and video editor, on GTK4/libadwaita.
//! Every change is non-destructive, AI masks, AI Denoise and HDR run on the phone, and it never
//! goes online.

mod ai;
mod data;
mod edit;
mod i18n;
mod img;
mod media;
mod model;
mod render;
mod rt;
mod theme;
mod ui;
mod video;

use adw::prelude::*;
use gtk::{gio, glib};

pub const APP_ID: &str = "com.vknxworks.LumenCtrl";

fn main() -> glib::ExitCode {
    let _ = rt::rt();
    let _ = video::init();
    gio::resources_register_include!("lumenctrl.gresource").expect("bundled resources");
    // HANDLES_OPEN: "Open with" and a gallery's "Edit" hand files over as arguments.
    let app = adw::Application::builder().application_id(APP_ID).flags(gio::ApplicationFlags::HANDLES_OPEN).build();
    app.connect_startup(|app| {
        if let Some(display) = gtk::gdk::Display::default() {
            gtk::IconTheme::for_display(&display).add_resource_path("/com/vknxworks/LumenCtrl/icons");
        }
        let s = data::settings::Settings::load();
        theme::init("/com/vknxworks/LumenCtrl", &s.theme);
        theme::set_accent(s.accent as usize);
        // "Colour from wallpaper": libadwaita's accent (Phosh's accent setting) instead of the Ctrl one.
        if ui::settings::system_accent() {
            theme::set_options(true, false);
        }
        let quit = gio::SimpleAction::new("quit", None);
        let a = app.clone();
        quit.connect_activate(move |_, _| a.quit());
        app.add_action(&quit);
        app.set_accels_for_action("app.quit", &["<Ctrl>q"]);
    });
    app.connect_activate(|app| {
        window(app);
    });
    app.connect_open(|app, files, hint| {
        let w = window(app);
        let paths: Vec<std::path::PathBuf> = files.iter().filter_map(|f| f.path()).collect();
        // Files on the command line, "Open with" and a gallery's "Edit" (hint "edit") all arrive here:
        // they are imported once the app is unlocked, and the first one opens in its editor.
        let _ = hint;
        w.open_files(paths, true);
    });
    app.run()
}

fn window(app: &adw::Application) -> ui::window::Window {
    if let Some(w) = ui::window::Window::current() {
        w.present();
        return w;
    }
    let win = ui::window::Window::new(app);
    win.present();
    win.start();
    win
}
