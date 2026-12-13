// SPDX-License-Identifier: GPL-3.0-only
//! Off-screen rendering in a private EGL context (render/Exporter.kt): exports, thumbnails,
//! slideshow frames and video frames all go through the same develop shader as the preview.
//!
//! One thread owns the context; other threads hand it jobs with [`run`] and wait for the answer.

use std::sync::OnceLock;
use std::sync::mpsc;

use glow::HasContext;
use khronos_egl as egl;

use crate::render::program::EditProgram;

pub struct Gpu {
    pub gl: glow::Context,
    pub program: EditProgram,
    pub max_texture: u32,
}

type Job = Box<dyn FnOnce(&mut Gpu) + Send>;

static SENDER: OnceLock<Result<mpsc::Sender<Job>, String>> = OnceLock::new();

const PLATFORM_SURFACELESS_MESA: egl::Enum = 0x31DD;

/// The EGL library, loaded once (shared with the live preview's function loader).
pub fn egl_instance() -> Option<&'static egl::DynamicInstance<egl::EGL1_4>> {
    static EGL: OnceLock<Option<egl::DynamicInstance<egl::EGL1_4>>> = OnceLock::new();
    EGL.get_or_init(|| unsafe { egl::DynamicInstance::<egl::EGL1_4>::load_required_from_filename("libEGL.so.1").ok() }).as_ref()
}

/// GL function pointers by name (works for core functions too on Mesa).
pub fn proc_address(name: &str) -> *const std::ffi::c_void {
    egl_instance().and_then(|e| e.get_proc_address(name)).map(|f| f as *const std::ffi::c_void).unwrap_or(std::ptr::null())
}

fn start() -> Result<mpsc::Sender<Job>, String> {
    let (ready_tx, ready_rx) = mpsc::channel::<Result<(), String>>();
    let (tx, rx) = mpsc::channel::<Job>();
    std::thread::Builder::new()
        .name("lumen-gpu".into())
        .spawn(move || {
            let mut gpu = match create() {
                Ok(g) => {
                    let _ = ready_tx.send(Ok(()));
                    g
                }
                Err(e) => {
                    let _ = ready_tx.send(Err(e));
                    return;
                }
            };
            while let Ok(job) = rx.recv() {
                job(&mut gpu);
            }
        })
        .map_err(|e| e.to_string())?;
    ready_rx.recv().map_err(|e| e.to_string())??;
    Ok(tx)
}

fn create() -> Result<Gpu, String> {
    let e = egl_instance().ok_or("libEGL.so.1 not found")?;
    unsafe {
        let display = e
            .upcast::<egl::EGL1_5>()
            .and_then(|e5| e5.get_platform_display(PLATFORM_SURFACELESS_MESA, egl::DEFAULT_DISPLAY, &[egl::ATTRIB_NONE]).ok())
            .or_else(|| e.get_display(egl::DEFAULT_DISPLAY))
            .ok_or("no EGL display")?;
        e.initialize(display).map_err(|x| format!("eglInitialize: {x}"))?;
        e.bind_api(egl::OPENGL_ES_API).map_err(|x| x.to_string())?;
        let attrs = [egl::RENDERABLE_TYPE, egl::OPENGL_ES3_BIT, egl::SURFACE_TYPE, 0, egl::RED_SIZE, 8, egl::GREEN_SIZE, 8, egl::BLUE_SIZE, 8, egl::ALPHA_SIZE, 8, egl::NONE];
        let config = e.choose_first_config(display, &attrs).map_err(|x| x.to_string())?.ok_or("no EGL config for OpenGL ES 3")?;
        let ctx = e.create_context(display, config, None, &[egl::CONTEXT_CLIENT_VERSION, 3, egl::NONE]).map_err(|x| format!("eglCreateContext: {x}"))?;
        // Surfaceless when the driver allows it (Mesa does); a 1x1 pbuffer otherwise.
        if e.make_current(display, None, None, Some(ctx)).is_err() {
            let pb_attrs = [egl::RENDERABLE_TYPE, egl::OPENGL_ES3_BIT, egl::SURFACE_TYPE, egl::PBUFFER_BIT, egl::RED_SIZE, 8, egl::GREEN_SIZE, 8, egl::BLUE_SIZE, 8, egl::ALPHA_SIZE, 8, egl::NONE];
            let pc = e.choose_first_config(display, &pb_attrs).map_err(|x| x.to_string())?.ok_or("no pbuffer config")?;
            let surf = e.create_pbuffer_surface(display, pc, &[egl::WIDTH, 1, egl::HEIGHT, 1, egl::NONE]).map_err(|x| x.to_string())?;
            e.make_current(display, Some(surf), Some(surf), Some(ctx)).map_err(|x| format!("eglMakeCurrent: {x}"))?;
        }
        let gl = glow::Context::from_loader_function(proc_address);
        let max_texture = gl.get_parameter_i32(glow::MAX_TEXTURE_SIZE).max(2048) as u32;
        let program = EditProgram::new(&gl)?;
        Ok(Gpu { gl, program, max_texture })
    }
}

/// Runs `f` on the GPU thread and returns its result. Call from any thread except that one.
pub fn run<T: Send + 'static>(f: impl FnOnce(&mut Gpu) -> T + Send + 'static) -> Result<T, String> {
    let tx = SENDER.get_or_init(start).as_ref().map_err(|e| e.clone())?;
    let (rtx, rrx) = mpsc::sync_channel(1);
    tx.send(Box::new(move |g: &mut Gpu| {
        let _ = rtx.send(f(g));
    }))
    .map_err(|_| "GPU thread stopped".to_string())?;
    rrx.recv().map_err(|_| "GPU job failed".to_string())
}

/// An off-screen RGBA8 framebuffer of `w` x `h`; `f` draws into it, then the pixels are read
/// back top-down (draw with flip_y so GL's bottom-up rows come out the right way round).
pub fn render_to_pixels(gpu: &mut Gpu, w: u32, h: u32, f: impl FnOnce(&mut Gpu)) -> Result<Vec<u8>, String> {
    unsafe {
        let gl = &gpu.gl;
        let tex = gl.create_texture()?;
        gl.bind_texture(glow::TEXTURE_2D, Some(tex));
        gl.tex_image_2d(glow::TEXTURE_2D, 0, glow::RGBA8 as i32, w as i32, h as i32, 0, glow::RGBA, glow::UNSIGNED_BYTE, glow::PixelUnpackData::Slice(None));
        let fbo = gl.create_framebuffer()?;
        gl.bind_framebuffer(glow::FRAMEBUFFER, Some(fbo));
        gl.framebuffer_texture_2d(glow::FRAMEBUFFER, glow::COLOR_ATTACHMENT0, glow::TEXTURE_2D, Some(tex), 0);
        if gl.check_framebuffer_status(glow::FRAMEBUFFER) != glow::FRAMEBUFFER_COMPLETE {
            gl.bind_framebuffer(glow::FRAMEBUFFER, None);
            gl.delete_framebuffer(fbo);
            gl.delete_texture(tex);
            return Err("Framebuffer incomplete".into());
        }
        gl.viewport(0, 0, w as i32, h as i32);
        f(gpu);
        let gl = &gpu.gl;
        let mut buf = vec![0u8; w as usize * h as usize * 4];
        gl.pixel_store_i32(glow::PACK_ALIGNMENT, 1);
        gl.read_pixels(0, 0, w as i32, h as i32, glow::RGBA, glow::UNSIGNED_BYTE, glow::PixelPackData::Slice(Some(&mut buf)));
        gl.bind_framebuffer(glow::FRAMEBUFFER, None);
        gl.delete_framebuffer(fbo);
        gl.delete_texture(tex);
        Ok(buf)
    }
}

#[cfg(test)]
mod tests {
    use crate::img::Rgba;
    use crate::model::params::{EditParams, Param};
    use crate::render::program::{DrawOptions, upload_texture};

    #[test]
    fn renders_through_the_shader() {
        let mut img = Rgba::new(64, 48);
        for y in 0..48 {
            for x in 0..64 {
                img.put(x, y, [(x * 4) as u8, (y * 5) as u8, 128, 255]);
            }
        }
        let mut p = EditParams::default();
        p.set(Param::Exposure, 1.0);
        let out = super::run(move |g| {
            let tex = upload_texture(&g.gl, &img);
            let px = super::render_to_pixels(g, 64, 48, |g| {
                g.program.draw(&g.gl, tex, 64, 48, &p, &DrawOptions { flip_y: true, ..Default::default() }, None, None, None);
            });
            tex.delete(&g.gl);
            px
        });
        let px = out.expect("gpu").expect("render");
        // Brighter than the source at the same spot.
        let i = (10 * 64 + 10) * 4;
        assert!(px[i + 2] > 128, "blue {}", px[i + 2]);
    }
}
