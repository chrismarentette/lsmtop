use std::sync::OnceLock;
use super::nvidia::{
    nvidia_busy_percent, nvidia_clock_mhz, nvidia_hw_cached, nvidia_hw_into_tick, nvidia_labels,
    nvidia_mem_busy_percent, nvidia_power_w, nvidia_vram_cached, which_nvidia_smi,
};
use super::sysfs::{
    amd_busy_percent, amd_gtt_gib_from, amd_temp_c_with_fallback, amd_vram_gib, drm_root,
    gpu_metrics_v3, hwmon_read, mem_busy_percent, pp_cur_state, pp_dpm,
};
use super::{
    parse_rocm_labels, parse_vulkan_labels, GpuBackendKind, GpuProvider, GpuTickSample, MemSample,
};

pub struct LinuxGpuProvider;

fn drm_override(fs_root: Option<&str>) -> bool {
    fs_root.is_some()
        || std::env::var("LSMTOP_DRM_ROOT")
            .map(|v| !v.is_empty())
            .unwrap_or(false)
}

pub fn linux_gpu_busy_percent_from(fs_root: Option<&str>) -> Option<f32> {
    if let Some(amd) = amd_busy_percent(fs_root) {
        return Some(amd);
    }
    #[cfg(feature = "nvml")]
    {
        nvidia_busy_percent()
    }
    #[cfg(not(feature = "nvml"))]
    {
        let _ = nvidia_busy_percent();
        None
    }
}

pub fn linux_gpu_mem_sample(fs_root: Option<&str>, peak_gbs: f64) -> Option<MemSample> {
    if let Some(m) = gpu_metrics_v3(fs_root) {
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

pub fn linux_gpu_clock_mhz_from(fs_root: Option<&str>) -> Option<f64> {
    if !(drm_override(fs_root) && amd_busy_percent(fs_root).is_some()) && which_nvidia_smi() {
        return nvidia_clock_mhz();
    }
    let root_s = drm_root(fs_root);
    hwmon_read(root_s.as_str(), "cur_freq")
        .filter(|hz| *hz > 1.0)
        .map(|hz| hz / 1_000_000.0)
}

pub fn linux_gpu_voltage_mv_from(fs_root: Option<&str>) -> Option<f64> {
    let root_s = drm_root(fs_root);
    hwmon_read(root_s.as_str(), "in1_input").filter(|mv| (100.0..3000.0).contains(mv))
}

pub fn linux_gpu_power_w_from(fs_root: Option<&str>) -> Option<f64> {
    if !(drm_override(fs_root) && amd_busy_percent(fs_root).is_some()) && which_nvidia_smi() {
        return nvidia_power_w();
    }
    let root_s = drm_root(fs_root);
    hwmon_read(root_s.as_str(), "power1_input")
        .map(|uz| uz / 1_000_000.0)
        .filter(|w| *w > 0.05)
}
/// Hardware probe parity (card id:38a1ec): cur/max clocks, temp, measured
/// or ~W-estimated power with cap/fan/pstate/throttle. Same backend
/// preference as the clock/power getters: NVIDIA unless an injected
/// `fs_root`/`LSMTOP_DRM_ROOT` tree is an AMD card. AMD answers purely
/// from sysfs (`pp_dpm_sclk`/`pp_dpm_mclk`/`pp_cur_state` + `gpu_metrics`
/// v3) — zero rocm-smi forks.
pub fn linux_gpu_hw_from(fs_root: Option<&str>) -> GpuTickSample {
    let mut s = GpuTickSample::default();
    let prefer_amd = drm_override(fs_root) && amd_busy_percent(fs_root).is_some();
    if !prefer_amd && which_nvidia_smi() {
        if let Some(hw) = nvidia_hw_cached() {
            nvidia_hw_into_tick(&hw, &mut s);
            return s;
        }
    }
    if let Some(pm) = pp_dpm(fs_root, "pp_dpm_sclk") {
        s.core_mhz = pm.active_mhz;
        s.core_max_mhz = pm.max_mhz;
    }
    if let Some(pm) = pp_dpm(fs_root, "pp_dpm_mclk") {
        s.mem_mhz = pm.active_mhz;
        s.mem_max_mhz = pm.max_mhz;
    }
    if let Some(state) = pp_cur_state(fs_root) {
        s.pstate = Some(format!("P{state}"));
    }
    if let Some(m) = gpu_metrics_v3(fs_root) {
        s.temp_c = m.temp_gfx_c;
        s.power_w = m.socket_power_w;
        if s.core_mhz.is_none() {
            s.core_mhz = m.avg_gfxclk_mhz;
        }
    }
    if s.temp_c.is_none() {
        s.temp_c = amd_temp_c_with_fallback(
            drm_root(fs_root).as_str(),
            std::path::Path::new("/sys/class/hwmon"),
        );
    }
    if let Some((used, total)) = amd_gtt_gib_from(fs_root) {
        s.gtt_used_gib = Some(used);
        s.gtt_total_gib = Some(total);
    }
    s.clock_mhz = s.core_mhz;
    s
}

impl GpuProvider for LinuxGpuProvider {
    fn backend(&self) -> GpuBackendKind {
        static BE: OnceLock<GpuBackendKind> = OnceLock::new();
        *BE.get_or_init(|| {
            let root = drm_root(None);
            let amd = std::path::Path::new(&root).exists()
                && std::fs::read_dir(&root)
                    .map(|rd| {
                        rd.flatten()
                            .any(|e| e.path().join("device").join("gpu_busy_percent").exists())
                    })
                    .unwrap_or(false);
            if amd {
                GpuBackendKind::AmdGpu
            } else if which_nvidia_smi() {
                GpuBackendKind::Nvidia
            } else {
                GpuBackendKind::None
            }
        })
    }

    fn device_labels(&self) -> Vec<String> {
        static LBL: OnceLock<Vec<String>> = OnceLock::new();
        LBL.get_or_init(|| {
            let run = |prog: &str, args: &[&str]| -> String {
                std::process::Command::new(prog)
                    .args(args)
                    .output()
                    .map(|o| String::from_utf8_lossy(&o.stdout).to_string())
                    .unwrap_or_default()
            };
            let skip_nv = drm_override(None) && amd_busy_percent(None).is_some();
            let mut out = if skip_nv {
                Vec::new()
            } else {
                nvidia_labels()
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

    fn vram_gib(&self) -> Option<(f64, f64)> {
        if let Some(v) = amd_vram_gib(None) {
            return Some(v);
        }
        nvidia_vram_cached()
    }

    fn sample_tick(&self, want_gpu: bool, want_mem: bool, peak_gbs: f64) -> GpuTickSample {
        let mut s = GpuTickSample::default();
        if want_gpu {
            s.busy_pct = linux_gpu_busy_percent_from(None).map(|v| v as f64);
        }
        if want_mem {
            s.mem = linux_gpu_mem_sample(None, peak_gbs);
        }
        if want_gpu {
            let hw = linux_gpu_hw_from(None);
            // hwmon fallbacks keep the pre-C1 readings (cur_freq /
            // power1_input) alive where pp_dpm/gpu_metrics stay silent.
            s.clock_mhz = hw.clock_mhz.or_else(|| linux_gpu_clock_mhz_from(None));
            s.power_w = hw.power_w.or_else(|| linux_gpu_power_w_from(None));
            s.core_mhz = hw.core_mhz;
            s.core_max_mhz = hw.core_max_mhz;
            s.mem_mhz = hw.mem_mhz;
            s.mem_max_mhz = hw.mem_max_mhz;
            s.temp_c = hw.temp_c;
            s.power_estimated = hw.power_estimated;
            s.power_cap_w = hw.power_cap_w;
            s.fan_pct = hw.fan_pct;
            s.pstate = hw.pstate;
            s.throttle = hw.throttle;
            s.gtt_used_gib = hw.gtt_used_gib;
            s.gtt_total_gib = hw.gtt_total_gib;
        }
        s
    }
}
