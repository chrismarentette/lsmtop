use anyhow::Result;
use serde_json::{json, Value};
use std::fmt;
use std::fs;
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

pub const GRAPH_MODES: [(&str, &[&str]); 20] = [
    ("chars", &["braille", "block", "line"]),
    ("fill", &["bar", "area", "line"]),
    // where the three-column scale ruler lives (maintainer 2026-11-07): right
    // is the default; both draws it on both edges; off removes ruler AND
    // the live value that rides it.
    ("scale", &["right", "left", "both", "off"]),
    // chars=line speaks its OWN fill vocabulary (maintainer 2026-11-07):
    // off (default, pure line) / vert (vertical rules) / horiz (horizontal rules)
    ("fill_line", &["off", "vert", "horiz"]),
    ("colors", &["gradient", "flow", "solid"]),
    ("timebase", &["scroll", "squish"]),
    ("ramp", &["heat", "spectrum", "ice"]),
    // per-graph visibility (Shift+letter hotkeys + Settings chips)
    ("gen_graph", &["on", "off"]),
    ("prompt_graph", &["on", "off"]),
    ("kv_graph", &["on", "off"]),
    // id:7bb368: multi-slot KV display mode (auto | split | stacked | single).
    ("kv_mode", &["auto", "split", "stacked", "single"]),
    ("gpu_graph", &["on", "off"]),
    // v0.7.1: the side-by-side GPU/MEM bandwidth graph is a SATELLITE of
    // gpu_graph — the Settings chip greys out while slot 3 is off (it keeps
    // its stored value and re-enables with the graph). On by default.
    ("gpu_mem", &["on", "off"]),
    // G1: per-graph display size replaces the old *_half booleans —
    // single = one-line sparkline + metrics text, half/full = weighted
    // panels. Journal joins the same size ladder (off hides it).
    ("gen_size", &["full", "half", "single"]),
    ("prompt_size", &["full", "half", "single"]),
    ("kv_size", &["full", "half", "single"]),
    ("gpu_size", &["full", "half", "single"]),
    ("journal", &["off", "four", "max"]),
    ("lanes", &["on", "all", "off"]),
    ("theme", &["console", "solar", "forrest"]),
];

fn validate_mode(key: &str, val: Option<&str>, default: &str) -> String {
    let allowed = GRAPH_MODES
        .iter()
        .find(|(k, _)| *k == key)
        .map(|(_, v)| *v)
        .unwrap_or(&[][..]);
    if let Some(v) = val {
        if allowed.contains(&v) {
            return v.to_string();
        }
    }
    default.to_string()
}

#[derive(Clone)]
pub struct Config {
    pub(crate) raw: Value,
}

impl fmt::Debug for Config {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Config({:?})", self.raw)
    }
}

// ───────────────────────── tick rate (metrics cadence) ─────────────────────────
// One collector poll per tick. Bounds keep the engine scrapes and the curve
// math in their realistic band; the grid is 50 ms so [ + ] / [ - ] steps land
// on clean values. Config may carry a number OR a numeric string — a
// hand-written `"2000"` means 2000; junk or absence falls back to default.
pub const TICK_MIN_MS: u32 = 500;
pub const TICK_MAX_MS: u32 = 5000;
pub const TICK_STEP_MS: u32 = 50;
pub const TICK_DEFAULT_MS: u32 = 2000;

/// Snap any raw value onto the tick grid: clamp to the bounds, then round to
/// the nearest 50 (a stored 2037 loads as 2050, never a rogue 2037).
pub fn normalize_tick_ms(raw: u32) -> u32 {
    let snapped = ((raw + TICK_STEP_MS / 2) / TICK_STEP_MS) * TICK_STEP_MS;
    snapped.clamp(TICK_MIN_MS, TICK_MAX_MS)
}

/// One 50 ms step, clamped — returns None when the bound already holds so
/// callers can skip pointless saves/respawns.
pub fn tick_step_from(cur: u32, dir: isize) -> Option<u32> {
    let next = (cur as i64 + (dir as i64) * TICK_STEP_MS as i64).clamp(TICK_MIN_MS as i64, TICK_MAX_MS as i64) as u32;
    if next == cur {
        None
    } else {
        Some(next)
    }
}

pub struct MetricsView {
    pub chars: String,
    pub fill: String,
    /// underfill while chars == line: off | vert | horiz (default off)
    pub fill_line: String,
    pub colors: String,
    pub timebase: String,
    pub ramp: String,
    pub gen_graph: String,
    pub prompt_graph: String,
    pub kv_graph: String,
    /// id:7bb368: multi-slot KV graph mode: auto | split | stacked | single.
    pub kv_mode: String,
    pub gpu_graph: String,
    /// v0.7.1: side-by-side GPU/MEM bandwidth graph in slot 3 (satellite of
    /// gpu_graph). Settings-only toggle; no hotkey by design.
    pub gpu_mem: String,
    pub gen_size: String,
    pub prompt_size: String,
    pub kv_size: String,
    pub gpu_size: String,
    pub journal: String,
    /// lanes TABLE mode: on = active only, all = every model, off = hide
    /// the pane (L cycles it; Settings chip lanes on/all/off).
    pub lanes: String,
    /// scale ruler position: right (default) | left | both | off
    pub scale: String,
    /// active theme name: console (default) | solar | forrest | custom key in `themes`
    pub theme: String,
}

impl Config {
    pub fn home_dir() -> std::path::PathBuf {
        Self::home_dir_from(
            std::env::var("HOME").ok().as_deref(),
            std::env::var("USERPROFILE").ok().as_deref(),
        )
    }

    pub fn home_dir_from(home: Option<&str>, userprofile: Option<&str>) -> std::path::PathBuf {
        if let Some(h) = home.filter(|s| !s.is_empty()) {
            return std::path::PathBuf::from(h);
        }
        #[cfg(windows)]
        if let Some(u) = userprofile.filter(|s| !s.is_empty()) {
            return std::path::PathBuf::from(u);
        }
        let _ = userprofile;
        std::path::PathBuf::from(".")
    }

    pub fn logs_dir() -> std::path::PathBuf {
        Self::home_dir().join(".lsmtop").join("logs")
    }

    pub fn default_path() -> std::path::PathBuf {
        if let Ok(env_path) = std::env::var("LSMTOP_CONFIG") {
            if !env_path.is_empty() {
                return std::path::PathBuf::from(env_path);
            }
        }
        // same file as the app (dual-run): ~/.lsmtop/config.json
        Self::home_dir().join(".lsmtop").join("config.json")
    }


    pub fn load<P: AsRef<Path>>(path: Option<P>) -> Result<Self> {
        let resolved: Option<std::path::PathBuf> = match path {
            Some(p) => Some(p.as_ref().to_path_buf()),
            None => {
                let d = Self::default_path();
                if d.exists() {
                    Some(d)
                } else {
                    None
                }
            }
        };
        let mut raw = if let Some(p) = resolved {
            if p.is_file() {
                let content = fs::read_to_string(&p)?;
                serde_json::from_str(&content).unwrap_or_else(|_| json!({}))
            } else {
                json!({})
            }
        } else {
            json!({})
        };

        if !raw.is_object() {
            raw = json!({});
        }

        let obj = raw.as_object_mut().unwrap();

        if !obj.contains_key("targets")
            || !obj["targets"].is_array()
            || obj["targets"].as_array().unwrap().is_empty()
        {
            obj.insert(
                "targets".to_string(),
                json!([
                    {
                        "kind": "server",
                        "port": 9931,
                        "host": "127.0.0.1",
                        "name": "Server 0"
                    }
                ]),
            );
        }

        let metrics = obj.entry("metrics").or_insert_with(|| json!({}));
        if !metrics.is_object() {
            *metrics = json!({});
        }

        Ok(Config { raw })
    }

    pub fn save(&self, path: &Path) -> Result<()> {
        let mut to_save = self.raw.clone();
        if let Some(obj) = to_save.as_object_mut() {
            obj.insert("config_version".to_string(), json!(3));
            if !obj.contains_key("themes") {
                obj.insert(
                    "themes".to_string(),
                    json!({
                        "console": crate::ui::theme::Theme::console().to_json(),
                        "solar": crate::ui::theme::Theme::solar().to_json(),
                        "forrest": crate::ui::theme::Theme::forrest().to_json(),
                    }),
                );
            }
        }

        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent)?;
            }
        }
        let content = serde_json::to_string_pretty(&to_save)?;
        fs::write(path, content)?;

        #[cfg(unix)]
        {
            let mut perms = fs::metadata(path)?.permissions();
            perms.set_mode(0o600);
            fs::set_permissions(path, perms)?;
        }
        Ok(())
    }

    pub fn metrics(&self) -> MetricsView {
        let m = self.raw.get("metrics").and_then(|v| v.as_object());
        let get_str = |key: &str| m.and_then(|m| m.get(key)).and_then(|v| v.as_str());

        MetricsView {
            chars: validate_mode("chars", get_str("chars"), "braille"),
            fill: validate_mode("fill", get_str("fill"), "bar"),
            fill_line: validate_mode("fill_line", get_str("fill_line"), "off"),
            colors: validate_mode("colors", get_str("colors"), "gradient"),
            timebase: validate_mode("timebase", get_str("timebase"), "scroll"),
            ramp: validate_mode("ramp", get_str("ramp"), "heat"),
            gen_graph: validate_mode("gen_graph", get_str("gen_graph"), "on"),
            prompt_graph: validate_mode("prompt_graph", get_str("prompt_graph"), "on"),
            kv_graph: validate_mode("kv_graph", get_str("kv_graph"), "on"),
            kv_mode: validate_mode("kv_mode", get_str("kv_mode"), "auto"),
            gpu_graph: validate_mode("gpu_graph", get_str("gpu_graph"), "on"),
            gpu_mem: validate_mode("gpu_mem", get_str("gpu_mem"), "on"),
            gen_size: validate_mode("gen_size", get_str("gen_size"), "full"),
            prompt_size: validate_mode("prompt_size", get_str("prompt_size"), "full"),
            kv_size: validate_mode("kv_size", get_str("kv_size"), "full"),
            gpu_size: validate_mode("gpu_size", get_str("gpu_size"), "full"),
            journal: {
                // Journal tiers: four (fixed 4 rows) / max (fills available
                // space). Retired values LOAD as their nearest successor —
                // never silently off: single -> four; ten/10/third/half/full
                // -> max. Full-height journal is a SCREEN (the j-cycle opens
                // it), never a tier.
                let j = match get_str("journal") {
                    Some("single") => Some("four"),
                    Some("ten") | Some("10") | Some("third") | Some("half") | Some("full") => {
                        Some("max")
                    }
                    other => other,
                };
                validate_mode("journal", j, "off")
            },
            lanes: validate_mode("lanes", get_str("lanes"), "on"),
            scale: validate_mode("scale", get_str("scale"), "right"),
            theme: self.validate_theme(get_str("theme")),
        }
    }

    pub fn available_themes(&self) -> Vec<String> {
        let mut out: Vec<String> = vec![
            "console".to_string(),
            "solar".to_string(),
            "forrest".to_string(),
        ];
        if let Some(map) = self.raw.get("themes").and_then(|v| v.as_object()) {
            let mut extra: Vec<String> = map
                .keys()
                .filter(|k| !out.iter().any(|b| b == *k))
                .cloned()
                .collect();
            extra.sort();
            out.extend(extra);
        }
        out
    }

    fn validate_theme(&self, raw: Option<&str>) -> String {
        if let Some(s) = raw {
            if self.available_themes().iter().any(|t| t == s) {
                return s.to_string();
            }
        }
        "console".to_string()
    }

    pub fn theme(&self) -> crate::ui::theme::Theme {
        let name = self.metrics().theme;
        crate::ui::theme::Theme::resolve(&name, self.raw.get("themes"))
    }

    /// Collector cadence in ms (validated + snapped; never panics on junk).
    pub fn tick_ms(&self) -> u32 {
        let m = self.raw.get("metrics").and_then(|v| v.as_object());
        let raw = m
            .and_then(|m| m.get("tick_ms"))
            .and_then(|v| match v {
                Value::Number(n) => n.as_u64().map(|n| n as u32),
                // numeric strings are valid too (hand-editable config)
                Value::String(s) => s.trim().parse::<u32>().ok(),
                _ => None,
            });
        raw.map(normalize_tick_ms).unwrap_or(TICK_DEFAULT_MS)
    }

    /// Set the tick rate (snapped); returns the value actually stored.
    pub fn set_tick_ms(&mut self, v: u32) -> u32 {
        let v = normalize_tick_ms(v);
        if let Some(obj) = self.raw.as_object_mut() {
            let metrics = obj
                .entry("metrics")
                .or_insert_with(|| serde_json::json!({}));
            if !metrics.is_object() {
                *metrics = serde_json::json!({});
            }
            metrics
                .as_object_mut()
                .unwrap()
                .insert("tick_ms".to_string(), json!(v));
        }
        v
    }

    /// v0.7.1: the DRAM peak the GPU/MEM graph normalises against (GB/s).
    /// Hand-editable via `metrics.gpu_mem_peak_gbs` (number or numeric
    /// string); anything unparseable, non-positive, or outside a sane
    /// hardware range falls back to the Strix Halo calibration default.
    pub fn gpu_mem_peak_gbs(&self) -> f64 {
        let raw = self
            .raw
            .get("metrics")
            .and_then(|m| m.get("gpu_mem_peak_gbs"))
            .and_then(|v| match v {
                Value::Number(n) => n.as_f64(),
                Value::String(s) => s.trim().parse::<f64>().ok(),
                _ => None,
            });
        raw.filter(|v| (16.0..=2048.0).contains(v)).unwrap_or(256.0)
    }

    /// Store a peak value (clamped into the sane band); returns what was saved.
    pub fn set_gpu_mem_peak_gbs(&mut self, v: f64) -> f64 {
        let v = v.clamp(16.0, 2048.0);
        if let Some(obj) = self.raw.as_object_mut() {
            let metrics = obj
                .entry("metrics")
                .or_insert_with(|| serde_json::json!({}));
            if !metrics.is_object() {
                *metrics = serde_json::json!({});
            }
            metrics
                .as_object_mut()
                .unwrap()
                .insert("gpu_mem_peak_gbs".to_string(), json!(v));
        }
        v
    }

    /// Settings-screen edit: set a top-level string key.
    /// // port: save_config({**cfg, "llama_server_path": ...}) writes
    pub fn set_str(&mut self, key: &str, val: &str) {
        if let serde_json::Value::Object(obj) = &mut self.raw {
            obj.insert(key.to_string(), serde_json::json!(val));
        }
    }

    /// Write validated metric options (same GRAPH_MODES accept-list as
    /// load). Slice form so B5 per-graph keys ride the same gate.
    pub fn set_metric_opts(&mut self, want: &[(&str, &str)]) -> Result<(), String> {
        let avail_themes = self.available_themes();
        let root = self
            .raw
            .as_object_mut()
            .ok_or_else(|| "config root is not an object".to_string())?;
        let metrics = root
            .entry("metrics")
            .or_insert_with(|| serde_json::json!({}));
        if !metrics.is_object() {
            *metrics = serde_json::json!({});
        }
        let obj = metrics.as_object_mut().unwrap();
        for (k, v) in want {
            if *k == "theme" {
                if !avail_themes.iter().any(|t| t == v) {
                    return Err(format!("invalid theme={v} (allowed: {})", avail_themes.join(", ")));
                }
                obj.insert((*k).to_string(), serde_json::json!(v));
                continue;
            }
            let allowed = GRAPH_MODES
                .iter()
                .find(|p| p.0 == *k)
                .map(|p| p.1)
                .ok_or_else(|| format!("unknown metric option {k}"))?;
            if !allowed.contains(v) {
                return Err(format!("invalid {k}={v} (allowed: {})", allowed.join(", ")));
            }
            obj.insert((*k).to_string(), serde_json::json!(v));
        }
        Ok(())
    }

    /// One getter for every metrics key (visibility on/off, pane sizes,
    /// style chips) — hotkeys and chips share this view of the truth.
    pub fn metric_value(&self, key: &str) -> String {
        let m = self.metrics();
        match key {
            "gen_graph" => m.gen_graph,
            "prompt_graph" => m.prompt_graph,
            "kv_graph" => m.kv_graph,
            "kv_mode" => m.kv_mode,
            "gpu_graph" => m.gpu_graph,
            "gpu_mem" => m.gpu_mem,
            "gen_size" => m.gen_size,
            "prompt_size" => m.prompt_size,
            "kv_size" => m.kv_size,
            "gpu_size" => m.gpu_size,
            "journal" => m.journal,
            "lanes" => m.lanes,
            "scale" => m.scale,
            "chars" => m.chars,
            "fill" => m.fill,
            "fill_line" => m.fill_line,
            "colors" => m.colors,
            "timebase" => m.timebase,
            "ramp" => m.ramp,
            "theme" => m.theme,
            _ => String::new(),
        }
    }

    /// Toggle one on/off metric key (visibility chips + Shift+letter).
    pub fn toggle_metric(&mut self, key: &str) -> Result<String, String> {
        let cur = self.metric_value(key);
        let next = if cur == "on" { "off" } else { "on" };
        self.set_metric_opts(&[(key, next)])?;
        Ok(next.to_string())
    }

    /// G1: cycle a per-pane size full -> half -> single -> full.
    pub fn cycle_metric(&mut self, key: &str) -> Result<String, String> {
        if !key.ends_with("_size") {
            return Err(format!("not a size key: {key}"));
        }
        let cur = self.metric_value(key);
        let next = match cur.as_str() {
            "full" => "half",
            "half" => "single",
            _ => "full",
        };
        self.set_metric_opts(&[(key, next)])?;
        Ok(next.to_string())
    }


    pub fn targets(&self) -> Vec<Value> {
        self.raw
            .get("targets")
            .and_then(|v| v.as_array())
            .cloned()
            .unwrap_or_default()
    }

    pub fn raw(&self) -> &Value {
        &self.raw
    }
}

/// UNIFIED KEY LAW (maintainer 2026-11-07): lowercase hotkeys cycle a pane's
/// visible SIZE and never pass through off; SHIFT+hotkey toggles
/// VISIBILITY. Graphs obey it (p/g/v/u sizes, P/G/V/U visibility); journal
/// (j four->ten->full, J on/off) and lanes follow the same law.
///
/// l law (lanes table SIZE): off -> on (turn the pane back), on <-> all
/// (active lanes only vs every model). The cycle skips off.
pub fn lanes_size_next(cur: &str) -> &'static str {
    match cur {
        "on" => "all",
        _ => "on", // "all" -> on; off/anything -> on (size never parks on off)
    }
}

/// L law (lanes table VISIBILITY): anything -> off; off -> the last size
/// seen (`last`: "all" stays "all", otherwise "on"). Mirrors the journal J
/// rule; both states live in metrics.lanes, so a press is durable.
pub fn lanes_vis_next(cur: &str, last: &str) -> &'static str {
    if cur == "off" {
        if last == "all" { "all" } else { "on" }
    } else {
        "off"
    }
}

/// The j-cycle law: four -> max -> FULL-SCREEN journal -> four. "off" is
/// entered by the Settings chip, never a cycle stop; pressing j ON the
/// full-screen journal closes it and wraps the cycle back to four (no
/// "esc Back" needed). Returns (next tier, open the full screen?).
pub fn journal_next(cur: &str, on_full_screen: bool) -> (&'static str, bool) {
    if on_full_screen {
        return ("four", false);
    }
    match cur {
        "four" => ("max", false),
        "max" | "ten" => ("four", true),
        _ => ("four", false), // off, or anything unexpected
    }
}

pub fn router_owned_ports(targets: &[Value]) -> std::collections::HashSet<u16> {
    let mut ports = std::collections::HashSet::new();
    for t in targets {
        if t.get("kind").and_then(|v| v.as_str()) == Some("router") {
            if let Some(base_url) = t.get("base_url").and_then(|v| v.as_str()) {
                if let Ok(url) = reqwest::Url::parse(base_url) {
                    if let Some(port) = url.port_or_known_default() {
                        ports.insert(port);
                    }
                }
            }
        }
    }
    ports
}

#[cfg(test)]
mod portability_tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn home_dir_from_laws() {
        assert_eq!(
            Config::home_dir_from(Some("/home/user"), Some(r"C:\Users\u")),
            PathBuf::from("/home/user")
        );
        assert_eq!(Config::home_dir_from(Some(""), None), PathBuf::from("."));
        assert_eq!(Config::home_dir_from(None, None), PathBuf::from("."));
        #[cfg(windows)]
        assert_eq!(
            Config::home_dir_from(None, Some(r"C:\Users\u")),
            PathBuf::from(r"C:\Users\u")
        );
    }

    #[test]
    fn save_creates_missing_parent_dirs() {
        let tmp = tempfile::tempdir().unwrap();
        let nested = tmp.path().join("sub").join("dir").join("config.json");
        let cfg = Config::load(Some(&nested)).unwrap();
        cfg.save(&nested).unwrap();
        assert!(nested.is_file());
    }
}

// ─────────────────────── layout order (maintainer 2026-12-15) ───────────────────────
// The three metrics-screen sections stack top→bottom in this order (the
// Settings layout-order list writes it). Stored as a comma-joined string;
// the parse is LENIENT: unknown or duplicated tokens drop, missing sections
// append in the default order, total garbage falls back to the default.
type SectionOrder = [crate::ui::dashboard::Section; 3];

impl Config {
    pub fn section_order(&self) -> SectionOrder {
        use crate::ui::dashboard::Section;
        let raw = self
            .raw
            .get("sections")
            .and_then(|v| v.as_str())
            .unwrap_or("");
        let mut got: Vec<Section> = Vec::new();
        for tok in raw.split(',') {
            if let Some(s) = Section::parse(tok.trim()) {
                if !got.contains(&s) {
                    got.push(s);
                }
            }
        }
        for s in Section::DEFAULT_ORDER {
            if !got.contains(&s) {
                got.push(s);
            }
        }
        [got[0], got[1], got[2]]
    }
    pub fn set_section_order(&mut self, order: &SectionOrder) {
        let s = order
            .iter()
            .map(|x| x.name())
            .collect::<Vec<_>>()
            .join(",");
        if let Some(obj) = self.raw.as_object_mut() {
            obj.insert("sections".to_string(), serde_json::Value::String(s));
        }
    }
}

#[cfg(test)]
mod section_order_tests {
    use super::*;
    use crate::ui::dashboard::Section;
    fn cfg(json: &str) -> Config {
        Config { raw: serde_json::from_str(json).unwrap() }
    }
    #[test]
    fn default_when_absent_or_garbage() {
        assert_eq!(cfg("{}").section_order(), Section::DEFAULT_ORDER);
        assert_eq!(
            cfg(r#"{"sections":"nonsense"}"#).section_order(),
            Section::DEFAULT_ORDER
        );
    }
    #[test]
    fn parses_and_completes() {
        assert_eq!(
            cfg(r#"{"sections":"journal,lanes,graphs"}"#).section_order(),
            [Section::Journal, Section::Lanes, Section::Graphs]
        );
        // missing sections append in default order; duplicates drop
        assert_eq!(
            cfg(r#"{"sections":"graphs,graphs,journal"}"#).section_order(),
            [Section::Graphs, Section::Journal, Section::Lanes]
        );
    }
    #[test]
    fn roundtrip() {
        let mut c = cfg("{}");
        let o = [Section::Graphs, Section::Journal, Section::Lanes];
        c.set_section_order(&o);
        assert_eq!(c.section_order(), o);
    }
}

impl Config {
    pub fn graph_order(&self) -> [crate::ui::dashboard::GraphKind; 4] {
        use crate::ui::dashboard::GraphKind;
        let raw = self
            .raw
            .get("graph_order")
            .and_then(|v| v.as_str())
            .unwrap_or("");
        let mut got: Vec<GraphKind> = Vec::new();
        for tok in raw.split(',') {
            if let Some(g) = GraphKind::parse(tok.trim()) {
                if !got.contains(&g) {
                    got.push(g);
                }
            }
        }
        for g in GraphKind::DEFAULT_ORDER {
            if !got.contains(&g) {
                got.push(g);
            }
        }
        [got[0], got[1], got[2], got[3]]
    }
    pub fn set_graph_order(&mut self, order: &[crate::ui::dashboard::GraphKind; 4]) {
        let s = order
            .iter()
            .map(|x| x.name())
            .collect::<Vec<_>>()
            .join(",");
        if let Some(obj) = self.raw.as_object_mut() {
            obj.insert("graph_order".to_string(), serde_json::Value::String(s));
        }
    }
}

#[cfg(test)]
mod graph_order_tests {
    use super::*;
    use crate::ui::dashboard::GraphKind as G;
    fn cfg(json: &str) -> Config {
        Config { raw: serde_json::from_str(json).unwrap() }
    }
    #[test]
    fn default_parses_completes_roundtrips() {
        assert_eq!(cfg("{}").graph_order(), G::DEFAULT_ORDER);
        // garbage → default; partial + dupes complete in default order
        assert_eq!(cfg(r#"{"graph_order":"nonsense,gpu,gpu"}"#).graph_order(),
            [G::Gpu, G::Gen, G::Prompt, G::Kv]);
        assert_eq!(cfg(r#"{"graph_order":"kv,gen,prompt,gpu"}"#).graph_order(),
            [G::Kv, G::Gen, G::Prompt, G::Gpu]);
        let mut c = cfg("{}");
        let o = [G::Kv, G::Gpu, G::Gen, G::Prompt];
        c.set_graph_order(&o);
        assert_eq!(c.graph_order(), o);
    }

    #[test]
    fn kv_mode_defaults_to_auto_for_legacy_v3_config() {
        let legacy = cfg(r#"{"config_version":3,"metrics":{"kv_graph":"on","kv_size":"full"}}"#);
        assert_eq!(legacy.metrics().kv_mode, "auto");
        assert_eq!(legacy.metric_value("kv_mode"), "auto");
        let mut c = cfg("{}");
        c.set_metric_opts(&[("kv_mode", "stacked")]).unwrap();
        assert_eq!(c.metrics().kv_mode, "stacked");
        assert!(c.set_metric_opts(&[("kv_mode", "bogus")]).is_err());
    }
}

// ───────────────────── unified layout order (lsmtop:5c6d06) ─────────────────────
// Single Settings list combining the non-graph sections (lanes, journal) with
// the four graph panes (gpu, gen, prompt, kv). Backward-compatible: if only
// legacy `sections` / `graph_order` exist, `graphs` expands into the four
// graph items in `graph_order`. Writing updates `layout_order`, `sections`,
// and `graph_order` together so dashboard rendering stays seamless.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LayoutItem {
    Lanes,
    Journal,
    Graph(crate::ui::dashboard::GraphKind),
}

impl LayoutItem {
    pub const DEFAULT_ORDER: [LayoutItem; 6] = [
        LayoutItem::Lanes,
        LayoutItem::Graph(crate::ui::dashboard::GraphKind::Gen),
        LayoutItem::Graph(crate::ui::dashboard::GraphKind::Prompt),
        LayoutItem::Graph(crate::ui::dashboard::GraphKind::Kv),
        LayoutItem::Graph(crate::ui::dashboard::GraphKind::Gpu),
        LayoutItem::Journal,
    ];

    pub fn name(self) -> &'static str {
        match self {
            LayoutItem::Lanes => "lanes",
            LayoutItem::Journal => "journal",
            LayoutItem::Graph(g) => g.name(),
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "lanes" => Some(LayoutItem::Lanes),
            "journal" => Some(LayoutItem::Journal),
            other => crate::ui::dashboard::GraphKind::parse(other).map(LayoutItem::Graph),
        }
    }
}

impl Config {
    pub fn layout_order(&self) -> [LayoutItem; 6] {
        if let Some(raw) = self.raw.get("layout_order").and_then(|v| v.as_str()) {
            let mut got: Vec<LayoutItem> = Vec::new();
            for tok in raw.split(',') {
                if let Some(item) = LayoutItem::parse(tok.trim()) {
                    if !got.contains(&item) {
                        got.push(item);
                    }
                }
            }
            for item in LayoutItem::DEFAULT_ORDER {
                if !got.contains(&item) {
                    got.push(item);
                }
            }
            return [got[0], got[1], got[2], got[3], got[4], got[5]];
        }
        // Migrate/derive from legacy `sections` + `graph_order`.
        use crate::ui::dashboard::Section;
        let gorder = self.graph_order();
        let mut got: Vec<LayoutItem> = Vec::new();
        for s in self.section_order() {
            match s {
                Section::Lanes => got.push(LayoutItem::Lanes),
                Section::Journal => got.push(LayoutItem::Journal),
                Section::Graphs => {
                    for g in gorder {
                        got.push(LayoutItem::Graph(g));
                    }
                }
            }
        }
        [got[0], got[1], got[2], got[3], got[4], got[5]]
    }

    pub fn set_layout_order(&mut self, order: &[LayoutItem; 6]) {
        use crate::ui::dashboard::Section;
        let s = order
            .iter()
            .map(|x| x.name())
            .collect::<Vec<_>>()
            .join(",");
        if let Some(obj) = self.raw.as_object_mut() {
            obj.insert("layout_order".to_string(), serde_json::Value::String(s));
        }
        let mut secs: Vec<Section> = Vec::new();
        let mut graphs = Vec::new();
        let mut saw_graph = false;
        for &item in order {
            match item {
                LayoutItem::Lanes => secs.push(Section::Lanes),
                LayoutItem::Journal => secs.push(Section::Journal),
                LayoutItem::Graph(g) => {
                    if !saw_graph {
                        secs.push(Section::Graphs);
                        saw_graph = true;
                    }
                    graphs.push(g);
                }
            }
        }
        if secs.len() == 3 {
            self.set_section_order(&[secs[0], secs[1], secs[2]]);
        }
        if graphs.len() == 4 {
            self.set_graph_order(&[graphs[0], graphs[1], graphs[2], graphs[3]]);
        }
    }
}

#[cfg(test)]
mod layout_order_tests {
    use super::*;
    use crate::ui::dashboard::{GraphKind as G, Section as S};
    fn cfg(json: &str) -> Config {
        Config { raw: serde_json::from_str(json).unwrap() }
    }
    #[test]
    fn default_matches_classic_order() {
        assert_eq!(cfg("{}").layout_order(), LayoutItem::DEFAULT_ORDER);
    }
    #[test]
    fn migrates_legacy_sections_and_graph_order() {
        let c = cfg(r#"{"sections":"journal,graphs,lanes","graph_order":"kv,gen,prompt,gpu"}"#);
        assert_eq!(
            c.layout_order(),
            [
                LayoutItem::Journal,
                LayoutItem::Graph(G::Kv),
                LayoutItem::Graph(G::Gen),
                LayoutItem::Graph(G::Prompt),
                LayoutItem::Graph(G::Gpu),
                LayoutItem::Lanes,
            ]
        );
    }
    #[test]
    fn lenient_parse_and_roundtrip_updates_legacy_keys() {
        let c = cfg(r#"{"layout_order":"nonsense,kv,kv,journal"}"#);
        assert_eq!(
            c.layout_order(),
            [
                LayoutItem::Graph(G::Kv),
                LayoutItem::Journal,
                LayoutItem::Lanes,
                LayoutItem::Graph(G::Gen),
                LayoutItem::Graph(G::Prompt),
                LayoutItem::Graph(G::Gpu),
            ]
        );
        let mut c2 = cfg("{}");
        let o = [
            LayoutItem::Journal,
            LayoutItem::Graph(G::Kv),
            LayoutItem::Lanes,
            LayoutItem::Graph(G::Gpu),
            LayoutItem::Graph(G::Gen),
            LayoutItem::Graph(G::Prompt),
        ];
        c2.set_layout_order(&o);
        assert_eq!(c2.layout_order(), o);
        assert_eq!(c2.section_order(), [S::Journal, S::Graphs, S::Lanes]);
        assert_eq!(c2.graph_order(), [G::Kv, G::Gpu, G::Gen, G::Prompt]);
    }
}
