//! App color themes (`console`, `solar`, `forrest`, plus user-defined overrides
//! under `themes` in config.json).
use crate::paint::ramps::{Ramp, RAMP_HEAT, RAMP_ICE, RAMP_SPECTRUM};
use ratatui::style::Color;
use serde_json::Value;

pub type RampStop = (f64, (u8, u8, u8));

#[derive(Debug, Clone, PartialEq)]
pub struct ThemeRamps {
    pub heat: Vec<RampStop>,
    pub spectrum: Vec<RampStop>,
    pub ice: Vec<RampStop>,
}

impl ThemeRamps {
    pub fn stops(&self, ramp: Ramp) -> &[RampStop] {
        match ramp {
            Ramp::Heat => &self.heat,
            Ramp::Spectrum => &self.spectrum,
            Ramp::Ice => &self.ice,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Theme {
    pub name: String,
    pub bg: Color,
    pub surface: Color,
    pub fg: Color,
    pub fg_bright: Color,
    pub dim: Color,
    pub border: Color,
    pub header_bg: Color,
    pub header_fg: Color,
    pub button_bg: Color,
    pub button_fg: Color,
    pub accent: Color,
    pub ok: Color,
    pub warn: Color,
    pub err: Color,
    pub info: Color,
    pub alt: Color,
    pub rail: Color,
    pub ramps: ThemeRamps,
}

impl Default for Theme {
    fn default() -> Self {
        Self::console()
    }
}

impl Theme {
    pub fn builtin_names() -> &'static [&'static str] {
        &["console", "solar", "forrest"]
    }

    pub fn builtin(name: &str) -> Self {
        match name.to_ascii_lowercase().as_str() {
            "solar" | "solarized" => Self::solar(),
            "forrest" | "forest" => Self::forrest(),
            _ => Self::console(),
        }
    }

    /// Default xterm-inspired console theme (matches classic lsmtop palette).
    pub fn console() -> Self {
        Self {
            name: "console".to_string(),
            bg: Color::Reset,
            surface: Color::Black,
            fg: Color::White,
            fg_bright: Color::White,
            dim: Color::DarkGray,
            border: Color::Blue,
            header_bg: Color::Rgb(9, 84, 170),
            header_fg: Color::White,
            button_bg: Color::Blue,
            button_fg: Color::White,
            accent: Color::Yellow,
            ok: Color::Green,
            warn: Color::Yellow,
            err: Color::Red,
            info: Color::Cyan,
            alt: Color::Magenta,
            rail: Color::DarkGray,
            ramps: ThemeRamps {
                heat: RAMP_HEAT.to_vec(),
                spectrum: RAMP_SPECTRUM.to_vec(),
                ice: RAMP_ICE.to_vec(),
            },
        }
    }

    /// Solarized Dark palette + Solarized-tuned ramps.
    pub fn solar() -> Self {
        Self {
            name: "solar".to_string(),
            bg: Color::Rgb(0, 43, 54),          // #002b36 base03
            surface: Color::Rgb(7, 54, 66),     // #073642 base02
            fg: Color::Rgb(131, 148, 150),      // #839496 base0
            fg_bright: Color::Rgb(253, 246, 227), // #fdf6e3 base3
            dim: Color::Rgb(88, 110, 117),      // #586e75 base01
            border: Color::Rgb(38, 139, 210),   // #268bd2 blue
            header_bg: Color::Rgb(7, 54, 66),   // #073642 base02
            header_fg: Color::Rgb(253, 246, 227), // #fdf6e3 base3
            button_bg: Color::Rgb(7, 54, 66),   // #073642
            button_fg: Color::Rgb(238, 232, 213), // #eee8d5 base2
            accent: Color::Rgb(181, 137, 0),    // #b58900 yellow
            ok: Color::Rgb(133, 153, 0),        // #859900 green
            warn: Color::Rgb(181, 137, 0),      // #b58900 yellow
            err: Color::Rgb(220, 50, 47),       // #dc322f red
            info: Color::Rgb(42, 161, 152),     // #2aa198 cyan
            alt: Color::Rgb(211, 54, 130),      // #d33682 magenta
            rail: Color::Rgb(88, 110, 117),     // #586e75 base01
            ramps: ThemeRamps {
                heat: vec![
                    (0.00, (133, 153, 0)),   // #859900
                    (0.35, (181, 137, 0)),   // #b58900
                    (0.70, (203, 75, 22)),   // #cb4b16
                    (1.00, (220, 50, 47)),   // #dc322f
                ],
                spectrum: vec![
                    (0.00, (133, 153, 0)),   // #859900
                    (0.20, (42, 161, 152)),  // #2aa198
                    (0.40, (38, 139, 210)),  // #268bd2
                    (0.60, (108, 113, 196)), // #6c71c4
                    (0.78, (211, 54, 130)),  // #d33682
                    (0.90, (220, 50, 47)),   // #dc322f
                    (1.00, (203, 75, 22)),   // #cb4b16
                ],
                ice: vec![
                    (0.00, (7, 54, 66)),     // #073642
                    (0.35, (38, 139, 210)),  // #268bd2
                    (0.70, (42, 161, 152)),  // #2aa198
                    (0.88, (147, 161, 161)), // #93a1a1
                    (1.00, (253, 246, 227)), // #fdf6e3
                ],
            },
        }
    }

    /// Frontend Fun Forest-inspired warm bark, gold, moss & teal palette.
    pub fn forrest() -> Self {
        Self {
            name: "forrest".to_string(),
            bg: Color::Rgb(37, 18, 0),          // #251200
            surface: Color::Rgb(59, 30, 6),     // #3b1e06
            fg: Color::Rgb(222, 193, 101),      // #dec165
            fg_bright: Color::Rgb(247, 247, 247), // #f7f7f7
            dim: Color::Rgb(140, 107, 50),      // #8c6b32
            border: Color::Rgb(70, 153, 163),   // #4699a3
            header_bg: Color::Rgb(141, 67, 49), // #8d4331
            header_fg: Color::Rgb(247, 247, 247), // #f7f7f7
            button_bg: Color::Rgb(141, 67, 49), // #8d4331
            button_fg: Color::Rgb(247, 247, 247), // #f7f7f7
            accent: Color::Rgb(218, 130, 19),   // #da8213
            ok: Color::Rgb(145, 156, 0),        // #919c00
            warn: Color::Rgb(190, 138, 19),     // #be8a13
            err: Color::Rgb(214, 38, 43),       // #d6262b
            info: Color::Rgb(70, 153, 163),     // #4699a3
            alt: Color::Rgb(190, 138, 19),      // #be8a13
            rail: Color::Rgb(110, 81, 32),      // #6e5120
            ramps: ThemeRamps {
                heat: vec![
                    (0.00, (145, 156, 0)),   // #919c00
                    (0.35, (190, 138, 19)),  // #be8a13
                    (0.70, (218, 130, 19)),  // #da8213
                    (1.00, (214, 38, 43)),   // #d6262b
                ],
                spectrum: vec![
                    (0.00, (145, 156, 0)),   // #919c00
                    (0.25, (70, 153, 163)),  // #4699a3
                    (0.50, (190, 138, 19)),  // #be8a13
                    (0.75, (218, 130, 19)),  // #da8213
                    (0.88, (141, 67, 49)),   // #8d4331
                    (1.00, (214, 38, 43)),   // #d6262b
                ],
                ice: vec![
                    (0.00, (30, 70, 77)),    // #1e464d
                    (0.35, (70, 153, 163)),  // #4699a3
                    (0.70, (145, 156, 0)),   // #919c00
                    (0.88, (222, 193, 101)), // #dec165
                    (1.00, (247, 247, 247)), // #f7f7f7
                ],
            },
        }
    }

    /// Resolve `name` using optional `themes` map from config.json.
    /// A custom entry can specify `"base": "console" | "solar" | "forrest"`,
    /// any palette color string (`"#RRGGBB"` or named ANSI color), and/or
    /// `"ramps": { "heat": [...], "spectrum": [...], "ice": [...] }`.
    pub fn resolve(name: &str, themes_obj: Option<&Value>) -> Self {
        let ov = themes_obj.and_then(|v| v.as_object()).and_then(|m| m.get(name));
        let base_name = ov
            .and_then(|v| v.get("base"))
            .and_then(Value::as_str)
            .unwrap_or(name);
        let mut t = Self::builtin(base_name);
        t.name = name.to_string();
        if let Some(obj) = ov.and_then(Value::as_object) {
            apply_color(&mut t.bg, obj.get("bg"));
            apply_color(&mut t.surface, obj.get("surface"));
            apply_color(&mut t.fg, obj.get("fg"));
            apply_color(&mut t.fg_bright, obj.get("fg_bright"));
            apply_color(&mut t.dim, obj.get("dim"));
            apply_color(&mut t.border, obj.get("border"));
            apply_color(&mut t.header_bg, obj.get("header_bg"));
            apply_color(&mut t.header_fg, obj.get("header_fg"));
            apply_color(&mut t.button_bg, obj.get("button_bg"));
            apply_color(&mut t.button_fg, obj.get("button_fg"));
            apply_color(&mut t.accent, obj.get("accent"));
            apply_color(&mut t.ok, obj.get("ok"));
            apply_color(&mut t.warn, obj.get("warn"));
            apply_color(&mut t.err, obj.get("err"));
            apply_color(&mut t.info, obj.get("info"));
            apply_color(&mut t.alt, obj.get("alt"));
            apply_color(&mut t.rail, obj.get("rail"));
            if let Some(ramps) = obj.get("ramps").and_then(Value::as_object) {
                apply_ramp(&mut t.ramps.heat, ramps.get("heat"));
                apply_ramp(&mut t.ramps.spectrum, ramps.get("spectrum"));
                apply_ramp(&mut t.ramps.ice, ramps.get("ice"));
            }
        }
        t
    }

    /// Serialize this theme's editable fields + ramps into a JSON object
    /// suitable for storing under `config.json` -> `"themes"`.
    pub fn to_json(&self) -> Value {
        let stops_json = |stops: &[RampStop]| -> Value {
            Value::Array(
                stops
                    .iter()
                    .map(|(p, c)| {
                        serde_json::json!([(*p * 100.0).round() / 100.0, format_rgb(*c)])
                    })
                    .collect(),
            )
        };
        serde_json::json!({
            "bg": format_color(self.bg),
            "surface": format_color(self.surface),
            "fg": format_color(self.fg),
            "fg_bright": format_color(self.fg_bright),
            "dim": format_color(self.dim),
            "border": format_color(self.border),
            "header_bg": format_color(self.header_bg),
            "header_fg": format_color(self.header_fg),
            "button_bg": format_color(self.button_bg),
            "button_fg": format_color(self.button_fg),
            "accent": format_color(self.accent),
            "ok": format_color(self.ok),
            "warn": format_color(self.warn),
            "err": format_color(self.err),
            "info": format_color(self.info),
            "alt": format_color(self.alt),
            "rail": format_color(self.rail),
            "ramps": {
                "heat": stops_json(&self.ramps.heat),
                "spectrum": stops_json(&self.ramps.spectrum),
                "ice": stops_json(&self.ramps.ice),
            }
        })
    }
}

fn format_rgb(c: (u8, u8, u8)) -> String {
    format!("#{:02x}{:02x}{:02x}", c.0, c.1, c.2)
}

pub fn format_color(c: Color) -> String {
    match c {
        Color::Reset => "reset".into(),
        Color::Black => "black".into(),
        Color::Red => "red".into(),
        Color::Green => "green".into(),
        Color::Yellow => "yellow".into(),
        Color::Blue => "blue".into(),
        Color::Magenta => "magenta".into(),
        Color::Cyan => "cyan".into(),
        Color::Gray => "gray".into(),
        Color::DarkGray => "darkgray".into(),
        Color::LightRed => "lightred".into(),
        Color::LightGreen => "lightgreen".into(),
        Color::LightYellow => "lightyellow".into(),
        Color::LightBlue => "lightblue".into(),
        Color::LightMagenta => "lightmagenta".into(),
        Color::LightCyan => "lightcyan".into(),
        Color::White => "white".into(),
        Color::Rgb(r, g, b) => format_rgb((r, g, b)),
        Color::Indexed(i) => format!("indexed:{i}"),
    }
}

pub fn parse_hex_rgb(s: &str) -> Option<(u8, u8, u8)> {
    let hex = s.trim().strip_prefix('#')?;
    if hex.len() != 6 {
        return None;
    }
    let r = u8::from_str_radix(&hex[0..2], 16).ok()?;
    let g = u8::from_str_radix(&hex[2..4], 16).ok()?;
    let b = u8::from_str_radix(&hex[4..6], 16).ok()?;
    Some((r, g, b))
}

pub fn parse_color(s: &str) -> Option<Color> {
    let t = s.trim();
    if let Some((r, g, b)) = parse_hex_rgb(t) {
        return Some(Color::Rgb(r, g, b));
    }
    match t.to_ascii_lowercase().as_str() {
        "reset" | "default" => Some(Color::Reset),
        "black" => Some(Color::Black),
        "red" => Some(Color::Red),
        "green" => Some(Color::Green),
        "yellow" => Some(Color::Yellow),
        "blue" => Some(Color::Blue),
        "magenta" => Some(Color::Magenta),
        "cyan" => Some(Color::Cyan),
        "gray" | "grey" => Some(Color::Gray),
        "darkgray" | "darkgrey" | "dark_gray" => Some(Color::DarkGray),
        "lightred" | "light_red" => Some(Color::LightRed),
        "lightgreen" | "light_green" => Some(Color::LightGreen),
        "lightyellow" | "light_yellow" => Some(Color::LightYellow),
        "lightblue" | "light_blue" => Some(Color::LightBlue),
        "lightmagenta" | "light_magenta" => Some(Color::LightMagenta),
        "lightcyan" | "light_cyan" => Some(Color::LightCyan),
        "white" => Some(Color::White),
        other => other
            .strip_prefix("indexed:")
            .and_then(|n| n.parse::<u8>().ok())
            .map(Color::Indexed),
    }
}

fn apply_color(dst: &mut Color, val: Option<&Value>) {
    if let Some(c) = val.and_then(Value::as_str).and_then(parse_color) {
        *dst = c;
    }
}

fn apply_ramp(dst: &mut Vec<RampStop>, val: Option<&Value>) {
    let Some(arr) = val.and_then(Value::as_array) else {
        return;
    };
    if arr.len() < 2 {
        return;
    }
    // Two accepted forms:
    //   ["#00ff00", "#ffff00", "#ff0000"] (auto-spaced 0.0..1.0)
    //   [[0.0, "#00ff00"], [0.5, "#ffff00"], [1.0, "#ff0000"]]
    let mut parsed: Vec<RampStop> = Vec::with_capacity(arr.len());
    let n = arr.len();
    for (idx, item) in arr.iter().enumerate() {
        if let Some(s) = item.as_str() {
            let Some(rgb) = parse_hex_rgb(s) else { return };
            let pos = idx as f64 / (n - 1) as f64;
            parsed.push((pos, rgb));
        } else if let Some(pair) = item.as_array() {
            if pair.len() != 2 {
                return;
            }
            let Some(pos) = pair[0].as_f64() else { return };
            let Some(rgb) = pair[1].as_str().and_then(parse_hex_rgb) else { return };
            parsed.push((pos.clamp(0.0, 1.0), rgb));
        } else {
            return;
        }
    }
    parsed.sort_by(|a, b| a.0.total_cmp(&b.0));
    *dst = parsed;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_color_handles_hex_named_and_rejects_bad() {
        assert_eq!(parse_color("#002b36"), Some(Color::Rgb(0, 43, 54)));
        assert_eq!(parse_color("  #251200 "), Some(Color::Rgb(37, 18, 0)));
        assert_eq!(parse_color("reset"), Some(Color::Reset));
        assert_eq!(parse_color("DarkGray"), Some(Color::DarkGray));
        assert_eq!(parse_color("#zzzzzz"), None);
        assert_eq!(parse_color("#123"), None);
    }

    #[test]
    fn builtin_palettes_match_reference_colors_and_ramps() {
        let s = Theme::solar();
        assert_eq!(s.bg, Color::Rgb(0, 43, 54));
        assert_eq!(s.fg, Color::Rgb(131, 148, 150));
        assert_eq!(s.border, Color::Rgb(38, 139, 210));
        assert_eq!(s.accent, Color::Rgb(181, 137, 0));
        assert_eq!(s.ramps.heat.first().unwrap().1, (133, 153, 0));
        assert_eq!(s.ramps.heat.last().unwrap().1, (220, 50, 47));

        let f = Theme::forrest();
        assert_eq!(f.bg, Color::Rgb(37, 18, 0));
        assert_eq!(f.fg, Color::Rgb(222, 193, 101));
        assert_eq!(f.border, Color::Rgb(70, 153, 163));
        assert_eq!(f.accent, Color::Rgb(218, 130, 19));
        assert_eq!(f.ramps.heat.first().unwrap().1, (145, 156, 0));
        assert_eq!(f.ramps.heat.last().unwrap().1, (214, 38, 43));

        let c = Theme::console();
        assert_eq!(c.bg, Color::Reset);
        assert_eq!(c.accent, Color::Yellow);
    }

    #[test]
    fn resolve_merges_partial_override_and_custom_theme() {
        let themes = serde_json::json!({
            "solar": { "accent": "#cb4b16" },
            "nord": {
                "base": "solar",
                "bg": "#2e3440",
                "fg": "#d8dee9",
                "ramps": {
                    "heat": ["#a3be8c", "#ebcb8b", "#bf616a"]
                }
            }
        });
        let solar = Theme::resolve("solar", Some(&themes));
        assert_eq!(solar.bg, Color::Rgb(0, 43, 54));
        assert_eq!(solar.accent, Color::Rgb(203, 75, 22));

        let nord = Theme::resolve("nord", Some(&themes));
        assert_eq!(nord.name, "nord");
        assert_eq!(nord.bg, Color::Rgb(46, 52, 64));
        assert_eq!(nord.fg, Color::Rgb(216, 222, 233));
        assert_eq!(nord.ramps.heat.len(), 3);
        assert!((nord.ramps.heat[1].0 - 0.5).abs() < 1e-6);
        assert_eq!(nord.ramps.heat[2].1, (191, 97, 106));
    }
}
