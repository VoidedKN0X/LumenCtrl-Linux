// SPDX-License-Identifier: GPL-3.0-only
//! The library (ui/LibraryScreen.kt). PLACEHOLDER from the base commit: replaced by the library work.

use crate::ui::window::Window;

pub fn page(win: &Window) -> adw::NavigationPage {
    let _ = win;
    adw::NavigationPage::builder().title("LumenCtrl").tag("library").child(&gtk::Label::new(Some("LumenCtrl"))).build()
}
