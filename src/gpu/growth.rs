//! Strict median-interval VRAM growth/leak slope detector.
//!
//! Ported from `gputaskman/src/gputaskman/growth.py` (3ef538 Card 3).
//! Tracks bounded ring buffers over **measured** VRAM bytes only (never
//! inferred or estimated bytes). `None` gaps, non-finite timestamps, and
//! process `start_time` changes (PID reuse/restart) reset the active
//! contiguous segment instead of bridging across missing evidence.

use std::collections::{HashMap, VecDeque};

/// Minimum contiguous segment duration (seconds) before emitting a finding.
pub const MIN_SEGMENT_SECONDS: f64 = 60.0;
/// Minimum readings required in each of the [`INTERVALS`] equal-width buckets.
pub const MIN_READINGS_PER_INTERVAL: usize = 3;
/// Minimum total growth (`late_median - early_median`) in bytes (1 MiB).
pub const MIN_GROWTH_BYTES: i128 = 1 << 20;
/// Each adjacent interval step must be at least `1/5` (20%) of total growth.
pub const MIN_STEP_NUMERATOR: i128 = 1;
pub const MIN_STEP_DENOMINATOR: i128 = 5;
/// Number of equal-width time intervals per segment.
pub const INTERVALS: usize = 3;
/// Allowed jitter (seconds) for a process's reported `started_at` timestamp.
pub const SAME_PROCESS_SECS: f64 = 2.0;
/// Default ring-buffer capacity per tracked series.
pub const DEFAULT_RING_CAP: usize = 600;

const BYTES_PER_GIB: f64 = (1u64 << 30) as f64;

/// Identity key for a tracked VRAM series.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum SeriesKey {
    /// GPU device-level measured VRAM series (e.g. `"card0"`, `"nvidia:0"`).
    Device(String),
    /// Per-process measured VRAM series scoped to a host namespace and PID.
    Process { host: String, pid: u32 },
}

/// A sustained, monotonic VRAM growth finding over a single contiguous segment.
#[derive(Debug, Clone, PartialEq)]
pub struct GrowthFinding {
    pub key: SeriesKey,
    pub label: String,
    pub started_at: Option<f64>,
    pub start: f64,
    pub end: f64,
    pub samples: usize,
    pub early_bytes: u64,
    pub middle_bytes: u64,
    pub late_bytes: u64,
    pub early_at: f64,
    pub late_at: f64,
    pub growth_bytes: i128,
    pub gib_per_hour: f64,
}

#[derive(Debug, Clone)]
struct SeriesState {
    label: String,
    started_at: Option<f64>,
    started_min: Option<f64>,
    started_max: Option<f64>,
    last_taken: Option<f64>,
    readings: VecDeque<(f64, u64)>,
}

impl SeriesState {
    fn new(label: String, started_at: Option<f64>) -> Self {
        Self {
            label,
            started_at,
            started_min: started_at,
            started_max: started_at,
            last_taken: None,
            readings: VecDeque::new(),
        }
    }

    fn reset(&mut self) {
        self.readings.clear();
        self.last_taken = None;
        self.started_at = None;
        self.started_min = None;
        self.started_max = None;
    }
}

/// Bounded, online median-interval VRAM growth detector.
#[derive(Debug, Clone)]
pub struct VramGrowthDetector {
    cap: usize,
    series: HashMap<SeriesKey, SeriesState>,
}

impl Default for VramGrowthDetector {
    fn default() -> Self {
        Self::new(DEFAULT_RING_CAP)
    }
}

impl VramGrowthDetector {
    pub fn new(cap: usize) -> Self {
        Self {
            cap: cap.max(INTERVALS * MIN_READINGS_PER_INTERVAL),
            series: HashMap::new(),
        }
    }

    /// Record one sample for `key`.
    ///
    /// Pass `measured_bytes: None` when VRAM is unavailable, unattributed, or
    /// only inferred/estimated — this explicitly breaks the active segment so
    /// gaps are never bridged.
    pub fn push(
        &mut self,
        key: SeriesKey,
        taken: f64,
        measured_bytes: Option<u64>,
        started_at: Option<f64>,
        label: impl Into<String>,
    ) {
        let label = label.into();
        let is_process = matches!(key, SeriesKey::Process { .. });

        // Non-finite timestamp or missing measured bytes breaks continuity.
        if !taken.is_finite() || measured_bytes.is_none() {
            if let Some(st) = self.series.get_mut(&key) {
                st.reset();
            }
            return;
        }
        let bytes = measured_bytes.unwrap();

        // Process series require a finite positive start_time to guard against PID reuse.
        let valid_start = if is_process {
            match started_at {
                Some(s) if s.is_finite() && s > 0.0 => Some(s),
                _ => {
                    if let Some(st) = self.series.get_mut(&key) {
                        st.reset();
                    }
                    return;
                }
            }
        } else {
            started_at.filter(|s| s.is_finite() && *s > 0.0)
        };

        let st = self
            .series
            .entry(key)
            .or_insert_with(|| SeriesState::new(label.clone(), valid_start));

        // Backwards or duplicate timestamp breaks continuity.
        if let Some(prev) = st.last_taken {
            if taken <= prev {
                st.reset();
            }
        }

        // PID reuse / restart resets the segment.
        if is_process {
            if let (Some(s), Some(smin), Some(smax)) =
                (valid_start, st.started_min, st.started_max)
            {
                let low = smin.min(s);
                let high = smax.max(s);
                if high - low > SAME_PROCESS_SECS {
                    st.reset();
                } else {
                    st.started_min = Some(low);
                    st.started_max = Some(high);
                }
            } else {
                st.started_at = valid_start;
                st.started_min = valid_start;
                st.started_max = valid_start;
            }
        }

        if st.started_at.is_none() {
            st.started_at = valid_start;
        }
        if !label.is_empty() {
            st.label = label;
        }
        st.last_taken = Some(taken);
        st.readings.push_back((taken, bytes));
        while st.readings.len() > self.cap {
            st.readings.pop_front();
        }
    }

    /// Current ring-buffer length for `key`.
    pub fn series_len(&self, key: &SeriesKey) -> usize {
        self.series.get(key).map(|s| s.readings.len()).unwrap_or(0)
    }

    /// Evaluate a single series for sustained monotonic VRAM growth.
    pub fn check(&self, key: &SeriesKey) -> Option<GrowthFinding> {
        let st = self.series.get(key)?;
        evaluate_segment(key, st)
    }

    /// Return all currently triggered findings, sorted by descending `growth_bytes`.
    pub fn findings(&self) -> Vec<GrowthFinding> {
        let mut out: Vec<GrowthFinding> = self
            .series
            .iter()
            .filter_map(|(k, st)| evaluate_segment(k, st))
            .collect();
        out.sort_by_key(|a| std::cmp::Reverse(a.growth_bytes));
        out
    }
}

fn median_low_f64(values: &mut [f64]) -> f64 {
    values.sort_by(|a, b| a.total_cmp(b));
    let idx = (values.len() - 1) / 2;
    values[idx]
}

fn median_low_u64(values: &mut [u64]) -> u64 {
    values.sort_unstable();
    let idx = (values.len() - 1) / 2;
    values[idx]
}

fn median_pair(group: &[(f64, u64)]) -> (f64, u64) {
    let mut times: Vec<f64> = group.iter().map(|&(t, _)| t).collect();
    let mut bytes: Vec<u64> = group.iter().map(|&(_, b)| b).collect();
    (median_low_f64(&mut times), median_low_u64(&mut bytes))
}

fn step_ok(step: i128, total: i128) -> bool {
    step * MIN_STEP_DENOMINATOR >= total * MIN_STEP_NUMERATOR
}

fn evaluate_segment(key: &SeriesKey, st: &SeriesState) -> Option<GrowthFinding> {
    if st.readings.len() < INTERVALS * MIN_READINGS_PER_INTERVAL {
        return None;
    }
    let start = st.readings.front()?.0;
    let end = st.readings.back()?.0;
    let duration = end - start;
    if !duration.is_finite() || duration < MIN_SEGMENT_SECONDS {
        return None;
    }

    let width = duration / INTERVALS as f64;
    let mut groups: [Vec<(f64, u64)>; INTERVALS] = [Vec::new(), Vec::new(), Vec::new()];
    for &(taken, bytes) in &st.readings {
        let offset = taken - start;
        if offset < width {
            groups[0].push((taken, bytes));
        } else if offset < width * 2.0 {
            groups[1].push((taken, bytes));
        } else {
            groups[2].push((taken, bytes));
        }
    }

    if groups.iter().any(|g| g.len() < MIN_READINGS_PER_INTERVAL) {
        return None;
    }

    let (early_at, early_bytes) = median_pair(&groups[0]);
    let (_middle_at, middle_bytes) = median_pair(&groups[1]);
    let (late_at, late_bytes) = median_pair(&groups[2]);

    let growth_bytes = late_bytes as i128 - early_bytes as i128;
    let step1 = middle_bytes as i128 - early_bytes as i128;
    let step2 = late_bytes as i128 - middle_bytes as i128;

    if growth_bytes < MIN_GROWTH_BYTES
        || !step_ok(step1, growth_bytes)
        || !step_ok(step2, growth_bytes)
    {
        return None;
    }

    let span = late_at - early_at;
    if !span.is_finite() || span <= 0.0 {
        return None;
    }
    let gib_per_hour = (growth_bytes as f64 / BYTES_PER_GIB) * (3600.0 / span);
    if !gib_per_hour.is_finite() {
        return None;
    }

    Some(GrowthFinding {
        key: key.clone(),
        label: st.label.clone(),
        started_at: st.started_at,
        start,
        end,
        samples: st.readings.len(),
        early_bytes,
        middle_bytes,
        late_bytes,
        early_at,
        late_at,
        growth_bytes,
        gib_per_hour,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const MIB: u64 = 1 << 20;

    fn proc_key(pid: u32) -> SeriesKey {
        SeriesKey::Process {
            host: "local".into(),
            pid,
        }
    }

    #[test]
    fn steady_monotonic_growth_triggers_with_accurate_gib_per_hour() {
        let mut det = VramGrowthDetector::new(120);
        let key = proc_key(4242);
        // 12 samples, 10s apart (total 110s >= 60s), growing 10 MiB every 10s = 1 MiB/s = 3.515625 GiB/hr
        let base_bytes = 512 * MIB;
        for i in 0..12 {
            let t = 1000.0 + (i as f64) * 10.0;
            let b = base_bytes + (i as u64) * 10 * MIB;
            det.push(key.clone(), t, Some(b), Some(500.0), "llama-server");
        }
        let f = det.check(&key).expect("expected steady monotonic growth finding");
        assert_eq!(f.label, "llama-server");
        assert_eq!(f.samples, 12);
        assert!(f.growth_bytes >= MIN_GROWTH_BYTES);
        // Exact slope is 1 MiB/s = 3600 MiB/hr = 3600 / 1024 GiB/hr = 3.515625
        let expected_gib_hr = 3600.0 / 1024.0;
        assert!(
            (f.gib_per_hour - expected_gib_hr).abs() < 1e-6,
            "got {}, expected {}",
            f.gib_per_hour,
            expected_gib_hr
        );
    }

    #[test]
    fn none_gap_breaks_interval_without_bridging() {
        let mut det = VramGrowthDetector::new(120);
        let key = SeriesKey::Device("card0".into());
        let base_bytes = 1024 * MIB;
        // First 6 samples grow steadily
        for i in 0..6 {
            det.push(
                key.clone(),
                100.0 + (i as f64) * 10.0,
                Some(base_bytes + (i as u64) * 10 * MIB),
                None,
                "amdgpu",
            );
        }
        // Gap resets the active segment
        det.push(key.clone(), 160.0, None, None, "amdgpu");
        assert_eq!(det.series_len(&key), 0);

        // Next 6 samples only span 50s (< 60s minimum)
        for i in 0..6 {
            det.push(
                key.clone(),
                170.0 + (i as f64) * 10.0,
                Some(base_bytes + ((i + 7) as u64) * 10 * MIB),
                None,
                "amdgpu",
            );
        }
        assert_eq!(det.series_len(&key), 6);
        assert!(det.check(&key).is_none(), "must not bridge across None gap");
    }

    #[test]
    fn pid_reuse_resets_series() {
        let mut det = VramGrowthDetector::new(120);
        let key = proc_key(999);
        for i in 0..6 {
            det.push(
                key.clone(),
                1000.0 + (i as f64) * 10.0,
                Some(100 * MIB + (i as u64) * 10 * MIB),
                Some(100.0),
                "old-proc",
            );
        }
        assert_eq!(det.series_len(&key), 6);
        // Same PID, different start_time (> SAME_PROCESS_SECS) -> reset
        det.push(key.clone(), 1060.0, Some(200 * MIB), Some(105.0), "new-proc");
        assert_eq!(det.series_len(&key), 1);
        assert!(det.check(&key).is_none());
    }

    #[test]
    fn flat_noisy_and_decreasing_series_stay_silent() {
        // Flat
        let mut flat = VramGrowthDetector::new(60);
        let k = SeriesKey::Device("flat".into());
        for i in 0..12 {
            flat.push(k.clone(), (i as f64) * 10.0, Some(500 * MIB), None, "flat");
        }
        assert!(flat.check(&k).is_none());

        // Single spike at end (step1 = 0, fails 20% step guard)
        let mut spike = VramGrowthDetector::new(60);
        let ks = SeriesKey::Device("spike".into());
        for i in 0..12 {
            let b = if i >= 9 { 600 * MIB } else { 500 * MIB };
            spike.push(ks.clone(), (i as f64) * 10.0, Some(b), None, "spike");
        }
        assert!(spike.check(&ks).is_none(), "single spike must stay silent");

        // Decreasing
        let mut dec = VramGrowthDetector::new(60);
        let kd = SeriesKey::Device("dec".into());
        for i in 0..12 {
            dec.push(
                kd.clone(),
                (i as f64) * 10.0,
                Some(1000 * MIB - (i as u64) * 10 * MIB),
                None,
                "dec",
            );
        }
        assert!(dec.check(&kd).is_none());
    }

    #[test]
    fn ring_buffer_stays_strictly_bounded() {
        let cap = 15;
        let mut det = VramGrowthDetector::new(cap);
        let key = SeriesKey::Device("card1".into());
        for i in 0..50 {
            det.push(
                key.clone(),
                (i as f64) * 10.0,
                Some(100 * MIB + (i as u64) * MIB),
                None,
                "card1",
            );
            assert!(det.series_len(&key) <= cap);
        }
        assert_eq!(det.series_len(&key), cap);
    }
}
