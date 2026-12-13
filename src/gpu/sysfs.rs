use std::fs;
use std::path::PathBuf;

pub const GPU_METRICS_MIN_LEN: usize = 264;
/// The v3 "no reading" sentinel for u16 fields.
pub const METRICS_N_A: u16 = 0xFFFF;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GpuMetricsV3 {
    pub gfx_activity: u8,
    /// None when the field answered 0xFFFF (N/A) — never a fake zero.
    pub dram_reads_mibs: Option<u16>,
    pub dram_writes_mibs: Option<u16>,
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

/// Parse an amdgpu `gpu_metrics` v3.0 blob.
pub fn parse_gpu_metrics_v3(bytes: &[u8]) -> Option<GpuMetricsV3> {
    if bytes.len() < GPU_METRICS_MIN_LEN {
        return None;
    }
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
        dram_reads_mibs: reads.filter(|x| *x != METRICS_N_A),
        dram_writes_mibs: writes.filter(|x| *x != METRICS_N_A),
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
        let mut b = vec![0u8; GPU_METRICS_MIN_LEN];
        b[0..4].copy_from_slice(&[0x08, 0x01, 3, 0]);
        b[42] = activity;
        b[94..96].copy_from_slice(&reads.to_le_bytes());
        b[96..98].copy_from_slice(&writes.to_le_bytes());
        b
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
}
