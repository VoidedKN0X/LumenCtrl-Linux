// SPDX-License-Identifier: GPL-3.0-only
//! App preferences (data/Settings.kt), kept as JSON in `config_dir()/settings.json` (Android keeps
//! them in private SharedPreferences, under the same key names used here), plus the settings
//! file export and import ("lumen-settings" v1, the same JSON as Android's). Importing a file may
//! only make privacy stricter (see import_rules).

use std::path::{Path, PathBuf};

use serde_json::{Map, Value, json};

use crate::intact;
use crate::data::import_rules;
use crate::data::paths;
use crate::i18n::t;

/// "Lock again": how long you can be away before the app lock asks again.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LockTimeout {
    Immediately,
    Minute1,
    Minutes5,
    Minutes15,
    Hour1,
    Restart,
}

impl LockTimeout {
    pub const ALL: [LockTimeout; 6] = [Self::Immediately, Self::Minute1, Self::Minutes5, Self::Minutes15, Self::Hour1, Self::Restart];

    /// The Android enum name (what is stored).
    pub fn name(self) -> &'static str {
        match self {
            Self::Immediately => "IMMEDIATELY",
            Self::Minute1 => "MINUTE_1",
            Self::Minutes5 => "MINUTES_5",
            Self::Minutes15 => "MINUTES_15",
            Self::Hour1 => "HOUR_1",
            Self::Restart => "RESTART",
        }
    }

    pub fn from_name(s: &str) -> Option<LockTimeout> {
        Self::ALL.into_iter().find(|l| l.name() == s)
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Immediately => t("As soon as you leave the app"),
            Self::Minute1 => t("After 1 minute away"),
            Self::Minutes5 => t("After 5 minutes away"),
            Self::Minutes15 => t("After 15 minutes away"),
            Self::Hour1 => t("After 1 hour away"),
            Self::Restart => t("Only when the app restarts"),
        }
    }

    /// Time away before locking again; -1 = only when the app restarts.
    pub fn millis(self) -> i64 {
        match self {
            Self::Immediately => 0,
            Self::Minute1 => 60_000,
            Self::Minutes5 => 5 * 60_000,
            Self::Minutes15 => 15 * 60_000,
            Self::Hour1 => 60 * 60_000,
            Self::Restart => -1,
        }
    }

    /// The same in seconds (-1 = only on restart).
    pub fn secs(self) -> i64 {
        let m = self.millis();
        if m < 0 { -1 } else { m / 1000 }
    }
}

/// The export file formats (render/Exporter.kt ExportFormat), settings-side.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExportFormat {
    Jpeg,
    Png,
    Webp,
    Heic,
    Avif,
}

impl ExportFormat {
    pub const ALL: [ExportFormat; 5] = [Self::Jpeg, Self::Png, Self::Webp, Self::Heic, Self::Avif];

    /// The Android enum name ("JPEG", "PNG", "WEBP", "HEIC", "AVIF").
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Jpeg => "JPEG",
            Self::Png => "PNG",
            Self::Webp => "WEBP",
            Self::Heic => "HEIC",
            Self::Avif => "AVIF",
        }
    }
    pub fn from_name(s: &str) -> Option<ExportFormat> {
        Self::ALL.into_iter().find(|f| f.as_str() == s)
    }
    pub fn label(self) -> &'static str {
        match self {
            Self::Jpeg => "JPEG",
            Self::Png => "PNG",
            Self::Webp => "WebP",
            Self::Heic => "HEIC",
            Self::Avif => "AVIF",
        }
    }
    /// HEIC and AVIF are written without EXIF (so without any metadata).
    pub fn heif(self) -> bool {
        matches!(self, Self::Heic | Self::Avif)
    }
}

/// What metadata an export keeps.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MetadataMode {
    NoLocation,
    All,
    None,
}

impl MetadataMode {
    pub const ALL: [MetadataMode; 3] = [Self::NoLocation, Self::All, Self::None];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::NoLocation => "NO_LOCATION",
            Self::All => "ALL",
            Self::None => "NONE",
        }
    }
    pub fn from_name(s: &str) -> Option<MetadataMode> {
        Self::ALL.into_iter().find(|f| f.as_str() == s)
    }
    pub fn label(self) -> &'static str {
        match self {
            Self::NoLocation => t("Keep, remove location"),
            Self::All => t("Keep all"),
            Self::None => t("Strip all"),
        }
    }
}

/// Export metadata choices from least to most private.
const METADATA_STRICTNESS: [MetadataMode; 3] = [MetadataMode::All, MetadataMode::NoLocation, MetadataMode::None];

#[derive(Clone, Debug, PartialEq)]
pub struct ExportOptions {
    pub format: ExportFormat,
    pub quality: i32,
    /// Long edge cap in pixels; None = full resolution.
    pub max_dim: Option<i32>,
    pub metadata: MetadataMode,
    pub watermark: Option<String>,
    /// Embed the edit settings in EXIF (Lumen's unsigned stand-in for content credentials).
    pub embed_edit_record: bool,
    /// Write Ultra HDR (JPEG + gain map) when the edit has HDR on.
    pub hdr: bool,
}

impl Default for ExportOptions {
    fn default() -> Self {
        ExportOptions {
            format: ExportFormat::Jpeg,
            quality: 92,
            max_dim: None,
            metadata: MetadataMode::NoLocation,
            watermark: None,
            embed_edit_record: true,
            hdr: true,
        }
    }
}

/// The accent names (ui/ctrl/CtrlTheme.kt ACCENTS), by index.
pub const ACCENTS: [&str; 4] = ["Lavender", "Ember", "Sky", "Chalk"];

pub fn accent_name(i: usize) -> String {
    ACCENTS.get(i).map(|n| t(n).to_string()).unwrap_or_else(|| "?".into())
}

pub fn on_off(b: bool) -> String {
    t(if b { "On" } else { "Off" }).to_string()
}

/// Light or dark (Linux addition): "system", "light", "dark" or "black".
pub const THEMES: [&str; 4] = ["system", "light", "dark", "black"];

pub const FILE_FORMAT: &str = "lumen-settings";

/// What a settings file would set.
#[derive(Clone, Debug, PartialEq)]
pub struct Incoming {
    pub hide_in_screenshots: bool,
    pub hide_in_recents: bool,
    pub accent: usize,
    pub export: ExportOptions,
    /// Video export at the clip's own frame rate. None: the file doesn't say (written before the
    /// choice existed, or by the Android app), so the choice stays as it is.
    pub video_keep_fps: Option<bool>,
}

/// One setting that an import would change: its name, the value now and the value from the file.
#[derive(Clone, Debug, PartialEq)]
pub struct Change {
    pub label: String,
    pub from: String,
    pub to: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Settings {
    path: PathBuf,
    pub lock_timeout: LockTimeout,
    pub hide_in_screenshots: bool,
    pub hide_in_recents: bool,
    pub accent: usize,
    pub theme: String,
    pub export: ExportOptions,
    /// Video export: the source's frame rate (up to 60) instead of 30 frames a second.
    pub video_keep_fps: bool,
}

fn int(o: &Value, k: &str, d: i64) -> i64 {
    match o.get(k) {
        Some(Value::Number(n)) => n.as_i64().or_else(|| n.as_f64().map(|f| f as i64)).unwrap_or(d),
        Some(Value::String(s)) => s.trim().parse::<f64>().map(|f| f as i64).unwrap_or(d),
        _ => d,
    }
}
fn boolean(o: &Value, k: &str, d: bool) -> bool {
    match o.get(k) {
        Some(Value::Bool(b)) => *b,
        Some(Value::String(s)) if s.eq_ignore_ascii_case("true") => true,
        Some(Value::String(s)) if s.eq_ignore_ascii_case("false") => false,
        _ => d,
    }
}
fn string<'a>(o: &'a Value, k: &str) -> &'a str {
    o.get(k).and_then(|v| v.as_str()).unwrap_or("")
}

impl Settings {
    /// The app's settings (defaults where nothing is stored yet).
    pub fn load() -> Settings {
        Self::load_from(&paths::config_dir().join("settings.json"))
    }

    /// Settings kept in any file (tests).
    pub fn load_from(path: &Path) -> Settings {
        let bytes = intact::bytes(path);
        let o: Value = bytes.as_ref().ok().and_then(|b| b.as_ref()).and_then(|b| serde_json::from_slice(b).ok()).filter(Value::is_object).unwrap_or(Value::Null);
        // There, but it can't be read: the app then locks again as soon as you leave it.
        let suspect = o.is_null() && !matches!(bytes, Ok(None));
        let theme = string(&o, "theme");
        let s = Settings {
            path: path.to_path_buf(),
            lock_timeout: if suspect { LockTimeout::Immediately } else { LockTimeout::from_name(string(&o, "lockTimeout")).unwrap_or(LockTimeout::Minute1) },
            hide_in_screenshots: boolean(&o, "hideShots", false),
            hide_in_recents: boolean(&o, "hideRecents", false),
            accent: int(&o, "accent", 0).clamp(0, ACCENTS.len() as i64 - 1) as usize,
            theme: if THEMES.contains(&theme) { theme.to_string() } else { "system".into() },
            export: ExportOptions {
                format: ExportFormat::from_name(o.get("exFormat").and_then(|v| v.as_str()).unwrap_or("JPEG")).unwrap_or(ExportFormat::Jpeg),
                quality: int(&o, "exQuality", 92) as i32,
                max_dim: Some(int(&o, "exMax", 0) as i32).filter(|&m| m > 0),
                metadata: MetadataMode::from_name(o.get("exMeta").and_then(|v| v.as_str()).unwrap_or("NO_LOCATION")).unwrap_or(MetadataMode::NoLocation),
                watermark: Some(string(&o, "exWatermark").to_string()).filter(|w| !w.trim().is_empty()),
                embed_edit_record: boolean(&o, "exRecord", true),
                hdr: boolean(&o, "exHdr", true),
            },
            video_keep_fps: boolean(&o, "vidKeepFps", false),
        };
        if suspect && intact::damaged(path) == intact::State::Damaged {
            s.save();
        }
        s
    }

    fn save(&self) {
        let e = &self.export;
        let o = json!({
            "lockTimeout": self.lock_timeout.name(),
            "hideShots": self.hide_in_screenshots,
            "hideRecents": self.hide_in_recents,
            "accent": self.accent,
            "theme": self.theme,
            "exFormat": e.format.as_str(),
            "exQuality": e.quality,
            "exMax": e.max_dim.unwrap_or(0),
            "exMeta": e.metadata.as_str(),
            "exWatermark": e.watermark.clone().unwrap_or_default(),
            "exRecord": e.embed_edit_record,
            "exHdr": e.hdr,
            "vidKeepFps": self.video_keep_fps,
        });
        let _ = intact::write(&self.path, serde_json::to_string_pretty(&o).unwrap_or_default().as_bytes());
    }

    pub fn update_lock_timeout(&mut self, v: LockTimeout) {
        self.lock_timeout = v;
        self.save();
    }
    pub fn update_hide_in_screenshots(&mut self, v: bool) {
        self.hide_in_screenshots = v;
        self.save();
    }
    pub fn update_hide_in_recents(&mut self, v: bool) {
        self.hide_in_recents = v;
        self.save();
    }
    pub fn update_accent(&mut self, i: usize) {
        self.accent = i.min(ACCENTS.len() - 1);
        self.save();
    }
    pub fn update_theme(&mut self, theme: &str) {
        if THEMES.contains(&theme) {
            self.theme = theme.to_string();
            self.save();
        }
    }
    pub fn update_export(&mut self, o: ExportOptions) {
        self.export = o;
        self.save();
    }

    /// Back to the defaults ("Forgot PIN?").
    pub fn reset_all(&mut self) {
        let _ = std::fs::remove_file(&self.path);
        if let Some(d) = self.path.parent() {
            intact::forget(d);
        }
        *self = Self::load_from(&self.path.clone());
    }

    // ---- Settings file (export and import) ----

    /// The settings as a small JSON file: privacy switches, accent and export defaults. Never the
    /// app lock or anything secret; importing one can't turn the app lock off.
    pub fn to_file_json(&self) -> String {
        let e = &self.export;
        let o = json!({
            "format": FILE_FORMAT, "version": 1,
            "hideInScreenshots": self.hide_in_screenshots, "hideInRecents": self.hide_in_recents, "accent": self.accent,
            "export": {
                "format": e.format.as_str(), "quality": e.quality, "maxDim": e.max_dim.unwrap_or(0),
                "metadata": e.metadata.as_str(), "watermark": e.watermark.clone().unwrap_or_default(),
                "embedEditRecord": e.embed_edit_record, "hdr": e.hdr,
            },
            "videoKeepFps": self.video_keep_fps,
        });
        serde_json::to_string_pretty(&o).unwrap_or_default()
    }

    /// What these settings are now, in the shape of a file (to see whether a file changes anything).
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn current(&self) -> Incoming {
        Incoming { hide_in_screenshots: self.hide_in_screenshots, hide_in_recents: self.hide_in_recents, accent: self.accent, export: self.export.clone(), video_keep_fps: Some(self.video_keep_fps) }
    }

    /// A settings file can only make privacy stricter, never weaker: "Hide in screenshots" and
    /// "Hide in recent apps" stay on if they are on now, and the export metadata choice only moves
    /// towards removing more (Keep all -> Remove location -> Strip all).
    pub fn stricter(&self, i: &Incoming) -> Incoming {
        Incoming {
            hide_in_screenshots: import_rules::keep_on(self.hide_in_screenshots, i.hide_in_screenshots),
            hide_in_recents: import_rules::keep_on(self.hide_in_recents, i.hide_in_recents),
            accent: i.accent,
            export: ExportOptions { metadata: import_rules::stricter_of(&self.export.metadata, &i.export.metadata, &METADATA_STRICTNESS), ..i.export.clone() },
            video_keep_fps: i.video_keep_fps,
        }
    }

    /// What importing `raw` would change, with Android's labels.
    pub fn changes_from(&self, raw: &Incoming) -> Vec<Change> {
        let i = self.stricter(raw);
        let mut out = vec![];
        let mut add = |label: &'static str, a: String, b: String| {
            if a != b {
                out.push(Change { label: t(label).to_string(), from: a, to: b });
            }
        };
        add("Hide in screenshots", on_off(self.hide_in_screenshots), on_off(i.hide_in_screenshots));
        add("Hide in recent apps", on_off(self.hide_in_recents), on_off(i.hide_in_recents));
        add("Accent color", accent_name(self.accent), accent_name(i.accent));
        let (e, n) = (&self.export, &i.export);
        add("Format", e.format.label().into(), n.format.label().into());
        add("Quality", e.quality.to_string(), n.quality.to_string());
        let dim = |d: Option<i32>| d.map(|d| d.to_string()).unwrap_or_else(|| t("Full").to_string());
        add("Long edge", dim(e.max_dim), dim(n.max_dim));
        add("Metadata", e.metadata.label().into(), n.metadata.label().into());
        add("Watermark", e.watermark.clone().unwrap_or_else(|| on_off(false)), n.watermark.clone().unwrap_or_else(|| on_off(false)));
        add("Embed edit record", on_off(e.embed_edit_record), on_off(n.embed_edit_record));
        add("Ultra HDR", on_off(e.hdr), on_off(n.hdr));
        let fps = |keep: bool| t(if keep { "Same as source" } else { "30 fps" }).to_string();
        add("Video frame rate", fps(self.video_keep_fps), fps(i.video_keep_fps.unwrap_or(self.video_keep_fps)));
        out
    }

    /// Applies a settings file (through `stricter`).
    pub fn apply(&mut self, raw: &Incoming) {
        let i = self.stricter(raw);
        self.hide_in_screenshots = i.hide_in_screenshots;
        self.hide_in_recents = i.hide_in_recents;
        self.accent = i.accent.min(ACCENTS.len() - 1);
        self.export = i.export;
        if let Some(keep) = i.video_keep_fps {
            self.video_keep_fps = keep;
        }
        self.save();
    }
}

/// Reads a settings file; values that don't make sense fall back to the defaults. Err if it
/// isn't one. (Android reads at most 256 KB of the file: callers should do the same.)
pub fn parse_file(text: &str, accents: usize) -> Result<Incoming, String> {
    let o: Value = serde_json::from_str(text).map_err(|e| e.to_string())?;
    if !o.is_object() || string(&o, "format") != FILE_FORMAT {
        return Err("not a LumenCtrl settings file".into());
    }
    let empty = Value::Object(Map::new());
    let e = o.get("export").filter(|v| v.is_object()).unwrap_or(&empty);
    let export = ExportOptions {
        format: ExportFormat::from_name(string(e, "format")).unwrap_or(ExportFormat::Jpeg),
        quality: int(e, "quality", 92).clamp(50, 100) as i32,
        max_dim: Some(int(e, "maxDim", 0)).filter(|m| (256..=20000).contains(m)).map(|m| m as i32),
        metadata: MetadataMode::from_name(string(e, "metadata")).unwrap_or(MetadataMode::NoLocation),
        watermark: Some(string(e, "watermark").chars().take(60).collect::<String>()).filter(|w| !w.trim().is_empty()),
        embed_edit_record: boolean(e, "embedEditRecord", true),
        hdr: boolean(e, "hdr", true),
    };
    let accent = int(&o, "accent", 0);
    Ok(Incoming {
        hide_in_screenshots: boolean(&o, "hideInScreenshots", false),
        hide_in_recents: boolean(&o, "hideInRecents", false),
        accent: if accent >= 0 && (accent as usize) < accents { accent as usize } else { 0 },
        export,
        video_keep_fps: o.get("videoKeepFps").and_then(Value::as_bool),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_frame_rate_choice_travels_in_the_settings_file() {
        let p = temp("fps");
        let mut s = Settings::load_from(&p);
        assert!(!s.video_keep_fps);
        // A file written with the choice on turns it on, and says so beforehand.
        let mut on = Settings::load_from(&temp("fps-on"));
        on.video_keep_fps = true;
        let file = on.to_file_json();
        assert!(file.contains("\"videoKeepFps\": true"));
        let raw = parse_file(&file, ACCENTS.len()).unwrap();
        assert_eq!(raw.video_keep_fps, Some(true));
        let changes = s.changes_from(&raw);
        assert!(changes.iter().any(|c| c.from == "30 fps" && c.to == "Same as source"), "{changes:?}");
        s.apply(&raw);
        assert!(s.video_keep_fps);
        assert!(Settings::load_from(&p).video_keep_fps);
        // A file that doesn't say (an older one, or Android's) changes nothing about it.
        let old = file.replace("\"videoKeepFps\": true", "\"x\": 0");
        let raw = parse_file(&old, ACCENTS.len()).unwrap();
        assert_eq!(raw.video_keep_fps, None);
        assert!(s.changes_from(&raw).iter().all(|c| c.to != "30 fps"));
        s.apply(&raw);
        assert!(s.video_keep_fps);
    }

    fn temp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("lumen-settings-test-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        d.join("settings.json")
    }

    #[test]
    fn prefs_persist_and_reset() {
        let p = temp("prefs");
        let mut s = Settings::load_from(&p);
        assert_eq!(s.lock_timeout, LockTimeout::Minute1);
        assert_eq!(s.export, ExportOptions::default());
        s.update_lock_timeout(LockTimeout::Hour1);
        s.update_accent(2);
        s.update_theme("black");
        s.update_export(ExportOptions { format: ExportFormat::Avif, max_dim: Some(2048), watermark: Some("me".into()), ..Default::default() });
        let r = Settings::load_from(&p);
        assert_eq!(r, s);
        s.reset_all();
        assert_eq!(s, Settings::load_from(&temp("other")).clone_with_path(&p));
        assert_eq!(LockTimeout::Restart.secs(), -1);
    }

    impl Settings {
        fn clone_with_path(&self, p: &Path) -> Settings {
            Settings { path: p.to_path_buf(), ..self.clone() }
        }
    }

    #[test]
    fn settings_file_round_trip() {
        let mut s = Settings::load_from(&temp("file"));
        s.hide_in_recents = true;
        s.accent = 3;
        s.export = ExportOptions { format: ExportFormat::Webp, quality: 80, max_dim: Some(3000), metadata: MetadataMode::None, watermark: Some("w".into()), embed_edit_record: false, hdr: false };
        let i = parse_file(&s.to_file_json(), ACCENTS.len()).unwrap();
        assert_eq!(i, s.current());
        assert!(parse_file(r#"{"format":"other"}"#, 4).is_err());
        assert!(parse_file("x", 4).is_err());
        // Nonsense falls back to the defaults.
        let i = parse_file(r#"{"format":"lumen-settings","accent":9,"export":{"format":"GIF","quality":5,"maxDim":10,"metadata":"?"}}"#, 4).unwrap();
        assert_eq!(i.accent, 0);
        assert_eq!(i.export, ExportOptions { quality: 50, ..Default::default() });
    }

    #[test]
    fn import_only_makes_privacy_stricter() {
        let p = temp("strict");
        let mut s = Settings::load_from(&p);
        s.update_hide_in_screenshots(true);
        s.update_export(ExportOptions { metadata: MetadataMode::NoLocation, ..Default::default() });
        let raw = Incoming { hide_in_screenshots: false, hide_in_recents: true, accent: 1, export: ExportOptions { metadata: MetadataMode::All, quality: 70, ..Default::default() }, video_keep_fps: None };
        let st = s.stricter(&raw);
        assert!(st.hide_in_screenshots);
        assert!(st.hide_in_recents);
        assert_eq!(st.export.metadata, MetadataMode::NoLocation);
        let ch = s.changes_from(&raw);
        let labels: Vec<&str> = ch.iter().map(|c| c.label.as_str()).collect();
        assert_eq!(labels, ["Hide in recent apps", "Accent color", "Quality"]);
        assert_eq!(ch[1], Change { label: "Accent color".into(), from: "Lavender".into(), to: "Ember".into() });
        s.apply(&raw);
        let r = Settings::load_from(&p);
        assert!(r.hide_in_screenshots && r.hide_in_recents);
        assert_eq!(r.export.metadata, MetadataMode::NoLocation);
        assert_eq!(r.export.quality, 70);
        // Stricter metadata from a file is taken.
        let raw2 = Incoming { export: ExportOptions { metadata: MetadataMode::None, ..r.export.clone() }, ..r.current() };
        assert_eq!(r.stricter(&raw2).export.metadata, MetadataMode::None);
    }
}
