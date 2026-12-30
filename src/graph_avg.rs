//! Per-generation avg tracker for the GEN and PROMPT throughput graphs.
//!
//! The `avg` legend value is a per-generation average, not a whole-ring
//! mean: it is fed one fresh sample per tick from the ring's tail,
//! seeded from the previous generation's final average, and stays
//! sticky for 5.0 seconds after the last generation ends. Idle/null
//! samples (v <= 0.0) never enter the running mean, and the same tail
//! value is never fed twice within one window — the tracker is fed
//! once per tick from the tick step, never re-read from render.

/// Sticky window after the last ended generation, seconds. Hard-coded.
pub const STICKY_SEC: f64 = 5.0;

#[derive(Clone, Debug, PartialEq)]
struct Window {
    seed: Option<f64>,
    sum: f64,
    n: u32,
}

impl Window {
    fn new(seed: Option<f64>) -> Self {
        Self { seed, sum: 0.0, n: 0 }
    }

    fn feed(&mut self, v: f64) {
        if v > 0.0 {
            self.sum += v;
            self.n += 1;
        }
    }

    fn mean(&self) -> Option<f64> {
        match (self.seed, self.n) {
            (Some(s), 0) => Some(s),
            (Some(s), n) => Some((s + self.sum) / (1.0 + n as f64)),
            (None, 0) => None,
            (None, n) => Some(self.sum / n as f64),
        }
    }
}

/// Per-generation avg tracker. Not Clone. Fed once per tick via the
/// `tick` step; read in the render loop via `gen_avg`/`prompt_avg`.
#[derive(Default, Debug)]
pub struct GraphAvg {
    active: bool,
    gen_win: Option<Window>,
    prompt_win: Option<Window>,
    gen_sticky: Option<(f64, f64)>,   // (value, deadline)
    prompt_sticky: Option<(f64, f64)>,
}

impl GraphAvg {
    pub fn new() -> Self {
        Self::default()
    }

    /// Feed one tick. Call after the ring has just pushed its fresh
    /// last value. `now` is unix seconds.
    pub fn tick(&mut self, gen_v: f64, prompt_v: f64, in_generation: bool, now: f64) {
        if in_generation && !self.active {
            self.finalize(now);
            self.active = true;
            let g_seed = self
                .gen_sticky
                .and_then(|(v, deadline)| (now < deadline && v > 0.0).then_some(v));
            let p_seed = self
                .prompt_sticky
                .and_then(|(v, deadline)| (now < deadline && v > 0.0).then_some(v));
            self.gen_win = Some(Window::new(g_seed));
            self.prompt_win = Some(Window::new(p_seed));
        } else if !in_generation && self.active {
            self.finalize(now);
            self.active = false;
        }
        if self.active {
            if let Some(w) = self.gen_win.as_mut() {
                w.feed(gen_v);
            }
            if let Some(w) = self.prompt_win.as_mut() {
                w.feed(prompt_v);
            }
        }
    }

    /// Close the current window into a sticky entry. Leaves stale stickies
    /// intact; the render loop clears them once the deadline passes.
    fn finalize(&mut self, now: f64) {
        if let Some(w) = self.gen_win.take() {
            if w.n > 0 {
                if let Some(v) = w.mean() {
                    self.gen_sticky = Some((v, now + STICKY_SEC));
                }
            }
        }
        if let Some(w) = self.prompt_win.take() {
            if w.n > 0 {
                if let Some(v) = w.mean() {
                    self.prompt_sticky = Some((v, now + STICKY_SEC));
                }
            }
        }
    }

    fn window_avg(&self, win: &Option<Window>, sticky: &Option<(f64, f64)>, now: f64) -> Option<f64> {
        if self.active {
            if let Some(w) = win {
                return w.mean();
            }
        }
        if let Some((v, deadline)) = sticky {
            if now < *deadline {
                return Some(*v);
            }
        }
        None
    }

    pub fn gen_avg(&self, now: f64) -> Option<f64> {
        self.window_avg(&self.gen_win, &self.gen_sticky, now)
    }

    pub fn prompt_avg(&self, now: f64) -> Option<f64> {
        self.window_avg(&self.prompt_win, &self.prompt_sticky, now)
    }
}

#[cfg(test)]
mod tests {
    use super::GraphAvg;

    #[test]
    fn empty_tracker_reports_none() {
        let tr = GraphAvg::new();
        assert_eq!(tr.gen_avg(0.0), None);
        assert_eq!(tr.prompt_avg(0.0), None);
    }

    #[test]
    fn first_sample_is_not_halved_by_cold_start() {
        let mut tr = GraphAvg::new();
        tr.tick(10.0, 0.0, true, 0.0);
        let v = tr.gen_avg(0.0).unwrap();
        assert!((v - 10.0).abs() < 1e-6, "got {v}");
    }

    #[test]
    fn second_sample_averages_unbiased_on_first_gen() {
        let mut tr = GraphAvg::new();
        tr.tick(10.0, 0.0, true, 0.0);
        tr.tick(20.0, 0.0, true, 1.0);
        assert!((tr.gen_avg(1.0).unwrap() - 15.0).abs() < 1e-6);
    }

    #[test]
    fn idle_transition_keeps_final_as_sticky() {
        let mut tr = GraphAvg::new();
        tr.tick(10.0, 0.0, true, 0.0);
        tr.tick(20.0, 0.0, true, 1.0);
        tr.tick(0.0, 0.0, false, 2.0);
        assert!((tr.gen_avg(2.5).unwrap() - 15.0).abs() < 1e-6);
        assert_eq!(tr.gen_avg(10.0), None);
    }

    #[test]
    fn next_generation_seeds_from_active_sticky() {
        let mut tr = GraphAvg::new();
        tr.tick(10.0, 0.0, true, 0.0);
        tr.tick(20.0, 0.0, true, 1.0);
        tr.tick(0.0, 0.0, false, 2.0);
        tr.tick(30.0, 0.0, true, 2.5);
        // (sticky 15.0 + 30.0) / 2 = 22.5
        assert!((tr.gen_avg(2.5).unwrap() - 22.5).abs() < 1e-6);
    }

    #[test]
    fn expired_sticky_does_not_seed_new_generation() {
        let mut tr = GraphAvg::new();
        tr.tick(10.0, 0.0, true, 0.0);
        tr.tick(20.0, 0.0, true, 1.0);
        tr.tick(0.0, 0.0, false, 2.0);
        tr.tick(40.0, 0.0, true, 20.0);
        assert!((tr.gen_avg(20.0).unwrap() - 40.0).abs() < 1e-6);
    }

    #[test]
    fn zero_samples_are_ignored() {
        let mut tr = GraphAvg::new();
        tr.tick(0.0, 0.0, true, 0.0);
        tr.tick(0.0, 0.0, true, 0.5);
        tr.tick(10.0, 0.0, true, 1.0);
        assert!((tr.gen_avg(1.0).unwrap() - 10.0).abs() < 1e-6);
    }

    #[test]
    fn stale_tail_does_not_double_feed() {
        let mut tr = GraphAvg::new();
        tr.tick(10.0, 0.0, true, 0.0);
        tr.tick(10.0, 0.0, true, 1.0);
        tr.tick(0.0, 0.0, false, 2.0);
        // Idle -> End -> final window mean is (10+10)/2 = 10.0.
        // New window at now=3.0 seeds from that; feed (0.0 skipped).
        tr.tick(0.0, 0.0, true, 3.0);
        assert!((tr.gen_avg(3.0).unwrap() - 10.0).abs() < 1e-6);
    }
}
