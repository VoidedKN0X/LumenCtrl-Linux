// SPDX-License-Identifier: GPL-3.0-only
//! Renders a finished photo (render/Exporter.kt): the source with its removed objects filled in,
//! through the develop shader off-screen at full size, the text and drawing layers on top, then
//! (for files) the watermark, the encoder, Ultra HDR and the metadata policy. Thumbnails, batch
//! exports, slideshows and collages use the same path, so what you see is what you get.

use std::path::{Path, PathBuf};

use crate::data::settings::{ExportOptions, MetadataMode as SetMeta};
use crate::img::Rgba;
use crate::media::encode::ExportFormat;
use crate::media::exif::MetadataMode;
use crate::model::params::{EditParams, Param};
use crate::render::geometry;
use crate::render::offscreen;
use crate::render::program::{DrawOptions, SourceGain, upload_mask_texture, upload_texture};

/// Full resolution means up to 6000 px on the long edge (Exporter.FULL_RES).
pub const FULL_RES: u32 = 6000;

/// What one photo needs besides its edit: the AI mask atlas (for AI masks) and the denoised base.
#[derive(Default, Clone)]
pub struct Extras {
    pub ai_atlas: Option<Rgba>,
    /// The `<id>.denoise.jpg` file, used when the edit's AI Denoise amount is above 0.
    pub denoised_file: Option<PathBuf>,
}

/// The rendered SDR picture and, when asked for and the edit has HDR on, its gain map
/// (red = log2 boost / HDR limit, half size).
pub struct Rendered {
    pub image: Rgba,
    pub gain: Option<Rgba>,
}

/// Renders `source` (already upright, removals applied) with `params`. `max_out` caps the long edge.
pub fn render(source: Rgba, params: &EditParams, max_out: Option<u32>, extras: &Extras, gain: Option<SourceGain>, with_gainmap: bool, denoised: Option<Rgba>) -> Result<Rendered, String> {
    let p = params.clone();
    let atlas = extras.ai_atlas.clone();
    let want_gain = with_gainmap && p.get(Param::HdrOn) >= 0.5;
    let mut out = offscreen::run(move |g| -> Result<Rendered, String> {
        let src = if source.long_edge() > g.max_texture { source.fit(g.max_texture) } else { source };
        let (w, h) = geometry::output_size(&p, src.w, src.h, max_out.unwrap_or(u32::MAX).min(g.max_texture));
        let tex = upload_texture(&g.gl, &src);
        let ai = atlas.as_ref().map(|a| upload_mask_texture(&g.gl, a));
        let gt = gain.as_ref().map(|s| (upload_mask_texture(&g.gl, &s.contents.to_rgba()), s));
        let dn = denoised.as_ref().filter(|_| p.get(Param::AiDenoise) > 0.0).map(|d| upload_texture(&g.gl, d));
        let draw = |g: &mut offscreen::Gpu, mode: i32| {
            let o = DrawOptions { flip_y: true, out_mode: mode, ..Default::default() };
            g.program.draw(&g.gl, tex, w, h, &p, &o, ai.map(|t| t.id), gt.as_ref().map(|(t, s)| (*t, *s)), dn);
        };
        let px = offscreen::render_to_pixels(g, w, h, |g| draw(g, 0));
        let gpx = if want_gain { Some(offscreen::render_to_pixels(g, w, h, |g| draw(g, 1))) } else { None };
        tex.delete(&g.gl);
        for t in [ai, dn, gt.map(|x| x.0)].into_iter().flatten() {
            t.delete(&g.gl);
        }
        let image = Rgba { w, h, px: px? };
        // Gain maps are smooth; half resolution keeps files small.
        let gain = match gpx {
            Some(r) => Some(Rgba { w, h, px: r? }.resized((w / 2).max(1), (h / 2).max(1))),
            None => None,
        };
        Ok(Rendered { image, gain })
    })??;
    // Text and drawing layers go on top of the finished picture.
    if !params.layers.is_empty() {
        crate::media::overlay_paint::paint(&mut out.image, &params.layers)?;
    }
    Ok(out)
}

/// The source picture of a library photo at up to `max_dim`, upright, with removed objects filled in.
pub fn load_source(original: &Path, params: &EditParams, max_dim: u32) -> Result<Rgba, String> {
    let src = crate::media::decode::decode(original, max_dim)?;
    Ok(crate::edit::removals::apply_owned(src, original, &params.removals))
}

/// The photo's AI-denoised base at up to `max_dim`, when the edit uses it and it exists. Removed
/// objects are filled in here too, or blending in the denoised picture would bring them back.
pub fn load_denoised(original: &Path, params: &EditParams, extras: &Extras, max_dim: u32) -> Option<Rgba> {
    if params.get(Param::AiDenoise) <= 0.0 {
        return None;
    }
    let f = extras.denoised_file.as_ref().filter(|f| f.exists())?;
    let d = crate::media::decode::decode(f, max_dim).ok()?;
    Some(crate::edit::removals::apply_owned(d, original, &params.removals))
}

/// A finished picture of a library photo at up to `max_dim` (thumbnails, slideshow, collage, sharing).
pub fn render_photo(original: &Path, params: &EditParams, max_dim: u32, extras: &Extras) -> Result<Rgba, String> {
    // Decode a little larger than needed when cropping, so the crop keeps its sharpness.
    let crop = params.crop.w().min(params.crop.h()).max(0.1);
    let decode_dim = ((max_dim as f32 / crop) as u32).min(FULL_RES);
    let src = load_source(original, params, decode_dim)?;
    let dn = load_denoised(original, params, extras, src.long_edge());
    let gain = crate::media::ultrahdr::read_source_gain(original);
    Ok(render(src, params, Some(max_dim), extras, gain, false, dn)?.image)
}

fn media_format(o: &ExportOptions) -> ExportFormat {
    ExportFormat::from_key(o.format.as_str()).unwrap_or(ExportFormat::Jpeg)
}

fn media_meta(m: SetMeta) -> MetadataMode {
    match m {
        SetMeta::All => MetadataMode::All,
        SetMeta::None => MetadataMode::None,
        SetMeta::NoLocation => MetadataMode::NoLocation,
    }
}

/// Renders, encodes and applies the metadata policy. Returns the finished file in `out_dir`.
pub fn render_to_file(original: &Path, params: &EditParams, options: &ExportOptions, out_dir: &Path, base_name: &str, extras: &Extras) -> Result<PathBuf, String> {
    let max = options.max_dim.map(|m| (m.max(1) as u32).min(FULL_RES)).unwrap_or(FULL_RES);
    let src = load_source(original, params, max)?;
    let format = media_format(options);
    let ultra_hdr = options.hdr && format == ExportFormat::Jpeg;
    let dn = load_denoised(original, params, extras, src.long_edge());
    let gain = crate::media::ultrahdr::read_source_gain(original);
    let mut r = render(src, params, options.max_dim.map(|m| m.max(1) as u32), extras, gain, ultra_hdr, dn)?;
    if let Some(wm) = options.watermark.as_deref().filter(|w| !w.trim().is_empty()) {
        crate::media::overlay_paint::draw_watermark(&mut r.image, wm)?;
    }
    std::fs::create_dir_all(out_dir).map_err(|e| e.to_string())?;
    let file = unique(out_dir, base_name, format.ext());
    let q = options.quality.clamp(1, 100) as u8;
    match &r.gain {
        Some(g) if ultra_hdr => crate::media::ultrahdr::write(&r.image, g, params.get(Param::HdrLimit), q, &file)?,
        _ => crate::media::encode::write(&r.image, format, q, &file)?,
    }
    if !format.heif() {
        crate::media::exif::apply_metadata(original, &file, media_meta(options.metadata), options.embed_edit_record.then_some(params));
    }
    Ok(file)
}

/// `dir/name.ext`, or `name_2.ext`, … when that exists (a gallery folder keeps every export).
pub fn unique(dir: &Path, name: &str, ext: &str) -> PathBuf {
    let first = dir.join(format!("{name}.{ext}"));
    if !first.exists() {
        return first;
    }
    (2..).map(|i| dir.join(format!("{name}_{i}.{ext}"))).find(|p| !p.exists()).unwrap()
}

/// yyyyMMdd_HHmmss in local time, for export file names (LumenViewModel.stamp).
pub fn stamp() -> String {
    gtk::glib::DateTime::now_local().ok().and_then(|d| d.format("%Y%m%d_%H%M%S").ok()).map(|s| s.to_string()).unwrap_or_default()
}
