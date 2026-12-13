use std::fs;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

#[derive(Debug)]
pub struct GpuCache<T> {
    pub last_ok: Option<Instant>,
    pub val: Option<T>,
    pub cooldown_until: Option<Instant>,
    pub ttl_ok: Duration,
    pub ttl_fail: Duration,
}

impl<T: Clone> GpuCache<T> {
    pub fn new(ttl_ok: Duration, ttl_fail: Duration) -> Self {
        Self {
            last_ok: None,
            val: None,
            cooldown_until: None,
            ttl_ok,
            ttl_fail,
        }
    }

    pub fn get<F>(&mut self, now: Instant, fetch: F) -> Option<T>
    where
        F: FnOnce() -> Option<T>,
    {
        if let Some(ok_time) = self.last_ok {
            if now.duration_since(ok_time) < self.ttl_ok {
                return self.val.clone();
            }
        }
        if let Some(cooldown) = self.cooldown_until {
            if now < cooldown {
                return None;
            }
        }

        if let Some(new_val) = fetch() {
            self.val = Some(new_val.clone());
            self.last_ok = Some(now);
            self.cooldown_until = None;
            Some(new_val)
        } else {
            self.val = None;
            self.last_ok = None;
            self.cooldown_until = Some(now + self.ttl_fail);
            None
        }
    }
}

fn resolve_drm_root(fs_root: Option<&str>, env_val: Option<&str>) -> String {
    if let Some(r) = fs_root {
        return r.to_string();
    }
    if let Some(v) = env_val.filter(|v| !v.is_empty()) {
        return v.to_string();
    }
    "/sys/class/drm".to_string()
}

fn drm_root(fs_root: Option<&str>) -> String {
    let env_val = std::env::var("LSMTOP_DRM_ROOT").ok();
    resolve_drm_root(fs_root, env_val.as_deref())
}

pub fn amd_busy_percent(fs_root: Option<&str>) -> Option<f32> {
    let root_s = drm_root(fs_root);
    let root = root_s.as_str();
    if let Ok(entries) = fs::read_dir(root) {
        let mut paths: Vec<_> = entries
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().starts_with("card"))
            .map(|e| e.path().join("device/gpu_busy_percent"))
            .collect();
        paths.sort();

        for p in paths {
            if let Ok(content) = fs::read_to_string(p) {
                if let Ok(val) = content.trim().parse::<f32>() {
                    return Some(val);
                }
            }
        }
    }
    None
}

pub fn amd_vram_gib(fs_root: Option<&str>) -> Option<(f64, f64)> {
    let root_s = drm_root(fs_root);
    let root = root_s.as_str();
    if let Ok(entries) = fs::read_dir(root) {
        let mut dirs: Vec<_> = entries
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().starts_with("card"))
            .map(|e| e.path().join("device"))
            .collect();
        dirs.sort();

        for d in dirs {
            let p_used = d.join("mem_info_vram_used");
            let p_total = d.join("mem_info_vram_total");
            if let (Ok(u_str), Ok(t_str)) = (fs::read_to_string(p_used), fs::read_to_string(p_total)) {
                if let (Ok(u), Ok(t)) = (u_str.trim().parse::<f64>(), t_str.trim().parse::<f64>()) {
                    // Assuming bytes, converting to GiB
                    return Some((u / 1073741824.0, t / 1073741824.0));
                }
            }
        }
    }
    None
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

/// 'amdgpu' | 'nvidia' | 'none' .
pub fn gpu_backend() -> &'static str {
    use std::sync::OnceLock;
    static BE: OnceLock<&'static str> = OnceLock::new();
    BE.get_or_init(|| {
        let root = drm_root(None);
        let amd = std::path::Path::new(&root).exists()
            && std::fs::read_dir(&root)
                .map(|rd| {
                    rd.flatten().any(|e| {
                        e.path().join("device").join("gpu_busy_percent").exists()
                    })
                })
                .unwrap_or(false);
        if amd {
            "amdgpu"
        } else if which_nvidia_smi() {
            "nvidia"
        } else {
            "none"
        }
    })
}

fn which_nvidia_smi() -> bool {
    std::env::var_os("PATH")
        .map(|paths| {
            std::env::split_paths(&paths)
                .any(|d| d.join("nvidia-smi").is_file())
        })
        .unwrap_or(false)
}

/// nvidia-smi --query-gpu=name csv: one name per line.
pub fn parse_nvidia_labels(out: &str) -> Vec<String> {
    out.lines().map(str::trim).filter(|l| !l.is_empty() && *l != "N/A").map(String::from).collect()
}

/// rocm-smi --showproductname: value after the last ':' on Name lines.
pub fn parse_rocm_labels(out: &str) -> Vec<String> {
    let mut out_v = Vec::new();
    for ln in out.lines() {
        if ln.contains("Name") && ln.contains(':') {
            if let Some(v) = ln.rsplit(':').next() {
                let v = v.trim();
                if !v.is_empty() {
                    out_v.push(v.to_string());
                }
            }
        }
    }
    out_v
}

/// vulkaninfo --summary: deviceName = value (real output wraps it in
/// quotes — chrome must not show them).
pub fn parse_vulkan_labels(out: &str) -> Vec<String> {
    let mut out_v = Vec::new();
    for ln in out.lines() {
        if ln.contains("deviceName") && ln.contains('=') {
            if let Some(v) = ln.split('=').nth(1) {
                let v = v.trim().trim_matches('"');
                if !v.is_empty() {
                    out_v.push(v.to_string());
                }
            }
        }
    }
    out_v
}

/// Backend order nvidia-smi -> rocm-smi -> vulkaninfo, capped at 8;
/// probe-once cached (logic never reads labels, they are chrome only).
pub fn device_labels() -> Vec<String> {
    use std::sync::OnceLock;
    static LBL: OnceLock<Vec<String>> = OnceLock::new();
    LBL.get_or_init(|| {
        let run = |prog: &str, args: &[&str]| -> String {
            std::process::Command::new(prog)
                .args(args)
                .output()
                .map(|o| String::from_utf8_lossy(&o.stdout).to_string())
                .unwrap_or_default()
        };
        let drm_ovr = std::env::var("LSMTOP_DRM_ROOT").map(|v| !v.is_empty()).unwrap_or(false);
        let skip_nv = drm_ovr && amd_busy_percent(None).is_some();
        let mut out = if skip_nv {
            Vec::new()
        } else {
            parse_nvidia_labels(&run("nvidia-smi", ["--query-gpu=name", "--format=csv,noheader"].as_slice()))
        };
        if out.is_empty() {
            out = parse_rocm_labels(&run("rocm-smi", ["--showproductname"].as_slice()));
        }
        if out.is_empty() {
            out = parse_vulkan_labels(&run("vulkaninfo", ["--summary"].as_slice()));
        }
        out.truncate(8);
        out
    })
    .clone()
}

/// (used, total, available) GiB — MemAvailable semantics ().
pub fn mem_gib() -> (f64, f64, f64) {
    use sysinfo::System;
    let mut sys = System::new();
    sys.refresh_memory();
    (
        sys.used_memory() as f64 / 1073741824.0,
        sys.total_memory() as f64 / 1073741824.0,
        sys.available_memory() as f64 / 1073741824.0,
    )
}

#[cfg(feature = "nvml")]
static NV_VRAM_CACHE: std::sync::OnceLock<std::sync::Mutex<GpuCache<(f64, f64)>>> =
    std::sync::OnceLock::new();

#[cfg(feature = "nvml")]
fn nvidia_vram_raw() -> Option<(f64, f64)> {
    let out = std::process::Command::new("nvidia-smi")
        .args([
            "--query-gpu=memory.used,memory.total",
            "--format=csv,noheader,nounits",
        ])
        .output()
        .ok()?;
    let s = String::from_utf8_lossy(&out.stdout);
    let first = s.lines().next()?;
    let mut it = first.split(',');
    let used = it.next()?.trim().parse::<f64>().ok()?;
    let total = it.next()?.trim().parse::<f64>().ok()?;
    // MiB -> GiB
    Some((used / 1024.0, total / 1024.0))
}

/// VRAM (used, total) GiB: amdgpu sysfs first, then cached nvidia-smi.
pub fn vram_gib() -> Option<(f64, f64)> {
    if let Some(v) = amd_vram_gib(None) {
        return Some(v);
    }
    #[cfg(feature = "nvml")]
    {
        let c = NV_VRAM_CACHE.get_or_init(|| {
            std::sync::Mutex::new(GpuCache::new(
                std::time::Duration::from_millis(900),
                std::time::Duration::from_secs(60),
            ))
        });
        return c
            .lock()
            .unwrap()
            .get(std::time::Instant::now(), nvidia_vram_raw);
    }
    #[cfg(not(feature = "nvml"))]
    {
        None
    }
}

pub fn sysinfo_mem() -> (f64, f64) {
    use sysinfo::System;
    let mut sys = System::new();
    sys.refresh_memory();
    let used = sys.used_memory() as f64 / 1073741824.0;
    let total = sys.total_memory() as f64 / 1073741824.0;
    (used, total)
}

#[cfg(test)]
fn clear_nv_util_cache() {
    if let Some(c) = NV_UTIL_CACHE.get() {
        *c.lock().unwrap() = GpuCache::new(Duration::from_millis(900), Duration::from_secs(60));
    }
}

type NvUtilPair = (Option<f64>, Option<f64>);
static NV_UTIL_CACHE: OnceLock<Mutex<GpuCache<NvUtilPair>>> = OnceLock::new();

#[cfg(feature = "nvml")]
pub fn gpu_busy_percent_from(fs_root: Option<&str>) -> Option<f32> {
    if let Some(amd) = amd_busy_percent(fs_root) {
        return Some(amd);
    }
    nvidia_busy_percent()
}

#[cfg(not(feature = "nvml"))]
pub fn gpu_busy_percent_from(fs_root: Option<&str>) -> Option<f32> {
    amd_busy_percent(fs_root)
}

pub fn gpu_busy_percent() -> Option<f32> {
    gpu_busy_percent_from(None)
}

/// The electrical state of the GPU as a glanceable number. NVIDIA GeForce
/// exposes NO voltage through NVML/nvidia-smi (power.draw can even read
/// N/A on some drivers), so the honest proxy is the current SM clock —
/// DVFS pins voltage to frequency. amdgpu additionally exposes mV via
/// hwmon; where present it is returned alongside as the second option
/// of the caller's choice. None only when nothing is readable.
/// First readable `name` under <root>/card*/hwmon/*/ — root-injected so
/// tests carry captured sysfs shapes (house fs_root pattern).
pub fn hwmon_read(root: &str, name: &str) -> Option<f64> {
    for entry in std::fs::read_dir(root).ok()? {
        let card = entry.ok()?.path();
        let hm = card.join("device/hwmon");
        let Ok(hmons) = std::fs::read_dir(&hm) else { continue };
        for h in hmons.flatten() {
            if let Ok(sv) = std::fs::read_to_string(h.path().join(name)) {
                if let Ok(v) = sv.trim().parse::<f64>() {
                    return Some(v);
                }
            }
        }
    }
    None
}

/// nvidia-smi csv answer -> f64; `N/A` (driver 595.99 open-module answers this
/// for power) and junk are honest None.
pub fn parse_smi_f64(out: &str) -> Option<f64> {
    out.lines().next()?.trim().parse::<f64>().ok()
}

/// `used, total` MiB -> GiB from nvidia-smi memory csv.
pub fn parse_vram_csv(out: &str) -> Option<(f64, f64)> {
    let first = out.lines().next()?;
    let mut it = first.split(',');
    let used = it.next()?.trim().parse::<f64>().ok()?;
    let total = it.next()?.trim().parse::<f64>().ok()?;
    Some((used / 1024.0, total / 1024.0))
}

pub fn gpu_clock_mhz() -> Option<f64> {
    gpu_clock_mhz_from(None)
}

pub fn gpu_clock_mhz_from(fs_root: Option<&str>) -> Option<f64> {
    let drm_ovr = fs_root.is_some() || std::env::var("LSMTOP_DRM_ROOT").map(|v| !v.is_empty()).unwrap_or(false);
    if !(drm_ovr && amd_busy_percent(fs_root).is_some()) && which_nvidia_smi() {
        let out = std::process::Command::new("nvidia-smi")
            .args(["--query-gpu=clocks.current.graphics", "--format=csv,noheader,nounits"])
            .output()
            .ok()?;
        if !out.status.success() {
            return None;
        }
        let s = String::from_utf8_lossy(&out.stdout);
        return parse_smi_f64(&s).filter(|m| *m > 0.0);
    }
    let root_s = drm_root(fs_root);
    let root = root_s.as_str();
    // cur_freq is Hz; DVFS law says >0 is the only honest floor
    hwmon_read(root, "cur_freq").filter(|hz| *hz > 1.0).map(|hz| hz / 1_000_000.0)
}

/// Real core voltage in mV where the platform dares to say it (amdgpu
/// hwmon in1_input; NVIDIA gives nothing on GeForce).
pub fn gpu_voltage_mv() -> Option<f64> {
    gpu_voltage_mv_from(None)
}

pub fn gpu_voltage_mv_from(fs_root: Option<&str>) -> Option<f64> {
    let root_s = drm_root(fs_root);
    let root = root_s.as_str();
    hwmon_read(root, "in1_input").filter(|mv| (100.0..3000.0).contains(mv))
}

/// GPU board power in watts where the platform reports it (maintainer wants
/// `pwr` on the GPU label). NVIDIA: nvidia-smi power.draw — NOTE some
/// driver stacks answer N/A (driver 595.99 open-module does); that is
/// honest absence, the slot just stays empty. amdgpu: hwmon power1_input
/// in microwatts.
pub fn gpu_power_w() -> Option<f64> {
    gpu_power_w_from(None)
}

pub fn gpu_power_w_from(fs_root: Option<&str>) -> Option<f64> {
    let drm_ovr = fs_root.is_some() || std::env::var("LSMTOP_DRM_ROOT").map(|v| !v.is_empty()).unwrap_or(false);
    if !(drm_ovr && amd_busy_percent(fs_root).is_some()) && which_nvidia_smi() {
        let out = std::process::Command::new("nvidia-smi")
            .args(["--query-gpu=power.draw", "--format=csv,noheader,nounits"])
            .output()
            .ok()?;
        if !out.status.success() {
            return None;
        }
        let s = String::from_utf8_lossy(&out.stdout);
        return parse_smi_f64(&s).filter(|w| *w > 0.5);
    }
    let root_s = drm_root(fs_root);
    let root = root_s.as_str();
    // measured shape: power1_input in microwatts, ~60_850_000
    hwmon_read(root, "power1_input")
        .map(|uz| uz / 1_000_000.0)
        .filter(|w| *w > 0.05)
}

// ════════════════════════════════════════════════════════════════════
// GPU MEMORY BANDWIDTH (v0.7.0) — the DRAM-traffic overlay for the
// GPU/APU panel, calibrated live on Strix Halo against the
// `gpu_metrics` v3.0 blob (read-only probe, busy sample ≈46 GB/s):
//   offset 42   = average_gfx_activity (u8, %)        — parsed, NOT drawn
//                (the busy trace already is activity; a second copy of
//                the same quantity would be double-plotting)
//   offset 94/96 = average_dram_reads/_writes (u16 LE, raw MB/s,
//                0xFFFF = N/A)
// reads+writes total -> GB/s (decimal /1000, matching the calibration
// band), normalised against a configurable peak (default 256.0 GB/s).
// Fallback order, first readable wins — a dead sysfs never degrades
// into a guess:
//   1. amdgpu gpu_metrics v3 (Strix path): GB/s known
//   2. AMD dGPU mem_busy_percent: pct only, GB/s None
//   3. ONE nvidia-smi call asking utilization.gpu + utilization.memory
//      together (% only) — the spec forbids a second fork per tick.
// ════════════════════════════════════════════════════════════════════

/// A v3.0 `gpu_metrics` blob is 264 bytes (`metrics_table_header`:
/// `structure_size = 264`, `format_revision = 3`, `content_revision = 0`)
/// — shorter or non-v3.0 blobs are junk or older table versions, never v3.0.
const GPU_METRICS_MIN_LEN: usize = 264;
/// The v3 "no reading" sentinel for u16 fields.
pub const METRICS_N_A: u16 = 0xFFFF;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GpuMetricsV3 {
    pub gfx_activity: u8,
    /// None when the field answered 0xFFFF (N/A) — never a fake zero.
    pub dram_reads_mibs: Option<u16>,
    pub dram_writes_mibs: Option<u16>,
}

fn le_u16(bytes: &[u8], off: usize) -> Option<u16> {
    if off + 2 > bytes.len() {
        return None;
    }
    Some(u16::from_le_bytes([bytes[off], bytes[off + 1]]))
}

/// Parse an amdgpu `gpu_metrics` v3.0 blob. Short, wrong-revision, or
/// all-N/A blobs are honest `None`; a partially-valid one totals only the
/// fields that DO answer (a half-read still beats no-read, and the legend
/// says so by showing GB/s only from real bytes).
pub fn parse_gpu_metrics_v3(bytes: &[u8]) -> Option<GpuMetricsV3> {
    if bytes.len() < GPU_METRICS_MIN_LEN {
        return None;
    }
    // Validate metrics_table_header: format_revision == 3, content_revision == 0
    if bytes[2] != 3 || bytes[3] != 0 {
        return None;
    }
    let reads = le_u16(bytes, 94);
    let writes = le_u16(bytes, 96);
    let answers = |v: Option<u16>| v.is_some_and(|x| x != METRICS_N_A);
    if !(answers(reads) || answers(writes)) {
        return None;
    }
    Some(GpuMetricsV3 {
        gfx_activity: bytes[42],
        dram_reads_mibs: reads.filter(|v| *v != METRICS_N_A),
        dram_writes_mibs: writes.filter(|v| *v != METRICS_N_A),
    })
}

/// Every `<root>/card*` directory, sorted for determinism (house law:
/// first readable wins, never directory order by luck).
fn drm_cards(root: &str) -> Vec<std::path::PathBuf> {
    let mut v: Vec<_> = fs::read_dir(root)
        .map(|rd| {
            rd.filter_map(|e| e.ok())
                .map(|e| e.path())
                .filter(|p| {
                    p.is_dir()
                        && p.file_name()
                            .map(|n| n.to_string_lossy().starts_with("card"))
                            .unwrap_or(false)
                })
                .collect()
        })
        .unwrap_or_default();
    v.sort();
    v
}

/// First readable `gpu_metrics` v3 blob under <root>/card*/device/
/// (root-injected like every sysfs read here; default /sys/class/drm).
pub fn gpu_metrics_v3(fs_root: Option<&str>) -> Option<GpuMetricsV3> {
    let root_s = drm_root(fs_root);
    let root = root_s.as_str();
    for card in drm_cards(root) {
        if let Ok(bytes) = fs::read(card.join("device").join("gpu_metrics")) {
            if let Some(m) = parse_gpu_metrics_v3(&bytes) {
                return Some(m);
            }
        }
    }
    None
}

/// AMD dGPU `mem_busy_percent`: share of DRAM bandwidth busy (0-100).
/// No GB/s rides with it — the overlay legend omits that half cleanly
/// when this is the only source.
pub fn mem_busy_percent(fs_root: Option<&str>) -> Option<f64> {
    let root_s = drm_root(fs_root);
    let root = root_s.as_str();
    for card in drm_cards(root) {
        if let Ok(s) = fs::read_to_string(card.join("device").join("mem_busy_percent")) {
            if let Ok(v) = s.trim().parse::<f64>() {
                return Some(v);
            }
        }
    }
    None
}

/// nvidia-smi csv `utilization.gpu,utilization.memory` -> `(gpu, mem)` where
/// either column may independently be `N/A`; returns `None` only when neither
/// column produced a valid reading (so `GpuCache` enters failure cooldown).
fn parse_nvidia_util_pair(out: &str) -> Option<(Option<f64>, Option<f64>)> {
    let first = out.lines().next()?;
    let mut it = first.split(',');
    let gpu = it.next().and_then(|s| s.trim().parse::<f64>().ok());
    let mem = it.next().and_then(|s| s.trim().parse::<f64>().ok());
    if gpu.is_none() && mem.is_none() {
        return None;
    }
    Some((gpu, mem))
}

/// nvidia-smi csv `utilization.gpu,utilization.memory` -> both percents.
/// N/A answers (some stacks) are honest None, never a fabricated zero.
pub fn parse_nvidia_util_csv(out: &str) -> Option<(f64, f64)> {
    let (gpu, mem) = parse_nvidia_util_pair(out)?;
    Some((gpu?, mem?))
}

fn nvidia_util_raw() -> Option<(Option<f64>, Option<f64>)> {
    if !which_nvidia_smi() {
        return None;
    }
    let out = std::process::Command::new("nvidia-smi")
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

fn nvidia_util_cached() -> Option<(Option<f64>, Option<f64>)> {
    let cache = NV_UTIL_CACHE.get_or_init(|| {
        Mutex::new(GpuCache::new(
            Duration::from_millis(900),
            Duration::from_secs(60),
        ))
    });
    cache.lock().unwrap().get(Instant::now(), nvidia_util_raw)
}

/// ONE cached nvidia-smi call for both utilizations. utilization.memory is
/// NVML's DRAM-busy percent; GB/s stays None (NVML reports no raw rate).
pub fn nvidia_mem_busy_percent() -> Option<f64> {
    nvidia_util_cached().and_then(|(_, mem)| mem)
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MemSample {
    /// DRAM traffic as % of the configured peak. May exceed 100 on
    /// bursts (or a too-low configured peak): the fixed-100 panel clips
    /// on paint, but the number itself stays honest.
    pub pct: f64,
    /// Total DRAM GB/s when the source reports raw bytes; None for the
    /// %-only fallbacks. The legend omits this half when None.
    pub gbs: Option<f64>,
}

/// The v0.7.0 memory sample in house fallback order (see section header).
pub fn gpu_mem_sample(fs_root: Option<&str>, peak_gbs: f64) -> Option<MemSample> {
    if let Some(m) = gpu_metrics_v3(fs_root) {
        // raw MB/s -> GB/s decimal, matching the Strix calibration band;
        // widen to u32 BEFORE adding so >=65536 MB/s never overflows u16.
        let total_mibs =
            m.dram_reads_mibs.unwrap_or(0) as u32 + m.dram_writes_mibs.unwrap_or(0) as u32;
        let gbs = total_mibs as f64 / 1000.0;
        return Some(MemSample {
            pct: gbs / peak_gbs.max(1.0) * 100.0,
            gbs: Some(gbs),
        });
    }
    if let Some(pct) = mem_busy_percent(fs_root) {
        return Some(MemSample { pct, gbs: None });
    }
    nvidia_mem_busy_percent().map(|pct| MemSample { pct, gbs: None })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fake_hwmon(root: &std::path::Path, files: &[(&str, &str)]) {
        let h = root.join("card0").join("device").join("hwmon").join("hwmon0");
        std::fs::create_dir_all(&h).unwrap();
        for (n, v) in files {
            std::fs::write(h.join(n), v).unwrap();
        }
    }

    #[test]
    fn cache_ttl_and_cooldown_matrix() {
        let t0 = Instant::now();
        let mut c = GpuCache::<u32>::new(Duration::from_millis(900), Duration::from_secs(60));
        // first fetch populates
        assert_eq!(c.get(t0, || Some(7)), Some(7));
        // within ttl: cached value even when fetch would fail
        assert_eq!(c.get(t0 + Duration::from_millis(500), || Some(9)), Some(7));
        // after ttl: fresh fetch
        assert_eq!(c.get(t0 + Duration::from_millis(1500), || Some(9)), Some(9));
        // failure opens cooldown and CLEANS the stale value
        assert_eq!(c.get(t0 + Duration::from_millis(3000), || None), None);
        assert_eq!(c.get(t0 + Duration::from_millis(3100), || Some(1)), None); // cooldown holds
        // after cooldown: recovery
        assert_eq!(c.get(t0 + Duration::from_secs(64), || Some(3)), Some(3));
    }

    #[test]
    fn amd_busy_reads_card_devices_in_sorted_order() {
        let tmp = tempfile::tempdir().unwrap();
        let r = tmp.path();
        for (card, val) in [("card1", "garbage"), ("card10", "42"), ("card2", "17")] {
            let d = r.join(card).join("device");
            std::fs::create_dir_all(&d).unwrap();
            std::fs::write(d.join("gpu_busy_percent"), val).unwrap();
        }
        std::fs::create_dir_all(r.join("notacard")).unwrap();
        // string sort: card10 before card2; card1 readable-but-junk falls through
        assert_eq!(amd_busy_percent(Some(r.to_str().unwrap())), Some(42.0));
        assert_eq!(amd_busy_percent(Some("/nonexistent-root-xyz")), None);
    }

    #[test]
    fn amd_vram_bytes_to_gib() {
        let tmp = tempfile::tempdir().unwrap();
        let d = tmp.path().join("card0").join("device");
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(d.join("mem_info_vram_used"), "3221225472\n").unwrap(); // 3 GiB
        std::fs::write(d.join("mem_info_vram_total"), "8589934592\n").unwrap(); // 8 GiB
        let (u, t) = amd_vram_gib(Some(tmp.path().to_str().unwrap())).unwrap();
        assert_eq!((u, t), (3.0, 8.0));
    }

    #[test]
    fn smi_parsers_honest_na() {
        assert_eq!(parse_smi_f64("N/A\n"), None); // the N/A power.draw shape
        assert_eq!(parse_smi_f64("120\n"), Some(120.0));
        assert_eq!(parse_smi_f64(""), None);
        assert_eq!(parse_vram_csv("5120, 8192"), Some((5.0, 8.0)));
        assert_eq!(parse_vram_csv("5120"), None);
        assert_eq!(parse_vram_csv("N/A, N/A"), None);
    }

    // PATH-injected fake nvidia-smi: the SHELL branch of every gpu fn,
    // including the honest truth — driver 595.99 answers power N/A.
    fn install_fake_smi(dir: &std::path::Path) {
        let script = dir.join("nvidia-smi");
        std::fs::write(&script, r#"#!/bin/sh
case "$*" in
  *utilization.gpu,utilization.memory*) echo "77, 42" ;;
  *utilization.gpu*) echo 77 ;;
  *memory.used,memory.total*) echo "5120, 8192" ;;
  *clocks.current.graphics*) echo 885 ;;
  *power.draw*) echo "N/A" ;;
  *) exit 1 ;;
esac
"#).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        std::env::set_var("PATH", dir);
    }

    fn reset_nv_util_cache_for_test() {
        if let Some(c) = NV_UTIL_CACHE.get() {
            *c.lock().unwrap() =
                GpuCache::new(Duration::from_millis(900), Duration::from_secs(60));
        }
    }

    struct PathGuard(Option<String>);
    impl PathGuard {
        fn set(dir: &std::path::Path) -> Self {
            let old = std::env::var("PATH").ok();
            reset_nv_util_cache_for_test();
            std::env::set_var("PATH", dir);
            Self(old)
        }
    }
    impl Drop for PathGuard {
        fn drop(&mut self) {
            reset_nv_util_cache_for_test();
            match &self.0 {
                Some(v) => std::env::set_var("PATH", v),
                None => std::env::remove_var("PATH"),
            }
        }
    }

    #[test]
    #[serial_test::serial]
    fn nvidia_shell_branch_via_fake_smi() {
        let tmp = tempfile::tempdir().unwrap();
        install_fake_smi(tmp.path());
        let _guard = PathGuard::set(tmp.path());
        assert!(which_nvidia_smi(), "fake must shadow");
        #[cfg(feature = "nvml")]
        assert_eq!(nvidia_busy_percent(), Some(77.0));
        assert_eq!(nvidia_vram_raw(), Some((5.0, 8.0)));
        assert_eq!(gpu_clock_mhz_from(None), Some(885.0));
        // honest truth: N/A wattage is honest ABSENCE, never 0
        assert_eq!(gpu_power_w_from(None), None);
    }

    #[test]
    fn label_parsers_three_backends() {
        assert_eq!(
            parse_nvidia_labels("NVIDIA GeForce RTX 4060\n\nNVIDIA GeForce RTX 4060\n"),
            vec!["NVIDIA GeForce RTX 4060".to_string(), "NVIDIA GeForce RTX 4060".to_string()]
        );
        assert!(parse_nvidia_labels("N/A\n").is_empty()); // honest absence
        assert_eq!(
            parse_rocm_labels("GPU[0]\t\t: GPU ID: 0x7550\n\t\t: Name:  AMD Radeon Graphics"),
            vec!["AMD Radeon Graphics".to_string()]
        );
        assert_eq!(parse_rocm_labels("no names here").len(), 0);
        assert_eq!(
            parse_vulkan_labels(r#"    deviceName = "RAPIDGO Graphics"#),
            vec!["RAPIDGO Graphics".to_string()]
        );
    }

    #[test]
    #[serial_test::serial]
    fn hwmon_value_laws() {
        let tmp = tempfile::tempdir().unwrap();
        let r = tmp.path().to_str().unwrap();
        fake_hwmon(tmp.path(), &[("cur_freq", "885000000\n"), ("power1_input", "60850000\n"), ("in1_input", "1025\n")]);
        // measured: ~60.85 W; Hz -> MHz; mV passthrough
        assert_eq!(hwmon_read(r, "cur_freq"), Some(885_000_000.0));
        assert_eq!(gpu_power_w_from(Some(r)), if which_nvidia_smi() { gpu_power_w() } else { Some(60.85) });
        assert_eq!(gpu_voltage_mv_from(Some(r)), Some(1025.0));
        // out-of-range voltage is noise, not truth
        fake_hwmon(tmp.path(), &[("in1_input", "40\n")]);
        assert_eq!(gpu_voltage_mv_from(Some(r)), None);
        // sub-50mW power reads as absent (idle sensor noise floor)
        fake_hwmon(tmp.path(), &[("power1_input", "10000\n")]);
        if !which_nvidia_smi() {
            assert_eq!(gpu_power_w_from(Some(r)), None);
        }
    }

    // ── v0.7.0 GPU memory bandwidth ──────────────────────────────────

    /// A v3.0-shaped blob (264 bytes): header `[0x08, 0x01, 3, 0]`,
    /// u8 activity @42, u16 LE reads @94, writes @96.
    fn v3_blob(activity: u8, reads: u16, writes: u16) -> Vec<u8> {
        let mut b = vec![0u8; GPU_METRICS_MIN_LEN];
        b[0..4].copy_from_slice(&[0x08, 0x01, 3, 0]);
        b[42] = activity;
        b[94..96].copy_from_slice(&reads.to_le_bytes());
        b[96..98].copy_from_slice(&writes.to_le_bytes());
        b
    }

    #[test]
    fn resolve_drm_root_laws() {
        assert_eq!(resolve_drm_root(Some("/explicit"), Some("/env")), "/explicit");
        assert_eq!(resolve_drm_root(None, Some("/env")), "/env");
        assert_eq!(resolve_drm_root(None, Some("")), "/sys/class/drm");
        assert_eq!(resolve_drm_root(None, None), "/sys/class/drm");
    }

    #[test]
    fn gpu_metrics_v3_parse_laws() {
        // the live Strix Halo calibration shape (busy sample ~46.5 GB/s)
        let m = parse_gpu_metrics_v3(&v3_blob(100, 41434, 5081)).unwrap();
        assert_eq!(m.gfx_activity, 100);
        assert_eq!(m.dram_reads_mibs, Some(41434));
        assert_eq!(m.dram_writes_mibs, Some(5081));
        // short blob is junk, not zeros (must be >= 264 bytes for v3.0)
        assert_eq!(parse_gpu_metrics_v3(&v3_blob(1, 1, 1)[..90]), None);
        assert_eq!(parse_gpu_metrics_v3(&v3_blob(1, 1, 1)[..263]), None);
        // wrong format_revision or content_revision is rejected
        let mut bad_fmt = v3_blob(50, 1000, 2000);
        bad_fmt[2] = 2;
        assert_eq!(parse_gpu_metrics_v3(&bad_fmt), None);
        let mut bad_cnt = v3_blob(50, 1000, 2000);
        bad_cnt[3] = 1;
        assert_eq!(parse_gpu_metrics_v3(&bad_cnt), None);
        // both fields N/A is honest absence
        assert_eq!(parse_gpu_metrics_v3(&v3_blob(50, 0xFFFF, 0xFFFF)), None);
        // one side N/A still totals the side that answers
        let half = parse_gpu_metrics_v3(&v3_blob(50, 12345, 0xFFFF)).unwrap();
        assert_eq!(half.dram_reads_mibs, Some(12345));
        assert_eq!(half.dram_writes_mibs, None);
        // little-endian check: 0x1234 reads as 0x3412 big-endian would
        let le = parse_gpu_metrics_v3(&v3_blob(0, 0x1234, 0)).unwrap();
        assert_eq!(le.dram_reads_mibs, Some(0x1234));
    }

    #[test]
    fn gpu_metrics_v3_first_readable_card_wins() {
        let tmp = tempfile::tempdir().unwrap();
        let r = tmp.path();
        // card0 answers garbage (too short); card2 answers truth; the
        // "notacard" dir and a plain file never count.
        let d0 = r.join("card0").join("device");
        std::fs::create_dir_all(&d0).unwrap();
        std::fs::write(d0.join("gpu_metrics"), [0u8; 10]).unwrap();
        std::fs::write(r.join("cardfile"), b"junk").unwrap();
        std::fs::create_dir_all(r.join("notacard").join("device")).unwrap();
        std::fs::write(r.join("notacard").join("device").join("gpu_metrics"), v3_blob(9, 1, 1)).unwrap();
        let d2 = r.join("card2").join("device");
        std::fs::create_dir_all(&d2).unwrap();
        std::fs::write(d2.join("gpu_metrics"), v3_blob(42, 1000, 2000)).unwrap();
        let m = gpu_metrics_v3(Some(r.to_str().unwrap())).unwrap();
        assert_eq!((m.gfx_activity, m.dram_reads_mibs, m.dram_writes_mibs), (42, Some(1000), Some(2000)));
        assert_eq!(gpu_metrics_v3(Some("/nonexistent-root-xyz")), None);
    }

    #[test]
    fn mem_busy_percent_fallback_laws() {
        let tmp = tempfile::tempdir().unwrap();
        let r = tmp.path();
        let d = r.join("card1").join("device");
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(d.join("mem_busy_percent"), "61.5\n").unwrap();
        assert_eq!(mem_busy_percent(Some(r.to_str().unwrap())), Some(61.5));
        // junk and absence are both honest None
        std::fs::write(d.join("mem_busy_percent"), "N/A\n").unwrap();
        assert_eq!(mem_busy_percent(Some(r.to_str().unwrap())), None);
        std::fs::remove_file(d.join("mem_busy_percent")).unwrap();
        assert_eq!(mem_busy_percent(Some(r.to_str().unwrap())), None);
    }

    #[test]
    fn gpu_mem_sample_source_order() {
        // 1. v3 wins outright — GB/s known, pct = total/peak*100
        let tmp = tempfile::tempdir().unwrap();
        let r = tmp.path();
        let d = r.join("card1").join("device");
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(d.join("gpu_metrics"), v3_blob(37, 30000, 20000)).unwrap();
        // also present but MUST NOT be consulted (v3 answers first)
        std::fs::write(d.join("mem_busy_percent"), "99").unwrap();
        let s = gpu_mem_sample(Some(r.to_str().unwrap()), 256.0).unwrap();
        assert_eq!(s.gbs, Some(50.0));
        assert!((s.pct - 19.53125).abs() < 1e-9);
        // configurable peak re-normalises
        let s2 = gpu_mem_sample(Some(r.to_str().unwrap()), 500.0).unwrap();
        assert!((s2.pct - 10.0).abs() < 1e-9);

        // 2. no v3 anywhere -> mem_busy_percent answers, GB/s honestly None
        let tmp2 = tempfile::tempdir().unwrap();
        let r2 = tmp2.path();
        let d2 = r2.join("card0").join("device");
        std::fs::create_dir_all(&d2).unwrap();
        std::fs::write(d2.join("mem_busy_percent"), "61.5\n").unwrap();
        let s3 = gpu_mem_sample(Some(r2.to_str().unwrap()), 256.0).unwrap();
        assert_eq!(s3.pct, 61.5);
        assert_eq!(s3.gbs, None);
    }

    #[test]
    fn gpu_mem_sample_widens_u16_before_adding() {
        let tmp = tempfile::tempdir().unwrap();
        let d = tmp.path().join("card0").join("device");
        std::fs::create_dir_all(&d).unwrap();
        // 50_000 + 30_000 = 80_000 MiB/s (> u16::MAX 65535) -> 80.0 GB/s
        std::fs::write(d.join("gpu_metrics"), v3_blob(90, 50_000, 30_000)).unwrap();
        let s = gpu_mem_sample(Some(tmp.path().to_str().unwrap()), 256.0).unwrap();
        assert_eq!(s.gbs, Some(80.0));
        assert!((s.pct - (80.0 / 256.0 * 100.0)).abs() < 1e-9);
    }

    #[test]
    fn gpu_metrics_non_v3_falls_through_to_mem_busy_percent() {
        // v1.x / v2.x gpu_metrics (>= 98 bytes, format_revision != 3) must
        // return None from parse_gpu_metrics_v3 and fall through to mem_busy_percent.
        let mut v2 = vec![0u8; 128];
        v2[0..4].copy_from_slice(&[0x80, 0x00, 2, 1]);
        v2[94..96].copy_from_slice(&40_000u16.to_le_bytes());
        v2[96..98].copy_from_slice(&10_000u16.to_le_bytes());
        assert_eq!(parse_gpu_metrics_v3(&v2), None);

        let tmp = tempfile::tempdir().unwrap();
        let d = tmp.path().join("card0").join("device");
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(d.join("gpu_metrics"), &v2).unwrap();
        std::fs::write(d.join("mem_busy_percent"), "61.5\n").unwrap();
        let s = gpu_mem_sample(Some(tmp.path().to_str().unwrap()), 256.0).unwrap();
        assert_eq!(s.pct, 61.5);
        assert_eq!(s.gbs, None);
    }

    #[test]
    #[serial_test::serial]
    fn nvidia_combined_util_single_call() {
        let tmp = tempfile::tempdir().unwrap();
        let count_file = tmp.path().join("calls.log");
        let script = tmp.path().join("nvidia-smi");
        std::fs::write(
            &script,
            format!(
                "#!/bin/sh\necho 1 >> \"{}\"\ncase \"$*\" in\n  *utilization.gpu,utilization.memory*) echo \"77, 42\" ;;\n  *) exit 1 ;;\nesac\n",
                count_file.display()
            ),
        )
        .unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let _guard = PathGuard::set(tmp.path());
        clear_nv_util_cache();

        // the combined query answers BOTH columns from ONE fork
        assert_eq!(parse_nvidia_util_csv("77, 42\n"), Some((77.0, 42.0)));
        assert_eq!(parse_nvidia_util_csv("N/A, N/A\n"), None);

        let gpu = gpu_busy_percent_from(Some("/nonexistent-root-xyz"));
        let mem = gpu_mem_sample(Some("/nonexistent-root-xyz"), 256.0);
        let mem2 = nvidia_mem_busy_percent();
        #[cfg(feature = "nvml")]
        assert_eq!(gpu, Some(77.0));
        #[cfg(not(feature = "nvml"))]
        let _ = gpu;
        assert_eq!(mem, Some(MemSample { pct: 42.0, gbs: None }));
        assert_eq!(mem2, Some(42.0));

        let calls = std::fs::read_to_string(&count_file).unwrap_or_default();
        assert_eq!(
            calls.lines().count(),
            1,
            "polling both GPU% and MEM% in a tick must invoke nvidia-smi at most once, got: {calls:?}"
        );
    }

    #[test]
    #[serial_test::serial]
    fn gpu_mem_sample_nvidia_fallback_and_total_failure() {
        let sysfs = tempfile::tempdir().unwrap();
        let sys_root = sysfs.path().to_str().unwrap();

        // 1. Falls back to NVIDIA when sysfs has no AMD metrics.
        let smi_dir = tempfile::tempdir().unwrap();
        install_fake_smi(smi_dir.path());
        {
            let _guard = PathGuard::set(smi_dir.path());
            clear_nv_util_cache();
            let s = gpu_mem_sample(Some(sys_root), 256.0).unwrap();
            assert_eq!(s.pct, 42.0);
            assert_eq!(s.gbs, None);
        }

        // 2. Returns None when all sources fail (no nvidia-smi in PATH).
        let empty_bin = tempfile::tempdir().unwrap();
        {
            let _guard = PathGuard::set(empty_bin.path());
            clear_nv_util_cache();
            assert_eq!(gpu_mem_sample(Some(sys_root), 256.0), None);
        }

        // 3. Returns None when nvidia-smi returns N/A.
        let fail_bin = tempfile::tempdir().unwrap();
        let fail_script = fail_bin.path().join("nvidia-smi");
        std::fs::write(&fail_script, "#!/bin/sh\necho \"N/A, N/A\"\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&fail_script, std::fs::Permissions::from_mode(0o755))
                .unwrap();
        }
        {
            let _guard = PathGuard::set(fail_bin.path());
            clear_nv_util_cache();
            assert_eq!(gpu_mem_sample(Some(sys_root), 256.0), None);
        }
    }
}
