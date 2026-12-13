// SPDX-License-Identifier: GPL-3.0-only
//! Offline AI denoise (port of edit/Denoiser.kt; Lumen's version of Lightroom's AI Denoise).
//! Runs Raspberry Pi's BSD-2-Clause NAFNet / U-Net models (github.com/raspberrypi/AI_denoise)
//! on the CPU. Same contract as their reference code: RGB in [0,1], square patches, 16 px
//! overlap, reflection padding, linear blending in overlaps. Rows are finished band by band, so
//! memory stays at a few patch rows, not a full float image.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use super::tflite::Interpreter;
use crate::img::Rgba;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Model {
    Quality,
    Fast,
}

impl Model {
    pub fn asset(self) -> &'static str {
        match self {
            Model::Quality => "nafnet_rgb_large.tflite",
            Model::Fast => "unet_rgb_fast.tflite",
        }
    }
    pub fn label(self) -> &'static str {
        match self {
            Model::Quality => crate::i18n::t("Quality"),
            Model::Fast => crate::i18n::t("Fast"),
        }
    }
}

#[derive(Debug)]
pub enum DenoiseError {
    Cancelled,
    Failed(String),
}

impl std::fmt::Display for DenoiseError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            DenoiseError::Cancelled => write!(f, "Cancelled"),
            DenoiseError::Failed(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for DenoiseError {}

const OVERLAP: usize = 16;
const BLOCK: usize = 8;
/// Long-edge cap for the denoised base (keeps time and memory reasonable).
pub const MAX_EDGE: u32 = 4096;

/// numpy 'reflect' padding index (edge pixel not repeated).
fn reflect(i: i64, n: usize) -> usize {
    if n == 1 {
        return 0;
    }
    let n = n as i64;
    let mut k = i;
    while k < 0 || k >= n {
        k = if k < 0 { -k } else { 2 * n - 2 - k };
    }
    k as usize
}

/// Denoises `src` (the caller caps it at [MAX_EDGE] and applies object removals first).
/// `on_progress` gets 0..1 after each patch; setting `cancel` stops at the next patch.
pub fn denoise(src: &Rgba, model: Model, on_progress: &dyn Fn(f32), cancel: &AtomicBool) -> Result<Rgba, DenoiseError> {
    let m = super::model(model.asset()).map_err(DenoiseError::Failed)?;
    let in_shape = m.input_shape(0).to_vec();
    if in_shape.len() != 4 || in_shape[1] != in_shape[2] || in_shape[3] != 3 {
        return Err(DenoiseError::Failed(format!("unexpected denoise model input {in_shape:?}")));
    }
    let p = in_shape[1];
    let mut ph = super::Phases::new();
    let mut itp = Interpreter::new(m);
    let (w, h) = (src.w as usize, src.h as usize);
    let px = &src.px;

    let stride = p - OVERLAP;
    // Same integer arithmetic as Kotlin (truncating division of a possibly negative value).
    let tiles = |n: usize| ((n as i64 - p as i64 + stride as i64 - 1) / stride as i64 + 1).max(1) as usize;
    let (n_w, n_h) = (tiles(w), tiles(h));
    let w_pad = (n_w - 1) * stride + p;

    let ramp: Vec<f32> = (0..p).map(|i| if i < OVERLAP { i as f32 / (OVERLAP as f32 - 1.0) } else { 1.0 }).collect();
    let mut input = vec![0f32; p * p * 3];
    // Rolling accumulator: rows [band top, band top + p) of the padded image.
    let mut acc = vec![0f32; p * w_pad * 3];
    let mut result = Rgba::new(src.w, src.h);
    let total = n_w * n_h;
    let mut done = 0;

    for i in 0..n_h {
        let top = i * stride;
        for j in 0..n_w {
            if cancel.load(Ordering::Relaxed) {
                return Err(DenoiseError::Cancelled);
            }
            let left = j * stride;
            ph.mark("band rows + setup");
            let mut sum_in = [0f64; 3];
            for y in 0..p {
                let sy = reflect((top + y) as i64, h);
                for x in 0..p {
                    let o = (sy * w + reflect((left + x) as i64, w)) * 4;
                    let k = (y * p + x) * 3;
                    for c in 0..3 {
                        let v = px[o + c] as f32 / 255.0;
                        input[k + c] = v;
                        sum_in[c] += v as f64;
                    }
                }
            }
            ph.mark("tile prep");
            let (_, patch) = itp.run(&input).map_err(DenoiseError::Failed)?;
            ph.mark("model");
            if patch.len() != p * p * 3 {
                return Err(DenoiseError::Failed("unexpected denoise model output".into()));
            }
            let mut sum_out = [0f64; 3];
            for (k, v) in patch.iter().enumerate() {
                sum_out[k % 3] += *v as f64;
            }
            // Noise is zero-mean, so the input patch mean is the true mean. Models with global
            // attention (NAFNet) drift per patch; pinning the mean removes the tile-shaped tone
            // and colour shifts that would otherwise show.
            let n = (p * p) as f64;
            let d = [((sum_in[0] - sum_out[0]) / n) as f32, ((sum_in[1] - sum_out[1]) / n) as f32, ((sum_in[2] - sum_out[2]) / n) as f32];
            for y in 0..p {
                let mut wy = 1f32;
                if i != 0 {
                    wy *= ramp[y];
                }
                if i != n_h - 1 {
                    wy *= ramp[p - 1 - y];
                }
                let row_base = (y * w_pad + left) * 3;
                for x in 0..p {
                    let mut wt = wy;
                    if j != 0 {
                        wt *= ramp[x];
                    }
                    if j != n_w - 1 {
                        wt *= ramp[p - 1 - x];
                    }
                    let k = (y * p + x) * 3;
                    let o = row_base + x * 3;
                    for c in 0..3 {
                        acc[o + c] += (patch[k + c] + d[c]) * wt;
                    }
                }
            }
            done += 1;
            ph.mark("blend");
            on_progress(done as f32 / total as f32);
            ph.mark("progress callback");
        }
        // Rows [top, top + stride) are final (the last band finishes all its rows).
        let final_rows = (if i == n_h - 1 { p } else { stride }).min(h.saturating_sub(top));
        for y in 0..final_rows {
            for x in 0..w {
                let o = (y * w_pad + x) * 3;
                let q = ((top + y) * w + x) * 4;
                for c in 0..3 {
                    result.px[q + c] = ((acc[o + c] * 255.0 + 0.5) as i32).clamp(0, 255) as u8;
                }
                result.px[q + 3] = 255;
            }
        }
        // Shift the overlap rows up; clear the rest for the next band.
        acc.copy_within(stride * w_pad * 3.., 0);
        let keep = (p - stride) * w_pad * 3;
        acc[keep..].iter_mut().for_each(|v| *v = 0.0);
    }
    ph.mark("rows");
    restore_low_frequencies(src, &mut result);
    ph.mark("coarse tones");
    ph.report(&format!("denoise {model:?} {w}x{h}, {total} tiles"));
    Ok(result)
}

/// Keeps the model's fine detail but the original's coarse tones: adds back a heavily smoothed
/// (orig - model) difference. Noise averages away at this scale, so what's left is model drift
/// (banding, colour casts), which this removes.
fn restore_low_frequencies(orig: &Rgba, result: &mut Rgba) {
    let (w, h) = (result.w as usize, result.h as usize);
    let (bw, bh) = (w.div_ceil(BLOCK), h.div_ceil(BLOCK));
    let mut sum = vec![0f32; bw * bh * 3];
    let mut cnt = vec![0u32; bw * bh];
    for y in 0..h {
        let by = y / BLOCK;
        for x in 0..w {
            let i = (y * w + x) * 4;
            let b = by * bw + x / BLOCK;
            for c in 0..3 {
                sum[b * 3 + c] += orig.px[i + c] as f32 - result.px[i + c] as f32;
            }
            cnt[b] += 1;
        }
    }
    for b in 0..bw * bh {
        for c in 0..3 {
            sum[b * 3 + c] /= cnt[b] as f32;
        }
    }
    // Two separable box passes of radius 2 blocks ~ Gaussian, sigma about 2 blocks (16 px).
    for _ in 0..2 {
        box_blur3(&mut sum, bw, bh, 2);
    }
    for y in 0..h {
        let fy = ((y as f32 + 0.5) / BLOCK as f32 - 0.5).clamp(0.0, bh as f32 - 1.0);
        let y0 = fy as usize;
        let y1 = (y0 + 1).min(bh - 1);
        let ty = fy - y0 as f32;
        for x in 0..w {
            let fx = ((x as f32 + 0.5) / BLOCK as f32 - 0.5).clamp(0.0, bw as f32 - 1.0);
            let x0 = fx as usize;
            let x1 = (x0 + 1).min(bw - 1);
            let tx = fx - x0 as f32;
            let i = (y * w + x) * 4;
            for c in 0..3 {
                let a = sum[(y0 * bw + x0) * 3 + c] * (1.0 - tx) + sum[(y0 * bw + x1) * 3 + c] * tx;
                let bb = sum[(y1 * bw + x0) * 3 + c] * (1.0 - tx) + sum[(y1 * bw + x1) * 3 + c] * tx;
                let v = (result.px[i + c] as f32 + a * (1.0 - ty) + bb * ty + 0.5) as i32;
                result.px[i + c] = v.clamp(0, 255) as u8;
            }
            result.px[i + 3] = 255;
        }
    }
}

/// In-place separable box blur of a 3-channel float grid, clamped edges.
fn box_blur3(g: &mut [f32], w: usize, h: usize, r: i64) {
    let mut tmp = vec![0f32; g.len()];
    let n = (2 * r + 1) as f32;
    for y in 0..h {
        for x in 0..w {
            for c in 0..3 {
                let mut s = 0f32;
                for k in -r..=r {
                    s += g[(y * w + (x as i64 + k).clamp(0, w as i64 - 1) as usize) * 3 + c];
                }
                tmp[(y * w + x) * 3 + c] = s / n;
            }
        }
    }
    for y in 0..h {
        for x in 0..w {
            for c in 0..3 {
                let mut s = 0f32;
                for k in -r..=r {
                    s += tmp[((y as i64 + k).clamp(0, h as i64 - 1) as usize * w + x) * 3 + c];
                }
                g[(y * w + x) * 3 + c] = s / n;
            }
        }
    }
}

/// The denoised base kept beside an original: `<id>.denoise.jpg`, upright, no metadata.
pub fn file_for(original: &Path) -> PathBuf {
    let stem = original.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    original.with_file_name(format!("{stem}.denoise.jpg"))
}

/// Saves the denoised base beside the original (JPEG quality 97, as Android), atomically.
pub fn save(original: &Path, img: &Rgba) -> std::io::Result<PathBuf> {
    let f = file_for(original);
    let mut buf = vec![];
    let enc = jpeg_encoder::Encoder::new(&mut buf, 97);
    if img.w > u16::MAX as u32 || img.h > u16::MAX as u32 {
        return Err(std::io::Error::other("image too large for JPEG"));
    }
    enc.encode(&img.px, img.w as u16, img.h as u16, jpeg_encoder::ColorType::Rgba).map_err(std::io::Error::other)?;
    crate::data::paths::write_atomic(&f, &buf)?;
    Ok(f)
}

/// The stored denoised base of an original, scaled to at most `max_dim` (long edge), if any.
pub fn load(original: &Path, max_dim: u32) -> Option<Rgba> {
    let bytes = std::fs::read(file_for(original)).ok()?;
    decode_jpeg(&bytes).map(|i| i.fit(max_dim))
}

/// Removes the denoised base (Remove AI Denoise, or the photo is deleted).
pub fn delete(original: &Path) {
    let _ = std::fs::remove_file(file_for(original));
}

fn decode_jpeg(bytes: &[u8]) -> Option<Rgba> {
    use zune_jpeg::zune_core::colorspace::ColorSpace;
    use zune_jpeg::zune_core::options::DecoderOptions;
    let opts = DecoderOptions::default().jpeg_set_out_colorspace(ColorSpace::RGBA).set_max_width(1 << 16).set_max_height(1 << 16);
    let mut dec = zune_jpeg::JpegDecoder::new_with_options(bytes, opts);
    let px = dec.decode().ok()?;
    let (w, h) = dec.dimensions()?;
    if px.len() != w * h * 4 {
        return None;
    }
    Some(Rgba { w: w as u32, h: h as u32, px })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reflect_matches_numpy() {
        let v: Vec<usize> = (-3..8).map(|i| reflect(i, 5)).collect();
        assert_eq!(v, vec![3, 2, 1, 0, 1, 2, 3, 4, 3, 2, 1]);
        assert_eq!(reflect(7, 1), 0);
    }

    #[test]
    fn file_name_and_jpeg_round_trip() {
        assert_eq!(file_for(Path::new("/x/lib/ab12.img")), PathBuf::from("/x/lib/ab12.denoise.jpg"));
        let dir = std::env::temp_dir().join(format!("lumen-dn-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let orig = dir.join("abc.img");
        let img = Rgba::filled(40, 30, [120, 60, 200, 255]);
        let f = save(&orig, &img).unwrap();
        assert!(f.ends_with("abc.denoise.jpg"));
        let back = load(&orig, 20).unwrap();
        assert_eq!((back.w, back.h), (20, 15));
        let c = back.get(10, 7);
        assert!((c[0] as i32 - 120).abs() < 6 && (c[2] as i32 - 200).abs() < 6, "{c:?}");
        delete(&orig);
        assert!(load(&orig, 20).is_none());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn low_frequencies_follow_the_original() {
        let orig = Rgba::filled(64, 48, [100, 100, 100, 255]);
        let mut res = Rgba::filled(64, 48, [130, 90, 100, 255]);
        restore_low_frequencies(&orig, &mut res);
        assert_eq!(res.get(30, 20), [100, 100, 100, 255]);
    }

    fn noisy(w: u32, h: u32) -> Rgba {
        let mut x = 12345u32;
        let mut img = Rgba::new(w, h);
        for p in img.px.chunks_exact_mut(4) {
            for c in 0..3 {
                x ^= x << 13;
                x ^= x >> 17;
                x ^= x << 5;
                p[c] = (128 + (x % 61) as i32 - 30) as u8;
            }
            p[3] = 255;
        }
        img
    }

    fn variance(img: &Rgba) -> f64 {
        let v: Vec<f64> = img.px.chunks_exact(4).map(|p| p[1] as f64).collect();
        let m = v.iter().sum::<f64>() / v.len() as f64;
        v.iter().map(|x| (x - m).powi(2)).sum::<f64>() / v.len() as f64
    }

    /// The fast model on a flat noisy patch (two tiles wide, so blending and banding run):
    /// noise variance must drop a lot, the mean must stay.
    #[test]
    fn fast_model_reduces_noise() {
        let src = noisy(300, 256);
        let calls = std::sync::atomic::AtomicUsize::new(0);
        let out = denoise(
            &src,
            Model::Fast,
            &|_| {
                calls.fetch_add(1, Ordering::Relaxed);
            },
            &AtomicBool::new(false),
        )
        .unwrap();
        assert_eq!((out.w, out.h), (300, 256));
        assert_eq!(calls.load(Ordering::Relaxed), 2);
        let (vi, vo) = (variance(&src), variance(&out));
        assert!(vo < vi * 0.3, "variance {vi} -> {vo}");
        let mean = out.px.chunks_exact(4).map(|p| p[1] as f64).sum::<f64>() / (300.0 * 256.0);
        assert!((mean - 128.0).abs() < 3.0, "mean {mean}");
    }

    #[test]
    fn cancel_stops() {
        let r = denoise(&noisy(64, 64), Model::Fast, &|_| {}, &AtomicBool::new(true));
        assert!(matches!(r, Err(DenoiseError::Cancelled)));
    }

    #[test]
    #[ignore = "runs NAFNet on two tiles (slow in debug builds); cargo test -- --ignored"]
    fn quality_model_reduces_noise() {
        let src = noisy(300, 256);
        let out = denoise(&src, Model::Quality, &|_| {}, &AtomicBool::new(false)).unwrap();
        let (vi, vo) = (variance(&src), variance(&out));
        assert!(vo < vi * 0.3, "variance {vi} -> {vo}");
    }

    /// Timing of a whole denoise of a synthetic photo (default 1600x1200, LUMEN_AI_BENCH_SIZE=WxH):
    /// LUMEN_AI_PROFILE=1 cargo test --release bench_denoise -- --ignored --nocapture
    #[test]
    #[ignore = "benchmark"]
    fn bench_denoise() {
        let (w, h) = std::env::var("LUMEN_AI_BENCH_SIZE")
            .ok()
            .and_then(|s| s.split_once('x').and_then(|(a, b)| Some((a.parse().ok()?, b.parse().ok()?))))
            .unwrap_or((1600, 1200));
        let src = noisy(w, h);
        for model in [Model::Quality, Model::Fast] {
            let t = std::time::Instant::now();
            denoise(&src, model, &|_| {}, &AtomicBool::new(false)).unwrap();
            eprintln!("bench: {model:?} {w}x{h}: {:.2} s", t.elapsed().as_secs_f64());
        }
    }

    /// The editor's denoise job without the UI (decode the original, denoise, save the JPEG,
    /// make the preview copy), on a synthetic noisy JPEG:
    /// LUMEN_AI_PROFILE=1 cargo test --release bench_pipeline -- --ignored --nocapture
    #[test]
    #[ignore = "benchmark"]
    fn bench_pipeline() {
        let (w, h) = (1600u32, 1200u32);
        let dir = std::env::temp_dir().join(format!("lumen-dn-bench-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let orig = dir.join("bench.img");
        let mut jpg = vec![];
        jpeg_encoder::Encoder::new(&mut jpg, 92).encode(&noisy(w, h).px, w as u16, h as u16, jpeg_encoder::ColorType::Rgba).unwrap();
        std::fs::write(&orig, jpg).unwrap();
        for model in [Model::Fast, Model::Quality] {
            let t = std::time::Instant::now();
            let src = crate::media::decode::decode(&orig, MAX_EDGE).unwrap();
            let t_dec = t.elapsed();
            let out = denoise(&src, model, &|_| {}, &AtomicBool::new(false)).unwrap();
            let t_dn = t.elapsed();
            save(&orig, &out).unwrap();
            let t_save = t.elapsed();
            let _preview = out.fit(2048);
            let t_all = t.elapsed();
            eprintln!(
                "bench: pipeline {model:?} {w}x{h}: decode {:.2} s, denoise {:.2} s, save {:.2} s, preview {:.2} s, total {:.2} s",
                t_dec.as_secs_f64(),
                (t_dn - t_dec).as_secs_f64(),
                (t_save - t_dn).as_secs_f64(),
                (t_all - t_save).as_secs_f64(),
                t_all.as_secs_f64()
            );
        }
        let _ = std::fs::remove_dir_all(dir);
    }
}
