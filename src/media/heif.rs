// SPDX-License-Identifier: GPL-3.0-only
//! HEIC (HEVC) and AVIF (AV1) export (render/HeifImageWriter.kt). Android encodes tiles with MediaCodec
//! and muxes them with MediaMuxer; here the system's libheif (libheif.so.1, loaded at run time, with its
//! x265 / aom / rav1e / svt-av1 encoder plugins) does both, tiling included. As on Android, nothing but
//! the picture goes in: no EXIF, so no metadata and never the location.
//!
//! [`supported`] tells whether an encoder for the kind exists (Android hides AVIF on phones without an
//! AV1 encoder; the export sheet does the same here).

use crate::img::Rgba;
use std::ffi::{c_char, c_int, c_void};
use std::sync::OnceLock;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    Heic,
    Avif,
}

impl Kind {
    /// libheif's heif_compression_format.
    fn compression(self) -> c_int {
        match self {
            Kind::Heic => 1, // heif_compression_HEVC
            Kind::Avif => 4, // heif_compression_AV1
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
struct HeifError {
    code: c_int,
    subcode: c_int,
    message: *const c_char,
}

#[repr(C)]
struct Writer {
    writer_api_version: c_int,
    write: unsafe extern "C" fn(*mut c_void, *const c_void, usize, *mut c_void) -> HeifError,
}

struct Lib {
    _lib: libloading::Library,
    context_alloc: unsafe extern "C" fn() -> *mut c_void,
    context_free: unsafe extern "C" fn(*mut c_void),
    get_encoder: unsafe extern "C" fn(*mut c_void, c_int, *mut *mut c_void) -> HeifError,
    have_encoder: unsafe extern "C" fn(c_int) -> c_int,
    encoder_release: unsafe extern "C" fn(*mut c_void),
    set_lossy_quality: unsafe extern "C" fn(*mut c_void, c_int) -> HeifError,
    set_lossless: unsafe extern "C" fn(*mut c_void, c_int) -> HeifError,
    image_create: unsafe extern "C" fn(c_int, c_int, c_int, c_int, *mut *mut c_void) -> HeifError,
    image_add_plane: unsafe extern "C" fn(*mut c_void, c_int, c_int, c_int, c_int) -> HeifError,
    image_get_plane: unsafe extern "C" fn(*mut c_void, c_int, *mut c_int) -> *mut u8,
    image_release: unsafe extern "C" fn(*const c_void),
    encode_image: unsafe extern "C" fn(*mut c_void, *const c_void, *mut c_void, *const c_void, *mut *mut c_void) -> HeifError,
    handle_release: unsafe extern "C" fn(*const c_void),
    write: unsafe extern "C" fn(*mut c_void, *mut Writer, *mut c_void) -> HeifError,
}

// The library handle and function pointers are plain data; libheif itself is thread-safe per context.
unsafe impl Send for Lib {}
unsafe impl Sync for Lib {}

fn lib() -> Option<&'static Lib> {
    static L: OnceLock<Option<Lib>> = OnceLock::new();
    L.get_or_init(|| unsafe {
        let lib = ["libheif.so.1", "libheif.so"].iter().find_map(|n| libloading::Library::new(n).ok())?;
        macro_rules! sym {
            ($n:literal) => {
                *lib.get(concat!($n, "\0").as_bytes()).ok()?
            };
        }
        // heif_init loads the encoder plugins (libheif >= 1.14); older versions have them built in.
        if let Ok(init) = lib.get::<unsafe extern "C" fn(*mut c_void) -> HeifError>(b"heif_init\0") {
            init(std::ptr::null_mut());
        }
        let l = Lib {
            context_alloc: sym!("heif_context_alloc"),
            context_free: sym!("heif_context_free"),
            get_encoder: sym!("heif_context_get_encoder_for_format"),
            have_encoder: sym!("heif_have_encoder_for_format"),
            encoder_release: sym!("heif_encoder_release"),
            set_lossy_quality: sym!("heif_encoder_set_lossy_quality"),
            set_lossless: sym!("heif_encoder_set_lossless"),
            image_create: sym!("heif_image_create"),
            image_add_plane: sym!("heif_image_add_plane"),
            image_get_plane: sym!("heif_image_get_plane"),
            image_release: sym!("heif_image_release"),
            encode_image: sym!("heif_context_encode_image"),
            handle_release: sym!("heif_image_handle_release"),
            write: sym!("heif_context_write"),
            _lib: lib,
        };
        Some(l)
    })
    .as_ref()
}

/// Whether this system can encode `kind`.
pub fn supported(kind: Kind) -> bool {
    static CACHE: OnceLock<[bool; 2]> = OnceLock::new();
    let c = CACHE.get_or_init(|| match lib() {
        Some(l) => unsafe { [(l.have_encoder)(Kind::Heic.compression()) != 0, (l.have_encoder)(Kind::Avif.compression()) != 0] },
        None => [false, false],
    });
    c[if kind == Kind::Heic { 0 } else { 1 }]
}

fn check(e: HeifError, what: &str) -> Result<(), String> {
    if e.code == 0 {
        return Ok(());
    }
    let msg = if e.message.is_null() { String::new() } else { unsafe { std::ffi::CStr::from_ptr(e.message) }.to_string_lossy().into_owned() };
    Err(format!("{what}: {msg}"))
}

unsafe extern "C" fn write_to_vec(_ctx: *mut c_void, data: *const c_void, size: usize, user: *mut c_void) -> HeifError {
    let v = unsafe { &mut *(user as *mut Vec<u8>) };
    v.extend_from_slice(unsafe { std::slice::from_raw_parts(data as *const u8, size) });
    HeifError { code: 0, subcode: 0, message: c"Success".as_ptr() }
}

/// Owns the libheif objects of one encode and frees them on every path.
struct Job<'a> {
    l: &'a Lib,
    ctx: *mut c_void,
    enc: *mut c_void,
    img: *mut c_void,
    handle: *mut c_void,
}

impl Drop for Job<'_> {
    fn drop(&mut self) {
        unsafe {
            if !self.handle.is_null() {
                (self.l.handle_release)(self.handle);
            }
            if !self.img.is_null() {
                (self.l.image_release)(self.img);
            }
            if !self.enc.is_null() {
                (self.l.encoder_release)(self.enc);
            }
            if !self.ctx.is_null() {
                (self.l.context_free)(self.ctx);
            }
        }
    }
}

/// Encodes `img` (opaque RGB; alpha is dropped like Android's YUV path) at quality 1..100.
pub fn encode(img: &Rgba, kind: Kind, quality: u8) -> Result<Vec<u8>, String> {
    let name = if kind == Kind::Heic { "HEIC" } else { "AVIF" };
    let l = lib().filter(|_| supported(kind)).ok_or_else(|| format!("No {name} encoder on this system"))?;
    if img.w == 0 || img.h == 0 {
        return Err("empty picture".into());
    }
    unsafe {
        let mut j = Job { l, ctx: (l.context_alloc)(), enc: std::ptr::null_mut(), img: std::ptr::null_mut(), handle: std::ptr::null_mut() };
        if j.ctx.is_null() {
            return Err("libheif: no context".into());
        }
        check((l.get_encoder)(j.ctx, kind.compression(), &mut j.enc), "encoder")?;
        check((l.set_lossy_quality)(j.enc, quality.clamp(1, 100) as c_int), "quality")?;
        let _ = (l.set_lossless)(j.enc, 0);
        // heif_colorspace_RGB = 1, heif_chroma_interleaved_RGB = 10, heif_channel_interleaved = 10.
        check((l.image_create)(img.w as c_int, img.h as c_int, 1, 10, &mut j.img), "image")?;
        check((l.image_add_plane)(j.img, 10, img.w as c_int, img.h as c_int, 8), "plane")?;
        let mut stride: c_int = 0;
        let plane = (l.image_get_plane)(j.img, 10, &mut stride);
        if plane.is_null() || (stride as usize) < img.w as usize * 3 {
            return Err("libheif: no plane".into());
        }
        for y in 0..img.h as usize {
            let row = std::slice::from_raw_parts_mut(plane.add(y * stride as usize), img.w as usize * 3);
            let src = &img.px[y * img.w as usize * 4..(y + 1) * img.w as usize * 4];
            for (d, s) in row.chunks_exact_mut(3).zip(src.chunks_exact(4)) {
                d.copy_from_slice(&s[0..3]);
            }
        }
        check((l.encode_image)(j.ctx, j.img, j.enc, std::ptr::null(), &mut j.handle), "encode")?;
        let mut out: Vec<u8> = Vec::new();
        let mut w = Writer { writer_api_version: 1, write: write_to_vec };
        check((l.write)(j.ctx, &mut w, (&mut out as *mut Vec<u8>).cast()), "write")?;
        Ok(out)
    }
}
