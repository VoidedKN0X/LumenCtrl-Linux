// SPDX-License-Identifier: GPL-3.0-only
//! Plain in-memory pictures shared by every part of LumenCtrl: decoders, the AI models, object
//! removal, HDR merge, the GL renderer and the encoders all pass these around.

/// 8-bit RGBA, row-major, no padding (straight alpha; photos are opaque).
#[derive(Clone, Default, Debug)]
pub struct Rgba {
    pub w: u32,
    pub h: u32,
    pub px: Vec<u8>,
}

/// 8-bit single channel (masks, gain maps), row-major, no padding.
#[derive(Clone, Default, Debug)]
pub struct Gray {
    pub w: u32,
    pub h: u32,
    pub px: Vec<u8>,
}

impl Rgba {
    pub fn new(w: u32, h: u32) -> Self {
        Self { w, h, px: vec![0; w as usize * h as usize * 4] }
    }
    pub fn filled(w: u32, h: u32, c: [u8; 4]) -> Self {
        let mut px = Vec::with_capacity(w as usize * h as usize * 4);
        for _ in 0..(w as usize * h as usize) {
            px.extend_from_slice(&c);
        }
        Self { w, h, px }
    }
    #[inline]
    pub fn get(&self, x: u32, y: u32) -> [u8; 4] {
        let i = (y as usize * self.w as usize + x as usize) * 4;
        [self.px[i], self.px[i + 1], self.px[i + 2], self.px[i + 3]]
    }
    #[inline]
    pub fn put(&mut self, x: u32, y: u32, c: [u8; 4]) {
        let i = (y as usize * self.w as usize + x as usize) * 4;
        self.px[i..i + 4].copy_from_slice(&c);
    }
    pub fn long_edge(&self) -> u32 {
        self.w.max(self.h)
    }

    /// Bilinear sample at pixel-centre coordinates (clamped to the edges).
    pub fn sample(&self, x: f32, y: f32) -> [f32; 4] {
        let x = (x - 0.5).clamp(0.0, (self.w - 1) as f32);
        let y = (y - 0.5).clamp(0.0, (self.h - 1) as f32);
        let x0 = x.floor() as u32;
        let y0 = y.floor() as u32;
        let x1 = (x0 + 1).min(self.w - 1);
        let y1 = (y0 + 1).min(self.h - 1);
        let fx = x - x0 as f32;
        let fy = y - y0 as f32;
        let a = self.get(x0, y0);
        let b = self.get(x1, y0);
        let c = self.get(x0, y1);
        let d = self.get(x1, y1);
        let mut out = [0f32; 4];
        for k in 0..4 {
            let top = a[k] as f32 * (1.0 - fx) + b[k] as f32 * fx;
            let bot = c[k] as f32 * (1.0 - fx) + d[k] as f32 * fx;
            out[k] = top * (1.0 - fy) + bot * fy;
        }
        out
    }

    /// Scaled copy: box-filtered when shrinking, bilinear when growing.
    pub fn resized(&self, w: u32, h: u32) -> Rgba {
        let w = w.max(1);
        let h = h.max(1);
        if w == self.w && h == self.h {
            return self.clone();
        }
        let mut out = Rgba::new(w, h);
        let sx = self.w as f32 / w as f32;
        let sy = self.h as f32 / h as f32;
        if sx <= 1.0 && sy <= 1.0 {
            for y in 0..h {
                for x in 0..w {
                    let s = self.sample((x as f32 + 0.5) * sx, (y as f32 + 0.5) * sy);
                    out.put(x, y, [s[0].round() as u8, s[1].round() as u8, s[2].round() as u8, s[3].round() as u8]);
                }
            }
            return out;
        }
        // Area average over the source footprint of each output pixel.
        for y in 0..h {
            let y0 = (y as f32 * sy) as u32;
            let y1 = (((y + 1) as f32 * sy).ceil() as u32).clamp(y0 + 1, self.h);
            for x in 0..w {
                let x0 = (x as f32 * sx) as u32;
                let x1 = (((x + 1) as f32 * sx).ceil() as u32).clamp(x0 + 1, self.w);
                let mut acc = [0u32; 4];
                for yy in y0..y1 {
                    let row = yy as usize * self.w as usize;
                    for xx in x0..x1 {
                        let i = (row + xx as usize) * 4;
                        for k in 0..4 {
                            acc[k] += self.px[i + k] as u32;
                        }
                    }
                }
                let n = ((y1 - y0) * (x1 - x0)).max(1);
                out.put(x, y, [(acc[0] / n) as u8, (acc[1] / n) as u8, (acc[2] / n) as u8, (acc[3] / n) as u8]);
            }
        }
        out
    }

    /// A copy whose long edge is at most `max` pixels.
    pub fn fit(&self, max: u32) -> Rgba {
        let le = self.long_edge();
        if le <= max {
            return self.clone();
        }
        let s = max as f32 / le as f32;
        self.resized(((self.w as f32 * s).round() as u32).max(1), ((self.h as f32 * s).round() as u32).max(1))
    }

    /// Rotated by quarter turns clockwise, then optionally mirrored left-right (EXIF orientation).
    pub fn oriented(&self, exif_orientation: u32) -> Rgba {
        let (turns, flip) = match exif_orientation {
            2 => (0, true),
            3 => (2, false),
            4 => (2, true),
            5 => (1, true),
            6 => (1, false),
            7 => (3, true),
            8 => (3, false),
            _ => (0, false),
        };
        let mut img = self.clone();
        for _ in 0..turns {
            img = img.rotated_cw();
        }
        if flip {
            img = img.flipped_h();
        }
        img
    }

    pub fn rotated_cw(&self) -> Rgba {
        let mut out = Rgba::new(self.h, self.w);
        for y in 0..self.h {
            for x in 0..self.w {
                out.put(self.h - 1 - y, x, self.get(x, y));
            }
        }
        out
    }

    pub fn flipped_h(&self) -> Rgba {
        let mut out = Rgba::new(self.w, self.h);
        for y in 0..self.h {
            for x in 0..self.w {
                out.put(self.w - 1 - x, y, self.get(x, y));
            }
        }
        out
    }

    pub fn to_texture(&self) -> gtk::gdk::Texture {
        let bytes = gtk::glib::Bytes::from(&self.px[..]);
        gtk::gdk::MemoryTexture::new(self.w as i32, self.h as i32, gtk::gdk::MemoryFormat::R8g8b8a8, &bytes, self.w as usize * 4).into()
    }

    pub fn from_texture(t: &gtk::gdk::Texture) -> Rgba {
        let mut d = gtk::gdk::TextureDownloader::new(t);
        d.set_format(gtk::gdk::MemoryFormat::R8g8b8a8);
        let (bytes, stride) = d.download_bytes();
        use gtk::prelude::TextureExt;
        let w = t.width() as u32;
        let h = t.height() as u32;
        let mut px = Vec::with_capacity(w as usize * h as usize * 4);
        for y in 0..h as usize {
            px.extend_from_slice(&bytes[y * stride..y * stride + w as usize * 4]);
        }
        Rgba { w, h, px }
    }
}

impl Gray {
    pub fn new(w: u32, h: u32) -> Self {
        Self { w, h, px: vec![0; w as usize * h as usize] }
    }
    #[inline]
    pub fn get(&self, x: u32, y: u32) -> u8 {
        self.px[y as usize * self.w as usize + x as usize]
    }
    #[inline]
    pub fn put(&mut self, x: u32, y: u32, v: u8) {
        self.px[y as usize * self.w as usize + x as usize] = v;
    }
    pub fn to_rgba(&self) -> Rgba {
        let mut px = Vec::with_capacity(self.px.len() * 4);
        for &v in &self.px {
            px.extend_from_slice(&[v, v, v, 255]);
        }
        Rgba { w: self.w, h: self.h, px }
    }
    /// Bilinear resize.
    pub fn resized(&self, w: u32, h: u32) -> Gray {
        let rgba = self.to_rgba().resized(w, h);
        Gray { w: rgba.w, h: rgba.h, px: rgba.px.chunks_exact(4).map(|c| c[0]).collect() }
    }
}
