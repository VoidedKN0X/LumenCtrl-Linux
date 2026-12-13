// SPDX-License-Identifier: GPL-3.0-only
//! WebP export through the system's libwebp (libwebp.so.7), loaded at run time so the app neither links
//! nor bundles it: lossy at quality 1..99, lossless at 100 (Android's WEBP_LOSSY / WEBP_LOSSLESS choice).

use crate::img::Rgba;
use std::sync::OnceLock;

type EncodeLossy = unsafe extern "C" fn(*const u8, i32, i32, i32, f32, *mut *mut u8) -> usize;
type EncodeLossless = unsafe extern "C" fn(*const u8, i32, i32, i32, *mut *mut u8) -> usize;
type Free = unsafe extern "C" fn(*mut std::ffi::c_void);

struct Lib {
    _lib: libloading::Library,
    lossy: EncodeLossy,
    lossless: EncodeLossless,
    free: Free,
}

fn lib() -> Option<&'static Lib> {
    static L: OnceLock<Option<Lib>> = OnceLock::new();
    L.get_or_init(|| unsafe {
        let lib = ["libwebp.so.7", "libwebp.so"].iter().find_map(|n| libloading::Library::new(n).ok())?;
        let lossy = *lib.get::<EncodeLossy>(b"WebPEncodeRGBA\0").ok()?;
        let lossless = *lib.get::<EncodeLossless>(b"WebPEncodeLosslessRGBA\0").ok()?;
        let free = *lib.get::<Free>(b"WebPFree\0").ok()?;
        Some(Lib { _lib: lib, lossy, lossless, free })
    })
    .as_ref()
}

/// Whether libwebp is installed.
pub fn available() -> bool {
    lib().is_some()
}

/// Encodes `img`; quality >= 100 means lossless.
pub fn encode(img: &Rgba, quality: u8) -> Result<Vec<u8>, String> {
    let l = lib().ok_or("libwebp is not installed")?;
    if img.w == 0 || img.h == 0 || img.w > 16383 || img.h > 16383 {
        return Err(format!("WebP can't hold {}x{}", img.w, img.h));
    }
    let mut out: *mut u8 = std::ptr::null_mut();
    let stride = img.w as i32 * 4;
    // SAFETY: the pixel buffer holds w*h*4 bytes with the given stride; libwebp allocates `out`, which we
    // copy and hand back to WebPFree.
    let n = unsafe {
        if quality >= 100 {
            (l.lossless)(img.px.as_ptr(), img.w as i32, img.h as i32, stride, &mut out)
        } else {
            (l.lossy)(img.px.as_ptr(), img.w as i32, img.h as i32, stride, quality.max(1) as f32, &mut out)
        }
    };
    if n == 0 || out.is_null() {
        return Err("WebP encoding failed".into());
    }
    let v = unsafe { std::slice::from_raw_parts(out, n).to_vec() };
    unsafe { (l.free)(out.cast()) };
    Ok(v)
}
