// SPDX-License-Identifier: GPL-3.0-only
//! Library export and import (data/LibraryArchive.kt): one ZIP file with every photo and video
//! (the untouched originals), their edits, saved versions, ratings, flags, albums, AI masks,
//! denoised copies, object-removal patches, video music, your presets and your LUTs. Import adds
//! what isn't in the library yet and never replaces or deletes anything that is.
//!
//! Archive layout: `lumen-library.json` (what it is), `library/…` (files exactly as LumenCtrl
//! stores them), `presets.json`, `luts/luts.json`, `luts/<id>.lut`.
//!
//! The ZIP is written the way Android's java.util.zip.ZipOutputStream writes it (every entry
//! deflated at the fastest level, sizes in a data descriptor after the data, ZIP64 when an entry
//! or the archive passes 4 GB), and read front to back the way ZipInputStream reads it, so files
//! move both ways. Both stream: nothing has to fit in memory.
//!
//! Safety, as on Android: entry names are checked against the names LumenCtrl itself uses and
//! never used as paths (no zip-slip), JSON entries are read only up to 8 MB, and files are
//! staged and refused once they would leave less than 200 MB free. Stricter than Android: a
//! deflated entry that grows more than 1000 times (past 64 MB) is refused as a zip bomb, and the
//! CRC and sizes of every entry are checked.

use std::collections::HashSet;
use std::io::{self, BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use miniz_oxide::deflate::core::{CompressorOxide, create_comp_flags_from_zip_params};
use miniz_oxide::inflate::stream::InflateState;
use miniz_oxide::{DataFormat, MZError, MZFlush, MZStatus};
use serde_json::{Value, json};

use crate::data::catalog::library_file_id;
use crate::data::luts::{self, LutInfo};
use crate::data::paths;
use crate::data::protected::{self, Opening, Problem, Sealing};
use crate::data::user_presets::{self, UserPresets};

pub const FORMAT: &str = "lumen-library";
pub const MANIFEST: &str = "lumen-library.json";
const JSON_MAX: usize = 8 * 1024 * 1024;
const SPACE_RESERVE: i64 = 200 * 1024 * 1024;
const BUF: usize = 1 << 16;

/// What a library file holds (shown before importing).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Summary {
    pub photos: usize,
    /// Photos in the file that the library already has (skipped).
    pub already_here: usize,
    pub albums: usize,
    pub presets: usize,
    pub luts: usize,
    pub bytes: u64,
}

impl Summary {
    /// Photos that importing would add.
    pub fn new_photos(&self) -> usize {
        self.photos - self.already_here
    }
}

/// What an import added.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ImportResult {
    pub photos: usize,
    pub albums: usize,
    pub presets: usize,
    pub luts: usize,
}

#[derive(Debug)]
pub enum ArchiveError {
    /// Not a LumenCtrl library file.
    NotALibrary,
    /// Protected, and no password was given.
    NeedsPassword,
    WrongPassword,
    /// A protected file that was changed or cut off.
    Damaged,
    Cancelled,
    Io(String),
}

impl std::fmt::Display for ArchiveError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ArchiveError::NotALibrary => write!(f, "{}", crate::i18n::t("Not a LumenCtrl library file")),
            ArchiveError::NeedsPassword => write!(f, "{}", crate::i18n::t("This library file is protected. Type the password it was exported with.")),
            ArchiveError::WrongPassword => write!(f, "{}", crate::i18n::t("Wrong password")),
            ArchiveError::Damaged => write!(f, "{}", crate::i18n::t("This file is damaged or incomplete")),
            ArchiveError::Cancelled => write!(f, "{}", crate::i18n::t("Cancelled")),
            ArchiveError::Io(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for ArchiveError {}

impl From<io::Error> for ArchiveError {
    fn from(e: io::Error) -> Self {
        match protected::problem_of(&e) {
            Some(Problem::WrongPassword) => return ArchiveError::WrongPassword,
            Some(Problem::Damaged) => return ArchiveError::Damaged,
            None => {}
        }
        if e.kind() == io::ErrorKind::Interrupted { ArchiveError::Cancelled } else { ArchiveError::Io(e.to_string()) }
    }
}

fn cancelled() -> io::Error {
    io::Error::new(io::ErrorKind::Interrupted, "cancelled")
}

// ------------------------------------------------------------------------------------------ export

/// Where the ZIP goes: the file itself, or sealed with a password on the way (never written as an
/// ordinary ZIP first).
enum Sink {
    Plain(std::fs::File),
    Sealed(Box<Sealing<std::fs::File>>),
}

impl Sink {
    fn finish(self) -> io::Result<std::fs::File> {
        match self {
            Sink::Plain(f) => Ok(f),
            Sink::Sealed(s) => s.finish(),
        }
    }
}

impl Write for Sink {
    fn write(&mut self, b: &[u8]) -> io::Result<usize> {
        match self {
            Sink::Plain(f) => f.write(b),
            Sink::Sealed(s) => s.write(b),
        }
    }
    fn flush(&mut self) -> io::Result<()> {
        match self {
            Sink::Plain(f) => f.flush(),
            Sink::Sealed(s) => s.flush(),
        }
    }
}

/// Writes the whole library to `dest`, protected when there's a `password`. `progress` gets (files done, files in total). A cancelled
/// or failed export leaves no file behind. Call off the main thread.
pub fn export(dest: &Path, password: Option<&str>, progress: &dyn Fn(usize, usize), cancel: &AtomicBool) -> Result<(), ArchiveError> {
    let lib = paths::library_dir();
    let mut files: Vec<PathBuf> = std::fs::read_dir(&lib)?
        .flatten()
        .filter(|e| e.file_type().map(|t| t.is_file()).unwrap_or(false))
        .filter(|e| library_file_id(&e.file_name().to_string_lossy()).is_some())
        .map(|e| e.path())
        .collect();
    files.sort();
    // Android's export leaves the album list out (its name pattern doesn't match it), so album
    // names are lost on the way; it is included here, and Android's import reads it.
    let albums = lib.join("albums.json");
    // The LUTs that can't be listed would be missing in it without a word.
    crate::intact::bytes(&luts::index_file())?;
    let luts = luts::list();
    let presets = paths::files_dir().join("presets.json");
    let total = files.len() + luts.len() + 2;
    let photos = files.iter().filter(|f| f.extension().is_some_and(|e| e == "img" || e == "vid")).count();

    let tmp = PathBuf::from(format!("{}.part", dest.display()));
    let r = (|| -> Result<(), ArchiveError> {
        let file = std::fs::File::create(&tmp)?;
        let sink = match password {
            Some(p) => Sink::Sealed(Box::new(Sealing::new(file, p)?)),
            None => Sink::Plain(file),
        };
        let mut zip = ZipWriter::new(BufWriter::with_capacity(BUF, sink));
        let manifest = json!({"format": FORMAT, "version": 1, "created": crate::data::catalog::now_ms(), "photos": photos});
        zip.add(MANIFEST, None, &mut serde_json::to_string_pretty(&manifest).unwrap_or_default().as_bytes(), cancel)?;
        let mut done = 0;
        for f in &files {
            let name = f.file_name().unwrap().to_string_lossy();
            zip.add(&format!("library/{name}"), mtime(f), &mut std::fs::File::open(f)?, cancel)?;
            done += 1;
            progress(done, total);
        }
        if albums.is_file() {
            zip.add("library/albums.json", mtime(&albums), &mut std::fs::File::open(&albums)?, cancel)?;
        }
        if presets.is_file() {
            zip.add("presets.json", None, &mut std::fs::File::open(&presets)?, cancel)?;
        }
        done += 1;
        progress(done, total);
        let mut index = vec![];
        for l in &luts {
            let Some(f) = luts::file_of(&l.id) else { continue };
            index.push(json!({"id": l.id, "name": l.name, "size": l.size}));
            zip.add(&format!("luts/{}.lut", l.id), None, &mut std::fs::File::open(f)?, cancel)?;
            done += 1;
            progress(done, total);
        }
        zip.add("luts/luts.json", None, &mut Value::Array(index).to_string().as_bytes(), cancel)?;
        let mut w = zip.finish()?;
        w.flush()?;
        w.into_inner().map_err(|e| e.into_error())?.finish()?.sync_all()?;
        std::fs::rename(&tmp, dest)?;
        progress(total, total);
        Ok(())
    })();
    if r.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    r
}

fn mtime(f: &Path) -> Option<i64> {
    let t = std::fs::metadata(f).ok()?.modified().ok()?;
    Some(t.duration_since(std::time::UNIX_EPOCH).ok()?.as_millis() as i64)
}

// ------------------------------------------------------------------------------------------ import

fn existing_ids(lib: &Path) -> HashSet<String> {
    std::fs::read_dir(lib)
        .map(|rd| {
            rd.flatten()
                .filter_map(|e| {
                    let n = e.file_name().to_string_lossy().to_string();
                    n.strip_suffix(".img").or_else(|| n.strip_suffix(".vid")).map(String::from)
                })
                .collect()
        })
        .unwrap_or_default()
}

fn is_original(name: &str) -> bool {
    name.ends_with(".img") || name.ends_with(".vid")
}

fn read_limited(input: &mut dyn Read, max: usize) -> io::Result<Vec<u8>> {
    let mut out = vec![];
    let n = input.take(max as u64 + 1).read_to_end(&mut out)?;
    if n > max {
        return Err(io::Error::other("Entry too large"));
    }
    Ok(out)
}

fn read_json(input: &mut dyn Read, max: usize) -> io::Result<String> {
    Ok(String::from_utf8_lossy(&read_limited(input, max)?).into_owned())
}

fn skip_counting(input: &mut dyn Read) -> io::Result<u64> {
    io::copy(input, &mut io::sink())
}

/// Copies an entry to `target`, refusing to go past `budget` bytes (the free space, with room to spare).
fn copy_limited(input: &mut dyn Read, target: &Path, budget: i64) -> io::Result<i64> {
    let mut out = std::fs::File::create(target)?;
    let mut buf = vec![0u8; BUF];
    let mut total: i64 = 0;
    loop {
        let n = input.read(&mut buf)?;
        if n == 0 {
            break;
        }
        total += n as i64;
        if total > budget {
            return Err(io::Error::other(crate::i18n::t("Not enough free space on the phone")));
        }
        out.write_all(&buf[..n])?;
    }
    Ok(total)
}

fn free_space(dir: &Path) -> i64 {
    use gtk::gio::prelude::*;
    gtk::gio::File::for_path(dir)
        .query_filesystem_info("filesystem::free", gtk::gio::Cancellable::NONE)
        .map(|i| i.attribute_uint64("filesystem::free").min(i64::MAX as u64) as i64)
        .unwrap_or(i64::MAX / 2)
}

fn manifest_ok(input: &mut dyn Read) -> bool {
    read_limited(input, 64 * 1024)
        .ok()
        .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
        .is_some_and(|o| o.get("format").and_then(|v| v.as_str()) == Some(FORMAT))
}

fn json_array_len(text: &str) -> usize {
    match serde_json::from_str::<Value>(text) {
        Ok(Value::Array(a)) => a.len(),
        _ => 0,
    }
}

/// Reads what's in the file without changing anything. `NotALibrary` for anything else.
pub fn inspect(src: &Path, password: Option<&str>, cancel: &AtomicBool) -> Result<Summary, ArchiveError> {
    let existing = existing_ids(&paths::library_dir());
    let mut manifest = false;
    let mut photos = HashSet::new();
    let (mut albums, mut presets, mut luts, mut bytes) = (0, 0, 0, 0u64);
    read_zip(src, password, cancel, &mut |name, input, _| {
        match name {
            MANIFEST => manifest = manifest_ok(input),
            "library/albums.json" => albums = read_json(input, JSON_MAX).map(|s| json_array_len(&s)).unwrap_or(0),
            "presets.json" => presets = read_json(input, JSON_MAX).ok().and_then(|s| user_presets::parse(&s).ok()).map(|l| l.len()).unwrap_or(0),
            "luts/luts.json" => luts = read_json(input, JSON_MAX).map(|s| json_array_len(&s)).unwrap_or(0),
            _ => {
                if let Some(file) = name.strip_prefix("library/") {
                    if let Some(id) = library_file_id(file) {
                        if is_original(file) {
                            photos.insert(id.to_string());
                        }
                    }
                }
                bytes += skip_counting(input)?;
            }
        }
        Ok(())
    })?;
    if !manifest {
        return Err(ArchiveError::NotALibrary);
    }
    let already_here = photos.iter().filter(|p| existing.contains(*p)).count();
    Ok(Summary { photos: photos.len(), already_here, albums, presets, luts, bytes })
}

/// Adds everything from the file that isn't here yet. Files are first written to a private
/// staging folder and only moved into the library once the whole file was read, so a broken (or
/// cancelled) file adds nothing. `progress` gets (library files staged, fraction of the file
/// read). Call off the main thread.
pub fn import(src: &Path, password: Option<&str>, progress: &dyn Fn(usize, f32), cancel: &AtomicBool) -> Result<ImportResult, ArchiveError> {
    let files_dir = paths::files_dir();
    let lib = paths::library_dir();
    let existing = existing_ids(&lib);
    let staging = files_dir.join("import-staging");
    let _ = std::fs::remove_dir_all(&staging);
    let lut_stage = staging.join("luts");
    let lib_stage = staging.join("library");
    std::fs::create_dir_all(&lut_stage)?;
    std::fs::create_dir_all(&lib_stage)?;
    let r = (|| -> Result<ImportResult, ArchiveError> {
        let mut albums_json: Option<String> = None;
        let mut presets_json: Option<String> = None;
        let mut lut_index: Option<String> = None;
        let mut manifest = false;
        let mut count = 0;
        let free = free_space(&files_dir);
        let mut written: i64 = 0;
        read_zip(src, password, cancel, &mut |name, input, frac| {
            match name {
                MANIFEST => manifest = manifest_ok(input),
                "library/albums.json" => albums_json = Some(read_json(input, JSON_MAX)?),
                "presets.json" => presets_json = Some(read_json(input, JSON_MAX)?),
                "luts/luts.json" => lut_index = Some(read_json(input, JSON_MAX)?),
                _ => {
                    if let Some(id) = name.strip_prefix("luts/").and_then(|n| n.strip_suffix(".lut")).filter(|id| luts::is_valid_id(id)) {
                        written += copy_limited(input, &lut_stage.join(format!("{id}.lut")), free - written - SPACE_RESERVE)?;
                    } else if let Some(file) = name.strip_prefix("library/") {
                        // Only files of photos that aren't in the library yet; names are checked, never trusted as paths.
                        match library_file_id(file) {
                            Some(id) if !existing.contains(id) => {
                                written += copy_limited(input, &lib_stage.join(file), free - written - SPACE_RESERVE)?;
                                count += 1;
                                progress(count, frac);
                            }
                            _ => {
                                skip_counting(input)?;
                            }
                        }
                    } else {
                        skip_counting(input)?;
                    }
                }
            }
            Ok(())
        })?;
        if !manifest {
            return Err(ArchiveError::NotALibrary);
        }

        // A photo is added only with its original; stray files of a photo without one are left out.
        let staged: Vec<String> = std::fs::read_dir(&lib_stage)?.flatten().map(|e| e.file_name().to_string_lossy().to_string()).collect();
        let ids: HashSet<String> = staged.iter().filter(|n| is_original(n)).filter_map(|n| library_file_id(n).map(String::from)).collect();
        let mut photos = 0;
        for n in &staged {
            let Some(id) = library_file_id(n) else { continue };
            if !ids.contains(id) {
                continue;
            }
            let target = lib.join(n);
            if target.exists() {
                continue; // never replace what's here
            }
            let f = lib_stage.join(n);
            if std::fs::rename(&f, &target).is_err() {
                std::fs::copy(&f, &target)?;
                let _ = std::fs::remove_file(&f);
            }
            if is_original(n) {
                photos += 1;
            }
        }

        // Albums: add the ones the library doesn't have, by id.
        let mut albums = 0;
        if let Some(Ok(Value::Array(incoming))) = albums_json.map(|j| serde_json::from_str::<Value>(&j)) {
            let file = lib.join("albums.json");
            let current = if file.exists() {
                match std::fs::read_to_string(&file).ok().and_then(|s| serde_json::from_str::<Value>(&s).ok()) {
                    Some(Value::Array(a)) => Some(a),
                    _ => None, // can't read ours: leave it alone
                }
            } else {
                Some(vec![])
            };
            if let Some(mut current) = current {
                let mut have: HashSet<String> = current.iter().filter_map(|o| o.get("id").and_then(|v| v.as_str()).map(String::from)).collect();
                for o in &incoming {
                    let id = o.get("id").and_then(|v| v.as_str()).unwrap_or("");
                    let name: String = o.get("name").and_then(|v| v.as_str()).unwrap_or("").chars().take(40).collect();
                    if id.trim().is_empty() || id.chars().count() > 40 || name.trim().is_empty() || have.contains(id) {
                        continue;
                    }
                    current.push(json!({"id": id, "name": name}));
                    have.insert(id.to_string());
                    albums += 1;
                }
                if albums > 0 {
                    let tmp = lib.join("albums.json.tmp");
                    std::fs::write(&tmp, Value::Array(current).to_string())?;
                    std::fs::rename(&tmp, &file)?;
                }
            }
        }

        // Presets: add the ones with ids the library doesn't have.
        let mut presets = 0;
        if let Some(json) = presets_json {
            let store = UserPresets::new(&files_dir);
            let ours_ok = !store.file.exists() || std::fs::read_to_string(&store.file).ok().is_some_and(|s| user_presets::parse(&s).is_ok());
            if ours_ok {
                let mine = store.load();
                let add: Vec<_> = user_presets::parse(&json).unwrap_or_default().into_iter().filter(|p| !mine.iter().any(|m| m.id == p.id)).collect();
                if !add.is_empty() {
                    presets = add.len();
                    let all: Vec<_> = mine.into_iter().chain(add).collect();
                    store.save(&all)?;
                }
            }
        }

        // LUTs: by id, from the staged tables.
        let mut luts_added = 0;
        if let Some(Ok(Value::Array(a))) = lut_index.map(|j| serde_json::from_str::<Value>(&j)) {
            for o in &a {
                let id = o.get("id").and_then(|v| v.as_str()).unwrap_or("");
                if !luts::is_valid_id(id) {
                    continue;
                }
                let f = lut_stage.join(format!("{id}.lut"));
                let name = o.get("name").and_then(|v| v.as_str()).filter(|s| !s.trim().is_empty()).unwrap_or("LUT");
                let size = o.get("size").and_then(|v| v.as_u64()).unwrap_or(0) as usize;
                if f.exists() && luts::restore(&LutInfo { id: id.to_string(), name: name.to_string(), size }, &f) {
                    luts_added += 1;
                }
            }
        }
        progress(count, 1.0);
        Ok(ImportResult { photos, albums, presets, luts: luts_added })
    })();
    let _ = std::fs::remove_dir_all(&staging);
    r
}

// ------------------------------------------------------------------------------------------ CRC-32

const CRC_TABLE: [u32; 256] = {
    let mut t = [0u32; 256];
    let mut i = 0;
    while i < 256 {
        let mut c = i as u32;
        let mut k = 0;
        while k < 8 {
            c = if c & 1 != 0 { 0xEDB8_8320 ^ (c >> 1) } else { c >> 1 };
            k += 1;
        }
        t[i] = c;
        i += 1;
    }
    t
};

#[derive(Clone, Copy)]
struct Crc(u32);

impl Crc {
    fn new() -> Crc {
        Crc(0xFFFF_FFFF)
    }
    fn update(&mut self, b: &[u8]) {
        let mut c = self.0;
        for &x in b {
            c = CRC_TABLE[((c ^ x as u32) & 0xFF) as usize] ^ (c >> 8);
        }
        self.0 = c;
    }
    fn value(self) -> u32 {
        !self.0
    }
}

// ------------------------------------------------------------------------------------------ ZIP writing

const LOC_SIG: u32 = 0x0403_4b50;
const CEN_SIG: u32 = 0x0201_4b50;
const EXT_SIG: u32 = 0x0807_4b50;
const END_SIG: u32 = 0x0605_4b50;
const ZIP64_END_SIG: u32 = 0x0606_4b50;
const ZIP64_LOC_SIG: u32 = 0x0706_4b50;
const MAGIC32: u64 = 0xFFFF_FFFF;
/// Data descriptor follows (bit 3) + names are UTF-8 (bit 11), as java.util.zip sets them.
const FLAGS: u16 = 0x0808;

struct CdEntry {
    name: String,
    crc: u32,
    csize: u64,
    size: u64,
    offset: u64,
    time: u16,
    date: u16,
}

struct ZipWriter<W: Write> {
    w: W,
    pos: u64,
    entries: Vec<CdEntry>,
}

/// MS-DOS time and date in local time, like ZipEntry.setTime.
fn dos_time(ms: i64) -> (u16, u16) {
    let Ok(d) = gtk::glib::DateTime::from_unix_local(ms.div_euclid(1000)) else { return (0, (1 << 5) | 1) };
    if d.year() < 1980 {
        return (0, (1 << 5) | 1);
    }
    let date = (((d.year() - 1980).min(127) as u16) << 9) | ((d.month() as u16) << 5) | d.day_of_month() as u16;
    let time = ((d.hour() as u16) << 11) | ((d.minute() as u16) << 5) | (d.second() as u16 / 2);
    (time, date)
}

impl<W: Write> ZipWriter<W> {
    fn new(w: W) -> Self {
        ZipWriter { w, pos: 0, entries: vec![] }
    }

    fn put(&mut self, b: &[u8]) -> io::Result<()> {
        self.w.write_all(b)?;
        self.pos += b.len() as u64;
        Ok(())
    }

    /// One deflated entry, streamed from `src`.
    fn add(&mut self, name: &str, mtime: Option<i64>, src: &mut dyn Read, cancel: &AtomicBool) -> io::Result<()> {
        let (time, date) = dos_time(mtime.unwrap_or_else(crate::data::catalog::now_ms));
        let offset = self.pos;
        let mut h = Vec::with_capacity(30 + name.len());
        h.extend_from_slice(&LOC_SIG.to_le_bytes());
        h.extend_from_slice(&20u16.to_le_bytes());
        h.extend_from_slice(&FLAGS.to_le_bytes());
        h.extend_from_slice(&8u16.to_le_bytes());
        h.extend_from_slice(&time.to_le_bytes());
        h.extend_from_slice(&date.to_le_bytes());
        h.extend_from_slice(&[0; 12]); // crc, sizes: in the data descriptor
        h.extend_from_slice(&(name.len() as u16).to_le_bytes());
        h.extend_from_slice(&0u16.to_le_bytes());
        h.extend_from_slice(name.as_bytes());
        self.put(&h)?;

        // Photos and videos are already compressed; the fastest level is enough for the rest (Deflater.BEST_SPEED).
        let mut comp = Box::new(CompressorOxide::new(create_comp_flags_from_zip_params(1, -15, 0)));
        let mut input = vec![0u8; BUF];
        let mut out = vec![0u8; BUF];
        let mut crc = Crc::new();
        let (mut size, mut csize) = (0u64, 0u64);
        loop {
            if cancel.load(Ordering::Relaxed) {
                return Err(cancelled());
            }
            let n = match src.read(&mut input) {
                Ok(n) => n,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(e),
            };
            crc.update(&input[..n]);
            size += n as u64;
            let flush = if n == 0 { MZFlush::Finish } else { MZFlush::None };
            let mut off = 0;
            loop {
                let r = miniz_oxide::deflate::stream::deflate(&mut comp, &input[off..n], &mut out, flush);
                off += r.bytes_consumed;
                if r.bytes_written > 0 {
                    self.put(&out[..r.bytes_written])?;
                    csize += r.bytes_written as u64;
                }
                match r.status {
                    Ok(MZStatus::StreamEnd) => break,
                    Ok(_) => {
                        if flush == MZFlush::None && off >= n && r.bytes_written < out.len() {
                            break;
                        }
                    }
                    Err(MZError::Buf) if flush == MZFlush::None => break,
                    Err(e) => return Err(io::Error::other(format!("deflate: {e:?}"))),
                }
            }
            if n == 0 {
                break;
            }
        }
        let crc = crc.value();
        let mut d = Vec::with_capacity(24);
        d.extend_from_slice(&EXT_SIG.to_le_bytes());
        d.extend_from_slice(&crc.to_le_bytes());
        // ZIP64 sizes past 4 GB, as ZipOutputStream.writeEXT.
        if csize >= MAGIC32 || size >= MAGIC32 {
            d.extend_from_slice(&csize.to_le_bytes());
            d.extend_from_slice(&size.to_le_bytes());
        } else {
            d.extend_from_slice(&(csize as u32).to_le_bytes());
            d.extend_from_slice(&(size as u32).to_le_bytes());
        }
        self.put(&d)?;
        self.entries.push(CdEntry { name: name.to_string(), crc, csize, size, offset, time, date });
        Ok(())
    }

    fn finish(mut self) -> io::Result<W> {
        let cd_start = self.pos;
        let entries = std::mem::take(&mut self.entries);
        for e in &entries {
            let mut extra = vec![];
            let big_size = e.size >= MAGIC32;
            let big_csize = e.csize >= MAGIC32;
            let big_off = e.offset >= MAGIC32;
            if big_size || big_csize || big_off {
                let mut body = vec![];
                if big_size {
                    body.extend_from_slice(&e.size.to_le_bytes());
                }
                if big_csize {
                    body.extend_from_slice(&e.csize.to_le_bytes());
                }
                if big_off {
                    body.extend_from_slice(&e.offset.to_le_bytes());
                }
                extra.extend_from_slice(&1u16.to_le_bytes());
                extra.extend_from_slice(&(body.len() as u16).to_le_bytes());
                extra.extend_from_slice(&body);
            }
            let version: u16 = if extra.is_empty() { 20 } else { 45 };
            let mut h = Vec::with_capacity(46 + e.name.len() + extra.len());
            h.extend_from_slice(&CEN_SIG.to_le_bytes());
            h.extend_from_slice(&version.to_le_bytes());
            h.extend_from_slice(&version.to_le_bytes());
            h.extend_from_slice(&FLAGS.to_le_bytes());
            h.extend_from_slice(&8u16.to_le_bytes());
            h.extend_from_slice(&e.time.to_le_bytes());
            h.extend_from_slice(&e.date.to_le_bytes());
            h.extend_from_slice(&e.crc.to_le_bytes());
            h.extend_from_slice(&(if big_csize { MAGIC32 } else { e.csize } as u32).to_le_bytes());
            h.extend_from_slice(&(if big_size { MAGIC32 } else { e.size } as u32).to_le_bytes());
            h.extend_from_slice(&(e.name.len() as u16).to_le_bytes());
            h.extend_from_slice(&(extra.len() as u16).to_le_bytes());
            h.extend_from_slice(&[0; 8]); // comment length, disk, internal and external attributes
            h.extend_from_slice(&[0; 4][..2]);
            h.extend_from_slice(&(if big_off { MAGIC32 } else { e.offset } as u32).to_le_bytes());
            h.extend_from_slice(e.name.as_bytes());
            h.extend_from_slice(&extra);
            self.put(&h)?;
        }
        let cd_end = self.pos;
        let cd_size = cd_end - cd_start;
        let n = entries.len() as u64;
        let zip64 = n >= 0xFFFF || cd_start >= MAGIC32 || cd_size >= MAGIC32;
        if zip64 {
            let mut z = vec![];
            z.extend_from_slice(&ZIP64_END_SIG.to_le_bytes());
            z.extend_from_slice(&44u64.to_le_bytes());
            z.extend_from_slice(&45u16.to_le_bytes());
            z.extend_from_slice(&45u16.to_le_bytes());
            z.extend_from_slice(&[0; 8]); // disk numbers
            z.extend_from_slice(&n.to_le_bytes());
            z.extend_from_slice(&n.to_le_bytes());
            z.extend_from_slice(&cd_size.to_le_bytes());
            z.extend_from_slice(&cd_start.to_le_bytes());
            z.extend_from_slice(&ZIP64_LOC_SIG.to_le_bytes());
            z.extend_from_slice(&0u32.to_le_bytes());
            z.extend_from_slice(&cd_end.to_le_bytes());
            z.extend_from_slice(&1u32.to_le_bytes());
            self.put(&z)?;
        }
        let mut z = vec![];
        z.extend_from_slice(&END_SIG.to_le_bytes());
        z.extend_from_slice(&[0; 4]);
        let n16 = if zip64 { 0xFFFF } else { n as u16 };
        z.extend_from_slice(&n16.to_le_bytes());
        z.extend_from_slice(&n16.to_le_bytes());
        z.extend_from_slice(&(if zip64 { MAGIC32 } else { cd_size } as u32).to_le_bytes());
        z.extend_from_slice(&(if zip64 { MAGIC32 } else { cd_start } as u32).to_le_bytes());
        z.extend_from_slice(&0u16.to_le_bytes());
        self.put(&z)?;
        Ok(self.w)
    }
}

// ------------------------------------------------------------------------------------------ ZIP reading

/// A buffered source that can hand the inflater whatever it has buffered.
struct Src<R: Read> {
    r: R,
    buf: Vec<u8>,
    pos: usize,
    len: usize,
    eof: bool,
    /// Bytes taken from `r` so far (for progress).
    taken: u64,
}

impl<R: Read> Src<R> {
    fn avail(&self) -> &[u8] {
        &self.buf[self.pos..self.len]
    }
    fn consume(&mut self, n: usize) {
        self.pos += n;
    }
    /// Reads more; false at the end of the file.
    fn fill(&mut self) -> io::Result<bool> {
        if self.pos > 0 {
            self.buf.copy_within(self.pos..self.len, 0);
            self.len -= self.pos;
            self.pos = 0;
        }
        if self.len == self.buf.len() {
            return Ok(true);
        }
        loop {
            match self.r.read(&mut self.buf[self.len..]) {
                Ok(0) => {
                    self.eof = true;
                    return Ok(false);
                }
                Ok(n) => {
                    self.len += n;
                    self.taken += n as u64;
                    return Ok(true);
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(e),
            }
        }
    }
    fn read_exact(&mut self, out: &mut [u8]) -> io::Result<()> {
        let mut o = 0;
        while o < out.len() {
            if self.pos == self.len && !self.fill()? {
                return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "truncated ZIP file"));
            }
            let n = (self.len - self.pos).min(out.len() - o);
            out[o..o + n].copy_from_slice(&self.buf[self.pos..self.pos + n]);
            self.pos += n;
            o += n;
        }
        Ok(())
    }
    fn u16(&mut self) -> io::Result<u16> {
        let mut b = [0; 2];
        self.read_exact(&mut b)?;
        Ok(u16::from_le_bytes(b))
    }
    fn u32(&mut self) -> io::Result<u32> {
        let mut b = [0; 4];
        self.read_exact(&mut b)?;
        Ok(u32::from_le_bytes(b))
    }
    fn u64(&mut self) -> io::Result<u64> {
        let mut b = [0; 8];
        self.read_exact(&mut b)?;
        Ok(u64::from_le_bytes(b))
    }
    /// Bytes of the file consumed so far.
    fn offset(&self) -> u64 {
        self.taken - (self.len - self.pos) as u64
    }
}

/// The data of one entry, inflated (or stored) as it is read; the CRC is kept as it goes.
struct EntryReader<'a, R: Read> {
    src: &'a mut Src<R>,
    cancel: &'a AtomicBool,
    inflater: Option<Box<InflateState>>,
    /// Stored entries: bytes left.
    remaining: u64,
    crc: Crc,
    in_count: u64,
    out_count: u64,
    done: bool,
}

/// A deflated entry may not grow more than this many times once past `BOMB_MIN` bytes.
const BOMB_RATIO: u64 = 1000;
const BOMB_MIN: u64 = 64 << 20;

impl<R: Read> Read for EntryReader<'_, R> {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        if self.cancel.load(Ordering::Relaxed) {
            return Err(cancelled());
        }
        if self.done || out.is_empty() {
            return Ok(0);
        }
        let Some(state) = self.inflater.as_mut() else {
            if self.remaining == 0 {
                self.done = true;
                return Ok(0);
            }
            if self.src.avail().is_empty() && !self.src.fill()? {
                return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "truncated ZIP file"));
            }
            let n = self.src.avail().len().min(out.len()).min(self.remaining.min(usize::MAX as u64) as usize);
            out[..n].copy_from_slice(&self.src.avail()[..n]);
            self.src.consume(n);
            self.remaining -= n as u64;
            self.crc.update(&out[..n]);
            self.out_count += n as u64;
            self.in_count += n as u64;
            return Ok(n);
        };
        loop {
            if self.src.avail().is_empty() && !self.src.eof {
                self.src.fill()?;
            }
            let r = miniz_oxide::inflate::stream::inflate(state, self.src.avail(), out, MZFlush::None);
            self.src.consume(r.bytes_consumed);
            self.in_count += r.bytes_consumed as u64;
            let w = r.bytes_written;
            self.out_count += w as u64;
            self.crc.update(&out[..w]);
            if self.out_count > BOMB_MIN && self.out_count > self.in_count.saturating_mul(BOMB_RATIO) {
                return Err(io::Error::other("Entry too large"));
            }
            match r.status {
                Ok(MZStatus::StreamEnd) => {
                    self.done = true;
                    return Ok(w);
                }
                Ok(_) | Err(MZError::Buf) => {
                    if w > 0 {
                        return Ok(w);
                    }
                    if r.bytes_consumed == 0 {
                        if self.src.eof {
                            return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "truncated ZIP file"));
                        }
                        // Needs more input than is buffered.
                        let before = self.src.avail().len();
                        if !self.src.fill()? || self.src.avail().len() == before {
                            if self.src.eof {
                                return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "truncated ZIP file"));
                            }
                        }
                    }
                }
                Err(_) => return Err(io::Error::new(io::ErrorKind::InvalidData, "invalid ZIP data")),
            }
        }
    }
}

fn bad(msg: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, msg.to_string())
}

/// Calls `on_entry(name, data, fraction of the file read)` for every file in the ZIP, in file
/// order, the way ZipInputStream walks one; whatever `on_entry` leaves unread is skipped.
/// A file that isn't a ZIP at all gives `NotALibrary`. A protected file is opened with `password` and
/// checked to its very end, so one that was changed or cut off anywhere fails as a whole.
fn read_zip(path: &Path, password: Option<&str>, cancel: &AtomicBool, on_entry: &mut dyn FnMut(&str, &mut dyn Read, f32) -> io::Result<()>) -> Result<(), ArchiveError> {
    let mut file = std::fs::File::open(path)?;
    let total = file.metadata().map(|m| m.len()).unwrap_or(0).max(1);
    let mut head = vec![];
    Read::by_ref(&mut file).take(16).read_to_end(&mut head)?;
    io::Seek::rewind(&mut file)?;
    let is_protected = protected::is_protected(&head);
    let input: Box<dyn Read> = match password {
        _ if !is_protected => Box::new(file),
        None => return Err(ArchiveError::NeedsPassword),
        Some(p) => Box::new(Opening::new(file, p)?),
    };
    let mut src = Src { r: input, buf: vec![0u8; BUF * 2], pos: 0, len: 0, eof: false, taken: 0 };
    let mut first = true;
    loop {
        if cancel.load(Ordering::Relaxed) {
            return Err(ArchiveError::Cancelled);
        }
        let sig = match src.u32() {
            Ok(s) => s,
            Err(e) if e.kind() == io::ErrorKind::UnexpectedEof && !first => break,
            Err(_) if first => return Err(ArchiveError::NotALibrary),
            Err(e) => return Err(e.into()),
        };
        if sig != LOC_SIG {
            if first {
                return Err(ArchiveError::NotALibrary);
            }
            break; // the central directory: no more entries
        }
        first = false;
        let _version = src.u16()?;
        let flags = src.u16()?;
        let method = src.u16()?;
        let _time = src.u16()?;
        let _date = src.u16()?;
        let crc = src.u32()?;
        let mut csize = src.u32()? as u64;
        let mut size = src.u32()? as u64;
        let name_len = src.u16()? as usize;
        let extra_len = src.u16()? as usize;
        let mut name = vec![0u8; name_len];
        src.read_exact(&mut name)?;
        let mut extra = vec![0u8; extra_len];
        src.read_exact(&mut extra)?;
        let name = String::from_utf8_lossy(&name).into_owned();
        // ZIP64 sizes in the extra field.
        let mut zip64 = false;
        let mut i = 0;
        while i + 4 <= extra.len() {
            let id = u16::from_le_bytes([extra[i], extra[i + 1]]);
            let len = u16::from_le_bytes([extra[i + 2], extra[i + 3]]) as usize;
            let body = extra.get(i + 4..i + 4 + len).unwrap_or(&[]);
            if id == 1 {
                zip64 = true;
                let mut p = 0;
                if size == MAGIC32 && body.len() >= p + 8 {
                    size = u64::from_le_bytes(body[p..p + 8].try_into().unwrap());
                    p += 8;
                }
                if csize == MAGIC32 && body.len() >= p + 8 {
                    csize = u64::from_le_bytes(body[p..p + 8].try_into().unwrap());
                }
            }
            i += 4 + len;
        }
        if flags & 1 != 0 {
            return Err(ArchiveError::Io("encrypted ZIP entries are not supported".into()));
        }
        let descriptor = flags & 8 != 0;
        let inflater = match method {
            0 if descriptor => return Err(bad("only deflated entries can have a data descriptor").into()),
            0 => None,
            8 => Some(InflateState::new_boxed(DataFormat::Raw)),
            _ => return Err(bad("unsupported ZIP compression method").into()),
        };
        let frac = (src.offset() as f64 / total as f64) as f32;
        let mut entry = EntryReader { src: &mut src, cancel, inflater, remaining: csize, crc: Crc::new(), in_count: 0, out_count: 0, done: false };
        if !name.ends_with('/') {
            on_entry(&name, &mut entry, frac)?;
        }
        io::copy(&mut entry, &mut io::sink())?;
        let (got_crc, in_count, out_count) = (entry.crc.value(), entry.in_count, entry.out_count);
        let (want_crc, want_csize, want_size) = if descriptor {
            let mut c = src.u32()?;
            if c == EXT_SIG {
                c = src.u32()?;
            }
            // 64-bit sizes when the entry passed 4 GB (ZipInputStream.readEnd) or was marked ZIP64.
            if zip64 || in_count >= MAGIC32 || out_count >= MAGIC32 {
                (c, src.u64()?, src.u64()?)
            } else {
                (c, src.u32()? as u64, src.u32()? as u64)
            }
        } else {
            (crc, csize, size)
        };
        if got_crc != want_crc || in_count != want_csize || out_count != want_size {
            return Err(bad("ZIP entry is damaged (CRC or size mismatch)").into());
        }
    }
    // The ZIP reader stops at the ZIP's index; read on so the last protected chunk is checked too.
    if is_protected {
        io::copy(&mut src.r, &mut io::sink())?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::data::catalog::{Catalog, TEST_ENV};

    fn tiny_jpeg() -> Vec<u8> {
        crate::data::catalog::encode_jpeg(&crate::img::Rgba::filled(8, 6, [200, 100, 50, 255]), 90).unwrap()
    }

    fn with_data_dir(d: &Path) {
        unsafe { std::env::set_var("LUMENCTRL_DATA", d) };
    }

    #[test]
    fn zip_writer_reader_round_trip_and_crc() {
        let d = std::env::temp_dir().join(format!("lumen-zip-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        let p = d.join("a.zip");
        let big: Vec<u8> = (0..300_000u32).map(|i| (i * 7 % 251) as u8).collect();
        let mut z = ZipWriter::new(std::fs::File::create(&p).unwrap());
        let no = AtomicBool::new(false);
        z.add("x.txt", None, &mut &b"hello"[..], &no).unwrap();
        z.add("empty", None, &mut &b""[..], &no).unwrap();
        z.add("big.bin", Some(0), &mut &big[..], &no).unwrap();
        z.finish().unwrap();
        let mut got = vec![];
        read_zip(&p, None, &no, &mut |n, r, _| {
            let mut v = vec![];
            r.read_to_end(&mut v)?;
            got.push((n.to_string(), v));
            Ok(())
        })
        .unwrap();
        assert_eq!(got, vec![("x.txt".into(), b"hello".to_vec()), ("empty".into(), vec![]), ("big.bin".into(), big.clone())]);
        // A flipped byte in the data is caught.
        let mut bytes = std::fs::read(&p).unwrap();
        let at = bytes.windows(7).position(|w| w == b"big.bin").unwrap() + 7 + 100;
        bytes[at] ^= 0x55;
        std::fs::write(&p, &bytes).unwrap();
        assert!(read_zip(&p, None, &no, &mut |_, r, _| skip_counting(r).map(|_| ())).is_err());
        // Not a ZIP at all.
        std::fs::write(&p, b"just text, not a zip").unwrap();
        assert!(matches!(read_zip(&p, None, &no, &mut |_, _, _| Ok(())), Err(ArchiveError::NotALibrary)));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn export_import_round_trip_adds_only_whats_missing() {
        let _g = TEST_ENV.lock().unwrap_or_else(|e| e.into_inner());
        let root = std::env::temp_dir().join(format!("lumen-archive-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let (a, b) = (root.join("a"), root.join("b"));
        std::fs::create_dir_all(&a).unwrap();
        std::fs::create_dir_all(&b).unwrap();
        let no = AtomicBool::new(false);

        // Library A: two photos, an album, an edit, a mask, a preset and a LUT.
        with_data_dir(&a);
        let cat = Catalog::at(paths::library_dir(), root.join("thumbs-a"));
        let src = root.join("in.jpg");
        std::fs::write(&src, tiny_jpeg()).unwrap();
        let ids = cat.import(&[src.clone(), src.clone()]);
        assert_eq!(ids.len(), 2);
        let album = cat.create_album("Trip").unwrap();
        cat.add_to_album(&ids[..1], &album.id);
        cat.rate(&ids[..1], 4);
        let p0 = cat.photo(&ids[0]);
        cat.save_params(&p0, &crate::model::params::EditParams::default().with(crate::model::params::Param::Exposure, 0.5)).unwrap();
        cat.save_ai_mask(&p0, "abcd1234", &crate::img::Gray { w: 2, h: 2, px: vec![0, 64, 128, 255] }).unwrap();
        let preset = crate::model::presets::UserPreset {
            id: "1234abcd".into(),
            name: "Mine".into(),
            values: Default::default(),
            curves: Default::default(),
            lut: None,
        };
        UserPresets::new(&paths::files_dir()).save(&[preset]).unwrap();
        let lut = crate::model::cube_lut::parse("LUT_3D_SIZE 2\n0 0 0\n1 0 0\n0 1 0\n1 1 0\n0 0 1\n1 0 1\n0 1 1\n1 1 1\n").unwrap();
        luts::add(lut, "Look").unwrap();
        let zip = root.join("lib.zip");
        let steps = std::cell::Cell::new(0);
        export(&zip, None, &|_, _| steps.set(steps.get() + 1), &no).unwrap();
        assert!(steps.get() >= 3);
        assert!(!PathBuf::from(format!("{}.part", zip.display())).exists());

        // Into the empty library B.
        with_data_dir(&b);
        let s = inspect(&zip, None, &no).unwrap();
        assert_eq!((s.photos, s.already_here, s.albums, s.presets, s.luts), (2, 0, 1, 1, 1));
        let r = import(&zip, None, &|_, _| {}, &no).unwrap();
        assert_eq!(r, ImportResult { photos: 2, albums: 1, presets: 1, luts: 1 });
        let cb = Catalog::at(paths::library_dir(), root.join("thumbs-b"));
        let pb = cb.photo(&ids[0]);
        assert_eq!(pb.meta.rating, 4);
        assert!(pb.meta.in_album(&album.id));
        assert!(pb.edited);
        assert_eq!(cb.load_ai_masks(&pb)["abcd1234"].px, vec![0, 64, 128, 255]);
        assert_eq!(cb.albums(), vec![album.clone()]);
        assert_eq!(std::fs::read(&pb.original).unwrap(), tiny_jpeg());
        assert!(!paths::files_dir().join("import-staging").exists());

        // Twice: nothing more.
        let s = inspect(&zip, None, &no).unwrap();
        assert_eq!(s.already_here, 2);
        let r = import(&zip, None, &|_, _| {}, &no).unwrap();
        assert_eq!(r, ImportResult { photos: 0, albums: 0, presets: 0, luts: 0 });
        assert_eq!(cb.photos().len(), 2);

        // With a password: only that password opens it, and a file cut short adds nothing.
        with_data_dir(&a);
        let enc = root.join("lib.zip.enc");
        export(&enc, Some("only for tests"), &|_, _| {}, &no).unwrap();
        let bytes = std::fs::read(&enc).unwrap();
        assert!(protected::is_protected(&bytes));
        assert!(!bytes.windows(MANIFEST.len()).any(|w| w == MANIFEST.as_bytes()));
        let c = root.join("c");
        std::fs::create_dir_all(&c).unwrap();
        with_data_dir(&c);
        assert!(matches!(inspect(&enc, None, &no), Err(ArchiveError::NeedsPassword)));
        assert!(matches!(inspect(&enc, Some("something else"), &no), Err(ArchiveError::WrongPassword)));
        let short = root.join("short.zip.enc");
        std::fs::write(&short, &bytes[..bytes.len() - 1]).unwrap();
        assert!(import(&short, Some("only for tests"), &|_, _| {}, &no).is_err());
        assert!(existing_ids(&paths::library_dir()).is_empty());
        assert_eq!(inspect(&enc, Some("only for tests"), &no).unwrap().photos, 2);
        assert_eq!(import(&enc, Some("only for tests"), &|_, _| {}, &no).unwrap().photos, 2);

        // A cancelled export leaves nothing.
        let yes = AtomicBool::new(true);
        let z2 = root.join("cancel.zip");
        assert!(matches!(export(&z2, None, &|_, _| {}, &yes), Err(ArchiveError::Cancelled)));
        assert!(!z2.exists() && !PathBuf::from(format!("{}.part", z2.display())).exists());
        crate::unhook!("LUMENCTRL_DATA");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn zip_slip_and_strange_names_are_ignored() {
        let _g = TEST_ENV.lock().unwrap_or_else(|e| e.into_inner());
        let root = std::env::temp_dir().join(format!("lumen-slip-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let data = root.join("data");
        std::fs::create_dir_all(&data).unwrap();
        with_data_dir(&data);
        let no = AtomicBool::new(false);
        let zip = root.join("evil.zip");
        let id = "0123abcd-0123-4abc-8def-0123456789ab";
        let mut z = ZipWriter::new(std::fs::File::create(&zip).unwrap());
        z.add(MANIFEST, None, &mut &br#"{"format":"lumen-library","version":1}"#[..], &no).unwrap();
        z.add(&format!("library/../../{id}.img"), None, &mut &b"x"[..], &no).unwrap();
        z.add("library/../evil.img", None, &mut &b"x"[..], &no).unwrap();
        z.add("../../outside.txt", None, &mut &b"x"[..], &no).unwrap();
        z.add("/abs/path.img", None, &mut &b"x"[..], &no).unwrap();
        z.add("luts/../../x.lut", None, &mut &b"x"[..], &no).unwrap();
        z.add(&format!("library/{id}.json"), None, &mut &b"{}"[..], &no).unwrap(); // no original: left out
        z.finish().unwrap();
        let r = import(&zip, None, &|_, _| {}, &no).unwrap();
        assert_eq!(r.photos, 0);
        let lib = paths::library_dir();
        assert_eq!(std::fs::read_dir(&lib).unwrap().count(), 0);
        assert!(!root.join("outside.txt").exists() && !data.join("evil.img").exists() && !root.join(format!("{id}.img")).exists());
        // Without a manifest it isn't a library.
        let z2 = root.join("plain.zip");
        let mut z = ZipWriter::new(std::fs::File::create(&z2).unwrap());
        z.add(&format!("library/{id}.img"), None, &mut &b"x"[..], &no).unwrap();
        z.finish().unwrap();
        assert!(matches!(import(&z2, None, &|_, _| {}, &no), Err(ArchiveError::NotALibrary)));
        assert!(matches!(inspect(&z2, None, &no), Err(ArchiveError::NotALibrary)));
        assert_eq!(std::fs::read_dir(&lib).unwrap().count(), 0);
        crate::unhook!("LUMENCTRL_DATA");
        let _ = std::fs::remove_dir_all(&root);
    }
}
