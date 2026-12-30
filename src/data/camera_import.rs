// SPDX-License-Identifier: GPL-3.0-only
//! USB camera import over PTP/MTP (data/CameraImport.kt). Android talks PTP itself through
//! android.mtp; on Linux GVfs does that (gvfs-gphoto2 for PTP cameras, gvfs-mtp for MTP devices),
//! and LumenCtrl only reads the `gphoto2://` and `mtp://` locations it offers through GIO. No
//! network, no extra library.
//!
//! - Main thread (GVolumeMonitor isn't thread-safe): `cameras()`, `mount()`, `CameraWatcher`
//!   (Android offers the import when a camera is plugged in).
//! - Worker threads (plain blocking GIO calls): `list_photos()`, `thumbnail()`, `download()`,
//!   `import_selected()`.
//!
//! "Already imported" is decided as on Android: a file on the card whose name and size match a
//! photo in the library (`Catalog::imported_keys`); those start unselected.

use std::collections::HashSet;
use std::io::{Read, Write};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

use gtk::gio;
use gtk::gio::prelude::*;
use gtk::glib;

use crate::data::catalog::{Catalog, media};
use crate::data::paths;
use crate::i18n::t;
use crate::img::Rgba;

const THUMB_MAX: u32 = 512;
/// Folder depth walked below a camera's root (storage / DCIM / 100CANON / file).
const MAX_DEPTH: u32 = 8;
/// Largest camera thumbnail read (they are a few KB to a few hundred KB).
const THUMB_BYTES_MAX: u64 = 4 << 20;
/// Without an embedded thumbnail, JPEGs up to this size are read whole for a preview.
const DECODE_WHOLE_MAX: i64 = 4 << 20;

pub const RAW_EXT: [&str; 16] = ["dng", "cr2", "cr3", "nef", "nrw", "arw", "srf", "sr2", "raf", "orf", "rw2", "pef", "srw", "x3f", "3fr", "iiq"];
pub const PHOTO_EXT: [&str; 9] = ["jpg", "jpeg", "heic", "heif", "hif", "png", "tif", "tiff", "webp"];
/// Camera movies (Android lists photos only; LumenCtrl for Linux imports videos too).
pub const VIDEO_EXT: [&str; 8] = ["mp4", "mov", "m4v", "3gp", "mts", "m2ts", "avi", "mkv"];

/// A photo or video on the connected camera's card.
#[derive(Clone, Debug, PartialEq)]
pub struct CamPhoto {
    /// Its GIO location (stands in for Android's MTP object handle).
    pub uri: String,
    pub name: String,
    pub bytes: i64,
    /// Ms since 1970 (the camera's file time), 0 when unknown.
    pub taken_at: i64,
    pub raw: bool,
    pub video: bool,
    pub already_imported: bool,
}

/// A connected camera or phone, as GVfs sees it.
#[derive(Clone, Debug)]
pub struct Camera {
    pub label: String,
    /// Where its files are once mounted (`gphoto2://…/` or `mtp://…/`); None until then.
    pub root: Option<String>,
    volume: Option<gio::Volume>,
}

impl Camera {
    pub fn is_mounted(&self) -> bool {
        self.root.is_some()
    }
}

fn is_camera_uri(uri: &str) -> bool {
    uri.starts_with("gphoto2://") || uri.starts_with("mtp://")
}

fn label_or_default(name: String) -> String {
    if name.trim().is_empty() { t("USB camera").to_string() } else { name }
}

/// Connected cameras (PTP) and MTP devices, mounted or not. Main thread only.
pub fn cameras() -> Vec<Camera> {
    // Test builds: LUMENCTRL_TEST_CAMERA=<file address of a folder> is a camera with that folder on its card.
    if let Ok(root) = crate::hook!("LUMENCTRL_TEST_CAMERA") {
        return vec![Camera { label: crate::hook!("LUMENCTRL_TEST_CAMERA_NAME").unwrap_or_else(|_| "Example Camera".into()), root: Some(root), volume: None }];
    }
    let vm = gio::VolumeMonitor::get();
    let mut out: Vec<Camera> = vec![];
    for m in vm.mounts() {
        let uri = m.root().uri().to_string();
        if is_camera_uri(&uri) {
            out.push(Camera { label: label_or_default(m.name().to_string()), root: Some(uri), volume: m.volume() });
        }
    }
    for v in vm.volumes() {
        let Some(act) = v.activation_root() else { continue };
        let uri = act.uri().to_string();
        if !is_camera_uri(&uri) || v.get_mount().is_some() {
            continue;
        }
        if out.iter().any(|c| c.root.as_deref() == Some(uri.as_str())) {
            continue;
        }
        out.push(Camera { label: label_or_default(v.name().to_string()), root: None, volume: Some(v) });
    }
    out
}

/// Mounts a camera (GVfs claims it from the USB bus); `done` gets its root. Main thread only.
pub fn mount(cam: &Camera, done: impl FnOnce(Result<String, String>) + 'static) {
    if let Some(r) = &cam.root {
        done(Ok(r.clone()));
        return;
    }
    let Some(v) = cam.volume.clone() else {
        done(Err(t("Couldn't open the camera. Set it to PTP or MTP mode and try again.").to_string()));
        return;
    };
    let v2 = v.clone();
    v.mount(gio::MountMountFlags::NONE, gio::MountOperation::NONE, gio::Cancellable::NONE, move |r| match r {
        Ok(()) => match v2.get_mount() {
            Some(m) => done(Ok(m.root().uri().to_string())),
            None => match v2.activation_root() {
                Some(a) => done(Ok(a.uri().to_string())),
                None => done(Err(t("Couldn't open the camera. Set it to PTP or MTP mode and try again.").to_string())),
            },
        },
        Err(e) => done(Err(e.message().to_string())),
    });
}

/// Calls `on_change(plugged_in)` when a camera or MTP device comes or goes, so the UI can offer
/// the import on plug-in. Main thread only; stops when dropped.
pub struct CameraWatcher {
    monitor: gio::VolumeMonitor,
    handlers: Vec<glib::SignalHandlerId>,
}

impl CameraWatcher {
    pub fn new(on_change: impl Fn(bool) + 'static) -> CameraWatcher {
        let monitor = gio::VolumeMonitor::get();
        let f = std::rc::Rc::new(on_change);
        let mut handlers = vec![];
        let g = f.clone();
        handlers.push(monitor.connect_mount_added(move |_, m| {
            if is_camera_uri(&m.root().uri()) {
                g(true)
            }
        }));
        let g = f.clone();
        handlers.push(monitor.connect_mount_removed(move |_, m| {
            if is_camera_uri(&m.root().uri()) {
                g(false)
            }
        }));
        let g = f.clone();
        handlers.push(monitor.connect_volume_added(move |_, v| {
            if v.activation_root().is_some_and(|a| is_camera_uri(&a.uri())) {
                g(true)
            }
        }));
        let g = f;
        handlers.push(monitor.connect_volume_removed(move |_, v| {
            if v.activation_root().is_some_and(|a| is_camera_uri(&a.uri())) {
                g(false)
            }
        }));
        CameraWatcher { monitor, handlers }
    }
}

impl Drop for CameraWatcher {
    fn drop(&mut self) {
        for h in self.handlers.drain(..) {
            self.monitor.disconnect(h);
        }
    }
}

// ------------------------------------------------------------------------------------------ worker side

fn ext_of(name: &str) -> String {
    name.rsplit_once('.').map(|(_, e)| e.to_lowercase()).unwrap_or_default()
}

const ATTRS: &str = "standard::name,standard::display-name,standard::type,standard::size,standard::is-hidden,time::modified";

/// Lists the photos (and videos) on the camera, newest first. Where a storage has a DCIM folder
/// only that is walked (phones over MTP hold much more). `is_imported(name, bytes)` checks
/// against the library. Call from a worker thread.
pub fn list_photos(root: &str, is_imported: &dyn Fn(&str, i64) -> bool, cancel: &AtomicBool) -> Vec<CamPhoto> {
    let mut out = vec![];
    walk(&gio::File::for_uri(root), 0, is_imported, cancel, &mut out);
    out.sort_by(|a, b| b.taken_at.cmp(&a.taken_at));
    out
}

fn children(dir: &gio::File) -> Vec<gio::FileInfo> {
    let Ok(en) = dir.enumerate_children(ATTRS, gio::FileQueryInfoFlags::NONE, gio::Cancellable::NONE) else { return vec![] };
    en.filter_map(|i| i.ok()).collect()
}

fn walk(dir: &gio::File, depth: u32, is_imported: &dyn Fn(&str, i64) -> bool, cancel: &AtomicBool, out: &mut Vec<CamPhoto>) {
    if depth > MAX_DEPTH || cancel.load(Ordering::Relaxed) {
        return;
    }
    let list = children(dir);
    // Near the top (the device, its storages), a DCIM folder is where the camera keeps its pictures.
    if depth <= 1 {
        if let Some(dcim) = list.iter().find(|i| i.file_type() == gio::FileType::Directory && i.name().to_string_lossy().eq_ignore_ascii_case("DCIM")) {
            walk(&dir.child(dcim.name()), depth + 1, is_imported, cancel, out);
            return;
        }
    }
    for i in list {
        if cancel.load(Ordering::Relaxed) {
            return;
        }
        let child = dir.child(i.name());
        match i.file_type() {
            gio::FileType::Directory | gio::FileType::Mountable => {
                if !i.is_hidden() {
                    walk(&child, depth + 1, is_imported, cancel, out);
                }
            }
            gio::FileType::Regular => {
                let name = {
                    let d = i.display_name().to_string();
                    if d.is_empty() { i.name().to_string_lossy().to_string() } else { d }
                };
                let ext = ext_of(&name);
                let raw = RAW_EXT.contains(&ext.as_str());
                let video = VIDEO_EXT.contains(&ext.as_str());
                if !(raw || video || PHOTO_EXT.contains(&ext.as_str())) {
                    continue;
                }
                let bytes = i.size();
                let taken_at = i.modification_date_time().map(|d| d.to_unix() * 1000).unwrap_or(0);
                out.push(CamPhoto { uri: child.uri().to_string(), name: name.clone(), bytes, taken_at, raw, video, already_imported: is_imported(&name, bytes) });
            }
            _ => {}
        }
    }
}

/// Reads at most `max` bytes of a GIO stream.
fn read_stream(s: gio::InputStream, max: u64) -> Option<Vec<u8>> {
    let mut v = vec![];
    s.into_read().take(max).read_to_end(&mut v).ok()?;
    Some(v)
}

/// A small preview: the camera's own thumbnail (GVfs `preview::icon`, from PTP GetThumb), else
/// the thumbnail embedded in the file's EXIF, else (small JPEGs) the picture itself. Decoded with
/// its size checked first, so a bogus one can't use up the memory. Worker thread.
pub fn thumbnail(uri: &str) -> Option<Rgba> {
    let f = gio::File::for_uri(uri);
    if let Ok(info) = f.query_info("preview::icon,standard::size", gio::FileQueryInfoFlags::NONE, gio::Cancellable::NONE) {
        if let Some(icon) = info.attribute_object("preview::icon").and_then(|o| o.downcast::<gio::LoadableIcon>().ok()) {
            if let Some(b) = icon.load(THUMB_MAX as i32, gio::Cancellable::NONE).ok().and_then(|(s, _)| read_stream(s, THUMB_BYTES_MAX)) {
                if let Some(p) = decode_small_jpeg(&b) {
                    return Some(p);
                }
            }
        }
    }
    let head = read_stream(f.read(gio::Cancellable::NONE).ok()?.upcast(), 512 * 1024)?;
    if let Some(start) = media::find_tiff(&head) {
        if let Some((o, l)) = media::Exif::from_tiff(start, &head).and_then(|e| e.thumb) {
            if let Some(p) = head.get(o..o + l).and_then(decode_small_jpeg) {
                return Some(p);
            }
        }
    }
    let size = f.query_info("standard::size", gio::FileQueryInfoFlags::NONE, gio::Cancellable::NONE).map(|i| i.size()).unwrap_or(i64::MAX);
    if head.starts_with(&[0xFF, 0xD8]) && size <= DECODE_WHOLE_MAX {
        let all = if size as usize <= head.len() { head } else { read_stream(f.read(gio::Cancellable::NONE).ok()?.upcast(), DECODE_WHOLE_MAX as u64)? };
        return decode_small_jpeg(&all);
    }
    None
}

/// Decodes a JPEG and scales it down by powers of two until its long edge is under 2 x 512
/// (BitmapFactory's inSampleSize, as Android does).
fn decode_small_jpeg(b: &[u8]) -> Option<Rgba> {
    use zune_jpeg::zune_core::colorspace::ColorSpace;
    use zune_jpeg::zune_core::options::DecoderOptions;
    let opts = DecoderOptions::default().jpeg_set_out_colorspace(ColorSpace::RGBA).set_max_width(12000).set_max_height(12000);
    let mut d = zune_jpeg::JpegDecoder::new_with_options(b, opts);
    d.decode_headers().ok()?;
    let (w, h) = d.dimensions()?;
    if w == 0 || h == 0 {
        return None;
    }
    let px = d.decode().ok()?;
    if px.len() != w * h * 4 {
        return None;
    }
    let pic = Rgba { w: w as u32, h: h as u32, px };
    let mut sample = 1;
    while w.max(h) as u32 / (sample * 2) >= THUMB_MAX {
        sample *= 2;
    }
    Some(if sample > 1 { pic.resized((w as u32 / sample).max(1), (h as u32 / sample).max(1)) } else { pic })
}

/// Whether the camera still has [p] itself there: after another card or camera the same place can
/// hold another picture.
fn still_there(p: &CamPhoto) -> bool {
    let Ok(i) = gio::File::for_uri(&p.uri).query_info(ATTRS, gio::FileQueryInfoFlags::NONE, gio::Cancellable::NONE) else { return false };
    i.size() == p.bytes && i.modification_date_time().map(|d| d.to_unix() * 1000).unwrap_or(0) == p.taken_at
}

/// Copies one file of `bytes` (0: unknown) off the camera into `dest`. False on failure, on cancel or
/// when less or more came than the camera said (nothing left behind).
pub fn download(uri: &str, dest: &Path, bytes: i64, cancel: &AtomicBool) -> bool {
    if let Some(d) = dest.parent() {
        let _ = std::fs::create_dir_all(d);
    }
    let ok = (|| -> Option<()> {
        let mut input = gio::File::for_uri(uri).read(gio::Cancellable::NONE).ok()?.upcast::<gio::InputStream>().into_read();
        let mut out = std::fs::File::create(dest).ok()?;
        let mut buf = vec![0u8; 1 << 18];
        let mut got = 0i64;
        loop {
            if cancel.load(Ordering::Relaxed) {
                return None;
            }
            let n = input.read(&mut buf).ok()?;
            if n == 0 {
                break;
            }
            out.write_all(&buf[..n]).ok()?;
            got += n as i64;
        }
        // 0xFFFFFFFF is how PTP says "over 4 GB".
        if bytes > 0 && bytes != 0xFFFF_FFFF && got != bytes {
            return None;
        }
        out.sync_all().ok()
    })()
    .is_some();
    if !ok {
        let _ = std::fs::remove_file(dest);
    }
    ok
}

/// What a camera import did.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct CamImportResult {
    /// Library ids of what was added.
    pub ids: Vec<String>,
    /// The camera files that were imported (mark them as already imported).
    pub imported: HashSet<String>,
    /// Files that couldn't be read or aren't photos/videos LumenCtrl reads.
    pub skipped: usize,
}

/// Imports the chosen files: each is downloaded to a private temporary file and moved into the
/// library (LumenViewModel.importFromCamera). `progress(i, n)` before each file. Worker thread.
pub fn import_selected(catalog: &Catalog, chosen: &[CamPhoto], progress: &dyn Fn(usize, usize), cancel: &AtomicBool) -> CamImportResult {
    let tmp_dir = paths::cache_dir().join("usb");
    let mut r = CamImportResult::default();
    for (i, p) in chosen.iter().enumerate() {
        if cancel.load(Ordering::Relaxed) {
            break;
        }
        progress(i + 1, chosen.len());
        // The name comes from the USB device: never let it pick the path ("../" or "/" in it).
        // Only a plain extension is kept.
        let ext: String = ext_of(&p.name).chars().filter(|c| c.is_ascii_lowercase() || c.is_ascii_digit()).take(8).collect();
        let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
        let tmp = tmp_dir.join(if ext.is_empty() { format!("{nanos}") } else { format!("{nanos}.{ext}") });
        let id = if still_there(p) && download(&p.uri, &tmp, p.bytes, cancel) { catalog.import_file(&tmp, &p.name, Some(p.taken_at)) } else { None };
        match id {
            Some(id) => {
                r.ids.push(id);
                r.imported.insert(p.uri.clone());
            }
            None => {
                let _ = std::fs::remove_file(&tmp);
                if !cancel.load(Ordering::Relaxed) {
                    r.skipped += 1;
                }
            }
        }
    }
    r
}

/// The selection a fresh listing starts with: everything not imported yet.
pub fn default_selection(list: &[CamPhoto]) -> HashSet<String> {
    list.iter().filter(|p| !p.already_imported).map(|p| p.uri.clone()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn list_and_import_from_a_card() {
        let root = std::env::temp_dir().join(format!("lumen-cam-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let card = root.join("card");
        let dcim = card.join("DCIM/100CANON");
        std::fs::create_dir_all(&dcim).unwrap();
        std::fs::create_dir_all(card.join("MISC")).unwrap();
        let jpeg = crate::data::catalog::encode_jpeg(&Rgba::filled(1200, 800, [90, 90, 90, 255]), 80).unwrap();
        std::fs::write(dcim.join("IMG_0001.JPG"), &jpeg).unwrap();
        std::fs::write(dcim.join("IMG_0002.CR2"), b"not really a raw file at all").unwrap();
        std::fs::write(dcim.join("notes.txt"), b"x").unwrap();
        std::fs::write(card.join("MISC/IMG_9.JPG"), &jpeg).unwrap(); // outside DCIM: not walked
        let cat = Catalog::at(root.join("library"), root.join("thumbs"));
        let uri = gio::File::for_path(&card).uri().to_string();
        let no = AtomicBool::new(false);
        let list = list_photos(&uri, &|n, _| n == "IMG_0002.CR2", &no);
        assert_eq!(list.len(), 2);
        let jpg = list.iter().find(|p| p.name == "IMG_0001.JPG").unwrap();
        assert!(!jpg.raw && !jpg.already_imported && jpg.bytes == jpeg.len() as i64);
        assert!(list.iter().any(|p| p.raw && p.already_imported));
        assert_eq!(default_selection(&list), HashSet::from([jpg.uri.clone()]));
        let th = thumbnail(&jpg.uri).unwrap();
        assert_eq!((th.w, th.h), (600, 400));

        let r = import_selected(&cat, &list, &|_, _| {}, &no);
        assert_eq!(r.ids.len(), 1);
        assert_eq!(r.skipped, 1, "the fake raw isn't readable");
        let keys = cat.imported_keys();
        assert!(keys.contains(&("IMG_0001.JPG".to_string(), jpeg.len() as i64)));
        // The listing now marks it as imported.
        let again = list_photos(&uri, &|n, b| keys.contains(&(n.to_string(), b)), &no);
        assert!(again.iter().find(|p| p.name == "IMG_0001.JPG").unwrap().already_imported);
        assert!(dcim.join("IMG_0001.JPG").exists(), "the card is never changed");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn another_card_or_a_short_download_is_not_imported() {
        let root = std::env::temp_dir().join(format!("lumen-cam-swap-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let dcim = root.join("card/DCIM");
        std::fs::create_dir_all(&dcim).unwrap();
        let pic = |w| crate::data::catalog::encode_jpeg(&Rgba::filled(w, 80, [90, 90, 90, 255]), 80).unwrap();
        std::fs::write(dcim.join("IMG_0001.JPG"), pic(120)).unwrap();
        let cat = Catalog::at(root.join("library"), root.join("thumbs"));
        let no = AtomicBool::new(false);
        let list = list_photos(&gio::File::for_path(root.join("card")).uri(), &|_, _| false, &no);
        // Another card now: the same place holds another picture.
        std::fs::write(dcim.join("IMG_0001.JPG"), pic(900)).unwrap();
        let r = import_selected(&cat, &list, &|_, _| {}, &no);
        assert_eq!((r.ids.len(), r.imported.len(), r.skipped), (0, 0, 1));
        // The camera says it's longer than what came.
        let dest = root.join("x.jpg");
        assert!(!download(&list[0].uri, &dest, 10_000_000, &no) && !dest.exists());
        let _ = std::fs::remove_dir_all(&root);
    }
}
