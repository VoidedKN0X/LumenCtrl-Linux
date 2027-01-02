// SPDX-License-Identifier: GPL-3.0-only
//! The photo catalog (data/Catalog.kt), plus the library-side model of LumenViewModel.kt
//! (filters, sort orders, search, undo history, versions).
//!
//! Everything lives in app-private storage (`paths::library_dir()`), per photo or video:
//!   `<id>.img` / `<id>.vid`   untouched original bytes (named by LumenCtrl, never by outside names)
//!   `<id>.json`               edit sidecar (absent = unedited)
//!   `<id>.meta.json`          PhotoMeta (facts read at import, rating, flag, albums)
//!   `<id>.versions.json`      saved versions
//!   `<id>_thumb.jpg`          rendered thumbnail of the edit
//!   `<id>.denoise.jpg`        AI-denoised copy (edit/Denoiser)
//!   `<id>.ai-<mask>.png`      AI mask images (source-aligned grayscale)
//!   `<id>.rm-<removal>.png`   object-removal patches (edit/Removals)
//!   `<id>.music-<music>`      music copied in for a video edit
//! Plus `albums.json` for the album list. Small copies of unedited photos for the grid are a
//! cache only, in `cache_dir()/thumbs` (`<id>_<modified ms>.jpg`, see ImageLoader.kt).
//!
//! The file layout and JSON are exactly the Android app's, so libraries move both ways.

use std::collections::{HashMap, HashSet};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde_json::{Value, json};

use crate::{intact, saved};
use crate::data::paths;
use crate::i18n::t;
use crate::img::{Gray, Rgba};
use crate::model::params::EditParams;

// ------------------------------------------------------------------------------------------ meta

/// Facts read at import plus library state (rating, flag, albums).
#[derive(Clone, Debug, PartialEq, Default)]
pub struct PhotoMeta {
    pub name: String,
    pub imported_at: i64,
    pub taken_at: Option<i64>,
    pub camera: Option<String>,
    pub lens: Option<String>,
    pub width: i32,
    pub height: i32,
    pub bytes: i64,
    pub iso: Option<String>,
    pub shutter: Option<String>,
    pub aperture: Option<String>,
    pub focal: Option<String>,
    /// 0..5 stars.
    pub rating: i32,
    /// 1 = pick, -1 = reject, 0 = none.
    pub flag: i32,
    /// Album ids, in the order they were added.
    pub albums: Vec<String>,
    /// Videos only.
    pub duration_ms: i64,
    pub has_audio: bool,
}

fn opt_str(v: &Option<String>) -> Value {
    v.as_ref().map(|s| Value::String(s.clone())).unwrap_or(Value::Null)
}

fn get_str(o: &Value, k: &str) -> Option<String> {
    match o.get(k)? {
        Value::String(s) if !s.trim().is_empty() => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

/// Like org.json's optLong: numbers (also as text) read, anything else is the fallback.
fn get_i64(o: &Value, k: &str, d: i64) -> i64 {
    match o.get(k) {
        Some(Value::Number(n)) => n.as_i64().or_else(|| n.as_f64().map(|f| f as i64)).unwrap_or(d),
        Some(Value::String(s)) => s.trim().parse::<f64>().map(|f| f as i64).unwrap_or(d),
        _ => d,
    }
}

fn get_bool(o: &Value, k: &str, d: bool) -> bool {
    match o.get(k) {
        Some(Value::Bool(b)) => *b,
        Some(Value::String(s)) if s.eq_ignore_ascii_case("true") => true,
        Some(Value::String(s)) if s.eq_ignore_ascii_case("false") => false,
        _ => d,
    }
}

impl PhotoMeta {
    pub fn to_json(&self) -> Value {
        json!({
            "name": self.name, "importedAt": self.imported_at,
            "takenAt": self.taken_at.map(Value::from).unwrap_or(Value::Null),
            "camera": opt_str(&self.camera), "lens": opt_str(&self.lens),
            "width": self.width, "height": self.height, "bytes": self.bytes,
            "iso": opt_str(&self.iso), "shutter": opt_str(&self.shutter),
            "aperture": opt_str(&self.aperture), "focal": opt_str(&self.focal),
            "rating": self.rating, "flag": self.flag, "albums": self.albums,
            "durationMs": self.duration_ms, "hasAudio": self.has_audio,
        })
    }

    pub fn from_json(o: &Value) -> Option<PhotoMeta> {
        if !o.is_object() {
            return None;
        }
        let mut albums: Vec<String> = vec![];
        if let Some(Value::Array(a)) = o.get("albums") {
            for v in a {
                if let Some(s) = v.as_str() {
                    if !albums.iter().any(|x| x == s) {
                        albums.push(s.to_string());
                    }
                }
            }
        }
        Some(PhotoMeta {
            name: o.get("name").and_then(|v| v.as_str()).unwrap_or("").to_string(),
            imported_at: get_i64(o, "importedAt", 0),
            taken_at: match o.get("takenAt") {
                None | Some(Value::Null) => None,
                Some(_) => Some(get_i64(o, "takenAt", 0)),
            },
            camera: get_str(o, "camera"),
            lens: get_str(o, "lens"),
            width: get_i64(o, "width", 0) as i32,
            height: get_i64(o, "height", 0) as i32,
            bytes: get_i64(o, "bytes", 0),
            iso: get_str(o, "iso"),
            shutter: get_str(o, "shutter"),
            aperture: get_str(o, "aperture"),
            focal: get_str(o, "focal"),
            rating: (get_i64(o, "rating", 0) as i32).clamp(0, 5),
            flag: (get_i64(o, "flag", 0) as i32).clamp(-1, 1),
            albums,
            duration_ms: get_i64(o, "durationMs", 0),
            has_audio: get_bool(o, "hasAudio", false),
        })
    }

    /// Text the library search matches against (lowercase): name, camera, lens and the taken date
    /// as "yyyy-MM-dd MMMM yyyy" in the phone's language.
    pub fn search_text(&self) -> String {
        let mut parts: Vec<String> = vec![self.name.clone()];
        parts.extend(self.camera.clone());
        parts.extend(self.lens.clone());
        if let Some(ts) = self.taken_at {
            if let Some(d) = gtk::glib::DateTime::from_unix_local(ts.div_euclid(1000)).ok().map(|d| crate::i18n::format_date(&d, "%Y-%m-%d %B %Y")) {
                parts.push(d.to_string());
            }
        }
        parts.join(" ").to_lowercase()
    }

    pub fn in_album(&self, album: &str) -> bool {
        self.albums.iter().any(|a| a == album)
    }

    pub fn with_album(mut self, album: &str) -> PhotoMeta {
        if !self.in_album(album) {
            self.albums.push(album.to_string());
        }
        self
    }

    pub fn without_album(mut self, album: &str) -> PhotoMeta {
        self.albums.retain(|a| a != album);
        self
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Album {
    pub id: String,
    pub name: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Version {
    pub name: String,
    pub created_at: i64,
    pub params: EditParams,
}

/// One photo or video of the library.
#[derive(Clone, Debug)]
pub struct Photo {
    pub id: String,
    pub original: PathBuf,
    pub sidecar: PathBuf,
    pub thumb: PathBuf,
    pub edited: bool,
    pub meta: PhotoMeta,
}

impl Photo {
    /// Taken date when known, else import date (for sorting).
    pub fn sort_time(&self) -> i64 {
        self.meta.taken_at.unwrap_or(self.meta.imported_at)
    }
    pub fn is_video(&self) -> bool {
        self.original.extension().is_some_and(|e| e == "vid")
    }
}

pub fn now_ms() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0)
}

fn mtime_ms(p: &Path) -> i64 {
    std::fs::metadata(p)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// The text of a file, None when there is none or it can't be read ([intact] then keeps it as it is).
fn text_of(file: &Path) -> Option<String> {
    intact::bytes(file).ok()?.map(|b| String::from_utf8_lossy(&b).into_owned())
}

/// What `read` makes of a file. When it makes nothing of it, a copy of the file is kept (intact.rs), as the
/// next change writes over it.
fn read_or_keep<T>(file: &Path, read: impl FnOnce(&str) -> Option<T>) -> Option<T> {
    let text = text_of(file)?;
    let v = read(&text);
    if v.is_none() {
        intact::damaged(file);
    }
    v
}

/// The entries of a list that make sense; when one doesn't, a copy of the whole file is kept.
fn entries<T>(file: &Path, entry: impl Fn(&Value) -> Option<T>) -> Vec<T> {
    let Some(text) = text_of(file) else { return vec![] };
    let Ok(Value::Array(a)) = serde_json::from_str::<Value>(&text) else {
        intact::damaged(file);
        return vec![];
    };
    let out: Vec<T> = a.iter().filter_map(entry).collect();
    if out.len() < a.len() {
        intact::damaged(file);
    }
    out
}

/// Replaces a file in one step (intact.rs), like Catalog.atomicWrite.
fn atomic_write(file: &Path, bytes: &[u8]) -> std::io::Result<()> {
    intact::write(file, bytes)
}

/// True for the photo ids LumenCtrl gives (a lowercase UUID).
pub fn is_photo_id(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() == 36
        && b.iter().enumerate().all(|(i, &c)| if matches!(i, 8 | 13 | 18 | 23) { c == b'-' } else { c.is_ascii_digit() || (b'a'..=b'f').contains(&c) })
}

// ------------------------------------------------------------------------------------------ catalog

/// The library. One per app; safe to share between threads (`Arc<Catalog>`).
pub struct Catalog {
    dir: PathBuf,
    thumb_dir: PathBuf,
    /// The facts of each photo as last read from or written to its `.meta.json`, so listing the
    /// library after a change doesn't parse one file per photo again. Every meta write goes
    /// through `write_meta`, and `delete` removes the entry. Held while a meta file is read into,
    /// written with or removed from it, so an older read can never replace a newer write.
    meta_cache: Mutex<HashMap<String, PhotoMeta>>,
    /// Serialises read-modify-write of albums.json.
    albums_lock: Mutex<()>,
}

impl Default for Catalog {
    fn default() -> Self {
        Self::new()
    }
}

impl Catalog {
    /// The app's library (`paths::library_dir()`), grid cache in `cache_dir()/thumbs`.
    pub fn new() -> Catalog {
        Self::at(paths::library_dir(), paths::cache_dir().join("thumbs"))
    }

    /// A catalog in any folder (tests, tools).
    pub fn at(dir: PathBuf, thumb_dir: PathBuf) -> Catalog {
        let _ = std::fs::create_dir_all(&dir);
        Catalog { dir, thumb_dir, meta_cache: Mutex::new(HashMap::new()), albums_lock: Mutex::new(()) }
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    fn meta_file(&self, id: &str) -> PathBuf {
        self.dir.join(format!("{id}.meta.json"))
    }
    fn versions_file(&self, id: &str) -> PathBuf {
        self.dir.join(format!("{id}.versions.json"))
    }
    pub fn albums_file(&self) -> PathBuf {
        self.dir.join("albums.json")
    }

    /// The rendered thumbnail of the edit.
    pub fn thumb_path(&self, id: &str) -> PathBuf {
        self.dir.join(format!("{id}_thumb.jpg"))
    }
    #[cfg(test)]
    /// The AI-denoised copy of a photo (edit/Denoiser.fileFor).
    pub fn denoise_path(&self, id: &str) -> PathBuf {
        self.dir.join(format!("{id}.denoise.jpg"))
    }
    pub fn ai_mask_path(&self, id: &str, mask_id: &str) -> PathBuf {
        self.dir.join(format!("{id}.ai-{mask_id}.png"))
    }
    #[cfg(test)]
    /// Music copied into the library for a video edit (model/VideoEdit.musicId).
    pub fn music_path(&self, id: &str, music_id: &str) -> PathBuf {
        self.dir.join(format!("{id}.music-{music_id}"))
    }
    /// The folder of cached small copies of unedited photos (ImageLoader.thumbDir).
    pub fn grid_cache_dir(&self) -> &Path {
        &self.thumb_dir
    }
    /// The cached small copy of an unedited photo: named by id and the original's modified time.
    pub fn grid_cache_path(&self, photo: &Photo) -> PathBuf {
        self.thumb_dir.join(format!("{}_{}.jpg", photo.id, mtime_ms(&photo.original)))
    }

    /// Reads the disk: call off the main thread.
    pub fn photo(&self, id: &str) -> Photo {
        let vid = self.dir.join(format!("{id}.vid"));
        let img = if vid.exists() { vid } else { self.dir.join(format!("{id}.img")) };
        let sidecar = self.dir.join(format!("{id}.json"));
        // Only a meta file that was read (or written) in full is remembered; a missing or damaged
        // one is looked at again each time.
        let known = {
            let mut c = self.meta_cache.lock().unwrap();
            match c.get(id) {
                Some(m) => Some(m.clone()),
                None => {
                    let m = read_or_keep(&self.meta_file(id), |s| serde_json::from_str::<Value>(s).ok().and_then(|v| PhotoMeta::from_json(&v)));
                    if let Some(m) = &m {
                        c.insert(id.to_string(), m.clone());
                    }
                    m
                }
            }
        };
        let meta = known.unwrap_or_else(|| PhotoMeta {
            name: t("Photo").to_string(),
            imported_at: mtime_ms(&img),
            bytes: std::fs::metadata(&img).map(|m| m.len() as i64).unwrap_or(0),
            ..Default::default()
        });
        let edited = sidecar.exists();
        Photo { id: id.to_string(), original: img, sidecar, thumb: self.thumb_path(id), edited, meta }
    }

    /// Every photo and video. Removes stale edit thumbnails and cached small copies of photos
    /// that are gone.
    pub fn photos(&self) -> Vec<Photo> {
        let mut ids: Vec<String> = vec![];
        if let Ok(rd) = std::fs::read_dir(&self.dir) {
            for e in rd.flatten() {
                let n = e.file_name().to_string_lossy().to_string();
                if let Some(id) = n.strip_suffix(".img").or_else(|| n.strip_suffix(".vid")) {
                    ids.push(id.to_string());
                }
            }
        }
        ids.sort();
        let list: Vec<Photo> = ids.iter().map(|id| self.photo(id)).collect();
        for p in &list {
            // Stale: the edit was reset while the app was killed.
            if !p.edited && p.thumb.exists() {
                let _ = std::fs::remove_file(&p.thumb);
            }
        }
        // Cached small copies of photos that are no longer in the library must not stay behind.
        let set: HashSet<&str> = list.iter().map(|p| p.id.as_str()).collect();
        if let Ok(rd) = std::fs::read_dir(&self.thumb_dir) {
            for e in rd.flatten() {
                let n = e.file_name().to_string_lossy().to_string();
                let id = n.split('_').next().unwrap_or("");
                if !set.contains(id) {
                    let _ = std::fs::remove_file(e.path());
                }
            }
        }
        list
    }

    /// (name, bytes) of everything in the library: how camera import decides a file on the card
    /// is already here (LumenViewModel.connectCamera).
    pub fn imported_keys(&self) -> HashSet<(String, i64)> {
        self.photos().into_iter().map(|p| (p.meta.name, p.meta.bytes)).collect()
    }

    // ---- Import ----

    /// Imports files (copied, the originals stay where they are). Returns the ids imported
    /// successfully; files that are neither a photo nor a video are skipped.
    pub fn import(&self, files: &[PathBuf]) -> Vec<String> {
        files
            .iter()
            .filter_map(|f| {
                let name = f.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_else(|| t("Photo").to_string());
                let mut input = std::fs::File::open(f).ok()?;
                self.import_stream(&mut input, &name)
            })
            .collect()
    }

    /// Why the first of `files` that can't be taken in isn't (a JPEG XL picture, or a package that is missing), in words.
    /// Not looked for longer than a few seconds.
    pub fn why_not(files: &[PathBuf]) -> Option<String> {
        let from = std::time::Instant::now();
        files.iter().take_while(|_| from.elapsed() < std::time::Duration::from_secs(3)).find_map(|f| {
            if crate::picsize::file_jpeg_xl(f) {
                return Some(crate::i18n::t("JPEG XL pictures can't be shown").to_string());
            }
            media::no_reader(f)
        })
    }

    /// Imports one photo or video from a stream; `name` is only remembered (and searched), the
    /// library file is named by a new id. None if it isn't a photo or video LumenCtrl reads.
    pub fn import_stream(&self, input: &mut dyn Read, name: &str) -> Option<String> {
        let id = paths::uuid();
        let tmp = self.dir.join(format!("{id}.part"));
        let r = (|| -> Option<String> {
            {
                let mut out = std::fs::File::create(&tmp).ok()?;
                std::io::copy(input, &mut out).ok()?;
                out.sync_all().ok()?;
            }
            let kind = media::sniff(&tmp)?;
            let video = if kind == media::Kind::Image { None } else { Some(media::read_video_meta(&tmp, name)?) };
            let target = self.dir.join(if video.is_none() { format!("{id}.img") } else { format!("{id}.vid") });
            std::fs::rename(&tmp, &target).ok()?;
            let meta = video.unwrap_or_else(|| media::read_meta(&target, name));
            self.write_meta(&id, &meta);
            Some(id.clone())
        })();
        // A copy that failed part-way (read error, full disk) never stays behind.
        let _ = std::fs::remove_file(&tmp);
        r
    }

    /// Moves a file already on this device (e.g. downloaded from a USB camera) into the library.
    /// Returns None, and deletes the file, if it isn't a photo or video LumenCtrl reads.
    /// `taken_at` (ms) is used when the file itself has no date.
    pub fn import_file(&self, file: &Path, name: &str, taken_at: Option<i64>) -> Option<String> {
        let Some(kind) = media::sniff(file) else {
            let _ = std::fs::remove_file(file);
            return None;
        };
        let video = if kind == media::Kind::Image {
            None
        } else {
            match media::read_video_meta(file, name) {
                Some(m) => Some(m),
                None => {
                    let _ = std::fs::remove_file(file);
                    return None;
                }
            }
        };
        let id = paths::uuid();
        let target = self.dir.join(if video.is_none() { format!("{id}.img") } else { format!("{id}.vid") });
        if std::fs::rename(file, &target).is_err() {
            if std::fs::copy(file, &target).is_err() {
                let _ = std::fs::remove_file(&target);
                return None;
            }
            let _ = std::fs::remove_file(file);
        }
        let mut meta = video.unwrap_or_else(|| media::read_meta(&target, name));
        if meta.taken_at.is_none() {
            if let Some(ts) = taken_at.filter(|&t| t > 0) {
                meta.taken_at = Some(ts);
            }
        }
        self.write_meta(&id, &meta);
        Some(id)
    }

    /// Adds a rendered picture (e.g. a collage or an HDR merge) to the library as a new original.
    pub fn import_rgba(&self, picture: &Rgba, name: &str) -> std::io::Result<String> {
        let id = paths::uuid();
        let target = self.dir.join(format!("{id}.img"));
        std::fs::write(&target, encode_jpeg(picture, 95)?)?;
        self.write_meta(&id, &media::read_meta(&target, name));
        Ok(id)
    }

    #[cfg(test)]
    /// A copy of a photo with its edit, versions, masks, patches and music, under a new id.
    pub fn duplicate(&self, photo: &Photo) -> Option<String> {
        let id = paths::uuid();
        let prefix = format!("{}", photo.id);
        let mut copied: Vec<PathBuf> = vec![];
        for f in self.files_of(&photo.id) {
            let n = f.file_name()?.to_string_lossy().to_string();
            if n.ends_with("_thumb.jpg") || n.ends_with(".meta.json") {
                continue;
            }
            let target = self.dir.join(format!("{id}{}", &n[prefix.len()..]));
            if std::fs::copy(&f, &target).is_err() {
                copied.iter().for_each(|c| {
                    let _ = std::fs::remove_file(c);
                });
                return None;
            }
            copied.push(target);
        }
        if !copied.iter().any(|c| c.extension().is_some_and(|e| e == "img" || e == "vid")) {
            return None;
        }
        let meta = PhotoMeta { imported_at: now_ms(), ..photo.meta.clone() };
        self.write_meta(&id, &meta);
        if photo.thumb.exists() {
            let _ = std::fs::copy(&photo.thumb, self.thumb_path(&id));
        }
        Some(id)
    }
    /// What belongs to a photo and couldn't be read (a copy of it is kept), for the message that says so.
    pub fn unread_file(&self) -> PathBuf {
        let kept = std::fs::read_dir(&self.dir).into_iter().flatten().flatten().map(|e| e.file_name().to_string_lossy().into_owned());
        let name = kept.filter(|n| !n.starts_with("albums.json")).find_map(|n| n.find(".unreadable-").map(|i| n[..i].to_string()));
        self.dir.join(name.unwrap_or_else(|| "photo.json".into()))
    }

    /// Every file of one photo in the library folder.
    pub fn files_of(&self, id: &str) -> Vec<PathBuf> {
        let mut out = vec![];
        if let Ok(rd) = std::fs::read_dir(&self.dir) {
            for e in rd.flatten() {
                let n = e.file_name().to_string_lossy().to_string();
                if library_file_id(&n) == Some(id) {
                    out.push(e.path());
                }
            }
        }
        out.sort();
        out
    }

    /// (A failure is said, saved.rs.)
    fn write_meta(&self, id: &str, meta: &PhotoMeta) -> bool {
        let file = self.meta_file(id);
        let mut c = self.meta_cache.lock().unwrap();
        // Forgotten first, so a write that fails part-way can never leave an entry that differs
        // from the file; remembered only when the new file really took the old one's place.
        c.remove(id);
        let ok = saved::tell(atomic_write(&file, meta.to_json().to_string().as_bytes()));
        if ok {
            c.insert(id.to_string(), meta.clone());
        }
        ok
    }

    pub fn update_meta(&self, ids: &[String], transform: &dyn Fn(PhotoMeta) -> PhotoMeta) -> bool {
        ids.iter().fold(true, |ok, id| {
            let m = self.photo(id).meta;
            self.write_meta(id, &transform(m)) & ok
        })
    }

    /// Stars (0..5) for each photo.
    pub fn rate(&self, ids: &[String], rating: i32) {
        let r = rating.clamp(0, 5);
        self.update_meta(ids, &|m| PhotoMeta { rating: r, ..m });
    }

    /// 1 = pick, -1 = reject, 0 = none.
    pub fn flag(&self, ids: &[String], flag: i32) {
        let f = flag.clamp(-1, 1);
        self.update_meta(ids, &|m| PhotoMeta { flag: f, ..m });
    }

    pub fn add_to_album(&self, ids: &[String], album: &str) -> bool {
        self.update_meta(ids, &|m| m.with_album(album))
    }

    pub fn remove_from_album(&self, ids: &[String], album: &str) {
        self.update_meta(ids, &|m| m.without_album(album));
    }

    // ---- Edits and versions ----

    pub fn load_params(&self, photo: &Photo) -> EditParams {
        read_or_keep(&photo.sidecar, EditParams::from_json).unwrap_or_default()
    }

    /// Saves the edit; an edit with nothing changed removes the sidecar (the photo is unedited).
    pub fn save_params(&self, photo: &Photo, params: &EditParams) -> std::io::Result<()> {
        if params.is_default() {
            // One that couldn't be read is only written over where intact.rs allows it, so it only goes then.
            if !intact::complete(&photo.sidecar) {
                atomic_write(&photo.sidecar, params.to_json().as_bytes())?;
            }
            match std::fs::remove_file(&photo.sidecar) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
                _ => Ok(()),
            }
        } else {
            atomic_write(&photo.sidecar, params.to_json().as_bytes())
        }
    }

    pub fn versions(&self, photo: &Photo) -> Vec<Version> {
        entries(&self.versions_file(&photo.id), |o| {
            let params = o.get("params").filter(|p| p.is_object())?;
            Some(Version { name: o.get("name")?.as_str()?.to_string(), created_at: o.get("createdAt")?.as_i64()?, params: EditParams::from_value(params) })
        })
    }

    pub fn save_versions(&self, photo: &Photo, list: &[Version]) -> std::io::Result<()> {
        let a: Vec<Value> = list.iter().map(|v| json!({"name": v.name, "createdAt": v.created_at, "params": v.params.to_value()})).collect();
        atomic_write(&self.versions_file(&photo.id), Value::Array(a).to_string().as_bytes())
    }

    /// A new version of the current edit, named "Version n" (LumenViewModel.saveVersion).
    pub fn new_version(existing: &[Version], params: &EditParams) -> Version {
        Version { name: crate::i18n::f("Version {x}", &[("x", &(existing.len() + 1))]), created_at: now_ms(), params: params.clone() }
    }

    // ---- Albums ----

    pub fn albums(&self) -> Vec<Album> {
        let _g = self.albums_lock.lock().unwrap();
        self.albums_unlocked()
    }

    fn albums_unlocked(&self) -> Vec<Album> {
        entries(&self.albums_file(), |o| Some(Album { id: o.get("id")?.as_str()?.into(), name: o.get("name")?.as_str()?.into() }))
    }

    fn write_albums(&self, list: &[Album]) -> bool {
        let a: Vec<Value> = list.iter().map(|a| json!({"id": a.id, "name": a.name})).collect();
        saved::tell(atomic_write(&self.albums_file(), Value::Array(a).to_string().as_bytes()))
    }

    /// None: it couldn't be saved.
    pub fn create_album(&self, name: &str) -> Option<Album> {
        let _g = self.albums_lock.lock().unwrap();
        let n = name.trim();
        let a = Album { id: paths::uuid(), name: if n.is_empty() { t("Album").to_string() } else { n.to_string() } };
        let mut l = self.albums_unlocked();
        l.push(a.clone());
        self.write_albums(&l).then_some(a)
    }

    pub fn rename_album(&self, id: &str, name: &str) {
        let _g = self.albums_lock.lock().unwrap();
        let n = name.trim();
        let l: Vec<Album> = self.albums_unlocked().into_iter().map(|a| if a.id == id && !n.is_empty() { Album { name: n.to_string(), ..a } } else { a }).collect();
        self.write_albums(&l);
    }

    /// Removes the album and takes every photo out of it (the photos stay).
    pub fn delete_album(&self, id: &str) {
        {
            let _g = self.albums_lock.lock().unwrap();
            let l: Vec<Album> = self.albums_unlocked().into_iter().filter(|a| a.id != id).collect();
            if !self.write_albums(&l) {
                return;
            }
        }
        for p in self.photos().into_iter().filter(|p| p.meta.in_album(id)) {
            self.write_meta(&p.id, &p.meta.clone().without_album(id));
        }
    }

    // ---- Delete ----

    /// Deletes a photo and every file that belongs to it. False: something is still there; then the photo itself is
    /// too, and with it the way to try again.
    pub fn delete(&self, photo: &Photo) -> bool {
        // (What is gone already counts.)
        let remove = |f: &Path| std::fs::remove_file(f).is_ok() || f.symlink_metadata().is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound);
        let mut ok = true;
        for f in self.files_of(&photo.id).iter().chain([&photo.sidecar, &photo.thumb]).filter(|f| **f != photo.original) {
            ok &= remove(f);
        }
        // Music copies still being written, and copies of what couldn't be read.
        if let Ok(rd) = std::fs::read_dir(&self.dir) {
            let pre = format!("{}.music-", photo.id);
            for e in rd.flatten() {
                let n = e.file_name().to_string_lossy().into_owned();
                if n.starts_with(&pre) || (n.starts_with(&photo.id) && n.contains(".unreadable-")) {
                    ok &= remove(&e.path());
                }
            }
        }
        if let Ok(rd) = std::fs::read_dir(&self.thumb_dir) {
            let pre = format!("{}_", photo.id);
            for e in rd.flatten() {
                if e.file_name().to_string_lossy().starts_with(&pre) {
                    ok &= remove(&e.path());
                }
            }
        }
        self.meta_cache.lock().unwrap().remove(&photo.id);
        ok && remove(&photo.original)
    }

    // ---- Per-photo side files ----

    fn side_files(&self, photo_id: &str, infix: &str, suffix: &str) -> Vec<(String, PathBuf)> {
        let pre = format!("{photo_id}{infix}");
        let mut out = vec![];
        if let Ok(rd) = std::fs::read_dir(&self.dir) {
            for e in rd.flatten() {
                let n = e.file_name().to_string_lossy().to_string();
                if let Some(rest) = n.strip_prefix(&pre) {
                    if suffix.is_empty() {
                        if !rest.ends_with(".part") {
                            out.push((rest.to_string(), e.path()));
                        }
                    } else if let Some(id) = rest.strip_suffix(suffix) {
                        out.push((id.to_string(), e.path()));
                    }
                }
            }
        }
        out
    }

    /// Saves an AI mask image (grayscale PNG).
    pub fn save_ai_mask(&self, photo: &Photo, mask_id: &str, mask: &Gray) -> std::io::Result<()> {
        let f = self.ai_mask_path(&photo.id, mask_id);
        atomic_write(&f, &encode_gray_png(mask)?)
    }

    /// The AI mask images of a photo, by mask id.
    pub fn load_ai_masks(&self, photo: &Photo) -> HashMap<String, Gray> {
        self.side_files(&photo.id, ".ai-", ".png").into_iter().filter_map(|(id, f)| Some((id, decode_png_gray(&f)?))).collect()
    }

    /// Deletes the AI masks, removal patches and music copies that nothing uses any more: not [now] (the edit and
    /// versions of the editor that closes), nor what is saved. When the saved edit or versions couldn't be read, now
    /// or before, nothing goes: they may use anything.
    pub fn prune_side_files(&self, photo: &Photo, now: &[EditParams]) {
        // (Reading them finds out whether they can be read.)
        self.load_params(photo);
        self.versions(photo);
        let files = [photo.sidecar.clone(), self.versions_file(&photo.id)];
        let mut saved = String::new();
        for f in &files {
            match intact::bytes(f) {
                Ok(b) => saved += &String::from_utf8_lossy(&b.unwrap_or_default()),
                Err(_) => return,
            }
        }
        if !files.iter().all(|f| intact::complete(f)) {
            return;
        }
        let uses = |p: &EditParams, id: &str| p.masks.iter().any(|m| m.id == id) || p.removals.iter().any(|r| r.id == id) || p.video.music_id.as_deref() == Some(id);
        for (infix, suffix) in [(".ai-", ".png"), (".rm-", ".png"), (".music-", "")] {
            for (id, f) in self.side_files(&photo.id, infix, suffix) {
                // By its name in the file as it is: also a mask this version doesn't know is in use.
                if !saved.contains(&id) && !now.iter().any(|p| uses(p, &id)) {
                    let _ = std::fs::remove_file(f);
                }
            }
        }
    }

    /// What everything in the library folder takes on disk.
    pub fn storage_bytes(&self) -> u64 {
        std::fs::read_dir(&self.dir).map(|rd| rd.flatten().filter_map(|e| e.metadata().ok()).map(|m| m.len()).sum()).unwrap_or(0)
    }

    // ---- Thumbnails ----

    /// Saves the rendered thumbnail of an edit (JPEG, quality 85 as Exporter.saveJpeg).
    pub fn save_thumb(&self, id: &str, picture: &Rgba) -> std::io::Result<()> {
        atomic_write(&self.thumb_path(id), &encode_jpeg(picture, 85)?)
    }

    /// Refreshes the edit thumbnail the way LumenViewModel.renderThumb does: no edit, no
    /// thumbnail; else `render` makes the edited picture (long edge 512) and it is saved.
    pub fn refresh_thumb(&self, photo: &Photo, params: &EditParams, render: &dyn Fn(&Photo, &EditParams) -> Option<Rgba>) {
        if params.is_default() {
            let _ = std::fs::remove_file(&photo.thumb);
        } else if let Some(pic) = render(photo, params) {
            let _ = self.save_thumb(&photo.id, &pic.fit(512));
        }
    }
}

/// The photo id of a file name LumenCtrl puts in its library folder, or None for anything else
/// (the LibraryArchive.LIBRARY_FILE pattern).
pub fn library_file_id(name: &str) -> Option<&str> {
    if name.len() < 37 || !name.is_char_boundary(36) {
        return None;
    }
    let (id, rest) = name.split_at(36);
    if !is_photo_id(id) {
        return None;
    }
    let hex = |s: &str, dash: bool| s.bytes().all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c) || (dash && c == b'-'));
    let ok = match rest {
        ".img" | ".vid" | ".json" | ".meta.json" | ".versions.json" | "_thumb.jpg" | ".denoise.jpg" => true,
        _ => {
            if let Some(m) = rest.strip_prefix(".ai-").and_then(|r| r.strip_suffix(".png")) {
                (1..=40).contains(&m.len()) && hex(m, true)
            } else if let Some(m) = rest.strip_prefix(".rm-").and_then(|r| r.strip_suffix(".png")) {
                m.len() == 8 && hex(m, false)
            } else if let Some(m) = rest.strip_prefix(".music-") {
                m.len() == 8 && hex(m, false)
            } else {
                false
            }
        }
    };
    ok.then_some(id)
}

pub(crate) fn encode_jpeg(p: &Rgba, quality: u8) -> std::io::Result<Vec<u8>> {
    if p.w == 0 || p.h == 0 || p.w > 65535 || p.h > 65535 {
        return Err(std::io::Error::other("bad picture size"));
    }
    let mut out = vec![];
    jpeg_encoder::Encoder::new(&mut out, quality)
        .encode(&p.px, p.w as u16, p.h as u16, jpeg_encoder::ColorType::Rgba)
        .map_err(std::io::Error::other)?;
    Ok(out)
}

fn encode_gray_png(g: &Gray) -> std::io::Result<Vec<u8>> {
    let mut out = vec![];
    {
        let mut e = png::Encoder::new(&mut out, g.w, g.h);
        e.set_color(png::ColorType::Grayscale);
        e.set_depth(png::BitDepth::Eight);
        let mut w = e.write_header().map_err(std::io::Error::other)?;
        w.write_image_data(&g.px).map_err(std::io::Error::other)?;
    }
    Ok(out)
}

/// Any PNG as one channel: the red one (Android writes masks as opaque gray ARGB).
fn decode_png_gray(f: &Path) -> Option<Gray> {
    let mut d = png::Decoder::new(std::io::BufReader::new(std::fs::File::open(f).ok()?));
    d.set_transformations(png::Transformations::normalize_to_color8());
    let mut r = d.read_info().ok()?;
    let (w, h) = (r.info().width, r.info().height);
    if w == 0 || h == 0 || w as u64 * h as u64 > 64 * 1024 * 1024 {
        return None;
    }
    let mut buf = vec![0; r.output_buffer_size()?];
    let info = r.next_frame(&mut buf).ok()?;
    let ch = info.color_type.samples();
    let px = buf[..info.buffer_size()].chunks(info.line_size).flat_map(|row| row.chunks(ch).take(w as usize).map(|p| p[0])).collect();
    Some(Gray { w, h, px })
}

// ------------------------------------------------------------------------------------------ library model

/// The library's filter chips (LumenViewModel.LibFilter).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LibFilter {
    All,
    Picks,
    Rejected,
    Edited,
    Unedited,
    Rated,
}

impl LibFilter {
    pub const ALL: [LibFilter; 6] = [LibFilter::All, LibFilter::Picks, LibFilter::Rejected, LibFilter::Edited, LibFilter::Unedited, LibFilter::Rated];

    pub fn label(self) -> &'static str {
        match self {
            LibFilter::All => t("All"),
            LibFilter::Picks => t("Picks"),
            LibFilter::Rejected => t("Rejected"),
            LibFilter::Edited => t("Edited"),
            LibFilter::Unedited => t("Unedited"),
            LibFilter::Rated => "★ 3+",
        }
    }

    pub fn matches(self, p: &Photo) -> bool {
        match self {
            // Rejected photos only show under "Rejected".
            LibFilter::All => p.meta.flag >= 0,
            LibFilter::Picks => p.meta.flag == 1,
            LibFilter::Rejected => p.meta.flag == -1,
            LibFilter::Edited => p.edited,
            LibFilter::Unedited => !p.edited,
            LibFilter::Rated => p.meta.rating >= 3,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SortOrder {
    Newest,
    Oldest,
    Imported,
}

impl SortOrder {
    pub const ALL: [SortOrder; 3] = [SortOrder::Newest, SortOrder::Oldest, SortOrder::Imported];

    pub fn label(self) -> &'static str {
        match self {
            SortOrder::Newest => t("Newest"),
            SortOrder::Oldest => t("Oldest"),
            SortOrder::Imported => t("Recently added"),
        }
    }
}

/// What the library grid shows (LumenViewModel.photos): the album, the filter chip, the search
/// (case-insensitive, in name, camera, lens and date) and the sort order.
pub fn filter_photos(all: &[Photo], query: &str, filter: LibFilter, album: Option<&str>, sort: SortOrder) -> Vec<Photo> {
    let q = query.trim().to_lowercase();
    let mut out: Vec<Photo> = all
        .iter()
        .filter(|p| album.is_none_or(|a| p.meta.in_album(a)))
        .filter(|p| filter.matches(p))
        .filter(|p| q.is_empty() || p.meta.search_text().contains(&q))
        .cloned()
        .collect();
    match sort {
        SortOrder::Newest => out.sort_by(|a, b| b.sort_time().cmp(&a.sort_time())),
        SortOrder::Oldest => out.sort_by_key(|p| p.sort_time()),
        SortOrder::Imported => out.sort_by(|a, b| b.meta.imported_at.cmp(&a.meta.imported_at)),
    }
    out
}

/// The editor's undo/redo history and copy/paste of settings (LumenViewModel's editing part).
/// Live changes (a slider being dragged) don't make a step until `commit`.
#[derive(Clone, Debug)]
pub struct EditHistory {
    params: EditParams,
    committed: EditParams,
    pending_label: String,
    undo: Vec<(String, EditParams)>,
    redo: Vec<(String, EditParams)>,
}

pub const HISTORY_MAX: usize = 200;

impl EditHistory {
    pub fn new(params: EditParams) -> EditHistory {
        EditHistory { committed: params.clone(), params, pending_label: t("Edit").to_string(), undo: vec![], redo: vec![] }
    }

    pub fn params(&self) -> &EditParams {
        &self.params
    }

    /// A live change; no history entry until `commit`.
    pub fn set_live(&mut self, params: EditParams, label: &str) {
        self.params = params;
        self.pending_label = label.to_string();
    }

    /// Whether a live change waits for `commit`.
    pub fn is_live(&self) -> bool {
        !self.params.same(&self.committed)
    }

    /// Makes the live change one step. True when something changed (the caller saves the edit).
    pub fn commit(&mut self) -> bool {
        if self.params.same(&self.committed) {
            return false;
        }
        self.undo.push((self.pending_label.clone(), self.committed.clone()));
        if self.undo.len() > HISTORY_MAX {
            self.undo.remove(0);
        }
        self.redo.clear();
        self.committed = self.params.clone();
        true
    }

    /// A discrete edit with its own history step.
    pub fn edit(&mut self, label: &str, transform: impl FnOnce(&EditParams) -> EditParams) -> bool {
        self.params = transform(&self.params);
        self.pending_label = label.to_string();
        self.commit()
    }

    pub fn undo(&mut self) -> bool {
        let Some((label, before)) = self.undo.pop() else { return false };
        self.redo.push((label, self.params.clone()));
        self.params = before.clone();
        self.committed = before;
        true
    }

    pub fn redo(&mut self) -> bool {
        let Some((label, before)) = self.redo.pop() else { return false };
        self.undo.push((label, self.params.clone()));
        self.params = before.clone();
        self.committed = before;
        true
    }

    /// Steps back until `count` history entries remain.
    pub fn undo_to(&mut self, count: usize) {
        while self.undo.len() > count && self.undo() {}
    }

    pub fn can_undo(&self) -> bool {
        !self.undo.is_empty()
    }
    pub fn can_redo(&self) -> bool {
        !self.redo.is_empty()
    }
    /// The labels of the steps that can be undone, oldest first.
    pub fn history(&self) -> Vec<String> {
        self.undo.iter().map(|(l, _)| l.clone()).collect()
    }

    /// "Paste settings": the clipboard's adjustments over the current edit, as one step.
    pub fn paste(&mut self, clipboard: &EditParams) -> bool {
        self.edit(t("Paste settings"), |p| p.paste_adjustments_from(clipboard))
    }

    /// Restores a saved version as one step ("Restore Version 2").
    pub fn restore(&mut self, v: &Version) -> bool {
        let label = crate::i18n::f("Restore {x}", &[("x", &v.name)]);
        self.edit(&label, |_| v.params.clone())
    }
}

// ------------------------------------------------------------------------------------------ media facts

/// Recognising photos and videos by their content, and reading the facts Android reads with
/// BitmapFactory, ExifInterface and MediaMetadataRetriever.
pub(crate) mod media {
    use super::*;

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum Kind {
        Image,
        Mp4,
        OtherVideo,
    }

    /// What a file is, by its first bytes (extension only for containers without a signature).
    pub fn sniff(path: &Path) -> Option<Kind> {
        let mut head = [0u8; 64];
        let n = std::fs::File::open(path).ok()?.read(&mut head).ok()?;
        let h = &head[..n];
        if n < 12 {
            return None;
        }
        if h.starts_with(&[0xFF, 0xD8, 0xFF])
            || h.starts_with(b"\x89PNG\r\n\x1a\n")
            || h.starts_with(b"GIF87a")
            || h.starts_with(b"GIF89a")
            || (h.starts_with(b"BM") && n >= 26)
            || (h.starts_with(b"RIFF") && &h[8..12] == b"WEBP")
            || h.starts_with(b"II*\0")
            || h.starts_with(b"MM\0*")
            || h.starts_with(b"IIRO")
            || h.starts_with(b"IIRS")
            || h.starts_with(b"IIU\0")
            || h.starts_with(b"FUJIFILMCCD-RAW")
        {
            return Some(Kind::Image);
        }
        if &h[4..8] == b"ftyp" {
            let size = u32::from_be_bytes([h[0], h[1], h[2], h[3]]) as usize;
            let end = size.min(n);
            let mut brands = vec![&h[8..12]];
            let mut i = 16;
            while i + 4 <= end {
                brands.push(&h[i..i + 4]);
                i += 4;
            }
            const IMAGE: [&[u8]; 9] = [b"heic", b"heix", b"heim", b"heis", b"mif1", b"msf1", b"avif", b"avis", b"crx "];
            // An HEIF/AVIF still (or a Canon CR3 with its previews) rather than a movie.
            if IMAGE.contains(&brands[0]) || (!is_movie_brand(brands[0]) && brands.iter().any(|b| IMAGE[..7].contains(b) && *b != b"msf1" && *b != b"avis")) {
                return Some(Kind::Image);
            }
            return Some(Kind::Mp4);
        }
        if [b"moov", b"mdat", b"wide", b"free", b"skip"].iter().any(|b| &h[4..8] == *b) {
            return Some(Kind::Mp4);
        }
        if h.starts_with(&[0x1A, 0x45, 0xDF, 0xA3]) || (h.starts_with(b"RIFF") && &h[8..12] == b"AVI ") || h.starts_with(&[0, 0, 1, 0xBA]) {
            return Some(Kind::OtherVideo);
        }
        if h[0] == 0x47 {
            // MPEG transport stream: a sync byte every 188 bytes.
            let mut buf = vec![0u8; 188 * 2 + 1];
            let k = std::fs::File::open(path).ok()?.read(&mut buf).ok()?;
            if k > 376 && buf[188] == 0x47 && buf[376] == 0x47 {
                return Some(Kind::OtherVideo);
            }
        }
        None
    }

    fn is_movie_brand(b: &[u8]) -> bool {
        matches!(b, b"isom" | b"iso2" | b"iso4" | b"iso5" | b"iso6" | b"mp41" | b"mp42" | b"qt  " | b"M4V " | b"avc1" | b"3gp4" | b"3gp5" | b"3gp6" | b"3g2a" | b"MSNV" | b"dash")
    }

    // ---- photos ----

    /// Facts of a photo: size (as shown, after EXIF rotation), camera, lens, date and exposure.
    pub fn read_meta(file: &Path, name: &str) -> PhotoMeta {
        let (w, h) = image_size(file).unwrap_or((0, 0));
        let e = Exif::read(file).unwrap_or_default();
        let rotated = matches!(e.orientation, 5..=8);
        let make = e.make.clone();
        let model = e.model.clone().map(|m| m.strip_prefix(make.as_deref().unwrap_or("")).unwrap_or(&m).trim().to_string());
        let camera = [make, model].into_iter().flatten().filter(|s| !s.is_empty()).collect::<Vec<_>>().join(" ");
        let taken = e.date_original.clone().or(e.date.clone());
        let fmt1 = |v: f64| format!("{v:.1}");
        PhotoMeta {
            name: name.to_string(),
            imported_at: now_ms(),
            taken_at: taken.and_then(|s| parse_exif_date(&s)),
            camera: (!camera.trim().is_empty()).then_some(camera),
            lens: e.lens.clone(),
            width: if rotated { h } else { w } as i32,
            height: if rotated { w } else { h } as i32,
            bytes: std::fs::metadata(file).map(|m| m.len() as i64).unwrap_or(0),
            iso: e.iso.map(|i| format!("ISO {i}")),
            shutter: e.exposure.filter(|&v| v > 0.0).map(|v| if v >= 1.0 { format!("{}s", fmt1(v)) } else { format!("1/{}s", (1.0 / v) as i64) }),
            aperture: e.f_number.filter(|&v| v > 0.0).map(|v| format!("f/{}", fmt1(v))),
            focal: e.focal.filter(|&v| v > 0.0).map(|v| format!("{v:.0} mm")),
            ..Default::default()
        }
    }

    /// "yyyy:MM:dd HH:mm:ss" in the phone's time zone (as SimpleDateFormat does), in ms.
    pub fn parse_exif_date(s: &str) -> Option<i64> {
        let s = s.trim();
        let num = |r: std::ops::Range<usize>| s.get(r)?.parse::<i32>().ok();
        if s.len() < 19 {
            return None;
        }
        let (y, mo, d, h, mi, se) = (num(0..4)?, num(5..7)?, num(8..10)?, num(11..13)?, num(14..16)?, num(17..19)?);
        let dt = gtk::glib::DateTime::from_local(y, mo, d, h, mi, se as f64).ok()?;
        Some(dt.to_unix() * 1000)
    }

    fn rd_u16(b: &[u8], be: bool) -> u32 {
        if be { u16::from_be_bytes([b[0], b[1]]) as u32 } else { u16::from_le_bytes([b[0], b[1]]) as u32 }
    }
    fn rd_u32(b: &[u8], be: bool) -> u32 {
        if be { u32::from_be_bytes([b[0], b[1], b[2], b[3]]) } else { u32::from_le_bytes([b[0], b[1], b[2], b[3]]) }
    }

    fn read_head(file: &Path, max: usize) -> Option<Vec<u8>> {
        let mut v = vec![];
        std::fs::File::open(file).ok()?.take(max as u64).read_to_end(&mut v).ok()?;
        Some(v)
    }

    /// Pixel size as stored (before EXIF rotation).
    pub fn image_size(file: &Path) -> Option<(u32, u32)> {
        let b = read_head(file, 4 << 20)?;
        if b.starts_with(&[0xFF, 0xD8]) {
            return jpeg_size(&b);
        }
        if b.starts_with(b"\x89PNG") && b.len() >= 24 {
            return Some((rd_u32(&b[16..], true), rd_u32(&b[20..], true)));
        }
        if b.starts_with(b"GIF8") && b.len() >= 10 {
            return Some((rd_u16(&b[6..], false), rd_u16(&b[8..], false)));
        }
        if b.starts_with(b"BM") && b.len() >= 26 {
            return Some((rd_u32(&b[18..], false), (rd_u32(&b[22..], false) as i32).unsigned_abs()));
        }
        if b.starts_with(b"RIFF") && b.len() >= 30 && &b[8..12] == b"WEBP" {
            return match &b[12..16] {
                b"VP8 " => Some((rd_u16(&b[26..], false) & 0x3FFF, rd_u16(&b[28..], false) & 0x3FFF)),
                b"VP8L" => {
                    let v = rd_u32(&b[21..], false);
                    Some(((v & 0x3FFF) + 1, ((v >> 14) & 0x3FFF) + 1))
                }
                b"VP8X" => {
                    let w = (b[24] as u32 | (b[25] as u32) << 8 | (b[26] as u32) << 16) + 1;
                    let h = (b[27] as u32 | (b[28] as u32) << 8 | (b[29] as u32) << 16) + 1;
                    Some((w, h))
                }
                _ => None,
            };
        }
        if b.len() > 12 && &b[4..8] == b"ftyp" {
            // HEIF/AVIF: the largest `ispe` is the primary picture (tiles and thumbnails are smaller).
            let mut best = None::<(u32, u32)>;
            let mut i = 0;
            while let Some(p) = b[i..].windows(4).position(|w| w == b"ispe") {
                let at = i + p + 4 + 4;
                if at + 8 <= b.len() {
                    let (w, h) = (rd_u32(&b[at..], true), rd_u32(&b[at + 4..], true));
                    if w > 0 && h > 0 && best.is_none_or(|(bw, bh)| w as u64 * h as u64 > bw as u64 * bh as u64) {
                        best = Some((w, h));
                    }
                }
                i += p + 4;
            }
            return best;
        }
        // TIFF and TIFF-based raws: the largest picture in IFD0 / its sub-IFDs, else EXIF's size.
        let e = Exif::from_tiff(tiff_start(&b)?, &b)?;
        e.size.or(Some(e.pixel_size).filter(|s| s.0 > 0 && s.1 > 0))
    }

    fn tiff_start(b: &[u8]) -> Option<usize> {
        if b.starts_with(b"II*\0") || b.starts_with(b"MM\0*") || b.starts_with(b"IIRO") || b.starts_with(b"IIRS") || b.starts_with(b"IIU\0") {
            Some(0)
        } else {
            None
        }
    }

    fn jpeg_size(b: &[u8]) -> Option<(u32, u32)> {
        let mut i = 2;
        while i + 9 < b.len() {
            if b[i] != 0xFF {
                i += 1;
                continue;
            }
            let m = b[i + 1];
            if m == 0xFF || m == 0x01 || (0xD0..=0xD7).contains(&m) {
                i += 1;
                continue;
            }
            let len = rd_u16(&b[i + 2..], true) as usize;
            if matches!(m, 0xC0..=0xC3 | 0xC5..=0xC7 | 0xC9..=0xCB | 0xCD..=0xCF) {
                return Some((rd_u16(&b[i + 7..], true), rd_u16(&b[i + 5..], true)));
            }
            i += 2 + len;
        }
        None
    }

    /// The EXIF fields LumenCtrl reads.
    #[derive(Default, Clone, Debug)]
    pub struct Exif {
        pub make: Option<String>,
        pub model: Option<String>,
        pub lens: Option<String>,
        pub date: Option<String>,
        pub date_original: Option<String>,
        pub orientation: u32,
        pub iso: Option<String>,
        pub exposure: Option<f64>,
        pub f_number: Option<f64>,
        pub focal: Option<f64>,
        /// Largest picture size found in the TIFF structure (for TIFF-based files).
        pub size: Option<(u32, u32)>,
        /// PixelXDimension / PixelYDimension.
        pub pixel_size: (u32, u32),
        /// The embedded thumbnail (IFD1 JPEG), as (offset, length) in the buffer it was read from.
        pub thumb: Option<(usize, usize)>,
    }

    impl Exif {
        pub fn read(file: &Path) -> Option<Exif> {
            let b = read_head(file, 4 << 20)?;
            let start = find_tiff(&b)?;
            Exif::from_tiff(start, &b)
        }

        /// Parses the TIFF structure starting at `base` in `b`.
        pub fn from_tiff(base: usize, b: &[u8]) -> Option<Exif> {
            let t = b.get(base..)?;
            if t.len() < 8 {
                return None;
            }
            let be = t.starts_with(b"MM");
            let ifd0 = rd_u32(&t[4..], be) as usize;
            let mut e = Exif::default();
            let mut seen = HashSet::new();
            let next = parse_ifd(t, be, ifd0, &mut e, &mut seen, 0);
            if next > 0 {
                // IFD1: the thumbnail.
                let mut e1 = Exif::default();
                parse_ifd(t, be, next, &mut e1, &mut seen, 0);
                if let Some((o, l)) = e1.thumb {
                    e.thumb = Some((base + o, l));
                }
            } else if let Some((o, l)) = e.thumb {
                e.thumb = Some((base + o, l));
            }
            Some(e)
        }
    }

    /// Where the TIFF header of the EXIF block starts: in a JPEG's APP1, a PNG eXIf chunk, a WebP
    /// EXIF chunk, a TIFF file itself, or (HEIF) after an "Exif\0\0" marker.
    pub fn find_tiff(b: &[u8]) -> Option<usize> {
        if let Some(s) = tiff_start(b) {
            return Some(s);
        }
        let is_tiff = |i: usize| b.get(i..i + 4).is_some_and(|h| h == b"II*\0" || h == b"MM\0*");
        if b.starts_with(&[0xFF, 0xD8]) {
            let mut i = 2;
            while i + 4 < b.len() && b[i] == 0xFF {
                let m = b[i + 1];
                if m == 0xDA || m == 0xD9 {
                    break;
                }
                let len = rd_u16(&b[i + 2..], true) as usize;
                if m == 0xE1 && b.get(i + 4..i + 10) == Some(b"Exif\0\0") && is_tiff(i + 10) {
                    return Some(i + 10);
                }
                i += 2 + len;
            }
            return None;
        }
        if b.starts_with(b"\x89PNG") {
            let mut i = 8;
            while i + 8 <= b.len() {
                let len = rd_u32(&b[i..], true) as usize;
                if &b[i + 4..i + 8] == b"eXIf" && is_tiff(i + 8) {
                    return Some(i + 8);
                }
                i += 12 + len;
            }
            return None;
        }
        if b.starts_with(b"RIFF") && b.get(8..12) == Some(b"WEBP") {
            let mut i = 12;
            while i + 8 <= b.len() {
                let len = rd_u32(&b[i + 4..], false) as usize;
                if &b[i..i + 4] == b"EXIF" {
                    let d = i + 8;
                    return if is_tiff(d) { Some(d) } else if b.get(d..d + 6) == Some(b"Exif\0\0") && is_tiff(d + 6) { Some(d + 6) } else { None };
                }
                i += 8 + len + (len & 1);
            }
            return None;
        }
        let mut i = 0;
        while let Some(p) = b[i..].windows(6).position(|w| w == b"Exif\0\0") {
            if is_tiff(i + p + 6) {
                return Some(i + p + 6);
            }
            i += p + 6;
        }
        None
    }

    /// Reads one IFD into `e`; returns the offset of the next IFD (0 = none).
    fn parse_ifd(t: &[u8], be: bool, off: usize, e: &mut Exif, seen: &mut HashSet<usize>, depth: u32) -> usize {
        if depth > 4 || off < 8 || off + 2 > t.len() || !seen.insert(off) {
            return 0;
        }
        let n = rd_u16(&t[off..], be) as usize;
        let (mut w, mut h) = (0u32, 0u32);
        let mut jpeg_off = None;
        let mut jpeg_len = None;
        for k in 0..n.min(512) {
            let p = off + 2 + k * 12;
            if p + 12 > t.len() {
                break;
            }
            let tag = rd_u16(&t[p..], be);
            let typ = rd_u16(&t[p + 2..], be);
            let count = rd_u32(&t[p + 4..], be) as usize;
            let unit = match typ {
                1 | 2 | 6 | 7 => 1,
                3 | 8 => 2,
                4 | 9 | 11 | 13 => 4,
                5 | 10 | 12 => 8,
                _ => continue,
            };
            let size = unit * count;
            let data = if size <= 4 { p + 8 } else { rd_u32(&t[p + 8..], be) as usize };
            let Some(v) = t.get(data..data.saturating_add(size)) else { continue };
            let uint = |i: usize| -> u32 {
                match typ {
                    3 | 8 => rd_u16(&v[i * 2..], be),
                    4 | 9 | 13 => rd_u32(&v[i * 4..], be),
                    1 | 6 | 7 => v[i] as u32,
                    _ => 0,
                }
            };
            let rational = || -> Option<f64> {
                if !(typ == 5 || typ == 10) || count == 0 {
                    return None;
                }
                let (a, b) = (rd_u32(v, be), rd_u32(&v[4..], be));
                let (a, b) = if typ == 10 { (a as i32 as f64, b as i32 as f64) } else { (a as f64, b as f64) };
                (b != 0.0).then(|| a / b)
            };
            let text = || -> Option<String> {
                if typ != 2 {
                    return None;
                }
                let s = String::from_utf8_lossy(v.split(|&c| c == 0).next().unwrap_or(&[])).trim().to_string();
                (!s.is_empty()).then_some(s)
            };
            if count == 0 {
                continue;
            }
            match tag {
                0x100 => w = uint(0),
                0x101 => h = uint(0),
                0x10F => e.make = e.make.take().or_else(text),
                0x110 => e.model = e.model.take().or_else(text),
                0x112 => e.orientation = uint(0),
                0x132 => e.date = e.date.take().or_else(text),
                0x201 => jpeg_off = Some(uint(0) as usize),
                0x202 => jpeg_len = Some(uint(0) as usize),
                0x829A => e.exposure = rational(),
                0x829D => e.f_number = rational(),
                0x8827 => e.iso = Some(uint(0).to_string()),
                0x9003 => e.date_original = text(),
                0x920A => e.focal = rational(),
                0xA434 => e.lens = text(),
                0xA002 => e.pixel_size.0 = uint(0),
                0xA003 => e.pixel_size.1 = uint(0),
                0x8769 | 0x14A => {
                    for i in 0..count.min(8) {
                        parse_ifd(t, be, uint(i) as usize, e, seen, depth + 1);
                    }
                }
                _ => {}
            }
        }
        if w > 0 && h > 0 && e.size.is_none_or(|(a, b)| w as u64 * h as u64 > a as u64 * b as u64) {
            e.size = Some((w, h));
        }
        if let (Some(o), Some(l)) = (jpeg_off, jpeg_len) {
            if l > 0 && o.saturating_add(l) <= t.len() && e.thumb.is_none() {
                e.thumb = Some((o, l));
            }
        }
        let after = off + 2 + n * 12;
        if after + 4 <= t.len() { rd_u32(&t[after..], be) as usize } else { 0 }
    }

    // ---- videos ----

    /// Video facts; None if it isn't a video (no picture track) LumenCtrl can read.
    pub fn read_video_meta(file: &Path, name: &str) -> Option<PhotoMeta> {
        let kind = sniff(file)?;
        let facts = if kind == Kind::Mp4 { mp4_facts(file).or_else(|| discover(file)) } else { discover(file) }?;
        let (w, h) = if facts.rotation % 180 != 0 { (facts.h, facts.w) } else { (facts.w, facts.h) };
        Some(PhotoMeta {
            name: name.to_string(),
            imported_at: now_ms(),
            taken_at: facts.date,
            width: w as i32,
            height: h as i32,
            bytes: std::fs::metadata(file).map(|m| m.len() as i64).unwrap_or(0),
            duration_ms: facts.duration_ms,
            has_audio: facts.audio,
            ..Default::default()
        })
    }

    /// Why this video can't be taken in, when it's for want of something that reads its format; None for anything else.
    pub fn no_reader(file: &Path) -> Option<String> {
        if sniff(file)? == Kind::Image {
            return None;
        }
        gst::init().ok()?;
        let uri = gtk::glib::filename_to_uri(file, None).ok()?;
        let missing = match gst_pbutils::Discoverer::new(gst::ClockTime::from_seconds(5)).ok()?.discover_uri(&uri) {
            Ok(info) => info.result() == gst_pbutils::DiscovererResult::MissingPlugins,
            Err(e) => crate::video::is_missing(&e),
        };
        missing.then(crate::video::no_reader)
    }

    #[derive(Default, Debug)]
    pub struct VideoFacts {
        pub w: u32,
        pub h: u32,
        pub rotation: i32,
        pub duration_ms: i64,
        pub audio: bool,
        pub date: Option<i64>,
    }

    /// Reads an MP4/MOV/3GP's `moov` (as MediaMetadataRetriever does): duration and date from
    /// `mvhd`, size and rotation from the video track, and whether there is a sound track.
    pub fn mp4_facts(file: &Path) -> Option<VideoFacts> {
        let mut f = std::fs::File::open(file).ok()?;
        let len = f.metadata().ok()?.len();
        let mut pos = 0u64;
        while pos + 8 <= len {
            let (size, typ, hdr) = box_header(&mut f, pos, len)?;
            if &typ == b"moov" {
                if size > 64 << 20 {
                    return None;
                }
                f.seek(SeekFrom::Start(pos + hdr)).ok()?;
                let mut moov = vec![0u8; (size - hdr) as usize];
                f.read_exact(&mut moov).ok()?;
                return parse_moov(&moov);
            }
            pos += size;
        }
        None
    }

    fn box_header(f: &mut std::fs::File, pos: u64, end: u64) -> Option<(u64, [u8; 4], u64)> {
        f.seek(SeekFrom::Start(pos)).ok()?;
        let mut h = [0u8; 16];
        f.read_exact(&mut h[..8]).ok()?;
        let typ = [h[4], h[5], h[6], h[7]];
        let mut size = u32::from_be_bytes([h[0], h[1], h[2], h[3]]) as u64;
        let mut hdr = 8;
        if size == 1 {
            f.read_exact(&mut h[8..16]).ok()?;
            size = u64::from_be_bytes(h[8..16].try_into().ok()?);
            hdr = 16;
        } else if size == 0 {
            size = end - pos;
        }
        (size >= hdr).then_some((size, typ, hdr))
    }

    /// The child boxes of a box body: (type, body).
    fn children(b: &[u8]) -> Vec<([u8; 4], &[u8])> {
        let mut out = vec![];
        let mut i = 0;
        while i + 8 <= b.len() {
            let mut size = rd_u32(&b[i..], true) as usize;
            let typ = [b[i + 4], b[i + 5], b[i + 6], b[i + 7]];
            let mut hdr = 8;
            if size == 1 && i + 16 <= b.len() {
                size = u64::from_be_bytes(b[i + 8..i + 16].try_into().unwrap()) as usize;
                hdr = 16;
            } else if size == 0 {
                size = b.len() - i;
            }
            if size < hdr || i + size > b.len() {
                break;
            }
            out.push((typ, &b[i + hdr..i + size]));
            i += size;
        }
        out
    }

    fn parse_moov(moov: &[u8]) -> Option<VideoFacts> {
        let mut v = VideoFacts::default();
        let mut has_video = false;
        for (typ, body) in children(moov) {
            match &typ {
                b"mvhd" if !body.is_empty() => {
                    let (created, scale, dur) = if body[0] == 1 && body.len() >= 32 {
                        (u64::from_be_bytes(body[4..12].try_into().ok()?), rd_u32(&body[20..], true) as u64, u64::from_be_bytes(body[24..32].try_into().ok()?))
                    } else if body.len() >= 20 {
                        (rd_u32(&body[4..], true) as u64, rd_u32(&body[12..], true) as u64, rd_u32(&body[16..], true) as u64)
                    } else {
                        continue;
                    };
                    if scale > 0 {
                        v.duration_ms = (dur as u128 * 1000 / scale as u128) as i64;
                    }
                    // Seconds since 1904; 0 means "not set".
                    if created > 2_082_844_800 {
                        v.date = Some((created as i64 - 2_082_844_800) * 1000);
                    }
                }
                b"trak" => {
                    let mut handler = [0u8; 4];
                    let mut tk = (0u32, 0u32, 0i32);
                    let mut sample_size = None;
                    for (t2, b2) in children(body) {
                        if &t2 == b"tkhd" && !b2.is_empty() {
                            let m = if b2[0] == 1 { 52 } else { 40 };
                            if b2.len() >= m + 44 {
                                let a = rd_u32(&b2[m..], true) as i32;
                                let bb = rd_u32(&b2[m + 4..], true) as i32;
                                let rot = match (a, bb) {
                                    (0, 0x10000) => 90,
                                    (0, -0x10000) => 270,
                                    (-0x10000, 0) => 180,
                                    _ => 0,
                                };
                                tk = (rd_u32(&b2[m + 36..], true) >> 16, rd_u32(&b2[m + 40..], true) >> 16, rot);
                            }
                        }
                        if &t2 == b"mdia" {
                            for (t3, b3) in children(b2) {
                                if &t3 == b"hdlr" && b3.len() >= 12 {
                                    handler.copy_from_slice(&b3[8..12]);
                                }
                                if &t3 == b"minf" {
                                    for (t4, b4) in children(b3) {
                                        if &t4 != b"stbl" {
                                            continue;
                                        }
                                        for (t5, b5) in children(b4) {
                                            // stsd: version/flags, count, then the first sample entry.
                                            if &t5 == b"stsd" && b5.len() >= 8 + 8 + 28 {
                                                let e = &b5[8 + 8..];
                                                sample_size = Some((rd_u16(&e[24..], true), rd_u16(&e[26..], true)));
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                    match &handler {
                        b"vide" if !has_video => {
                            has_video = true;
                            let (w, h) = sample_size.filter(|s| s.0 > 0 && s.1 > 0).unwrap_or((tk.0, tk.1));
                            v.w = w;
                            v.h = h;
                            v.rotation = tk.2;
                        }
                        b"soun" => v.audio = true,
                        _ => {}
                    }
                }
                _ => {}
            }
        }
        has_video.then_some(v)
    }

    /// Any other container (Matroska, WebM, AVI, MPEG-TS) through GStreamer's discoverer.
    pub fn discover(file: &Path) -> Option<VideoFacts> {
        use gst_pbutils::prelude::*;
        gst::init().ok()?;
        let uri = gtk::glib::filename_to_uri(file, None).ok()?;
        let d = gst_pbutils::Discoverer::new(gst::ClockTime::from_seconds(15)).ok()?;
        let info = d.discover_uri(&uri).ok()?;
        let vs = info.video_streams();
        let video = vs.iter().find(|s| !s.is_image())?;
        let mut v = VideoFacts {
            w: video.width(),
            h: video.height(),
            duration_ms: info.duration().map(|d| d.mseconds() as i64).unwrap_or(0),
            audio: !info.audio_streams().is_empty(),
            ..Default::default()
        };
        let top = info.stream_info().and_then(|s| s.tags());
        if let Some(tags) = video.tags().or_else(|| top.clone()) {
            if let Some(o) = tags.get::<gst::tags::ImageOrientation>() {
                v.rotation = match o.get() {
                    "rotate-90" | "flip-rotate-90" => 90,
                    "rotate-180" | "flip-rotate-180" => 180,
                    "rotate-270" | "flip-rotate-270" => 270,
                    _ => 0,
                };
            }
        }
        if let Some(tags) = top.or_else(|| video.tags()) {
            if let Some(dt) = tags.get::<gst::tags::DateTime>() {
                let dt = dt.get();
                if let Ok(g) = dt.to_g_date_time() {
                    v.date = Some(g.to_unix() * 1000);
                }
            }
        }
        Some(v)
    }
}

/// Tests that point `LUMENCTRL_DATA` somewhere take this, so they don't race on the variable.
#[cfg(test)]
pub(crate) static TEST_ENV: Mutex<()> = Mutex::new(());

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::params::Param;

    fn setup(name: &str) -> (PathBuf, Catalog) {
        let root = std::env::temp_dir().join(format!("lumen-cat-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let c = Catalog::at(root.join("library"), root.join("thumbs"));
        (root, c)
    }

    /// An edit with one AI mask.
    fn using(id: &str) -> EditParams {
        EditParams::from_value(&json!({"masks": [{"id": id, "type": "AI", "x1": 0.1, "y1": 0.1, "x2": 0.9, "y2": 0.9}]}))
    }

    #[test]
    fn a_value_moved_and_given_back_is_no_step() {
        // (A finger on its way past a slider.)
        let mut h = EditHistory::new(EditParams::default());
        let was = h.params().get(Param::Exposure);
        h.set_live(h.params().with(Param::Exposure, 1.0), "Exposure");
        assert!(h.is_live());
        h.set_live(h.params().with(Param::Exposure, was), "Exposure");
        assert!(!h.is_live() && !h.commit() && h.history().is_empty());
        h.set_live(h.params().with(Param::Exposure, 1.0), "Exposure");
        assert!(h.commit() && h.history().len() == 1);
        h.set_live(h.params().with(Param::Exposure, was), "Exposure");
        assert!(h.commit() && h.history().len() == 2);
    }

    #[test]
    fn side_files_stay_when_what_uses_them_cant_be_read() {
        let (root, c) = setup("prune");
        let id = "0a1b2c3d-0a1b-0a1b-0a1b-0a1b2c3d4e5f";
        std::fs::create_dir_all(c.dir()).unwrap();
        std::fs::write(c.dir().join(format!("{id}.jpg")), jpeg_with_exif()).unwrap();
        let p = c.photo(id);
        let names = ["aaaaaaa1", "aaaaaaa2", "aaaaaaa3"];
        let put = || {
            for n in names {
                std::fs::write(c.ai_mask_path(id, n), b"x").unwrap();
                std::fs::write(c.dir().join(format!("{id}.rm-{n}.png")), b"x").unwrap();
                std::fs::write(c.music_path(id, n), b"x").unwrap();
            }
        };
        let left = |infix: &str, suffix: &str| c.side_files(id, infix, suffix).len();
        let all = || (left(".ai-", ".png"), left(".rm-", ".png"), left(".music-", ""));
        let clean = |f: &Path| {
            for e in std::fs::read_dir(c.dir()).unwrap().flatten() {
                if e.file_name().to_string_lossy().contains(".unreadable-") {
                    std::fs::remove_file(e.path()).unwrap();
                }
            }
            let _ = std::fs::remove_file(f);
        };
        let edit = json!({"masks": [{"id": names[0], "type": "A NEW KIND"}]}).to_string();
        for damaged in [&p.sidecar, &c.versions_file(id)] {
            for text in ["{\"mas", "", "null", "7"] {
                put();
                std::fs::write(&p.sidecar, &edit).unwrap();
                std::fs::write(damaged, text).unwrap();
                // As the editor does: opened, nothing changed, closed.
                let (params, versions) = (c.load_params(&p), c.versions(&p));
                assert!(versions.is_empty());
                let _ = c.save_params(&p, &params);
                c.prune_side_files(&p, &[params]);
                assert_eq!(all(), (3, 3, 3), "{text:?} in {damaged:?}");
                // Later, too, as long as the copy is kept.
                c.prune_side_files(&p, &[]);
                assert_eq!(all(), (3, 3, 3));
                clean(damaged);
            }
        }
        // All can be read: what the saved edit, a version or the editor uses stays, also in a form not known here.
        put();
        std::fs::write(&p.sidecar, &edit).unwrap();
        c.save_versions(&p, &[Version { name: "v".into(), created_at: 1, params: EditParams { video: crate::model::params::VideoEdit { music_id: Some(names[1].into()), ..Default::default() }, ..Default::default() } }]).unwrap();
        c.prune_side_files(&p, &[]);
        assert_eq!(all(), (2, 2, 2));
        c.save_params(&p, &EditParams::default()).unwrap();
        c.save_versions(&p, &[]).unwrap();
        c.prune_side_files(&p, &[]);
        assert_eq!(all(), (0, 0, 0));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn an_edit_that_cant_be_opened_isnt_removed() {
        use std::os::unix::fs::PermissionsExt;
        unsafe extern "C" {
            fn setfsuid(uid: u32) -> i32;
        }
        // (Refused as for an ordinary user, also when the tests run as root.)
        unsafe { setfsuid(65534) };
        let (root, c) = setup("keepoff");
        let id = "0a1b2c3d-0a1b-0a1b-0a1b-0a1b2c3d4e6f";
        std::fs::write(c.dir().join(format!("{id}.jpg")), jpeg_with_exif()).unwrap();
        let p = c.photo(id);
        c.save_params(&p, &using("aaaaaaa1")).unwrap();
        std::fs::set_permissions(&p.sidecar, std::fs::Permissions::from_mode(0o000)).unwrap();
        assert!(c.load_params(&p).is_default());
        assert!(c.save_params(&p, &EditParams::default()).is_err() && p.sidecar.symlink_metadata().is_ok());
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A JPEG with an EXIF block: Make, Model, DateTimeOriginal, ISO, exposure, orientation 6.
    fn jpeg_with_exif() -> Vec<u8> {
        let base = encode_jpeg(&Rgba::filled(16, 8, [10, 20, 30, 255]), 90).unwrap();
        // TIFF, little endian: IFD0 {Make, Model, Orientation, ExifIFD}, Exif IFD {ExposureTime, FNumber, ISO, DateTimeOriginal}.
        let mut t: Vec<u8> = b"II*\0".to_vec();
        t.extend_from_slice(&8u32.to_le_bytes());
        let ifd0_n = 4u16;
        let ifd0_size = 2 + 12 * ifd0_n as usize + 4;
        let exif_off = 8 + ifd0_size;
        let exif_n = 4u16;
        let exif_size = 2 + 12 * exif_n as usize + 4;
        let mut data_off = exif_off + exif_size;
        let mut data: Vec<u8> = vec![];
        let mut entry = |t: &mut Vec<u8>, tag: u16, typ: u16, count: u32, inline: Option<u32>, bytes: &[u8]| {
            t.extend_from_slice(&tag.to_le_bytes());
            t.extend_from_slice(&typ.to_le_bytes());
            t.extend_from_slice(&count.to_le_bytes());
            match inline {
                Some(v) => t.extend_from_slice(&v.to_le_bytes()),
                None => {
                    t.extend_from_slice(&(data_off as u32).to_le_bytes());
                    data.extend_from_slice(bytes);
                    data_off += bytes.len();
                }
            }
        };
        t.extend_from_slice(&ifd0_n.to_le_bytes());
        entry(&mut t, 0x10F, 2, 6, None, b"Canon\0");
        entry(&mut t, 0x110, 2, 12, None, b"Canon EOS R\0");
        entry(&mut t, 0x112, 3, 1, Some(6), &[]);
        entry(&mut t, 0x8769, 4, 1, Some(exif_off as u32), &[]);
        t.extend_from_slice(&0u32.to_le_bytes());
        t.extend_from_slice(&exif_n.to_le_bytes());
        let mut r1 = 1u32.to_le_bytes().to_vec();
        r1.extend_from_slice(&250u32.to_le_bytes());
        entry(&mut t, 0x829A, 5, 1, None, &r1);
        let mut r2 = 28u32.to_le_bytes().to_vec();
        r2.extend_from_slice(&10u32.to_le_bytes());
        entry(&mut t, 0x829D, 5, 1, None, &r2);
        entry(&mut t, 0x8827, 3, 1, Some(400), &[]);
        entry(&mut t, 0x9003, 2, 20, None, b"2024:05:17 10:30:00\0");
        t.extend_from_slice(&0u32.to_le_bytes());
        t.extend_from_slice(&data);
        let mut app1 = b"Exif\0\0".to_vec();
        app1.extend_from_slice(&t);
        let mut out = vec![0xFF, 0xD8, 0xFF, 0xE1];
        out.extend_from_slice(&((app1.len() + 2) as u16).to_be_bytes());
        out.extend_from_slice(&app1);
        out.extend_from_slice(&base[2..]);
        out
    }

    #[test]
    fn import_reads_facts_and_names_files_itself() {
        let _g = TEST_ENV.lock().unwrap_or_else(|e| e.into_inner());
        let (root, c) = setup("import");
        let src = root.join("IMG_0001.JPG");
        std::fs::write(&src, jpeg_with_exif()).unwrap();
        let junk = root.join("notes.txt");
        std::fs::write(&junk, "hello there, not a photo").unwrap();
        let ids = c.import(&[src.clone(), junk]);
        assert_eq!(ids.len(), 1);
        assert!(is_photo_id(&ids[0]));
        assert!(src.exists(), "import copies");
        let p = c.photo(&ids[0]);
        assert_eq!(p.original.file_name().unwrap().to_string_lossy(), format!("{}.img", ids[0]));
        assert!(!p.is_video() && !p.edited);
        let m = &p.meta;
        assert_eq!(m.name, "IMG_0001.JPG");
        assert_eq!((m.width, m.height), (8, 16), "rotated by EXIF orientation 6");
        assert_eq!(m.camera.as_deref(), Some("Canon EOS R"));
        assert_eq!(m.iso.as_deref(), Some("ISO 400"));
        assert_eq!(m.shutter.as_deref(), Some("1/250s"));
        assert_eq!(m.aperture.as_deref(), Some("f/2.8"));
        assert!(m.taken_at.is_some());
        assert!(m.search_text().contains("2024-05-17"));
        assert!(m.search_text().contains("canon eos r"));
        // Nothing but the photo's own files.
        let names: Vec<String> = std::fs::read_dir(c.dir()).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().to_string()).collect();
        assert!(names.iter().all(|n| library_file_id(n).is_some()), "{names:?}");
        // Video by content.
        let mut mp4 = vec![];
        let bx = |t: &[u8], body: &[u8]| -> Vec<u8> {
            let mut v = ((body.len() + 8) as u32).to_be_bytes().to_vec();
            v.extend_from_slice(t);
            v.extend_from_slice(body);
            v
        };
        mp4.extend(bx(b"ftyp", b"isom\0\0\0\0isommp41"));
        let mut mvhd = vec![0u8; 100];
        mvhd[12..16].copy_from_slice(&1000u32.to_be_bytes());
        mvhd[16..20].copy_from_slice(&5500u32.to_be_bytes());
        let mut tkhd = vec![0u8; 84];
        tkhd[40..44].copy_from_slice(&0x10000u32.to_be_bytes());
        tkhd[76..80].copy_from_slice(&(640u32 << 16).to_be_bytes());
        tkhd[80..84].copy_from_slice(&(480u32 << 16).to_be_bytes());
        let mut hdlr = vec![0u8; 24];
        hdlr[8..12].copy_from_slice(b"vide");
        let mut shdlr = hdlr.clone();
        shdlr[8..12].copy_from_slice(b"soun");
        let trak = [bx(b"tkhd", &tkhd), bx(b"mdia", &bx(b"hdlr", &hdlr))].concat();
        let strak = bx(b"mdia", &bx(b"hdlr", &shdlr));
        mp4.extend(bx(b"moov", &[bx(b"mvhd", &mvhd), bx(b"trak", &trak), bx(b"trak", &strak)].concat()));
        let v = root.join("clip.mp4");
        std::fs::write(&v, &mp4).unwrap();
        let vid = c.import(&[v]);
        assert_eq!(vid.len(), 1);
        let pv = c.photo(&vid[0]);
        assert!(pv.is_video());
        assert_eq!((pv.meta.width, pv.meta.height, pv.meta.duration_ms, pv.meta.has_audio), (640, 480, 5500, true));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_photo_that_is_only_half_deleted_stays() {
        let (root, c) = setup("half-deleted");
        let id = c.import_rgba(&Rgba::filled(4, 4, [200, 0, 0, 255]), "One").unwrap();
        // A folder with something in it can't be deleted as a file, by nobody.
        let stuck = c.versions_file(&id);
        std::fs::create_dir_all(stuck.join("x")).unwrap();
        assert!(!c.delete(&c.photo(&id)) && c.photos().len() == 1);
        std::fs::remove_dir_all(&stuck).unwrap();
        assert!(c.delete(&c.photo(&id)) && c.photos().is_empty() && c.files_of(&id).is_empty());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn rate_flag_albums_filters_versions_delete() {
        let _g = TEST_ENV.lock().unwrap_or_else(|e| e.into_inner());
        let (root, c) = setup("ops");
        let src = root.join("a.jpg");
        std::fs::write(&src, encode_jpeg(&Rgba::filled(4, 4, [1, 2, 3, 255]), 90).unwrap()).unwrap();
        let ids = c.import(&[src.clone(), src.clone(), src.clone()]);
        assert_eq!(ids.len(), 3);
        c.rate(&ids[..1], 5);
        c.flag(&ids[1..2], -1);
        c.flag(&ids[2..3], 1);
        let a = c.create_album("  ").unwrap();
        assert_eq!(a.name, "Album");
        c.rename_album(&a.id, "Holiday");
        c.add_to_album(&ids[..2], &a.id);
        c.add_to_album(&ids[..1], &a.id);
        assert_eq!(c.photo(&ids[0]).meta.albums, vec![a.id.clone()]);
        let fresh = Catalog::at(c.dir().to_path_buf(), root.join("thumbs"));
        assert_eq!(fresh.photo(&ids[0]).meta.rating, 5, "meta is on disk");
        assert_eq!(fresh.albums(), vec![Album { id: a.id.clone(), name: "Holiday".into() }]);

        let all = c.photos();
        assert_eq!(filter_photos(&all, "", LibFilter::All, None, SortOrder::Newest).len(), 2);
        assert_eq!(filter_photos(&all, "", LibFilter::Rejected, None, SortOrder::Newest)[0].id, ids[1]);
        assert_eq!(filter_photos(&all, "", LibFilter::Picks, None, SortOrder::Newest)[0].id, ids[2]);
        assert_eq!(filter_photos(&all, "", LibFilter::Rated, None, SortOrder::Newest)[0].id, ids[0]);
        assert_eq!(filter_photos(&all, "", LibFilter::All, Some(&a.id), SortOrder::Oldest).len(), 1);
        assert_eq!(filter_photos(&all, "A.JPG", LibFilter::All, None, SortOrder::Imported).len(), 2);
        assert!(filter_photos(&all, "zzz", LibFilter::All, None, SortOrder::Newest).is_empty());

        // Edits, versions and history.
        let p = c.photo(&ids[0]);
        let edit = EditParams::default().with(Param::Exposure, 1.0);
        c.save_params(&p, &edit).unwrap();
        let p = c.photo(&ids[0]);
        assert!(p.edited);
        assert_eq!(c.load_params(&p), edit);
        let v = Catalog::new_version(&[], &edit);
        c.save_versions(&p, std::slice::from_ref(&v)).unwrap();
        assert_eq!(c.versions(&p), vec![v.clone()]);
        let mut h = EditHistory::new(EditParams::default());
        assert!(h.edit("Exposure", |e| e.with(Param::Exposure, 0.5)));
        h.set_live(h.params().with(Param::Contrast, 0.2), "Contrast");
        assert!(h.commit());
        assert!(h.restore(&v));
        assert_eq!(h.history().len(), 3);
        h.undo_to(1);
        assert_eq!(h.params().get(Param::Exposure), 0.5);
        assert!(h.redo() && h.can_undo() && h.can_redo());
        c.save_params(&p, &EditParams::default()).unwrap();
        assert!(!c.photo(&ids[0]).edited);

        // Side files go with the photo.
        c.save_ai_mask(&p, "m1", &Gray { w: 1, h: 1, px: vec![9] }).unwrap();
        c.save_ai_mask(&p, "m2", &Gray { w: 1, h: 1, px: vec![9] }).unwrap();
        c.save_params(&p, &using("m1")).unwrap();
        c.save_versions(&p, &[]).unwrap();
        c.prune_side_files(&p, &[]);
        assert_eq!(c.load_ai_masks(&p).len(), 1);
        std::fs::write(c.music_path(&p.id, "0123abcd"), b"m").unwrap();
        std::fs::write(c.denoise_path(&p.id), b"d").unwrap();
        c.save_thumb(&p.id, &Rgba::filled(4, 4, [0, 0, 0, 255])).unwrap();
        let dup = c.duplicate(&c.photo(&ids[0])).unwrap();
        assert_eq!(c.files_of(&dup).len(), c.files_of(&ids[0]).len());
        c.delete_album(&a.id);
        assert!(c.albums().is_empty() && c.photo(&ids[0]).meta.albums.is_empty());
        c.delete(&c.photo(&ids[0]));
        assert!(c.files_of(&ids[0]).is_empty());
        assert_eq!(c.photos().len(), 3);
        let _ = std::fs::remove_dir_all(&root);
    }
}
