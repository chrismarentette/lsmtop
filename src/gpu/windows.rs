use std::sync::OnceLock;

use super::nvidia::{
    nvidia_busy_percent, nvidia_clock_mhz, nvidia_labels, nvidia_mem_busy_percent, nvidia_power_w,
    nvidia_vram_cached, which_nvidia_smi,
};
use super::{parse_vulkan_labels, GpuBackendKind, GpuProvider, GpuTickSample, MemSample};

pub struct WinGpuProvider;

impl GpuProvider for WinGpuProvider {
    fn backend(&self) -> GpuBackendKind {
        static BE: OnceLock<GpuBackendKind> = OnceLock::new();
        *BE.get_or_init(|| {
            if which_nvidia_smi() {
                GpuBackendKind::Nvidia
            } else {
                GpuBackendKind::None
            }
        })
    }

    fn device_labels(&self) -> Vec<String> {
        static LBL: OnceLock<Vec<String>> = OnceLock::new();
        LBL.get_or_init(|| {
            let mut out = nvidia_labels();
            if out.is_empty() {
                let vk = std::process::Command::new("vulkaninfo")
                    .args(["--summary"])
                    .output()
                    .map(|o| String::from_utf8_lossy(&o.stdout).to_string())
                    .unwrap_or_default();
                out = parse_vulkan_labels(&vk);
            }
            out.truncate(8);
            out
        })
        .clone()
    }

    fn vram_gib(&self) -> Option<(f64, f64)> {
        nvidia_vram_cached()
    }

    fn sample_tick(&self, want_gpu: bool, want_mem: bool, _peak_gbs: f64) -> GpuTickSample {
        let mut s = GpuTickSample::default();
        if self.backend() == GpuBackendKind::None {
            return s;
        }
        if want_gpu {
            s.busy_pct = nvidia_busy_percent().map(|v| v as f64);
        }
        if want_mem {
            s.mem = nvidia_mem_busy_percent().map(|pct| MemSample { pct, gbs: None });
        }
        if want_gpu {
            s.clock_mhz = nvidia_clock_mhz();
            s.power_w = nvidia_power_w();
        }
        s
    }
}
