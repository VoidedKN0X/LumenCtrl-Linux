// SPDX-License-Identifier: GPL-3.0-only
//! Text and drawing layers (model/Overlay.kt). Positions are in the cropped output frame (0..1
//! across and down), sizes are fractions of the output height, so a layer keeps its place and size
//! at every export size.
//!
//! TEXT: `text` centred on (x, y), `size` = text height, optional `box` behind it.
//! DRAW: one stroke through `points` (x0, y0, x1, y1, …), `size` = line width.

use serde_json::{Value, json};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    Text,
    Draw,
}

#[derive(Clone, PartialEq, Debug)]
pub struct Overlay {
    pub id: String,
    pub kind: Kind,
    pub x: f32,
    pub y: f32,
    pub size: f32,
    /// ARGB (as a signed 32-bit int in JSON, like Android's Color ints).
    pub color: u32,
    pub text: String,
    pub r#box: bool,
    pub points: Vec<f32>,
}

impl Overlay {
    pub const WHITE: u32 = 0xFFFFFFFF;
    pub const MAX_LAYERS: usize = 100;
    pub const MAX_POINTS: usize = 1000;
    pub const MAX_TEXT: usize = 200;
    pub const TEXT_SIZES: (f32, f32) = (0.015, 0.4);
    pub const LINE_WIDTHS: (f32, f32) = (0.002, 0.08);
    /// Swatches offered in the editor.
    pub const COLORS: [u32; 8] = [0xFFFFFFFF, 0xFF000000, 0xFFE5484D, 0xFFF2D34B, 0xFF4CC46A, 0xFF4F7CF0, 0xFF9B6BF2, 0xFFF08A3C];

    pub fn new_text(id: String, text: String) -> Overlay {
        Overlay { id, kind: Kind::Text, x: 0.5, y: 0.5, size: 0.06, color: Self::WHITE, text, r#box: false, points: vec![] }
    }
    pub fn new_stroke(id: String, color: u32, width: f32, points: Vec<f32>) -> Overlay {
        Overlay { id, kind: Kind::Draw, x: 0.5, y: 0.5, size: width, color, text: String::new(), r#box: false, points }
    }

    pub fn to_json(&self) -> Value {
        json!({
            "id": self.id, "kind": if self.kind == Kind::Text { "TEXT" } else { "DRAW" },
            "x": self.x, "y": self.y, "size": self.size, "color": self.color as i32,
            "text": self.text, "box": self.r#box, "points": self.points,
        })
    }

    pub fn from_json(o: &Value) -> Option<Overlay> {
        let kind = match o.get("kind")?.as_str()? {
            "TEXT" => Kind::Text,
            "DRAW" => Kind::Draw,
            _ => return None,
        };
        let num = |k: &str, d: f64| o.get(k).and_then(|v| v.as_f64()).unwrap_or(d) as f32;
        let mut pts: Vec<f32> = o
            .get("points")
            .and_then(|a| a.as_array())
            .map(|a| a.iter().take(Self::MAX_POINTS * 2).filter_map(|v| v.as_f64().map(|v| v as f32)).collect())
            .unwrap_or_default();
        if pts.len() % 2 == 1 {
            pts.pop();
        }
        let sizes = if kind == Kind::Text { Self::TEXT_SIZES } else { Self::LINE_WIDTHS };
        let l = Overlay {
            id: o.get("id")?.as_str()?.chars().take(16).collect(),
            kind,
            x: num("x", 0.5).clamp(-0.5, 1.5),
            y: num("y", 0.5).clamp(-0.5, 1.5),
            size: num("size", 0.06).clamp(sizes.0, sizes.1),
            color: o.get("color").and_then(|v| v.as_i64()).map(|v| v as i32 as u32).unwrap_or(Self::WHITE),
            text: o.get("text").and_then(|v| v.as_str()).unwrap_or("").chars().take(Self::MAX_TEXT).collect(),
            r#box: o.get("box").and_then(|v| v.as_bool()).unwrap_or(false),
            points: pts,
        };
        let ok = (l.kind == Kind::Text && !l.text.trim().is_empty()) || (l.kind == Kind::Draw && l.points.len() >= 2);
        ok.then_some(l)
    }
}
