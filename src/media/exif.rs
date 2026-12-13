// SPDX-License-Identifier: GPL-3.0-only
//! EXIF metadata: a small TIFF/EXIF parser and writer, reading it from and putting it into JPEG (APP1),
//! PNG (eXIf) and WebP (EXIF chunk in an extended VP8X file), plus
//! - the export metadata policy of render/Exporter.kt applyMetadata (MetadataMode, COPY_TAGS, GPS_TAGS,
//!   Orientation=1, Software, the "lumen-edit:" edit record in UserComment);
//! - the photo facts the library shows (data/Catalog.kt readMeta);
//! - reading the "lumen-edit:" record back.
//!
//! Values are kept as raw TIFF values (type, count, bytes normalised to big-endian), so tags are copied
//! from the original exactly as the camera wrote them.

use std::path::Path;

use crate::media::decode;
use crate::model::params::EditParams;

/// The three IFDs we keep. IFD1 (the embedded thumbnail) and the interoperability IFD are dropped: the
/// thumbnail would show the unedited photo.
#[derive(Clone, Copy, PartialEq, Eq, Debug, PartialOrd, Ord)]
pub enum Ifd {
    Main,
    Exif,
    Gps,
}

/// One TIFF field. `data` holds `count` values of `typ`, each in big-endian byte order.
#[derive(Clone, PartialEq, Debug)]
pub struct Entry {
    pub ifd: Ifd,
    pub tag: u16,
    pub typ: u16,
    pub count: u32,
    pub data: Vec<u8>,
}

// TIFF field types.
pub const BYTE: u16 = 1;
pub const ASCII: u16 = 2;
pub const SHORT: u16 = 3;
pub const LONG: u16 = 4;
pub const RATIONAL: u16 = 5;
pub const UNDEFINED: u16 = 7;
pub const SLONG: u16 = 9;
pub const SRATIONAL: u16 = 10;

fn type_size(t: u16) -> Option<usize> {
    Some(match t {
        1 | 2 | 6 | 7 => 1,
        3 | 8 => 2,
        4 | 9 | 11 => 4,
        5 | 10 | 12 => 8,
        _ => return None,
    })
}

// Tags (ExifInterface names in comments).
pub const TAG_MAKE: u16 = 0x010F;
pub const TAG_MODEL: u16 = 0x0110;
pub const TAG_ORIENTATION: u16 = 0x0112;
pub const TAG_SOFTWARE: u16 = 0x0131;
pub const TAG_DATETIME: u16 = 0x0132;
pub const TAG_ARTIST: u16 = 0x013B;
pub const TAG_COPYRIGHT: u16 = 0x8298;
const TAG_EXIF_IFD: u16 = 0x8769;
const TAG_GPS_IFD: u16 = 0x8825;
pub const TAG_EXPOSURE_TIME: u16 = 0x829A;
pub const TAG_F_NUMBER: u16 = 0x829D;
pub const TAG_PHOTOGRAPHIC_SENSITIVITY: u16 = 0x8827;
pub const TAG_EXIF_VERSION: u16 = 0x9000;
pub const TAG_DATETIME_ORIGINAL: u16 = 0x9003;
pub const TAG_OFFSET_TIME_ORIGINAL: u16 = 0x9011;
pub const TAG_EXPOSURE_BIAS_VALUE: u16 = 0x9204;
pub const TAG_FLASH: u16 = 0x9209;
pub const TAG_FOCAL_LENGTH: u16 = 0x920A;
pub const TAG_USER_COMMENT: u16 = 0x9286;
pub const TAG_WHITE_BALANCE: u16 = 0xA403;
pub const TAG_FOCAL_LENGTH_IN_35MM_FILM: u16 = 0xA405;
pub const TAG_LENS_MAKE: u16 = 0xA433;
pub const TAG_LENS_MODEL: u16 = 0xA434;
pub const TAG_GPS_VERSION_ID: u16 = 0x0000;
pub const TAG_GPS_LATITUDE_REF: u16 = 0x0001;
pub const TAG_GPS_LATITUDE: u16 = 0x0002;
pub const TAG_GPS_LONGITUDE_REF: u16 = 0x0003;
pub const TAG_GPS_LONGITUDE: u16 = 0x0004;
pub const TAG_GPS_ALTITUDE_REF: u16 = 0x0005;
pub const TAG_GPS_ALTITUDE: u16 = 0x0006;
pub const TAG_GPS_TIMESTAMP: u16 = 0x0007;
pub const TAG_GPS_DATESTAMP: u16 = 0x001D;

/// Exporter.COPY_TAGS, with the IFD each lives in.
pub const COPY_TAGS: [(Ifd, u16); 17] = [
    (Ifd::Main, TAG_MAKE),
    (Ifd::Main, TAG_MODEL),
    (Ifd::Exif, TAG_LENS_MAKE),
    (Ifd::Exif, TAG_LENS_MODEL),
    (Ifd::Exif, TAG_DATETIME_ORIGINAL),
    (Ifd::Exif, TAG_OFFSET_TIME_ORIGINAL),
    (Ifd::Main, TAG_DATETIME),
    (Ifd::Exif, TAG_EXPOSURE_TIME),
    (Ifd::Exif, TAG_F_NUMBER),
    (Ifd::Exif, TAG_PHOTOGRAPHIC_SENSITIVITY),
    (Ifd::Exif, TAG_FOCAL_LENGTH),
    (Ifd::Exif, TAG_FOCAL_LENGTH_IN_35MM_FILM),
    (Ifd::Exif, TAG_EXPOSURE_BIAS_VALUE),
    (Ifd::Exif, TAG_FLASH),
    (Ifd::Exif, TAG_WHITE_BALANCE),
    (Ifd::Main, TAG_ARTIST),
    (Ifd::Main, TAG_COPYRIGHT),
];

/// Exporter.GPS_TAGS (only copied with MetadataMode::All).
pub const GPS_TAGS: [(Ifd, u16); 8] = [
    (Ifd::Gps, TAG_GPS_LATITUDE),
    (Ifd::Gps, TAG_GPS_LATITUDE_REF),
    (Ifd::Gps, TAG_GPS_LONGITUDE),
    (Ifd::Gps, TAG_GPS_LONGITUDE_REF),
    (Ifd::Gps, TAG_GPS_ALTITUDE),
    (Ifd::Gps, TAG_GPS_ALTITUDE_REF),
    (Ifd::Gps, TAG_GPS_TIMESTAMP),
    (Ifd::Gps, TAG_GPS_DATESTAMP),
];

/// The prefix of the edit record in UserComment.
pub const EDIT_RECORD_PREFIX: &str = "lumen-edit:";

/// A JPEG APP1 payload holds at most 65533 bytes, 6 of them the "Exif\0\0" header.
const MAX_JPEG_TIFF: usize = 65533 - 6;

/// A parsed EXIF block.
#[derive(Clone, Default, PartialEq, Debug)]
pub struct Exif {
    pub entries: Vec<Entry>,
}

impl Exif {
    /// Parses a TIFF structure ("II*\0" or "MM\0*" ...): IFD0 with its EXIF and GPS sub-IFDs.
    pub fn parse(t: &[u8]) -> Option<Exif> {
        if t.len() < 8 {
            return None;
        }
        let le = match &t[0..4] {
            b"II*\0" => true,
            b"MM\0*" => false,
            _ => return None,
        };
        let r = Reader { t, le };
        let mut e = Exif::default();
        let ifd0 = r.u32(4)? as usize;
        let mut subs = Vec::new();
        r.read_ifd(ifd0, Ifd::Main, &mut e.entries, &mut subs);
        for (ifd, off) in subs {
            let mut none = Vec::new();
            r.read_ifd(off, ifd, &mut e.entries, &mut none);
        }
        Some(e)
    }

    /// Big-endian TIFF bytes: IFD0, then the EXIF IFD and the GPS IFD when they have fields.
    pub fn to_tiff(&self) -> Vec<u8> {
        let mut out = b"MM\0*\0\0\0\x08".to_vec();
        let pick = |ifd: Ifd| {
            let mut v: Vec<&Entry> = self.entries.iter().filter(|e| e.ifd == ifd).collect();
            v.sort_by_key(|e| e.tag);
            v
        };
        let exif = pick(Ifd::Exif);
        let gps = pick(Ifd::Gps);
        let mut main: Vec<Entry> = pick(Ifd::Main).into_iter().cloned().collect();
        if !exif.is_empty() {
            main.push(Entry { ifd: Ifd::Main, tag: TAG_EXIF_IFD, typ: LONG, count: 1, data: vec![0; 4] });
        }
        if !gps.is_empty() {
            main.push(Entry { ifd: Ifd::Main, tag: TAG_GPS_IFD, typ: LONG, count: 1, data: vec![0; 4] });
        }
        main.sort_by_key(|e| e.tag);
        let main_refs: Vec<&Entry> = main.iter().collect();
        let ptrs = write_ifd(&mut out, &main_refs);
        for (sub, tag) in [(&exif, TAG_EXIF_IFD), (&gps, TAG_GPS_IFD)] {
            if sub.is_empty() {
                continue;
            }
            let at = out.len() as u32;
            if let Some(&(_, p)) = ptrs.iter().find(|(t, _)| *t == tag) {
                out[p..p + 4].copy_from_slice(&at.to_be_bytes());
            }
            write_ifd(&mut out, sub);
        }
        out
    }

    pub fn get(&self, ifd: Ifd, tag: u16) -> Option<&Entry> {
        self.entries.iter().find(|e| e.ifd == ifd && e.tag == tag)
    }

    /// Adds or replaces a field.
    pub fn set(&mut self, e: Entry) {
        self.remove(e.ifd, e.tag);
        self.entries.push(e);
    }

    pub fn remove(&mut self, ifd: Ifd, tag: u16) {
        self.entries.retain(|e| !(e.ifd == ifd && e.tag == tag));
    }

    pub fn set_ascii(&mut self, ifd: Ifd, tag: u16, s: &str) {
        let mut data = s.as_bytes().to_vec();
        data.push(0);
        self.set(Entry { ifd, tag, typ: ASCII, count: data.len() as u32, data });
    }

    pub fn set_short(&mut self, ifd: Ifd, tag: u16, v: u16) {
        self.set(Entry { ifd, tag, typ: SHORT, count: 1, data: v.to_be_bytes().to_vec() });
    }

    /// A text field (trailing NULs and spaces removed), or None when empty.
    pub fn string(&self, ifd: Ifd, tag: u16) -> Option<String> {
        let e = self.get(ifd, tag)?;
        let s = match e.typ {
            ASCII | BYTE | UNDEFINED => String::from_utf8_lossy(&e.data).trim_end_matches(['\0', ' ']).trim().to_string(),
            _ => self.numbers(ifd, tag)?.iter().map(|v| fmt_num(*v)).collect::<Vec<_>>().join(","),
        };
        (!s.is_empty()).then_some(s)
    }

    /// All values of a numeric field as f64 (rationals divided out).
    pub fn numbers(&self, ifd: Ifd, tag: u16) -> Option<Vec<f64>> {
        let e = self.get(ifd, tag)?;
        let sz = type_size(e.typ)?;
        let d = &e.data;
        let mut v = Vec::new();
        for i in 0..e.count as usize {
            let o = i * sz;
            if o + sz > d.len() {
                break;
            }
            let b4 = |o: usize| [d[o], d[o + 1], d[o + 2], d[o + 3]];
            v.push(match e.typ {
                1 | 7 => d[o] as f64,
                6 => d[o] as i8 as f64,
                3 => u16::from_be_bytes([d[o], d[o + 1]]) as f64,
                8 => i16::from_be_bytes([d[o], d[o + 1]]) as f64,
                4 => u32::from_be_bytes(b4(o)) as f64,
                9 => i32::from_be_bytes(b4(o)) as f64,
                11 => f32::from_be_bytes(b4(o)) as f64,
                5 => {
                    let (n, dn) = (u32::from_be_bytes(b4(o)), u32::from_be_bytes(b4(o + 4)));
                    if dn == 0 { 0.0 } else { n as f64 / dn as f64 }
                }
                10 => {
                    let (n, dn) = (i32::from_be_bytes(b4(o)), i32::from_be_bytes(b4(o + 4)));
                    if dn == 0 { 0.0 } else { n as f64 / dn as f64 }
                }
                12 => f64::from_be_bytes([d[o], d[o + 1], d[o + 2], d[o + 3], d[o + 4], d[o + 5], d[o + 6], d[o + 7]]),
                _ => return None,
            });
        }
        (!v.is_empty()).then_some(v)
    }

    pub fn number(&self, ifd: Ifd, tag: u16) -> Option<f64> {
        self.numbers(ifd, tag)?.first().copied()
    }

    /// EXIF orientation 1..8 (1 when absent or invalid).
    pub fn orientation(&self) -> u32 {
        match self.number(Ifd::Main, TAG_ORIENTATION) {
            Some(v) if (1.0..=8.0).contains(&v) => v as u32,
            _ => 1,
        }
    }

    /// UserComment as text (the 8-byte character code removed).
    pub fn user_comment(&self) -> Option<String> {
        let e = self.get(Ifd::Exif, TAG_USER_COMMENT)?;
        let d = &e.data;
        if d.len() < 8 {
            return None;
        }
        let (code, body) = d.split_at(8);
        let s = if code.starts_with(b"UNICODE") {
            // UCS-2 in the file's byte order, which the parser doesn't keep: try both.
            let dec = |be: bool| {
                let units: Vec<u16> =
                    body.chunks_exact(2).map(|c| if be { u16::from_be_bytes([c[0], c[1]]) } else { u16::from_le_bytes([c[0], c[1]]) }).collect();
                String::from_utf16_lossy(&units)
            };
            let be = dec(true);
            if be.starts_with(EDIT_RECORD_PREFIX) || be.is_ascii() { be } else { dec(false) }
        } else {
            String::from_utf8_lossy(body).into_owned()
        };
        let s = s.trim_end_matches(['\0', ' ']).to_string();
        (!s.is_empty()).then_some(s)
    }

    /// Sets UserComment with the ASCII character code, as ExifInterface does. Non-ASCII characters
    /// must already be escaped by the caller.
    pub fn set_user_comment(&mut self, s: &str) {
        let mut data = b"ASCII\0\0\0".to_vec();
        data.extend_from_slice(s.as_bytes());
        self.set(Entry { ifd: Ifd::Exif, tag: TAG_USER_COMMENT, typ: UNDEFINED, count: data.len() as u32, data });
    }

    pub fn has_gps(&self) -> bool {
        self.get(Ifd::Gps, TAG_GPS_LATITUDE).is_some() && self.get(Ifd::Gps, TAG_GPS_LONGITUDE).is_some()
    }
}

fn fmt_num(v: f64) -> String {
    if v.fract() == 0.0 { format!("{}", v as i64) } else { format!("{v}") }
}

struct Reader<'a> {
    t: &'a [u8],
    le: bool,
}

impl Reader<'_> {
    fn u16(&self, o: usize) -> Option<u16> {
        let b = self.t.get(o..o + 2)?;
        Some(if self.le { u16::from_le_bytes([b[0], b[1]]) } else { u16::from_be_bytes([b[0], b[1]]) })
    }
    fn u32(&self, o: usize) -> Option<u32> {
        let b = self.t.get(o..o + 4)?;
        let a = [b[0], b[1], b[2], b[3]];
        Some(if self.le { u32::from_le_bytes(a) } else { u32::from_be_bytes(a) })
    }

    /// Reads the fields of one IFD into `out` (byte-swapped to big-endian); sub-IFD pointers go to `subs`.
    fn read_ifd(&self, off: usize, ifd: Ifd, out: &mut Vec<Entry>, subs: &mut Vec<(Ifd, usize)>) {
        let Some(n) = self.u16(off) else { return };
        for i in 0..n.min(1000) as usize {
            let p = off + 2 + i * 12;
            let (Some(tag), Some(typ), Some(count)) = (self.u16(p), self.u16(p + 2), self.u32(p + 4)) else { return };
            let Some(sz) = type_size(typ) else { continue };
            let len = sz as u64 * count as u64;
            if len > self.t.len() as u64 {
                continue;
            }
            let len = len as usize;
            let start = if len <= 4 {
                p + 8
            } else {
                match self.u32(p + 8) {
                    Some(o) => o as usize,
                    None => continue,
                }
            };
            let Some(raw) = self.t.get(start..start + len) else { continue };
            if ifd == Ifd::Main && (tag == TAG_EXIF_IFD || tag == TAG_GPS_IFD) {
                if let Some(o) = self.u32(p + 8) {
                    subs.push((if tag == TAG_EXIF_IFD { Ifd::Exif } else { Ifd::Gps }, o as usize));
                }
                continue;
            }
            // Interoperability IFD pointer: dropped.
            if ifd == Ifd::Exif && tag == 0xA005 {
                continue;
            }
            let mut data = raw.to_vec();
            if self.le {
                // Swap each element (rationals are two 4-byte numbers).
                let el = match typ {
                    5 | 10 => 4,
                    _ => sz,
                };
                if el > 1 {
                    for c in data.chunks_exact_mut(el) {
                        c.reverse();
                    }
                }
            }
            out.push(Entry { ifd, tag, typ, count, data });
        }
    }
}

/// Writes one IFD (entries sorted by tag) with its out-of-line values after it. Returns where each
/// field's 4-byte value lies, so pointer fields can be patched later.
fn write_ifd(out: &mut Vec<u8>, entries: &[&Entry]) -> Vec<(u16, usize)> {
    let start = out.len();
    let mut data_at = start + 2 + 12 * entries.len() + 4;
    let mut data = Vec::new();
    let mut ptrs = Vec::new();
    out.extend_from_slice(&(entries.len() as u16).to_be_bytes());
    for e in entries {
        out.extend_from_slice(&e.tag.to_be_bytes());
        out.extend_from_slice(&e.typ.to_be_bytes());
        out.extend_from_slice(&e.count.to_be_bytes());
        ptrs.push((e.tag, out.len()));
        if e.data.len() <= 4 {
            let mut v = e.data.clone();
            v.resize(4, 0);
            out.extend_from_slice(&v);
        } else {
            out.extend_from_slice(&(data_at as u32).to_be_bytes());
            data.extend_from_slice(&e.data);
            data_at += e.data.len();
            // Values start on a word boundary.
            if e.data.len() % 2 == 1 {
                data.push(0);
                data_at += 1;
            }
        }
    }
    out.extend_from_slice(&[0, 0, 0, 0]);
    out.extend_from_slice(&data);
    ptrs
}

// ---------------------------------------------------------------------------------------------
// Containers

/// The EXIF TIFF block of an image file's bytes: JPEG APP1, PNG eXIf, WebP EXIF, a TIFF/DNG file
/// itself, or (HEIF, AVIF, JPEG XL) the first "Exif\0\0" + TIFF header found in the file.
pub fn find_tiff(b: &[u8]) -> Option<&[u8]> {
    if b.starts_with(&[0xFF, 0xD8]) {
        for (m, s, e) in super::jpeg_segments(b) {
            if m == 0xE1 && b[s..e].starts_with(b"Exif\0\0") {
                return Some(&b[s + 6..e]);
            }
        }
        return None;
    }
    if b.starts_with(b"\x89PNG\r\n\x1a\n") {
        return png_chunks(b).into_iter().find(|c| &c.0 == b"eXIf").map(|(_, s, e)| &b[s..e]);
    }
    if b.len() >= 12 && &b[0..4] == b"RIFF" && &b[8..12] == b"WEBP" {
        let (_, s, e) = riff_chunks(b).into_iter().find(|c| &c.0 == b"EXIF")?;
        let d = &b[s..e];
        return Some(d.strip_prefix(b"Exif\0\0").unwrap_or(d));
    }
    if b.starts_with(b"II*\0") || b.starts_with(b"MM\0*") {
        return Some(b);
    }
    // ISO-BMFF (HEIF/AVIF) Exif items and JPEG XL Exif boxes carry "Exif\0\0" before the TIFF header in
    // practice; a scan finds them without walking the item tables.
    let mut i = 0;
    while let Some(p) = find(&b[i..], b"Exif\0\0") {
        let at = i + p + 6;
        if b[at..].starts_with(b"II*\0") || b[at..].starts_with(b"MM\0*") {
            return Some(&b[at..]);
        }
        i = at;
    }
    None
}

pub(crate) fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
    hay.windows(needle.len()).position(|w| w == needle)
}

/// Reads and parses the EXIF of a file.
pub fn read(path: &Path) -> Option<Exif> {
    let b = std::fs::read(path).ok()?;
    Exif::parse(find_tiff(&b)?)
}

/// (type, data start, data end) of each PNG chunk.
pub(crate) fn png_chunks(b: &[u8]) -> Vec<([u8; 4], usize, usize)> {
    let mut v = Vec::new();
    let mut i = 8;
    while i + 12 <= b.len() {
        let len = u32::from_be_bytes([b[i], b[i + 1], b[i + 2], b[i + 3]]) as usize;
        let t = [b[i + 4], b[i + 5], b[i + 6], b[i + 7]];
        if i + 12 + len > b.len() {
            break;
        }
        v.push((t, i + 8, i + 8 + len));
        i += 12 + len;
        if &t == b"IEND" {
            break;
        }
    }
    v
}

/// (fourcc, data start, data end) of each chunk in a RIFF/WebP file.
pub(crate) fn riff_chunks(b: &[u8]) -> Vec<([u8; 4], usize, usize)> {
    let mut v = Vec::new();
    let mut i = 12;
    while i + 8 <= b.len() {
        let t = [b[i], b[i + 1], b[i + 2], b[i + 3]];
        let len = u32::from_le_bytes([b[i + 4], b[i + 5], b[i + 6], b[i + 7]]) as usize;
        let end = (i + 8).saturating_add(len);
        if end > b.len() {
            break;
        }
        v.push((t, i + 8, end));
        i = end + (len & 1);
    }
    v
}

/// The JPEG with its EXIF replaced by `tiff` (or removed when None). The new APP1 goes right after SOI.
/// When the file is an Ultra HDR / MPF file, the primary image's size in the MPF index is corrected; the
/// gain map's offset is relative to the MPF header, which moves along with it, so it stays right.
pub fn put_jpeg(b: &[u8], tiff: Option<&[u8]>) -> Result<Vec<u8>, String> {
    if !b.starts_with(&[0xFF, 0xD8]) {
        return Err("not a JPEG".into());
    }
    if tiff.is_some_and(|t| t.len() > MAX_JPEG_TIFF) {
        return Err("EXIF too large".into());
    }
    let segs = super::jpeg_segments(b);
    // Old EXIF segments before the MPF segment (later ones would move the gain map: left alone).
    let mpf_idx = segs.iter().position(|&(m, s, e)| m == 0xE2 && b[s..e].starts_with(b"MPF\0"));
    let drop: Vec<(usize, usize)> = segs
        .iter()
        .enumerate()
        .filter(|&(i, &(m, s, e))| m == 0xE1 && b[s..e].starts_with(b"Exif\0\0") && mpf_idx.is_none_or(|mi| i < mi))
        .map(|(_, &(_, s, e))| (s - 4, e))
        .collect();
    let mut out = Vec::with_capacity(b.len() + 1024);
    out.extend_from_slice(&b[0..2]);
    if let Some(t) = tiff {
        let mut p = b"Exif\0\0".to_vec();
        p.extend_from_slice(t);
        out.extend_from_slice(&super::jpeg_app_segment(1, &p));
    }
    let mut i = 2;
    for (s, e) in &drop {
        out.extend_from_slice(&b[i..*s]);
        i = *e;
    }
    out.extend_from_slice(&b[i..]);
    let delta = out.len() as i64 - b.len() as i64;
    if delta != 0 && mpf_idx.is_some() {
        patch_mpf_primary_size(&mut out, delta);
    }
    Ok(out)
}

/// Adds `delta` to the size of the MPF entries that start at offset 0 (the primary image).
fn patch_mpf_primary_size(b: &mut [u8], delta: i64) {
    let Some(&(_, s, e)) = super::jpeg_segments(b).iter().find(|&&(m, s, e)| m == 0xE2 && b[s..e].starts_with(b"MPF\0")) else { return };
    let base = s + 4;
    let owned = b[base..e].to_vec();
    let t = &owned[..];
    let le = t.starts_with(b"II*\0");
    let rd32 = |o: usize, t: &[u8]| -> Option<u32> {
        let x = t.get(o..o + 4)?;
        Some(if le { u32::from_le_bytes([x[0], x[1], x[2], x[3]]) } else { u32::from_be_bytes([x[0], x[1], x[2], x[3]]) })
    };
    let rd16 = |o: usize, t: &[u8]| -> Option<u16> {
        let x = t.get(o..o + 2)?;
        Some(if le { u16::from_le_bytes([x[0], x[1]]) } else { u16::from_be_bytes([x[0], x[1]]) })
    };
    let Some(ifd) = rd32(4, t) else { return };
    let Some(n) = rd16(ifd as usize, t) else { return };
    let mut entries = None;
    for i in 0..n as usize {
        let p = ifd as usize + 2 + i * 12;
        if rd16(p, t) == Some(0xB002) {
            if let (Some(c), Some(o)) = (rd32(p + 4, t), rd32(p + 8, t)) {
                entries = Some((o as usize, c as usize / 16));
            }
        }
    }
    let Some((off, count)) = entries else { return };
    for k in 0..count {
        let p = off + k * 16;
        let (Some(size), Some(data_off)) = (rd32(p + 4, t), rd32(p + 8, t)) else { return };
        if data_off == 0 {
            let v = (size as i64 + delta).max(0) as u32;
            let bytes = if le { v.to_le_bytes() } else { v.to_be_bytes() };
            b[base + p + 4..base + p + 8].copy_from_slice(&bytes);
        }
    }
}

/// The PNG with its eXIf chunk replaced by `tiff` (or removed), placed right after IHDR.
pub fn put_png(b: &[u8], tiff: Option<&[u8]>) -> Result<Vec<u8>, String> {
    let chunks = png_chunks(b);
    if chunks.first().map(|c| &c.0) != Some(b"IHDR") {
        return Err("not a PNG".into());
    }
    let mut out = b[0..8].to_vec();
    for (t, s, e) in chunks {
        if &t == b"eXIf" {
            continue;
        }
        out.extend_from_slice(&b[s - 8..e + 4]);
        if &t == b"IHDR" {
            if let Some(d) = tiff {
                out.extend_from_slice(&(d.len() as u32).to_be_bytes());
                out.extend_from_slice(b"eXIf");
                out.extend_from_slice(d);
                out.extend_from_slice(&super::crc32(&[b"eXIf", d]).to_be_bytes());
            }
        }
    }
    Ok(out)
}

/// The WebP with its EXIF chunk replaced by `tiff` (or removed). A simple (VP8 / VP8L) file is turned
/// into an extended one (VP8X), the only kind that may carry metadata.
pub fn put_webp(b: &[u8], tiff: Option<&[u8]>) -> Result<Vec<u8>, String> {
    if b.len() < 20 || &b[0..4] != b"RIFF" || &b[8..12] != b"WEBP" {
        return Err("not a WebP".into());
    }
    let chunks = riff_chunks(b);
    let mut body: Vec<u8> = Vec::new();
    let push = |body: &mut Vec<u8>, t: &[u8], d: &[u8]| {
        body.extend_from_slice(t);
        body.extend_from_slice(&(d.len() as u32).to_le_bytes());
        body.extend_from_slice(d);
        if d.len() % 2 == 1 {
            body.push(0);
        }
    };
    let mut vp8x: Option<[u8; 10]> = None;
    if let Some((_, s, e)) = chunks.iter().find(|c| &c.0 == b"VP8X") {
        if e - s >= 10 {
            let mut x = [0u8; 10];
            x.copy_from_slice(&b[*s..*s + 10]);
            vp8x = Some(x);
        }
    }
    let mut x = match vp8x {
        Some(x) => x,
        None => {
            // Canvas size and alpha from the bitstream.
            let (w, h, alpha) = chunks.iter().find_map(|(t, s, e)| simple_webp_info(t, &b[*s..*e])).ok_or("WebP without image data")?;
            let mut x = [0u8; 10];
            if alpha {
                x[0] |= 0x10;
            }
            x[4..7].copy_from_slice(&(w - 1).to_le_bytes()[0..3]);
            x[7..10].copy_from_slice(&(h - 1).to_le_bytes()[0..3]);
            x
        }
    };
    if tiff.is_some() {
        x[0] |= 0x08;
    } else {
        x[0] &= !0x08;
    }
    push(&mut body, b"VP8X", &x);
    for (t, s, e) in &chunks {
        if t == b"VP8X" || t == b"EXIF" {
            continue;
        }
        push(&mut body, t, &b[*s..*e]);
    }
    if let Some(d) = tiff {
        push(&mut body, b"EXIF", d);
    }
    let mut out = b"RIFF".to_vec();
    out.extend_from_slice(&((body.len() + 4) as u32).to_le_bytes());
    out.extend_from_slice(b"WEBP");
    out.extend_from_slice(&body);
    Ok(out)
}

/// (width, height, has alpha) from a VP8 or VP8L chunk.
fn simple_webp_info(t: &[u8; 4], d: &[u8]) -> Option<(u32, u32, bool)> {
    match t {
        b"VP8 " if d.len() >= 10 && d[3..6] == [0x9D, 0x01, 0x2A] => {
            Some(((u16::from_le_bytes([d[6], d[7]]) & 0x3FFF) as u32, (u16::from_le_bytes([d[8], d[9]]) & 0x3FFF) as u32, false))
        }
        b"VP8L" if d.len() >= 5 && d[0] == 0x2F => {
            let v = u32::from_le_bytes([d[1], d[2], d[3], d[4]]);
            Some(((v & 0x3FFF) + 1, ((v >> 14) & 0x3FFF) + 1, (v >> 28) & 1 == 1))
        }
        _ => None,
    }
}

// ---------------------------------------------------------------------------------------------
// The export policy (Exporter.applyMetadata)

/// What metadata of the original goes into an export (Exporter.kt MetadataMode).
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum MetadataMode {
    /// Keep the camera facts, remove the location.
    #[default]
    NoLocation,
    All,
    None,
}

impl MetadataMode {
    pub const ALL: [MetadataMode; 3] = [MetadataMode::NoLocation, MetadataMode::All, MetadataMode::None];

    pub fn label(self) -> &'static str {
        crate::i18n::t(match self {
            MetadataMode::NoLocation => "Keep, remove location",
            MetadataMode::All => "Keep all",
            MetadataMode::None => "Strip all",
        })
    }
}

/// The edit record text: "lumen-edit:" + the one-line edit JSON. Characters outside ASCII are written as
/// JSON \u escapes, so the record stays valid JSON and survives the ASCII UserComment byte for byte.
pub fn edit_record(params: &EditParams) -> String {
    let json = params.to_json_compact();
    let mut s = String::with_capacity(EDIT_RECORD_PREFIX.len() + json.len());
    s.push_str(EDIT_RECORD_PREFIX);
    for c in json.chars() {
        if c.is_ascii() {
            s.push(c);
        } else {
            let mut buf = [0u16; 2];
            for u in c.encode_utf16(&mut buf) {
                s.push_str(&format!("\\u{:04x}", u));
            }
        }
    }
    s
}

/// The EXIF an export gets from `original` (None: no source EXIF to copy from).
pub fn export_exif(original: Option<&Exif>, mode: MetadataMode, params: Option<&EditParams>) -> Exif {
    let mut dst = Exif::default();
    if mode != MetadataMode::None {
        if let Some(src) = original {
            let gps: &[(Ifd, u16)] = if mode == MetadataMode::All { &GPS_TAGS } else { &[] };
            for (ifd, tag) in COPY_TAGS.iter().chain(gps.iter()) {
                if let Some(e) = src.get(*ifd, *tag) {
                    dst.set(e.clone());
                }
            }
            if dst.entries.iter().any(|e| e.ifd == Ifd::Gps) {
                // GPSVersionID 2.2.0.0, required in a GPS IFD.
                dst.set(Entry { ifd: Ifd::Gps, tag: TAG_GPS_VERSION_ID, typ: BYTE, count: 4, data: vec![2, 2, 0, 0] });
            }
        }
    }
    dst.set_short(Ifd::Main, TAG_ORIENTATION, 1);
    dst.set_ascii(Ifd::Main, TAG_SOFTWARE, "LumenCtrl");
    if let Some(p) = params {
        dst.set_user_comment(&edit_record(p));
    }
    if dst.entries.iter().any(|e| e.ifd == Ifd::Exif) {
        dst.set(Entry { ifd: Ifd::Exif, tag: TAG_EXIF_VERSION, typ: UNDEFINED, count: 4, data: b"0230".to_vec() });
    }
    dst
}

/// Exporter.applyMetadata: writes the export EXIF into the finished JPEG, PNG or WebP `file`, copying
/// from `original` per `mode`; `params` (when the edit record is wanted) goes into UserComment. HEIC and
/// AVIF exports carry no metadata at all, so they are left as they are. Like Android, a failure leaves the
/// file without metadata rather than failing the export.
pub fn apply_metadata(original: &Path, file: &Path, mode: MetadataMode, params: Option<&EditParams>) {
    let _ = try_apply_metadata(original, file, mode, params);
}

pub fn try_apply_metadata(original: &Path, file: &Path, mode: MetadataMode, params: Option<&EditParams>) -> Result<(), String> {
    let src = if mode == MetadataMode::None { None } else { read(original) };
    let b = std::fs::read(file).map_err(|e| e.to_string())?;
    let mut exif = export_exif(src.as_ref(), mode, params);
    let mut tiff = exif.to_tiff();
    let is_jpeg = b.starts_with(&[0xFF, 0xD8]);
    if is_jpeg && tiff.len() > MAX_JPEG_TIFF {
        // A very long edit record doesn't fit in a JPEG's EXIF; the rest of the metadata still goes in.
        exif.remove(Ifd::Exif, TAG_USER_COMMENT);
        tiff = exif.to_tiff();
    }
    let out = if is_jpeg {
        put_jpeg(&b, Some(&tiff))?
    } else if b.starts_with(b"\x89PNG") {
        put_png(&b, Some(&tiff))?
    } else if b.starts_with(b"RIFF") {
        put_webp(&b, Some(&tiff))?
    } else {
        return Ok(());
    };
    crate::data::paths::write_atomic(file, &out).map_err(|e| e.to_string())
}

/// The "lumen-edit:" JSON embedded in an exported file, if any.
pub fn read_edit_record(path: &Path) -> Option<String> {
    let c = read(path)?.user_comment()?;
    c.strip_prefix(EDIT_RECORD_PREFIX).map(String::from)
}

/// The edit embedded in an exported file, parsed.
pub fn read_edit_params(path: &Path) -> Option<EditParams> {
    EditParams::from_json(&read_edit_record(path)?)
}

// ---------------------------------------------------------------------------------------------
// Photo facts for the library (Catalog.readMeta)

/// What the library shows about a photo. The formatted fields match Android's Catalog.readMeta.
#[derive(Clone, Default, PartialEq, Debug)]
pub struct PhotoInfo {
    /// Upright pixel size.
    pub width: u32,
    pub height: u32,
    pub bytes: u64,
    /// DateTimeOriginal (or DateTime) as written, "yyyy:MM:dd HH:mm:ss".
    pub taken: Option<String>,
    /// The same as milliseconds since 1970, read in the local time zone (as SimpleDateFormat does).
    pub taken_at: Option<i64>,
    /// "Make Model", the make not repeated when the model starts with it.
    pub camera: Option<String>,
    pub lens: Option<String>,
    /// "ISO 100".
    pub iso: Option<String>,
    /// "1/120s" or "2.0s".
    pub shutter: Option<String>,
    /// "f/1.8".
    pub aperture: Option<String>,
    /// "26 mm".
    pub focal: Option<String>,
    pub exposure_time: Option<f64>,
    pub f_number: Option<f64>,
    pub iso_value: Option<u32>,
    pub focal_length: Option<f64>,
    pub has_gps: bool,
    pub orientation: u32,
}

/// Kotlin's String.format follows the phone's locale: a decimal comma in Dutch, French and German.
fn dec(v: f64, places: usize) -> String {
    let s = format!("{v:.places$}");
    if matches!(crate::i18n::lang(), "nl" | "fr" | "de") { s.replace('.', ",") } else { s }
}

/// Reads the library facts of an image file (Catalog.readMeta for photos).
pub fn photo_info(path: &Path) -> Option<PhotoInfo> {
    let b = std::fs::read(path).ok()?;
    let (width, height) = decode::probe_bytes(&b).map(|p| (p.width, p.height)).unwrap_or((0, 0));
    let mut info = PhotoInfo { width, height, bytes: b.len() as u64, orientation: 1, ..Default::default() };
    let Some(e) = find_tiff(&b).and_then(Exif::parse) else { return Some(info) };
    info.orientation = e.orientation();
    let make = e.string(Ifd::Main, TAG_MAKE);
    let model = e.string(Ifd::Main, TAG_MODEL);
    let model = model.map(|m| m.strip_prefix(make.as_deref().unwrap_or("")).unwrap_or(&m).trim().to_string()).filter(|m| !m.is_empty());
    let camera = [make, model].into_iter().flatten().collect::<Vec<_>>().join(" ");
    info.camera = (!camera.is_empty()).then_some(camera);
    info.lens = e.string(Ifd::Exif, TAG_LENS_MODEL);
    info.taken = e.string(Ifd::Exif, TAG_DATETIME_ORIGINAL).or_else(|| e.string(Ifd::Main, TAG_DATETIME));
    info.taken_at = info.taken.as_deref().and_then(parse_exif_date);
    info.exposure_time = e.number(Ifd::Exif, TAG_EXPOSURE_TIME).filter(|v| *v > 0.0);
    info.shutter = info.exposure_time.map(|t| if t >= 1.0 { format!("{}s", dec(t, 1)) } else { format!("1/{}s", (1.0 / t) as i64) });
    info.f_number = e.number(Ifd::Exif, TAG_F_NUMBER).filter(|v| *v > 0.0);
    info.aperture = info.f_number.map(|f| format!("f/{}", dec(f, 1)));
    info.focal_length = e.number(Ifd::Exif, TAG_FOCAL_LENGTH).filter(|v| *v > 0.0);
    info.focal = info.focal_length.map(|f| format!("{} mm", dec(f, 0)));
    info.iso_value = e.number(Ifd::Exif, TAG_PHOTOGRAPHIC_SENSITIVITY).filter(|v| *v > 0.0).map(|v| v as u32);
    info.iso = info.iso_value.map(|v| format!("ISO {v}"));
    info.has_gps = e.has_gps();
    Some(info)
}

/// "yyyy:MM:dd HH:mm:ss" in local time to epoch milliseconds.
pub fn parse_exif_date(s: &str) -> Option<i64> {
    let s = s.trim();
    let num = |r: std::ops::Range<usize>| s.get(r)?.parse::<i32>().ok();
    let (y, mo, d, h, mi, se) = (num(0..4)?, num(5..7)?, num(8..10)?, num(11..13)?, num(14..16)?, num(17..19)?);
    let tz = gtk::glib::TimeZone::local();
    let dt = gtk::glib::DateTime::new(&tz, y, mo, d, h, mi, se as f64).ok()?;
    Some(dt.to_unix() * 1000)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rational(n: u32, d: u32) -> Vec<u8> {
        let mut v = n.to_be_bytes().to_vec();
        v.extend_from_slice(&d.to_be_bytes());
        v
    }

    /// A camera-like EXIF block in little-endian order (as most phones write it).
    fn camera_exif() -> Vec<u8> {
        let mut e = Exif::default();
        e.set_ascii(Ifd::Main, TAG_MAKE, "Fairphone");
        e.set_ascii(Ifd::Main, TAG_MODEL, "Fairphone FP6");
        e.set_short(Ifd::Main, TAG_ORIENTATION, 6);
        e.set_ascii(Ifd::Exif, TAG_DATETIME_ORIGINAL, "2025:06:01 12:34:56");
        e.set(Entry { ifd: Ifd::Exif, tag: TAG_EXPOSURE_TIME, typ: RATIONAL, count: 1, data: rational(1, 120) });
        e.set(Entry { ifd: Ifd::Exif, tag: TAG_F_NUMBER, typ: RATIONAL, count: 1, data: rational(18, 10) });
        e.set_short(Ifd::Exif, TAG_PHOTOGRAPHIC_SENSITIVITY, 100);
        e.set(Entry { ifd: Ifd::Exif, tag: TAG_FOCAL_LENGTH, typ: RATIONAL, count: 1, data: rational(26, 1) });
        e.set_ascii(Ifd::Exif, TAG_LENS_MODEL, "Main camera");
        e.set_ascii(Ifd::Gps, TAG_GPS_LATITUDE_REF, "N");
        let mut lat = rational(50, 1);
        lat.extend(rational(30, 1));
        lat.extend(rational(0, 1));
        e.set(Entry { ifd: Ifd::Gps, tag: TAG_GPS_LATITUDE, typ: RATIONAL, count: 3, data: lat.clone() });
        e.set_ascii(Ifd::Gps, TAG_GPS_LONGITUDE_REF, "E");
        e.set(Entry { ifd: Ifd::Gps, tag: TAG_GPS_LONGITUDE, typ: RATIONAL, count: 3, data: lat });
        to_le(&e.to_tiff())
    }

    /// Re-encodes a big-endian TIFF from our writer as little-endian, to exercise the byte swapping.
    fn to_le(be: &[u8]) -> Vec<u8> {
        // Simplest faithful way: parse, then write each IFD again little-endian by hand.
        let e = Exif::parse(be).unwrap();
        let mut out = b"II*\0\x08\0\0\0".to_vec();
        let groups = [Ifd::Main, Ifd::Exif, Ifd::Gps];
        // IFD0 includes pointers; compute layout in two passes.
        let mut sorted: Vec<Vec<Entry>> = groups
            .iter()
            .map(|g| {
                let mut v: Vec<Entry> = e.entries.iter().filter(|x| x.ifd == *g).cloned().collect();
                v.sort_by_key(|x| x.tag);
                v
            })
            .collect();
        sorted[0].push(Entry { ifd: Ifd::Main, tag: TAG_EXIF_IFD, typ: LONG, count: 1, data: vec![0; 4] });
        sorted[0].push(Entry { ifd: Ifd::Main, tag: TAG_GPS_IFD, typ: LONG, count: 1, data: vec![0; 4] });
        sorted[0].sort_by_key(|x| x.tag);
        let mut ptr_pos = vec![];
        for (gi, g) in sorted.iter().enumerate() {
            let start = out.len();
            if gi > 0 {
                let (_, p) = ptr_pos.iter().find(|(t, _)| *t == if gi == 1 { TAG_EXIF_IFD } else { TAG_GPS_IFD }).copied().unwrap();
                let s = (start as u32).to_le_bytes();
                let p: usize = p;
                out[p..p + 4].copy_from_slice(&s);
            }
            let mut data_at = start + 2 + 12 * g.len() + 4;
            let mut data = vec![];
            out.extend_from_slice(&(g.len() as u16).to_le_bytes());
            for x in g {
                out.extend_from_slice(&x.tag.to_le_bytes());
                out.extend_from_slice(&x.typ.to_le_bytes());
                out.extend_from_slice(&x.count.to_le_bytes());
                let el = match x.typ {
                    5 | 10 => 4,
                    t => type_size(t).unwrap(),
                };
                let mut v = x.data.clone();
                if el > 1 {
                    for c in v.chunks_exact_mut(el) {
                        c.reverse();
                    }
                }
                if gi == 0 {
                    ptr_pos.push((x.tag, out.len()));
                }
                if v.len() <= 4 {
                    v.resize(4, 0);
                    out.extend_from_slice(&v);
                } else {
                    out.extend_from_slice(&(data_at as u32).to_le_bytes());
                    data_at += v.len();
                    data.extend(v);
                }
            }
            out.extend_from_slice(&[0; 4]);
            out.extend(data);
        }
        out
    }

    #[test]
    fn tiff_round_trip_and_le_parse() {
        let le = camera_exif();
        assert!(le.starts_with(b"II*\0"));
        let e = Exif::parse(&le).unwrap();
        assert_eq!(e.string(Ifd::Main, TAG_MAKE).as_deref(), Some("Fairphone"));
        assert_eq!(e.orientation(), 6);
        assert_eq!(e.number(Ifd::Exif, TAG_F_NUMBER), Some(1.8));
        assert_eq!(e.number(Ifd::Exif, TAG_PHOTOGRAPHIC_SENSITIVITY), Some(100.0));
        assert!(e.has_gps());
        let again = Exif::parse(&e.to_tiff()).unwrap();
        let mut a = e.entries.clone();
        let mut b = again.entries.clone();
        a.sort_by_key(|x| (x.ifd, x.tag));
        b.sort_by_key(|x| (x.ifd, x.tag));
        assert_eq!(a, b);
    }

    fn sample_jpeg_with_exif(dir: &Path) -> std::path::PathBuf {
        let img = crate::img::Rgba::filled(16, 8, [200, 100, 50, 255]);
        let j = crate::media::encode::encode_jpeg(&img, 90).unwrap();
        let j = put_jpeg(&j, Some(&camera_exif())).unwrap();
        let p = dir.join("orig.jpg");
        std::fs::write(&p, j).unwrap();
        p
    }

    fn tmpdir(name: &str) -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!("lumen-media-test-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn export_policy_jpeg_png_webp() {
        let dir = tmpdir("exif");
        let orig = sample_jpeg_with_exif(&dir);
        let info = photo_info(&orig).unwrap();
        assert_eq!(info.camera.as_deref(), Some("Fairphone FP6"));
        assert_eq!(info.shutter.as_deref(), Some("1/120s"));
        assert_eq!(info.iso.as_deref(), Some("ISO 100"));
        assert_eq!(info.focal_length, Some(26.0));
        assert!(info.has_gps);
        // Orientation 6: the 16x8 stored picture is 8x16 upright.
        assert_eq!((info.width, info.height), (8, 16));
        assert!(info.taken_at.is_some());

        let mut params = EditParams::default();
        params.layers.push(crate::model::overlay::Overlay::new_text("a".into(), "Café ☕".into()));
        let img = crate::img::Rgba::filled(10, 6, [1, 2, 3, 255]);
        let outputs = [
            ("out.jpg", crate::media::encode::encode_jpeg(&img, 90).unwrap()),
            ("out.png", crate::media::encode::encode_png(&img).unwrap()),
        ];
        for (name, data) in outputs {
            for mode in MetadataMode::ALL {
                let f = dir.join(name);
                std::fs::write(&f, &data).unwrap();
                try_apply_metadata(&orig, &f, mode, Some(&params)).unwrap();
                let e = read(&f).unwrap();
                assert_eq!(e.orientation(), 1);
                assert_eq!(e.string(Ifd::Main, TAG_SOFTWARE).as_deref(), Some("LumenCtrl"));
                assert_eq!(e.has_gps(), mode == MetadataMode::All, "{name} {mode:?}");
                assert_eq!(e.get(Ifd::Main, TAG_MAKE).is_some(), mode != MetadataMode::None, "{name} {mode:?}");
                assert_eq!(e.get(Ifd::Exif, TAG_F_NUMBER).is_some(), mode != MetadataMode::None);
                let back = read_edit_params(&f).unwrap();
                assert_eq!(back.layers[0].text, "Café ☕");
                // The file still decodes.
                let d = crate::media::decode::decode(&f, 100).unwrap();
                assert_eq!((d.w, d.h), (10, 6));
            }
        }
    }

    #[test]
    fn webp_extended_with_exif() {
        if !crate::media::webp::available() {
            eprintln!("libwebp not available: skipped");
            return;
        }
        let dir = tmpdir("webp");
        let orig = sample_jpeg_with_exif(&dir);
        let img = crate::img::Rgba::filled(10, 6, [1, 2, 3, 255]);
        for q in [80, 100] {
            let f = dir.join("out.webp");
            std::fs::write(&f, crate::media::webp::encode(&img, q).unwrap()).unwrap();
            try_apply_metadata(&orig, &f, MetadataMode::NoLocation, None).unwrap();
            let e = read(&f).unwrap();
            assert!(!e.has_gps());
            assert_eq!(e.string(Ifd::Main, TAG_MODEL).as_deref(), Some("Fairphone FP6"));
            let b = std::fs::read(&f).unwrap();
            assert_eq!(&b[12..16], b"VP8X");
            assert_eq!(u32::from_le_bytes([b[4], b[5], b[6], b[7]]) as usize, b.len() - 8);
            let d = crate::media::decode::decode(&f, 100).unwrap();
            assert_eq!((d.w, d.h), (10, 6));
        }
    }
}
