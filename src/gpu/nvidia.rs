use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use super::GpuCache;

#[cfg(windows)]
const NVIDIA_SMI_BIN: &str = "nvidia-smi.exe";
#[cfg(not(windows))]
const NVIDIA_SMI_BIN: &str = "nvidia-smi";

pub fn find_nvidia_smi_in(path_env: Option<&std::ffi::OsStr>, extra_fallbacks: &[&str]) -> Option<PathBuf> {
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

type NvUtilPair = (Option<f64>, Option<f64>);
static NV_UTIL_CACHE: OnceLock<Mutex<GpuCache<NvUtilPair>>> = OnceLock::new();
static NV_VRAM_CACHE: OnceLock<Mutex<GpuCache<(f64, f64)>>> = OnceLock::new();

pub fn clear_nv_util_cache() {
    if let Some(c) = NV_UTIL_CACHE.get() {
        *c.lock().unwrap() = GpuCache::new(Duration::from_millis(900), Duration::from_secs(60));
    }
}

pub fn clear_nv_vram_cache() {
    if let Some(c) = NV_VRAM_CACHE.get() {
        *c.lock().unwrap() = GpuCache::new(Duration::from_millis(900), Duration::from_secs(60));
    }
}

fn nvidia_util_raw() -> Option<NvUtilPair> {
    let bin = find_nvidia_smi()?;
    let out = std::process::Command::new(bin)
        .args([
            "--query-gpu=utilization.gpu,utilization.memory",
            "--format=csv,noheader,nounits",
        ])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let s = String::from_utf8_lossy(&out.stdout);
    parse_nvidia_util_pair(&s)
}

fn nvidia_util_cached() -> Option<NvUtilPair> {
    let cache = NV_UTIL_CACHE.get_or_init(|| {
        Mutex::new(GpuCache::new(
            Duration::from_millis(900),
            Duration::from_secs(60),
        ))
    });
    cache.lock().unwrap().get(Instant::now(), nvidia_util_raw)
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
    let bin = find_nvidia_smi()?;
    let out = std::process::Command::new(bin)
        .args(["--query-gpu=clocks.current.graphics", "--format=csv,noheader,nounits"])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let s = String::from_utf8_lossy(&out.stdout);
    parse_smi_f64(&s).filter(|m| *m > 0.0)
}

pub fn nvidia_power_w() -> Option<f64> {
    let bin = find_nvidia_smi()?;
    let out = std::process::Command::new(bin)
        .args(["--query-gpu=power.draw", "--format=csv,noheader,nounits"])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let s = String::from_utf8_lossy(&out.stdout);
    parse_smi_f64(&s).filter(|w| *w > 0.5)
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
}
