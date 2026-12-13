// SPDX-License-Identifier: GPL-3.0-only
//! Export encoders (render/Exporter.kt ExportFormat and the Bitmap.compress part of renderToFile, plus
//! Exporter.saveJpeg). JPEG and PNG are encoded in-process; WebP, HEIC and AVIF use the system's libwebp
//! and libheif, loaded at run time (see webp.rs, heif.rs), and are offered only where those work.

use crate::img::Rgba;
use crate::media::{heif, webp};
use std::path::Path;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ExportFormat {
    Jpeg,
    Png,
    WebP,
    Heic,
    Avif,
}

impl ExportFormat {
    pub const ALL: [ExportFormat; 5] = [ExportFormat::Jpeg, ExportFormat::Png, ExportFormat::WebP, ExportFormat::Heic, ExportFormat::Avif];

    pub fn label(self) -> &'static str {
        match self {
            ExportFormat::Jpeg => "JPEG",
            ExportFormat::Png => "PNG",
            ExportFormat::WebP => "WebP",
            ExportFormat::Heic => "HEIC",
            ExportFormat::Avif => "AVIF",
        }
    }

    pub fn ext(self) -> &'static str {
        match self {
            ExportFormat::Jpeg => "jpg",
            ExportFormat::Png => "png",
            ExportFormat::WebP => "webp",
            ExportFormat::Heic => "heic",
            ExportFormat::Avif => "avif",
        }
    }

    pub fn mime(self) -> &'static str {
        match self {
            ExportFormat::Jpeg => "image/jpeg",
            ExportFormat::Png => "image/png",
            ExportFormat::WebP => "image/webp",
            ExportFormat::Heic => "image/heic",
            ExportFormat::Avif => "image/avif",
        }
    }

    /// The enum name as Android stores it in settings ("JPEG", "PNG", "WEBP", "HEIC", "AVIF").
    pub fn key(self) -> &'static str {
        match self {
            ExportFormat::Jpeg => "JPEG",
            ExportFormat::Png => "PNG",
            ExportFormat::WebP => "WEBP",
            ExportFormat::Heic => "HEIC",
            ExportFormat::Avif => "AVIF",
        }
    }

    pub fn from_key(k: &str) -> Option<ExportFormat> {
        Self::ALL.into_iter().find(|f| f.key() == k)
    }

    /// HEIC and AVIF are written without EXIF (so without any metadata), as on Android.
    pub fn heif(self) -> bool {
        matches!(self, ExportFormat::Heic | ExportFormat::Avif)
    }

    /// Whether this system can write the format (the export sheet hides the ones it can't, as Android
    /// hides AVIF on phones without an AV1 encoder).
    pub fn available(self) -> bool {
        match self {
            ExportFormat::Jpeg | ExportFormat::Png => true,
            ExportFormat::WebP => webp::available(),
            ExportFormat::Heic => heif::supported(heif::Kind::Heic),
            ExportFormat::Avif => heif::supported(heif::Kind::Avif),
        }
    }

    /// The formats this system can write, in menu order.
    pub fn available_all() -> Vec<ExportFormat> {
        Self::ALL.into_iter().filter(|f| f.available()).collect()
    }
}

/// Baseline JPEG, 4:2:0 like Android's encoder, quality 1..100.
pub fn encode_jpeg(img: &Rgba, quality: u8) -> Result<Vec<u8>, String> {
    check_jpeg_size(img.w, img.h)?;
    let mut out = Vec::new();
    let mut enc = jpeg_encoder::Encoder::new(&mut out, quality.clamp(1, 100));
    enc.set_sampling_factor(jpeg_encoder::SamplingFactor::F_2_2);
    enc.encode(&img.px, img.w as u16, img.h as u16, jpeg_encoder::ColorType::Rgba).map_err(|e| e.to_string())?;
    Ok(out)
}

/// Single-channel JPEG (Ultra HDR gain maps).
pub fn encode_jpeg_gray(px: &[u8], w: u32, h: u32, quality: u8) -> Result<Vec<u8>, String> {
    check_jpeg_size(w, h)?;
    let mut out = Vec::new();
    let enc = jpeg_encoder::Encoder::new(&mut out, quality.clamp(1, 100));
    enc.encode(px, w as u16, h as u16, jpeg_encoder::ColorType::Luma).map_err(|e| e.to_string())?;
    Ok(out)
}

fn check_jpeg_size(w: u32, h: u32) -> Result<(), String> {
    if w == 0 || h == 0 || w > 65535 || h > 65535 {
        return Err(format!("JPEG can't hold {w}x{h}"));
    }
    Ok(())
}

/// PNG: RGB when the picture is opaque, RGBA otherwise.
pub fn encode_png(img: &Rgba) -> Result<Vec<u8>, String> {
    let opaque = img.px.chunks_exact(4).all(|p| p[3] == 255);
    let mut out = Vec::new();
    {
        let mut enc = png::Encoder::new(&mut out, img.w, img.h);
        enc.set_color(if opaque { png::ColorType::Rgb } else { png::ColorType::Rgba });
        enc.set_depth(png::BitDepth::Eight);
        let mut w = enc.write_header().map_err(|e| e.to_string())?;
        if opaque {
            let rgb: Vec<u8> = img.px.chunks_exact(4).flat_map(|p| [p[0], p[1], p[2]]).collect();
            w.write_image_data(&rgb).map_err(|e| e.to_string())?;
        } else {
            w.write_image_data(&img.px).map_err(|e| e.to_string())?;
        }
        w.finish().map_err(|e| e.to_string())?;
    }
    Ok(out)
}

/// Encodes in `format` at `quality` (1..100; WebP at 100 is lossless, as Android's WEBP_LOSSLESS choice).
pub fn encode(img: &Rgba, format: ExportFormat, quality: u8) -> Result<Vec<u8>, String> {
    let q = quality.clamp(1, 100);
    match format {
        ExportFormat::Jpeg => encode_jpeg(img, q),
        ExportFormat::Png => encode_png(img),
        ExportFormat::WebP => webp::encode(img, q),
        ExportFormat::Heic => heif::encode(img, heif::Kind::Heic, q),
        ExportFormat::Avif => heif::encode(img, heif::Kind::Avif, q),
    }
}

/// Encodes and writes `path` (atomically).
pub fn write(img: &Rgba, format: ExportFormat, quality: u8, path: &Path) -> Result<(), String> {
    let data = encode(img, format, quality)?;
    crate::data::paths::write_atomic(path, &data).map_err(|e| e.to_string())
}

/// Exporter.saveJpeg: a plain JPEG (thumbnails, collages), default quality 85.
pub fn save_jpeg(img: &Rgba, path: &Path, quality: u8) -> Result<(), String> {
    write(img, ExportFormat::Jpeg, quality, path)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn gradient(w: u32, h: u32) -> Rgba {
        let mut img = Rgba::new(w, h);
        for y in 0..h {
            for x in 0..w {
                img.put(x, y, [(x * 255 / w) as u8, (y * 255 / h) as u8, 128, 255]);
            }
        }
        img
    }

    #[test]
    fn png_round_trip_exact() {
        let img = gradient(37, 21);
        let d = crate::media::decode::decode_bytes(&encode_png(&img).unwrap(), 1000).unwrap();
        assert_eq!((d.w, d.h), (37, 21));
        assert_eq!(d.px, img.px);
        // With alpha.
        let mut a = img.clone();
        a.put(3, 3, [1, 2, 3, 40]);
        let d = crate::media::decode::decode_bytes(&encode_png(&a).unwrap(), 1000).unwrap();
        assert_eq!(d.px, a.px);
    }

    #[test]
    fn jpeg_round_trip_close() {
        let img = gradient(64, 48);
        let d = crate::media::decode::decode_bytes(&encode_jpeg(&img, 95).unwrap(), 1000).unwrap();
        assert_eq!((d.w, d.h), (64, 48));
        let err: f64 = img.px.iter().zip(&d.px).map(|(a, b)| (*a as f64 - *b as f64).abs()).sum::<f64>() / img.px.len() as f64;
        assert!(err < 3.0, "mean error {err}");
    }

    #[test]
    fn formats_meta() {
        assert_eq!(ExportFormat::Heic.ext(), "heic");
        assert_eq!(ExportFormat::from_key("WEBP"), Some(ExportFormat::WebP));
        assert!(ExportFormat::Jpeg.available() && ExportFormat::Png.available());
    }

    #[test]
    fn heif_and_avif_when_available() {
        let img = gradient(70, 40);
        for (f, fmt) in [(ExportFormat::Heic, crate::media::decode::Format::Heif), (ExportFormat::Avif, crate::media::decode::Format::Avif)] {
            if !f.available() {
                eprintln!("{} encoder not available: skipped", f.label());
                continue;
            }
            let data = encode(&img, f, 90).unwrap();
            let p = crate::media::decode::probe_bytes(&data).unwrap();
            assert_eq!((p.format, p.width, p.height), (fmt, 70, 40));
            // No metadata goes in.
            assert!(crate::media::exif::find_tiff(&data).is_none());
            match crate::media::decode::decode_bytes(&data, 1000) {
                Ok(d) => assert_eq!((d.w, d.h), (70, 40)),
                Err(e) => eprintln!("{} via GTK not decodable here: {e}", f.label()),
            }
        }
    }
}
