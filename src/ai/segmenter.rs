// SPDX-License-Identifier: GPL-3.0-only
//! Offline AI masks (port of edit/Segmenter.kt, AiAtlas and the AI mask storage of
//! data/Catalog.kt). Two bundled TFLite models run on the CPU:
//!  - deeplab_v3 (PASCAL VOC, 21 classes) for Subject / Background / Sky support
//!  - selfie_multiclass (background, hair, body skin, face skin, clothes, other) for people parts
//!
//! Both expect RGB scaled to [-1, 1] (mean 127.5, std 127.5, from the model metadata). The
//! coarse model output is upsampled and refined with a guided filter so edges follow the photo.
//! Sky uses Lumen's own detector (no model has a sky class). Nothing here touches the network.

use std::collections::HashMap;
use std::path::PathBuf;

use super::tflite::Interpreter;
use crate::img::{Gray, Rgba};
use crate::model::params::{AiKind, LocalMask, MaskType};

/// PASCAL VOC classes treated as a primary subject: animals, people, vehicles.
const PRIMARY: [usize; 14] = [1, 2, 3, 4, 6, 7, 8, 10, 12, 13, 14, 15, 17, 19];

const DEEPLAB: &str = "deeplab_v3.tflite";
const SELFIE: &str = "selfie_multiclass.tflite";
/// Long edge of stored masks (source space).
pub const MASK_SIZE: u32 = 1024;
/// At most this many AI masks per edit (one per atlas channel).
pub const MAX_AI: usize = 3;

#[derive(Debug)]
pub enum SegmentError {
    /// The model found nothing of this kind (coverage below 0.2 %).
    NothingFound(AiKind),
    Failed(String),
}

impl std::fmt::Display for SegmentError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SegmentError::NothingFound(kind) => {
                // inSentence(): German keeps nouns capitalised.
                let label = crate::i18n::t(kind.label());
                let label = if crate::i18n::lang() == "de" { label.to_string() } else { label.to_lowercase() };
                write!(f, "{}", crate::i18n::f("No {x} found in this photo", &[("x", &label)]))
            }
            SegmentError::Failed(e) => write!(f, "{}", crate::i18n::f("AI mask failed: {x}", &[("x", e)])),
        }
    }
}

impl std::error::Error for SegmentError {}

/// Per-class probabilities at model resolution, [h][w][classes] flattened. The photo was
/// letterboxed into the model input; (cx, cy, cw, ch) is where it sits in this grid.
struct Probs {
    w: usize,
    h: usize,
    classes: usize,
    p: Vec<f32>,
    cx: f32,
    cy: f32,
    cw: f32,
    ch: f32,
}

impl Probs {
    fn argmax(&self, x: usize, y: usize) -> usize {
        let b = (y * self.w + x) * self.classes;
        let mut best = 0;
        for k in 1..self.classes {
            if self.p[b + k] > self.p[b + best] {
                best = k;
            }
        }
        best
    }
}

/// Letterboxes the photo into the model input (mid-gray padding, 0 after normalisation), runs
/// the model and returns per-class probabilities.
fn infer(name: &str, bmp: &Rgba) -> Result<Probs, String> {
    let mut ph = super::Phases::new();
    let model = super::model(name)?;
    ph.mark("load model");
    let in_shape = model.input_shape(0).to_vec(); // [1, H, W, 3]
    let (ih, iw) = (in_shape[1], in_shape[2]);
    let s = (iw as f32 / bmp.w as f32).min(ih as f32 / bmp.h as f32);
    let cw = ((bmp.w as f32 * s).round() as usize).clamp(1, iw);
    let chh = ((bmp.h as f32 * s).round() as usize).clamp(1, ih);
    let (ox, oy) = ((iw - cw) / 2, (ih - chh) / 2);
    let scaled = bmp.resized(cw as u32, chh as u32);
    let (mean, std) = (127.5f32, 127.5f32);
    let gray = (128.0 - mean) / std;
    let mut input = vec![gray; iw * ih * 3];
    for y in 0..chh {
        for x in 0..cw {
            let p = scaled.get(x as u32, y as u32);
            let o = ((oy + y) * iw + ox + x) * 3;
            for c in 0..3 {
                input[o + c] = (p[c] as f32 - mean) / std;
            }
        }
    }
    ph.mark("letterbox");
    let mut itp = Interpreter::new(model);
    let (out_shape, mut raw) = itp.run(&input)?;
    ph.mark("model");
    if out_shape.len() != 4 {
        return Err("unexpected model output".into());
    }
    let (oh, ow, oc) = (out_shape[1], out_shape[2], out_shape[3]);
    // Some models emit probabilities, some logits: softmax unless rows already sum to ~1.
    let sum0: f32 = raw[..oc].iter().sum();
    let non_neg = raw[..oc].iter().all(|&v| v >= 0.0);
    if !(non_neg && (0.98..=1.02).contains(&sum0)) {
        for px in raw.chunks_exact_mut(oc) {
            let m = px.iter().copied().fold(f32::NEG_INFINITY, f32::max);
            let mut s = 0.0;
            for v in px.iter_mut() {
                *v = (*v - m).exp();
                s += *v;
            }
            px.iter_mut().for_each(|v| *v /= s);
        }
    }
    ph.mark("softmax");
    ph.report(&format!("infer {name}"));
    let kx = ow as f32 / iw as f32;
    let ky = oh as f32 / ih as f32;
    Ok(Probs { w: ow, h: oh, classes: oc, p: raw, cx: ox as f32 * kx, cy: oy as f32 * ky, cw: cw as f32 * kx, ch: chh as f32 * ky })
}

/// Produces a refined mask (0..255) at [MASK_SIZE] long edge (never upscaled), aligned with
/// `bmp` (source space). Blocking; run it on a worker thread.
pub fn segment(bmp: &Rgba, kind: AiKind) -> Result<Gray, SegmentError> {
    let mut ph = super::Phases::new();
    let s = MASK_SIZE as f32 / bmp.w.max(bmp.h) as f32;
    let mw = ((bmp.w as f32 * s.min(1.0)).round() as usize).max(1);
    let mh = ((bmp.h as f32 * s.min(1.0)).round() as usize).max(1);
    let guide_bmp = bmp.resized(mw as u32, mh as u32);
    let gpx: Vec<[u8; 4]> = guide_bmp.px.chunks_exact(4).map(|c| [c[0], c[1], c[2], c[3]]).collect();
    let guide: Vec<f32> = gpx.iter().map(|c| (c[0] as f32 * 0.299 + c[1] as f32 * 0.587 + c[2] as f32 * 0.114) / 255.0).collect();
    ph.mark("guide");

    // Selections use each pixel's winning class (crisp, like Lightroom's Select Subject); the
    // guided filter then turns the blocky model grid into soft, photo-aligned edges.
    let hit = |b: bool| if b { 1f32 } else { 0f32 };
    let fail = |e: String| SegmentError::Failed(e);
    let selfie = |class: Option<usize>| -> Result<Vec<f32>, SegmentError> {
        let pr = infer(SELFIE, bmp).map_err(fail)?;
        Ok(sample_up(&pr, mw, mh, |x, y| {
            let c = pr.argmax(x, y);
            hit(match class {
                Some(k) => c == k,
                None => c != 0,
            })
        }))
    };
    let coarse: Vec<f32> = match kind {
        AiKind::Subject | AiKind::Background => {
            let pr = infer(DEEPLAB, bmp).map_err(fail)?;
            // Prefer living things and vehicles when present; furniture/screens only as a fallback.
            let mut primary = 0;
            for y in 0..pr.h {
                for x in 0..pr.w {
                    if PRIMARY.contains(&pr.argmax(x, y)) {
                        primary += 1;
                    }
                }
            }
            let use_primary = primary > pr.w * pr.h / 200;
            let m = sample_up(&pr, mw, mh, |x, y| {
                let c = pr.argmax(x, y);
                hit(if use_primary { PRIMARY.contains(&c) } else { c != 0 })
            });
            if kind == AiKind::Background { m.iter().map(|v| 1.0 - v).collect() } else { m }
        }
        AiKind::People => selfie(None)?,
        AiKind::Hair => selfie(Some(1))?,
        AiKind::Body => selfie(Some(2))?,
        AiKind::Face => selfie(Some(3))?,
        AiKind::Clothes => selfie(Some(4))?,
        AiKind::Sky => {
            let objects = infer(DEEPLAB, bmp).map_err(fail)?;
            let not_object = sample_up(&objects, mw, mh, |x, y| hit(objects.argmax(x, y) == 0));
            let sky = sky_likelihood(&gpx, mw, mh);
            sky.iter().zip(&not_object).map(|(a, b)| a * b).collect()
        }
    };
    ph.mark("model + coarse mask");
    let coverage = coarse.iter().map(|&v| v as f64).sum::<f64>() / coarse.len().max(1) as f64;
    if kind != AiKind::Background && coverage < 0.002 {
        return Err(SegmentError::NothingFound(kind));
    }
    let refined = guided_filter(&guide, &coarse, mw, mh, 4.max(mw / 128), 1e-3);
    ph.mark("guided filter");
    ph.report(&format!("segment {kind:?} {}x{} -> {mw}x{mh}", bmp.w, bmp.h));
    let px = refined.iter().map(|v| (v.clamp(0.0, 1.0) * 255.0).round() as u8).collect();
    Ok(Gray { w: mw as u32, h: mh as u32, px })
}

/// Bilinear upsample of a per-cell value from the model grid to mask size.
fn sample_up(pr: &Probs, w: usize, h: usize, f: impl Fn(usize, usize) -> f32) -> Vec<f32> {
    let grid: Vec<f32> = (0..pr.w * pr.h).map(|i| f(i % pr.w, i / pr.w)).collect();
    let mut out = vec![0f32; w * h];
    for y in 0..h {
        let gy = (pr.cy + (y as f32 + 0.5) / h as f32 * pr.ch - 0.5).clamp(0.0, pr.h as f32 - 1.0);
        let y0 = gy as usize;
        let y1 = (y0 + 1).min(pr.h - 1);
        let ty = gy - y0 as f32;
        for x in 0..w {
            let gx = (pr.cx + (x as f32 + 0.5) / w as f32 * pr.cw - 0.5).clamp(0.0, pr.w as f32 - 1.0);
            let x0 = gx as usize;
            let x1 = (x0 + 1).min(pr.w - 1);
            let tx = gx - x0 as f32;
            let a = grid[y0 * pr.w + x0] * (1.0 - tx) + grid[y0 * pr.w + x1] * tx;
            let b = grid[y1 * pr.w + x0] * (1.0 - tx) + grid[y1 * pr.w + x1] * tx;
            out[y * w + x] = a * (1.0 - ty) + b * ty;
        }
    }
    out
}

/// Lumen's sky detector: smooth, bright-or-blue pixels connected to the top edge, grown by
/// flood fill, then softened. No model involved.
fn sky_likelihood(px: &[[u8; 4]], w: usize, h: usize) -> Vec<f32> {
    let n = w * h;
    let mut lum = vec![0f32; n];
    let mut blue = vec![0f32; n];
    for i in 0..n {
        let c = px[i];
        let (r, g, b) = (c[0] as f32 / 255.0, c[1] as f32 / 255.0, c[2] as f32 / 255.0);
        lum[i] = 0.299 * r + 0.587 * g + 0.114 * b;
        blue[i] = b - r.max(g * 0.9);
    }
    let mut grad = vec![0f32; n];
    for y in 1..h.saturating_sub(1) {
        for x in 1..w.saturating_sub(1) {
            let i = y * w + x;
            let gx = lum[i + 1] - lum[i - 1];
            let gy = lum[i + w] - lum[i - w];
            grad[i] = (gx * gx + gy * gy).sqrt();
        }
    }
    let smooth_grad = box_blur(&grad, w, h, 2.max(w / 200));
    let cand: Vec<bool> = (0..n)
        .map(|i| {
            let y = i / w;
            let pos = 1.0 - y as f32 / h as f32;
            smooth_grad[i] < 0.035 && (lum[i] > 0.45 || blue[i] > 0.05) && pos > 0.15
        })
        .collect();
    // Flood from the top row through candidate pixels.
    let mut sky = vec![false; n];
    let mut stack: Vec<usize> = vec![];
    for x in 0..w {
        if cand[x] {
            sky[x] = true;
            stack.push(x);
        }
    }
    while let Some(i) = stack.pop() {
        let (x, y) = (i % w, i / w);
        let mut visit = |nb: usize| {
            if !sky[nb] && cand[nb] {
                sky[nb] = true;
                stack.push(nb);
            }
        };
        if x > 0 {
            visit(i - 1);
        }
        if x < w - 1 {
            visit(i + 1);
        }
        if y > 0 {
            visit(i - w);
        }
        if y < h - 1 {
            visit(i + w);
        }
    }
    // Reject warm-tinted regions: a lamp-lit wall or ceiling is smooth and bright too, but sky
    // (blue or overcast) is neutral-to-cool.
    let (mut cnt, mut blue_sum, mut warm_sum) = (0usize, 0f64, 0f64);
    for i in 0..n {
        if sky[i] {
            cnt += 1;
            let c = px[i];
            blue_sum += blue[i] as f64;
            warm_sum += (c[0] as f32 / 255.0 - c[2] as f32 / 255.0) as f64;
        }
    }
    if cnt == 0 || (warm_sum / cnt as f64 > 0.06 && blue_sum / (cnt as f64) < 0.0) {
        return vec![0f32; n];
    }
    let m: Vec<f32> = sky.iter().map(|&s| if s { 1.0 } else { 0.0 }).collect();
    box_blur(&m, w, h, 2.max(w / 160))
}

/// Mean over a (2r+1)^2 window clipped to the image, via a summed-area table.
fn box_blur(src: &[f32], w: usize, h: usize, r: usize) -> Vec<f32> {
    let mut integral = vec![0f64; (w + 1) * (h + 1)];
    for y in 0..h {
        let mut row = 0f64;
        for x in 0..w {
            row += src[y * w + x] as f64;
            integral[(y + 1) * (w + 1) + x + 1] = integral[y * (w + 1) + x + 1] + row;
        }
    }
    let mut out = vec![0f32; w * h];
    for y in 0..h {
        let y0 = y.saturating_sub(r);
        let y1 = h.min(y + r + 1);
        for x in 0..w {
            let x0 = x.saturating_sub(r);
            let x1 = w.min(x + r + 1);
            let s = integral[y1 * (w + 1) + x1] - integral[y0 * (w + 1) + x1] - integral[y1 * (w + 1) + x0] + integral[y0 * (w + 1) + x0];
            out[y * w + x] = (s / ((x1 - x0) * (y1 - y0)) as f64) as f32;
        }
    }
    out
}

/// He et al. guided filter: transfers edges from `guide` into the coarse mask `p`.
fn guided_filter(guide: &[f32], p: &[f32], w: usize, h: usize, radius: usize, eps: f32) -> Vec<f32> {
    let mean_i = box_blur(guide, w, h, radius);
    let mean_p = box_blur(p, w, h, radius);
    let ii: Vec<f32> = guide.iter().map(|g| g * g).collect();
    let ip: Vec<f32> = guide.iter().zip(p).map(|(g, q)| g * q).collect();
    let corr_i = box_blur(&ii, w, h, radius);
    let corr_ip = box_blur(&ip, w, h, radius);
    let n = guide.len();
    let mut a = vec![0f32; n];
    let mut b = vec![0f32; n];
    for i in 0..n {
        let var_i = corr_i[i] - mean_i[i] * mean_i[i];
        let cov_ip = corr_ip[i] - mean_i[i] * mean_p[i];
        a[i] = cov_ip / (var_i + eps);
        b[i] = mean_p[i] - a[i] * mean_i[i];
    }
    let mean_a = box_blur(&a, w, h, radius);
    let mean_b = box_blur(&b, w, h, radius);
    (0..n).map(|i| mean_a[i] * guide[i] + mean_b[i]).collect()
}

// ---- AI atlas (AiAtlas.build) ----

/// Packs up to three AI masks into one RGB texture (R, G, B channels) for the shader's u_ai,
/// in the order AI masks appear in the edit. Alpha stays opaque. None when the edit has no AI
/// mask with a stored image. Masks of another size are scaled to the first one's.
pub fn build_atlas(masks: &[LocalMask], maps: &HashMap<String, Gray>) -> Option<Rgba> {
    let ai: Vec<&LocalMask> = masks.iter().filter(|m| m.kind == MaskType::Ai).take(MAX_AI).collect();
    let first = ai.iter().find_map(|m| maps.get(&m.id))?;
    let (w, h) = (first.w, first.h);
    let mut out = Rgba::filled(w, h, [0, 0, 0, 255]);
    for (ch, m) in ai.iter().enumerate() {
        let Some(g) = maps.get(&m.id) else { continue };
        let scaled;
        let g = if g.w != w || g.h != h {
            scaled = g.resized(w, h);
            &scaled
        } else {
            g
        };
        for (i, &v) in g.px.iter().enumerate() {
            out.px[i * 4 + ch] = v;
        }
    }
    Some(out)
}

// ---- Reading the masks stored beside the photo: <id>.ai-<maskId>.png, source-aligned grayscale
// (data::catalog writes and prunes them) ----

/// (mask id, path) of every stored AI mask of a photo.
pub fn ai_files(photo_id: &str) -> Vec<(String, PathBuf)> {
    let prefix = format!("{photo_id}.ai-");
    let Ok(rd) = std::fs::read_dir(crate::data::paths::library_dir()) else { return vec![] };
    rd.flatten()
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            let id = name.strip_prefix(&prefix)?.strip_suffix(".png")?.to_string();
            Some((id, e.path()))
        })
        .collect()
}

#[cfg(test)]
fn encode_png(mask: &Gray) -> std::io::Result<Vec<u8>> {
    let mut buf = vec![];
    {
        let mut enc = png::Encoder::new(&mut buf, mask.w, mask.h);
        enc.set_color(png::ColorType::Grayscale);
        enc.set_depth(png::BitDepth::Eight);
        let mut wr = enc.write_header().map_err(std::io::Error::other)?;
        wr.write_image_data(&mask.px).map_err(std::io::Error::other)?;
    }
    Ok(buf)
}

/// Reads a mask PNG of any colour type (Android stores RGBA); the red channel is the mask.
pub fn decode_png(bytes: &[u8]) -> Option<Gray> {
    let mut dec = png::Decoder::new(std::io::Cursor::new(bytes));
    dec.set_transformations(png::Transformations::normalize_to_color8());
    let mut reader = dec.read_info().ok()?;
    let mut buf = vec![0u8; reader.output_buffer_size()?];
    let info = reader.next_frame(&mut buf).ok()?;
    let n = info.color_type.samples();
    let (w, h) = (info.width, info.height);
    let px: Vec<u8> = buf[..info.buffer_size()].chunks_exact(n).take(w as usize * h as usize).map(|c| c[0]).collect();
    if px.len() != w as usize * h as usize {
        return None;
    }
    Some(Gray { w, h, px })
}

/// Every stored AI mask of a photo, by mask id.
pub fn load_ai_masks(photo_id: &str) -> HashMap<String, Gray> {
    ai_files(photo_id).into_iter().filter_map(|(id, p)| Some((id, decode_png(&std::fs::read(p).ok()?)?))).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mask(id: &str) -> LocalMask {
        LocalMask {
            id: id.into(),
            kind: MaskType::Ai,
            x1: 0.0,
            y1: 0.0,
            x2: 0.0,
            y2: 0.0,
            feather: 0.3,
            invert: false,
            adj: Default::default(),
            ai: Some(AiKind::Subject),
        }
    }

    #[test]
    fn atlas_packs_channels_in_order() {
        let mut maps = HashMap::new();
        maps.insert("a".to_string(), Gray { w: 2, h: 1, px: vec![10, 20] });
        maps.insert("b".to_string(), Gray { w: 2, h: 1, px: vec![30, 40] });
        maps.insert("c".to_string(), Gray { w: 4, h: 2, px: vec![200; 8] });
        let masks = vec![mask("a"), mask("b"), mask("c"), mask("d")];
        let at = build_atlas(&masks, &maps).unwrap();
        assert_eq!((at.w, at.h), (2, 1));
        assert_eq!(at.get(0, 0), [10, 30, 200, 255]);
        assert_eq!(at.get(1, 0), [20, 40, 200, 255]);
        assert!(build_atlas(&[], &maps).is_none());
    }

    #[test]
    fn png_round_trip() {
        let g = Gray { w: 3, h: 2, px: vec![0, 1, 2, 250, 128, 255] };
        let back = decode_png(&encode_png(&g).unwrap()).unwrap();
        assert_eq!((back.w, back.h, back.px), (3, 2, g.px));
    }

    #[test]
    fn guided_filter_keeps_flat_and_follows_edges() {
        let (w, h) = (40, 20);
        // Guide: dark left half, bright right half. Coarse mask: a blurry step a few px off.
        let guide: Vec<f32> = (0..w * h).map(|i| if i % w < 20 { 0.1 } else { 0.9 }).collect();
        let p: Vec<f32> = (0..w * h).map(|i| ((i % w) as f32 - 16.0).clamp(0.0, 8.0) / 8.0).collect();
        let r = guided_filter(&guide, &p, w, h, 4, 1e-3);
        // Snaps to the guide's edge: low just left of x=20, high just right.
        assert!(r[10 * w + 18] < 0.35, "{}", r[10 * w + 18]);
        assert!(r[10 * w + 21] > 0.65, "{}", r[10 * w + 21]);
        assert!((r[10 * w + 2]).abs() < 0.05 && (r[10 * w + 37] - 1.0).abs() < 0.05);
    }

    #[test]
    fn sky_detector_finds_blue_top() {
        let (w, h) = (64, 48);
        let px: Vec<[u8; 4]> = (0..w * h).map(|i| if i / w < 20 { [90, 150, 230, 255] } else { [60, 90, 40, 255] }).collect();
        let s = sky_likelihood(&px, w, h);
        assert!(s[5 * w + 30] > 0.9);
        assert!(s[40 * w + 30] < 0.05);
        // Warm, smooth ceiling is rejected.
        let warm: Vec<[u8; 4]> = (0..w * h).map(|_| [240, 200, 150, 255]).collect();
        assert!(sky_likelihood(&warm, w, h).iter().all(|&v| v == 0.0));
    }

    /// Runs both models through segment() on a synthetic photo: a blue sky over a "ground",
    /// with a skin-coloured blob. Checks sizes and that Sky and Background behave.
    #[test]
    #[ignore = "runs deeplab and selfie models (a few seconds in debug); cargo test -- --ignored"]
    fn segmentation_smoke() {
        let (w, h) = (320u32, 240u32);
        let mut img = Rgba::new(w, h);
        for y in 0..h {
            for x in 0..w {
                let c = if y < 100 {
                    [100, 160, 235, 255]
                } else if ((x as i32 - 160).pow(2) + (y as i32 - 170).pow(2)) < 50 * 50 {
                    [224, 172, 140, 255]
                } else {
                    [70, 100, 50, 255]
                };
                img.put(x, y, c);
            }
        }
        let sky = segment(&img, AiKind::Sky).expect("sky");
        assert_eq!((sky.w, sky.h), (w, h));
        assert!(sky.get(160, 30) > 200, "sky {}", sky.get(160, 30));
        assert!(sky.get(20, 220) < 40);
        let bg = segment(&img, AiKind::Background).expect("background");
        assert_eq!((bg.w, bg.h), (w, h));
        for kind in [AiKind::People, AiKind::Face, AiKind::Subject] {
            match segment(&img, kind) {
                Ok(m) => assert_eq!((m.w, m.h), (w, h)),
                Err(SegmentError::NothingFound(k)) => assert_eq!(k, kind),
                Err(e) => panic!("{e}"),
            }
        }
        // Mask size is capped at MASK_SIZE.
        let big = Rgba::filled(2048, 1024, [100, 160, 235, 255]);
        let m = segment(&big, AiKind::Background).expect("bg");
        assert_eq!((m.w, m.h), (1024, 512));
    }

    /// Manual check on a real photo: LUMEN_AI_SAMPLE=<jpeg> LUMEN_AI_OUT=<dir> cargo test
    /// --release sample_photo -- --ignored --nocapture writes every mask kind as PNG.
    #[test]
    #[ignore = "needs LUMEN_AI_SAMPLE and LUMEN_AI_OUT"]
    fn sample_photo() {
        let (Ok(src), Ok(out)) = (std::env::var("LUMEN_AI_SAMPLE"), std::env::var("LUMEN_AI_OUT")) else { return };
        use zune_jpeg::zune_core::{colorspace::ColorSpace, options::DecoderOptions};
        let bytes = std::fs::read(src).unwrap();
        let mut dec = zune_jpeg::JpegDecoder::new_with_options(&bytes[..], DecoderOptions::default().jpeg_set_out_colorspace(ColorSpace::RGBA));
        let px = dec.decode().unwrap();
        let (w, h) = dec.dimensions().unwrap();
        let img = Rgba { w: w as u32, h: h as u32, px }.fit(2048);
        for kind in AiKind::ALL {
            let t = std::time::Instant::now();
            match segment(&img, kind) {
                Ok(m) => {
                    eprintln!("{kind:?}: {} ms", t.elapsed().as_millis());
                    std::fs::write(format!("{out}/{}.png", kind.name()), encode_png(&m).unwrap()).unwrap();
                }
                Err(e) => eprintln!("{kind:?}: {e}"),
            }
        }
    }

    /// Timing of every mask kind on a synthetic 2048x1536 picture:
    /// LUMEN_AI_PROFILE=1 cargo test --release bench_segment -- --ignored --nocapture
    #[test]
    #[ignore = "benchmark"]
    fn bench_segment() {
        let (w, h) = (2048u32, 1536u32);
        let mut img = Rgba::new(w, h);
        for y in 0..h {
            for x in 0..w {
                let c = if y < h / 3 {
                    [100, 160, 235, 255]
                } else if ((x as i32 - 1024).pow(2) + (y as i32 - 1000).pow(2)) < 300 * 300 {
                    [224, 172, 140, 255]
                } else {
                    [70, 100, 50, 255]
                };
                img.put(x, y, c);
            }
        }
        for kind in AiKind::ALL {
            let t = std::time::Instant::now();
            let r = segment(&img, kind);
            eprintln!("bench: segment {kind:?}: {:.0} ms ({})", t.elapsed().as_secs_f64() * 1000.0, if r.is_ok() { "mask" } else { "nothing found" });
        }
    }
}
