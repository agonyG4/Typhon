//! Per-output fullscreen VRR safety guard. Presentation timestamps are
//! evidence of primary cadence, not measurements of the panel or driver LFC.
const LOW_WINDOW_NS: u64 = 500_000_000;
const RECOVERY_WINDOW_NS: u64 = 2_000_000_000;
const MAX_GAP_NS: u64 = 250_000_000;
const MAX_BACKOFF_NS: u64 = 60_000_000_000;
const HEALTHY_RESET_NS: u64 = 30_000_000_000;
const TIMESTAMP_MARGIN_NS: u64 = 200_000;
const MIN_CROSSINGS: u64 = 4;
const MIN_BOUNDARY_SAMPLES: u64 = 2;
// Conservative policy: do not qualify near-idle or strongly irregular
// content as a stable LFC candidate. These are policy bounds, not panel limits.
const STABLE_LOW_MAX_PERIOD_NS: u64 = 100_000_000;

// Identify the DRM device that owns the CRTC, not the rendering GPU.
pub(super) fn enabled_for_drm(file: &std::fs::File) -> bool {
    use std::os::unix::fs::MetadataExt;
    let vendor = file.metadata().ok().and_then(|meta| {
        let dev = meta.rdev();
        std::fs::read_to_string(format!(
            "/sys/dev/char/{}:{}/device/vendor",
            libc::major(dev),
            libc::minor(dev)
        ))
        .ok()
    });
    enabled_for_vendor(vendor.as_deref())
}

fn enabled_for_vendor(vendor: Option<&str>) -> bool {
    match std::env::var("OBLIVION_ONE_VRR_FULLSCREEN_ANTIFLICKER")
        .ok()
        .as_deref()
        .map(str::trim)
    {
        Some("off" | "0" | "false") => false,
        Some("on" | "1" | "true") => true,
        _ => vendor.is_some_and(|vendor| vendor.trim().eq_ignore_ascii_case("0x10de")),
    }
}

// Resolve once at startup; only explicit false disables the default.
pub(super) fn stable_low_policy(value: Option<&std::ffi::OsStr>) -> bool {
    !matches!(value.and_then(std::ffi::OsStr::to_str).map(str::trim),
        Some("0" | "off" | "false"))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Reason {
    SustainedBelowFloor,
    RepeatedFloorCrossings,
}

impl Reason {
    fn as_str(self) -> &'static str {
        match self {
            Self::SustainedBelowFloor => "sustained_below_floor",
            Self::RepeatedFloorCrossings => "repeated_floor_crossings",
        }
    }
}

#[derive(Debug, Clone, Copy, Default)]
struct Window {
    duration_ns: u64,
    count: u64,
    below_count: u64,
    above_count: u64,
    crossings: u64,
    side: i8,
    slow_count: u64,
    slow_run_ns: u64,
    max_slow_run_ns: u64,
    min_interval_ns: u64,
    max_interval_ns: u64,
}

impl Window {
    fn push(&mut self, interval_ns: u64, side: i8, slow: bool) {
        if self.count == 0 {
            self.min_interval_ns = interval_ns;
        } else {
            self.min_interval_ns = self.min_interval_ns.min(interval_ns);
        }
        self.max_interval_ns = self.max_interval_ns.max(interval_ns);
        self.duration_ns += interval_ns;
        self.count += 1;
        self.below_count += u64::from(side > 0);
        self.above_count += u64::from(side < 0);
        if side != 0 {
            if self.side != 0 && self.side != side {
                self.crossings += 1;
            }
            self.side = side;
        }
        self.slow_count += u64::from(slow);
        self.slow_run_ns = if slow {
            self.slow_run_ns + interval_ns
        } else {
            0
        };
        self.max_slow_run_ns = self.max_slow_run_ns.max(self.slow_run_ns);
    }

    fn stable_low(&self, shortest: u64, floor: u64, margin: u64) -> bool {
        // Require a feasible common integer repeat factor throughout the
        // observed window. This is only a range check, not LFC proof.
        if shortest == 0 || floor <= shortest {
            return false;
        }
        let minimum_repeat = self.max_interval_ns.div_ceil(floor);
        let maximum_repeat = self.min_interval_ns / shortest;
        self.count >= 4
            && minimum_repeat <= maximum_repeat
            && self.min_interval_ns > floor.saturating_add(margin)
            && self.max_interval_ns <= STABLE_LOW_MAX_PERIOD_NS
            && self.max_interval_ns <= self.min_interval_ns.saturating_add(self.min_interval_ns / 4)
    }
}

#[derive(Debug, Clone)]
pub(super) struct FullscreenGuard {
    enabled: bool,
    allow_stable_low: bool,
    reason: Option<Reason>,
    last: Option<(u64, bool)>,
    window: Window,
    cooldown_until_ns: u64,
    cooldown_ns: u64,
    reopened_at_ns: Option<u64>,
    estimated_millihz: Option<u64>,
    pub(super) entries: u64,
    pub(super) recoveries: u64,
}

impl FullscreenGuard {
    pub(super) fn new(enabled: bool) -> Self {
        Self {
            enabled,
            allow_stable_low: false,
            reason: None,
            last: None,
            window: Window::default(),
            cooldown_until_ns: 0,
            cooldown_ns: RECOVERY_WINDOW_NS,
            reopened_at_ns: None,
            estimated_millihz: None,
            entries: 0,
            recoveries: 0,
        }
    }

    pub(super) fn allow_stable_low(&mut self, enabled: bool) {
        self.allow_stable_low = enabled;
    }

    pub(super) fn stable_low_enabled(&self) -> bool {
        self.allow_stable_low
    }

    pub(super) fn enabled(&self) -> bool {
        self.enabled
    }
    pub(super) fn blocked(&self) -> bool {
        self.reason.is_some()
    }
    pub(super) fn reason(&self) -> &'static str {
        self.reason.map_or("none", Reason::as_str)
    }
    pub(super) fn estimated_millihz(&self) -> Option<u64> {
        self.estimated_millihz
    }
    pub(super) fn cooldown_until_ns(&self) -> u64 {
        self.cooldown_until_ns
    }

    // Owner/output/policy lifetimes must never share cadence evidence.
    // Keep counters for the lifetime of the output.
    pub(super) fn reset_context(&mut self) {
        let (entries, recoveries) = (self.entries, self.recoveries);
        let allow_stable_low = self.allow_stable_low;
        *self = Self::new(self.enabled);
        self.allow_stable_low = allow_stable_low;
        self.entries = entries;
        self.recoveries = recoveries;
    }

    pub(super) fn break_training(&mut self) {
        self.last = None;
        self.window = Window::default();
        self.estimated_millihz = None;
    }

    fn close(&mut self, now: u64, reason: Reason) {
        if self
            .reopened_at_ns
            .is_some_and(|at| now.saturating_sub(at) < HEALTHY_RESET_NS)
        {
            self.cooldown_ns = self.cooldown_ns.saturating_mul(2).min(MAX_BACKOFF_NS);
        } else {
            self.cooldown_ns = RECOVERY_WINDOW_NS;
        }
        self.reason = Some(reason);
        self.cooldown_until_ns = now.saturating_add(self.cooldown_ns);
        self.reopened_at_ns = None;
        self.entries += 1;
        let estimate = self.estimated_millihz;
        self.break_training();
        self.estimated_millihz = estimate;
    }

    // Caller supplies only confirmed, bounded, owner-qualified primary flips.
    // A fixed-refresh recovery is trained separately, never on the switch itself.
    pub(super) fn observe(
        &mut self,
        now: u64,
        adaptive: bool,
        shortest: u64,
        floor: u64,
        recurrent_crossings: bool,
    ) {
        if !self.enabled || shortest == 0 || shortest >= floor {
            self.break_training();
            return;
        }
        let previous = self.last.replace((now, adaptive));
        let Some((previous_ns, previous_adaptive)) = previous else {
            return;
        };
        let Some(interval) = now.checked_sub(previous_ns) else {
            self.break_training();
            return;
        };
        if previous_adaptive != adaptive || interval == 0 || interval > MAX_GAP_NS {
            self.window = Window::default();
            return;
        }
        if !self.blocked() {
            if !adaptive {
                self.window = Window::default();
                return;
            }
            if recurrent_crossings {
                self.close(now, Reason::RepeatedFloorCrossings);
                return;
            }
            let side = if interval > floor.saturating_add(TIMESTAMP_MARGIN_NS) {
                1
            } else if interval.saturating_add(TIMESTAMP_MARGIN_NS) < floor {
                -1
            } else {
                0
            };
            self.window.push(interval, side, false);
            // Do not discard a slow but continuous window before it has
            // enough independent intervals to make a sustained-low verdict.
            if self.window.duration_ns >= LOW_WINDOW_NS && self.window.count >= 4 {
                let w = std::mem::take(&mut self.window);
                self.estimated_millihz = Some(w.count * 1_000_000_000_000 / w.duration_ns);
                // A fast/slow alternating cadence can have a mean above the
                // floor and still cause repeated LFC transitions.
                if w.crossings >= MIN_CROSSINGS
                    && w.below_count >= MIN_BOUNDARY_SAMPLES
                    && w.above_count >= MIN_BOUNDARY_SAMPLES
                    && w.below_count * 5 >= w.count
                    && w.above_count * 5 >= w.count
                {
                    self.close(now, Reason::RepeatedFloorCrossings);
                } else if w.count >= 4
                    && w.below_count * 3 >= w.count * 2
                    && w.duration_ns > w.count * floor.saturating_add(TIMESTAMP_MARGIN_NS)
                    && !(self.allow_stable_low && w.stable_low(shortest, floor, TIMESTAMP_MARGIN_NS))
                {
                    self.close(now, Reason::SustainedBelowFloor);
                }
            }
        } else {
            if adaptive || now < self.cooldown_until_ns {
                self.window = Window::default();
                return;
            }
            // 25% above the EDID floor; narrow ranges use the midpoint
            // instead of demanding an impossible recovery FPS. Allow fixed
            // vblank quantization, but reject slow/idle gaps.
            let recovery_period = (floor * 4 / 5).max(shortest + (floor - shortest) / 2);
            // Tolerate fixed-refresh quantization and isolated stalls.
            // Require 90% of intervals in the healthy band, a healthy
            // aggregate rate, and no continuous slow burst over 150 ms.
            let slow = interval > floor.saturating_add(floor / 10);
            self.window.push(interval, 0, slow);
            if self.window.duration_ns >= RECOVERY_WINDOW_NS {
                let w = std::mem::take(&mut self.window);
                self.estimated_millihz = Some(w.count * 1_000_000_000_000 / w.duration_ns);
                let healthy_above_floor = w.count >= 4
                    && w.slow_count * 10 <= w.count
                    && w.max_slow_run_ns <= 150_000_000
                    && w.duration_ns <= w.count * (recovery_period + recovery_period / 100);
                // Fixed-refresh quantization can obscure the floor crossing.
                // Require a stable window safely below the floor for a retry.
                let stable_below_floor = self.allow_stable_low
                    && w.stable_low(shortest, floor, floor / 10);
                if healthy_above_floor || stable_below_floor {
                    self.reason = None;
                    self.cooldown_until_ns = 0;
                    self.reopened_at_ns = Some(now);
                    self.recoveries += 1;
                    let estimate = self.estimated_millihz;
                    self.break_training();
                    self.estimated_millihz = estimate;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const MIN: u64 = 1_000_000_000 / 48;
    const MAX: u64 = 1_000_000_000 / 165;
    fn feed(g: &mut FullscreenGuard, now: &mut u64, adaptive: bool, interval: u64, count: usize) {
        for _ in 0..count {
            *now += interval;
            g.observe(*now, adaptive, MAX, MIN, false);
        }
    }
    #[test]
    fn stable_low_startup_default_and_opt_out() {
        assert!(stable_low_policy(None));
        for value in ["1", "on", "true", "", "unknown"] {
            assert!(stable_low_policy(Some(std::ffi::OsStr::new(value))));
        }
        for value in ["0", "off", "false", " off "] {
            assert!(!stable_low_policy(Some(std::ffi::OsStr::new(value))));
        }
    }

    #[test]
    fn stable_low_requires_a_feasible_repeat_factor_across_the_window() {
        let mut w = Window::default();
        for _ in 0..10 {
            w.push(10_000_000, 1, false);
        }
        // A 100 FPS client on a 120–144 Hz output cannot repeat at
        // an integer multiple inside its advertised range.
        assert!(!w.stable_low(1_000_000_000 / 144, 1_000_000_000 / 120, TIMESTAMP_MARGIN_NS));
        let mut w = Window::default();
        for i in 0..20 {
            w.push(if i % 2 == 0 { 38_000_000 } else { 42_000_000 }, 1, false);
        }
        assert!(w.stable_low(MAX, MIN, TIMESTAMP_MARGIN_NS));
        assert!(!w.stable_low(0, MIN, TIMESTAMP_MARGIN_NS));
    }

    #[test]
    fn stable_low_policy_preserves_vrr_at_game_rates() {
        for fps in [15, 20, 25, 30, 40, 45] {
            let mut g = FullscreenGuard::new(true);
            g.allow_stable_low(true);
            let mut now = 0;
            feed(&mut g, &mut now, true, 1_000_000_000 / fps, 300);
            assert!(!g.blocked(), "stable {fps} FPS");
            assert_eq!(g.entries, 0);
            g.reset_context();
            assert!(g.stable_low_enabled());
        }
    }

    #[test]
    fn stable_low_policy_preserves_crossing_and_irregular_guards() {
        let mut g = FullscreenGuard::new(true);
        g.allow_stable_low(true);
        let mut now = 0;
        for i in 0..80 {
            feed(&mut g, &mut now, true, 1_000_000_000 / if i % 2 == 0 {47} else {49}, 1);
        }
        assert_eq!(g.reason(), "repeated_floor_crossings");
        g.reset_context();
        for i in 0..80 {
            feed(&mut g, &mut now, true, if i % 2 == 0 { 30_000_000 } else { 55_000_000 }, 1);
        }
        assert_eq!(g.reason(), "sustained_below_floor");
        g.reset_context();
        feed(&mut g, &mut now, true, 200_000_000, 10);
        assert!(g.blocked(), "near-idle cadence must still be protected");
    }

    #[test]
    fn stable_low_policy_recovers_at_quantized_25fps_after_cooldown() {
        let mut g = FullscreenGuard::new(true);
        g.allow_stable_low(true);
        let mut now = 0;
        for i in 0..80 {
            feed(&mut g, &mut now, true, 1_000_000_000 / if i % 2 == 0 {47} else {49}, 1);
        }
        assert!(g.blocked());
        let cooldown = g.cooldown_until_ns();
        while now < cooldown {
            feed(&mut g, &mut now, false, MAX * 6, 1);
        }
        assert!(g.blocked());
        for i in 0..100 {
            feed(&mut g, &mut now, false, MAX * if i % 2 == 0 {6} else {7}, 1);
        }
        assert!(!g.blocked());
        assert_eq!(g.recoveries, 1);
        feed(&mut g, &mut now, true, 40_000_000, 100);
        assert!(!g.blocked());
    }

    #[test]
    fn near_floor_47_49_alternation_triggers() {
        let mut g = FullscreenGuard::new(true);
        let mut now = 0;
        for i in 0..80 {
            now += 1_000_000_000 / if i % 2 == 0 { 47 } else { 49 };
            g.observe(now, true, MAX, MIN, false);
        }
        assert!(g.blocked());
        assert_eq!(g.reason(), "repeated_floor_crossings");
    }

    #[test]
    fn stable_boundary_noise_does_not_trigger() {
        let mut g = FullscreenGuard::new(true);
        let mut now = 0;
        for i in 0..300 {
            now += if i % 2 == 0 {
                MIN - 50_000
            } else {
                MIN + 50_000
            };
            g.observe(now, true, MAX, MIN, false);
        }
        assert!(!g.blocked());
    }

    #[test]
    fn recovery_tolerates_rare_four_vblank_intervals() {
        let mut g = FullscreenGuard::new(true);
        let mut now = 0;
        feed(&mut g, &mut now, true, 24_000_000, 30);
        assert!(g.blocked());
        for i in 0..600 {
            let interval = if i % 20 == 0 { MAX * 4 } else { MAX * 2 };
            feed(&mut g, &mut now, false, interval, 1);
        }
        assert!(!g.blocked());
        assert_eq!(g.recoveries, 1);
    }

    #[test]
    fn recovery_rejects_repeated_slow_bursts() {
        let mut g = FullscreenGuard::new(true);
        let mut now = 0;
        feed(&mut g, &mut now, true, 24_000_000, 30);
        for _ in 0..50 {
            feed(&mut g, &mut now, false, MAX * 2, 10);
            feed(&mut g, &mut now, false, MAX * 4, 8);
        }
        assert!(g.blocked());
    }

    #[test]
    fn very_slow_continuous_cadence_accumulates_minimum_evidence() {
        for fps in [4, 5, 6] {
            let mut guard = FullscreenGuard::new(true);
            let mut now = 0;
            feed(&mut guard, &mut now, true, 1_000_000_000 / fps, 5);
            assert!(guard.blocked(), "continuous {fps} FPS must close the guard");
            assert_eq!(guard.reason(), "sustained_below_floor");
        }
    }

    #[test]
    fn stable_100fps_does_not_disable_vrr() {
        let mut g = FullscreenGuard::new(true);
        feed(&mut g, &mut 0, true, 10_000_000, 1000);
        assert!(!g.blocked());
    }
    #[test]
    fn sustained_42fps_closes_and_fixed_recovery_reopens() {
        let mut g = FullscreenGuard::new(true);
        let mut now = 0;
        feed(&mut g, &mut now, true, 23_809_524, 24);
        assert!(g.blocked());
        assert_eq!(g.reason(), "sustained_below_floor");
        feed(&mut g, &mut now, false, 24_242_424, 200);
        assert!(g.blocked());
        for _ in 0..100 {
            // Approximate a 60fps workload on a 165Hz fixed panel.
            feed(&mut g, &mut now, false, MAX * 3, 3);
            feed(&mut g, &mut now, false, MAX * 2, 1);
        }
        assert!(!g.blocked());
        assert_eq!((g.entries, g.recoveries), (1, 1));
        feed(&mut g, &mut now, true, 24_000_000, 25);
        assert!(g.blocked());
        assert_eq!(g.cooldown_ns, 4_000_000_000);
    }
    #[test]
    fn recurrent_crossings_close_without_waiting_for_low_window() {
        let mut g = FullscreenGuard::new(true);
        let mut now = 0;
        feed(&mut g, &mut now, true, 19_500_000, 3);
        g.observe(now + 22_200_000, true, MAX, MIN, true);
        assert_eq!(g.reason(), "repeated_floor_crossings");
        g.reset_context();
        assert!(!g.blocked());
        assert_eq!(g.entries, 1);
    }
    #[test]
    fn isolated_stall_and_unknown_evidence_do_not_close() {
        let mut g = FullscreenGuard::new(true);
        let mut now = 0;
        feed(&mut g, &mut now, true, 10_000_000, 20);
        feed(&mut g, &mut now, true, 300_000_000, 1);
        feed(&mut g, &mut now, true, 24_000_000, 10);
        g.break_training();
        feed(&mut g, &mut now, true, 24_000_000, 10);
        assert!(!g.blocked());
    }
    #[test]
    fn disabled_guard_and_invalid_range_remain_open() {
        let mut g = FullscreenGuard::new(false);
        feed(&mut g, &mut 0, true, 30_000_000, 100);
        assert!(!g.blocked());
        let mut g = FullscreenGuard::new(true);
        for i in 0..100 {
            g.observe(i * 30_000_000, true, MAX, 0, true);
        }
        assert!(!g.blocked());
    }
    #[test]
    fn narrow_range_can_recover_and_mode_edges_do_not_train() {
        let mut g = FullscreenGuard::new(true);
        let mut now = 0;
        let floor = 1_000_000_000 / 120;
        let shortest = 1_000_000_000 / 144;
        for _ in 0..70 {
            now += 10_000_000;
            g.observe(now, true, shortest, floor, false);
        }
        assert!(g.blocked());
        for _ in 0..800 {
            now += shortest;
            g.observe(now, false, shortest, floor, false);
        }
        assert!(!g.blocked());
    }
}
