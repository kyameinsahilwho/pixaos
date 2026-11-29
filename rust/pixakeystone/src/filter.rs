//! Window statistics and the IDLE/MOVING state machine.
//! Review #5: stability is judged against the measured per-sample noise sigma
//! (std < max(min_std, 3 sigma); window means compared with their standard error).
//! Review #6: startup check against the applied attitude and a slow-drift trigger.

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Sample {
    /// pitch, degrees (+ nose up)
    pub theta: f64,
    /// roll, degrees (+ right side down)
    pub phi: f64,
}

impl Sample {
    pub fn new(theta: f64, phi: f64) -> Sample {
        Sample { theta, phi }
    }
    pub fn diff(&self, o: &Sample) -> f64 {
        (self.theta - o.theta).abs().max((self.phi - o.phi).abs())
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Stats {
    pub n: usize,
    pub mean: Sample,
    pub std: Sample,
}

impl Stats {
    /// Standard error of the mean for a per-sample noise sigma.
    pub fn se(&self, sigma: f64) -> f64 {
        sigma / (self.n.max(1) as f64).sqrt()
    }
    /// Standard error from the window's own spread (worst axis).
    pub fn se_own(&self) -> f64 {
        self.std.theta.max(self.std.phi) / (self.n.max(1) as f64).sqrt()
    }
}

pub fn stats(s: &[Sample]) -> Stats {
    let n = s.len();
    if n == 0 {
        return Stats { n, mean: Sample::default(), std: Sample::default() };
    }
    let mt = s.iter().map(|x| x.theta).sum::<f64>() / n as f64;
    let mp = s.iter().map(|x| x.phi).sum::<f64>() / n as f64;
    let (vt, vp) = if n > 1 {
        (
            s.iter().map(|x| (x.theta - mt).powi(2)).sum::<f64>() / (n - 1) as f64,
            s.iter().map(|x| (x.phi - mp).powi(2)).sum::<f64>() / (n - 1) as f64,
        )
    } else {
        (0.0, 0.0)
    };
    Stats { n, mean: Sample::new(mt, mp), std: Sample::new(vt.sqrt(), vp.sqrt()) }
}

/// Per-axis median and the larger of the two spreads (max - min).
pub fn median(s: &[Sample]) -> Option<(Sample, f64)> {
    if s.is_empty() {
        return None;
    }
    let med = |mut v: Vec<f64>| {
        v.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
        let n = v.len();
        let m = if n % 2 == 1 { v[n / 2] } else { (v[n / 2 - 1] + v[n / 2]) / 2.0 };
        (m, v[n - 1] - v[0])
    };
    let (mt, st) = med(s.iter().map(|x| x.theta).collect());
    let (mp, sp) = med(s.iter().map(|x| x.phi).collect());
    Some((Sample::new(mt, mp), st.max(sp)))
}

#[derive(Clone, Copy, Debug)]
pub struct Params {
    /// per-sample noise (deg) measured by `probe`
    pub sigma: f64,
    pub min_std: f64,
    pub min_mean_move: f64,
    pub window: usize,
    pub idle_ms: u64,
    pub moving_ms: u64,
    pub move_threshold: f64,
    pub startup_threshold: f64,
    pub drift_threshold: f64,
    pub drift_hold_s: f64,
    pub hysteresis: f64,
    pub settle_timeout_s: f64,
    pub median_window_s: f64,
    pub median_spread_max: f64,
}

impl Default for Params {
    fn default() -> Params {
        Params {
            sigma: 0.1,
            min_std: 0.08,
            min_mean_move: 0.15,
            window: 8,
            idle_ms: 5000,
            moving_ms: 200,
            move_threshold: 0.6,
            startup_threshold: 0.5,
            drift_threshold: 0.8,
            drift_hold_s: 60.0,
            hysteresis: 0.25,
            settle_timeout_s: 20.0,
            median_window_s: 3.0,
            median_spread_max: 0.5,
        }
    }
}

impl Params {
    pub fn std_limit(&self) -> f64 {
        self.min_std.max(3.0 * self.sigma)
    }
    pub fn mean_move_limit(&self, n: usize) -> f64 {
        self.min_mean_move.max(3.0 * self.sigma / (n.max(1) as f64).sqrt())
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Mode {
    Idle,
    Moving,
}

#[derive(Debug)]
pub struct Tracker {
    pub mode: Mode,
    pub p: Params,
    pub applied: Option<Sample>,
    pub reason: &'static str,
    last_idle: Option<Sample>,
    drift_since: Option<f64>,
    win: Vec<Sample>,
    prev_mean: Option<Sample>,
    moving_since: f64,
    hist: Vec<(f64, Sample)>,
}

impl Tracker {
    pub fn new(p: Params, applied: Option<Sample>) -> Tracker {
        Tracker {
            mode: Mode::Idle,
            p,
            applied,
            reason: "",
            last_idle: None,
            drift_since: None,
            win: Vec::new(),
            prev_mean: None,
            moving_since: 0.0,
            hist: Vec::new(),
        }
    }

    /// Poll interval for the current mode (5 Hz moving, 0.2 Hz idle by default).
    pub fn interval_ms(&self) -> u64 {
        match self.mode {
            Mode::Idle => self.p.idle_ms,
            Mode::Moving => self.p.moving_ms,
        }
    }

    pub fn force_moving(&mut self, now: f64, reason: &'static str) {
        self.mode = Mode::Moving;
        self.reason = reason;
        self.moving_since = now;
        self.win.clear();
        self.prev_mean = None;
        self.hist.clear();
        self.drift_since = None;
    }

    fn to_idle(&mut self, m: Sample) {
        self.mode = Mode::Idle;
        self.last_idle = Some(m);
        self.drift_since = None;
        self.win.clear();
        self.prev_mean = None;
        self.hist.clear();
    }

    fn want(&self, m: Sample) -> bool {
        self.applied.map_or(true, |a| m.diff(&a) > self.p.hysteresis)
    }

    /// Record that `m` is now on the wall.
    pub fn set_applied(&mut self, m: Sample) {
        self.applied = Some(m);
        self.drift_since = None;
    }

    /// Feed one measurement (in IDLE: a short burst mean; in MOVING: one sample).
    /// Returns Some(mean) when a new attitude should be applied.
    pub fn feed(&mut self, now: f64, s: Sample) -> Option<Sample> {
        match self.mode {
            Mode::Idle => {
                let prev = match self.last_idle {
                    None => {
                        // startup check (review #6): a move made while powered off.
                        self.last_idle = Some(s);
                        if self.applied.map_or(true, |a| s.diff(&a) > self.p.startup_threshold) {
                            self.force_moving(now, "startup");
                        }
                        return None;
                    }
                    Some(p) => p,
                };
                if s.diff(&prev) > self.p.move_threshold {
                    self.last_idle = Some(s);
                    self.force_moving(now, "move");
                    return None;
                }
                self.last_idle = Some(s);
                if let Some(a) = self.applied {
                    if s.diff(&a) > self.p.drift_threshold {
                        match self.drift_since {
                            None => self.drift_since = Some(now),
                            Some(t0) if now - t0 >= self.p.drift_hold_s => {
                                self.force_moving(now, "slow-drift");
                            }
                            _ => {}
                        }
                    } else {
                        self.drift_since = None;
                    }
                }
                None
            }
            Mode::Moving => {
                self.hist.push((now, s));
                let cut = now - self.p.median_window_s;
                self.hist.retain(|(t, _)| *t >= cut);
                self.win.push(s);
                if now - self.moving_since > self.p.settle_timeout_s {
                    // vibration: never settled. Use the recent median if it is tight enough.
                    let recent: Vec<Sample> = self.hist.iter().map(|(_, x)| *x).collect();
                    let (med, spread) = median(&recent).unwrap_or((s, f64::INFINITY));
                    let ok = spread < self.p.median_spread_max;
                    self.to_idle(med);
                    if ok && self.want(med) {
                        self.reason = "timeout-median";
                        return Some(med);
                    }
                    return None;
                }
                if self.win.len() >= self.p.window {
                    let st = stats(&self.win);
                    self.win.clear();
                    let lim = self.p.std_limit();
                    let ok_std = st.std.theta < lim && st.std.phi < lim;
                    let ok_mean =
                        self.prev_mean.map_or(false, |pm| st.mean.diff(&pm) < self.p.mean_move_limit(st.n));
                    self.prev_mean = Some(st.mean);
                    if ok_std && ok_mean {
                        self.to_idle(st.mean);
                        if self.want(st.mean) {
                            return Some(st.mean);
                        }
                    }
                }
                None
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// deterministic pseudo-noise in [-a, a]
    struct Lcg(u64);
    impl Lcg {
        fn next(&mut self, a: f64) -> f64 {
            self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            ((self.0 >> 33) as f64 / (1u64 << 31) as f64 * 2.0 - 1.0) * a
        }
    }

    fn run(tr: &mut Tracker, t: &mut f64, truth: Sample, secs: f64, noise: f64, rng: &mut Lcg) -> Option<Sample> {
        let end = *t + secs;
        let mut out = None;
        while *t < end {
            let s = Sample::new(truth.theta + rng.next(noise), truth.phi + rng.next(noise));
            if let Some(m) = tr.feed(*t, s) {
                tr.set_applied(m);
                out = Some(m);
            }
            *t += tr.interval_ms() as f64 / 1000.0;
        }
        out
    }

    #[test]
    fn stats_and_median() {
        let s = [Sample::new(1.0, 2.0), Sample::new(3.0, 2.0)];
        let st = stats(&s);
        assert_eq!(st.mean, Sample::new(2.0, 2.0));
        assert!((st.std.theta - 2f64.sqrt()).abs() < 1e-12);
        let (m, sp) = median(&[Sample::new(1.0, 0.0), Sample::new(5.0, 0.1), Sample::new(2.0, 0.0)]).unwrap();
        assert_eq!(m, Sample::new(2.0, 0.0));
        assert_eq!(sp, 4.0);
    }

    #[test]
    fn noisy_sensor_still_settles() {
        // LP1 noise ~0.25 deg/sample: per-sample 0.08 deg limits would never settle (review #5)
        let mut p = Params::default();
        p.sigma = 0.25;
        let mut tr = Tracker::new(p, None);
        let mut rng = Lcg(1);
        let mut t = 0.0;
        let got = run(&mut tr, &mut t, Sample::new(5.0, -1.0), 15.0, 0.4, &mut rng);
        let m = got.expect("must settle");
        assert!(m.diff(&Sample::new(5.0, -1.0)) < 0.3, "{m:?}");
        assert_eq!(tr.mode, Mode::Idle);
    }

    #[test]
    fn startup_move_while_off_is_caught() {
        let mut tr = Tracker::new(Params::default(), Some(Sample::new(0.0, 0.0)));
        let mut rng = Lcg(2);
        let mut t = 0.0;
        // first idle burst shows 3 deg: go straight to moving and apply
        let got = run(&mut tr, &mut t, Sample::new(3.0, 0.0), 10.0, 0.05, &mut rng);
        assert!(got.is_some());
        assert_eq!(tr.reason, "startup");
    }

    #[test]
    fn small_startup_difference_does_not_apply() {
        let mut tr = Tracker::new(Params::default(), Some(Sample::new(0.0, 0.0)));
        let mut rng = Lcg(3);
        let mut t = 0.0;
        assert!(run(&mut tr, &mut t, Sample::new(0.3, 0.0), 30.0, 0.02, &mut rng).is_none());
        assert_eq!(tr.mode, Mode::Idle);
    }

    #[test]
    fn slow_drift_triggers_after_hold() {
        let mut tr = Tracker::new(Params::default(), Some(Sample::new(0.0, 0.0)));
        let mut rng = Lcg(4);
        let mut t = 0.0;
        assert!(run(&mut tr, &mut t, Sample::new(0.0, 0.0), 20.0, 0.02, &mut rng).is_none());
        // slow screw-foot adjustment: 0.1 deg per idle tick, never > move threshold per tick
        let mut truth = 0.0;
        let mut applied = None;
        for _ in 0..12 {
            truth += 0.1;
            if let Some(m) = run(&mut tr, &mut t, Sample::new(truth, 0.0), 5.0, 0.02, &mut rng) {
                applied = Some(m);
            }
        }
        assert!(applied.is_none(), "must not trigger by fast-move rule");
        // now stays at 1.2 deg: after 60 s above 0.8 it must re-apply
        let got = run(&mut tr, &mut t, Sample::new(truth, 0.0), 90.0, 0.02, &mut rng);
        assert!(got.is_some());
        assert!(tr.applied.unwrap().diff(&Sample::new(truth, 0.0)) < 0.1);
    }

    #[test]
    fn hysteresis_blocks_tiny_changes() {
        let mut tr = Tracker::new(Params::default(), Some(Sample::new(0.0, 0.0)));
        tr.feed(0.0, Sample::new(0.0, 0.0));
        tr.force_moving(0.0, "test");
        let mut rng = Lcg(5);
        let mut t = 0.0;
        assert!(run(&mut tr, &mut t, Sample::new(0.1, 0.1), 10.0, 0.02, &mut rng).is_none());
        assert_eq!(tr.mode, Mode::Idle);
    }

    #[test]
    fn vibration_falls_back_to_median_or_gives_up() {
        let mut p = Params::default();
        p.sigma = 0.02;
        let mut tr = Tracker::new(p, Some(Sample::new(0.0, 0.0)));
        tr.feed(0.0, Sample::new(0.0, 0.0));
        tr.force_moving(0.0, "test");
        let mut rng = Lcg(6);
        let mut t = 0.0;
        // +-1 deg vibration: never stable, spread > 0.5 -> give up without applying
        assert!(run(&mut tr, &mut t, Sample::new(2.0, 0.0), 25.0, 1.0, &mut rng).is_none());
        assert_eq!(tr.mode, Mode::Idle);
    }
}
