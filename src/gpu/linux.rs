use std::sync::OnceLock;

use super::nvidia::{
    nvidia_busy_percent, nvidia_clock_mhz, nvidia_labels, nvidia_mem_busy_percent, nvidia_power_w,
    nvidia_vram_cached, which_nvidia_smi,
};
use super::sysfs::{
    amd_busy_percent, amd_vram_gib, drm_root, gpu_metrics_v3, hwmon_read, mem_busy_percent,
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
            s.clock_mhz = linux_gpu_clock_mhz_from(None);
            s.power_w = linux_gpu_power_w_from(None);
        }
        s
    }
}
