// SPDX-License-Identifier: GPL-3.0-only
//! Offline AI: AI masks (edit/Segmenter.kt) and AI Denoise (edit/Denoiser.kt), on a small
//! pure-Rust TensorFlow Lite interpreter. Nothing here touches the network.

pub mod denoiser;
pub mod par;
pub mod segmenter;
pub mod tflite;

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};

/// A bundled model, loaded once and shared (weights only; every run gets its own scratch).
pub fn model(name: &str) -> Result<Arc<tflite::Model>, String> {
    static CACHE: OnceLock<Mutex<HashMap<String, Arc<tflite::Model>>>> = OnceLock::new();
    let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    if let Some(m) = cache.lock().unwrap().get(name) {
        return Ok(m.clone());
    }
    let path = crate::data::paths::model_file(name).ok_or_else(|| format!("model {name} is missing"))?;
    let m = Arc::new(tflite::Model::load(&path)?);
    cache.lock().unwrap().insert(name.to_string(), m.clone());
    Ok(m)
}

/// Wall time per phase of a job, printed when LUMEN_AI_PROFILE is set (see tflite::profiling).
pub(crate) struct Phases {
    on: bool,
    last: std::time::Instant,
    start: std::time::Instant,
    acc: Vec<(&'static str, f64)>,
}

impl Phases {
    pub(crate) fn new() -> Phases {
        let now = std::time::Instant::now();
        Phases { on: tflite::profiling(), last: now, start: now, acc: vec![] }
    }
    /// Charges the time since the previous mark to `name`.
    pub(crate) fn mark(&mut self, name: &'static str) {
        if !self.on {
            return;
        }
        let now = std::time::Instant::now();
        let dt = (now - self.last).as_secs_f64() * 1000.0;
        self.last = now;
        match self.acc.iter_mut().find(|(n, _)| *n == name) {
            Some(e) => e.1 += dt,
            None => self.acc.push((name, dt)),
        }
    }
    pub(crate) fn report(&self, what: &str) {
        if self.on {
            let total = self.start.elapsed().as_secs_f64() * 1000.0;
            let parts: Vec<String> = self.acc.iter().map(|(n, t)| format!("{n} {t:.1} ms")).collect();
            eprintln!("lumen-ai phases {what}: total {total:.1} ms: {}", parts.join(", "));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    /// Runs a bundled model on a smooth synthetic picture; returns the output and its shape.
    pub(crate) fn run_model(name: &str, runs: usize) -> (Vec<usize>, Vec<f32>) {
        let m = model(name).unwrap();
        let shape = m.input_shape(0).to_vec();
        let (h, w) = (shape[1], shape[2]);
        let input: Vec<f32> = (0..h * w * 3)
            .map(|i| {
                let (p, c) = (i / 3, i % 3);
                let (y, x) = ((p / w) as f32 / h as f32, (p % w) as f32 / w as f32);
                (0.5 + 0.4 * ((x * 6.0 + c as f32).sin() * (y * 4.0).cos())).clamp(0.0, 1.0)
            })
            .collect();
        let mut it = tflite::Interpreter::new(m);
        let mut res = None;
        for r in 0..runs {
            let t = Instant::now();
            res = Some(it.run(&input).unwrap());
            eprintln!("{name} run {r}: {:.1} ms", t.elapsed().as_secs_f64() * 1000.0);
        }
        res.unwrap()
    }

    #[test]
    #[ignore]
    fn bench_models() {
        for (name, runs) in [("deeplab_v3.tflite", 3), ("selfie_multiclass.tflite", 3), ("unet_rgb_fast.tflite", 3), ("nafnet_rgb_large.tflite", 3)] {
            let (s, o) = run_model(name, runs);
            assert!(o.iter().all(|v| v.is_finite()), "{name}");
            eprintln!("{name}: {s:?}");
        }
    }
}
