use std::fs;
use std::path::{Path, PathBuf};

pub const GPU_METRICS_MIN_LEN: usize = 264;
/// The v3 "no reading" sentinel for u16 fields.
pub const METRICS_N_A: u16 = 0xFFFF;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GpuMetricsV3 {
    pub gfx_activity: u8,
    /// None when the field answered 0xFFFF (N/A) — never a fake zero.
    pub dram_reads_mibs: Option<u16>,
    pub dram_writes_mibs: Option<u16>,
    /// `temperature_gfx` in °C. The u16 is 1/100 °C (kernel
    /// `gpu_metrics_v3_0`, verified against hwmon `temp1_input` on the
    /// house Strix); 0xFFFF, 0 and implausible readings read None.
    pub temp_gfx_c: Option<f64>,
    /// `average_socket_power` in W (u32, mW). 0/0xFFFFFFFF read None.
    pub socket_power_w: Option<f64>,
    /// `average_gfxclk_frequency` in MHz (u16). 0xFFFF/0 read None.
    pub avg_gfxclk_mhz: Option<f64>,
}

pub fn resolve_drm_root(fs_root: Option<&str>, env_val: Option<&str>) -> String {
    if let Some(r) = fs_root {
        return r.to_string();
    }
    if let Some(v) = env_val.filter(|v| !v.is_empty()) {
        return v.to_string();
    }
    "/sys/class/drm".to_string()
}

pub fn drm_root(fs_root: Option<&str>) -> String {
    let env_val = std::env::var("LSMTOP_DRM_ROOT").ok();
    resolve_drm_root(fs_root, env_val.as_deref())
}

pub fn drm_cards(root: &str) -> Vec<PathBuf> {
    let Ok(entries) = fs::read_dir(root) else {
        return Vec::new();
    };
    let mut v: Vec<PathBuf> = entries
        .filter_map(|e| e.ok())
        .filter(|e| {
            let p = e.path();
            p.is_dir() && e.file_name().to_string_lossy().starts_with("card")
        })
        .map(|e| e.path())
        .collect();
    v.sort();
    v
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
                    return Some((u / 1073741824.0, t / 1073741824.0));
                }
            }
        }
    }
    None
}

/// AMD APU shared system-RAM GPU pool (GTT) in GiB from `mem_info_gtt_used`
/// and `mem_info_gtt_total` under `dev_dir`. Kept strictly separate from
/// dedicated VRAM — never summed into `amd_vram_gib`.
pub fn amd_gtt_gib(dev_dir: &Path) -> Option<(f64, f64)> {
    let u_str = fs::read_to_string(dev_dir.join("mem_info_gtt_used")).ok()?;
    let t_str = fs::read_to_string(dev_dir.join("mem_info_gtt_total")).ok()?;
    let u = u_str.trim().parse::<f64>().ok()?;
    let t = t_str.trim().parse::<f64>().ok()?;
    Some((u / 1073741824.0, t / 1073741824.0))
}

/// First readable AMD GTT `(used_gib, total_gib)` under `<root>/card*/device/`.
pub fn amd_gtt_gib_from(fs_root: Option<&str>) -> Option<(f64, f64)> {
    let root_s = drm_root(fs_root);
    for card in drm_cards(root_s.as_str()) {
        if let Some(gtt) = amd_gtt_gib(&card.join("device")) {
            return Some(gtt);
        }
    }
    None
}

fn read_milli_temp_c(path: &Path) -> Option<f64> {
    let s = fs::read_to_string(path).ok()?;
    let milli = s.trim().parse::<f64>().ok()?;
    let c = milli / 1000.0;
    (0.0..200.0).contains(&c).then_some(c)
}

/// Reads an amdgpu hwmon temperature in °C, preferring `edge` / `junction`
/// labels and falling back to `temp1_input` (modeled on `gputaskman/drm.py`).
pub fn hwmon_temp_c(hwmon: &Path) -> Option<f64> {
    let mut names: Vec<String> = fs::read_dir(hwmon)
        .ok()
        .into_iter()
        .flatten()
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().to_string())
        .collect();
    names.sort();
    for want in ["edge", "junction"] {
        for name in &names {
            if let Some(prefix) = name.strip_suffix("_label") {
                if prefix.starts_with("temp") {
                    if let Ok(lbl) = fs::read_to_string(hwmon.join(name)) {
                        if lbl.trim() == want {
                            if let Some(c) = read_milli_temp_c(&hwmon.join(format!("{prefix}_input")))
                            {
                                return Some(c);
                            }
                        }
                    }
                }
            }
        }
    }
    read_milli_temp_c(&hwmon.join("temp1_input"))
}

/// CPU package temperature fallback (°C) from `k10temp` / `zenpower` / `coretemp`
/// under `hwmon_root` for integrated APUs lacking a dedicated GPU sensor.
pub fn cpu_package_temp_c(hwmon_root: &Path) -> Option<f64> {
    let mut hwmons: Vec<PathBuf> = fs::read_dir(hwmon_root)
        .ok()?
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .collect();
    hwmons.sort();
    let mut pkg_fallback = None;
    for dir in hwmons {
        let Ok(chip) = fs::read_to_string(dir.join("name")) else {
            continue;
        };
        if !matches!(chip.trim(), "k10temp" | "zenpower" | "coretemp") {
            continue;
        }
        let mut names: Vec<String> = fs::read_dir(&dir)
            .ok()
            .into_iter()
            .flatten()
            .filter_map(|e| e.ok())
            .map(|e| e.file_name().to_string_lossy().to_string())
            .collect();
        names.sort();
        for name in &names {
            let Some(prefix) = name.strip_suffix("_label") else {
                continue;
            };
            if !prefix.starts_with("temp") {
                continue;
            }
            let Ok(lbl) = fs::read_to_string(dir.join(name)) else {
                continue;
            };
            let lbl = lbl.trim();
            let Some(c) = read_milli_temp_c(&dir.join(format!("{prefix}_input"))) else {
                continue;
            };
            if matches!(lbl, "Tctl" | "Tdie" | "Package id 0") {
                return Some(c);
            }
            if lbl.starts_with("Package id") && pkg_fallback.is_none() {
                pkg_fallback = Some(c);
            }
        }
    }
    pkg_fallback
}

/// Reads GPU temperature from `<drm_root>/card*/device/hwmon/*`, falling back
/// to `cpu_package_temp_c(hwmon_root)` when no GPU hwmon sensor answers.
pub fn amd_temp_c_with_fallback(drm_root_path: &str, hwmon_root: &Path) -> Option<f64> {
    for card in drm_cards(drm_root_path) {
        let hm = card.join("device/hwmon");
        let Ok(entries) = fs::read_dir(&hm) else {
            continue;
        };
        let mut hwmons: Vec<PathBuf> = entries.filter_map(|e| e.ok()).map(|e| e.path()).collect();
        hwmons.sort();
        for h in hwmons {
            if let Some(c) = hwmon_temp_c(&h) {
                return Some(c);
            }
        }
    }
    cpu_package_temp_c(hwmon_root)
}

/// First readable `name` under <root>/card*/hwmon/*/ — root-injected so
/// tests carry captured sysfs shapes (house fs_root pattern).
pub fn hwmon_read(root: &str, name: &str) -> Option<f64> {
    for entry in fs::read_dir(root).ok()? {
        let card = entry.ok()?.path();
        let hm = card.join("device/hwmon");
        let Ok(hmons) = fs::read_dir(&hm) else { continue };
        for h in hmons.flatten() {
            if let Ok(sv) = fs::read_to_string(h.path().join(name)) {
                if let Ok(v) = sv.trim().parse::<f64>() {
                    return Some(v);
                }
            }
        }
    }
    None
}

fn le_u16(bytes: &[u8], off: usize) -> Option<u16> {
    if off + 2 > bytes.len() {
        return None;
    }
    Some(u16::from_le_bytes([bytes[off], bytes[off + 1]]))
}

fn le_u32(bytes: &[u8], off: usize) -> Option<u32> {
    if off + 4 > bytes.len() {
        return None;
    }
    Some(u32::from_le_bytes([
        bytes[off],
        bytes[off + 1],
        bytes[off + 2],
        bytes[off + 3],
    ]))
}

/// `gpu_metrics_v3_0` field offsets (kernel `kgd_pp_interface.h`, u64
/// forces 2 bytes of padding before `system_clock_counter` — confirmed by
/// `offsetof` against the header and a live Strix blob, total size 264).
pub const V3_OFF_TEMP_GFX: usize = 4;
pub const V3_OFF_GFX_ACTIVITY: usize = 42;
pub const V3_OFF_DRAM_READS: usize = 94;
pub const V3_OFF_DRAM_WRITES: usize = 96;
pub const V3_OFF_SOCKET_POWER: usize = 112;
pub const V3_OFF_AVG_GFXCLK: usize = 174;

/// Parse an amdgpu `gpu_metrics` v3.0 blob.
pub fn parse_gpu_metrics_v3(bytes: &[u8]) -> Option<GpuMetricsV3> {
    if bytes.len() < GPU_METRICS_MIN_LEN {
        return None;
    }
    if bytes[2] != 3 || bytes[3] != 0 {
        return None;
    }
    let reads = le_u16(bytes, V3_OFF_DRAM_READS);
    let writes = le_u16(bytes, V3_OFF_DRAM_WRITES);
    let answers = |v: Option<u16>| v.is_some_and(|x| x != METRICS_N_A);
    if !(answers(reads) || answers(writes)) {
        return None;
    }
    Some(GpuMetricsV3 {
        gfx_activity: bytes[V3_OFF_GFX_ACTIVITY],
        dram_reads_mibs: reads.filter(|x| *x != METRICS_N_A),
        dram_writes_mibs: writes.filter(|x| *x != METRICS_N_A),
        temp_gfx_c: le_u16(bytes, V3_OFF_TEMP_GFX)
            .filter(|t| *t != METRICS_N_A && *t > 0)
            .map(|t| t as f64 / 100.0)
            .filter(|c| (0.0..200.0).contains(c)),
        socket_power_w: le_u32(bytes, V3_OFF_SOCKET_POWER)
            .filter(|mw| *mw != 0 && *mw != u32::MAX)
            .map(|mw| mw as f64 / 1000.0)
            .filter(|w| (0.0..1000.0).contains(w)),
        avg_gfxclk_mhz: le_u16(bytes, V3_OFF_AVG_GFXCLK)
            .filter(|m| *m != METRICS_N_A && *m > 0)
            .map(|m| m as f64),
    })
}

/// First readable `gpu_metrics` v3 blob under <root>/card*/device/.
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

/// One `pp_dpm_*` table: the `*`-marked active level and the highest
/// listed level, both in MHz.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PmLevels {
    pub active_mhz: Option<f64>,
    pub max_mhz: Option<f64>,
}

/// Parses `pp_dpm_sclk`/`pp_dpm_mclk` text tables. Rows look like
/// `0: 120Mhz *`, `S: 19Mhz *` (deep sleep) or `3: 1100Mhz` — the `*`
/// marks the active level. Returns None only when no row carries a
/// parseable MHz value.
pub fn parse_pp_dpm(text: &str) -> Option<PmLevels> {
    let mut active = None;
    let mut max: Option<f64> = None;
    for ln in text.lines() {
        let t = ln.trim();
        if t.is_empty() {
            continue;
        }
        let mut val = None;
        for tok in t.split_whitespace() {
            if let Some(head) = tok.to_ascii_lowercase().strip_suffix("mhz") {
                val = head.parse::<f64>().ok();
                if val.is_some() {
                    break;
                }
            }
        }
        let v = match val {
            Some(v) => v,
            None => continue,
        };
        if t.ends_with('*') {
            active = Some(v);
        }
        max = Some(max.map_or(v, |m| m.max(v)));
    }
    if active.is_none() && max.is_none() {
        return None;
    }
    Some(PmLevels {
        active_mhz: active,
        max_mhz: max,
    })
}

/// First readable `pp_dpm_*` under <root>/card*/device/.
pub fn pp_dpm(fs_root: Option<&str>, file: &str) -> Option<PmLevels> {
    let root_s = drm_root(fs_root);
    for card in drm_cards(root_s.as_str()) {
        if let Ok(s) = fs::read_to_string(card.join("device").join(file)) {
            if let Some(pm) = parse_pp_dpm(&s) {
                return Some(pm);
            }
        }
    }
    None
}

/// `pp_cur_state`: the current DPM power state index (P-state).
pub fn pp_cur_state(fs_root: Option<&str>) -> Option<u32> {
    let root_s = drm_root(fs_root);
    for card in drm_cards(root_s.as_str()) {
        if let Ok(s) = fs::read_to_string(card.join("device").join("pp_cur_state")) {
            if let Ok(v) = s.trim().parse::<u32>() {
                return Some(v);
            }
        }
    }
    None
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    fn fake_hwmon(root: &std::path::Path, files: &[(&str, &str)]) {
        let h = root.join("card0").join("device").join("hwmon").join("hwmon0");
        fs::create_dir_all(&h).unwrap();
        for (n, v) in files {
            fs::write(h.join(n), v).unwrap();
        }
    }

    pub fn v3_blob(activity: u8, reads: u16, writes: u16) -> Vec<u8> {
        v3_blob_hw(activity, reads, writes, 0, 0, 0)
    }

    /// Blob with the C1 hardware fields set: temp (1/100 °C u16), socket
    /// power (mW u32), avg gfxclk (MHz u16) at their header offsets.
    pub fn v3_blob_hw(
        activity: u8,
        reads: u16,
        writes: u16,
        temp_c100: u16,
        socket_mw: u32,
        gfxclk_mhz: u16,
    ) -> Vec<u8> {
        let mut b = vec![0u8; GPU_METRICS_MIN_LEN];
        b[0..4].copy_from_slice(&[0x08, 0x01, 3, 0]);
        b[4..6].copy_from_slice(&temp_c100.to_le_bytes());
        b[42] = activity;
        b[94..96].copy_from_slice(&reads.to_le_bytes());
        b[96..98].copy_from_slice(&writes.to_le_bytes());
        b[112..116].copy_from_slice(&socket_mw.to_le_bytes());
        b[174..176].copy_from_slice(&gfxclk_mhz.to_le_bytes());
        b
    }

    #[test]
    fn gpu_metrics_v3_hw_fields_parse_with_na_guards() {
        let m = parse_gpu_metrics_v3(&v3_blob_hw(42, 3740, 2275, 6825, 64256, 1576)).unwrap();
        assert_eq!(m.gfx_activity, 42);
        assert!((m.temp_gfx_c.unwrap() - 68.25).abs() < 1e-9);
        assert!((m.socket_power_w.unwrap() - 64.256).abs() < 1e-9);
        assert_eq!(m.avg_gfxclk_mhz, Some(1576.0));
        // zeros / sentinels read None — never a fake 0 W idle.
        let z = parse_gpu_metrics_v3(&v3_blob_hw(10, 1, 1, 0xFFFF, 0xFFFF_FFFF, 0xFFFF)).unwrap();
        assert_eq!((z.temp_gfx_c, z.socket_power_w, z.avg_gfxclk_mhz), (None, None, None));
        let zeroed = parse_gpu_metrics_v3(&v3_blob_hw(10, 1, 1, 0, 0, 0)).unwrap();
        assert_eq!((zeroed.temp_gfx_c, zeroed.socket_power_w, zeroed.avg_gfxclk_mhz), (None, None, None));
    }

    #[test]
    fn parse_pp_dpm_active_star_and_max() {
        let s = "0: 120Mhz *\n1: 400Mhz\n2: 1100Mhz\n";
        assert_eq!(
            parse_pp_dpm(s),
            Some(PmLevels { active_mhz: Some(120.0), max_mhz: Some(1100.0) })
        );
        // deep-sleep row may carry the star; trailing blanks tolerated.
        let d = "S: 19Mhz *\n0: 615Mhz\n3: 1000Mhz \n";
        assert_eq!(
            parse_pp_dpm(d),
            Some(PmLevels { active_mhz: Some(19.0), max_mhz: Some(1000.0) })
        );
        // no star: max only.
        assert_eq!(
            parse_pp_dpm("0: 800Mhz\n1: 1108Mhz\n"),
            Some(PmLevels { active_mhz: None, max_mhz: Some(1108.0) })
        );
        assert_eq!(parse_pp_dpm(""), None);
        assert_eq!(parse_pp_dpm("garbage\nlines\n"), None);
        // unsorted levels: max is the max.
        assert_eq!(
            parse_pp_dpm("2: 900Mhz\n0: 300Mhz *\n1: 600Mhz\n"),
            Some(PmLevels { active_mhz: Some(300.0), max_mhz: Some(900.0) })
        );
    }

    #[test]
    fn pp_dpm_and_cur_state_read_first_card_device() {
        let tmp = tempfile::tempdir().unwrap();
        let r = tmp.path();
        let d0 = r.join("card0").join("device");
        let d1 = r.join("card1").join("device");
        std::fs::create_dir_all(&d0).unwrap();
        std::fs::create_dir_all(&d1).unwrap();
        std::fs::write(d1.join("pp_dpm_sclk"), "0: 210Mhz *\n1: 1100Mhz\n2: 2900Mhz\n").unwrap();
        std::fs::write(d1.join("pp_dpm_mclk"), "0: 800Mhz\n1: 1600Mhz *\n").unwrap();
        std::fs::write(d1.join("pp_cur_state"), "3\n").unwrap();
        // card0 first in sort order but lacks the files: card1 answers.
        assert_eq!(
            pp_dpm(Some(r.to_str().unwrap()), "pp_dpm_sclk"),
            Some(PmLevels { active_mhz: Some(210.0), max_mhz: Some(2900.0) })
        );
        assert_eq!(
            pp_dpm(Some(r.to_str().unwrap()), "pp_dpm_mclk"),
            Some(PmLevels { active_mhz: Some(1600.0), max_mhz: Some(1600.0) })
        );
        assert_eq!(pp_cur_state(Some(r.to_str().unwrap())), Some(3));
        assert_eq!(pp_dpm(Some("/nonexistent-root-xyz"), "pp_dpm_sclk"), None);
        assert_eq!(pp_cur_state(Some("/nonexistent-root-xyz")), None);
    }

    #[test]
    fn amd_busy_reads_card_devices_in_sorted_order() {
        let tmp = tempfile::tempdir().unwrap();
        let r = tmp.path();
        for (card, val) in [("card1", "garbage"), ("card10", "42"), ("card2", "17")] {
            let d = r.join(card).join("device");
            fs::create_dir_all(&d).unwrap();
            fs::write(d.join("gpu_busy_percent"), val).unwrap();
        }
        fs::create_dir_all(r.join("notacard")).unwrap();
        assert_eq!(amd_busy_percent(Some(r.to_str().unwrap())), Some(42.0));
        assert_eq!(amd_busy_percent(Some("/nonexistent-root-xyz")), None);
    }

    #[test]
    fn amd_vram_bytes_to_gib() {
        let tmp = tempfile::tempdir().unwrap();
        let d = tmp.path().join("card0").join("device");
        fs::create_dir_all(&d).unwrap();
        fs::write(d.join("mem_info_vram_used"), "3221225472\n").unwrap();
        fs::write(d.join("mem_info_vram_total"), "8589934592\n").unwrap();
        let (u, t) = amd_vram_gib(Some(tmp.path().to_str().unwrap())).unwrap();
        assert_eq!((u, t), (3.0, 8.0));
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
        let m = parse_gpu_metrics_v3(&v3_blob(100, 41434, 5081)).unwrap();
        assert_eq!(m.gfx_activity, 100);
        assert_eq!(m.dram_reads_mibs, Some(41434));
        assert_eq!(m.dram_writes_mibs, Some(5081));
        assert_eq!(parse_gpu_metrics_v3(&v3_blob(1, 1, 1)[..90]), None);
        assert_eq!(parse_gpu_metrics_v3(&v3_blob(1, 1, 1)[..263]), None);
        let mut bad_fmt = v3_blob(50, 1000, 2000);
        bad_fmt[2] = 2;
        assert_eq!(parse_gpu_metrics_v3(&bad_fmt), None);
        let mut bad_cnt = v3_blob(50, 1000, 2000);
        bad_cnt[3] = 1;
        assert_eq!(parse_gpu_metrics_v3(&bad_cnt), None);
        assert_eq!(parse_gpu_metrics_v3(&v3_blob(50, 0xFFFF, 0xFFFF)), None);
        let half = parse_gpu_metrics_v3(&v3_blob(50, 12345, 0xFFFF)).unwrap();
        assert_eq!(half.dram_reads_mibs, Some(12345));
        assert_eq!(half.dram_writes_mibs, None);
        let le = parse_gpu_metrics_v3(&v3_blob(0, 0x1234, 0)).unwrap();
        assert_eq!(le.dram_reads_mibs, Some(0x1234));
    }

    #[test]
    fn gpu_metrics_v3_first_readable_card_wins() {
        let tmp = tempfile::tempdir().unwrap();
        let r = tmp.path();
        let d0 = r.join("card0").join("device");
        fs::create_dir_all(&d0).unwrap();
        fs::write(d0.join("gpu_metrics"), [0u8; 10]).unwrap();
        fs::write(r.join("cardfile"), b"junk").unwrap();
        fs::create_dir_all(r.join("notacard").join("device")).unwrap();
        fs::write(r.join("notacard").join("device").join("gpu_metrics"), v3_blob(9, 1, 1)).unwrap();
        let d2 = r.join("card2").join("device");
        fs::create_dir_all(&d2).unwrap();
        fs::write(d2.join("gpu_metrics"), v3_blob(42, 1000, 2000)).unwrap();
        let m = gpu_metrics_v3(Some(r.to_str().unwrap())).unwrap();
        assert_eq!((m.gfx_activity, m.dram_reads_mibs, m.dram_writes_mibs), (42, Some(1000), Some(2000)));
        assert_eq!(gpu_metrics_v3(Some("/nonexistent-root-xyz")), None);
    }

    #[test]
    fn mem_busy_percent_fallback_laws() {
        let tmp = tempfile::tempdir().unwrap();
        let r = tmp.path();
        let d = r.join("card1").join("device");
        fs::create_dir_all(&d).unwrap();
        fs::write(d.join("mem_busy_percent"), "61.5\n").unwrap();
        assert_eq!(mem_busy_percent(Some(r.to_str().unwrap())), Some(61.5));
        fs::write(d.join("mem_busy_percent"), "N/A\n").unwrap();
        assert_eq!(mem_busy_percent(Some(r.to_str().unwrap())), None);
        fs::remove_file(d.join("mem_busy_percent")).unwrap();
        assert_eq!(mem_busy_percent(Some(r.to_str().unwrap())), None);
    }

    #[test]
    fn hwmon_read_reads_first_card_hwmon() {
        let tmp = tempfile::tempdir().unwrap();
        let r = tmp.path().to_str().unwrap();
        fake_hwmon(tmp.path(), &[("cur_freq", "885000000\n"), ("in1_input", "1025\n")]);
        assert_eq!(hwmon_read(r, "cur_freq"), Some(885_000_000.0));
        assert_eq!(hwmon_read(r, "in1_input"), Some(1025.0));
    }

    #[test]
    fn amd_gtt_gib_reads_mock_gtt_distinct_from_vram() {
        let tmp = tempfile::tempdir().unwrap();
        let d = tmp.path().join("card0").join("device");
        fs::create_dir_all(&d).unwrap();
        // 2 GiB VRAM carveout vs 48 / 96 GiB GTT shared pool.
        fs::write(d.join("mem_info_vram_used"), "1073741824\n").unwrap();
        fs::write(d.join("mem_info_vram_total"), "2147483648\n").unwrap();
        fs::write(d.join("mem_info_gtt_used"), "51539607552\n").unwrap();
        fs::write(d.join("mem_info_gtt_total"), "103079215104\n").unwrap();
        let (vu, vt) = amd_vram_gib(Some(tmp.path().to_str().unwrap())).unwrap();
        let (gu, gt) = amd_gtt_gib(&d).unwrap();
        assert_eq!((vu, vt), (1.0, 2.0));
        assert_eq!((gu, gt), (48.0, 96.0));
        assert_eq!(amd_gtt_gib_from(Some(tmp.path().to_str().unwrap())), Some((48.0, 96.0)));
    }

    #[test]
    fn amd_temp_fallback_uses_gpu_temp_when_present() {
        let drm = tempfile::tempdir().unwrap();
        let hwmon_root = tempfile::tempdir().unwrap();
        fake_hwmon(drm.path(), &[("temp1_label", "edge\n"), ("temp1_input", "54000\n")]);
        let k10 = hwmon_root.path().join("hwmon1");
        fs::create_dir_all(&k10).unwrap();
        fs::write(k10.join("name"), "k10temp\n").unwrap();
        fs::write(k10.join("temp1_label"), "Tctl\n").unwrap();
        fs::write(k10.join("temp1_input"), "72500\n").unwrap();
        assert_eq!(
            amd_temp_c_with_fallback(drm.path().to_str().unwrap(), hwmon_root.path()),
            Some(54.0)
        );
    }

    #[test]
    fn amd_temp_fallback_uses_k10temp_tctl_when_gpu_temp_absent() {
        let drm = tempfile::tempdir().unwrap();
        let hwmon_root = tempfile::tempdir().unwrap();
        let k10 = hwmon_root.path().join("hwmon2");
        fs::create_dir_all(&k10).unwrap();
        fs::write(k10.join("name"), "k10temp\n").unwrap();
        fs::write(k10.join("temp1_label"), "Tctl\n").unwrap();
        fs::write(k10.join("temp1_input"), "68500\n").unwrap();
        assert_eq!(
            amd_temp_c_with_fallback(drm.path().to_str().unwrap(), hwmon_root.path()),
            Some(68.5)
        );
    }

    #[test]
    fn amd_temp_fallback_none_when_neither_present() {
        let drm = tempfile::tempdir().unwrap();
        let hwmon_root = tempfile::tempdir().unwrap();
        assert_eq!(
            amd_temp_c_with_fallback(drm.path().to_str().unwrap(), hwmon_root.path()),
            None
        );
    }
}
