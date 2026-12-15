// SPDX-License-Identifier: GPL-3.0-only
//! The live preview (render/EditorRenderer.kt): a GtkGLArea that redraws the photo from the
//! untouched source texture through the develop shader on every change, with zoom and pan, and
//! computes the 64-bin histograms of the result.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use glow::HasContext;
use gtk::prelude::*;

use crate::img::{Gray, Rgba};
use crate::model::params::EditParams;
use crate::render::geometry;
use crate::render::program::{DrawOptions, EditProgram, SourceGain, Tex, upload_mask_texture, upload_texture};

/// 64-bin histograms of the rendered result, per channel and luminance.
#[derive(Clone, Default)]
pub struct Histogram {
    pub r: Vec<u32>,
    pub g: Vec<u32>,
    pub b: Vec<u32>,
    pub l: Vec<u32>,
}

#[derive(Default)]
struct Pending {
    image: Option<Option<Rgba>>,
    atlas: Option<Option<Rgba>>,
    gain: Option<Option<SourceGain>>,
    denoised: Option<Option<Rgba>>,
}

struct Gl {
    gl: glow::Context,
    program: EditProgram,
    tex: Option<Tex>,
    ai: Option<Tex>,
    gain: Option<(Tex, SourceGain)>,
    dn: Option<Tex>,
    hist: Option<(glow::Framebuffer, glow::Texture)>,
}

struct Inner {
    area: gtk::GLArea,
    /// Shared with the unrealize handler, which frees the GL objects even when the editor has already
    /// gone (GTK's GL contexts share their objects: left behind, they stayed for good).
    gl: Rc<RefCell<Option<Gl>>>,
    pending: RefCell<Pending>,
    params: RefCell<EditParams>,
    options: Cell<DrawOptions>,
    zoom: Cell<f32>,
    pan: Cell<(f32, f32)>,
    on_histogram: RefCell<Option<Box<dyn Fn(Histogram)>>>,
    src_size: Cell<(u32, u32)>,
    error: RefCell<Option<String>>,
    last: RefCell<Option<Rgba>>,
    last_atlas: RefCell<Option<Rgba>>,
}

/// The preview widget. Cheap to clone.
#[derive(Clone)]
pub struct Preview(Rc<Inner>);

const HIST: u32 = 96;

impl Preview {
    pub fn new() -> Preview {
        let area = gtk::GLArea::new();
        area.set_allowed_apis(gtk::gdk::GLAPI::GLES);
        area.set_required_version(3, 0);
        area.set_auto_render(false);
        area.set_hexpand(true);
        area.set_vexpand(true);
        let p = Preview(Rc::new(Inner {
            area: area.clone(),
            gl: Rc::new(RefCell::new(None)),
            pending: RefCell::new(Pending::default()),
            params: RefCell::new(EditParams::default()),
            options: Cell::new(DrawOptions::default()),
            zoom: Cell::new(1.0),
            pan: Cell::new((0.0, 0.0)),
            on_histogram: RefCell::new(None),
            src_size: Cell::new((0, 0)),
            error: RefCell::new(None),
            last: RefCell::new(None),
            last_atlas: RefCell::new(None),
        }));
        let w = Rc::downgrade(&p.0);
        area.connect_realize(move |a| {
            let Some(me) = w.upgrade() else { return };
            a.make_current();
            if let Some(e) = a.error() {
                me.error.replace(Some(e.to_string()));
                return;
            }
            let gl = unsafe { glow::Context::from_loader_function(crate::render::offscreen::proc_address) };
            match EditProgram::new(&gl) {
                Ok(program) => {
                    me.gl.replace(Some(Gl { gl, program, tex: None, ai: None, gain: None, dn: None, hist: None }));
                    // A new context has none of the old textures: upload what we have again.
                    let mut pend = me.pending.borrow_mut();
                    if pend.image.is_none() {
                        pend.image = Some(me.last.borrow().clone());
                    }
                    pend.atlas.get_or_insert_with(|| me.last_atlas.borrow().clone());
                }
                Err(e) => {
                    eprintln!("lumenctrl: preview shader: {e}");
                    me.error.replace(Some(e));
                }
            }
        });
        let gl_cell = p.0.gl.clone();
        area.connect_unrealize(move |a| {
            a.make_current();
            if let Some(mut g) = gl_cell.take() {
                g.program.release(&g.gl);
                for t in [g.tex.take(), g.ai.take(), g.dn.take(), g.gain.take().map(|x| x.0)].into_iter().flatten() {
                    t.delete(&g.gl);
                }
                if let Some((f, t)) = g.hist.take() {
                    unsafe {
                        g.gl.delete_framebuffer(f);
                        g.gl.delete_texture(t);
                    }
                }
            }
        });
        let w = Rc::downgrade(&p.0);
        area.connect_render(move |a, _ctx| {
            if let Some(me) = w.upgrade() {
                Preview(me).render(a);
            }
            gtk::glib::Propagation::Stop
        });
        p
    }

    pub fn widget(&self) -> &gtk::GLArea {
        &self.0.area
    }

    pub fn set_image(&self, img: Option<Rgba>) {
        self.0.src_size.set(img.as_ref().map(|i| (i.w, i.h)).unwrap_or((0, 0)));
        // No copy: the picture is kept (for a new GL context) once it has been uploaded.
        self.0.last.replace(None);
        self.0.pending.borrow_mut().image = Some(img);
        self.0.area.queue_render();
    }

    /// Source size in pixels (of the preview-sized source).
    pub fn source_size(&self) -> (u32, u32) {
        self.0.src_size.get()
    }

    pub fn set_ai_atlas(&self, atlas: Option<Rgba>) {
        self.0.last_atlas.replace(atlas.clone());
        self.0.pending.borrow_mut().atlas = Some(atlas);
        self.0.area.queue_render();
    }

    pub fn set_source_gain(&self, g: Option<SourceGain>) {
        self.0.pending.borrow_mut().gain = Some(g);
        self.0.area.queue_render();
    }

    pub fn set_denoised(&self, d: Option<Rgba>) {
        self.0.pending.borrow_mut().denoised = Some(d);
        self.0.area.queue_render();
    }

    pub fn set_params(&self, p: &EditParams) {
        self.0.params.replace(p.clone());
        self.0.area.queue_render();
    }

    pub fn params(&self) -> EditParams {
        self.0.params.borrow().clone()
    }

    pub fn set_options(&self, o: DrawOptions) {
        if self.0.options.get() != o {
            self.0.options.set(o);
            self.0.area.queue_render();
        }
    }

    pub fn options(&self) -> DrawOptions {
        self.0.options.get()
    }

    /// Zoom (1 = fit) and pan in widget pixels, y down.
    pub fn set_zoom_pan(&self, zoom: f32, pan: (f32, f32)) {
        self.0.zoom.set(zoom);
        self.0.pan.set(pan);
        self.0.area.queue_render();
    }

    pub fn zoom_pan(&self) -> (f32, f32, f32) {
        let (x, y) = self.0.pan.get();
        (self.0.zoom.get(), x, y)
    }

    pub fn on_histogram(&self, f: impl Fn(Histogram) + 'static) {
        self.0.on_histogram.replace(Some(Box::new(f)));
    }

    /// Stops computing histograms (they cost a small extra render per frame).
    pub fn clear_histogram(&self) {
        self.0.on_histogram.replace(None);
    }

    pub fn redraw(&self) {
        self.0.area.queue_render();
    }

    /// The fitted image rect in widget coordinates (x, y, w, h), before zoom and pan.
    pub fn fit_rect(&self) -> (f32, f32, f32, f32) {
        let (sw, sh) = self.0.src_size.get();
        let vw = self.0.area.width() as f32;
        let vh = self.0.area.height() as f32;
        if sw == 0 || vw <= 0.0 || vh <= 0.0 {
            return (0.0, 0.0, vw.max(1.0), vh.max(1.0));
        }
        let aspect = geometry::output_aspect(&self.0.params.borrow(), sw, sh, self.0.options.get().ignore_crop);
        let scale = (vw / aspect).min(vh);
        let w = scale * aspect;
        let h = scale;
        ((vw - w) / 2.0, (vh - h) / 2.0, w, h)
    }

    /// The displayed image rect in widget coordinates (x, y, w, h), with zoom and pan.
    pub fn image_rect(&self) -> (f32, f32, f32, f32) {
        let (fx, fy, fw, fh) = self.fit_rect();
        let z = self.0.zoom.get();
        let (px, py) = self.0.pan.get();
        let w = fw * z;
        let h = fh * z;
        (fx + (fw - w) / 2.0 + px, fy + (fh - h) / 2.0 + py, w, h)
    }

    fn render(&self, area: &gtk::GLArea) {
        let me = &self.0;
        let mut guard = me.gl.borrow_mut();
        let Some(g) = guard.as_mut() else { return };
        let pend = std::mem::take(&mut *me.pending.borrow_mut());
        if let Some(img) = pend.image {
            match (&img, g.tex) {
                // Video frames: same size every time, so update the texture in place (no new
                // allocation per frame) and rebuild its mipmaps, which the develop shader samples.
                (Some(i), Some(t)) if t.w == i.w && t.h == i.h => unsafe {
                    g.gl.bind_texture(glow::TEXTURE_2D, Some(t.id));
                    g.gl.pixel_store_i32(glow::UNPACK_ALIGNMENT, 1);
                    g.gl.tex_sub_image_2d(glow::TEXTURE_2D, 0, 0, 0, i.w as i32, i.h as i32, glow::RGBA, glow::UNSIGNED_BYTE, glow::PixelUnpackData::Slice(Some(&i.px)));
                    g.gl.generate_mipmap(glow::TEXTURE_2D);
                },
                _ => {
                    if let Some(t) = g.tex.take() {
                        t.delete(&g.gl);
                    }
                    g.tex = img.as_ref().map(|i| upload_texture(&g.gl, i));
                }
            }
            me.last.replace(img);
        }
        if let Some(a) = pend.atlas {
            if let Some(t) = g.ai.take() {
                t.delete(&g.gl);
            }
            g.ai = a.as_ref().map(|i| upload_mask_texture(&g.gl, i));
        }
        if let Some(gn) = pend.gain {
            if let Some((t, _)) = g.gain.take() {
                t.delete(&g.gl);
            }
            g.gain = gn.map(|s| (upload_mask_texture(&g.gl, &gray_rgba(&s.contents)), s));
        }
        if let Some(d) = pend.denoised {
            if let Some(t) = g.dn.take() {
                t.delete(&g.gl);
            }
            g.dn = d.as_ref().map(|i| upload_texture(&g.gl, i));
        }
        let opt = me.options.get();
        let scale = area.scale_factor() as f32;
        let vw = (area.width() as f32 * scale) as i32;
        let vh = (area.height() as f32 * scale) as i32;
        unsafe {
            g.gl.viewport(0, 0, vw, vh);
            g.gl.clear_color(opt.ground[0], opt.ground[1], opt.ground[2], 1.0);
            g.gl.clear(glow::COLOR_BUFFER_BIT);
        }
        let Some(tex) = g.tex else { return };
        let p = me.params.borrow().clone();
        let (x, y, w, h) = self.image_rect();
        let (x, y, w, h) = (x * scale, y * scale, (w * scale).max(1.0), (h * scale).max(1.0));
        // GL's origin is bottom-left; zoom/pan just enlarges and shifts the viewport.
        unsafe { g.gl.viewport(x.round() as i32, (vh as f32 - y - h).round() as i32, w.round() as i32, h.round() as i32) };
        let ai = g.ai.map(|t| t.id);
        let gain = g.gain.as_ref().map(|(t, s)| (*t, s));
        g.program.draw(&g.gl, tex, w.round() as u32, h.round() as u32, &p, &opt, ai, gain, g.dn);
        if me.on_histogram.borrow().is_some() {
            let hist = histogram(g, tex, &p, &opt);
            area.attach_buffers();
            // Not borrowed while it runs (it may set a new one).
            let cb = me.on_histogram.take();
            if let Some(cb) = &cb {
                cb(hist);
            }
            if me.on_histogram.borrow().is_none() {
                me.on_histogram.replace(cb);
            }
        }
    }
}

fn gray_rgba(g: &Gray) -> Rgba {
    g.to_rgba()
}

fn histogram(g: &mut Gl, tex: Tex, p: &EditParams, opt: &DrawOptions) -> Histogram {
    unsafe {
        if g.hist.is_none() {
            let t = g.gl.create_texture().expect("texture");
            g.gl.bind_texture(glow::TEXTURE_2D, Some(t));
            g.gl.tex_image_2d(glow::TEXTURE_2D, 0, glow::RGBA8 as i32, HIST as i32, HIST as i32, 0, glow::RGBA, glow::UNSIGNED_BYTE, glow::PixelUnpackData::Slice(None));
            let f = g.gl.create_framebuffer().expect("framebuffer");
            g.gl.bind_framebuffer(glow::FRAMEBUFFER, Some(f));
            g.gl.framebuffer_texture_2d(glow::FRAMEBUFFER, glow::COLOR_ATTACHMENT0, glow::TEXTURE_2D, Some(t), 0);
            g.hist = Some((f, t));
        }
        let (f, _) = g.hist.unwrap();
        g.gl.bind_framebuffer(glow::FRAMEBUFFER, Some(f));
        g.gl.viewport(0, 0, HIST as i32, HIST as i32);
        let o = DrawOptions { show_mask: -1, ignore_crop: false, viz_hdr: false, ..*opt };
        let ai = g.ai.map(|t| t.id);
        let gain = g.gain.as_ref().map(|(t, s)| (*t, s));
        g.program.draw(&g.gl, tex, HIST, HIST, p, &o, ai, gain, g.dn);
        let mut buf = vec![0u8; (HIST * HIST * 4) as usize];
        g.gl.pixel_store_i32(glow::PACK_ALIGNMENT, 1);
        g.gl.read_pixels(0, 0, HIST as i32, HIST as i32, glow::RGBA, glow::UNSIGNED_BYTE, glow::PixelPackData::Slice(Some(&mut buf)));
        let mut h = Histogram { r: vec![0; 64], g: vec![0; 64], b: vec![0; 64], l: vec![0; 64] };
        for px in buf.chunks_exact(4) {
            let (r, gg, b) = (px[0] as usize, px[1] as usize, px[2] as usize);
            h.r[r >> 2] += 1;
            h.g[gg >> 2] += 1;
            h.b[b >> 2] += 1;
            h.l[((r * 54 + gg * 183 + b * 19) >> 8) >> 2] += 1;
        }
        h
    }
}
