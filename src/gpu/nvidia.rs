use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use super::{GpuCache, GpuTickSample};

#[cfg(windows)]
const NVIDIA_SMI_BIN: &str = "nvidia-smi.exe";
#[cfg(not(windows))]
const NVIDIA_SMI_BIN: &str = "nvidia-smi";

pub fn find_nvidia_smi_in(
    path_env: Option<&std::ffi::OsStr>,
    extra_fallbacks: &[&str],
) -> Option<PathBuf> {
    if let Some(paths) = path_env {
        for d in std::env::split_paths(paths) {
            let cand = d.join(NVIDIA_SMI_BIN);
            if cand.is_file() {
                return Some(cand);
            }
        }
    }
    for fb in extra_fallbacks {
        let p = PathBuf::from(fb);
        if p.is_file() {
            return Some(p);
        }
    }
    None
}

pub fn find_nvidia_smi() -> Option<PathBuf> {
    #[cfg(windows)]
    const FALLBACKS: &[&str] = &[
        r"C:\Windows\System32\nvidia-smi.exe",
        r"C:\Program Files\NVIDIA Corporation\NVSMI\nvidia-smi.exe",
    ];
    #[cfg(not(windows))]
    const FALLBACKS: &[&str] = &[];
    find_nvidia_smi_in(std::env::var_os("PATH").as_deref(), FALLBACKS)
}

pub fn which_nvidia_smi() -> bool {
    find_nvidia_smi().is_some()
}

pub fn parse_smi_f64(out: &str) -> Option<f64> {
    let first = out.lines().next()?.trim();
    first.parse::<f64>().ok()
}

pub fn parse_vram_csv(out: &str) -> Option<(f64, f64)> {
    let first = out.lines().next()?;
    let mut it = first.split(',');
    let used = it.next()?.trim().parse::<f64>().ok()?;
    let total = it.next()?.trim().parse::<f64>().ok()?;
    Some((used / 1024.0, total / 1024.0))
}

pub fn parse_nvidia_labels(out: &str) -> Vec<String> {
    out.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && *l != "N/A")
        .map(String::from)
        .collect()
}

/// nvidia-smi csv `utilization.gpu,utilization.memory` -> `(gpu, mem)`
pub fn parse_nvidia_util_pair(out: &str) -> Option<(Option<f64>, Option<f64>)> {
    let first = out.lines().next()?;
    let mut it = first.split(',');
    let gpu = it.next().and_then(|s| s.trim().parse::<f64>().ok());
    let mem = it.next().and_then(|s| s.trim().parse::<f64>().ok());
    if gpu.is_none() && mem.is_none() {
        return None;
    }
    Some((gpu, mem))
}

pub fn parse_nvidia_util_csv(out: &str) -> Option<(f64, f64)> {
    let (gpu, mem) = parse_nvidia_util_pair(out)?;
    Some((gpu?, mem?))
}

/// One `--query-gpu` call answering utilization AND the whole hardware
/// probe (cur/max clocks, temp, power draw/limit, fan, pstate, sw power
/// cap). Keeps the "one fork per 900 ms tick" law intact — nvidia-smi
/// never fans out per field.
pub const NV_HW_QUERY: &str = "utilization.gpu,utilization.memory,clocks.gr,clocks.max.gr,clocks.mem,clocks.max.mem,temperature.gpu,power.draw,power.limit,fan.speed,pstate,clocks_event_reasons.sw_power_cap";

/// Everything the combined query can answer; `None` means the driver
/// answered `N/A` — never a fake zero.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct NvHw {
    pub gpu_util: Option<f64>,
    pub mem_util: Option<f64>,
    pub core_mhz: Option<f64>,
    pub core_max_mhz: Option<f64>,
    pub mem_mhz: Option<f64>,
    pub mem_max_mhz: Option<f64>,
    pub temp_c: Option<f64>,
    /// Measured `power.draw`; drivers reporting N/A or <=0.5 W read None.
    pub power_draw_w: Option<f64>,
    pub power_cap_w: Option<f64>,
    pub fan_pct: Option<f64>,
    pub pstate: Option<String>,
    /// `clocks_event_reasons.sw_power_cap` — None when the driver said N/A.
    pub sw_power_cap: Option<bool>,
}

fn smi_cell<'a>(cells: &[&'a str], i: usize) -> Option<&'a str> {
    let s = cells.get(i)?.trim();
    if s.is_empty() || s.eq_ignore_ascii_case("N/A") {
        None
    } else {
        Some(s)
    }
}

fn smi_num(cells: &[&str], i: usize) -> Option<f64> {
    smi_cell(cells, i).and_then(|s| s.parse::<f64>().ok())
}

/// `clocks_event_reasons.*` answers across driver generations: an
/// `Active`/`Not Active` word, a hex mask, or a reason list.
pub fn parse_smi_throttle_reason(s: &str) -> Option<bool> {
    let t = s.trim();
    if t.is_empty() || t.eq_ignore_ascii_case("N/A") {
        return None;
    }
    if t.eq_ignore_ascii_case("Not Active") {
        return Some(false);
    }
    if t.eq_ignore_ascii_case("Active") {
        return Some(true);
    }
    if let Some(hex) = t.strip_prefix("0x").or_else(|| t.strip_prefix("0X")) {
        if let Ok(mask) = u64::from_str_radix(hex, 16) {
            return Some(mask != 0);
        }
        // Mixed forms exist ("0x0, Sw Power Cap.") — fall through to text.
    }
    Some(t.to_ascii_lowercase().contains("power cap"))
}

/// Parses the first CSV row of `NV_HW_QUERY`. Short rows degrade field by
/// field; an all-N/A row is None so the cache cooldown engages.
pub fn parse_nvidia_hw_csv(out: &str) -> Option<NvHw> {
    let first = out.lines().next()?;
    let cells: Vec<&str> = first.split(',').collect();
    let hw = NvHw {
        gpu_util: smi_num(&cells, 0),
        mem_util: smi_num(&cells, 1),
        core_mhz: smi_num(&cells, 2).filter(|m| *m > 0.0),
        core_max_mhz: smi_num(&cells, 3).filter(|m| *m > 0.0),
        mem_mhz: smi_num(&cells, 4).filter(|m| *m > 0.0),
        mem_max_mhz: smi_num(&cells, 5).filter(|m| *m > 0.0),
        temp_c: smi_num(&cells, 6).filter(|c| (0.0..200.0).contains(c)),
        power_draw_w: smi_num(&cells, 7).filter(|w| *w > 0.5),
        power_cap_w: smi_num(&cells, 8).filter(|w| *w > 0.0),
        fan_pct: smi_num(&cells, 9).filter(|p| (0.0..=100.0).contains(p)),
        pstate: smi_cell(&cells, 10).map(|s| s.to_string()),
        sw_power_cap: smi_cell(&cells, 11).and_then(parse_smi_throttle_reason),
    };
    if hw == NvHw::default() {
        return None;
    }
    Some(hw)
}

/// ~W model for drivers without a usable `power.draw` (maintainer formula,
/// card id:38a1ec): idle floor 10 % of the cap, scaled by a load factor
/// `L = 0.70*u_gpu + 0.30*u_mem` and clock ratio `(cur/max)^1.5`; floored
/// at 95 % of the cap while the SW power cap is asserted.
pub fn estimate_nvidia_power_w(
    gpu_util: Option<f64>,
    mem_util: Option<f64>,
    cur_gr_mhz: Option<f64>,
    max_gr_mhz: Option<f64>,
    cap_w: f64,
    sw_power_cap: bool,
) -> Option<f64> {
    if cap_w <= 0.0 || cap_w.is_nan() {
        return None;
    }
    let u = |v: Option<f64>| v.unwrap_or(0.0).clamp(0.0, 100.0) / 100.0;
    let l = 0.70 * u(gpu_util) + 0.30 * u(mem_util);
    let ratio = match (cur_gr_mhz, max_gr_mhz) {
        (Some(c), Some(m)) if m > 0.0 => (c / m).clamp(0.0, 1.0),
        // No clock answer: attribute full headroom and let L carry the load.
        _ => 1.0,
    };
    let p_idle = 0.10 * cap_w;
    let mut p = p_idle + (cap_w - p_idle) * l * ratio.powf(1.5);
    if sw_power_cap {
        p = p.max(0.95 * cap_w);
    }
    Some(p)
}

/// `(watts, estimated)` from one NvHw: measured draw first, the ~W model
/// only when the draw is N/A (or <=0.5 W) and a cap exists.
pub fn nvidia_power_from_hw(hw: &NvHw) -> Option<(f64, bool)> {
    if let Some(w) = hw.power_draw_w {
        return Some((w, false));
    }
    let est = estimate_nvidia_power_w(
        hw.gpu_util,
        hw.mem_util,
        hw.core_mhz,
        hw.core_max_mhz,
        hw.power_cap_w?,
        hw.sw_power_cap.unwrap_or(false),
    )?;
    Some((est, true))
}

/// Copies the combined-query hardware fields into a tick sample.
pub fn nvidia_hw_into_tick(hw: &NvHw, s: &mut GpuTickSample) {
    if let Some((w, estimated)) = nvidia_power_from_hw(hw) {
        s.power_w = Some(w);
        s.power_estimated = estimated;
    }
    s.clock_mhz = hw.core_mhz;
    s.core_mhz = hw.core_mhz;
    s.core_max_mhz = hw.core_max_mhz;
    s.mem_mhz = hw.mem_mhz;
    s.mem_max_mhz = hw.mem_max_mhz;
    s.temp_c = hw.temp_c;
    s.power_cap_w = hw.power_cap_w;
    s.fan_pct = hw.fan_pct;
    s.pstate = hw.pstate.clone();
    s.throttle = hw.sw_power_cap;
}

type NvUtilPair = (Option<f64>, Option<f64>);
static NV_HW_CACHE: OnceLock<Mutex<GpuCache<NvHw>>> = OnceLock::new();
static NV_VRAM_CACHE: OnceLock<Mutex<GpuCache<(f64, f64)>>> = OnceLock::new();

pub fn clear_nv_util_cache() {
    if let Some(c) = NV_HW_CACHE.get() {
        *c.lock().unwrap() = GpuCache::new(Duration::from_millis(900), Duration::from_secs(60));
    }
}

pub fn clear_nv_vram_cache() {
    if let Some(c) = NV_VRAM_CACHE.get() {
        *c.lock().unwrap() = GpuCache::new(Duration::from_millis(900), Duration::from_secs(60));
    }
}

fn nvidia_hw_raw() -> Option<NvHw> {
    let bin = find_nvidia_smi()?;
    let out = std::process::Command::new(bin)
        .args([
            &format!("--query-gpu={NV_HW_QUERY}"),
            "--format=csv,noheader,nounits",
        ])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let s = String::from_utf8_lossy(&out.stdout);
    parse_nvidia_hw_csv(&s)
}

pub fn nvidia_hw_cached() -> Option<NvHw> {
    let cache = NV_HW_CACHE.get_or_init(|| {
        Mutex::new(GpuCache::new(
            Duration::from_millis(900),
            Duration::from_secs(60),
        ))
    });
    cache.lock().unwrap().get(Instant::now(), nvidia_hw_raw)
}

fn nvidia_util_cached() -> Option<NvUtilPair> {
    nvidia_hw_cached().map(|hw| (hw.gpu_util, hw.mem_util))
}

#[cfg(feature = "nvml")]
pub fn nvidia_busy_percent() -> Option<f32> {
    nvidia_util_cached()
        .and_then(|(gpu, _)| gpu)
        .map(|g| g as f32)
}

#[cfg(not(feature = "nvml"))]
pub fn nvidia_busy_percent() -> Option<f32> {
    None
}

pub fn nvidia_mem_busy_percent() -> Option<f64> {
    nvidia_util_cached().and_then(|(_, mem)| mem)
}

pub fn nvidia_vram_raw() -> Option<(f64, f64)> {
    let bin = find_nvidia_smi()?;
    let out = std::process::Command::new(bin)
        .args([
            "--query-gpu=memory.used,memory.total",
            "--format=csv,noheader,nounits",
        ])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let s = String::from_utf8_lossy(&out.stdout);
    parse_vram_csv(&s)
}

pub fn nvidia_vram_cached() -> Option<(f64, f64)> {
    #[cfg(feature = "nvml")]
    {
        let c = NV_VRAM_CACHE.get_or_init(|| {
            Mutex::new(GpuCache::new(
                Duration::from_millis(900),
                Duration::from_secs(60),
            ))
        });
        c.lock().unwrap().get(Instant::now(), nvidia_vram_raw)
    }
    #[cfg(not(feature = "nvml"))]
    {
        None
    }
}

pub fn nvidia_clock_mhz() -> Option<f64> {
    nvidia_hw_cached().and_then(|hw| hw.core_mhz)
}

pub fn nvidia_power_w() -> Option<f64> {
    nvidia_power_sample().map(|(w, _)| w)
}

/// Measured draw, or the ~W model answer plus its estimated flag.
pub fn nvidia_power_sample() -> Option<(f64, bool)> {
    nvidia_hw_cached().and_then(|hw| nvidia_power_from_hw(&hw))
}

pub fn nvidia_labels() -> Vec<String> {
    let Some(bin) = find_nvidia_smi() else {
        return Vec::new();
    };
    let out = std::process::Command::new(bin)
        .args(["--query-gpu=name", "--format=csv,noheader"])
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).to_string())
        .unwrap_or_default();
    parse_nvidia_labels(&out)
}

#[cfg(test)]
pub(crate) fn hw_row_full() -> &'static str {
    "77, 42, 885, 2460, 8001, 8001, 45, 5.2, 115, 30, P8, Not Active"
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn smi_parsers_honest_na() {
        assert_eq!(parse_smi_f64("N/A\n"), None);
        assert_eq!(parse_smi_f64("120\n"), Some(120.0));
        assert_eq!(parse_smi_f64(""), None);
        assert_eq!(parse_vram_csv("5120, 8192"), Some((5.0, 8.0)));
        assert_eq!(parse_vram_csv("5120"), None);
        assert_eq!(parse_vram_csv("N/A, N/A"), None);
        assert_eq!(parse_nvidia_util_csv("77, 42\n"), Some((77.0, 42.0)));
        assert_eq!(parse_nvidia_util_csv("N/A, N/A\n"), None);
        assert_eq!(parse_nvidia_util_pair("77, N/A\n"), Some((Some(77.0), None)));
    }

    #[test]
    fn find_nvidia_smi_checks_path_then_fallbacks() {
        let tmp = tempfile::tempdir().unwrap();
        let bin = tmp.path().join(NVIDIA_SMI_BIN);
        std::fs::write(&bin, "stub").unwrap();
        assert_eq!(find_nvidia_smi_in(Some(tmp.path().as_os_str()), &[]), Some(bin.clone()));
        assert_eq!(find_nvidia_smi_in(None, &[bin.to_str().unwrap()]), Some(bin));
        assert_eq!(find_nvidia_smi_in(None, &["/nonexistent-nvsmi-xyz"]), None);
    }

    #[test]
    fn hw_csv_full_row_parses_every_field() {
        let hw = parse_nvidia_hw_csv(hw_row_full()).unwrap();
        assert_eq!(hw.gpu_util, Some(77.0));
        assert_eq!(hw.mem_util, Some(42.0));
        assert_eq!(hw.core_mhz, Some(885.0));
        assert_eq!(hw.core_max_mhz, Some(2460.0));
        assert_eq!(hw.mem_mhz, Some(8001.0));
        assert_eq!(hw.mem_max_mhz, Some(8001.0));
        assert_eq!(hw.temp_c, Some(45.0));
        assert_eq!(hw.power_draw_w, Some(5.2));
        assert_eq!(hw.power_cap_w, Some(115.0));
        assert_eq!(hw.fan_pct, Some(30.0));
        assert_eq!(hw.pstate.as_deref(), Some("P8"));
        assert_eq!(hw.sw_power_cap, Some(false));
        assert_eq!(nvidia_power_from_hw(&hw), Some((5.2, false)));
    }

    #[test]
    fn hw_csv_na_cells_stay_none_and_all_na_row_is_none() {
        assert!(parse_nvidia_hw_csv("N/A\n").is_none());
        let hw =
            parse_nvidia_hw_csv("N/A, N/A, N/A, N/A, N/A, N/A, N/A, N/A, 115, N/A, P0, N/A")
                .unwrap();
        assert_eq!(hw.gpu_util, None);
        assert_eq!(hw.core_mhz, None);
        assert_eq!(hw.temp_c, None);
        assert_eq!(hw.power_draw_w, None);
        assert_eq!(hw.power_cap_w, Some(115.0));
        assert_eq!(hw.fan_pct, None);
        assert_eq!(hw.pstate.as_deref(), Some("P0"));
        assert_eq!(hw.sw_power_cap, None);
        // all-N/A answers (keys unsupported) => cooldown, not a fake tick.
        assert!(parse_nvidia_hw_csv(
            "N/A, N/A, N/A, N/A, N/A, N/A, N/A, N/A, N/A, N/A, N/A, N/A"
        )
        .is_none());
    }

    #[test]
    fn sub_half_watt_draw_counts_as_na_and_estimates() {
        let hw = parse_nvidia_hw_csv(
            "0, 0, 210, 2460, 810, 810, 31, 0.4, 115, 0, P8, Not Active",
        )
        .unwrap();
        assert_eq!(hw.power_draw_w, None);
        // 0 % load => L = 0 => pure idle floor 0.10 * 115 = 11.5 W,
        // flagged estimated (the clock ratio multiplies L, not the floor).
        let (w, est) = nvidia_power_from_hw(&hw).unwrap();
        assert!(est);
        assert!((w - 11.5).abs() < 1e-9);
    }

    #[test]
    fn throttle_reason_parse_matrix() {
        assert_eq!(parse_smi_throttle_reason("Not Active"), Some(false));
        assert_eq!(parse_smi_throttle_reason("Active"), Some(true));
        assert_eq!(parse_smi_throttle_reason("0x0"), Some(false));
        assert_eq!(parse_smi_throttle_reason("0x0000000000000000"), Some(false));
        assert_eq!(parse_smi_throttle_reason("0x4"), Some(true));
        assert_eq!(parse_smi_throttle_reason("0x0, Sw Power Cap. "), Some(true));
        assert_eq!(parse_smi_throttle_reason("N/A"), None);
        assert_eq!(parse_smi_throttle_reason(""), None);
    }

    fn est(g: f64, m: f64, cur: f64, max: f64, cap: f64, throttle: bool) -> f64 {
        estimate_nvidia_power_w(Some(g), Some(m), Some(cur), Some(max), cap, throttle).unwrap()
    }

    #[test]
    fn power_estimator_matches_maintainer_formula() {
        // 50 % gpu, 0 % mem, clock at max: L = 0.35
        // P = 11.5 + 103.5 * 0.35 * 1.0 = 47.725
        assert!((est(50.0, 0.0, 2460.0, 2460.0, 115.0, false) - 47.725).abs() < 1e-9);
        // same load at half clock: * 0.5^1.5
        let half = est(50.0, 0.0, 1230.0, 2460.0, 115.0, false);
        assert!((half - (11.5 + 103.5 * 0.35 * 0.5f64.powf(1.5))).abs() < 1e-9);
        // full load both domains: L = 1 -> cap at ratio 1
        assert!((est(100.0, 100.0, 2460.0, 2460.0, 115.0, false) - 115.0).abs() < 1e-9);
        // sw power cap floors at 95 % of cap
        assert!((est(0.0, 0.0, 210.0, 2460.0, 115.0, true) - 109.25).abs() < 1e-9);
        // util out of range clamps into [0, 100]
        assert!(est(240.0, -5.0, 2460.0, 2460.0, 115.0, false) <= 115.0 + 1e-9);
        // missing clocks fall back to ratio 1.0
        assert_eq!(
            estimate_nvidia_power_w(Some(100.0), Some(100.0), None, None, 100.0, false),
            Some(100.0)
        );
        // no cap => no estimate, ever
        assert_eq!(
            estimate_nvidia_power_w(Some(100.0), Some(100.0), Some(1.0), Some(1.0), 0.0, true),
            None
        );
    }

    #[test]
    fn hw_into_tick_sets_power_estimated_only_for_model() {
        let mut s = GpuTickSample::default();
        let measured = parse_nvidia_hw_csv(hw_row_full()).unwrap();
        nvidia_hw_into_tick(&measured, &mut s);
        assert_eq!(s.power_w, Some(5.2));
        assert!(!s.power_estimated);
        assert_eq!(s.pstate.as_deref(), Some("P8"));

        let mut s2 = GpuTickSample::default();
        let modelled =
            parse_nvidia_hw_csv("50, 0, 2460, 2460, N/A, N/A, 45, N/A, 100, N/A, P2, Active")
                .unwrap();
        nvidia_hw_into_tick(&modelled, &mut s2);
        // L = 0.35, ratio 1, throttle floor 95 W wins over 41.5 W.
        assert_eq!(s2.power_w, Some(95.0));
        assert!(s2.power_estimated);
        assert_eq!(s2.throttle, Some(true));
        assert_eq!(s2.mem_mhz, None);
    }
}
