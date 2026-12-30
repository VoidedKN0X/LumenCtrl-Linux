// SPDX-License-Identifier: GPL-3.0-only
//! Photo decoding (data/ImageLoader.kt decode, plus the bounds-only probe Catalog.readMeta does with
//! inJustDecodeBounds): a file becomes an upright `Rgba` whose long edge is at most `max_dim`.
//!
//! The size is read from the file's header first and anything over [`MAX_PIXELS`] is refused before a
//! single pixel is decoded, so a hostile file can't make us allocate gigabytes (decompression bombs).
//!
//! Formats:
//! - JPEG: in-process with zune-jpeg (falls back to GTK for the rare JPEGs it can't read, e.g. arithmetic
//!   coding or 12-bit). EXIF orientation applied here.
//! - PNG: in-process with the png crate (8 and 16 bit, palette, gray, alpha). eXIf orientation applied.
//! - Everything else through GTK's own loaders (gdk::Texture::from_bytes, which uses glycin / gdk-pixbuf
//!   on the phone and the host): WebP, HEIC/HEIF, AVIF, TIFF, GIF (first frame), BMP and ICO. Never
//!   JPEG XL or a drawing (picsize.rs). HEIF/AVIF carry their rotation in the container, which the loaders
//!   apply; WebP/TIFF EXIF orientation is applied here unless the
//!   loader already did (detected from the decoded size).
//! - Camera raw (DNG, CR2, NEF, ARW, ORF, RW2, PEF, SRW, RAF): GTK when a loader takes it, otherwise the
//!   largest JPEG preview the camera embedded (usually full size), oriented per the file's EXIF.
//!
//! Downscaling is an area average (like BitmapFactory's inSampleSize followed by a filtered scale).

use crate::i18n::t;
use crate::img::Rgba;
use crate::media::exif::{self, Exif};
use std::path::Path;

/// Largest picture decoded (stored pixels): 120 MP, well above any phone camera (the FP6 shoots 50 MP).
pub const MAX_PIXELS: u64 = 120_000_000;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Format {
    Jpeg,
    Png,
    WebP,
    Gif,
    Bmp,
    Tiff,
    Raw,
    Heif,
    Avif,
    Jxl,
}

/// What the header says.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Probe {
    pub format: Format,
    /// Upright size (after the EXIF orientation or the container's own rotation).
    pub width: u32,
    pub height: u32,
    /// Size of the pixels as stored.
    pub stored_w: u32,
    pub stored_h: u32,
    /// EXIF orientation 1..8 still to apply after decoding (1 for formats whose decoders rotate themselves).
    pub orientation: u32,
}

/// The probe of a file already in memory.
pub fn probe_bytes(b: &[u8]) -> Option<Probe> {
    let exif_o = || exif::find_tiff(b).and_then(Exif::parse).map(|e| e.orientation()).unwrap_or(1);
    let (format, w, h, o, native_swap) = if b.starts_with(&[0xFF, 0xD8, 0xFF]) {
        let (w, h) = jpeg_size(b)?;
        (Format::Jpeg, w, h, exif_o(), false)
    } else if b.starts_with(b"\x89PNG\r\n\x1a\n") && b.len() >= 24 {
        let w = u32::from_be_bytes([b[16], b[17], b[18], b[19]]);
        let h = u32::from_be_bytes([b[20], b[21], b[22], b[23]]);
        (Format::Png, w, h, exif_o(), false)
    } else if b.len() >= 16 && &b[0..4] == b"RIFF" && &b[8..12] == b"WEBP" {
        let (w, h) = webp_size(b)?;
        (Format::WebP, w, h, exif_o(), false)
    } else if b.starts_with(b"GIF8") && b.len() >= 10 {
        (Format::Gif, u16::from_le_bytes([b[6], b[7]]) as u32, u16::from_le_bytes([b[8], b[9]]) as u32, 1, false)
    } else if b.starts_with(b"BM") && b.len() >= 26 {
        let hs = u32::from_le_bytes([b[14], b[15], b[16], b[17]]);
        let (w, h) = if hs == 12 {
            (u16::from_le_bytes([b[18], b[19]]) as u32, u16::from_le_bytes([b[20], b[21]]) as u32)
        } else {
            (i32::from_le_bytes([b[18], b[19], b[20], b[21]]).unsigned_abs(), i32::from_le_bytes([b[22], b[23], b[24], b[25]]).unsigned_abs())
        };
        (Format::Bmp, w, h, 1, false)
    } else if b.starts_with(b"II*\0") || b.starts_with(b"MM\0*") || b.starts_with(b"IIRO") || b.starts_with(b"IIU\0") {
        let t = tiff_scan(b);
        let raw = !(b.starts_with(b"II*\0") || b.starts_with(b"MM\0*")) || t.dng || (b.len() > 10 && &b[8..10] == b"CR");
        let (w, h) = t.size?;
        (if raw { Format::Raw } else { Format::Tiff }, w, h, t.orientation, false)
    } else if b.starts_with(b"FUJIFILMCCD-RAW") {
        let j = raf_preview(b)?;
        let (w, h) = jpeg_size(j)?;
        let o = exif::find_tiff(j).and_then(Exif::parse).map(|e| e.orientation()).unwrap_or(1);
        (Format::Raw, w, h, o, false)
    } else if b.len() >= 12 && &b[4..8] == b"ftyp" {
        let fmt = bmff_format(b)?;
        let (w, h, turns) = heif_primary(b)?;
        (fmt, w, h, 1, turns % 2 == 1)
    } else if b.starts_with(&[0xFF, 0x0A]) || b.starts_with(b"\0\0\0\x0cJXL \r\n\x87\n") {
        let (w, h, o) = jxl_header(b)?;
        (Format::Jxl, w, h, 1, o >= 5)
    } else {
        return None;
    };
    if w == 0 || h == 0 {
        return None;
    }
    let swap = native_swap || o >= 5;
    let (uw, uh) = if swap { (h, w) } else { (w, h) };
    Some(Probe { format, width: uw, height: uh, stored_w: w, stored_h: h, orientation: o })
}

/// Decodes `path` upright with its long edge at most `max_dim` (ImageLoader.decode).
pub fn decode(path: &Path, max_dim: u32) -> Result<Rgba, String> {
    let b = std::fs::read(path).map_err(|_| t("Could not decode image").to_string())?;
    decode_bytes(&b, max_dim)
}

/// [`decode`] for a file already in memory.
pub fn decode_bytes(b: &[u8], max_dim: u32) -> Result<Rgba, String> {
    let max_dim = max_dim.max(1);
    if crate::picsize::jpeg_xl(b) {
        return Err(t("JPEG XL pictures can't be shown").into());
    }
    let p = probe_bytes(b);
    if let Some(p) = p {
        if p.stored_w as u64 * p.stored_h as u64 > MAX_PIXELS {
            return Err(t("Could not decode image").into());
        }
    }
    let fail = || if p.is_none() { t("Unsupported image format").to_string() } else { t("Could not decode image").to_string() };
    // (A kind of picture that is read by a package of its own, which may not be there.)
    let missing = match p.map(|p| p.format) {
        Some(Format::Heif) => crate::needs::loader("HEIC").map(|k| ("HEIC", k)),
        Some(Format::Avif) => crate::needs::loader("AVIF").map(|k| ("AVIF", k)),
        _ => None,
    };
    let own = match p.map(|p| p.format) {
        Some(Format::Jpeg) => decode_jpeg(b, max_dim).ok(),
        Some(Format::Png) => decode_png(b, max_dim).ok(),
        _ => None,
    };
    if let Some(img) = own {
        return Ok(img.oriented(p.map_or(1, |p| p.orientation)));
    }
    match gdk_decode(b, max_dim) {
        Ok((img, full_w, full_h)) => {
            let mut o = p.map_or(1, |p| p.orientation);
            if let Some(p) = p {
                // Some loaders (glycin) rotate by EXIF themselves: then the decoded size is the upright one.
                let rotated = full_w == p.stored_h && full_h == p.stored_w && p.stored_w != p.stored_h;
                if o >= 5 && rotated {
                    o = 1;
                }
                if (2..=4).contains(&o) && gdk_applies_orientation() {
                    o = 1;
                }
            }
            Ok(img.oriented(o))
        }
        Err(e) => {
            if p.map(|p| p.format) == Some(Format::Raw) {
                if let Some(img) = raw_preview(b, max_dim) {
                    return Ok(img);
                }
            }
            if p.is_none() {
                return Err(t("Unsupported image format").into());
            }
            let _ = e;
            Err(missing.map_or_else(fail, |(name, k)| crate::needs::package(name, k)))
        }
    }
}

/// Whether GTK's loaders apply EXIF orientation themselves, found once with a 2x1 PNG marked as mirrored
/// (orientation 2), which can't be told from the size. glycin does; the old gdk-pixbuf loaders don't.
fn gdk_applies_orientation() -> bool {
    static R: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *R.get_or_init(|| {
        let mut img = Rgba::new(2, 1);
        img.put(0, 0, [255, 0, 0, 255]);
        img.put(1, 0, [0, 0, 255, 255]);
        let Ok(png) = crate::media::encode::encode_png(&img) else { return false };
        let mut e = Exif::default();
        e.set_short(exif::Ifd::Main, exif::TAG_ORIENTATION, 2);
        let Ok(png) = exif::put_png(&png, Some(&e.to_tiff())) else { return false };
        match gdk_texture(&png) {
            Ok(t) => Rgba::from_texture(&t).get(0, 0)[2] > 128,
            Err(_) => false,
        }
    })
}

/// Decodes through GTK's loaders. Returns the picture shrunk to `max_dim` and the decoded full size.
fn gdk_decode(b: &[u8], max_dim: u32) -> Result<(Rgba, u32, u32), String> {
    let tex = gdk_texture(b)?;
    let full = Rgba::from_texture(&tex);
    drop(tex);
    let (fw, fh) = (full.w, full.h);
    if fw as u64 * fh as u64 > MAX_PIXELS {
        return Err("too large".into());
    }
    let img = if full.long_edge() > max_dim { shrink(&full.px, 4, fw, fh, max_dim) } else { full };
    Ok((img, fw, fh))
}

/// A GDK texture from encoded bytes (thread-safe: GTK documents loading off the main thread).
pub fn gdk_texture(b: &[u8]) -> Result<gtk::gdk::Texture, String> {
    if !crate::picsize::opens(b, crate::picsize::OWN) {
        return Err("not for a reader".into());
    }
    let bytes = gtk::glib::Bytes::from(b);
    gtk::gdk::Texture::from_bytes(&bytes).map_err(|e| e.to_string())
}

/// Decodes a JPEG with zune-jpeg to (pixels, channels, w, h); `gray` asks for one channel (gain maps).
pub(crate) fn jpeg_pixels(b: &[u8], gray: bool) -> Result<(Vec<u8>, usize, u32, u32), String> {
    use zune_jpeg::zune_core::colorspace::ColorSpace;
    use zune_jpeg::zune_core::options::DecoderOptions;
    let (w, h) = jpeg_size(b).ok_or("not a JPEG")?;
    if w as u64 * h as u64 > MAX_PIXELS {
        return Err("too large".into());
    }
    let cs = if gray { ColorSpace::Luma } else { ColorSpace::RGB };
    let opts = DecoderOptions::default().jpeg_set_out_colorspace(cs).set_max_width(65535).set_max_height(65535).set_strict_mode(false);
    let mut d = zune_jpeg::JpegDecoder::new_with_options(b, opts);
    let px = d.decode().map_err(|e| format!("{e:?}"))?;
    let info = d.info().ok_or("no info")?;
    let (w, h) = (info.width as u32, info.height as u32);
    let ch = if gray { 1 } else { 3 };
    if px.len() < w as usize * h as usize * ch {
        return Err("short JPEG output".into());
    }
    Ok((px, ch, w, h))
}

fn decode_jpeg(b: &[u8], max_dim: u32) -> Result<Rgba, String> {
    let (px, ch, w, h) = jpeg_pixels(b, false)?;
    Ok(shrink(&px, ch, w, h, max_dim))
}

fn decode_png(b: &[u8], max_dim: u32) -> Result<Rgba, String> {
    let mut d = png::Decoder::new_with_limits(std::io::Cursor::new(b), png::Limits { bytes: (MAX_PIXELS * 8) as usize });
    d.set_transformations(png::Transformations::normalize_to_color8());
    let mut r = d.read_info().map_err(|e| e.to_string())?;
    let mut buf = vec![0u8; r.output_buffer_size().ok_or("PNG too large")?];
    let info = r.next_frame(&mut buf).map_err(|e| e.to_string())?;
    let ch = match info.color_type {
        png::ColorType::Grayscale => 1,
        png::ColorType::GrayscaleAlpha => 2,
        png::ColorType::Rgb => 3,
        png::ColorType::Rgba => 4,
        png::ColorType::Indexed => return Err("palette not expanded".into()),
    };
    // Rows may be padded to the line size.
    let line = info.line_size;
    let (w, h) = (info.width, info.height);
    let px: Vec<u8> =
        if line == w as usize * ch { buf.truncate(line * h as usize); buf } else { (0..h as usize).flat_map(|y| buf[y * line..y * line + w as usize * ch].to_vec()).collect() };
    Ok(shrink(&px, ch, w, h, max_dim))
}

/// Interleaved 1–4 channel pixels to RGBA, area-averaged down so the long edge is at most `max_dim`
/// (the size rounded as ImageLoader does).
pub(crate) fn shrink(px: &[u8], ch: usize, w: u32, h: u32, max_dim: u32) -> Rgba {
    let rgba_at = |i: usize| -> [u32; 4] {
        let p = &px[i * ch..i * ch + ch];
        match ch {
            1 => [p[0] as u32, p[0] as u32, p[0] as u32, 255],
            2 => [p[0] as u32, p[0] as u32, p[0] as u32, p[1] as u32],
            3 => [p[0] as u32, p[1] as u32, p[2] as u32, 255],
            _ => [p[0] as u32, p[1] as u32, p[2] as u32, p[3] as u32],
        }
    };
    let long = w.max(h);
    if long <= max_dim {
        if ch == 4 {
            return Rgba { w, h, px: px[..w as usize * h as usize * 4].to_vec() };
        }
        let mut out = Vec::with_capacity(w as usize * h as usize * 4);
        for i in 0..w as usize * h as usize {
            let c = rgba_at(i);
            out.extend_from_slice(&[c[0] as u8, c[1] as u8, c[2] as u8, c[3] as u8]);
        }
        return Rgba { w, h, px: out };
    }
    let s = max_dim as f64 / long as f64;
    let tw = ((w as f64 * s).round() as u32).max(1);
    let th = ((h as f64 * s).round() as u32).max(1);
    let mut out = Rgba::new(tw, th);
    let xs: Vec<(u32, u32)> = (0..tw)
        .map(|x| {
            let x0 = (x as u64 * w as u64 / tw as u64) as u32;
            let x1 = (((x + 1) as u64 * w as u64).div_ceil(tw as u64) as u32).clamp(x0 + 1, w);
            (x0, x1)
        })
        .collect();
    let mut acc = vec![[0u32; 4]; tw as usize];
    for y in 0..th {
        let y0 = (y as u64 * h as u64 / th as u64) as u32;
        let y1 = (((y + 1) as u64 * h as u64).div_ceil(th as u64) as u32).clamp(y0 + 1, h);
        acc.iter_mut().for_each(|a| *a = [0; 4]);
        for yy in y0..y1 {
            let row = yy as usize * w as usize;
            for (x, &(x0, x1)) in xs.iter().enumerate() {
                let a = &mut acc[x];
                for xx in x0..x1 {
                    let c = rgba_at(row + xx as usize);
                    a[0] += c[0];
                    a[1] += c[1];
                    a[2] += c[2];
                    a[3] += c[3];
                }
            }
        }
        for (x, &(x0, x1)) in xs.iter().enumerate() {
            let n = (y1 - y0) * (x1 - x0);
            let a = acc[x];
            out.put(x as u32, y, [((a[0] + n / 2) / n) as u8, ((a[1] + n / 2) / n) as u8, ((a[2] + n / 2) / n) as u8, ((a[3] + n / 2) / n) as u8]);
        }
    }
    out
}

// ---------------------------------------------------------------------------------------------
// Header parsers

/// Width and height from a JPEG's frame header.
pub(crate) fn jpeg_size(b: &[u8]) -> Option<(u32, u32)> {
    if !b.starts_with(&[0xFF, 0xD8]) {
        return None;
    }
    let mut i = 2;
    while i + 4 <= b.len() {
        if b[i] != 0xFF {
            return None;
        }
        let m = b[i + 1];
        if m == 0xFF {
            i += 1;
            continue;
        }
        if (0xD0..=0xD8).contains(&m) || m == 0x01 {
            i += 2;
            continue;
        }
        let len = u16::from_be_bytes([b[i + 2], b[i + 3]]) as usize;
        let sof = matches!(m, 0xC0..=0xC3 | 0xC5..=0xC7 | 0xC9..=0xCB | 0xCD..=0xCF);
        if sof && i + 9 <= b.len() {
            let h = u16::from_be_bytes([b[i + 5], b[i + 6]]) as u32;
            let w = u16::from_be_bytes([b[i + 7], b[i + 8]]) as u32;
            return Some((w, h));
        }
        if m == 0xDA || m == 0xD9 || len < 2 {
            return None;
        }
        i += 2 + len;
    }
    None
}

fn webp_size(b: &[u8]) -> Option<(u32, u32)> {
    for (t, s, e) in exif::riff_chunks(b) {
        let d = &b[s..e];
        match &t {
            b"VP8X" if d.len() >= 10 => {
                let w = 1 + u32::from_le_bytes([d[4], d[5], d[6], 0]);
                let h = 1 + u32::from_le_bytes([d[7], d[8], d[9], 0]);
                return Some((w, h));
            }
            b"VP8 " if d.len() >= 10 && d[3..6] == [0x9D, 0x01, 0x2A] => {
                return Some(((u16::from_le_bytes([d[6], d[7]]) & 0x3FFF) as u32, (u16::from_le_bytes([d[8], d[9]]) & 0x3FFF) as u32));
            }
            b"VP8L" if d.len() >= 5 && d[0] == 0x2F => {
                let v = u32::from_le_bytes([d[1], d[2], d[3], d[4]]);
                return Some(((v & 0x3FFF) + 1, ((v >> 14) & 0x3FFF) + 1));
            }
            _ => {}
        }
    }
    None
}

/// What a TIFF-structured file (TIFF, DNG and most raws) holds: the largest image in any IFD, the IFD0
/// orientation, and the embedded JPEG streams (offset, length).
#[derive(Default)]
struct TiffScan {
    size: Option<(u32, u32)>,
    orientation: u32,
    dng: bool,
    jpegs: Vec<(usize, usize)>,
}

fn tiff_scan(b: &[u8]) -> TiffScan {
    let mut out = TiffScan { orientation: 1, ..Default::default() };
    if b.len() < 8 {
        return out;
    }
    let le = b[0] == b'I';
    let u16_at = |o: usize| b.get(o..o + 2).map(|x| if le { u16::from_le_bytes([x[0], x[1]]) } else { u16::from_be_bytes([x[0], x[1]]) });
    let u32_at = |o: usize| {
        b.get(o..o + 4).map(|x| if le { u32::from_le_bytes([x[0], x[1], x[2], x[3]]) } else { u32::from_be_bytes([x[0], x[1], x[2], x[3]]) })
    };
    // Values of a SHORT/LONG field (at most 64).
    let values = |p: usize| -> Vec<u64> {
        let (Some(typ), Some(count)) = (u16_at(p + 2), u32_at(p + 4)) else { return vec![] };
        let sz = match typ {
            3 => 2,
            4 | 13 => 4,
            _ => return vec![],
        };
        let count = count.min(64) as usize;
        let base = if sz * count <= 4 { p + 8 } else { u32_at(p + 8).unwrap_or(u32::MAX) as usize };
        (0..count).filter_map(|i| if sz == 2 { u16_at(base + i * 2).map(|v| v as u64) } else { u32_at(base + i * 4).map(|v| v as u64) }).collect()
    };
    let mut todo = vec![(u32_at(4).unwrap_or(0) as usize, true)];
    let mut seen = std::collections::HashSet::new();
    let mut best = 0u64;
    while let Some((off, first)) = todo.pop() {
        if off == 0 || off >= b.len() || !seen.insert(off) || seen.len() > 64 {
            continue;
        }
        let Some(n) = u16_at(off) else { continue };
        let (mut w, mut h, mut comp, mut jif, mut jifl, mut strips, mut counts) = (0u64, 0u64, 0u64, 0u64, 0u64, vec![], vec![]);
        for i in 0..n.min(500) as usize {
            let p = off + 2 + i * 12;
            let Some(tag) = u16_at(p) else { break };
            let v = values(p);
            let first_v = v.first().copied().unwrap_or(0);
            match tag {
                0x0100 => w = first_v,
                0x0101 => h = first_v,
                0x0103 => comp = first_v,
                0x0111 => strips = v,
                0x0117 => counts = v,
                0x0112 if first && (1..=8).contains(&first_v) => out.orientation = first_v as u32,
                0x0201 => jif = first_v,
                0x0202 => jifl = first_v,
                0x014A => todo.extend(v.iter().map(|&o| (o as usize, false))),
                0x8769 | 0x8825 => {}
                0xC612 => out.dng = true,
                _ => {}
            }
        }
        if w * h > best {
            best = w * h;
            out.size = Some((w as u32, h as u32));
        }
        if jif > 0 && jifl > 0 {
            out.jpegs.push((jif as usize, jifl as usize));
        }
        if (comp == 6 || comp == 7) && strips.len() == 1 && counts.len() == 1 {
            out.jpegs.push((strips[0] as usize, counts[0] as usize));
        }
        let next = u32_at(off + 2 + n as usize * 12).unwrap_or(0) as usize;
        todo.push((next, false));
    }
    out
}

/// The full-size JPEG of a Fujifilm RAF.
fn raf_preview(b: &[u8]) -> Option<&[u8]> {
    let off = u32::from_be_bytes(b.get(84..88)?.try_into().ok()?) as usize;
    let len = u32::from_be_bytes(b.get(88..92)?.try_into().ok()?) as usize;
    b.get(off..off.checked_add(len)?)
}

/// The largest decodable JPEG preview inside a raw file, shrunk and oriented.
fn raw_preview(b: &[u8], max_dim: u32) -> Option<Rgba> {
    let (cands, o): (Vec<&[u8]>, u32) = if b.starts_with(b"FUJIFILMCCD-RAW") {
        let j = raf_preview(b)?;
        (vec![j], exif::find_tiff(j).and_then(Exif::parse).map(|e| e.orientation()).unwrap_or(1))
    } else {
        let s = tiff_scan(b);
        let mut v: Vec<&[u8]> = s.jpegs.iter().filter_map(|&(o, l)| b.get(o..o.checked_add(l)?)).filter(|j| j.starts_with(&[0xFF, 0xD8])).collect();
        v.sort_by_key(|j| std::cmp::Reverse(jpeg_size(j).map_or(0, |(w, h)| w as u64 * h as u64)));
        (v, s.orientation)
    };
    cands.into_iter().find_map(|j| decode_jpeg(j, max_dim).ok()).map(|img| img.oriented(o))
}

/// HEIF or AVIF from the ftyp brands.
fn bmff_format(b: &[u8]) -> Option<Format> {
    let size = u32::from_be_bytes([b[0], b[1], b[2], b[3]]) as usize;
    let ftyp = b.get(8..size.min(b.len()))?;
    let brands: Vec<&[u8]> = std::iter::once(ftyp.get(0..4)?).chain(ftyp.get(8..).unwrap_or(&[]).chunks_exact(4)).collect();
    if brands.iter().any(|x| *x == b"avif" || *x == b"avis") {
        return Some(Format::Avif);
    }
    if brands.iter().any(|x| matches!(*x, b"heic" | b"heix" | b"hevc" | b"hevx" | b"heim" | b"heis" | b"mif1" | b"msf1")) {
        return Some(Format::Heif);
    }
    None
}

/// Child boxes of an ISO-BMFF box body: (type, body start, body end).
fn bmff_boxes(b: &[u8], from: usize, to: usize) -> Vec<([u8; 4], usize, usize)> {
    let mut v = Vec::new();
    let mut i = from;
    while i + 8 <= to {
        let size = u32::from_be_bytes([b[i], b[i + 1], b[i + 2], b[i + 3]]) as u64;
        let t = [b[i + 4], b[i + 5], b[i + 6], b[i + 7]];
        let (hdr, size) = match size {
            0 => (8, (to - i) as u64),
            1 => match b.get(i + 8..i + 16) {
                Some(x) => (16, u64::from_be_bytes(x.try_into().unwrap())),
                None => break,
            },
            s => (8, s),
        };
        if size < hdr as u64 || i as u64 + size > to as u64 {
            break;
        }
        v.push((t, i + hdr, i + size as usize));
        i += size as usize;
    }
    v
}

/// The primary item's size of a HEIF/AVIF (ispe, cropped by clap) and its rotation in quarter turns
/// (irot), from the meta box's pitm, ipma and ipco.
fn heif_primary(b: &[u8]) -> Option<(u32, u32, u32)> {
    let top = bmff_boxes(b, 0, b.len());
    let &(_, ms, me) = top.iter().find(|x| &x.0 == b"meta")?;
    // meta is a full box: 4 bytes of version and flags.
    let meta = bmff_boxes(b, ms + 4, me);
    let be16 = |o: usize| b.get(o..o + 2).map(|x| u16::from_be_bytes([x[0], x[1]]) as u32);
    let be32 = |o: usize| b.get(o..o + 4).map(|x| u32::from_be_bytes([x[0], x[1], x[2], x[3]]));
    let &(_, ps, _) = meta.iter().find(|x| &x.0 == b"pitm")?;
    let primary = if b[ps] == 0 { be16(ps + 4)? } else { be32(ps + 4)? };
    let &(_, is, ie) = meta.iter().find(|x| &x.0 == b"iprp")?;
    let iprp = bmff_boxes(b, is, ie);
    let &(_, cs, ce) = iprp.iter().find(|x| &x.0 == b"ipco")?;
    let props = bmff_boxes(b, cs, ce);
    let mut assoc = Vec::new();
    for &(t, s, _) in &iprp {
        if &t != b"ipma" {
            continue;
        }
        let version = b[s];
        let flags = be32(s)? & 0xFF_FFFF;
        let n = be32(s + 4)?;
        let mut p = s + 8;
        for _ in 0..n.min(100_000) {
            let id = if version < 1 { be16(p)? } else { be32(p)? };
            p += if version < 1 { 2 } else { 4 };
            let count = *b.get(p)?;
            p += 1;
            for _ in 0..count {
                let idx = if flags & 1 == 1 {
                    let v = be16(p)? & 0x7FFF;
                    p += 2;
                    v
                } else {
                    let v = (*b.get(p)? & 0x7F) as u32;
                    p += 1;
                    v
                };
                if id == primary {
                    assoc.push(idx as usize);
                }
            }
        }
    }
    let (mut w, mut h, mut turns) = (0, 0, 0);
    let mut crop = None;
    for idx in assoc {
        let Some(&(t, s, _)) = props.get(idx.wrapping_sub(1)) else { continue };
        match &t {
            b"ispe" => {
                w = be32(s + 4)?;
                h = be32(s + 8)?;
            }
            b"clap" => {
                let f = |o: usize| -> Option<u32> {
                    let (n, d) = (be32(s + o)?, be32(s + o + 4)?);
                    (d != 0).then(|| (n as f64 / d as f64).round() as u32)
                };
                crop = Some((f(0)?, f(8)?));
            }
            b"irot" => turns = (b[s] & 3) as u32,
            _ => {}
        }
    }
    if let Some((cw, ch)) = crop {
        (w, h) = (cw, ch);
    }
    (w > 0 && h > 0).then_some((w, h, turns))
}

/// JPEG XL size header and orientation from the codestream (bare, or in the container's jxlc/jxlp box).
fn jxl_header(b: &[u8]) -> Option<(u32, u32, u32)> {
    let cs: &[u8] = if b.starts_with(&[0xFF, 0x0A]) {
        &b[2..]
    } else {
        let mut i = 0;
        let mut found = None;
        while i + 8 <= b.len() {
            let size = u32::from_be_bytes([b[i], b[i + 1], b[i + 2], b[i + 3]]) as usize;
            let t = &b[i + 4..i + 8];
            let (hdr, size) = if size == 1 {
                (16, u64::from_be_bytes(b.get(i + 8..i + 16)?.try_into().ok()?) as usize)
            } else if size == 0 {
                (8, b.len() - i)
            } else {
                (8, size)
            };
            if t == b"jxlc" {
                found = b.get(i + hdr..);
                break;
            }
            if t == b"jxlp" {
                found = b.get(i + hdr + 4..);
                break;
            }
            if size < 8 {
                return None;
            }
            i += size;
        }
        let f = found?;
        if !f.starts_with(&[0xFF, 0x0A]) {
            return None;
        }
        &f[2..]
    };
    let mut r = Bits { b: cs, pos: 0 };
    let small = r.u(1)? == 1;
    let dim = |r: &mut Bits| -> Option<u32> {
        let sel = r.u(2)?;
        Some(1 + r.u([9, 13, 18, 30][sel as usize])?)
    };
    let h = if small { (r.u(5)? + 1) * 8 } else { dim(&mut r)? };
    let ratio = r.u(3)?;
    let w = if ratio == 0 {
        if small { (r.u(5)? + 1) * 8 } else { dim(&mut r)? }
    } else {
        let (n, d) = [(1, 1), (12, 10), (4, 3), (3, 2), (16, 9), (5, 4), (2, 1)][ratio as usize - 1];
        (h as u64 * n / d) as u32
    };
    let mut o = 1;
    if r.u(1)? == 0 && r.u(1)? == 1 {
        o = 1 + r.u(3)?;
    }
    Some((w, h, o))
}

/// LSB-first bit reader (JPEG XL).
struct Bits<'a> {
    b: &'a [u8],
    pos: usize,
}

impl Bits<'_> {
    fn u(&mut self, n: u32) -> Option<u32> {
        let mut v = 0u32;
        for k in 0..n {
            let byte = *self.b.get(self.pos / 8)?;
            v |= (((byte >> (self.pos % 8)) & 1) as u32) << k;
            self.pos += 1;
        }
        Some(v)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A 4x2 picture with distinct corners: top-left red, top-right green, bottom-left blue, bottom-right white.
    fn corners() -> Rgba {
        let mut img = Rgba::filled(4, 2, [128, 128, 128, 255]);
        img.put(0, 0, [255, 0, 0, 255]);
        img.put(3, 0, [0, 255, 0, 255]);
        img.put(0, 1, [0, 0, 255, 255]);
        img.put(3, 1, [255, 255, 255, 255]);
        img
    }

    fn close(a: [u8; 4], b: [u8; 4]) -> bool {
        (0..3).all(|k| (a[k] as i32 - b[k] as i32).abs() < 60)
    }

    #[test]
    fn orientation_6_rotates_clockwise() {
        // Scaled up so JPEG's chroma subsampling keeps the corners recognisable.
        let img = corners().resized(64, 32);
        let mut e = Exif::default();
        e.set_short(exif::Ifd::Main, exif::TAG_ORIENTATION, 6);
        let tiff = e.to_tiff();
        let jpg = exif::put_jpeg(&crate::media::encode::encode_jpeg(&img, 95).unwrap(), Some(&tiff)).unwrap();
        let png = exif::put_png(&crate::media::encode::encode_png(&img).unwrap(), Some(&tiff)).unwrap();
        for data in [jpg, png] {
            let p = probe_bytes(&data).unwrap();
            assert_eq!((p.width, p.height, p.orientation), (32, 64, 6));
            let d = decode_bytes(&data, 1000).unwrap();
            assert_eq!((d.w, d.h), (32, 64));
            // Rotated 90° clockwise: the stored top-left (red) is now top-right, bottom-left (blue) top-left.
            assert!(close(d.get(31, 0), [255, 0, 0, 255]), "{:?}", d.get(31, 0));
            assert!(close(d.get(0, 0), [0, 0, 255, 255]), "{:?}", d.get(0, 0));
            assert!(close(d.get(31, 63), [0, 255, 0, 255]), "{:?}", d.get(31, 63));
            assert!(close(d.get(0, 63), [255, 255, 255, 255]));
        }
    }

    #[test]
    fn downscales_to_max_dim() {
        let img = Rgba::filled(300, 200, [10, 200, 30, 255]);
        let j = crate::media::encode::encode_jpeg(&img, 90).unwrap();
        let d = decode_bytes(&j, 150).unwrap();
        assert_eq!((d.w, d.h), (150, 100));
        assert!(close(d.get(75, 50), [10, 200, 30, 255]));
    }

    #[test]
    fn refuses_huge_before_decoding() {
        // A PNG header claiming 20000 x 20000 with no data behind it.
        let mut png = b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR".to_vec();
        png.extend_from_slice(&20000u32.to_be_bytes());
        png.extend_from_slice(&20000u32.to_be_bytes());
        png.extend_from_slice(&[8, 6, 0, 0, 0]);
        let crc = crate::media::crc32(&[&png[12..29]]);
        png.extend_from_slice(&crc.to_be_bytes());
        assert_eq!(probe_bytes(&png).unwrap().stored_w, 20000);
        assert!(decode_bytes(&png, 100).is_err());
    }

    #[test]
    fn webp_orientation_via_gtk() {
        if !crate::media::webp::available() {
            return;
        }
        let img = corners().resized(64, 32);
        let mut e = Exif::default();
        e.set_short(exif::Ifd::Main, exif::TAG_ORIENTATION, 6);
        let w = exif::put_webp(&crate::media::webp::encode(&img, 100).unwrap(), Some(&e.to_tiff())).unwrap();
        let Ok(d) = decode_bytes(&w, 1000) else { return };
        assert_eq!((d.w, d.h), (32, 64));
        assert!(close(d.get(31, 0), [255, 0, 0, 255]) && close(d.get(0, 0), [0, 0, 255, 255]));
    }

    #[test]
    fn gtk_formats_decode() {
        // WebP through GTK's loaders (when libwebp is there to make one).
        if crate::media::webp::available() {
            let img = corners().resized(64, 32);
            let w = crate::media::webp::encode(&img, 100).unwrap();
            assert_eq!(probe_bytes(&w).unwrap().format, Format::WebP);
            match decode_bytes(&w, 1000) {
                Ok(d) => assert_eq!((d.w, d.h), (64, 32)),
                Err(e) => eprintln!("WebP via GTK not available here: {e}"),
            }
        }
    }

    #[test]
    fn jpeg_xl_never_reaches_the_systems_reader() {
        for head in [&[0xFFu8, 0x0A][..], b"\0\0\0\x0cJXL \r\n\x87\n"] {
            let mut b = head.to_vec();
            b.resize(4000, 0x5A);
            assert_eq!(gdk_texture(&b).unwrap_err(), "not for a reader");
            assert_eq!(decode_bytes(&b, 1000).unwrap_err(), t("JPEG XL pictures can't be shown"));
        }
        // Nor a drawing, which can be made so that its reader is never done.
        let b = b"<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"9\" height=\"9\"/>";
        assert!(gdk_texture(b).is_err() && decode_bytes(b, 1000).is_err());
    }

    #[test]
    fn jxl_and_bmff_headers() {
        // JPEG XL "small" header: 8x8 (h = (0+1)*8, ratio 1 = square), all_default metadata.
        // bits: small=1, h_div8-1=0 (5 bits), ratio=1 (3 bits), all_default=1
        let bits: u32 = 1 | (0 << 1) | (1 << 6) | (1 << 9);
        let cs = [0xFF, 0x0A, (bits & 0xFF) as u8, (bits >> 8) as u8];
        assert_eq!(jxl_header(&cs), Some((8, 8, 1)));
        fn bx(t: &[u8], body: &[u8]) -> Vec<u8> {
            let mut v = ((body.len() + 8) as u32).to_be_bytes().to_vec();
            v.extend_from_slice(t);
            v.extend_from_slice(body);
            v
        }
        let mut ispe = vec![0, 0, 0, 0];
        ispe.extend_from_slice(&4000u32.to_be_bytes());
        ispe.extend_from_slice(&3008u32.to_be_bytes());
        let mut clap = Vec::new();
        for v in [4000u32, 1, 3000, 1, 0, 1, 0, 1] {
            clap.extend_from_slice(&v.to_be_bytes());
        }
        let ipco = [bx(b"ispe", &ispe), bx(b"clap", &clap), bx(b"irot", &[1])].concat();
        // ipma: version 0, flags 0, one entry: item 1 with properties 1, 2, 3.
        let ipma = [0, 0, 0, 0, 0, 0, 0, 1, 0, 1, 3, 1, 2, 0x83];
        let iprp = bx(b"iprp", &[bx(b"ipco", &ipco), bx(b"ipma", &ipma)].concat());
        let meta = bx(b"meta", &[&[0u8, 0, 0, 0][..], &bx(b"pitm", &[0, 0, 0, 0, 0, 1]), &iprp].concat());
        let heic = [bx(b"ftyp", b"heic\0\0\0\0mif1heic"), meta].concat();
        let p = probe_bytes(&heic).unwrap();
        assert_eq!((p.format, p.width, p.height, p.orientation), (Format::Heif, 3000, 4000, 1));
    }
}
