// SPDX-License-Identifier: GPL-3.0-only
//! A 3D colour lookup table read from a `.cube` file (model/CubeLut.kt): the Adobe / Resolve text
//! format most colour-grading tools export. `data` holds size³ RGB triples with red changing
//! fastest, then green, then blue. Inputs are mapped from domain_min..domain_max to the table.

pub const MIN_SIZE: usize = 2;
/// 96³ is far beyond what any common LUT uses (17, 32, 33, 64, 65) and keeps memory bounded.
pub const MAX_SIZE: usize = 96;

#[derive(Clone, Debug)]
pub struct CubeLut {
    pub title: Option<String>,
    pub size: usize,
    pub domain_min: [f32; 3],
    pub domain_max: [f32; 3],
    pub data: Vec<f32>,
}

/// Reads a `.cube` file; Err holds a short reason when it isn't a usable 3D LUT.
pub fn parse(text: &str) -> Result<CubeLut, String> {
    let mut title = None;
    let mut size = 0usize;
    let mut min = [0f32; 3];
    let mut max = [1f32; 3];
    let mut data: Option<Vec<f32>> = None;
    let mut n = 0usize;
    let floats = |s: &str| -> Vec<Option<f32>> { s.split_whitespace().map(|p| p.parse::<f32>().ok().filter(|v| v.is_finite())).collect() };
    for raw in text.lines() {
        let line = raw.split('#').next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }
        let first = line.chars().next().unwrap();
        if first.is_ascii_digit() || first == '-' || first == '+' || first == '.' {
            let d = data.as_mut().ok_or("data before LUT_3D_SIZE")?;
            let parts: Vec<&str> = line.split_whitespace().collect();
            if parts.len() < 3 {
                return Err("bad data line".into());
            }
            if n + 3 > d.len() {
                return Err("too many data lines".into());
            }
            for p in parts.iter().take(3) {
                let v: f32 = p.parse().map_err(|_| "bad number")?;
                if !v.is_finite() {
                    return Err("bad number".into());
                }
                d[n] = v;
                n += 1;
            }
            continue;
        }
        let key_raw = line.split([' ', '\t']).next().unwrap_or("");
        let key = key_raw.to_uppercase();
        let rest = line[key_raw.len()..].trim();
        match key.as_str() {
            "TITLE" => {
                let t: String = rest.trim_matches('"').chars().take(60).collect();
                title = (!t.trim().is_empty()).then_some(t);
            }
            "LUT_1D_SIZE" => return Err("1D LUTs aren't supported".into()),
            "LUT_3D_SIZE" => {
                if data.is_some() {
                    return Err("LUT_3D_SIZE given twice".into());
                }
                size = rest.parse().map_err(|_| "bad LUT_3D_SIZE")?;
                if !(MIN_SIZE..=MAX_SIZE).contains(&size) {
                    return Err(format!("size {size} is out of range"));
                }
                data = Some(vec![0.0; size * size * size * 3]);
            }
            "DOMAIN_MIN" | "DOMAIN_MAX" => {
                let v = floats(rest);
                if v.len() != 3 || v.iter().any(|x| x.is_none()) {
                    return Err(format!("bad {key}"));
                }
                let target = if key == "DOMAIN_MIN" { &mut min } else { &mut max };
                for (i, x) in v.into_iter().enumerate() {
                    target[i] = x.unwrap();
                }
            }
            // Resolve's variant of the domain for 3D tables.
            "LUT_3D_INPUT_RANGE" => {
                let v = floats(rest);
                if v.len() != 2 || v.iter().any(|x| x.is_none()) {
                    return Err(format!("bad {key}"));
                }
                min = [v[0].unwrap(); 3];
                max = [v[1].unwrap(); 3];
            }
            _ => {}
        }
    }
    let d = data.ok_or("no LUT_3D_SIZE")?;
    if n != d.len() {
        return Err(format!("expected {} entries, found {}", d.len() / 3, n / 3));
    }
    if (0..3).any(|i| max[i] <= min[i]) {
        return Err("empty domain".into());
    }
    Ok(CubeLut { title, size, domain_min: min, domain_max: max, data: d })
}

#[cfg(test)]
mod tests {
    #[test]
    fn parses_identity() {
        let mut s = String::from("TITLE \"x\"\nLUT_3D_SIZE 2\n");
        for b in 0..2 {
            for g in 0..2 {
                for r in 0..2 {
                    s += &format!("{r} {g} {b}\n");
                }
            }
        }
        let l = super::parse(&s).unwrap();
        assert_eq!(l.size, 2);
        assert_eq!(l.title.as_deref(), Some("x"));
        assert!(super::parse("LUT_1D_SIZE 4").is_err());
    }
}
