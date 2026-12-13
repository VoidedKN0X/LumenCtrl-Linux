// SPDX-License-Identifier: GPL-3.0-only
//! Built-in looks and the user's own presets (model/Presets.kt).

use std::collections::BTreeMap;

use crate::model::params::{CurvePoint, Curves, EditParams, IDENTITY_CURVE, Param};
use Param::*;

pub struct Preset {
    /// What edits store (English, never changes); show `label()`.
    pub name: &'static str,
    pub values: &'static [(Param, f32)],
}

impl Preset {
    /// The name as shown, in the phone's language.
    pub fn label(&self) -> &'static str {
        crate::i18n::t(self.name)
    }

    /// Replace global adjustments with this look at `amount` (0..2, 1 = as designed), like
    /// Lightroom's preset amount slider. Framing, masks and spots are kept.
    pub fn apply_to(&self, base: &EditParams, amount: f32) -> EditParams {
        let mut e = base.clone();
        e.values.retain(|k, _| Param::by_key(k).map(|p| p.per_photo()).unwrap_or(false));
        for &(p, v) in self.values {
            let i = p.info();
            e.values.insert(i.key.to_string(), (i.default + (v - i.default) * amount).clamp(i.min, i.max));
        }
        e.curves = Curves::default();
        e.preset = Some(self.name.to_string());
        e.preset_amount = amount;
        e.lut = None;
        e
    }
}

pub static PRESETS: &[Preset] = &[
    Preset { name: "Original", values: &[] },
    Preset { name: "Clean", values: &[(Exposure, 0.25), (Highlights, -0.35), (Shadows, 0.35), (Vibrance, 0.15), (Dehaze, 0.1), (Texture, 0.1)] },
    Preset { name: "Vivid", values: &[(Contrast, 0.2), (Vibrance, 0.4), (Saturation, 0.1), (Clarity, 0.15)] },
    Preset { name: "Matte", values: &[(Contrast, -0.15), (Fade, 0.4), (Highlights, -0.2), (Saturation, -0.15), (CurveShadows, 0.3)] },
    Preset {
        name: "Warm film",
        values: &[(Temperature, 0.3), (Fade, 0.2), (Grain, 0.35), (GrainSize, 0.4), (ShadowHue, 200.0), (ShadowSat, 0.25), (HighlightHue, 40.0), (HighlightSat, 0.3)],
    },
    Preset {
        name: "Teal & amber",
        values: &[(Contrast, 0.15), (ShadowHue, 190.0), (ShadowSat, 0.45), (HighlightHue, 32.0), (HighlightSat, 0.4), (Vibrance, 0.1), (HueOrange, -0.15), (SatBlue, 0.2), (HueGreen, 0.3)],
    },
    Preset { name: "Cool fade", values: &[(Temperature, -0.25), (Fade, 0.3), (Saturation, -0.2), (ShadowHue, 215.0), (ShadowSat, 0.3)] },
    Preset { name: "Moody", values: &[(Exposure, -0.3), (Contrast, 0.25), (Shadows, -0.2), (Vibrance, -0.25), (Vignette, -0.45), (Clarity, 0.2)] },
    Preset { name: "Dreamy", values: &[(Glow, 0.45), (GlowWarmth, 0.3), (Clarity, -0.25), (Highlights, -0.1), (Fade, 0.15)] },
    Preset { name: "Portrait", values: &[(Texture, -0.2), (Clarity, -0.1), (LumOrange, 0.15), (SatOrange, -0.1), (Vignette, -0.2), (VigRoundness, 0.6)] },
    Preset { name: "B&W", values: &[(Saturation, -1.0), (Contrast, 0.3), (Clarity, 0.2)] },
    Preset { name: "B&W soft", values: &[(Saturation, -1.0), (Contrast, -0.2), (Fade, 0.3), (Grain, 0.4)] },
];

pub fn by_name(name: Option<&str>) -> Option<&'static Preset> {
    let name = name?;
    PRESETS.iter().find(|p| p.name == name)
}

/// A look the user saved from one of their own edits: the global sliders, the curves and the LUT,
/// without anything that belongs to one photo's framing. In an edit it is named `key()`.
#[derive(Clone, Debug, PartialEq)]
pub struct UserPreset {
    pub id: String,
    pub name: String,
    pub values: BTreeMap<String, f32>,
    pub curves: Curves,
    pub lut: Option<String>,
}

pub const USER_PREFIX: &str = "user:";

impl UserPreset {
    pub fn key(&self) -> String {
        format!("{USER_PREFIX}{}", self.id)
    }

    /// A preset made from `p`'s global look.
    pub fn from_edit(id: String, name: String, p: &EditParams) -> UserPreset {
        UserPreset {
            id,
            name,
            values: p.values.iter().filter(|(k, _)| !Param::by_key(k).map(|p| p.per_photo()).unwrap_or(false)).map(|(k, v)| (k.clone(), *v)).collect(),
            curves: p.curves.clone(),
            lut: p.lut.clone(),
        }
    }

    /// Like `Preset::apply_to`: replaces the global look at `amount` (0..2) and keeps framing, masks and spots.
    pub fn apply_to(&self, base: &EditParams, amount: f32) -> EditParams {
        let mut e = base.clone();
        e.values.retain(|k, _| Param::by_key(k).map(|p| p.per_photo()).unwrap_or(false));
        for (k, v) in &self.values {
            let Some(p) = Param::by_key(k) else { continue };
            if p.per_photo() || p == LutAmount {
                continue;
            }
            let i = p.info();
            e.values.insert(k.clone(), (i.default + (v - i.default) * amount).clamp(i.min, i.max));
        }
        // The LUT's strength fades toward "no LUT" (0), not toward the slider's default.
        if self.lut.is_some() {
            let la = self.values.get(LutAmount.key()).copied().unwrap_or(1.0);
            e.values.insert(LutAmount.key().to_string(), (la * amount).clamp(0.0, 1.0));
        }
        let blend = |pts: &Vec<CurvePoint>| -> Vec<CurvePoint> {
            if pts.as_slice() == IDENTITY_CURVE {
                pts.clone()
            } else {
                pts.iter().map(|p| CurvePoint { x: p.x, y: (p.x + (p.y - p.x) * amount).clamp(0.0, 1.0) }).collect()
            }
        };
        e.curves = Curves { master: blend(&self.curves.master), red: blend(&self.curves.red), green: blend(&self.curves.green), blue: blend(&self.curves.blue) };
        e.preset = Some(self.key());
        e.preset_amount = amount;
        e.lut = self.lut.clone();
        e
    }
}
