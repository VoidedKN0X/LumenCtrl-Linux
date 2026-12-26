// SPDX-License-Identifier: GPL-3.0-only
//! Imported 3D LUTs (data/Luts.kt), kept in `<files>/luts`: `luts.json` lists them, and each table
//! is stored already parsed as `<id>.lut` (big-endian, the same layout as the Android app), so
//! rendering never parses text. An edit refers to a LUT by its id; a missing or unreadable table
//! simply renders without it. Shared by every render thread, hence one lock.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use serde_json::{Value, json};

use crate::{intact, saved};
use crate::data::paths;
use crate::model::cube_lut::{self, CubeLut};

#[derive(Clone, Debug, PartialEq)]
pub struct LutInfo {
    pub id: String,
    pub name: String,
    pub size: usize,
}

const MAGIC: u32 = 0x4C55_5431; // "LUT1"
const CACHE_MAX: usize = 3;

static LOCK: Mutex<Vec<(String, Arc<CubeLut>)>> = Mutex::new(Vec::new());

pub fn is_valid_id(id: &str) -> bool {
    crate::model::params::is_hex_id(id, 8..=40, true)
}

pub fn index_file() -> PathBuf {
    paths::luts_dir().join("luts.json")
}

fn list_unlocked() -> Vec<LutInfo> {
    let Ok(Some(bytes)) = intact::bytes(&index_file()) else { return vec![] };
    let Ok(Value::Array(a)) = serde_json::from_slice::<Value>(&bytes) else {
        intact::damaged(&index_file());
        return vec![];
    };
    let out: Vec<LutInfo> = a
        .iter()
        .filter_map(|o| {
            let id = o.get("id")?.as_str()?;
            if !is_valid_id(id) {
                return None;
            }
            let name = o.get("name").and_then(|v| v.as_str()).filter(|s| !s.trim().is_empty()).unwrap_or("LUT");
            Some(LutInfo { id: id.into(), name: name.chars().take(60).collect(), size: o.get("size").and_then(|v| v.as_u64()).unwrap_or(0) as usize })
        })
        .collect();
    if out.len() < a.len() {
        // (A copy of the whole list is kept, intact.rs.)
        intact::damaged(&index_file());
    }
    out
}

pub fn list() -> Vec<LutInfo> {
    let _g = LOCK.lock().unwrap();
    list_unlocked()
}

fn write_index(list: &[LutInfo]) -> std::io::Result<()> {
    let a: Vec<Value> = list.iter().map(|l| json!({"id": l.id, "name": l.name, "size": l.size})).collect();
    intact::write(&index_file(), Value::Array(a).to_string().as_bytes())
}

/// Stores a parsed LUT under `name` and returns it. Call off the main thread.
pub fn add(lut: CubeLut, name: &str) -> std::io::Result<LutInfo> {
    let mut g = LOCK.lock().unwrap();
    let n = name.trim();
    let info = LutInfo { id: paths::uuid(), name: if n.is_empty() { "LUT".into() } else { n.chars().take(60).collect() }, size: lut.size };
    let file = paths::luts_dir().join(format!("{}.lut", info.id));
    write(&file, &lut)?;
    let mut l = list_unlocked();
    l.push(info.clone());
    if let Err(e) = write_index(&l) {
        // (In no list, nobody would find it.)
        let _ = std::fs::remove_file(&file);
        return Err(e);
    }
    g.push((info.id.clone(), Arc::new(lut)));
    while g.len() > CACHE_MAX {
        g.remove(0);
    }
    Ok(info)
}

/// Adds a LUT file from a library backup under its own id, unless one with that id is already here.
pub fn restore(info: &LutInfo, file: &std::path::Path) -> bool {
    let _g = LOCK.lock().unwrap();
    if !is_valid_id(&info.id) || list_unlocked().iter().any(|l| l.id == info.id) {
        return false;
    }
    let Ok(lut) = read(file) else { return false };
    let file = paths::luts_dir().join(format!("{}.lut", info.id));
    if write(&file, &lut).is_err() {
        return false;
    }
    let mut l = list_unlocked();
    l.push(LutInfo { name: info.name.chars().take(60).collect(), ..info.clone() });
    let ok = write_index(&l).is_ok();
    if !ok {
        // (In no list, as in [add].)
        let _ = std::fs::remove_file(&file);
    }
    ok
}

pub fn rename(id: &str, name: &str) {
    let _g = LOCK.lock().unwrap();
    let l: Vec<LutInfo> = list_unlocked()
        .into_iter()
        .map(|mut i| {
            if i.id == id && !name.trim().is_empty() {
                i.name = name.trim().chars().take(60).collect();
            }
            i
        })
        .collect();
    saved::tell(write_index(&l));
}

pub fn delete(id: &str) {
    if !is_valid_id(id) {
        return;
    }
    let mut g = LOCK.lock().unwrap();
    let l: Vec<LutInfo> = list_unlocked().into_iter().filter(|i| i.id != id).collect();
    if !saved::tell(write_index(&l)) {
        return;
    }
    let _ = std::fs::remove_file(paths::luts_dir().join(format!("{id}.lut")));
    g.retain(|(i, _)| i != id);
}

/// The stored file of a LUT (for library export), or None.
pub fn file_of(id: &str) -> Option<PathBuf> {
    if !is_valid_id(id) {
        return None;
    }
    Some(paths::luts_dir().join(format!("{id}.lut"))).filter(|p| p.exists())
}

/// The table for `id`, or None when it doesn't exist or can't be read. May read the disk once.
pub fn get(id: &str) -> Option<Arc<CubeLut>> {
    let mut g = LOCK.lock().unwrap();
    if let Some(pos) = g.iter().position(|(i, _)| i == id) {
        let e = g.remove(pos);
        let l = e.1.clone();
        g.push(e);
        return Some(l);
    }
    let lut = Arc::new(read(&file_of(id)?).ok()?);
    g.push((id.to_string(), lut.clone()));
    while g.len() > CACHE_MAX {
        g.remove(0);
    }
    Some(lut)
}

fn write(f: &std::path::Path, lut: &CubeLut) -> std::io::Result<()> {
    let mut b = Vec::with_capacity(8 + 24 + lut.data.len() * 4);
    b.extend_from_slice(&MAGIC.to_be_bytes());
    b.extend_from_slice(&(lut.size as i32).to_be_bytes());
    for v in lut.domain_min.iter().chain(lut.domain_max.iter()).chain(lut.data.iter()) {
        b.extend_from_slice(&v.to_be_bytes());
    }
    paths::write_atomic(f, &b)
}

pub fn read(f: &std::path::Path) -> Result<CubeLut, String> {
    let b = std::fs::read(f).map_err(|e| e.to_string())?;
    let mut pos = 0;
    let mut next = |b: &[u8]| -> Result<[u8; 4], String> {
        let s = b.get(pos..pos + 4).ok_or("short LUT file")?;
        pos += 4;
        Ok([s[0], s[1], s[2], s[3]])
    };
    if u32::from_be_bytes(next(&b)?) != MAGIC {
        return Err("Not a LumenCtrl LUT".into());
    }
    let size = i32::from_be_bytes(next(&b)?) as usize;
    if !(cube_lut::MIN_SIZE..=cube_lut::MAX_SIZE).contains(&size) {
        return Err("Bad LUT size".into());
    }
    let mut f32s = |n: usize| -> Result<Vec<f32>, String> { (0..n).map(|_| next(&b).map(f32::from_be_bytes)).collect() };
    let min = f32s(3)?;
    let max = f32s(3)?;
    let data = f32s(size * size * size * 3)?;
    if !data.iter().all(|v| v.is_finite()) || !(0..3).all(|i| max[i] > min[i]) {
        return Err("Bad LUT data".into());
    }
    Ok(CubeLut { title: None, size, domain_min: [min[0], min[1], min[2]], domain_max: [max[0], max[1], max[2]], data })
}
