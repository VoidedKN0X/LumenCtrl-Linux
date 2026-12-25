// SPDX-License-Identifier: GPL-3.0-only
//! The user's own presets (data/UserPresets.kt), in `files_dir()/presets.json`
//! ("lumen-presets" v1, the same file as Android's). Call off the main thread.

use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};

use serde_json::{Map, Value, json};

use crate::intact;
use crate::data::paths;
use crate::model::params::{Curves, Param};
use crate::model::presets::UserPreset;

pub struct UserPresets {
    pub file: PathBuf,
}

impl Default for UserPresets {
    fn default() -> Self {
        Self::new(&paths::files_dir())
    }
}

/// The id pattern `^[a-f0-9-]{8,40}$`.
fn valid_id(s: &str) -> bool {
    crate::model::params::is_hex_id(s, 8..=40, true)
}

impl UserPresets {
    pub fn new(files_dir: &Path) -> UserPresets {
        UserPresets { file: files_dir.join("presets.json") }
    }

    /// The presets. When one of them (or the file) can't be read, a copy of the whole file is kept (intact.rs).
    pub fn load(&self) -> Vec<UserPreset> {
        let Some(text) = intact::bytes(&self.file).ok().flatten().map(|b| String::from_utf8_lossy(&b).into_owned()) else { return vec![] };
        let list = parse(&text).ok();
        let whole = serde_json::from_str::<Value>(&text).ok().and_then(|o| o.get("presets")?.as_array().map(Vec::len));
        if whole.is_none() || whole != list.as_ref().map(Vec::len) {
            intact::damaged(&self.file);
        }
        list.unwrap_or_default()
    }

    pub fn save(&self, list: &[UserPreset]) -> std::io::Result<()> {
        intact::write(&self.file, to_json(list).as_bytes())
    }
}

/// The file's JSON (pretty, two spaces, as Android's toString(2)).
pub fn to_json(list: &[UserPreset]) -> String {
    let a: Vec<Value> = list
        .iter()
        .map(|p| {
            let mut v = Map::new();
            for (k, x) in &p.values {
                v.insert(k.clone(), json!(*x as f64));
            }
            json!({"id": p.id, "name": p.name, "values": v, "curves": p.curves.to_json(), "lut": p.lut})
        })
        .collect();
    serde_json::to_string_pretty(&json!({"format": "lumen-presets", "version": 1, "presets": a})).unwrap_or_default()
}

/// Reads presets; entries that don't make sense are skipped. Err when it isn't JSON at all.
pub fn parse(text: &str) -> Result<Vec<UserPreset>, String> {
    let o: Value = serde_json::from_str(text).map_err(|e| e.to_string())?;
    if !o.is_object() {
        return Err("not a presets file".into());
    }
    let Some(Value::Array(a)) = o.get("presets") else { return Ok(vec![]) };
    let mut seen = HashSet::new();
    let mut out = vec![];
    for o in a {
        let Some(id) = o.get("id").and_then(|v| v.as_str()).filter(|s| valid_id(s)) else { continue };
        let mut values = BTreeMap::new();
        let mut broken = false;
        if let Some(Value::Object(v)) = o.get("values") {
            for (k, x) in v {
                let Some(p) = Param::by_key(k) else { continue };
                if p.per_photo() {
                    continue;
                }
                // A value that isn't a number makes the whole entry unreadable, as on Android.
                let Some(f) = x.as_f64().or_else(|| x.as_str().and_then(|s| s.trim().parse().ok())) else {
                    broken = true;
                    break;
                };
                let i = p.info();
                values.insert(k.clone(), (f as f32).clamp(i.min, i.max));
            }
        }
        if broken {
            continue;
        }
        let name = o.get("name").and_then(|v| v.as_str()).unwrap_or("").trim();
        let name: String = if name.is_empty() { "Preset".into() } else { name.chars().take(40).collect() };
        let lut = o.get("lut").and_then(|v| v.as_str()).filter(|s| valid_id(s)).map(String::from);
        if seen.insert(id.to_string()) {
            out.push(UserPreset { id: id.to_string(), name, values, curves: Curves::from_json(o.get("curves")), lut });
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_and_bad_entries() {
        let mut values = BTreeMap::new();
        values.insert("exposure".to_string(), 0.25);
        let p = UserPreset { id: "0123abcd-ef".into(), name: "Mine".into(), values, curves: Curves::default(), lut: None };
        let text = to_json(std::slice::from_ref(&p));
        assert_eq!(parse(&text).unwrap(), vec![p.clone()]);
        let bad = r#"{"presets":[{"id":"../x","name":"a"},{"id":"abcdef12","name":"  ","values":{"exposure":99,"nope":1}},{"id":"abcdef12"}]}"#;
        let l = parse(bad).unwrap();
        assert_eq!(l.len(), 1);
        assert_eq!(l[0].name, "Preset");
        assert_eq!(l[0].values.len(), 1);
        assert!(parse("nope").is_err());
    }
}
