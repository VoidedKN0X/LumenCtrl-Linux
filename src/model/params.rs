// SPDX-License-Identifier: GPL-3.0-only
//! The edit model (model/EditParams.kt, model/Local.kt): every slider, the non-destructive edit
//! sidecar (`<id>.json`, format "lumen-edit" version 2, the same file the Android app writes),
//! crop, curves, local masks, heal spots, video settings and object removals.

use serde_json::{Map, Value, json};
use std::collections::BTreeMap;

use crate::model::overlay::Overlay;

pub const MAX_MASKS: usize = 8;
pub const MAX_SPOTS: usize = 24;
pub const MAX_REMOVALS: usize = 24;

/// Edit panel groups, in the order the editor shows them.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash)]
pub enum Group {
    Light,
    Curve,
    Color,
    Mixer,
    Grading,
    Effects,
    Detail,
    Optics,
    Blur,
    Geometry,
}

impl Group {
    pub const ALL: [Group; 10] = [Group::Light, Group::Curve, Group::Color, Group::Mixer, Group::Grading, Group::Effects, Group::Detail, Group::Optics, Group::Blur, Group::Geometry];
    /// English label; show it through `crate::i18n::t`.
    pub fn label(self) -> &'static str {
        match self {
            Group::Light => "Light",
            Group::Curve => "Curve",
            Group::Color => "Colour",
            Group::Mixer => "Mixer",
            Group::Grading => "Grading",
            Group::Effects => "Effects",
            Group::Detail => "Detail",
            Group::Optics => "Optics",
            Group::Blur => "Blur",
            Group::Geometry => "Geometry",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Fmt {
    Signed,
    Percent,
    Ev,
    Degrees,
    Hue,
    Scale,
    Stops,
}

/// The eight color-mixer bands: English label, hue centre (degrees), swatch (0xRRGGBB).
pub const MIX_BANDS: [(&str, f32, u32); 8] = [
    ("Red", 0.0, 0xE5484D),
    ("Orange", 30.0, 0xF08A3C),
    ("Yellow", 60.0, 0xF2D34B),
    ("Green", 120.0, 0x4CC46A),
    ("Aqua", 180.0, 0x3FC8D4),
    ("Blue", 225.0, 0x4F7CF0),
    ("Purple", 270.0, 0x9B6BF2),
    ("Magenta", 315.0, 0xE15AC4),
];

pub struct ParamInfo {
    pub key: &'static str,
    /// English label and section; show them through `crate::i18n::t`.
    pub label: &'static str,
    pub group: Group,
    pub section: &'static str,
    pub min: f32,
    pub max: f32,
    pub default: f32,
    pub fmt: Fmt,
    /// Shown as a slider in its group's panel.
    pub ui: bool,
}

macro_rules! params {
    ($($name:ident, $key:literal, $label:literal, $group:ident, $section:literal, $min:expr, $max:expr, $def:expr, $fmt:ident, $ui:expr;)*) => {
        /// Every global slider. The order is the GPU packing order: the shader reads param i from
        /// u_p[i/4][i%4] through generated #defines (P_<key>). Keys are also the sidecar JSON keys.
        #[derive(Clone, Copy, PartialEq, Eq, Debug, Hash, PartialOrd, Ord)]
        #[repr(usize)]
        pub enum Param { $($name),* }
        pub const PARAMS: &[ParamInfo] = &[
            $(ParamInfo { key: $key, label: $label, group: Group::$group, section: $section, min: $min, max: $max, default: $def, fmt: Fmt::$fmt, ui: $ui }),*
        ];
        impl Param {
            pub const ALL: &'static [Param] = &[$(Param::$name),*];
        }
    };
}

params! {
    Exposure, "exposure", "Exposure", Light, "Tone", -5.0, 5.0, 0.0, Ev, true;
    Contrast, "contrast", "Contrast", Light, "Tone", -1.0, 1.0, 0.0, Signed, true;
    Highlights, "highlights", "Highlights", Light, "Tone", -1.0, 1.0, 0.0, Signed, true;
    Shadows, "shadows", "Shadows", Light, "Tone", -1.0, 1.0, 0.0, Signed, true;
    Whites, "whites", "Whites", Light, "Tone", -1.0, 1.0, 0.0, Signed, true;
    Blacks, "blacks", "Blacks", Light, "Tone", -1.0, 1.0, 0.0, Signed, true;
    HdrOn, "hdr", "HDR", Light, "HDR", 0.0, 1.0, 0.0, Signed, false;
    HdrLimit, "hdrLimit", "HDR limit", Light, "HDR", 0.5, 3.0, 2.0, Stops, true;
    HdrBoost, "hdrBoost", "Highlight boost", Light, "HDR", 0.0, 1.0, 0.6, Percent, true;
    SdrHighlights, "sdrHighlights", "SDR highlights", Light, "HDR", -1.0, 1.0, 0.0, Signed, true;
    CurveHighlights, "curveHighlights", "Highlights", Curve, "Parametric", -1.0, 1.0, 0.0, Signed, true;
    CurveLights, "curveLights", "Lights", Curve, "Parametric", -1.0, 1.0, 0.0, Signed, true;
    CurveDarks, "curveDarks", "Darks", Curve, "Parametric", -1.0, 1.0, 0.0, Signed, true;
    CurveShadows, "curveShadows", "Shadows", Curve, "Parametric", -1.0, 1.0, 0.0, Signed, true;
    Temperature, "temperature", "Temperature", Color, "White balance", -1.0, 1.0, 0.0, Signed, true;
    Tint, "tint", "Tint", Color, "White balance", -1.0, 1.0, 0.0, Signed, true;
    Vibrance, "vibrance", "Vibrance", Color, "Presence", -1.0, 1.0, 0.0, Signed, true;
    Saturation, "saturation", "Saturation", Color, "Presence", -1.0, 1.0, 0.0, Signed, true;
    HueRed, "hueRed", "Hue", Mixer, "Red", -1.0, 1.0, 0.0, Signed, true;
    HueOrange, "hueOrange", "Hue", Mixer, "Orange", -1.0, 1.0, 0.0, Signed, true;
    HueYellow, "hueYellow", "Hue", Mixer, "Yellow", -1.0, 1.0, 0.0, Signed, true;
    HueGreen, "hueGreen", "Hue", Mixer, "Green", -1.0, 1.0, 0.0, Signed, true;
    HueAqua, "hueAqua", "Hue", Mixer, "Aqua", -1.0, 1.0, 0.0, Signed, true;
    HueBlue, "hueBlue", "Hue", Mixer, "Blue", -1.0, 1.0, 0.0, Signed, true;
    HuePurple, "huePurple", "Hue", Mixer, "Purple", -1.0, 1.0, 0.0, Signed, true;
    HueMagenta, "hueMagenta", "Hue", Mixer, "Magenta", -1.0, 1.0, 0.0, Signed, true;
    SatRed, "satRed", "Saturation", Mixer, "Red", -1.0, 1.0, 0.0, Signed, true;
    SatOrange, "satOrange", "Saturation", Mixer, "Orange", -1.0, 1.0, 0.0, Signed, true;
    SatYellow, "satYellow", "Saturation", Mixer, "Yellow", -1.0, 1.0, 0.0, Signed, true;
    SatGreen, "satGreen", "Saturation", Mixer, "Green", -1.0, 1.0, 0.0, Signed, true;
    SatAqua, "satAqua", "Saturation", Mixer, "Aqua", -1.0, 1.0, 0.0, Signed, true;
    SatBlue, "satBlue", "Saturation", Mixer, "Blue", -1.0, 1.0, 0.0, Signed, true;
    SatPurple, "satPurple", "Saturation", Mixer, "Purple", -1.0, 1.0, 0.0, Signed, true;
    SatMagenta, "satMagenta", "Saturation", Mixer, "Magenta", -1.0, 1.0, 0.0, Signed, true;
    LumRed, "lumRed", "Luminance", Mixer, "Red", -1.0, 1.0, 0.0, Signed, true;
    LumOrange, "lumOrange", "Luminance", Mixer, "Orange", -1.0, 1.0, 0.0, Signed, true;
    LumYellow, "lumYellow", "Luminance", Mixer, "Yellow", -1.0, 1.0, 0.0, Signed, true;
    LumGreen, "lumGreen", "Luminance", Mixer, "Green", -1.0, 1.0, 0.0, Signed, true;
    LumAqua, "lumAqua", "Luminance", Mixer, "Aqua", -1.0, 1.0, 0.0, Signed, true;
    LumBlue, "lumBlue", "Luminance", Mixer, "Blue", -1.0, 1.0, 0.0, Signed, true;
    LumPurple, "lumPurple", "Luminance", Mixer, "Purple", -1.0, 1.0, 0.0, Signed, true;
    LumMagenta, "lumMagenta", "Luminance", Mixer, "Magenta", -1.0, 1.0, 0.0, Signed, true;
    ShadowHue, "shadowHue", "Hue", Grading, "Shadows", 0.0, 360.0, 220.0, Hue, true;
    ShadowSat, "shadowSat", "Saturation", Grading, "Shadows", 0.0, 1.0, 0.0, Percent, true;
    ShadowLum, "shadowLum", "Luminance", Grading, "Shadows", -1.0, 1.0, 0.0, Signed, true;
    MidHue, "midHue", "Hue", Grading, "Midtones", 0.0, 360.0, 30.0, Hue, true;
    MidSat, "midSat", "Saturation", Grading, "Midtones", 0.0, 1.0, 0.0, Percent, true;
    MidLum, "midLum", "Luminance", Grading, "Midtones", -1.0, 1.0, 0.0, Signed, true;
    HighlightHue, "highlightHue", "Hue", Grading, "Highlights", 0.0, 360.0, 40.0, Hue, true;
    HighlightSat, "highlightSat", "Saturation", Grading, "Highlights", 0.0, 1.0, 0.0, Percent, true;
    HighlightLum, "highlightLum", "Luminance", Grading, "Highlights", -1.0, 1.0, 0.0, Signed, true;
    GlobalHue, "globalHue", "Hue", Grading, "Global", 0.0, 360.0, 0.0, Hue, true;
    GlobalSat, "globalSat", "Saturation", Grading, "Global", 0.0, 1.0, 0.0, Percent, true;
    GlobalLum, "globalLum", "Luminance", Grading, "Global", -1.0, 1.0, 0.0, Signed, true;
    GradeBlending, "gradeBlending", "Blending", Grading, "Mix", 0.0, 1.0, 0.5, Percent, true;
    GradeBalance, "gradeBalance", "Balance", Grading, "Mix", -1.0, 1.0, 0.0, Signed, true;
    Texture, "texture", "Texture", Effects, "Presence", -1.0, 1.0, 0.0, Signed, true;
    Clarity, "clarity", "Clarity", Effects, "Presence", -1.0, 1.0, 0.0, Signed, true;
    Dehaze, "dehaze", "Dehaze", Effects, "Presence", -1.0, 1.0, 0.0, Signed, true;
    Fade, "fade", "Fade", Effects, "Presence", 0.0, 1.0, 0.0, Percent, true;
    Vignette, "vignette", "Amount", Effects, "Vignette", -1.0, 1.0, 0.0, Signed, true;
    VigMidpoint, "vigMidpoint", "Midpoint", Effects, "Vignette", 0.0, 1.0, 0.5, Percent, true;
    VigRoundness, "vigRoundness", "Roundness", Effects, "Vignette", -1.0, 1.0, 0.0, Signed, true;
    VigFeather, "vigFeather", "Feather", Effects, "Vignette", 0.0, 1.0, 0.5, Percent, true;
    VigHighlights, "vigHighlights", "Highlights", Effects, "Vignette", 0.0, 1.0, 0.0, Percent, true;
    Grain, "grain", "Amount", Effects, "Grain", 0.0, 1.0, 0.0, Percent, true;
    GrainSize, "grainSize", "Size", Effects, "Grain", 0.0, 1.0, 0.25, Percent, true;
    GrainRoughness, "grainRoughness", "Roughness", Effects, "Grain", 0.0, 1.0, 0.5, Percent, true;
    Glow, "glow", "Amount", Effects, "Glow", 0.0, 1.0, 0.0, Percent, true;
    GlowSize, "glowSize", "Size", Effects, "Glow", 0.0, 1.0, 0.5, Percent, true;
    GlowWarmth, "glowWarmth", "Warmth", Effects, "Glow", -1.0, 1.0, 0.0, Signed, true;
    AiDenoise, "aiDenoise", "Amount", Detail, "AI Denoise", 0.0, 1.0, 0.0, Percent, true;
    Sharpen, "sharpen", "Amount", Detail, "Sharpening", 0.0, 1.0, 0.0, Percent, true;
    SharpenRadius, "sharpenRadius", "Radius", Detail, "Sharpening", 0.0, 1.0, 0.3, Percent, true;
    SharpenDetail, "sharpenDetail", "Detail", Detail, "Sharpening", 0.0, 1.0, 0.25, Percent, true;
    SharpenMasking, "sharpenMasking", "Masking", Detail, "Sharpening", 0.0, 1.0, 0.0, Percent, true;
    NoiseLum, "noiseLum", "Luminance", Detail, "Noise reduction", 0.0, 1.0, 0.0, Percent, true;
    NoiseDetail, "noiseDetail", "Detail", Detail, "Noise reduction", 0.0, 1.0, 0.5, Percent, true;
    NoiseColor, "noiseColor", "Colour", Detail, "Noise reduction", 0.0, 1.0, 0.0, Percent, true;
    Distortion, "distortion", "Distortion", Optics, "Lens corrections", -1.0, 1.0, 0.0, Signed, true;
    LensVignette, "lensVignette", "Vignetting", Optics, "Lens corrections", -1.0, 1.0, 0.0, Signed, true;
    Chromatic, "chromatic", "Chromatic aberration", Optics, "Fringing", -1.0, 1.0, 0.0, Signed, true;
    DefringePurple, "defringePurple", "Purple defringe", Optics, "Fringing", 0.0, 1.0, 0.0, Percent, true;
    DefringeGreen, "defringeGreen", "Green defringe", Optics, "Fringing", 0.0, 1.0, 0.0, Percent, true;
    BlurAmount, "blurAmount", "Blur amount", Blur, "Lens blur", 0.0, 1.0, 0.0, Percent, true;
    BlurFocusSize, "blurFocusSize", "Focus range", Blur, "Lens blur", 0.0, 1.0, 0.25, Percent, true;
    BlurFeather, "blurFeather", "Falloff", Blur, "Lens blur", 0.0, 1.0, 0.5, Percent, true;
    BlurMode, "blurMode", "Mode", Blur, "Lens blur", 0.0, 1.0, 0.0, Signed, false;
    BlurFocusX, "blurFocusX", "Focus X", Blur, "Lens blur", 0.0, 1.0, 0.5, Signed, false;
    BlurFocusY, "blurFocusY", "Focus Y", Blur, "Lens blur", 0.0, 1.0, 0.5, Signed, false;
    Straighten, "straighten", "Straighten", Geometry, "Rotate", -45.0, 45.0, 0.0, Degrees, true;
    Vertical, "vertical", "Vertical", Geometry, "Transform", -1.0, 1.0, 0.0, Signed, true;
    Horizontal, "horizontal", "Horizontal", Geometry, "Transform", -1.0, 1.0, 0.0, Signed, true;
    Aspect, "aspect", "Aspect", Geometry, "Transform", -1.0, 1.0, 0.0, Signed, true;
    Scale, "scale", "Scale", Geometry, "Transform", 0.5, 1.5, 1.0, Scale, true;
    OffsetX, "offsetX", "X offset", Geometry, "Transform", -1.0, 1.0, 0.0, Signed, true;
    OffsetY, "offsetY", "Y offset", Geometry, "Transform", -1.0, 1.0, 0.0, Signed, true;
    LutAmount, "lutAmount", "Amount", Color, "LUT", 0.0, 1.0, 1.0, Percent, false;
}

impl Param {
    pub fn info(self) -> &'static ParamInfo {
        &PARAMS[self as usize]
    }
    pub fn key(self) -> &'static str {
        self.info().key
    }
    pub fn default(self) -> f32 {
        self.info().default
    }
    pub fn by_key(k: &str) -> Option<Param> {
        Param::ALL.iter().copied().find(|p| p.key() == k)
    }
    /// vec4 slots the shader needs for all params.
    pub fn packed_vec4() -> usize {
        Param::ALL.len().div_ceil(4)
    }
    /// The mixer slider for `kind` (0 hue, 1 saturation, 2 luminance) and band 0..8.
    pub fn mixer(kind: usize, band: usize) -> Param {
        Param::ALL[Param::HueRed as usize + kind * 8 + band]
    }
    /// Params that belong to one photo's framing; never copied between photos or replaced by presets.
    pub fn per_photo(self) -> bool {
        self.info().group == Group::Geometry || matches!(self, Param::BlurFocusX | Param::BlurFocusY | Param::AiDenoise)
    }
    pub fn format(self, v: f32) -> String {
        match self.info().fmt {
            Fmt::Ev => format!("{v:+.2} EV"),
            Fmt::Degrees => format!("{v:+.1}°"),
            Fmt::Hue => format!("{}°", v.round() as i32),
            Fmt::Scale => format!("{}%", (v * 100.0).round() as i32),
            Fmt::Stops => crate::i18n::f("+{x} stops · {y}×", &[("x", &format!("{v:.1}")), ("y", &format!("{:.1}", 2f32.powf(v)))]),
            Fmt::Percent => format!("{}", (v * 100.0).round() as i32),
            Fmt::Signed => {
                let i = (v * 100.0).round() as i32;
                if i > 0 { format!("+{i}") } else { format!("{i}") }
            }
        }
    }
}

/// Crop in frame-normalized coordinates (0..1 of the straightened/transformed frame).
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct CropRect {
    pub l: f32,
    pub t: f32,
    pub r: f32,
    pub b: f32,
}

impl Default for CropRect {
    fn default() -> Self {
        CropRect::FULL
    }
}

impl CropRect {
    pub const FULL: CropRect = CropRect { l: 0.0, t: 0.0, r: 1.0, b: 1.0 };
    pub fn w(&self) -> f32 {
        self.r - self.l
    }
    pub fn h(&self) -> f32 {
        self.b - self.t
    }
    pub fn is_full(&self) -> bool {
        self.l <= 0.0 && self.t <= 0.0 && self.r >= 1.0 && self.b >= 1.0
    }
    fn to_json(self) -> Value {
        json!({"l": self.l, "t": self.t, "r": self.r, "b": self.b})
    }
    fn from_json(o: Option<&Value>) -> CropRect {
        let Some(o) = o.filter(|o| o.is_object()) else { return CropRect::FULL };
        let c = CropRect { l: fnum(o, "l", 0.0), t: fnum(o, "t", 0.0), r: fnum(o, "r", 1.0), b: fnum(o, "b", 1.0) };
        if c.w() < 0.02 || c.h() < 0.02 { CropRect::FULL } else { c }
    }
}

/// Aspect locks for the crop tool: key, label, ratio (width / height; None = free, 0 = original).
pub const ASPECTS: [(&str, &str, Option<f32>); 7] = [
    ("free", "Free", None),
    ("original", "Original", Some(0.0)),
    ("1:1", "1:1", Some(1.0)),
    ("4:5", "4:5", Some(0.8)),
    ("3:2", "3:2", Some(1.5)),
    ("16:9", "16:9", Some(16.0 / 9.0)),
    ("9:16", "9:16", Some(9.0 / 16.0)),
];

#[derive(Clone, Copy, PartialEq, Debug)]
pub struct CurvePoint {
    pub x: f32,
    pub y: f32,
}

pub const IDENTITY_CURVE: [CurvePoint; 2] = [CurvePoint { x: 0.0, y: 0.0 }, CurvePoint { x: 1.0, y: 1.0 }];

/// Point curves (Lightroom's point curve): master plus per-channel.
#[derive(Clone, PartialEq, Debug)]
pub struct Curves {
    pub master: Vec<CurvePoint>,
    pub red: Vec<CurvePoint>,
    pub green: Vec<CurvePoint>,
    pub blue: Vec<CurvePoint>,
}

impl Default for Curves {
    fn default() -> Self {
        Curves { master: IDENTITY_CURVE.to_vec(), red: IDENTITY_CURVE.to_vec(), green: IDENTITY_CURVE.to_vec(), blue: IDENTITY_CURVE.to_vec() }
    }
}

impl Curves {
    pub fn channel(&self, i: usize) -> &Vec<CurvePoint> {
        match i {
            1 => &self.red,
            2 => &self.green,
            3 => &self.blue,
            _ => &self.master,
        }
    }
    pub fn with_channel(&self, i: usize, mut pts: Vec<CurvePoint>) -> Curves {
        pts.sort_by(|a, b| a.x.total_cmp(&b.x));
        let mut c = self.clone();
        match i {
            1 => c.red = pts,
            2 => c.green = pts,
            3 => c.blue = pts,
            _ => c.master = pts,
        }
        c
    }
    pub fn is_identity(&self) -> bool {
        [&self.master, &self.red, &self.green, &self.blue].iter().all(|c| c.as_slice() == IDENTITY_CURVE)
    }
    pub fn to_json(&self) -> Value {
        let pts = |v: &Vec<CurvePoint>| Value::Array(v.iter().map(|p| json!([p.x, p.y])).collect());
        json!({"master": pts(&self.master), "red": pts(&self.red), "green": pts(&self.green), "blue": pts(&self.blue)})
    }
    pub fn from_json(o: Option<&Value>) -> Curves {
        let Some(o) = o.filter(|o| o.is_object()) else { return Curves::default() };
        let pts = |k: &str| -> Vec<CurvePoint> {
            let Some(a) = o.get(k).and_then(|a| a.as_array()).filter(|a| a.len() >= 2) else { return IDENTITY_CURVE.to_vec() };
            let mut v: Vec<CurvePoint> = a
                .iter()
                .filter_map(|p| {
                    let p = p.as_array()?;
                    Some(CurvePoint { x: (p.first()?.as_f64()? as f32).clamp(0.0, 1.0), y: (p.get(1)?.as_f64()? as f32).clamp(0.0, 1.0) })
                })
                .collect();
            if v.len() < 2 {
                return IDENTITY_CURVE.to_vec();
            }
            v.sort_by(|a, b| a.x.total_cmp(&b.x));
            v
        };
        Curves { master: pts("master"), red: pts("red"), green: pts("green"), blue: pts("blue") }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum MaskType {
    Linear,
    Radial,
    Luma,
    Color,
    Ai,
}

impl MaskType {
    pub const ALL: [MaskType; 5] = [MaskType::Linear, MaskType::Radial, MaskType::Luma, MaskType::Color, MaskType::Ai];
    pub fn name(self) -> &'static str {
        match self {
            MaskType::Linear => "LINEAR",
            MaskType::Radial => "RADIAL",
            MaskType::Luma => "LUMA",
            MaskType::Color => "COLOR",
            MaskType::Ai => "AI",
        }
    }
    pub fn label(self) -> &'static str {
        match self {
            MaskType::Linear => "Linear",
            MaskType::Radial => "Radial",
            MaskType::Luma => "Luminance",
            MaskType::Color => "Colour",
            MaskType::Ai => "AI",
        }
    }
    pub fn from_name(s: &str) -> Option<MaskType> {
        MaskType::ALL.iter().copied().find(|m| m.name() == s)
    }
}

/// What an offline AI mask selects (Lightroom's Select Subject / Sky / People).
#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash)]
pub enum AiKind {
    Subject,
    Sky,
    Background,
    People,
    Face,
    Body,
    Hair,
    Clothes,
}

impl AiKind {
    pub const ALL: [AiKind; 8] = [AiKind::Subject, AiKind::Sky, AiKind::Background, AiKind::People, AiKind::Face, AiKind::Body, AiKind::Hair, AiKind::Clothes];
    pub fn name(self) -> &'static str {
        match self {
            AiKind::Subject => "SUBJECT",
            AiKind::Sky => "SKY",
            AiKind::Background => "BACKGROUND",
            AiKind::People => "PEOPLE",
            AiKind::Face => "FACE",
            AiKind::Body => "BODY",
            AiKind::Hair => "HAIR",
            AiKind::Clothes => "CLOTHES",
        }
    }
    pub fn label(self) -> &'static str {
        match self {
            AiKind::Subject => "Subject",
            AiKind::Sky => "Sky",
            AiKind::Background => "Background",
            AiKind::People => "People",
            AiKind::Face => "Face skin",
            AiKind::Body => "Body skin",
            AiKind::Hair => "Hair",
            AiKind::Clothes => "Clothes",
        }
    }
    pub fn from_name(s: &str) -> Option<AiKind> {
        AiKind::ALL.iter().copied().find(|m| m.name() == s)
    }
}

/// Adjustments a local mask can apply: key, English label, min, max (MaskAdj).
pub const MASK_ADJ: [(&str, &str, f32, f32); 10] = [
    ("exposure", "Exposure", -3.0, 3.0),
    ("contrast", "Contrast", -1.0, 1.0),
    ("highlights", "Highlights", -1.0, 1.0),
    ("shadows", "Shadows", -1.0, 1.0),
    ("temperature", "Temperature", -1.0, 1.0),
    ("tint", "Tint", -1.0, 1.0),
    ("saturation", "Saturation", -1.0, 1.0),
    ("clarity", "Clarity", -1.0, 1.0),
    ("texture", "Texture", -1.0, 1.0),
    ("dehaze", "Dehaze", -1.0, 1.0),
];

pub fn mask_adj_format(i: usize, v: f32) -> String {
    if i == 0 {
        format!("{v:+.2} EV")
    } else {
        let n = (v * 100.0) as i32;
        if n > 0 { format!("+{n}") } else { format!("{n}") }
    }
}

/// A local adjustment. Positions are in source-image uv (0..1), so masks stay put when you crop,
/// rotate or straighten. Field meaning per type:
/// LINEAR (x1,y1) = full effect, (x2,y2) = no effect; RADIAL (x1,y1) = centre, (x2,y2) = radii in
/// image-height units; LUMA x1..x2 = luminance range; COLOR x1 = hue (0..1), x2 = hue width;
/// AI `ai` names what was selected; the mask image is stored beside the photo.
#[derive(Clone, PartialEq, Debug)]
pub struct LocalMask {
    pub id: String,
    pub kind: MaskType,
    pub x1: f32,
    pub y1: f32,
    pub x2: f32,
    pub y2: f32,
    pub feather: f32,
    pub invert: bool,
    pub adj: BTreeMap<String, f32>,
    pub ai: Option<AiKind>,
}

impl LocalMask {
    pub fn get(&self, i: usize) -> f32 {
        self.adj.get(MASK_ADJ[i].0).copied().unwrap_or(0.0)
    }
    pub fn with(&self, i: usize, v: f32) -> LocalMask {
        let mut m = self.clone();
        m.adj.insert(MASK_ADJ[i].0.to_string(), v.clamp(MASK_ADJ[i].2, MASK_ADJ[i].3));
        m
    }
    pub fn label(&self) -> &'static str {
        self.ai.map(|a| a.label()).unwrap_or(self.kind.label())
    }
    pub fn to_json(&self) -> Value {
        let adj: Map<String, Value> = self.adj.iter().map(|(k, v)| (k.clone(), json!(v))).collect();
        json!({
            "id": self.id, "type": self.kind.name(), "ai": self.ai.map(|a| a.name()),
            "x1": self.x1, "y1": self.y1, "x2": self.x2, "y2": self.y2,
            "feather": self.feather, "invert": self.invert, "adj": adj,
        })
    }
    pub fn from_json(o: &Value) -> Option<LocalMask> {
        let adj = o
            .get("adj")
            .and_then(|a| a.as_object())
            .map(|a| a.iter().filter_map(|(k, v)| Some((k.clone(), v.as_f64()? as f32))).collect())
            .unwrap_or_default();
        Some(LocalMask {
            id: o.get("id")?.as_str()?.to_string(),
            kind: MaskType::from_name(o.get("type")?.as_str()?)?,
            x1: o.get("x1")?.as_f64()? as f32,
            y1: o.get("y1")?.as_f64()? as f32,
            x2: o.get("x2")?.as_f64()? as f32,
            y2: o.get("y2")?.as_f64()? as f32,
            feather: fnum(o, "feather", 0.5),
            invert: o.get("invert").and_then(|v| v.as_bool()).unwrap_or(false),
            adj,
            ai: o.get("ai").and_then(|v| v.as_str()).and_then(AiKind::from_name),
        })
    }
}

/// A heal/clone spot: target (tx,ty) is replaced from source (sx,sy). Radius in image-height units.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Spot {
    pub tx: f32,
    pub ty: f32,
    pub sx: f32,
    pub sy: f32,
    pub radius: f32,
    pub feather: f32,
    pub opacity: f32,
    pub clone: bool,
}

impl Spot {
    pub fn to_json(&self) -> Value {
        json!({"tx": self.tx, "ty": self.ty, "sx": self.sx, "sy": self.sy, "radius": self.radius, "feather": self.feather, "opacity": self.opacity, "clone": self.clone})
    }
    pub fn from_json(o: &Value) -> Option<Spot> {
        Some(Spot {
            tx: o.get("tx")?.as_f64()? as f32,
            ty: o.get("ty")?.as_f64()? as f32,
            sx: o.get("sx")?.as_f64()? as f32,
            sy: o.get("sy")?.as_f64()? as f32,
            radius: o.get("radius")?.as_f64()? as f32,
            feather: fnum(o, "feather", 0.5),
            opacity: fnum(o, "opacity", 1.0),
            clone: o.get("clone").and_then(|v| v.as_bool()).unwrap_or(false),
        })
    }
}

/// Video-only edit state: trim (ms), mute, playback speed and music.
#[derive(Clone, PartialEq, Debug)]
pub struct VideoEdit {
    pub trim_start_ms: i64,
    /// -1 = until the end.
    pub trim_end_ms: i64,
    pub mute: bool,
    pub speed: f32,
    /// The copy of the audio file is stored beside the video as `<id>.music-<musicId>`.
    pub music_id: Option<String>,
    /// The music file's name as the user picked it (shown only).
    pub music_name: Option<String>,
    pub music_volume: f32,
}

impl Default for VideoEdit {
    fn default() -> Self {
        VideoEdit { trim_start_ms: 0, trim_end_ms: -1, mute: false, speed: 1.0, music_id: None, music_name: None, music_volume: 0.8 }
    }
}

pub const SPEEDS: [f32; 3] = [0.5, 1.0, 2.0];

pub fn is_hex_id(s: &str, len: std::ops::RangeInclusive<usize>, dashes: bool) -> bool {
    len.contains(&s.len()) && s.chars().all(|c| c.is_ascii_digit() || ('a'..='f').contains(&c) || (dashes && c == '-'))
}

impl VideoEdit {
    pub fn is_default(&self) -> bool {
        self.trim_start_ms == 0 && self.trim_end_ms < 0 && !self.mute && self.speed == 1.0 && self.music_id.is_none()
    }
    pub fn end(&self, duration_ms: i64) -> i64 {
        if self.trim_end_ms < 0 { duration_ms } else { self.trim_end_ms.min(duration_ms) }
    }
    pub fn to_json(&self) -> Value {
        json!({"trimStartMs": self.trim_start_ms, "trimEndMs": self.trim_end_ms, "mute": self.mute, "speed": self.speed,
               "musicId": self.music_id, "musicName": self.music_name, "musicVolume": self.music_volume})
    }
    pub fn from_json(o: Option<&Value>) -> VideoEdit {
        let Some(o) = o.filter(|o| o.is_object()) else { return VideoEdit::default() };
        let speed = fnum(o, "speed", 1.0);
        VideoEdit {
            trim_start_ms: o.get("trimStartMs").and_then(|v| v.as_i64()).unwrap_or(0).max(0),
            trim_end_ms: o.get("trimEndMs").and_then(|v| v.as_i64()).unwrap_or(-1),
            mute: o.get("mute").and_then(|v| v.as_bool()).unwrap_or(false),
            speed: if (0.25..=4.0).contains(&speed) { speed } else { 1.0 },
            music_id: o.get("musicId").and_then(|v| v.as_str()).filter(|s| is_hex_id(s, 8..=8, false)).map(String::from),
            music_name: o.get("musicName").and_then(|v| v.as_str()).map(|s| s.chars().take(80).collect::<String>()).filter(|s| !s.trim().is_empty()),
            music_volume: fnum(o, "musicVolume", 0.8).clamp(0.0, 1.0),
        }
    }
}

/// A removed object: the filled-in patch is stored beside the photo (`<id>.rm-<removal id>.png`,
/// transparent outside the filled area) and drawn over the source picture inside l..r × t..b
/// (source-image uv) before anything else.
#[derive(Clone, PartialEq, Debug)]
pub struct Removal {
    pub id: String,
    pub l: f32,
    pub t: f32,
    pub r: f32,
    pub b: f32,
}

impl Removal {
    pub fn to_json(&self) -> Value {
        json!({"id": self.id, "l": self.l, "t": self.t, "r": self.r, "b": self.b})
    }
    pub fn from_json(o: &Value) -> Option<Removal> {
        let id = o.get("id")?.as_str()?;
        if !is_hex_id(id, 8..=8, false) {
            return None;
        }
        let c = |k: &str| o.get(k).and_then(|v| v.as_f64()).map(|v| (v as f32).clamp(0.0, 1.0));
        let r = Removal { id: id.to_string(), l: c("l")?, t: c("t")?, r: c("r")?, b: c("b")? };
        (r.r > r.l && r.b > r.t).then_some(r)
    }
}

/// Non-destructive edit state for one photo, saved as a JSON sidecar beside the untouched original.
#[derive(Clone, PartialEq, Debug)]
pub struct EditParams {
    pub values: BTreeMap<String, f32>,
    pub quarter_turns: i32,
    pub flip_h: bool,
    pub crop: CropRect,
    pub crop_aspect: String,
    pub curves: Curves,
    pub masks: Vec<LocalMask>,
    pub spots: Vec<Spot>,
    pub preset: Option<String>,
    pub preset_amount: f32,
    /// Trim / mute / speed; only used for videos.
    pub video: VideoEdit,
    /// Id of an imported 3D LUT (see data/luts), applied after color grading at LutAmount.
    pub lut: Option<String>,
    /// Text and drawing layers on top of the finished photo, in drawing order.
    pub layers: Vec<Overlay>,
    /// Removed objects, applied to the source picture in this order.
    pub removals: Vec<Removal>,
}

impl Default for EditParams {
    fn default() -> Self {
        EditParams {
            values: BTreeMap::new(),
            quarter_turns: 0,
            flip_h: false,
            crop: CropRect::FULL,
            crop_aspect: "free".into(),
            curves: Curves::default(),
            masks: vec![],
            spots: vec![],
            preset: None,
            preset_amount: 1.0,
            video: VideoEdit::default(),
            lut: None,
            layers: vec![],
            removals: vec![],
        }
    }
}

fn fnum(o: &Value, k: &str, d: f32) -> f32 {
    o.get(k).and_then(|v| v.as_f64()).map(|v| v as f32).unwrap_or(d)
}

impl EditParams {
    pub fn get(&self, p: Param) -> f32 {
        self.values.get(p.key()).copied().unwrap_or(p.default())
    }
    pub fn set(&mut self, p: Param, v: f32) {
        let i = p.info();
        self.values.insert(i.key.to_string(), v.clamp(i.min, i.max));
    }
    pub fn with(&self, p: Param, v: f32) -> EditParams {
        let mut e = self.clone();
        e.set(p, v);
        e
    }
    /// Whether both look the same. (A value that was moved and given back stands there as its default; one never touched
    /// doesn't stand there at all.)
    pub fn same(&self, other: &EditParams) -> bool {
        let bare = |e: &EditParams| {
            let mut e = e.clone();
            e.values.retain(|k, v| Param::by_key(k).is_none_or(|p| *v != p.default()));
            e
        };
        self == other || bare(self) == bare(other)
    }

    pub fn is_default(&self) -> bool {
        Param::ALL.iter().all(|&p| self.get(p) == p.default())
            && self.quarter_turns == 0
            && !self.flip_h
            && self.crop.is_full()
            && self.curves.is_identity()
            && self.masks.is_empty()
            && self.spots.is_empty()
            && self.video.is_default()
            && self.lut.is_none()
            && self.layers.is_empty()
            && self.removals.is_empty()
    }

    fn per_photo_key(k: &str) -> bool {
        Param::by_key(k).map(|p| p.per_photo()).unwrap_or(false)
    }

    /// Lightroom-style paste: global adjustments and curves; keeps this photo's framing, masks and spots.
    pub fn paste_adjustments_from(&self, other: &EditParams) -> EditParams {
        let mut e = self.clone();
        e.values = other.values.iter().filter(|(k, _)| !Self::per_photo_key(k)).map(|(k, v)| (k.clone(), *v)).collect();
        for (k, v) in &self.values {
            if Self::per_photo_key(k) {
                e.values.insert(k.clone(), *v);
            }
        }
        e.curves = other.curves.clone();
        e.preset = other.preset.clone();
        e.preset_amount = other.preset_amount;
        e.lut = other.lut.clone();
        e
    }

    pub fn reset_geometry(&self) -> EditParams {
        let mut e = self.clone();
        e.values.retain(|k, _| Param::by_key(k).map(|p| p.info().group != Group::Geometry).unwrap_or(true));
        e.quarter_turns = 0;
        e.flip_h = false;
        e.crop = CropRect::FULL;
        e.crop_aspect = "free".into();
        e
    }

    pub fn to_value(&self) -> Value {
        let values: Map<String, Value> = self.values.iter().map(|(k, v)| (k.clone(), json!(v))).collect();
        json!({
            "format": "lumen-edit",
            "version": 2,
            "values": values,
            "quarterTurns": self.quarter_turns,
            "flipH": self.flip_h,
            "crop": self.crop.to_json(),
            "cropAspect": self.crop_aspect,
            "curves": self.curves.to_json(),
            "masks": self.masks.iter().map(|m| m.to_json()).collect::<Vec<_>>(),
            "spots": self.spots.iter().map(|s| s.to_json()).collect::<Vec<_>>(),
            "preset": self.preset,
            "presetAmount": self.preset_amount,
            "video": self.video.to_json(),
            "lut": self.lut,
            "layers": self.layers.iter().map(|l| l.to_json()).collect::<Vec<_>>(),
            "removals": self.removals.iter().map(|r| r.to_json()).collect::<Vec<_>>(),
        })
    }

    pub fn to_json(&self) -> String {
        serde_json::to_string_pretty(&self.to_value()).unwrap_or_default()
    }

    /// One line, for the edit record in exported files.
    pub fn to_json_compact(&self) -> String {
        serde_json::to_string(&self.to_value()).unwrap_or_default()
    }

    pub fn from_json(s: &str) -> Option<EditParams> {
        let o: Value = serde_json::from_str(s).ok()?;
        o.is_object().then(|| Self::from_value(&o))
    }

    pub fn from_value(o: &Value) -> EditParams {
        let mut values = BTreeMap::new();
        if let Some(v) = o.get("values").and_then(|v| v.as_object()) {
            for (k, x) in v {
                // Keys from future versions are ignored.
                if let (Some(p), Some(x)) = (Param::by_key(k), x.as_f64()) {
                    values.insert(k.clone(), (x as f32).clamp(p.info().min, p.info().max));
                }
            }
        }
        let arr = |k: &str| o.get(k).and_then(|v| v.as_array()).cloned().unwrap_or_default();
        let str_opt = |k: &str| o.get(k).and_then(|v| v.as_str()).map(String::from);
        EditParams {
            values,
            quarter_turns: (o.get("quarterTurns").and_then(|v| v.as_i64()).unwrap_or(0) as i32).rem_euclid(4),
            flip_h: o.get("flipH").and_then(|v| v.as_bool()).unwrap_or(false),
            crop: CropRect::from_json(o.get("crop")),
            crop_aspect: str_opt("cropAspect").unwrap_or_else(|| "free".into()),
            curves: Curves::from_json(o.get("curves")),
            masks: arr("masks").iter().filter_map(LocalMask::from_json).take(MAX_MASKS).collect(),
            spots: arr("spots").iter().filter_map(Spot::from_json).take(MAX_SPOTS).collect(),
            preset: str_opt("preset").filter(|s| !s.trim().is_empty()),
            preset_amount: fnum(o, "presetAmount", 1.0).clamp(0.0, 2.0),
            video: VideoEdit::from_json(o.get("video")),
            // LUT ids are made by LumenCtrl (UUIDs); anything else in a sidecar is ignored.
            lut: str_opt("lut").filter(|s| is_hex_id(s, 8..=40, true)),
            layers: arr("layers").iter().filter_map(Overlay::from_json).take(Overlay::MAX_LAYERS).collect(),
            removals: arr("removals").iter().filter_map(Removal::from_json).take(MAX_REMOVALS).collect(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn roundtrip() {
        let mut e = EditParams::default();
        e.set(Param::Exposure, 0.5);
        e.set(Param::LutAmount, 0.3);
        e.crop = CropRect { l: 0.1, t: 0.1, r: 0.9, b: 0.8 };
        let j = e.to_json();
        let back = EditParams::from_json(&j).unwrap();
        assert_eq!(back.get(Param::Exposure), 0.5);
        assert_eq!(back.crop, e.crop);
        assert_eq!(Param::ALL.len(), 98);
        assert_eq!(Param::HueRed as usize + 8, Param::SatRed as usize);
    }
}
