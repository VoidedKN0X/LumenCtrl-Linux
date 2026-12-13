// SPDX-License-Identifier: GPL-3.0-only
//! The compiled develop shader, a full-screen quad and the curve LUT (render/EditProgram.kt).
//! One instance per GL context: the live preview's GtkGLArea and the off-screen renderer each
//! have their own.

use std::collections::HashMap;

use glow::HasContext;

use crate::img::{Gray, Rgba};
use crate::model::params::{EditParams, Group, MASK_ADJ, MAX_MASKS, MAX_SPOTS, MaskType, PARAMS, Param};
use crate::render::{curve_lut, geometry};

pub const VERTEX: &str = "#version 300 es
layout(location = 0) in vec2 aPos;
uniform float u_flipY;
out vec2 vUv;
void main() {
    vUv = aPos * 0.5 + 0.5;
    if (u_flipY > 0.5) vUv.y = 1.0 - vUv.y;
    gl_Position = vec4(aPos, 0.0, 1.0);
}
";

/// The fragment shader with its #defines generated from the Param list, so names stay in sync.
pub fn fragment() -> String {
    let mut s = String::from("#version 300 es\nprecision highp float;\nprecision highp int;\n");
    for (i, p) in PARAMS.iter().enumerate() {
        s += &format!("#define P_{} u_p[{}].{}\n", p.key, i / 4, &"xyzw"[i % 4..i % 4 + 1]);
    }
    s += &format!("#define IDX_HUE {}\n", Param::HueRed as usize);
    s += &format!("#define IDX_SAT {}\n", Param::SatRed as usize);
    s += &format!("#define IDX_LUM {}\n", Param::LumRed as usize);
    s += &format!("#define NP {}\n", Param::packed_vec4());
    s += &format!("#define MAXM {MAX_MASKS}\n#define MAXS {MAX_SPOTS}\n");
    s += include_str!("develop.frag");
    s
}

/// Options for one draw call.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct DrawOptions {
    pub before: bool,
    pub flip_y: bool,
    /// Show the whole frame (crop tool) instead of the cropped result.
    pub ignore_crop: bool,
    /// Index of a mask to tint red, or -1.
    pub show_mask: i32,
    /// Letterbox / out-of-frame color, RGB 0..1.
    pub ground: [f32; 3],
    /// 0 = SDR image, 1 = HDR gain map (for Ultra HDR export / HDR view).
    pub out_mode: i32,
    /// Tint areas that go brighter than SDR white.
    pub viz_hdr: bool,
}

impl Default for DrawOptions {
    fn default() -> Self {
        DrawOptions { before: false, flip_y: false, ignore_crop: false, show_mask: -1, ground: [0.06, 0.06, 0.07], out_mode: 0, viz_hdr: false }
    }
}

/// An Ultra HDR source's gain map parameters (render/Hdr.kt SourceGain), averaged to one channel.
/// Per pixel, HDR = (SDR + eps_sdr) * 2^mix(log_min, log_max, gm^(1/gamma)) - eps_hdr.
#[derive(Clone, Debug)]
pub struct SourceGain {
    pub contents: Gray,
    pub log_min: f32,
    pub log_max: f32,
    pub gamma: f32,
    pub eps_sdr: f32,
    pub eps_hdr: f32,
    /// Display brightness ratio at which the photo shows its full HDR.
    pub full_ratio: f32,
}

/// A texture with its size.
#[derive(Clone, Copy, Debug)]
pub struct Tex {
    pub id: glow::Texture,
    pub w: u32,
    pub h: u32,
}

impl Tex {
    pub fn delete(self, gl: &glow::Context) {
        unsafe { gl.delete_texture(self.id) };
    }
}

pub struct EditProgram {
    program: glow::Program,
    vbo: glow::Buffer,
    vao: glow::VertexArray,
    lut_tex: glow::Texture,
    lut_sig: Option<String>,
    black_tex: glow::Texture,
    lut_tex3d: Option<glow::Texture>,
    lut_loaded: Option<String>,
    dummy_tex3d: Option<glow::Texture>,
    locations: HashMap<&'static str, Option<glow::UniformLocation>>,
}

fn param_tex(gl: &glow::Context, target: u32, filter_min: u32) {
    unsafe {
        gl.tex_parameter_i32(target, glow::TEXTURE_MIN_FILTER, filter_min as i32);
        gl.tex_parameter_i32(target, glow::TEXTURE_MAG_FILTER, if filter_min == glow::NEAREST { glow::NEAREST } else { glow::LINEAR } as i32);
        gl.tex_parameter_i32(target, glow::TEXTURE_WRAP_S, glow::CLAMP_TO_EDGE as i32);
        gl.tex_parameter_i32(target, glow::TEXTURE_WRAP_T, glow::CLAMP_TO_EDGE as i32);
        if target == glow::TEXTURE_3D {
            gl.tex_parameter_i32(target, glow::TEXTURE_WRAP_R, glow::CLAMP_TO_EDGE as i32);
        }
    }
}

/// f32 -> IEEE half float bits (round to nearest).
fn half(v: f32) -> u16 {
    let x = v.to_bits();
    let sign = ((x >> 16) & 0x8000) as u16;
    let exp = ((x >> 23) & 0xff) as i32 - 127 + 15;
    let mant = x & 0x7f_ffff;
    if exp <= 0 {
        if exp < -10 {
            return sign;
        }
        let m = (mant | 0x80_0000) >> (1 - exp);
        return sign | ((m + 0x1000) >> 13) as u16;
    }
    if exp >= 31 {
        return sign | 0x7c00;
    }
    let h = sign as u32 | ((exp as u32) << 10) | (mant >> 13);
    // round
    (h + ((mant >> 12) & 1)) as u16
}

impl EditProgram {
    pub fn new(gl: &glow::Context) -> Result<EditProgram, String> {
        unsafe {
            let program = link(gl, VERTEX, &fragment())?;
            let quad: [f32; 8] = [-1.0, -1.0, 1.0, -1.0, -1.0, 1.0, 1.0, 1.0];
            let bytes: Vec<u8> = quad.iter().flat_map(|f| f.to_ne_bytes()).collect();
            let vao = gl.create_vertex_array()?;
            gl.bind_vertex_array(Some(vao));
            let vbo = gl.create_buffer()?;
            gl.bind_buffer(glow::ARRAY_BUFFER, Some(vbo));
            gl.buffer_data_u8_slice(glow::ARRAY_BUFFER, &bytes, glow::STATIC_DRAW);
            gl.enable_vertex_attrib_array(0);
            gl.vertex_attrib_pointer_f32(0, 2, glow::FLOAT, false, 0, 0);
            gl.bind_vertex_array(None);
            let lut_tex = gl.create_texture()?;
            gl.bind_texture(glow::TEXTURE_2D, Some(lut_tex));
            param_tex(gl, glow::TEXTURE_2D, glow::LINEAR);
            let black_tex = gl.create_texture()?;
            gl.bind_texture(glow::TEXTURE_2D, Some(black_tex));
            gl.tex_image_2d(glow::TEXTURE_2D, 0, glow::RGBA8 as i32, 1, 1, 0, glow::RGBA, glow::UNSIGNED_BYTE, glow::PixelUnpackData::Slice(Some(&[0, 0, 0, 255])));
            param_tex(gl, glow::TEXTURE_2D, glow::NEAREST);
            let mut p = EditProgram {
                program,
                vbo,
                vao,
                lut_tex,
                lut_sig: None,
                black_tex,
                lut_tex3d: None,
                lut_loaded: None,
                dummy_tex3d: None,
                locations: HashMap::new(),
            };
            p.upload_lut(gl, &curve_lut::build(&EditParams::default()));
            Ok(p)
        }
    }

    fn upload_lut(&mut self, gl: &glow::Context, bytes: &[u8]) {
        unsafe {
            gl.bind_texture(glow::TEXTURE_2D, Some(self.lut_tex));
            gl.tex_image_2d(glow::TEXTURE_2D, 0, glow::RGBA8 as i32, 256, 1, 0, glow::RGBA, glow::UNSIGNED_BYTE, glow::PixelUnpackData::Slice(Some(bytes)));
        }
    }

    fn new_3d(gl: &glow::Context) -> glow::Texture {
        unsafe {
            let t = gl.create_texture().expect("texture");
            gl.bind_texture(glow::TEXTURE_3D, Some(t));
            param_tex(gl, glow::TEXTURE_3D, glow::LINEAR);
            t
        }
    }

    /// Uploads the LUT as RGBA16F (half floats keep smooth gradients; ES 3.0 filters them linearly).
    fn upload_lut3d(&mut self, gl: &glow::Context, lut: &crate::model::cube_lut::CubeLut) {
        let t = *self.lut_tex3d.get_or_insert_with(|| Self::new_3d(gl));
        let n = lut.size;
        let count = n * n * n;
        let mut buf = Vec::with_capacity(count * 8);
        let one = half(1.0).to_ne_bytes();
        for i in 0..count {
            for k in 0..3 {
                buf.extend_from_slice(&half(lut.data[i * 3 + k]).to_ne_bytes());
            }
            buf.extend_from_slice(&one);
        }
        unsafe {
            gl.bind_texture(glow::TEXTURE_3D, Some(t));
            gl.pixel_store_i32(glow::UNPACK_ALIGNMENT, 2);
            gl.tex_image_3d(glow::TEXTURE_3D, 0, glow::RGBA16F as i32, n as i32, n as i32, n as i32, 0, glow::RGBA, glow::HALF_FLOAT, glow::PixelUnpackData::Slice(Some(&buf)));
            gl.pixel_store_i32(glow::UNPACK_ALIGNMENT, 4);
        }
    }

    fn loc(&mut self, gl: &glow::Context, name: &'static str) -> Option<glow::UniformLocation> {
        let program = self.program;
        self.locations.entry(name).or_insert_with(|| unsafe { gl.get_uniform_location(program, name) }).clone()
    }

    /// Draws into the current viewport, which must be out_w x out_h.
    #[allow(clippy::too_many_arguments)]
    pub fn draw(
        &mut self,
        gl: &glow::Context,
        src: Tex,
        out_w: u32,
        out_h: u32,
        params: &EditParams,
        opt: &DrawOptions,
        // RGB atlas of AI masks (see edit/ai_atlas), or None.
        ai: Option<glow::Texture>,
        // The source photo's Ultra HDR gain map, if it has one.
        gain: Option<(Tex, &SourceGain)>,
        // AI-denoised base (mipmapped), or None.
        denoised: Option<Tex>,
    ) {
        let curve_on = curve_lut::is_active(params);
        if curve_on {
            let sig = curve_lut::signature(params);
            if self.lut_sig.as_deref() != Some(&sig) {
                self.upload_lut(gl, &curve_lut::build(params));
                self.lut_sig = Some(sig);
            }
        }
        // Texture unit 5: the 3D LUT. Always bound, so no two sampler types ever share a unit.
        let lut = params.lut.as_ref().filter(|_| params.get(Param::LutAmount) > 0.0).and_then(|id| crate::data::luts::get(id).map(|l| (id.clone(), l)));
        if let Some((id, l)) = &lut {
            if self.lut_loaded.as_deref() != Some(id) {
                self.upload_lut3d(gl, l);
                self.lut_loaded = Some(id.clone());
            }
        }
        if self.dummy_tex3d.is_none() {
            let t = Self::new_3d(gl);
            unsafe {
                gl.tex_image_3d(glow::TEXTURE_3D, 0, glow::RGBA8 as i32, 1, 1, 1, 0, glow::RGBA, glow::UNSIGNED_BYTE, glow::PixelUnpackData::Slice(Some(&[0, 0, 0, 255])));
            }
            self.dummy_tex3d = Some(t);
        }
        let l = |s: &mut Self, n: &'static str| s.loc(gl, n);
        unsafe {
            gl.use_program(Some(self.program));
            gl.active_texture(glow::TEXTURE0);
            gl.bind_texture(glow::TEXTURE_2D, Some(src.id));
            gl.uniform_1_i32(l(self, "u_tex").as_ref(), 0);
            gl.active_texture(glow::TEXTURE1);
            gl.bind_texture(glow::TEXTURE_2D, Some(self.lut_tex));
            gl.uniform_1_i32(l(self, "u_lut").as_ref(), 1);
            gl.active_texture(glow::TEXTURE2);
            gl.bind_texture(glow::TEXTURE_2D, Some(ai.unwrap_or(self.black_tex)));
            gl.uniform_1_i32(l(self, "u_ai").as_ref(), 2);
            gl.active_texture(glow::TEXTURE3);
            gl.bind_texture(glow::TEXTURE_2D, Some(gain.map(|g| g.0.id).unwrap_or(self.black_tex)));
            gl.uniform_1_i32(l(self, "u_gain").as_ref(), 3);
            gl.active_texture(glow::TEXTURE4);
            gl.bind_texture(glow::TEXTURE_2D, Some(denoised.map(|d| d.id).unwrap_or(self.black_tex)));
            gl.uniform_1_i32(l(self, "u_dn").as_ref(), 4);
            gl.uniform_1_i32(l(self, "u_dnOn").as_ref(), denoised.is_some() as i32);
            if let Some(d) = denoised {
                let ratio = src.w.max(src.h) as f32 / d.w.max(d.h) as f32;
                gl.uniform_1_f32(l(self, "u_dnLod").as_ref(), ratio.log2());
            }
            gl.active_texture(glow::TEXTURE5);
            gl.bind_texture(glow::TEXTURE_3D, if lut.is_some() { self.lut_tex3d } else { self.dummy_tex3d });
            gl.uniform_1_i32(l(self, "u_lut3d").as_ref(), 5);
            gl.uniform_1_i32(l(self, "u_lutOn").as_ref(), lut.is_some() as i32);
            if let Some((_, lt)) = &lut {
                let (mn, mx) = (lt.domain_min, lt.domain_max);
                gl.uniform_3_f32(l(self, "u_lutMin").as_ref(), mn[0], mn[1], mn[2]);
                gl.uniform_3_f32(l(self, "u_lutScale").as_ref(), 1.0 / (mx[0] - mn[0]), 1.0 / (mx[1] - mn[1]), 1.0 / (mx[2] - mn[2]));
                gl.uniform_1_f32(l(self, "u_lutN").as_ref(), lt.size as f32);
            }
            gl.active_texture(glow::TEXTURE0);
            gl.uniform_1_i32(l(self, "u_gainOn").as_ref(), gain.is_some() as i32);
            if let Some((_, g)) = gain {
                gl.uniform_3_f32(l(self, "u_gainParams").as_ref(), g.log_min, g.log_max, g.gamma);
                gl.uniform_2_f32(l(self, "u_gainEps").as_ref(), g.eps_sdr, g.eps_hdr);
            }
            gl.uniform_1_i32(l(self, "u_outMode").as_ref(), opt.out_mode);
            gl.uniform_1_i32(l(self, "u_vizHdr").as_ref(), opt.viz_hdr as i32);
            gl.uniform_2_f32(l(self, "u_texSize").as_ref(), src.w as f32, src.h as f32);
            gl.uniform_2_f32(l(self, "u_outSize").as_ref(), out_w as f32, out_h as f32);
            let h = geometry::output_to_source(params, src.w, src.h, opt.ignore_crop);
            // Row-major on our side; GL wants column-major.
            let ht = [h[0], h[3], h[6], h[1], h[4], h[7], h[2], h[5], h[8]];
            gl.uniform_matrix_3_f32_slice(l(self, "u_H").as_ref(), false, &ht);
            gl.uniform_1_f32(l(self, "u_before").as_ref(), if opt.before { 1.0 } else { 0.0 });
            gl.uniform_1_f32(l(self, "u_flipY").as_ref(), if opt.flip_y { 1.0 } else { 0.0 });
            gl.uniform_3_f32(l(self, "u_ground").as_ref(), opt.ground[0], opt.ground[1], opt.ground[2]);
            gl.uniform_1_i32(l(self, "u_curveOn").as_ref(), curve_on as i32);
            let mix_on = Param::ALL.iter().any(|&p| p.info().group == Group::Mixer && params.get(p) != 0.0);
            gl.uniform_1_i32(l(self, "u_mixOn").as_ref(), mix_on as i32);

            let mut packed = vec![0f32; Param::packed_vec4() * 4];
            for (i, &p) in Param::ALL.iter().enumerate() {
                packed[i] = params.get(p);
            }
            gl.uniform_4_f32_slice(l(self, "u_p").as_ref(), &packed);

            let masks = &params.masks[..params.masks.len().min(MAX_MASKS)];
            let mut mask_buf = vec![0f32; MAX_MASKS * 5 * 4];
            let mut ai_channel = 0;
            for (i, m) in masks.iter().enumerate() {
                let b = i * 20;
                mask_buf[b] = m.x1;
                mask_buf[b + 1] = m.y1;
                mask_buf[b + 2] = m.x2;
                mask_buf[b + 3] = m.y2;
                if m.kind == MaskType::Ai {
                    // AI masks read their own channel of the atlas; beyond 3 they read black.
                    mask_buf[b] = if ai_channel < 3 && ai.is_some() { ai_channel as f32 } else { 0.0 };
                    if ai_channel >= 3 || ai.is_none() {
                        mask_buf[b + 7] = 0.0;
                    }
                    ai_channel += 1;
                }
                mask_buf[b + 4] = MaskType::ALL.iter().position(|&t| t == m.kind).unwrap_or(0) as f32;
                mask_buf[b + 5] = m.feather;
                mask_buf[b + 6] = if m.invert { 1.0 } else { 0.0 };
                for k in 0..MASK_ADJ.len() {
                    mask_buf[b + 8 + k] = m.get(k);
                }
            }
            gl.uniform_1_i32(l(self, "u_maskCount").as_ref(), masks.len() as i32);
            gl.uniform_4_f32_slice(l(self, "u_mask").as_ref(), &mask_buf);
            gl.uniform_1_i32(l(self, "u_showMask").as_ref(), opt.show_mask);

            let spots = &params.spots[..params.spots.len().min(MAX_SPOTS)];
            let mut spot_buf = vec![0f32; MAX_SPOTS * 2 * 4];
            for (i, s) in spots.iter().enumerate() {
                let b = i * 8;
                spot_buf[b..b + 8].copy_from_slice(&[s.tx, s.ty, s.sx, s.sy, s.radius, s.feather, s.opacity, if s.clone { 1.0 } else { 0.0 }]);
            }
            gl.uniform_1_i32(l(self, "u_spotCount").as_ref(), spots.len() as i32);
            gl.uniform_4_f32_slice(l(self, "u_spot").as_ref(), &spot_buf);

            gl.bind_vertex_array(Some(self.vao));
            gl.draw_arrays(glow::TRIANGLE_STRIP, 0, 4);
            gl.bind_vertex_array(None);
        }
    }

    pub fn release(&mut self, gl: &glow::Context) {
        unsafe {
            gl.delete_program(self.program);
            gl.delete_buffer(self.vbo);
            gl.delete_vertex_array(self.vao);
            gl.delete_texture(self.lut_tex);
            gl.delete_texture(self.black_tex);
            if let Some(t) = self.lut_tex3d.take() {
                gl.delete_texture(t);
            }
            if let Some(t) = self.dummy_tex3d.take() {
                gl.delete_texture(t);
            }
        }
        self.lut_loaded = None;
        self.locations.clear();
    }
}

/// Uploads with a full mip chain, which the shader samples for blurs and detail bands.
pub fn upload_texture(gl: &glow::Context, img: &Rgba) -> Tex {
    unsafe {
        let t = gl.create_texture().expect("texture");
        gl.bind_texture(glow::TEXTURE_2D, Some(t));
        param_tex(gl, glow::TEXTURE_2D, glow::LINEAR_MIPMAP_LINEAR);
        gl.pixel_store_i32(glow::UNPACK_ALIGNMENT, 1);
        gl.tex_image_2d(glow::TEXTURE_2D, 0, glow::RGBA8 as i32, img.w as i32, img.h as i32, 0, glow::RGBA, glow::UNSIGNED_BYTE, glow::PixelUnpackData::Slice(Some(&img.px)));
        gl.generate_mipmap(glow::TEXTURE_2D);
        Tex { id: t, w: img.w, h: img.h }
    }
}

/// Mask atlas / gain map: linear filtering, no mips.
pub fn upload_mask_texture(gl: &glow::Context, img: &Rgba) -> Tex {
    unsafe {
        let t = gl.create_texture().expect("texture");
        gl.bind_texture(glow::TEXTURE_2D, Some(t));
        param_tex(gl, glow::TEXTURE_2D, glow::LINEAR);
        gl.pixel_store_i32(glow::UNPACK_ALIGNMENT, 1);
        gl.tex_image_2d(glow::TEXTURE_2D, 0, glow::RGBA8 as i32, img.w as i32, img.h as i32, 0, glow::RGBA, glow::UNSIGNED_BYTE, glow::PixelUnpackData::Slice(Some(&img.px)));
        Tex { id: t, w: img.w, h: img.h }
    }
}

unsafe fn compile(gl: &glow::Context, kind: u32, src: &str) -> Result<glow::Shader, String> {
    unsafe {
        let s = gl.create_shader(kind)?;
        gl.shader_source(s, src);
        gl.compile_shader(s);
        if !gl.get_shader_compile_status(s) {
            let log = gl.get_shader_info_log(s);
            gl.delete_shader(s);
            return Err(format!("Shader compile failed: {log}"));
        }
        Ok(s)
    }
}

unsafe fn link(gl: &glow::Context, vs: &str, fs: &str) -> Result<glow::Program, String> {
    unsafe {
        let v = compile(gl, glow::VERTEX_SHADER, vs)?;
        let f = compile(gl, glow::FRAGMENT_SHADER, fs)?;
        let p = gl.create_program()?;
        gl.attach_shader(p, v);
        gl.attach_shader(p, f);
        gl.bind_attrib_location(p, 0, "aPos");
        gl.link_program(p);
        gl.delete_shader(v);
        gl.delete_shader(f);
        if !gl.get_program_link_status(p) {
            let log = gl.get_program_info_log(p);
            gl.delete_program(p);
            return Err(format!("Program link failed: {log}"));
        }
        Ok(p)
    }
}
