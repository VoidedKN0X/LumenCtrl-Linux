// SPDX-License-Identifier: GPL-3.0-only
//! Still-image input and output: decoding photos (data/ImageLoader.kt), EXIF metadata (the policy of
//! Exporter.applyMetadata and the library's photo facts of Catalog.readMeta), Ultra HDR gain maps
//! (render/Hdr.kt), the export encoders (Exporter.renderToFile, render/HeifImageWriter.kt) and the
//! painter for text/drawing layers and the watermark (render/OverlayPainter.kt, Exporter.drawWatermark).

pub mod decode;
pub mod encode;
pub mod exif;
pub mod heif;
pub mod overlay_paint;
pub mod ultrahdr;
pub mod webp;

/// JPEG marker segments before the image data (SOS), as (marker, payload start, payload end) in `b`.
/// The payload excludes the two length bytes. Stops at SOS or EOI or at the first malformed segment.
pub(crate) fn jpeg_segments(b: &[u8]) -> Vec<(u8, usize, usize)> {
    let mut out = Vec::new();
    if b.len() < 4 || b[0] != 0xFF || b[1] != 0xD8 {
        return out;
    }
    let mut i = 2;
    while i + 4 <= b.len() {
        if b[i] != 0xFF {
            break;
        }
        let m = b[i + 1];
        if m == 0xFF {
            // Fill byte.
            i += 1;
            continue;
        }
        if m == 0xD9 || m == 0xDA {
            out.push((m, i + 2, i + 2));
            break;
        }
        if (0xD0..=0xD7).contains(&m) || m == 0x01 {
            i += 2;
            continue;
        }
        let len = u16::from_be_bytes([b[i + 2], b[i + 3]]) as usize;
        if len < 2 || i + 2 + len > b.len() {
            break;
        }
        out.push((m, i + 4, i + 2 + len));
        i += 2 + len;
    }
    out
}

/// One JPEG APPn segment with its marker and length.
pub(crate) fn jpeg_app_segment(n: u8, payload: &[u8]) -> Vec<u8> {
    let mut v = Vec::with_capacity(payload.len() + 4);
    v.extend_from_slice(&[0xFF, 0xE0 + n]);
    v.extend_from_slice(&((payload.len() + 2) as u16).to_be_bytes());
    v.extend_from_slice(payload);
    v
}

/// CRC-32 (IEEE), for PNG chunks.
pub(crate) fn crc32(parts: &[&[u8]]) -> u32 {
    static TABLE: std::sync::OnceLock<[u32; 256]> = std::sync::OnceLock::new();
    let t = TABLE.get_or_init(|| {
        let mut t = [0u32; 256];
        for (n, e) in t.iter_mut().enumerate() {
            let mut c = n as u32;
            for _ in 0..8 {
                c = if c & 1 != 0 { 0xEDB88320 ^ (c >> 1) } else { c >> 1 };
            }
            *e = c;
        }
        t
    });
    let mut c = 0xFFFFFFFFu32;
    for p in parts {
        for &x in *p {
            c = t[((c ^ x as u32) & 0xFF) as usize] ^ (c >> 8);
        }
    }
    c ^ 0xFFFFFFFF
}
