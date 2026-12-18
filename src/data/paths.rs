// SPDX-License-Identifier: GPL-3.0-only
//! Where LumenCtrl keeps things: everything private lives in ~/.local/share/lumenctrl (Android's
//! filesDir), temporary files in ~/.cache/lumenctrl, settings in ~/.config/lumenctrl.

use std::path::PathBuf;

fn ensure(p: PathBuf) -> PathBuf {
    let _ = std::fs::create_dir_all(&p);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o700));
    }
    p
}

/// Private app storage (the library, LUTs, presets).
pub fn files_dir() -> PathBuf {
    if let Ok(d) = crate::hook!("LUMENCTRL_DATA") {
        return ensure(PathBuf::from(d));
    }
    // Unit tests never touch the real library, whatever features they are built with (without
    // "testhooks" the hook above is off, and two tests wrote into the user's data folder).
    #[cfg(test)]
    {
        return ensure(std::env::var("LUMENCTRL_DATA").map(PathBuf::from).unwrap_or_else(|_| std::env::temp_dir().join(format!("lumenctrl-unit-{}", std::process::id()))));
    }
    #[allow(unreachable_code)]
    ensure(gtk::glib::user_data_dir().join("lumenctrl"))
}

/// The library: `<id>.img|.vid`, `.json`, `.meta.json`, `.versions.json`, `_thumb.jpg`,
/// `.ai-<mask>.png`, `.denoise.jpg`, `.rm-<id>.png`, `.music-<id>`.
pub fn library_dir() -> PathBuf {
    ensure(files_dir().join("library"))
}

pub fn luts_dir() -> PathBuf {
    ensure(files_dir().join("luts"))
}

pub fn cache_dir() -> PathBuf {
    ensure(gtk::glib::user_cache_dir().join("lumenctrl"))
}

pub fn config_dir() -> PathBuf {
    ensure(gtk::glib::user_config_dir().join("lumenctrl"))
}

/// The bundled AI models: next to the binary's share dir, in ~/.local/share/lumenctrl-models,
/// /usr/share/lumenctrl/models, or the source tree when run from it.
pub fn model_file(name: &str) -> Option<PathBuf> {
    let mut dirs: Vec<PathBuf> = vec![];
    if let Ok(d) = crate::hook!("LUMENCTRL_MODELS") {
        dirs.push(PathBuf::from(d));
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(bin) = exe.parent() {
            dirs.push(bin.join("../share/lumenctrl/models"));
            dirs.push(bin.join("models"));
        }
    }
    dirs.push(gtk::glib::user_data_dir().join("lumenctrl-models"));
    for d in gtk::glib::system_data_dirs() {
        dirs.push(d.join("lumenctrl/models"));
    }
    dirs.push(PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/data/models")));
    dirs.into_iter().map(|d| d.join(name)).find(|p| p.is_file())
}

/// Pictures/Lumen and Videos/Lumen, where exports are saved ("Save to gallery").
pub fn gallery_dir(video: bool) -> PathBuf {
    let base = if video {
        gtk::glib::user_special_dir(gtk::glib::UserDirectory::Videos).unwrap_or_else(|| gtk::glib::home_dir().join("Videos"))
    } else {
        gtk::glib::user_special_dir(gtk::glib::UserDirectory::Pictures).unwrap_or_else(|| gtk::glib::home_dir().join("Pictures"))
    };
    let d = base.join("Lumen");
    let _ = std::fs::create_dir_all(&d);
    d
}

/// A random lowercase hex id of `n` characters.
pub fn hex_id(n: usize) -> String {
    use rand::Rng;
    let mut r = rand::thread_rng();
    (0..n).map(|_| char::from_digit(r.gen_range(0..16), 16).unwrap()).collect()
}

/// A random UUID (v4) string.
pub fn uuid() -> String {
    let h = hex_id(32);
    format!("{}-{}-4{}-a{}-{}", &h[0..8], &h[8..12], &h[13..16], &h[17..20], &h[20..32])
}

/// Writes through a temporary file and a rename, so a crash never leaves half a file.
pub fn write_atomic(path: &std::path::Path, bytes: &[u8]) -> std::io::Result<()> {
    let tmp = path.with_extension(format!("{}.tmp", path.extension().and_then(|e| e.to_str()).unwrap_or("")));
    write_private(&tmp, bytes)?;
    std::fs::rename(&tmp, path)
}

/// Writes a file only you can read (0600): the library's photos, edits and settings are yours.
pub fn write_private(path: &std::path::Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    let mut f = std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(path)?;
    f.write_all(bytes)
}
