// SPDX-License-Identifier: GPL-3.0-only
//! Ctrl Tonal, the series' look (CtrlTheme.kt, Tonal.kt, Pulse.kt, Island.kt): every screen is built
//! from deep tones of one colour family (soft light ones in light mode), with cards as solid rounded
//! blocks one tone above the background and see-through floating pill bars in the bar tone.
//!
//! As on Android, the background, cards, borders and text tones come from the chosen accent (one of
//! four), and the soft tones of tiles, selected chips, the active tool and the bars from LumenCtrl's
//! mint; with "Colour from wallpaper" on (the default) and an accent colour set in the phone's
//! settings, all of them come from that colour instead, and so does the mint accent's fill. Light or
//! dark: System (Phosh's setting through libadwaita's StyleManager), Light, Dark or Black.

use std::cell::{Cell, RefCell};

/// LumenCtrl's mint: the seed of the soft tones (PulseColors) when wallpaper colours are off.
const MINT: Rgb = Rgb(0x34 as f32 / 255.0, 0xD3 as f32 / 255.0, 0x99 as f32 / 255.0);

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Rgb(pub f32, pub f32, pub f32);

fn byte(v: f32) -> u8 {
    (v.clamp(0.0, 1.0) * 255.0 + 0.5) as u8
}

impl Rgb {
    fn hex(self) -> String {
        format!("#{:02X}{:02X}{:02X}", byte(self.0), byte(self.1), byte(self.2))
    }
    fn rgba(self, a: f32) -> String {
        format!("rgba({}, {}, {}, {a})", byte(self.0), byte(self.1), byte(self.2))
    }
    /// Mixes towards [o] by [f] (Compose's lerp).
    pub fn lerp(self, o: Rgb, f: f32) -> Rgb {
        Rgb(self.0 + (o.0 - self.0) * f, self.1 + (o.1 - self.1) * f, self.2 + (o.2 - self.2) * f)
    }
}

fn rgb(hex: u32) -> Rgb {
    Rgb(((hex >> 16) & 0xFF) as f32 / 255.0, ((hex >> 8) & 0xFF) as f32 / 255.0, (hex & 0xFF) as f32 / 255.0)
}

fn hue(c: Rgb) -> f32 {
    let Rgb(r, g, b) = c;
    let max = r.max(g).max(b);
    let min = r.min(g).min(b);
    let d = max - min;
    if d == 0.0 {
        return 0.0;
    }
    let h = if max == r {
        ((g - b) / d) % 6.0
    } else if max == g {
        (b - r) / d + 2.0
    } else {
        (r - g) / d + 4.0
    } * 60.0;
    if h < 0.0 { h + 360.0 } else { h }
}

fn hsl(hue: f32, s: f32, l: f32) -> Rgb {
    let h = ((hue % 360.0) + 360.0) % 360.0;
    let c = (1.0 - (2.0 * l - 1.0).abs()) * s;
    let x = c * (1.0 - ((h / 60.0) % 2.0 - 1.0).abs());
    let m = l - c / 2.0;
    let (r, g, b) = match h {
        h if h < 60.0 => (c, x, 0.0),
        h if h < 120.0 => (x, c, 0.0),
        h if h < 180.0 => (0.0, c, x),
        h if h < 240.0 => (0.0, x, c),
        h if h < 300.0 => (x, 0.0, c),
        _ => (c, 0.0, x),
    };
    Rgb(r + m, g + m, b + m)
}

/// Ctrl Tonal's tones (Tonal.kt): dark mode is deep and close to black: [background] is the darkest
/// tone, cards sit one step up on [surface], small things (icon tiles, chips) one more on [raised],
/// and floating bars on [highest].
#[derive(Clone, Copy, Debug)]
pub struct Tonal {
    pub background: Rgb,
    pub surface: Rgb,
    pub raised: Rgb,
    pub highest: Rgb,
    pub primary: Rgb,
    pub on_primary: Rgb,
    pub primary_container: Rgb,
    pub on_primary_container: Rgb,
    pub text: Rgb,
    pub muted: Rgb,
}

impl Tonal {
    /// Worked out from one colour: hue kept, tones set per role (Tonal.fromSeed).
    pub fn from_seed(seed: Rgb, dark: bool) -> Tonal {
        let h = hue(seed);
        if dark {
            Tonal {
                background: hsl(h, 0.18, 0.055),
                surface: hsl(h, 0.13, 0.11),
                raised: hsl(h, 0.12, 0.145),
                highest: hsl(h, 0.11, 0.19),
                primary: hsl(h, 0.75, 0.80),
                on_primary: hsl(h, 0.55, 0.18),
                primary_container: hsl(h, 0.42, 0.27),
                on_primary_container: hsl(h, 0.80, 0.90),
                text: hsl(h, 0.12, 0.92),
                muted: hsl(h, 0.10, 0.72),
            }
        } else {
            Tonal {
                background: hsl(h, 0.30, 0.975),
                surface: hsl(h, 0.25, 0.935),
                raised: hsl(h, 0.22, 0.905),
                highest: hsl(h, 0.20, 0.88),
                primary: hsl(h, 0.60, 0.33),
                on_primary: Rgb(1.0, 1.0, 1.0),
                primary_container: hsl(h, 0.60, 0.86),
                on_primary_container: hsl(h, 0.60, 0.15),
                text: hsl(h, 0.15, 0.10),
                muted: hsl(h, 0.10, 0.35),
            }
        }
    }
}

/// The four accents (ui/ctrl/CtrlTheme.kt ACCENTS): English name, dark fill, light fill, light on-fill, light text.
pub const ACCENTS: [(&str, &str, &str, &str, &str); 4] = [
    ("Lavender", "#34D399", "#34D399", "#000000", "#0B7A5C"),
    ("Ember", "#FF6A2B", "#FF6A2B", "#000000", "#B8400F"),
    ("Sky", "#5CC8FF", "#5CC8FF", "#000000", "#0A6E9E"),
    ("Chalk", "#F4F5F7", "#111216", "#F3F4F7", "#111216"),
];

pub const CHOICES: [(&str, &str); 4] = [("system", "System"), ("light", "Light"), ("dark", "Dark"), ("black", "Black")];

thread_local! {
    /// "Colour from wallpaper", as on Android (on by default).
    static WALLPAPER: Cell<bool> = const { Cell::new(true) };
    static ACCENT: Cell<usize> = const { Cell::new(0) };
    static CHOICE: RefCell<String> = const { RefCell::new(String::new()) };
    static PROVIDER: RefCell<Option<gtk::CssProvider>> = const { RefCell::new(None) };
}

fn parse(hex: &str) -> Rgb {
    rgb(u32::from_str_radix(hex.trim_start_matches('#'), 16).unwrap_or(0))
}

/// The wallpaper colour: the system accent when "Colour from wallpaper" is on and the desktop has one.
fn system() -> Option<Rgb> {
    let sm = adw::StyleManager::default();
    if WALLPAPER.with(|w| w.get()) && sm.is_system_supports_accent_colors() {
        let c = sm.accent_color_rgba();
        return Some(Rgb(c.red(), c.green(), c.blue()));
    }
    None
}

/// The CSS variables of the current look.
fn css(dark: bool, black: bool) -> String {
    let sys = system();
    let i = ACCENT.with(|a| a.get()).min(ACCENTS.len() - 1);
    let a = ACCENTS[i];
    // The page tones: from the wallpaper, or from the chosen accent (PulseAccent.tonal(a.dark)).
    let t = Tonal::from_seed(sys.unwrap_or(parse(a.1)), dark);
    // The soft tones (PulseColors: Tile, TabFill, TabInk, BarTone, Strong): from the wallpaper, or mint.
    let p = Tonal::from_seed(sys.unwrap_or(MINT), dark);
    // The accent fill and text: the first accent follows the wallpaper (PulseAccent.fill / ink).
    let (fill, on_fill, ink) = if dark {
        let f = if i == 0 { sys.map(|s| Tonal::from_seed(s, true).primary).unwrap_or(parse(a.1)) } else { parse(a.1) };
        (f, Rgb(0.0, 0.0, 0.0), f)
    } else {
        let f = if i == 0 { sys.map(|s| Tonal::from_seed(s, true).primary).unwrap_or(parse(a.2)) } else { parse(a.2) };
        let ink = if i == 0 { sys.map(|s| Tonal::from_seed(s, false).primary).unwrap_or(parse(a.4)) } else { parse(a.4) };
        (f, parse(a.3), ink)
    };
    let bg = if black && dark { Rgb(0.0, 0.0, 0.0) } else { t.background };
    // The fixed parts of the Ctrl palette (SignalDark / SignalLight and LumenCtrl's extra tokens).
    let (dim, error, on_error, warn, critical, second, container, on_container, error_box, on_error_box, stale) = if dark {
        ("#7A7E87", "#FB7185", "#000000", "#FBCB6B", "#FFB4AB", "#22D3EE", "#0F3D2E", "#A7F3D0", "#93000A", "#FFDAD6", "#2A2416")
    } else {
        ("#747882", "#D12B4A", "#FFFFFF", "#8A5A00", "#BA1A1A", "#0E7490", "#C9F5E3", "#003827", "#FFDAD6", "#410002", "#FBEFD5")
    };
    let edge = if dark { "rgba(255, 255, 255, 0.07)" } else { "rgba(255, 255, 255, 0.6)" };
    format!(
        ":root {{
  --accent-bg-color: {fill};
  --accent-fg-color: {on_fill};
  --accent-color: {ink};
  --window-bg-color: {bg};
  --window-fg-color: {text};
  --view-bg-color: {bg};
  --view-fg-color: {text};
  --headerbar-bg-color: {bg};
  --headerbar-fg-color: {text};
  --headerbar-backdrop-color: {bg};
  --headerbar-shade-color: transparent;
  --headerbar-border-color: transparent;
  --card-bg-color: {surface};
  --card-fg-color: {text};
  --popover-bg-color: {nav};
  --popover-fg-color: {text};
  --dialog-bg-color: {surface};
  --dialog-fg-color: {text};
  --sidebar-bg-color: {bg};
  --thumbnail-bg-color: {surface};
  --destructive-bg-color: {error};
  --destructive-fg-color: {on_error};
  --destructive-color: {error};
  --error-bg-color: {error};
  --error-fg-color: {on_error};
  --error-color: {error};
  --ctrl-raised: {raised};
  --ctrl-border: {raised};
  --ctrl-border-strong: {nav};
  --ctrl-divider: {raised};
  --ctrl-track: {raised};
  --ctrl-muted: {muted};
  --ctrl-dim: {dim};
  --ctrl-nav: {nav};
  --ctrl-tile: {tile};
  --ctrl-tab-fill: {tab_fill};
  --ctrl-tab-ink: {tab_ink};
  --ctrl-strong: {strong};
  --ctrl-on-strong: {on_strong};
  --ctrl-bar: {bar};
  --ctrl-highest: {highest};
  --ctrl-bar-edge: {edge};
  --ctrl-ok: {ink};
  --ctrl-warn: {warn};
  --ctrl-critical: {critical};
  --ctrl-second: {second};
  --ctrl-container: {container};
  --ctrl-on-container: {on_container};
  --ctrl-error-container: {error_box};
  --ctrl-on-error-container: {on_error_box};
  --ctrl-stale-container: {stale};
}}
",
        fill = fill.hex(),
        on_fill = on_fill.hex(),
        ink = ink.hex(),
        bg = bg.hex(),
        text = t.text.hex(),
        surface = t.surface.hex(),
        raised = t.raised.hex(),
        nav = t.highest.hex(),
        muted = t.muted.hex(),
        tile = p.raised.hex(),
        tab_fill = p.primary_container.hex(),
        tab_ink = p.on_primary_container.hex(),
        strong = p.primary.hex(),
        on_strong = p.on_primary.hex(),
        // The floating bars: the mint's highest tone, 42% see-through (islandBar).
        // The floating bars over a blur of what's under them (blurbar.rs); solid without the blur.
        bar = p.highest.rgba(0.42),
        highest = p.highest.hex(),
    )
}

fn load_palette() {
    let Some(display) = gtk::gdk::Display::default() else { return };
    let dark = adw::StyleManager::default().is_dark();
    let black = CHOICE.with(|c| c.borrow().as_str() == "black");
    let provider = gtk::CssProvider::new();
    provider.load_from_string(&css(dark, black));
    PROVIDER.with(|p| {
        if let Some(old) = p.borrow_mut().take() {
            gtk::style_context_remove_provider_for_display(&display, &old);
        }
        // Above libadwaita's own colours, below the app's rules.
        gtk::style_context_add_provider_for_display(&display, &provider, gtk::STYLE_PROVIDER_PRIORITY_APPLICATION - 1);
        p.replace(Some(provider));
    });
}

/// Call once at startup with the GResource prefix holding the CSS rules.
pub fn init(resource_prefix: &str, choice: &str, accent: usize, wallpaper: bool) {
    WALLPAPER.with(|w| w.set(wallpaper));
    ACCENT.with(|a| a.set(accent.min(ACCENTS.len() - 1)));
    let sm = adw::StyleManager::default();
    sm.connect_dark_notify(|_| load_palette());
    // The phone's accent colour changed in its settings.
    sm.connect_accent_color_notify(|_| load_palette());
    if let Some(display) = gtk::gdk::Display::default() {
        let rules = gtk::CssProvider::new();
        rules.load_from_resource(&format!("{resource_prefix}/style.css"));
        gtk::style_context_add_provider_for_display(&display, &rules, gtk::STYLE_PROVIDER_PRIORITY_APPLICATION);
    }
    apply(choice);
}

pub fn apply(choice: &str) {
    CHOICE.with(|c| c.replace(choice.to_string()));
    let sm = adw::StyleManager::default();
    sm.set_color_scheme(match choice {
        "light" => adw::ColorScheme::ForceLight,
        "dark" | "black" => adw::ColorScheme::ForceDark,
        _ => adw::ColorScheme::Default,
    });
    load_palette();
}

/// Picks one of [ACCENTS].
pub fn set_accent(i: usize) {
    ACCENT.with(|a| a.set(i.min(ACCENTS.len() - 1)));
    load_palette();
}

/// "Colour from wallpaper" (as on Android).
pub fn set_wallpaper(on: bool) {
    WALLPAPER.with(|w| w.set(on));
    load_palette();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mint_tones_match_android() {
        let d = Tonal::from_seed(MINT, true);
        assert_eq!(d.background.hex(), "#0C110F");
        assert_eq!(d.primary_container.hex(), "#28624D");
        let l = Tonal::from_seed(MINT, false);
        assert_eq!(l.primary.hex(), "#228762");
    }
}
