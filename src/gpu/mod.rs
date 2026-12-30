pub mod gguf;
pub mod growth;
#[cfg(target_os = "linux")]
pub mod linux;
pub mod nvidia;
pub mod sysfs;
#[cfg(target_os = "windows")]
pub mod windows;

use std::time::{Duration, Instant};

pub use growth::{GrowthFinding, SeriesKey, VramGrowthDetector};

pub use nvidia::{
    nvidia_busy_percent, nvidia_mem_busy_percent, parse_nvidia_labels, parse_nvidia_util_csv,
    parse_smi_f64, parse_vram_csv,
};
pub use sysfs::{
    amd_busy_percent, amd_gtt_gib, amd_gtt_gib_from, amd_temp_c_with_fallback, amd_vram_gib,
    cpu_package_temp_c, gpu_metrics_v3, hwmon_read, hwmon_temp_c, mem_busy_percent,
    parse_gpu_metrics_v3, parse_pp_dpm, pp_cur_state, pp_dpm, GpuMetricsV3, METRICS_N_A, PmLevels,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GpuBackendKind {
    AmdGpu,
    Nvidia,
    None,
}

impl GpuBackendKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::AmdGpu => "amdgpu",
            Self::Nvidia => "nvidia",
            Self::None => "none",
        }
    }

    pub fn panel_title(self) -> &'static str {
        match self {
            Self::AmdGpu => "APU %",
            Self::Nvidia | Self::None => "GPU %",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MemSample {
    /// DRAM traffic as % of the configured peak. May exceed 100 on bursts.
    pub pct: f64,
    /// Total DRAM GB/s when the source reports raw bytes; None for %-only fallbacks.
    pub gbs: Option<f64>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct GpuTickSample {
    pub busy_pct: Option<f64>,
    pub mem: Option<MemSample>,
    pub clock_mhz: Option<f64>,
    pub power_w: Option<f64>,
    pub voltage_mv: Option<f64>,
    /// Current gfx/core clock (MHz) — same source as `clock_mhz`, kept as
    /// the explicit hardware-probe spelling next to the max.
    pub core_mhz: Option<f64>,
    pub core_max_mhz: Option<f64>,
    /// Current memory clock (MHz); None on unified-APU drivers without a
    /// separate mclk table.
    pub mem_mhz: Option<f64>,
    pub mem_max_mhz: Option<f64>,
    pub temp_c: Option<f64>,
    /// True when `power_w` is the ~W load-model estimate (NVIDIA driver
    /// without a usable power.draw); measured readings leave it false.
    pub power_estimated: bool,
    pub power_cap_w: Option<f64>,
    pub fan_pct: Option<f64>,
    /// P-state label: NVIDIA `pstate` verbatim ("P0".."P15"), AMD
    /// `pp_cur_state` rendered as "P<n>".
    pub pstate: Option<String>,
    /// Throttle signal — NVIDIA `clocks_event_reasons.sw_power_cap`.
    /// None means the driver gave no answer (not "not throttling").
    pub throttle: Option<bool>,
    /// Shared system-RAM GPU pool (AMD APU GTT) in GiB, kept strictly
    /// separate from dedicated VRAM.
    pub gtt_used_gib: Option<f64>,
    pub gtt_total_gib: Option<f64>,
}

pub trait GpuProvider: Send + Sync {
    fn backend(&self) -> GpuBackendKind;
    fn device_labels(&self) -> Vec<String>;
    fn vram_gib(&self) -> Option<(f64, f64)>;
    fn sample_tick(&self, want_gpu: bool, want_mem: bool, peak_gbs: f64) -> GpuTickSample;
}

/// Clean no-op fallback for macOS and unsupported GPUs (omits GPU/MEM curves
/// rather than showing errors or probing Linux sysfs).
pub struct NullGpuProvider;

impl GpuProvider for NullGpuProvider {
    fn backend(&self) -> GpuBackendKind {
        GpuBackendKind::None
    }

    fn device_labels(&self) -> Vec<String> {
        Vec::new()
    }

    fn vram_gib(&self) -> Option<(f64, f64)> {
        None
    }

    fn sample_tick(&self, _want_gpu: bool, _want_mem: bool, _peak_gbs: f64) -> GpuTickSample {
        GpuTickSample::default()
    }
}

pub fn active_provider() -> &'static dyn GpuProvider {
    #[cfg(target_os = "linux")]
    {
        static P: linux::LinuxGpuProvider = linux::LinuxGpuProvider;
        &P
    }
    #[cfg(target_os = "windows")]
    {
        static P: windows::WinGpuProvider = windows::WinGpuProvider;
        &P
    }
    #[cfg(not(any(target_os = "linux", target_os = "windows")))]
    {
        static P: NullGpuProvider = NullGpuProvider;
        &P
    }
}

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

pub fn gpu_backend() -> &'static str {
    active_provider().backend().as_str()
}

pub fn device_labels() -> Vec<String> {
    active_provider().device_labels()
}

pub fn vram_gib() -> Option<(f64, f64)> {
    active_provider().vram_gib()
}

pub fn gpu_busy_percent() -> Option<f32> {
    gpu_busy_percent_from(None)
}

pub fn gpu_busy_percent_from(fs_root: Option<&str>) -> Option<f32> {
    #[cfg(target_os = "linux")]
    {
        linux::linux_gpu_busy_percent_from(fs_root)
    }
    #[cfg(not(target_os = "linux"))]
    {
        if let Some(r) = fs_root {
            if let Some(amd) = amd_busy_percent(Some(r)) {
                return Some(amd);
            }
        }
        #[cfg(target_os = "windows")]
        {
            if active_provider().backend() == GpuBackendKind::None {
                return None;
            }
            nvidia::nvidia_busy_percent()
        }
        #[cfg(not(target_os = "windows"))]
        {
            active_provider()
                .sample_tick(true, false, 256.0)
                .busy_pct
                .map(|v| v as f32)
        }
    }
}

pub fn gpu_mem_sample(fs_root: Option<&str>, peak_gbs: f64) -> Option<MemSample> {
    #[cfg(target_os = "linux")]
    {
        linux::linux_gpu_mem_sample(fs_root, peak_gbs)
    }
    #[cfg(not(target_os = "linux"))]
    {
        if fs_root.is_some() {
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
        }
        active_provider().sample_tick(false, true, peak_gbs).mem
    }
}

pub fn gpu_clock_mhz() -> Option<f64> {
    gpu_clock_mhz_from(None)
}

pub fn gpu_clock_mhz_from(fs_root: Option<&str>) -> Option<f64> {
    #[cfg(target_os = "linux")]
    {
        linux::linux_gpu_clock_mhz_from(fs_root)
    }
    #[cfg(not(target_os = "linux"))]
    {
        if let Some(r) = fs_root {
            return hwmon_read(r, "cur_freq")
                .filter(|hz| *hz > 1.0)
                .map(|hz| hz / 1_000_000.0);
        }
        #[cfg(target_os = "windows")]
        {
            if active_provider().backend() == GpuBackendKind::None {
                return None;
            }
            nvidia::nvidia_clock_mhz()
        }
        #[cfg(not(target_os = "windows"))]
        {
            active_provider().sample_tick(true, false, 256.0).clock_mhz
        }
    }
}

pub fn gpu_voltage_mv() -> Option<f64> {
    gpu_voltage_mv_from(None)
}

pub fn gpu_voltage_mv_from(fs_root: Option<&str>) -> Option<f64> {
    #[cfg(target_os = "linux")]
    {
        linux::linux_gpu_voltage_mv_from(fs_root)
    }
    #[cfg(not(target_os = "linux"))]
    {
        fs_root
            .and_then(|r| hwmon_read(r, "in1_input"))
            .filter(|mv| (100.0..3000.0).contains(mv))
    }
}

pub fn gpu_power_w() -> Option<f64> {
    gpu_power_w_from(None)
}

pub fn gpu_power_w_from(fs_root: Option<&str>) -> Option<f64> {
    #[cfg(target_os = "linux")]
    {
        linux::linux_gpu_power_w_from(fs_root)
    }
    #[cfg(not(target_os = "linux"))]
    {
        if let Some(r) = fs_root {
            return hwmon_read(r, "power1_input")
                .map(|uz| uz / 1_000_000.0)
                .filter(|w| *w > 0.05);
        }
        #[cfg(target_os = "windows")]
        {
            if active_provider().backend() == GpuBackendKind::None {
                return None;
            }
            nvidia::nvidia_power_w()
        }
        #[cfg(not(target_os = "windows"))]
        {
            active_provider().sample_tick(true, false, 256.0).power_w
        }
    }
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

/// vulkaninfo --summary: deviceName = value.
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

/// (used, total, available) GiB — MemAvailable semantics.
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

pub fn sysinfo_mem() -> (f64, f64) {
    use sysinfo::System;
    let mut sys = System::new();
    sys.refresh_memory();
    let used = sys.used_memory() as f64 / 1073741824.0;
    let total = sys.total_memory() as f64 / 1073741824.0;
    (used, total)
}

#[cfg(test)]
mod tests {
    use super::sysfs::tests::{v3_blob, v3_blob_hw};
    use super::*;

    #[test]
    fn null_gpu_provider_omits_gracefully() {
        let p = NullGpuProvider;
        assert_eq!(p.backend(), GpuBackendKind::None);
        assert_eq!(p.backend().as_str(), "none");
        assert_eq!(p.backend().panel_title(), "GPU %");
        assert!(p.device_labels().is_empty());
        assert_eq!(p.vram_gib(), None);
        assert_eq!(p.sample_tick(true, true, 256.0), GpuTickSample::default());
    }

    #[test]
    fn cache_ttl_and_cooldown_matrix() {
        let t0 = Instant::now();
        let mut c = GpuCache::<u32>::new(Duration::from_millis(900), Duration::from_secs(60));
        assert_eq!(c.get(t0, || Some(7)), Some(7));
        assert_eq!(c.get(t0 + Duration::from_millis(500), || Some(9)), Some(7));
        assert_eq!(c.get(t0 + Duration::from_millis(1500), || Some(9)), Some(9));
        assert_eq!(c.get(t0 + Duration::from_millis(3000), || None), None);
        assert_eq!(c.get(t0 + Duration::from_millis(3100), || Some(1)), None);
        assert_eq!(c.get(t0 + Duration::from_secs(64), || Some(3)), Some(3));
    }

    #[test]
    fn label_parsers_three_backends() {
        assert_eq!(
            parse_nvidia_labels("NVIDIA GeForce RTX 4060\n\nNVIDIA GeForce RTX 4060\n"),
            vec!["NVIDIA GeForce RTX 4060".to_string(), "NVIDIA GeForce RTX 4060".to_string()]
        );
        assert!(parse_nvidia_labels("N/A\n").is_empty());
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
    fn gpu_mem_sample_source_order() {
        let tmp = tempfile::tempdir().unwrap();
        let r = tmp.path();
        let d = r.join("card1").join("device");
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(d.join("gpu_metrics"), v3_blob(37, 30000, 20000)).unwrap();
        std::fs::write(d.join("mem_busy_percent"), "99").unwrap();
        let s = gpu_mem_sample(Some(r.to_str().unwrap()), 256.0).unwrap();
        assert_eq!(s.gbs, Some(50.0));
        assert!((s.pct - 19.53125).abs() < 1e-9);
        let s2 = gpu_mem_sample(Some(r.to_str().unwrap()), 500.0).unwrap();
        assert!((s2.pct - 10.0).abs() < 1e-9);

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
        std::fs::write(d.join("gpu_metrics"), v3_blob(90, 50_000, 30_000)).unwrap();
        let s = gpu_mem_sample(Some(tmp.path().to_str().unwrap()), 256.0).unwrap();
        assert_eq!(s.gbs, Some(80.0));
        assert!((s.pct - (80.0 / 256.0 * 100.0)).abs() < 1e-9);
    }

    #[test]
    fn gpu_metrics_non_v3_falls_through_to_mem_busy_percent() {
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

    #[cfg(target_os = "linux")]
    mod linux_shell_tests {
        use super::*;
        use super::super::nvidia::{clear_nv_util_cache, nvidia_vram_raw, which_nvidia_smi};
        use std::os::unix::fs::PermissionsExt;

        fn fake_hwmon(root: &std::path::Path, files: &[(&str, &str)]) {
            let h = root.join("card0").join("device").join("hwmon").join("hwmon0");
            std::fs::create_dir_all(&h).unwrap();
            for (n, v) in files {
                std::fs::write(h.join(n), v).unwrap();
            }
        }

        fn install_fake_smi(dir: &std::path::Path) {
            let script = dir.join("nvidia-smi");
            std::fs::write(
                &script,
                "#!/bin/sh\ncase \"$*\" in\n  *utilization.gpu,utilization.memory*) echo \"77, 42, 885, 2460, 8001, 8001, 45, N/A, N/A, 30, P8, Not Active\" ;;\n  *memory.used,memory.total*) echo \"5120, 8192\" ;;\n  *) exit 1 ;;\nesac\n",
            )
            .unwrap();
            std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        }

        struct PathGuard(Option<String>);
        impl PathGuard {
            fn set(dir: &std::path::Path) -> Self {
                let old = std::env::var("PATH").ok();
                clear_nv_util_cache();
                std::env::set_var("PATH", dir);
                Self(old)
            }
        }
        impl Drop for PathGuard {
            fn drop(&mut self) {
                clear_nv_util_cache();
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
            assert_eq!(gpu_power_w_from(None), None);
        }

        #[test]
        #[serial_test::serial]
        fn hwmon_value_laws() {
            let tmp = tempfile::tempdir().unwrap();
            let r = tmp.path().to_str().unwrap();
            fake_hwmon(
                tmp.path(),
                &[
                    ("cur_freq", "885000000\n"),
                    ("power1_input", "60850000\n"),
                    ("in1_input", "1025\n"),
                ],
            );
            assert_eq!(hwmon_read(r, "cur_freq"), Some(885_000_000.0));
            assert_eq!(
                gpu_power_w_from(Some(r)),
                if which_nvidia_smi() {
                    gpu_power_w()
                } else {
                    Some(60.85)
                }
            );
            assert_eq!(gpu_voltage_mv_from(Some(r)), Some(1025.0));
            fake_hwmon(tmp.path(), &[("in1_input", "40\n")]);
            assert_eq!(gpu_voltage_mv_from(Some(r)), None);
            fake_hwmon(tmp.path(), &[("power1_input", "10000\n")]);
            if !which_nvidia_smi() {
                assert_eq!(gpu_power_w_from(Some(r)), None);
            }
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
            std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
            let _guard = PathGuard::set(tmp.path());
            clear_nv_util_cache();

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
            assert_eq!(calls.lines().count(), 1);
        }

        #[test]
        #[serial_test::serial]
        fn nvidia_hw_fields_via_fake_smi_with_power_estimate() {
            let tmp = tempfile::tempdir().unwrap();
            let script = tmp.path().join("nvidia-smi");
            // 60 % gpu / 20 % mem, draw N/A, 100 W cap -> L = 0.48,
            // ratio 1: P = 10 + 90 * 0.48 = 53.2 W (estimated).
            std::fs::write(
                &script,
                "#!/bin/sh\necho \"60, 20, 2460, 2460, 8001, 8001, 45, N/A, 100, 30, P0, Not Active\"\n",
            )
            .unwrap();
            std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
            let _guard = PathGuard::set(tmp.path());
            clear_nv_util_cache();
            let s = super::super::linux::linux_gpu_hw_from(Some("/nonexistent-root-xyz"));
            assert_eq!(s.core_mhz, Some(2460.0));
            assert_eq!(s.core_max_mhz, Some(2460.0));
            assert_eq!(s.mem_mhz, Some(8001.0));
            assert_eq!(s.temp_c, Some(45.0));
            assert_eq!(s.power_cap_w, Some(100.0));
            assert_eq!(s.fan_pct, Some(30.0));
            assert_eq!(s.pstate.as_deref(), Some("P0"));
            assert_eq!(s.throttle, Some(false));
            let w = s.power_w.expect("estimate present");
            assert!(s.power_estimated);
            assert!((w - 53.2).abs() < 1e-9);
        }

        #[test]
        fn amd_hw_from_sysfs_without_rocm_smi() {
            let tmp = tempfile::tempdir().unwrap();
            let r = tmp.path();
            let d = r.join("card1").join("device");
            std::fs::create_dir_all(&d).unwrap();
            std::fs::write(d.join("gpu_busy_percent"), "31\n").unwrap();
            std::fs::write(d.join("pp_dpm_sclk"), "0: 210Mhz\n1: 1100Mhz *\n2: 2900Mhz\n").unwrap();
            std::fs::write(d.join("pp_dpm_mclk"), "0: 800Mhz\n1: 1600Mhz *\n").unwrap();
            std::fs::write(d.join("pp_cur_state"), "1\n").unwrap();
            std::fs::write(d.join("gpu_metrics"), v3_blob_hw(42, 3740, 2275, 6825, 64256, 1576))
                .unwrap();
            let s = super::super::linux::linux_gpu_hw_from(Some(r.to_str().unwrap()));
            assert_eq!(s.core_mhz, Some(1100.0));
            assert_eq!(s.core_max_mhz, Some(2900.0));
            assert_eq!(s.mem_mhz, Some(1600.0));
            assert_eq!(s.mem_max_mhz, Some(1600.0));
            assert_eq!(s.pstate.as_deref(), Some("P1"));
            assert!((s.temp_c.unwrap() - 68.25).abs() < 1e-9);
            assert!((s.power_w.unwrap() - 64.256).abs() < 1e-9);
            assert!(!s.power_estimated); // measured socket power, never a model
            assert_eq!(s.clock_mhz, Some(1100.0));
        }

        #[test]
        #[serial_test::serial]
        fn gpu_mem_sample_nvidia_fallback_and_total_failure() {
            let sysfs = tempfile::tempdir().unwrap();
            let sys_root = sysfs.path().to_str().unwrap();

            let smi_dir = tempfile::tempdir().unwrap();
            install_fake_smi(smi_dir.path());
            {
                let _guard = PathGuard::set(smi_dir.path());
                clear_nv_util_cache();
                let s = gpu_mem_sample(Some(sys_root), 256.0).unwrap();
                assert_eq!(s.pct, 42.0);
                assert_eq!(s.gbs, None);
            }

            let empty_bin = tempfile::tempdir().unwrap();
            {
                let _guard = PathGuard::set(empty_bin.path());
                clear_nv_util_cache();
                assert_eq!(gpu_mem_sample(Some(sys_root), 256.0), None);
            }

            let fail_bin = tempfile::tempdir().unwrap();
            let fail_script = fail_bin.path().join("nvidia-smi");
            std::fs::write(&fail_script, "#!/bin/sh\necho \"N/A, N/A\"\n").unwrap();
            std::fs::set_permissions(&fail_script, std::fs::Permissions::from_mode(0o755))
                .unwrap();
            {
                let _guard = PathGuard::set(fail_bin.path());
                clear_nv_util_cache();
                assert_eq!(gpu_mem_sample(Some(sys_root), 256.0), None);
            }
        }
    }
}
