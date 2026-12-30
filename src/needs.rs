// SPDX-License-Identifier: GPL-3.0-only
//! What LumenCtrl can only do with a package that doesn't come with it: which one, in plain words.

use gtk::gio::prelude::VfsExt;

use crate::i18n::f;

/// "[what] needs the package …, which isn't installed." [what]: a name that is the same in every language, or t().
pub fn package(what: &str, package: &str) -> String {
    f("{what} needs the package {package}, which isn't installed", &[("what", &what), ("package", &package)])
}

/// The picture formats that can't be saved here, each with the package that adds it.
pub fn save_formats() -> Vec<String> {
    use crate::media::encode::ExportFormat as F;
    [(F::Heic, "HEIC", "libheif-x265"), (F::Avif, "AVIF", "libheif-aom")].into_iter().filter(|(f, ..)| !f.available()).map(|(_, n, p)| package(n, p)).collect()
}

/// The package that reads this kind of picture, when GTK's picture loader (glycin) has nothing for it here.
pub fn loader(name: &str) -> Option<&'static str> {
    let (package, conf) = match name {
        "HEIC" | "AVIF" => ("glycin-heif", "glycin-heif.conf"),
        _ => return None,
    };
    let mut dirs = gtk::glib::system_data_dirs();
    dirs.push(gtk::glib::user_data_dir());
    let there = dirs.iter().filter_map(|d| std::fs::read_dir(d.join("glycin-loaders")).ok()).flatten().flatten().any(|v| v.path().join("conf.d").join(conf).exists());
    (!there).then_some(package)
}

/// A camera's USB modes that can't be reached here: (mode, the package of GVfs that does it).
pub fn camera_modes() -> Vec<(&'static str, &'static str)> {
    let has = gtk::gio::Vfs::default().supported_uri_schemes();
    [("PTP", "gvfs-gphoto2", "gphoto2"), ("MTP", "gvfs-mtp", "mtp")].into_iter().filter(|(_, _, s)| !has.iter().any(|h| h == s)).map(|(m, p, _)| (m, p)).collect()
}
