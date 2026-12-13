// SPDX-License-Identifier: GPL-3.0-only
//! Ultra HDR JPEG (JPEG + gain map), the format Android 14+ reads and writes through Bitmap.getGainmap /
//! setGainmap (render/Hdr.kt):
//! - [`read_source_gain`] is Hdr.readSourceGain: finds the gain map image of an Ultra HDR photo (through
//!   the MPF index, or the XMP container directory) and its parameters (ISO 21496-1 binary metadata
//!   when present, else the Adobe/Google "hdrgm" XMP), averaged to one channel and oriented like the photo.
//! - [`encode`] is Hdr.attachGainmap + Bitmap.compress(JPEG): the SDR primary JPEG carries XMP (hdrgm
//!   version + container directory) and an MPF index; the gain map JPEG follows it with its own hdrgm XMP
//!   (GainMapMin 0, GainMapMax = stops, Gamma 1, offsets 0, HDRCapacityMin 0, HDRCapacityMax = stops),
//!   which Android, Chrome and Google Photos show as HDR.

use crate::img::{Gray, Rgba};
use crate::media::decode;
use crate::media::exif::{self, Exif};
use crate::render::program::SourceGain;
use std::path::Path;

const XMP_NS: &[u8] = b"http://ns.adobe.com/xap/1.0/\0";
const ISO_NS: &[u8] = b"urn:iso:std:iso:ts:21496:-1\0";

/// Gain map parameters per channel (log2 values, as the ISO metadata and hdrgm XMP store them).
#[derive(Clone, Debug, PartialEq)]
pub struct GainParams {
    pub log_min: [f32; 3],
    pub log_max: [f32; 3],
    pub gamma: [f32; 3],
    pub eps_sdr: [f32; 3],
    pub eps_hdr: [f32; 3],
    /// log2 of the display headroom where HDR starts / is shown in full.
    pub capacity_min: f32,
    pub capacity_max: f32,
}

/// Reads an Ultra HDR photo's gain map, or None for SDR photos.
pub fn read_source_gain(path: &Path) -> Option<SourceGain> {
    read_source_gain_bytes(&std::fs::read(path).ok()?)
}

pub fn read_source_gain_bytes(b: &[u8]) -> Option<SourceGain> {
    let (gm, p) = find_gain_map(b)?;
    let (px, ch, w, h) = decode::jpeg_pixels(gm, true).or_else(|_| decode::jpeg_pixels(gm, false)).ok()?;
    // Normalise to one gray channel (the average for colour gain maps, as Hdr.kt does).
    let gray: Vec<u8> = if ch == 1 { px[..w as usize * h as usize].to_vec() } else { px.chunks_exact(ch).map(|c| ((c[0] as u32 + c[1] as u32 + c[2] as u32) / 3) as u8).collect() };
    let o = exif::find_tiff(b).and_then(Exif::parse).map(|e| e.orientation()).unwrap_or(1);
    let contents = oriented_gray(Gray { w, h, px: gray }, o);
    let avg = |v: [f32; 3]| (v[0] + v[1] + v[2]) / 3.0;
    Some(SourceGain {
        contents,
        log_min: avg(p.log_min),
        log_max: avg(p.log_max),
        gamma: avg(p.gamma).max(0.01),
        eps_sdr: avg(p.eps_sdr),
        eps_hdr: avg(p.eps_hdr),
        full_ratio: 2f32.powf(p.capacity_max),
    })
}

fn oriented_gray(g: Gray, o: u32) -> Gray {
    if o <= 1 {
        return g;
    }
    let r = g.to_rgba().oriented(o);
    Gray { w: r.w, h: r.h, px: r.px.chunks_exact(4).map(|c| c[0]).collect() }
}

/// The gain map JPEG inside an Ultra HDR file and its parameters.
pub fn find_gain_map(b: &[u8]) -> Option<(&[u8], GainParams)> {
    if !b.starts_with(&[0xFF, 0xD8]) {
        return None;
    }
    let segs = super::jpeg_segments(b);
    let primary_xmp = segs.iter().find(|&&(m, s, e)| m == 0xE1 && b[s..e].starts_with(XMP_NS)).map(|&(_, s, e)| &b[s + XMP_NS.len()..e]);
    let mut start = None;
    if let Some(&(_, s, e)) = segs.iter().find(|&&(m, s, e)| m == 0xE2 && b[s..e].starts_with(b"MPF\0")) {
        start = mpf_secondary(&b[s + 4..e]).map(|(off, len)| (s + 4 + off, len));
    }
    if start.is_none() {
        // No MPF: the XMP directory gives the gain map's length; it ends the file.
        let xmp = String::from_utf8_lossy(primary_xmp?);
        let len = gain_map_item_length(&xmp)?;
        start = b.len().checked_sub(len).map(|s| (s, len));
    }
    let (s, len) = start?;
    let gm = b.get(s..s.checked_add(len)?.min(b.len()))?;
    if !gm.starts_with(&[0xFF, 0xD8]) {
        return None;
    }
    let gsegs = super::jpeg_segments(gm);
    let iso = gsegs.iter().find(|&&(m, s, e)| m == 0xE2 && gm[s..e].starts_with(ISO_NS)).and_then(|&(_, s, e)| parse_iso(&gm[s + ISO_NS.len()..e]));
    let params = iso.or_else(|| {
        let x = gsegs.iter().find(|&&(m, s, e)| m == 0xE1 && gm[s..e].starts_with(XMP_NS)).map(|&(_, s, e)| &gm[s + XMP_NS.len()..e])?;
        parse_hdrgm(&String::from_utf8_lossy(x))
    })?;
    Some((gm, params))
}

/// (offset from the MPF header, length) of the first non-primary image in an MPF index.
fn mpf_secondary(t: &[u8]) -> Option<(usize, usize)> {
    let le = t.starts_with(b"II*\0");
    if !le && !t.starts_with(b"MM\0*") {
        return None;
    }
    let rd16 = |o: usize| t.get(o..o + 2).map(|x| if le { u16::from_le_bytes([x[0], x[1]]) } else { u16::from_be_bytes([x[0], x[1]]) });
    let rd32 =
        |o: usize| t.get(o..o + 4).map(|x| if le { u32::from_le_bytes([x[0], x[1], x[2], x[3]]) } else { u32::from_be_bytes([x[0], x[1], x[2], x[3]]) });
    let ifd = rd32(4)? as usize;
    let n = rd16(ifd)?;
    for i in 0..n as usize {
        let p = ifd + 2 + i * 12;
        if rd16(p)? == 0xB002 {
            let count = rd32(p + 4)? as usize / 16;
            let off = rd32(p + 8)? as usize;
            for k in 0..count {
                let e = off + k * 16;
                let (size, data) = (rd32(e + 4)? as usize, rd32(e + 8)? as usize);
                if data != 0 {
                    return Some((data, size));
                }
            }
        }
    }
    None
}

/// Item:Length of the GainMap item in the XMP container directory.
fn gain_map_item_length(xmp: &str) -> Option<usize> {
    let at = xmp.find("Item:Semantic=\"GainMap\"")?;
    // The Item element's attributes, in either order around the semantic.
    let from = xmp[..at].rfind('<')?;
    let to = at + xmp[at..].find('>')?;
    attr(&xmp[from..to], "Item:Length")?.parse().ok()
}

fn attr<'a>(s: &'a str, name: &str) -> Option<&'a str> {
    for q in ['"', '\''] {
        let key = format!("{name}={q}");
        if let Some(i) = s.find(&key) {
            let v = &s[i + key.len()..];
            return v.find(q).map(|e| &v[..e]);
        }
    }
    None
}

/// Values of an hdrgm field: an attribute, an element, or an rdf:Seq of three per-channel values.
fn hdrgm_values(xmp: &str, name: &str) -> Option<Vec<f32>> {
    let full = format!("hdrgm:{name}");
    if let Some(v) = attr(xmp, &full) {
        return Some(vec![parse_xmp_value(v)?]);
    }
    let open = format!("<{full}>");
    let i = xmp.find(&open)? + open.len();
    let close = format!("</{full}>");
    let inner = &xmp[i..i + xmp[i..].find(&close)?];
    if inner.contains("<rdf:li") {
        let mut v = Vec::new();
        let mut rest = inner;
        while let Some(a) = rest.find("<rdf:li") {
            let b = a + rest[a..].find('>')? + 1;
            let e = b + rest[b..].find("</rdf:li>")?;
            v.push(parse_xmp_value(&rest[b..e])?);
            rest = &rest[e..];
        }
        (!v.is_empty()).then_some(v)
    } else {
        Some(vec![parse_xmp_value(inner)?])
    }
}

fn parse_xmp_value(s: &str) -> Option<f32> {
    let s = s.trim();
    match s {
        "True" | "true" => Some(1.0),
        "False" | "false" => Some(0.0),
        _ => s.parse().ok(),
    }
}

fn three(v: Option<Vec<f32>>, default: f32) -> [f32; 3] {
    match v.as_deref() {
        Some([a, b, c, ..]) => [*a, *b, *c],
        Some([a, ..]) => [*a; 3],
        _ => [default; 3],
    }
}

/// The Adobe/Google gain map XMP (hdrgm namespace), with the spec's defaults.
pub fn parse_hdrgm(xmp: &str) -> Option<GainParams> {
    if !xmp.contains("hdrgm:") {
        return None;
    }
    let max = hdrgm_values(xmp, "GainMapMax")?;
    // A gain map whose base is the HDR rendition would need the formula inverted: not an SDR-based file.
    if hdrgm_values(xmp, "BaseRenditionIsHDR").and_then(|v| v.first().copied()) == Some(1.0) {
        return None;
    }
    let cap_max = hdrgm_values(xmp, "HDRCapacityMax")?.first().copied()?;
    Some(GainParams {
        log_min: three(hdrgm_values(xmp, "GainMapMin"), 0.0),
        log_max: three(Some(max), 0.0),
        gamma: three(hdrgm_values(xmp, "Gamma"), 1.0),
        eps_sdr: three(hdrgm_values(xmp, "OffsetSDR"), 1.0 / 64.0),
        eps_hdr: three(hdrgm_values(xmp, "OffsetHDR"), 1.0 / 64.0),
        capacity_min: hdrgm_values(xmp, "HDRCapacityMin").and_then(|v| v.first().copied()).unwrap_or(0.0),
        capacity_max: cap_max,
    })
}

/// ISO 21496-1 gain map metadata (the binary form after the namespace in the gain map's APP2).
pub fn parse_iso(d: &[u8]) -> Option<GainParams> {
    let mut r = Rd { d, p: 0 };
    let _min_version = r.u16()?;
    let _writer_version = r.u16()?;
    // A primary image's APP2 holds only the version; the gain map's holds the rest.
    let flags = r.u8()?;
    let channels = if flags & 0x80 != 0 { 3 } else { 1 };
    let backward = flags & 0x04 != 0;
    let common = flags & 0x08 != 0;
    if backward {
        return None;
    }
    let (base_head, alt_head);
    let mut ch = [[0f32; 5]; 3];
    if common {
        let den = r.u32()? as f32;
        if den == 0.0 {
            return None;
        }
        base_head = r.u32()? as f32 / den;
        alt_head = r.u32()? as f32 / den;
        for c in ch.iter_mut().take(channels) {
            c[0] = r.i32()? as f32 / den;
            c[1] = r.i32()? as f32 / den;
            c[2] = r.u32()? as f32 / den;
            c[3] = r.i32()? as f32 / den;
            c[4] = r.i32()? as f32 / den;
        }
    } else {
        let frac_u = |r: &mut Rd| -> Option<f32> {
            let (n, d) = (r.u32()?, r.u32()?);
            (d != 0).then(|| n as f32 / d as f32)
        };
        let frac_i = |r: &mut Rd| -> Option<f32> {
            let (n, d) = (r.i32()?, r.u32()?);
            (d != 0).then(|| n as f32 / d as f32)
        };
        base_head = frac_u(&mut r)?;
        alt_head = frac_u(&mut r)?;
        for c in ch.iter_mut().take(channels) {
            c[0] = frac_i(&mut r)?;
            c[1] = frac_i(&mut r)?;
            c[2] = frac_u(&mut r)?;
            c[3] = frac_i(&mut r)?;
            c[4] = frac_i(&mut r)?;
        }
    }
    if channels == 1 {
        ch[1] = ch[0];
        ch[2] = ch[0];
    }
    let pick = |k: usize| [ch[0][k], ch[1][k], ch[2][k]];
    Some(GainParams {
        log_min: pick(0),
        log_max: pick(1),
        gamma: pick(2),
        eps_sdr: pick(3),
        eps_hdr: pick(4),
        capacity_min: base_head,
        capacity_max: alt_head,
    })
}

struct Rd<'a> {
    d: &'a [u8],
    p: usize,
}

impl Rd<'_> {
    fn take<const N: usize>(&mut self) -> Option<[u8; N]> {
        let v = self.d.get(self.p..self.p + N)?.try_into().ok()?;
        self.p += N;
        Some(v)
    }
    fn u8(&mut self) -> Option<u8> {
        Some(self.take::<1>()?[0])
    }
    fn u16(&mut self) -> Option<u16> {
        Some(u16::from_be_bytes(self.take()?))
    }
    fn u32(&mut self) -> Option<u32> {
        Some(u32::from_be_bytes(self.take()?))
    }
    fn i32(&mut self) -> Option<i32> {
        Some(i32::from_be_bytes(self.take()?))
    }
}

// ---------------------------------------------------------------------------------------------
// Writing

fn fmt(v: f32) -> String {
    let s = format!("{v:.6}");
    let s = s.trim_end_matches('0').trim_end_matches('.');
    if s.is_empty() || s == "-0" { "0".into() } else { s.to_string() }
}

fn primary_xmp(gain_map_len: usize) -> String {
    format!(
        concat!(
            "<x:xmpmeta xmlns:x=\"adobe:ns:meta/\" x:xmptk=\"LumenCtrl\">\n",
            " <rdf:RDF xmlns:rdf=\"http://www.w3.org/1999/02/22-rdf-syntax-ns#\">\n",
            "  <rdf:Description rdf:about=\"\"\n",
            "    xmlns:Container=\"http://ns.google.com/photos/1.0/container/\"\n",
            "    xmlns:Item=\"http://ns.google.com/photos/1.0/container/item/\"\n",
            "    xmlns:hdrgm=\"http://ns.adobe.com/hdr-gain-map/1.0/\"\n",
            "   hdrgm:Version=\"1.0\">\n",
            "   <Container:Directory>\n",
            "    <rdf:Seq>\n",
            "     <rdf:li rdf:parseType=\"Resource\">\n",
            "      <Container:Item Item:Semantic=\"Primary\" Item:Mime=\"image/jpeg\"/>\n",
            "     </rdf:li>\n",
            "     <rdf:li rdf:parseType=\"Resource\">\n",
            "      <Container:Item Item:Semantic=\"GainMap\" Item:Mime=\"image/jpeg\" Item:Length=\"{}\"/>\n",
            "     </rdf:li>\n",
            "    </rdf:Seq>\n",
            "   </Container:Directory>\n",
            "  </rdf:Description>\n",
            " </rdf:RDF>\n",
            "</x:xmpmeta>"
        ),
        gain_map_len
    )
}

fn gain_map_xmp(stops: f32) -> String {
    let s = fmt(stops);
    format!(
        concat!(
            "<x:xmpmeta xmlns:x=\"adobe:ns:meta/\" x:xmptk=\"LumenCtrl\">\n",
            " <rdf:RDF xmlns:rdf=\"http://www.w3.org/1999/02/22-rdf-syntax-ns#\">\n",
            "  <rdf:Description rdf:about=\"\"\n",
            "    xmlns:hdrgm=\"http://ns.adobe.com/hdr-gain-map/1.0/\"\n",
            "   hdrgm:Version=\"1.0\"\n",
            "   hdrgm:GainMapMin=\"0\"\n",
            "   hdrgm:GainMapMax=\"{s}\"\n",
            "   hdrgm:Gamma=\"1\"\n",
            "   hdrgm:OffsetSDR=\"0\"\n",
            "   hdrgm:OffsetHDR=\"0\"\n",
            "   hdrgm:HDRCapacityMin=\"0\"\n",
            "   hdrgm:HDRCapacityMax=\"{s}\"\n",
            "   hdrgm:BaseRenditionIsHDR=\"False\"/>\n",
            " </rdf:RDF>\n",
            "</x:xmpmeta>"
        ),
        s = s
    )
}

/// The MPF APP2 payload ("MPF\0" + big-endian MP index) for a primary of `primary_len` bytes and a gain
/// map at `gain_off` from the MP header, `gain_len` bytes long.
fn mpf_payload(primary_len: u32, gain_off: u32, gain_len: u32) -> Vec<u8> {
    let mut v = b"MPF\0".to_vec();
    v.extend_from_slice(b"MM\0*\0\0\0\x08");
    v.extend_from_slice(&3u16.to_be_bytes());
    // Entries start after: header 8 + count 2 + 3*12 + next-IFD 4 = 50.
    let entries_off = 8 + 2 + 3 * 12 + 4;
    let field = |v: &mut Vec<u8>, tag: u16, typ: u16, count: u32, value: [u8; 4]| {
        v.extend_from_slice(&tag.to_be_bytes());
        v.extend_from_slice(&typ.to_be_bytes());
        v.extend_from_slice(&count.to_be_bytes());
        v.extend_from_slice(&value);
    };
    field(&mut v, 0xB000, 7, 4, *b"0100");
    field(&mut v, 0xB001, 4, 1, 2u32.to_be_bytes());
    field(&mut v, 0xB002, 7, 32, (entries_off as u32).to_be_bytes());
    v.extend_from_slice(&[0; 4]);
    // Primary: baseline MP primary image (0x030000), JPEG; the gain map: plain JPEG, no flags.
    for (attr, size, off) in [(0x0003_0000u32, primary_len, 0u32), (0, gain_len, gain_off)] {
        v.extend_from_slice(&attr.to_be_bytes());
        v.extend_from_slice(&size.to_be_bytes());
        v.extend_from_slice(&off.to_be_bytes());
        v.extend_from_slice(&[0; 4]);
    }
    v
}

/// Ultra HDR JPEG bytes: `sdr` as the primary image, and the gain map from `gain`'s red channel
/// (log2(boost) / `stops`, 0..1), any size (Exporter renders it at half resolution).
pub fn encode(sdr: &Rgba, gain: &Rgba, stops: f32, quality: u8) -> Result<Vec<u8>, String> {
    let primary = crate::media::encode::encode_jpeg(sdr, quality)?;
    let red: Vec<u8> = gain.px.chunks_exact(4).map(|c| c[0]).collect();
    let gm = crate::media::encode::encode_jpeg_gray(&red, gain.w, gain.h, quality)?;
    assemble(&primary, &gm, stops)
}

/// Joins an SDR JPEG and a gain map JPEG into an Ultra HDR file.
pub fn assemble(primary: &[u8], gm: &[u8], stops: f32) -> Result<Vec<u8>, String> {
    if !primary.starts_with(&[0xFF, 0xD8]) || !gm.starts_with(&[0xFF, 0xD8]) {
        return Err("not JPEG".into());
    }
    let stops = stops.max(0.0);
    let mut gm_xmp = XMP_NS.to_vec();
    gm_xmp.extend_from_slice(gain_map_xmp(stops).as_bytes());
    let mut gain_file = vec![0xFF, 0xD8];
    gain_file.extend_from_slice(&super::jpeg_app_segment(1, &gm_xmp));
    gain_file.extend_from_slice(&gm[2..]);

    let mut p_xmp = XMP_NS.to_vec();
    p_xmp.extend_from_slice(primary_xmp(gain_file.len()).as_bytes());
    let xmp_seg = super::jpeg_app_segment(1, &p_xmp);
    let mpf_len = super::jpeg_app_segment(2, &mpf_payload(0, 0, 0)).len();
    let primary_len = 2 + xmp_seg.len() + mpf_len + primary.len() - 2;
    // The MP header sits after SOI, the XMP segment and the MPF segment's marker, length and "MPF\0".
    let mp_header = 2 + xmp_seg.len() + 4 + 4;
    let mpf_seg = super::jpeg_app_segment(2, &mpf_payload(primary_len as u32, (primary_len - mp_header) as u32, gain_file.len() as u32));

    let mut out = Vec::with_capacity(primary_len + gain_file.len());
    out.extend_from_slice(&[0xFF, 0xD8]);
    out.extend_from_slice(&xmp_seg);
    out.extend_from_slice(&mpf_seg);
    out.extend_from_slice(&primary[2..]);
    debug_assert_eq!(out.len(), primary_len);
    out.extend_from_slice(&gain_file);
    Ok(out)
}

/// Writes an Ultra HDR JPEG to `path` (atomically).
pub fn write(sdr: &Rgba, gain: &Rgba, stops: f32, quality: u8, path: &Path) -> Result<(), String> {
    let data = encode(sdr, gain, stops, quality)?;
    crate::data::paths::write_atomic(path, &data).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> (Rgba, Rgba) {
        let mut sdr = Rgba::new(64, 48);
        let mut gain = Rgba::new(32, 24);
        for y in 0..48 {
            for x in 0..64 {
                sdr.put(x, y, [(x * 4) as u8, (y * 5) as u8, 90, 255]);
            }
        }
        for y in 0..24 {
            for x in 0..32 {
                // Left half no boost, right half full boost.
                gain.put(x, y, if x < 16 { [0, 0, 0, 255] } else { [255, 0, 0, 255] });
            }
        }
        (sdr, gain)
    }

    #[test]
    fn write_then_read() {
        let (sdr, gain) = sample();
        let data = encode(&sdr, &gain, 2.5, 92).unwrap();
        let g = read_source_gain_bytes(&data).unwrap();
        assert_eq!((g.contents.w, g.contents.h), (32, 24));
        assert!((g.log_min - 0.0).abs() < 1e-6);
        assert!((g.log_max - 2.5).abs() < 1e-6);
        assert!((g.gamma - 1.0).abs() < 1e-6);
        assert_eq!((g.eps_sdr, g.eps_hdr), (0.0, 0.0));
        assert!((g.full_ratio - 2f32.powf(2.5)).abs() < 1e-4);
        assert!(g.contents.get(4, 12) < 20);
        assert!(g.contents.get(28, 12) > 235);
        // The primary still decodes as the plain SDR picture.
        let d = decode::decode_bytes(&data, 1000).unwrap();
        assert_eq!((d.w, d.h), (64, 48));
        // MPF's primary size points exactly at the gain map.
        let (gm, _) = find_gain_map(&data).unwrap();
        assert_eq!(gm.as_ptr() as usize - data.as_ptr() as usize, data.len() - gm.len());

        // EXIF added afterwards (orientation 6) keeps the structure valid and rotates the gain map too.
        let mut e = Exif::default();
        e.set_short(exif::Ifd::Main, exif::TAG_ORIENTATION, 6);
        let with = exif::put_jpeg(&data, Some(&e.to_tiff())).unwrap();
        let g = read_source_gain_bytes(&with).unwrap();
        assert_eq!((g.contents.w, g.contents.h), (24, 32));
        // Right half (boost) of the stored map is the bottom half when rotated clockwise.
        assert!(g.contents.get(12, 28) > 235 && g.contents.get(12, 3) < 20);
        let segs = crate::media::jpeg_segments(&with);
        let &(_, s, e2) = segs.iter().find(|&&(m, s, e)| m == 0xE2 && with[s..e].starts_with(b"MPF\0")).unwrap();
        let t = &with[s + 4..e2];
        let primary_size = u32::from_be_bytes([t[54], t[55], t[56], t[57]]) as usize;
        assert_eq!(primary_size, with.len() - find_gain_map(&with).unwrap().0.len());
    }

    #[test]
    fn iso_metadata() {
        // Common denominator 1000; one channel: min 0, max 3, gamma 1, offsets 1/64; headroom 0 -> 3.
        let mut d = vec![0, 0, 0, 0, 0x08];
        for v in [1000u32, 0, 3000] {
            d.extend_from_slice(&v.to_be_bytes());
        }
        for v in [0i32, 3000, 1000, 15, 15] {
            d.extend_from_slice(&v.to_be_bytes());
        }
        let p = parse_iso(&d).unwrap();
        assert_eq!(p.log_max, [3.0; 3]);
        assert_eq!(p.gamma, [1.0; 3]);
        assert_eq!(p.capacity_max, 3.0);
        assert!((p.eps_sdr[0] - 0.015).abs() < 1e-6);
    }

    #[test]
    fn xmp_seq_values() {
        let x = r#"<rdf:Description hdrgm:Version="1.0" hdrgm:HDRCapacityMax="2">
          <hdrgm:GainMapMax><rdf:Seq><rdf:li>1</rdf:li><rdf:li>2</rdf:li><rdf:li>3</rdf:li></rdf:Seq></hdrgm:GainMapMax>
        </rdf:Description>"#;
        let p = parse_hdrgm(x).unwrap();
        assert_eq!(p.log_max, [1.0, 2.0, 3.0]);
        assert_eq!(p.eps_sdr, [1.0 / 64.0; 3]);
    }
}
