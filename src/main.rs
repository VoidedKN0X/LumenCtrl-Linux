// SPDX-License-Identifier: GPL-3.0-only
//! LumenCtrl for Linux phones: a private, offline photo and video editor, on GTK4/libadwaita.
//! Every change is non-destructive, AI masks, AI Denoise and HDR run on the phone, and it never
//! goes online.

/// A test or debug hook from the environment (`<APP>_TAB`, …): only in builds with the
/// `testhooks` feature; release builds don't read (or contain) them.
#[macro_export]
macro_rules! hook {
    ($name:literal) => {{
        #[cfg(feature = "testhooks")]
        let v = std::env::var($name);
        #[cfg(not(feature = "testhooks"))]
        let v: ::std::result::Result<String, ::std::env::VarError> = Err(std::env::VarError::NotPresent);
        v
    }};
}

/// Forgets a test hook once it has been used (testhooks builds only).
#[macro_export]
macro_rules! unhook {
    ($name:literal) => {{
        #[cfg(feature = "testhooks")]
        unsafe {
            std::env::remove_var($name)
        };
    }};
}

mod plain;
mod ai;
mod data;
mod edit;
mod haptic;
mod i18n;
// (Shared: each app uses the part it needs.)
#[allow(dead_code)]
mod intact;
mod picsize;
mod img;
mod media;
mod model;
mod needs;
mod render;
mod rt;
mod saved;
mod theme;
mod ui;
mod video;

use adw::prelude::*;
use gtk::{gio, glib};

pub const APP_ID: &str = "com.vknxworks.LumenCtrl";

/// LUMENCTRL_TEST=1 runs a separate test instance: its own app ID and keyring items, so it never
/// talks to a running LumenCtrl (point XDG_CONFIG_HOME, XDG_DATA_HOME and XDG_CACHE_HOME elsewhere too).
pub fn app_id() -> &'static str {
    if crate::hook!("LUMENCTRL_TEST").as_deref() == Ok("1") { "com.vknxworks.LumenCtrl.Test" } else { APP_ID }
}

fn main() -> glib::ExitCode {
    // The main thread owns the main context from here on: a thread that is ready before run() starts would take it otherwise, and the app wouldn't open.
    let context = gtk::glib::MainContext::default();
    let _main = context.acquire();
    data::guard::harden_process();
    let _ = rt::rt();
    // How the lock's file is, before anything is written.
    data::lock::init();
    // "Forgot PIN?" that was cut off is finished before anything shows.
    if data::reset::pending() {
        rt::rt().block_on(data::reset::run());
    }
    // The app lock's state in the keyring and in the app's files are brought in line, off the start
    // path (it asks the keyring). A lock that was taken off by deleting a file comes back on.
    std::thread::spawn(|| {
        let turned_on = data::lock::reconcile();
        gtk::glib::MainContext::default().invoke(move || ui::lock::settled(turned_on));
    });
    let _ = video::init();
    gio::resources_register_include!("lumenctrl.gresource").expect("bundled resources");
    // HANDLES_OPEN: "Open with" and a gallery's "Edit" hand files over as arguments.
    let app = adw::Application::builder().application_id(app_id()).flags(gio::ApplicationFlags::HANDLES_OPEN).build();
    app.connect_startup(|app| {
        // The phone locks its screen or goes to sleep: LumenCtrl locks with it.
        data::guard::on_screen_lock(|| {
            if data::lock::enabled() {
                match ui::window::Window::current() {
                    Some(w) => w.show_lock(),
                    None => data::lock::lock(),
                }
            }
        });
        #[cfg(feature = "testhooks")]
        ui::soak::font("LUMENCTRL_TEST_FONT");
        if let Some(display) = gtk::gdk::Display::default() {
            gtk::IconTheme::for_display(&display).add_resource_path("/com/vknxworks/LumenCtrl/icons");
        }
        let s = data::settings::Settings::load();
        // "Colour from wallpaper": the tones come from Phosh's accent colour instead of LumenCtrl's own.
        theme::init("/com/vknxworks/LumenCtrl", &s.theme, s.accent as usize, ui::settings::system_accent());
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
        // Locked before it's on the screen again, not once it is.
        if data::lock::needs_unlock() {
            w.show_lock();
        }
        w.present();
        return w;
    }
    let win = ui::window::Window::new(app);
    win.present();
    win.start();
    win
}
