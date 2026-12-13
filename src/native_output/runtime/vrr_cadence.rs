//! VRR cadence diagnostics (VRR Cadence Governor, Phases 0-2).
//!
//! Observes confirmed physical presentations per output and explains them in a
//! `native.vrr_cadence` trace. The recorded range also bounds production VRR
//! windows (Phase 2). Counters for behavior that does not exist yet (service
//! pulses and idle fallback) stay at zero until the phase
//! that introduces that behavior wires them.

use crate::native_output::output::{EdidVrrRange, EdidVrrRangeSource};
use crate::native_output::perf::NativePerfField;
use crate::native_output::scanout::VariableReservationFallback;
use oblivion_one::compositor::{OutputPresentationMode, VrrPolicy};
use oblivion_one::native::refresh_control::{RefreshControlCapabilities, VariableRefreshAvailability};

#[path = "vrr_fullscreen_guard.rs"]
mod fullscreen_guard;
use fullscreen_guard::FullscreenGuard;

const RECENT_INTERVALS: usize = 16;
const RECENT_PRESENTS: usize = 4;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum VrrRangeSource {
    /// Minimum refresh unknown; only the active mode's maximum is known.
    ActiveModeOnly,
    Edid(EdidVrrRangeSource),
    /// `OBLIVION_ONE_VRR_MIN_HZ`, for sinks with missing or wrong EDID data.
    UserOverride,
}

impl VrrRangeSource {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::ActiveModeOnly => "active_mode_only",
            Self::Edid(source) => source.as_str(),
            Self::UserOverride => "user_override",
        }
    }
}

/// VRR window of one output in its active mode. The maximum always comes from
/// the exact active mode; the minimum is never invented when unknown.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct VrrRange {
    pub(crate) min_hz: Option<u32>,
    pub(crate) max_millihz: u32,
    pub(crate) edid_max_millihz: Option<u32>,
    pub(crate) source: VrrRangeSource,
}

impl VrrRange {
    pub(crate) fn discover(
        active_mode_refresh_millihz: u32,
        edid: Option<EdidVrrRange>,
        override_min_hz: Option<u32>,
    ) -> Self {
        let edid_max_millihz = edid
            .and_then(|r| r.max_hz.checked_mul(1_000))
            .filter(|max| *max > 0);
        let nominal_max = edid_max_millihz.map_or(active_mode_refresh_millihz, |max| {
            max.min(active_mode_refresh_millihz)
        });
        let below_active = |hz: u32| hz > 0 && u64::from(hz) * 1_000 < u64::from(nominal_max);
        let (min_hz, source) = if let Some(hz) = override_min_hz.filter(|hz| below_active(*hz)) {
            (Some(hz), VrrRangeSource::UserOverride)
        } else if let Some(edid) = edid.filter(|edid| below_active(edid.min_hz)) {
            (Some(edid.min_hz), VrrRangeSource::Edid(edid.source))
        } else {
            (None, VrrRangeSource::ActiveModeOnly)
        };
        Self {
            min_hz,
            max_millihz: active_mode_refresh_millihz,
            edid_max_millihz,
            source,
        }
    }

    pub(crate) fn override_min_hz_from_environment() -> Option<u32> {
        std::env::var("OBLIVION_ONE_VRR_MIN_HZ")
            .ok()
            .and_then(|value| value.trim().parse().ok())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum VrrPresentKind {
    /// A commit that carried a new primary plane buffer (client content).
    Primary,
    /// A cursor/plane-delta commit with no new primary content.
    CursorOnly,
}

impl VrrPresentKind {
    const fn action(self) -> &'static str {
        match self {
            Self::Primary => "primary_present",
            Self::CursorOnly => "cursor_present",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct VrrCapabilities {
    pub(crate) policy: VrrPolicy,
    pub(crate) control: RefreshControlCapabilities,
    pub(crate) generation_rejected: bool,
}

impl VrrCapabilities {
    /// Whether VRR could ever be enabled on this output.
    pub(crate) const fn relevant(self) -> bool {
        !matches!(self.policy, VrrPolicy::Off) && self.availability().available()
    }

    pub(crate) const fn availability(self) -> VariableRefreshAvailability {
        self.control.variable_availability(self.generation_rejected)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct VrrPresentObservation {
    pub(crate) kind: VrrPresentKind,
    pub(crate) presented_at_ns: u64,
    /// Raw DRM vblank sequence, not the scheduler's synthesized sequence.
    pub(crate) raw_sequence: u32,
    pub(crate) timestamp_uncertainty_ns: Option<u64>,
    /// The physical accounting path accepted this completion as an observation.
    /// Preserve the raw timestamp and uncertainty for diagnostics regardless.
    pub(crate) physical_qualified: bool,
    /// Mode of the last confirmed primary presentation, after this flip.
    pub(crate) confirmed_mode: OutputPresentationMode,
    pub(crate) capabilities: VrrCapabilities,
    pub(crate) output_generation: u64,
    /// Immutable creation time of the matching primary transaction. None
    /// means that no matching, confirmed primary transaction was identified.
    pub(crate) transaction_created_ns: Option<u64>,
    pub(crate) primary_pending: bool,
    pub(crate) cursor_pending: bool,
}

#[derive(Debug, Clone, Copy, Default)]
struct IntervalRing {
    values: [u64; RECENT_INTERVALS],
    len: usize,
    next: usize,
}

impl IntervalRing {
    fn push(&mut self, value: u64) {
        self.values[self.next] = value;
        self.next = (self.next + 1) % RECENT_INTERVALS;
        self.len = (self.len + 1).min(RECENT_INTERVALS);
    }

    fn last(&self) -> Option<u64> {
        (self.len > 0).then(|| self.values[(self.next + RECENT_INTERVALS - 1) % RECENT_INTERVALS])
    }

    fn iter(&self) -> impl Iterator<Item = u64> + '_ {
        self.values[..self.len].iter().copied()
    }

    /// Intervals oldest first.
    fn chronological(&self) -> impl Iterator<Item = u64> + '_ {
        let start = if self.len < RECENT_INTERVALS {
            0
        } else {
            self.next
        };
        (0..self.len).map(move |offset| self.values[(start + offset) % RECENT_INTERVALS])
    }

    fn clear(&mut self) {
        self.len = 0;
        self.next = 0;
    }

    fn median(&self) -> Option<u64> {
        let mut sorted = self.values;
        let sorted = &mut sorted[..self.len];
        if sorted.is_empty() {
            return None;
        }
        let middle = sorted.len() / 2;
        Some(*sorted.select_nth_unstable(middle).1)
    }
}

/// A content pause longer than this starts a fresh cadence estimate.
const GATE_IDLE_GAP_NS: u64 = 250_000_000;
/// Consecutive primary intervals examined for instability under VRR.
const GATE_UNSTABLE_WINDOW: usize = 12;
/// Intervals far from the window median that close the gate. A once-a-second
/// extra frame (a panel clock) adds one or two; bursty UI swings nearly all.
const GATE_UNSTABLE_DEVIATIONS: usize = 4;
/// Intervals after VRR engages that still carry the fixed-to-VRR switch: the
/// frame delayed by the switch and its catch-up.
const GATE_SETTLE_INTERVALS: usize = 3;
const GATE_INITIAL_BACKOFF_NS: u64 = 2_000_000_000;
const GATE_MAX_BACKOFF_NS: u64 = 60_000_000_000;
/// A repeated low/high pattern needs five consecutive intervals (A B A B A)
/// before forecasting the next swing. No extrapolation from a lone spike,
/// gradual rate change, or an idle gap.
const GATE_PREDICTIVE_SAMPLES: usize = 5;
const GATE_TRANSITION_WINDOW_NS: u64 = 1_000_000_000;
const GATE_DIRECTION_RUNS: usize = 3;
const GATE_MIN_SPARSE_SAMPLES: usize = 8;
const GATE_RISK_THRESHOLD: u8 = 75;
const GATE_QUALITY_WINDOW: usize = 16;

/// The gate staying open this long resets the reopen backoff.
const GATE_BACKOFF_RESET_NS: u64 = 30_000_000_000;

/// Decides whether `VRR=on` may drive the desktop (outside a solitary
/// fullscreen tree). Many panels change brightness with the refresh
/// interval, so desktop content whose frame times swing (bursty UI
/// animation: 10-27 ms on the CRS24B) flickers under VRR. KWin plans the
/// same policy: VRR only while the refresh rate is reasonably stable.
///
/// The gate closes when, under VRR, the primary intervals keep straying more
/// than 20% from their median; the intervals the fixed-to-VRR switch itself
/// distorts do not count. It reopens only after an exponential backoff and only for
/// content that, under fixed refresh, holds a stable cadence slower than
/// the panel; content already at the maximum refresh gains nothing from VRR
/// and is exactly the callback-driven UI that turns irregular under it.
#[derive(Debug, Clone)]
pub(crate) struct DesktopCadenceGate {
    open: bool,
    intervals: IntervalRing,
    last_primary_ns: Option<u64>,
    reopen_not_before_ns: u64,
    backoff_ns: u64,
    // Only qualified stable sample time counts toward backoff recovery.
    stable_evidence_ns: u64,
    estimate: CadenceEstimate,
    confidence: u8,
    /// Recent range-qualified interval bits, including explicit ambiguous gaps.
    quality_bits: u16,
    quality_count: usize,
    contiguous: usize,
    rate_transitions: DirectionalRateTransitions,
    /// VRR intervals still to skip after opening.
    settle_remaining: usize,
    predictive_enabled: bool,
    predicted_interval_ns: Option<u64>,
    last_close_reason: Option<GateCloseReason>,
}

impl Default for DesktopCadenceGate {
    fn default() -> Self {
        Self {
            open: false,
            intervals: IntervalRing::default(),
            last_primary_ns: None,
            reopen_not_before_ns: 0,
            backoff_ns: GATE_INITIAL_BACKOFF_NS,
            stable_evidence_ns: 0,
            estimate: CadenceEstimate::default(),
            confidence: 0,
            quality_bits: 0,
            quality_count: 0,
            contiguous: 0,
            rate_transitions: DirectionalRateTransitions::default(),
            settle_remaining: 0,
            predictive_enabled: predictive_governor_enabled(),
            predicted_interval_ns: None,
            last_close_reason: None,
        }
    }
}

/// Returns whether two frame intervals differ enough to change panel
/// brightness: more than 20% and more than 2 ms.
fn interval_change_is_large(a: u64, b: u64) -> bool {
    a.abs_diff(b) > (a.min(b) / 5).max(2_000_000)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum GateCloseReason {
    RepeatedSwing,
    ReactiveDeviations,
    PeriodicSwing,
    RecurrentRateChanges,
    SparsePhysicalSwings,
    RepeatedFloorCrossings,
}

impl GateCloseReason {
    const fn as_str(self) -> &'static str {
        match self {
            Self::RepeatedSwing => "predicted_repeated_swing",
            Self::ReactiveDeviations => "reactive_deviations",
            Self::PeriodicSwing => "predicted_periodic_swing",
            Self::RecurrentRateChanges => "recurrent_rate_changes",
            Self::SparsePhysicalSwings => "sparse_physical_swings",
            Self::RepeatedFloorCrossings => "repeated_floor_crossings",
        }
    }
}

fn predictive_governor_enabled() -> bool {
    static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ENABLED.get_or_init(|| {
        std::env::var("OBLIVION_ONE_VRR_PREDICTIVE_GOVERNOR").map_or(true, |value| value == "on")
    })
}

/// Lag-2 is stricter than higher-order recurrence to avoid a lone spike.
fn predict_swing(values: &[u64], lag: usize) -> Option<(u64, u8)> {
    let count = 2 * lag + 1;
    if values.len() < count {
        return None;
    }
    let v = &values[values.len() - count..];
    if !(0..v.len() - lag).all(|i| !interval_change_is_large(v[i], v[i + lag])) {
        return None;
    }
    if lag == 2 {
        let [a, b, c, d, e] = <[u64; GATE_PREDICTIVE_SAMPLES]>::try_from(v).ok()?;
        if !v
            .windows(2)
            .all(|pair| interval_change_is_large(pair[0], pair[1]))
            || !((a < b && b > c && c < d && d > e) || (a > b && b < c && c > d && d < e))
            || interval_change_is_large(a, e)
        {
            return None;
        }
    } else {
        let swings = v
            .windows(2)
            .filter(|pair| interval_change_is_large(pair[0], pair[1]))
            .count();
        if swings < lag + 1 || !interval_change_is_large(v[0], v[1]) {
            return None;
        }
    }
    let next = (v[1] + v[1 + lag]) / 2;
    interval_change_is_large(*v.last()?, next).then_some((next, if lag == 2 { 90 } else { 85 }))
}

#[cfg(test)]
fn predict_repeated_swing(intervals: &IntervalRing) -> Option<u64> {
    let mut values = [0; RECENT_INTERVALS];
    for (dst, sample) in values.iter_mut().zip(intervals.chronological()) {
        *dst = sample;
    }
    predict_swing(&values[..intervals.len], 2).map(|(next, _)| next)
}

#[cfg(test)]
fn predict_periodic_swing(values: &[u64]) -> Option<(u64, u8)> {
    [3, 4]
        .into_iter()
        .find_map(|lag| predict_swing(values, lag))
}

/// All statistics are bounded, integer-valued and allocation free. Confidence
/// is an evidence score, not a calibrated probability.
#[derive(Debug, Clone, Copy, Default)]
struct CadenceEstimate {
    median_ns: u64,
    mad_ns: u64,
    fast_ns: u64,
    slow_ns: u64,
}

impl CadenceEstimate {
    fn observe(&mut self, interval: u64) {
        if self.fast_ns == 0 {
            self.fast_ns = interval;
            self.slow_ns = interval;
        } else {
            // Fast/slow EWMAs: 1/4 and 1/16. Input is bounded by the idle gap.
            self.fast_ns = (3 * self.fast_ns + interval) / 4;
            self.slow_ns = (15 * self.slow_ns + interval) / 16;
        }
    }

    fn robust_window(&mut self, values: &[u64]) {
        let mut sorted = [0; RECENT_INTERVALS];
        sorted[..values.len()].copy_from_slice(values);
        let mid = values.len() / 2;
        let median = *sorted[..values.len()].select_nth_unstable(mid).1;
        for (out, value) in sorted.iter_mut().zip(values) {
            *out = value.abs_diff(median);
        }
        self.median_ns = median;
        self.mad_ns = *sorted[..values.len()].select_nth_unstable(mid).1;
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RateDirection {
    ShorterInterval,
    LongerInterval,
}

impl RateDirection {
    const fn as_str(self) -> &'static str {
        match self {
            Self::ShorterInterval => "shorter_interval",
            Self::LongerInterval => "longer_interval",
        }
    }
}

/// A bounded rolling history of alternating directions, not a count of
/// every rate step. Consecutive steps in one direction represent one run.
/// Three live runs mean two reversals, matching the original three-step
/// threshold for alternating plateaus without penalizing monotonic changes.
#[derive(Debug, Clone, Copy, Default)]
struct DirectionalRateTransitions {
    timestamps: [u64; GATE_DIRECTION_RUNS],
    count: usize,
    direction: Option<RateDirection>,
}

impl DirectionalRateTransitions {
    fn expire(&mut self, now: u64) {
        let retained = self.timestamps[..self.count]
            .iter()
            .position(|&at| now.checked_sub(at).is_some_and(|age| age <= GATE_TRANSITION_WINDOW_NS));
        match retained {
            Some(first) => {
                self.timestamps.copy_within(first..self.count, 0);
                self.count -= first;
            }
            None => *self = Self::default(),
        }
    }

    fn observe(&mut self, now: u64, direction: RateDirection) {
        // Reject non-forward transition timestamps rather than joining
        // two histories. The gate also validates every input timestamp.
        if self.count > 0 && now <= self.timestamps[self.count - 1] {
            *self = Self::default();
        }
        self.expire(now);
        if self.direction == Some(direction) && self.count > 0 {
            self.timestamps[self.count - 1] = now;
            return;
        }
        if self.count == GATE_DIRECTION_RUNS {
            self.timestamps.copy_within(1..GATE_DIRECTION_RUNS, 0);
            self.count -= 1;
        }
        self.timestamps[self.count] = now;
        self.count += 1;
        self.direction = Some(direction);
    }

    fn risk(self) -> u8 {
        (self.count as u8).saturating_mul(30)
    }

    fn reversals(self) -> usize {
        self.count.saturating_sub(1)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct CadenceStep {
    split: usize,
    direction: RateDirection,
}

/// Distinguish two coherent plateaus from quantization that alternates
/// throughout the window (e.g. 60 fps on a 165 Hz fixed grid).
fn cadence_step(
    values: &[u64],
    tolerance: u64,
    minimum_change: u64,
    min_new_samples: usize,
) -> Option<CadenceStep> {
    let coherent =
        |part: &[u64]| part.iter().max().unwrap() - part.iter().min().unwrap() <= tolerance;
    let avg = |part: &[u64]| part.iter().sum::<u64>() / part.len() as u64;
    // Qualify a coherent previous plateau before recognizing a step.
    // Sparse fallback can trigger at three deviations, so it must also
    // consider a coherent three-sample suffix before making that decision.
    if values.len() < 4 + min_new_samples {
        return None;
    }
    (4..=values.len() - min_new_samples).find_map(|split| {
        let (a, b) = values.split_at(split);
        if !coherent(a) || !coherent(b) {
            return None;
        }
        let (previous, next) = (avg(a), avg(b));
        if previous == next || previous.abs_diff(next) < minimum_change {
            return None;
        }
        Some(CadenceStep {
            split,
            direction: if next < previous {
                RateDirection::ShorterInterval
            } else {
                RateDirection::LongerInterval
            },
        })
    })
}

impl DesktopCadenceGate {
    pub(crate) const fn open(&self) -> bool {
        self.open
    }

    /// Invalidate the observation chain without shortening an existing backoff.
    fn break_training(&mut self) {
        self.intervals.clear();
        self.last_primary_ns = None;
        self.predicted_interval_ns = None;
        self.estimate = CadenceEstimate::default();
        self.confidence = 0;
        self.quality_bits = 0;
        self.quality_count = 0;
        self.contiguous = 0;
        self.rate_transitions = DirectionalRateTransitions::default();
        self.stable_evidence_ns = 0;
        self.settle_remaining = if self.open { GATE_SETTLE_INTERVALS } else { 0 };
    }

    fn note_quality(&mut self, qualified: bool) {
        self.quality_bits = (self.quality_bits << 1) | u16::from(qualified);
        self.quality_count = (self.quality_count + 1).min(GATE_QUALITY_WINDOW);
        if qualified {
            self.contiguous = (self.contiguous + 1).min(RECENT_INTERVALS);
        } else {
            self.contiguous = 0;
            self.stable_evidence_ns = 0;
            self.confidence = self.confidence.saturating_sub(15);
        }
        // Bound sparse observations by actual recent events, not merely by
        // the last sixteen accepted samples. Do not bridge a long LFC run.
        let retained = self.quality_bits.count_ones() as usize;
        if self.intervals.len > retained {
            let mut next = IntervalRing::default();
            for sample in self
                .intervals
                .chronological()
                .skip(self.intervals.len - retained)
            {
                next.push(sample);
            }
            self.intervals = next;
            if retained == 0 {
                self.estimate = CadenceEstimate::default();
            }
        }
    }

    fn note_rate_transition(&mut self, now: u64, direction: RateDirection) -> bool {
        self.rate_transitions.observe(now, direction);
        self.confidence = self.rate_transitions.risk();
        self.confidence >= GATE_RISK_THRESHOLD
    }

    /// Feeds one primary present; returns `Some(open)` when the gate flips.
    #[cfg(test)]
    fn observe_primary(&mut self, now: u64, vrr_active: bool, refresh_ns: u64) -> Option<bool> {
        self.observe_qualified(now, vrr_active, refresh_ns, None)
    }

    fn observe_qualified(
        &mut self,
        now: u64,
        vrr_active: bool,
        refresh_ns: u64,
        longest_ns: Option<u64>,
    ) -> Option<bool> {
        self.predicted_interval_ns = None;
        // A closed gate learns only from confirmed fixed refresh. An open
        // gate learns only from confirmed VRR. No interval may cross modes.
        if self.open != vrr_active {
            self.break_training();
            return None;
        }
        let previous = self.last_primary_ns;
        if previous.is_some_and(|previous| now <= previous) {
            // A rejected timestamp must not become the next interval anchor.
            self.break_training();
            return None;
        }
        self.last_primary_ns = Some(now);
        let interval = now.checked_sub(previous?)?;
        if interval > GATE_IDLE_GAP_NS
            || (self.open && interval.saturating_add(200_000) < refresh_ns)
        {
            // Idle or physically implausible: invalidate the entire chain.
            self.break_training();
            self.last_primary_ns = Some(now);
            return None;
        }
        if self.open {
            self.rate_transitions.expire(now);
            // An ambiguous below-floor interval is not a bad timestamp.
            // It breaks periodic phase and stable-time recovery, but leaves
            // bounded, independently measured in-range evidence available.
            if longest_ns.is_some_and(|floor| interval > floor.saturating_add(200_000)) {
                self.note_quality(false);
                return None;
            }
            if self.settle_remaining > 0 {
                self.settle_remaining -= 1;
                return None;
            }
            self.intervals.push(interval);
            self.note_quality(true);
            self.estimate.observe(interval);
            let mut recent = [0; RECENT_INTERVALS];
            for (dst, sample) in recent.iter_mut().zip(self.intervals.chronological()) {
                *dst = sample;
            }
            let values = &recent[..self.intervals.len];
            if self.predictive_enabled {
                let contiguous = self.contiguous.min(values.len());
                let phases = &values[values.len() - contiguous..];
                for lag in [2, 3, 4] {
                    if let Some((next, score)) = predict_swing(phases, lag) {
                        self.predicted_interval_ns = Some(next);
                        self.confidence = score;
                        if self.confidence >= GATE_RISK_THRESHOLD {
                            return self.close(
                                now,
                                if lag == 2 {
                                    GateCloseReason::RepeatedSwing
                                } else {
                                    GateCloseReason::PeriodicSwing
                                },
                            );
                        }
                    }
                }
            }
            // A sparse history can corroborate physical swings but never
            // forecast their phase. Require at least half of a full window
            // to be in-range and independent large deviations.
            let sparse = self.contiguous < GATE_UNSTABLE_WINDOW;
            let sparse_qualified = sparse
                && self.predictive_enabled
                && self.quality_count == GATE_QUALITY_WINDOW
                && self.quality_bits.count_ones() < GATE_QUALITY_WINDOW as u32;
            let needed = if sparse_qualified {
                GATE_MIN_SPARSE_SAMPLES
            } else {
                GATE_UNSTABLE_WINDOW
            };
            if values.len() < needed {
                return None;
            }
            let values = &values[values.len().saturating_sub(GATE_UNSTABLE_WINDOW)..];
            self.estimate.robust_window(values);
            let median = self.estimate.median_ns;
            let deviations = values
                .iter()
                .filter(|&&v| interval_change_is_large(median, v))
                .count();
            if self.predictive_enabled
                && (!sparse || sparse_qualified)
                && let Some(step) = cadence_step(
                    values,
                    (median / 10).max(500_000),
                    (median / 5).max(2_000_000),
                    if sparse { 3 } else { 4 },
                )
            {
                if self.note_rate_transition(now, step.direction) {
                    return self.close(now, GateCloseReason::RecurrentRateChanges);
                }
                self.intervals.clear();
                self.estimate = CadenceEstimate::default();
                for &v in &values[step.split..] {
                    self.intervals.push(v);
                    self.estimate.observe(v);
                }
                // Keep only the event suffix corresponding to the retained
                // plateau. Never turn sparse observations into contiguous ones.
                self.contiguous = self.contiguous.min(self.intervals.len);
                let mut count = 0;
                let mut events = 0;
                while count < self.intervals.len && events < self.quality_count {
                    count += usize::from((self.quality_bits >> events) & 1);
                    events += 1;
                }
                self.quality_count = events;
                self.quality_bits &= u16::MAX
                    .checked_shr((GATE_QUALITY_WINDOW - events) as u32)
                    .unwrap_or(0);
                self.stable_evidence_ns = 0;
                return None;
            }
            let transition_risk = self.rate_transitions.risk();
            // Confidence integrates sample count/quality and deviations.
            // Three corroborating in-range deviations in a full 16-event
            // sparse window are enough to request a conservative fallback.
            let deviation_risk = (deviations * 25).min(100) as u8;
            self.confidence = transition_risk.max(deviation_risk);
            if !sparse && deviations >= GATE_UNSTABLE_DEVIATIONS {
                return self.close(now, GateCloseReason::ReactiveDeviations);
            }
            if sparse_qualified && deviations >= 3 && self.confidence >= GATE_RISK_THRESHOLD {
                return self.close(now, GateCloseReason::SparsePhysicalSwings);
            }
            let trend = self.estimate.fast_ns.abs_diff(self.estimate.slow_ns);
            if !sparse
                && deviations <= 1
                && self.estimate.mad_ns <= (median / 10).max(500_000)
                && trend <= (median / 5).max(2_000_000)
            {
                self.stable_evidence_ns = self.stable_evidence_ns.saturating_add(interval);
                if self.stable_evidence_ns >= GATE_BACKOFF_RESET_NS {
                    self.backoff_ns = GATE_INITIAL_BACKOFF_NS;
                }
            } else {
                self.stable_evidence_ns = 0;
            }
            return None;
        }
        self.intervals.push(interval);
        self.estimate.observe(interval);
        if now < self.reopen_not_before_ns || self.intervals.len < RECENT_INTERVALS {
            return None;
        }
        let mut values = [0; RECENT_INTERVALS];
        for (dst, sample) in values.iter_mut().zip(self.intervals.chronological()) {
            *dst = sample;
        }
        self.estimate.robust_window(&values);
        let median = self.estimate.median_ns;
        let tolerance = (median / 5).max(refresh_ns.saturating_add(1_000_000));
        let stable = values
            .iter()
            .all(|value| value.abs_diff(median) <= tolerance);
        let slower_than_panel = median.saturating_mul(2) >= refresh_ns.saturating_mul(3);
        if !(stable && slower_than_panel) {
            return None;
        }
        if let Some(step) = cadence_step(
            &values,
            (refresh_ns / 2).max(500_000),
            refresh_ns.saturating_mul(3) / 4,
            4,
        ) {
            self.intervals.clear();
            self.estimate = CadenceEstimate::default();
            for &value in &values[step.split..] {
                self.intervals.push(value);
                self.estimate.observe(value);
            }
            return None;
        }
        self.open = true;
        self.stable_evidence_ns = 0;
        self.confidence = 0;
        self.settle_remaining = GATE_SETTLE_INTERVALS;
        self.quality_bits = 0;
        self.quality_count = 0;
        self.contiguous = 0;
        self.rate_transitions = DirectionalRateTransitions::default();
        self.intervals.clear();
        self.estimate = CadenceEstimate::default();
        self.last_primary_ns = None;
        Some(true)
    }

    fn close(&mut self, now: u64, reason: GateCloseReason) -> Option<bool> {
        self.open = false;
        self.stable_evidence_ns = 0;
        self.reopen_not_before_ns = now.saturating_add(self.backoff_ns);
        self.backoff_ns = self.backoff_ns.saturating_mul(2).min(GATE_MAX_BACKOFF_NS);
        self.last_close_reason = Some(reason);
        self.intervals.clear();
        self.last_primary_ns = None;
        Some(false)
    }
}

// Pageflip timestamps have microsecond precision and may jitter around the
// nominal EDID floor. Do not classify the boundary as a low-rate excursion.
const VRR_FLOOR_TOLERANCE_NS: u64 = 100_000;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
enum VrrFloorEvidence {
    #[default]
    Unobserved,
    UnknownRange,
    TimestampUncertain,
    PhysicalUnqualified,
    LongGap,
    AtOrAboveFloor,
    AboveCeiling,
    BelowFloorUnknownSequence,
    BelowFloorSingleSequence,
    BelowFloorMultipleSequencesInRange,
    BelowFloorSequenceOutsideRange,
}

impl VrrFloorEvidence {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Unobserved => "unobserved",
            Self::UnknownRange => "unknown_range",
            Self::TimestampUncertain => "timestamp_uncertain",
            Self::PhysicalUnqualified => "physical_unqualified",
            Self::LongGap => "long_gap",
            Self::AtOrAboveFloor => "at_or_above_floor",
            Self::AboveCeiling => "above_ceiling",
            Self::BelowFloorUnknownSequence => "below_floor_unknown_sequence",
            Self::BelowFloorSingleSequence => "below_floor_single_sequence",
            Self::BelowFloorMultipleSequencesInRange => "below_floor_multiple_sequences_in_range",
            Self::BelowFloorSequenceOutsideRange => "below_floor_sequence_outside_range",
        }
    }

    const fn below_floor(self) -> bool {
        matches!(
            self,
            Self::BelowFloorUnknownSequence
                | Self::BelowFloorSingleSequence
                | Self::BelowFloorMultipleSequencesInRange
                | Self::BelowFloorSequenceOutsideRange
        )
    }
}

/// Kernel sequence evidence is advisory: drivers may synthesize the counter.
/// Neither this nor pageflip timestamps prove a monitor's actual scan rate.
#[derive(Debug, Clone, Copy, Default)]
struct VrrPageflipEvidence {
    interval_ns: Option<u64>,
    sequence_delta: Option<u32>,
    floor: VrrFloorEvidence,
}

impl VrrPageflipEvidence {
    fn classify(
        previous: Option<VrrPresentObservation>,
        current: VrrPresentObservation,
        shortest: Option<u64>,
        longest: Option<u64>,
    ) -> Self {
        let Some(previous) = previous.filter(|previous| {
            previous.output_generation == current.output_generation
                && current.presented_at_ns > previous.presented_at_ns
        }) else {
            return Self::default();
        };
        let interval = current.presented_at_ns - previous.presented_at_ns;
        // Zero can mean an unavailable counter on some drivers. Treat a
        // backwards/reset sequence as unknown, but allow nonzero wraparound.
        let delta = current.raw_sequence.wrapping_sub(previous.raw_sequence);
        let sequence_delta = (previous.raw_sequence != 0
            && current.raw_sequence != 0
            && delta != 0
            && delta <= i32::MAX as u32)
            .then_some(delta);
        let mut evidence = Self {
            interval_ns: Some(interval),
            sequence_delta,
            ..Self::default()
        };
        if previous.confirmed_mode != OutputPresentationMode::AdaptiveSync
            || current.confirmed_mode != OutputPresentationMode::AdaptiveSync
        {
            return evidence;
        }
        let (Some(shortest), Some(longest)) = (shortest, longest) else {
            evidence.floor = VrrFloorEvidence::UnknownRange;
            return evidence;
        };
        let Some(uncertainty) = previous
            .timestamp_uncertainty_ns
            .zip(current.timestamp_uncertainty_ns)
            .map(|(a, b)| a.saturating_add(b))
            .filter(|u| *u <= VRR_FLOOR_TOLERANCE_NS)
        else {
            evidence.floor = VrrFloorEvidence::TimestampUncertain;
            return evidence;
        };
        let tolerance = VRR_FLOOR_TOLERANCE_NS.saturating_add(uncertainty);
        evidence.floor = if interval > GATE_IDLE_GAP_NS {
            VrrFloorEvidence::LongGap
        } else if interval.saturating_add(tolerance) < shortest {
            // A qualified completion faster than the nominal ceiling is
            // diagnostic evidence, not a new physical refresh or an LFC failure.
            VrrFloorEvidence::AboveCeiling
        } else if interval <= longest.saturating_add(tolerance) {
            VrrFloorEvidence::AtOrAboveFloor
        } else {
            match sequence_delta {
                None => VrrFloorEvidence::BelowFloorUnknownSequence,
                Some(1) => VrrFloorEvidence::BelowFloorSingleSequence,
                Some(delta) => {
                    let average = interval / u64::from(delta);
                    if average.saturating_add(tolerance) >= shortest
                        && average <= longest.saturating_add(tolerance)
                    {
                        VrrFloorEvidence::BelowFloorMultipleSequencesInRange
                    } else {
                        VrrFloorEvidence::BelowFloorSequenceOutsideRange
                    }
                }
            }
        };
        evidence
    }
}

/// A pageflip interval relative to the advertised floor, not the physical
/// panel rate. The deadband intentionally exceeds timestamp uncertainty.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
enum FloorBand {
    #[default]
    Unknown,
    InRange,
    Boundary,
    BelowFloor,
}

impl FloorBand {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Unknown => "unknown",
            Self::InRange => "in_range",
            Self::Boundary => "boundary",
            Self::BelowFloor => "below_floor",
        }
    }
}

const FLOOR_SIDE_SAMPLES: u8 = 3;
const FLOOR_CROSSINGS: usize = 4;
const FLOOR_CROSSING_WINDOW_NS: u64 = 1_000_000_000;

/// A small hysteretic guard for *observed primary completion intervals*.
/// Repeated floor crossings are evidence of cadence instability, never
/// proof of LFC activity or the panel's instantaneous scan frequency.
/// Cursor-only, fixed/async, idle and uncertain events break the chain.
#[derive(Debug, Clone, Copy, Default)]
struct FloorTransitionGovernor {
    previous: Option<VrrPresentObservation>,
    last_band: FloorBand,
    stable_side: FloorBand,
    candidate: FloorBand,
    candidate_count: u8,
    settle_remaining: u8,
    crossings: [u64; FLOOR_CROSSINGS],
    crossing_count: usize,
    next_crossing: usize,
    last_sample_ns: Option<u64>,
    guard_until_ns: Option<u64>,
}

impl FloorTransitionGovernor {
    fn reset(&mut self) {
        *self = Self { settle_remaining: GATE_SETTLE_INTERVALS as u8, ..Self::default() };
    }

    fn recent_crossings(&self, now: u64) -> usize {
        self.crossings[..self.crossing_count].iter()
            .filter(|&&at| now.checked_sub(at).is_some_and(|age| age <= FLOOR_CROSSING_WINDOW_NS))
            .count()
    }

    fn fresh(&self, now: u64) -> bool {
        self.last_sample_ns.is_some_and(|at| now.checked_sub(at).is_some_and(|age| age <= GATE_IDLE_GAP_NS))
    }

    fn unstable(&self, now: u64) -> bool {
        self.guard_until_ns.is_some_and(|until| now < until)
            || (self.fresh(now) && self.recent_crossings(now) >= FLOOR_CROSSINGS)
    }

    fn observe(&mut self, current: VrrPresentObservation, shortest: Option<u64>, longest: Option<u64>, qualified: bool) {
        let (Some(shortest), Some(floor)) = (shortest, longest) else {
            self.reset(); return;
        };
        if qualified && current.physical_qualified
            && current.kind == VrrPresentKind::CursorOnly
            && current.confirmed_mode == OutputPresentationMode::AdaptiveSync
            && current.timestamp_uncertainty_ns.is_some_and(|u|u<=VRR_FLOOR_TOLERANCE_NS)
        {
            let until=self.guard_until_ns.filter(|until|current.presented_at_ns<*until);
            self.reset();
            self.guard_until_ns=until;
            return;
        }
        if !qualified || !current.physical_qualified
            || current.kind != VrrPresentKind::Primary
            || current.confirmed_mode != OutputPresentationMode::AdaptiveSync
            || current.timestamp_uncertainty_ns.is_none_or(|u|u > VRR_FLOOR_TOLERANCE_NS)
            || floor <= shortest {
            self.reset(); return;
        }
        let previous = self.previous.replace(current);
        let Some(previous) = previous else {
            self.settle_remaining = GATE_SETTLE_INTERVALS as u8;
            return;
        };
        let evidence = VrrPageflipEvidence::classify(Some(previous),current,Some(shortest),Some(floor));
        if !matches!(evidence.floor, VrrFloorEvidence::AtOrAboveFloor) && !evidence.floor.below_floor() {
            self.reset();
            self.previous=Some(current);
            return;
        }
        let interval = evidence.interval_ns.expect("classified interval");
        if self.settle_remaining > 0 {
            self.settle_remaining -= 1;
            return;
        }
        let now = current.presented_at_ns;
        // 5% of the nominal floor period, at least twice the timestamp
        // tolerance. For a very narrow range, no safe in-range band exists.
        let deadband = (floor/20).max(2*VRR_FLOOR_TOLERANCE_NS);
        let band = if interval < floor.saturating_sub(deadband) {
            FloorBand::InRange
        } else if interval > floor.saturating_add(deadband) {
            FloorBand::BelowFloor
        } else {
            FloorBand::Boundary
        };
        self.last_band=band;
        self.last_sample_ns=Some(now);
        if band == FloorBand::Boundary {
            self.candidate=FloorBand::Unknown;
            self.candidate_count=0;
            return;
        }
        if self.candidate != band {
            self.candidate=band;
            self.candidate_count=1;
        } else {
            self.candidate_count=self.candidate_count.saturating_add(1).min(FLOOR_SIDE_SAMPLES);
        }
        if self.candidate_count < FLOOR_SIDE_SAMPLES || self.stable_side == band { return; }
        if self.stable_side != FloorBand::Unknown {
            self.crossings[self.next_crossing]=now;
            self.next_crossing=(self.next_crossing+1)%FLOOR_CROSSINGS;
            self.crossing_count=(self.crossing_count+1).min(FLOOR_CROSSINGS);
        }
        self.stable_side=band;
        if self.recent_crossings(now) >= FLOOR_CROSSINGS {
            self.guard_until_ns=Some(now.saturating_add(GATE_IDLE_GAP_NS));
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct VrrCadenceCounters {
    pub(crate) vrr_window_opportunities: u64,
    /// AdaptiveSync composited frames that still took a Fixed reservation.
    pub(crate) vrr_fixed_fallback_reservations: u64,
    pub(crate) vrr_cursor_piggybacks: u64,
    pub(crate) vrr_cursor_intermediate_updates: u64,
    pub(crate) vrr_service_pulses_attempted: u64,
    pub(crate) vrr_service_pulses_confirmed: u64,
    pub(crate) vrr_service_pulses_noop_or_rejected: u64,
    pub(crate) vrr_idle_fixed_fallback_entries: u64,
    pub(crate) vrr_idle_fixed_fallback_exits: u64,
    pub(crate) vrr_predictive_fallback_entries: u64,
    pub(crate) vrr_state_transitions: u64,
    pub(crate) vrr_floor_transition_fallback_entries: u64,
    /// Pageflip gaps beyond the nominal VRR floor, not LFC failures.
    pub(crate) vrr_range_floor_events: u64,
    pub(crate) vrr_above_ceiling_events: u64,
    pub(crate) vrr_floor_multi_sequence_events: u64,
    pub(crate) vrr_primary_below_floor_events: u64,
    pub(crate) vrr_primary_sustained_below_floor_events: u64,
    pub(crate) vrr_long_gap_events: u64,
    pub(crate) vrr_primary_long_gap_events: u64,
}

#[derive(Debug, Clone)]
pub(crate) struct VrrCadenceRecorder {
    range: VrrRange,
    active_shortest_ns: Option<u64>,
    nominal_shortest_ns: Option<u64>,
    nominal_longest_ns: Option<u64>,
    last_physical_present_ns: Option<u64>,
    physical_interval_interrupted: bool,
    last_observation: Option<VrrPresentObservation>,
    last_pageflip_evidence: VrrPageflipEvidence,
    last_primary_observation: Option<VrrPresentObservation>,
    primary_gap_below_floor: bool,
    primary_below_floor_streak: u32,
    primary_long_gap: bool,
    /// Latest physical presents, newest last; feeds late-anchor checks.
    recent_presents_ns: [Option<u64>; RECENT_PRESENTS],
    last_primary_present_ns: Option<u64>,
    // Consecutive exact-mode bounded primary observations for speculative
    // overlap, reset by mode/generation changes or intermediate cursor flips.
    overlap_primary_streak: usize,
    overlap_generation: Option<u64>,
    overlap_wake: Option<(u64,u64)>,
    overlap_wake_consumed: Option<u64>,
    overlap_feedback: oblivion_one::native::vrr_window::VrrOverlapFeedback,
    last_cursor_present_ns: Option<u64>,
    recent_physical_intervals: IntervalRing,
    recent_content_intervals: IntervalRing,
    quiescent_since_ns: Option<u64>,
    last_confirmed_vrr: Option<bool>,
    last_fixed_fallback: Option<VariableReservationFallback>,
    /// Pending-since time of the cursor plane delta in flight.
    cursor_submitted_pending_since_ns: Option<u64>,
    desktop_gate: DesktopCadenceGate,
    // Desktop fallback must never learn from a game/cadence owner.
    desktop_context: bool,
    desktop_context_since_ns: Option<u64>,
    desktop_generation: Option<u64>,
    refresh_control_epoch: Option<(u64, VariableRefreshAvailability)>,
    refresh_control_since_ns: Option<u64>,
    floor_transition: FloorTransitionGovernor,
    fullscreen_guard: FullscreenGuard,
    // Keep a blocked state across a short visibility interruption of the
    // same root, but never carry cadence samples into a different epoch.
    fullscreen_guard_owner: Option<(u32, VrrPolicy, u64)>,
    fullscreen_guard_last_content: Option<u64>,
    cadence_owner_context: Option<(VrrPolicy, Option<u32>, (u64,u64))>,
    cadence_owner_since_ns: Option<u64>,
    /// Holds secondary-only frames for a fullscreen cadence owner.
    secondary_hold: super::secondary_hold::SecondaryFrameHold,
    /// Pointer-change-to-pageflip age of the latest cursor-only present.
    last_cursor_age_ns: Option<u64>,
    counters: VrrCadenceCounters,
}

impl VrrCadenceRecorder {
    #[cfg(test)]
    pub(crate) fn new(range: VrrRange) -> Self {
        Self::with_fullscreen_guard(range, false)
    }

    pub(crate) fn for_scanout(range: VrrRange, drm_file: &std::fs::File) -> Self {
        let mut recorder = Self::with_fullscreen_guard(range, fullscreen_guard::enabled_for_drm(drm_file));
        recorder.fullscreen_guard.allow_stable_low(
            fullscreen_guard::stable_low_policy(
                std::env::var_os("OBLIVION_ONE_VRR_STABLE_LOW").as_deref(),
            ),
        );
        recorder
    }

    fn with_fullscreen_guard(range: VrrRange, enabled: bool) -> Self {
        Self {
            range,
            active_shortest_ns: (range.max_millihz > 0)
                .then(|| 1_000_000_000_000 / u64::from(range.max_millihz)),
            nominal_shortest_ns: {
                let max = range
                    .edid_max_millihz
                    .map_or(range.max_millihz, |max| max.min(range.max_millihz));
                (max > 0).then(|| 1_000_000_000_000 / u64::from(max))
            },
            nominal_longest_ns: range
                .min_hz
                .filter(|hz| *hz > 0)
                .map(|hz| 1_000_000_000 / u64::from(hz)),
            last_physical_present_ns: None,
            physical_interval_interrupted: false,
            last_observation: None,
            last_pageflip_evidence: VrrPageflipEvidence::default(),
            last_primary_observation: None,
            primary_gap_below_floor: false,
            primary_below_floor_streak: 0,
            primary_long_gap: false,
            recent_presents_ns: [None; RECENT_PRESENTS],
            last_primary_present_ns: None,
            overlap_primary_streak: 0,
            overlap_generation: None,
            overlap_wake: None,
            overlap_wake_consumed: None,
            overlap_feedback: Default::default(),
            last_cursor_present_ns: None,
            recent_physical_intervals: IntervalRing::default(),
            recent_content_intervals: IntervalRing::default(),
            quiescent_since_ns: None,
            last_confirmed_vrr: None,
            last_fixed_fallback: None,
            cursor_submitted_pending_since_ns: None,
            desktop_gate: DesktopCadenceGate::default(),
            desktop_context: true,
            desktop_context_since_ns: None,
            desktop_generation: None,
            refresh_control_epoch: None,
            refresh_control_since_ns: None,
            floor_transition: FloorTransitionGovernor::default(),
            fullscreen_guard: FullscreenGuard::new(enabled),
            fullscreen_guard_owner: None,
            fullscreen_guard_last_content: None,
            cadence_owner_context: None,
            cadence_owner_since_ns: None,
            secondary_hold: super::secondary_hold::SecondaryFrameHold::default(),
            last_cursor_age_ns: None,
            counters: VrrCadenceCounters::default(),
        }
    }

    #[cfg(test)]
    pub(crate) const fn counters(&self) -> VrrCadenceCounters {
        self.counters
    }

    pub(crate) const fn range(&self) -> VrrRange { self.range }

    /// Shortest physical interval the panel allows (1 / max refresh).
    fn shortest_interval_ns(&self) -> Option<u64> {
        self.active_shortest_ns
    }

    /// Longest physical interval before the panel drops below its VRR floor.
    fn longest_interval_ns(&self) -> Option<u64> {
        self.nominal_longest_ns
    }

    /// Longest physical interval as a VRR window bound (1 / min refresh).
    pub(crate) fn longest_interval(&self) -> Option<std::time::Duration> {
        self.longest_interval_ns()
            .map(std::time::Duration::from_nanos)
    }

    /// Conservative upper period from four consecutive near-ceiling primary
    /// intervals. Require the exact bounded physical anchor and no intervening
    /// cursor-only refresh. No inference from the diagnostic-only floor path.
    pub(crate) fn overlap_upper_interval_ns(
        &self,
        anchor_ns: u64,
        shortest_ns: u64,
    ) -> Option<u64> {
        const REQUIRED: usize = 4;
        if self.floor_transition_unstable(anchor_ns)
            || self.refresh_control_epoch.is_some_and(|(_,availability)| !availability.available())
            || shortest_ns == 0
            || self.last_primary_present_ns != Some(anchor_ns)
            || self.last_physical_present_ns != Some(anchor_ns)
            || self.last_confirmed_vrr != Some(true)
            || self.overlap_primary_streak <= REQUIRED
            || self.recent_content_intervals.len < REQUIRED
        {
            return None;
        }
        let ring = &self.recent_content_intervals;
        let mut upper = shortest_ns;
        for offset in 1..=REQUIRED {
            let sample = ring.values[(ring.next + RECENT_INTERVALS - offset) % RECENT_INTERVALS];
            if sample.abs_diff(shortest_ns) > shortest_ns / 10 {
                return None;
            }
            upper = upper.max(sample);
        }
        Some(upper)
    }

    /// Receipt-based recovery anchors are not bounded physical observations.
    /// Require exact recent evidence before blaming the display for an early
    /// flip relative to a reservation anchor.
    pub(crate) fn has_recorded_physical_anchor(&self, anchor_ns: u64) -> bool {
        self.recent_presents_ns.contains(&Some(anchor_ns))
    }

    /// Latest recorded physical presentation strictly before `before_ns`.
    pub(crate) fn latest_present_before(&self, before_ns: u64) -> Option<u64> {
        self.recent_presents_ns
            .iter()
            .flatten()
            .copied()
            .filter(|present| *present < before_ns)
            .max()
    }

    /// Qualify the live method before policy admission or pageflip training.
    /// Passive capability alone does not change the timing mechanism.
    pub(crate) fn update_refresh_control(
        &mut self, generation: u64, caps: RefreshControlCapabilities,
        generation_rejected: bool, now_ns: u64,
    ) -> VariableRefreshAvailability {
        let availability = caps.variable_availability(generation_rejected);
        let next = (generation, availability);
        if let Some(previous) = self.refresh_control_epoch
            && previous != next
        {
            // No learned cadence, speculative wake or physical interval may
            // bridge a different live qualification. Keep the same-generation
            // flicker cooldown; a new output lifetime starts cold.
            if previous.0 != generation {
                self.reset_desktop_gate();
            } else {
                self.desktop_gate.open = false;
                self.desktop_gate.break_training();
            }
            self.refresh_control_since_ns = Some(now_ns);
            self.cadence_owner_context = None;
            self.cadence_owner_since_ns = None;
            self.floor_transition.reset();
            self.fullscreen_guard.reset_context();
            self.fullscreen_guard_owner = None;
            self.fullscreen_guard_last_content = None;
            self.reset_floor_evidence();
            self.last_physical_present_ns = None;
            self.last_primary_present_ns = None;
            self.last_cursor_present_ns = None;
            self.recent_presents_ns = [None; RECENT_PRESENTS];
            self.recent_content_intervals.clear();
            self.recent_physical_intervals.clear();
            self.physical_interval_interrupted = true;
            self.last_confirmed_vrr = None;
            self.quiescent_since_ns = None;
            self.secondary_hold = Default::default();
            self.overlap_primary_streak = 0;
            self.overlap_generation = None;
            self.overlap_wake = None;
            self.overlap_wake_consumed = None;
            self.overlap_feedback = Default::default();
        }
        self.refresh_control_epoch = Some(next);
        availability
    }

    fn refresh_transaction_qualified(&self, observation: VrrPresentObservation) -> bool {
        self.refresh_control_since_ns.is_none_or(|since| {
            observation.transaction_created_ns.is_some_and(|created| {
                created >= since && created <= observation.presented_at_ns
            })
        })
    }

    /// Whether the desktop cadence gate currently blocks `VRR=on` outside a
    /// solitary fullscreen tree.
    pub(crate) const fn desktop_cadence_unstable(&self) -> bool {
        !self.desktop_gate.open()
    }

    /// Shared admission verdict, scoped to the current cadence owner.
    pub(crate) fn presentation_cadence_unstable(&self) -> bool {
        if self.cadence_owner_context.is_some_and(|(_, root, _)| root.is_some()) {
            self.fullscreen_guard.blocked()
        } else {
            self.desktop_cadence_unstable()
        }
    }

    /// Forget the desktop cadence verdict after a live VRR policy change, as
    /// if the output had just started: the gate closes and must prove a
    /// stable cadence again before desktop VRR engages under `on`.
    pub(crate) fn reset_desktop_gate(&mut self) {
        self.desktop_gate = DesktopCadenceGate::default();
    }

    /// Called by the scene planner, before policy admission. Switching
    /// between a game and desktop invalidates learned desktop cadence.
    pub(crate) fn set_desktop_context(&mut self, desktop: bool, now_ns: u64) {
        if self.desktop_context != desktop || self.desktop_context_since_ns.is_none() {
            self.desktop_context = desktop;
            self.desktop_context_since_ns = Some(now_ns);
            self.floor_transition.reset();
            self.desktop_gate.open = false;
            self.desktop_gate.break_training();
        }
    }

    fn desktop_transaction_qualified(&self, observation: VrrPresentObservation) -> bool {
        self.desktop_context
            && observation.transaction_created_ns.is_some_and(|created| {
                created <= observation.presented_at_ns
                    && self
                        .desktop_context_since_ns
                        .is_none_or(|since| created >= since)
            })
            && matches!(
                observation.confirmed_mode,
                OutputPresentationMode::Vsync | OutputPresentationMode::AdaptiveSync
            )
    }

    /// Reset the physical timeline on a new output lifetime, or only the
    /// policy-dependent gate. Return the verdict to publish to scanout.
    pub(crate) fn reset_for_output_or_policy(&mut self, range: Option<VrrRange>) -> bool {
        if let Some(range) = range {
            let stable_low = self.fullscreen_guard.stable_low_enabled();
            *self = Self::with_fullscreen_guard(range, self.fullscreen_guard.enabled());
            self.fullscreen_guard.allow_stable_low(stable_low);
        } else {
            self.reset_desktop_gate();
            self.desktop_context_since_ns = None;
            self.cadence_owner_context = None;
            self.cadence_owner_since_ns = None;
            self.floor_transition.reset();
            self.fullscreen_guard.reset_context();
            self.fullscreen_guard_owner = None;
            self.fullscreen_guard_last_content = None;
            self.reset_floor_evidence();
            // A pending secondary hold was earned under the previous policy.
            self.secondary_hold = super::secondary_hold::SecondaryFrameHold::default();
            self.overlap_primary_streak = 0;
            self.overlap_generation = None;
            self.overlap_wake = None;
            self.overlap_wake_consumed = None;
            self.overlap_feedback = Default::default();
        }
        self.desktop_cadence_unstable()
    }

    /// A cadence owner's root and output-local generation form the learning
    /// domain. No receipt, prediction, hold or speculative credit crosses it.
    /// The physical pageflip anchors remain valid for actual KMS settlement.
    pub(crate) fn update_cadence_owner_context(
        &mut self, policy: VrrPolicy, root: Option<u32>,
        generation: (u64,u64), now_ns:u64,
    ) {
        let next = (policy,root,generation);
        if self.cadence_owner_context == Some(next) {
            if let Some(root) = root {
                self.fullscreen_guard_owner = Some((root, policy, now_ns));
            }
            return;
        }
        let previous_context = self.cadence_owner_context.replace(next);
        self.cadence_owner_since_ns = Some(now_ns);
        self.floor_transition.reset();
        // The epoch invalidates samples, not a safety latch for the same
        // owner. Keep one bounded dormant owner across a transient overlay.
        const OWNER_GRACE_NS: u64 = 5_000_000_000;
        let previous = self.fullscreen_guard_owner;
        match (root, policy) {
            (Some(root), VrrPolicy::Auto | VrrPolicy::On) => {
                if !previous.is_some_and(|(old_root, old_policy, seen)| {
                    old_root == root && old_policy == policy
                        && now_ns.saturating_sub(seen) <= OWNER_GRACE_NS
                }) {
                    self.fullscreen_guard.reset_context();
                }
                self.fullscreen_guard_owner = Some((root, policy, now_ns));
            }
            (None, _) => {
                if let Some((old_root, old_policy, _)) = previous {
                    // Timestamp the start of the visibility interruption,
                    // not each subsequent desktop/overlay epoch.
                    if previous_context.is_some_and(|(_, root, _)| root == Some(old_root)) {
                        self.fullscreen_guard_owner = Some((old_root, old_policy, now_ns));
                    }
                }
            }
            _ => {
                self.fullscreen_guard.reset_context();
                self.fullscreen_guard_owner = None;
            }
        }
        self.fullscreen_guard.break_training();
        self.fullscreen_guard_last_content = None;
        self.desktop_gate.open = false;
        self.desktop_gate.break_training();
        self.secondary_hold = Default::default();
        self.overlap_primary_streak = 0;
        self.overlap_generation = None;
        self.overlap_wake = None;
        self.overlap_wake_consumed = None;
        self.overlap_feedback = Default::default();
        self.reset_floor_evidence();
    }

    pub(crate) fn fullscreen_guard_root(&self) -> Option<u32> {
        if !self.fullscreen_guard.enabled() { return None; }
        self.cadence_owner_context.and_then(|(policy, root, _)| {
            (policy != VrrPolicy::Off).then_some(root).flatten()
        })
    }

    pub(crate) fn fullscreen_guard_diagnostic(&self) -> String {
        format!("enabled={} stable_low={} blocked={} reason={} owner={:?} cadence_millihz={:?} cooldown_until_ns={} entries={} recoveries={}",
            self.fullscreen_guard.enabled(), self.fullscreen_guard.stable_low_enabled(), self.fullscreen_guard.blocked(),
            self.fullscreen_guard.reason(), self.fullscreen_guard_root(),
            self.fullscreen_guard.estimated_millihz(), self.fullscreen_guard.cooldown_until_ns(),
            self.fullscreen_guard.entries, self.fullscreen_guard.recoveries)
    }

    pub(crate) fn cadence_owner_policy(&self) -> Option<VrrPolicy> {
        self.cadence_owner_context.map(|(policy,_,_)|policy)
    }

    pub(crate) fn cadence_owner_epoch_matches(&self, generation:(u64,u64)) -> bool {
        self.cadence_owner_context.is_some_and(|(_,_,epoch)| epoch == generation)
    }

    fn owner_transaction_qualified(&self, observation: VrrPresentObservation) -> bool {
        self.cadence_owner_since_ns.is_none_or(|since| observation.transaction_created_ns
            .is_some_and(|created| created >= since && created <= observation.presented_at_ns))
    }

    /// During repeated qualified floor excursions, do not defer unrelated
    /// visual work or speculate about a successor. The reactive path and
    /// driver LFC remain authoritative, especially for a game owner.
    pub(crate) fn floor_transition_unstable(&self, now_ns: u64) -> bool {
        self.desktop_gate.predictive_enabled && self.floor_transition.unstable(now_ns)
    }

    pub(crate) fn begin_overlap_cycle(&mut self, now_ns:u64) {
        if let Some((transaction, at)) = self.overlap_wake.take() {
            if now_ns >= at { self.overlap_wake_consumed = Some(transaction); }
        }
    }
    pub(crate) fn arm_overlap_wake(&mut self, transaction:u64, at:u64, now:u64) {
        if at > now && self.overlap_wake_consumed != Some(transaction) {
            self.overlap_wake = Some((transaction,at));
        }
    }
    pub(crate) fn overlap_wake_ns(&self, transaction:u64, now:u64)->Option<u64> {
        // A deadline which becomes due before timer installation is still
        // live. Absolute timerfd deadlines at/past now wake immediately.
        self.overlap_wake.filter(|&(id,_)| id==transaction && self.overlap_wake_consumed != Some(id))
            .map(|(_,at)|at.max(now))
    }
    pub(crate) const fn overlap_feedback(&self)->oblivion_one::native::vrr_window::VrrOverlapFeedback {
        self.overlap_feedback
    }
    /// Feedback is allowed only for the learning domain that admitted the
    /// speculation. Terminal settlement itself must never depend on this.
    fn overlap_feedback_qualified(
        &self,
        context: oblivion_one::native::vrr_window::VrrOverlapContext,
        live_owner_epoch: (u64,u64),
        live_output_generation: u64,
        now: u64,
    ) -> bool {
        let admitted = context.admitted_at.get();
        context.owner_generation == Some(live_owner_epoch)
            && context.output_generation == live_output_generation
            && self.refresh_control_epoch == Some((live_output_generation,VariableRefreshAvailability::Available))
            && self.cadence_owner_context.is_some_and(|(policy,root,epoch)| {
                policy != VrrPolicy::Off && root == Some(context.owner_root) && epoch == live_owner_epoch
            })
            && self.cadence_owner_since_ns.is_some_and(|since| admitted >= since)
            && self.refresh_control_since_ns.is_none_or(|since| admitted >= since)
            && admitted <= now
    }

    pub(crate) fn note_overlap_discarded(
        &mut self, context: oblivion_one::native::vrr_window::VrrOverlapContext,
        live_owner_epoch:(u64,u64), live_output_generation:u64, now:u64,
    ) -> bool {
        if !self.overlap_feedback_qualified(context,live_owner_epoch,live_output_generation,now) { return false; }
        let Some(period)=self.shortest_interval_ns() else {return false;};
        self.overlap_feedback.discarded(now,period);
        true
    }

    pub(crate) fn note_overlap_presented(
        &mut self, context: oblivion_one::native::vrr_window::VrrOverlapContext,
        live_owner_epoch:(u64,u64), live_output_generation:u64, now:u64, offset:Option<i64>,
    ) -> bool {
        if !self.overlap_feedback_qualified(context,live_owner_epoch,live_output_generation,now) { return false; }
        self.overlap_feedback.presented(now,offset);
        true
    }

    pub(crate) const fn secondary_hold(&self) -> &super::secondary_hold::SecondaryFrameHold {
        &self.secondary_hold
    }

    pub(crate) fn secondary_hold_mut(&mut self) -> &mut super::secondary_hold::SecondaryFrameHold {
        &mut self.secondary_hold
    }

    /// Count physical primary presentations that carried changed visible hardware
    /// cursor content or position, not metadata changes or speculative holds.
    pub(crate) fn note_primary_cursor_piggyback(
        &mut self,
        mode: OutputPresentationMode,
        previous: crate::native_output::presentation::plane::PresentedCursorState,
        current: crate::native_output::presentation::plane::PresentedCursorState,
    ) {
        use crate::native_output::presentation::plane::PresentedCursorDelivery;
        if mode.uses_vrr()
            && current.visible
            && current.delivery == PresentedCursorDelivery::Hardware
            && (!previous.visible
                || previous.delivery != current.delivery
                || previous.output_position != current.output_position
                || previous.hotspot != current.hotspot
                || previous.framebuffer_id != current.framebuffer_id
                || previous.image_generation != current.image_generation)
        {
            self.counters.vrr_cursor_piggybacks =
                self.counters.vrr_cursor_piggybacks.saturating_add(1);
        }
    }

    /// Records when the cursor change carried by a submitted cursor-only
    /// plane delta first became pending.
    pub(crate) fn note_cursor_plane_delta_submitted(&mut self, pending_since_ns: Option<u64>) {
        self.cursor_submitted_pending_since_ns = pending_since_ns;
    }

    /// Records the timing domain chosen for one composited frame. Frames whose
    /// output is not in steady AdaptiveSync are not VRR decisions.
    pub(crate) fn note_composited_reservation(
        &mut self,
        outcome: Result<(), VariableReservationFallback>,
    ) {
        match outcome {
            Ok(()) => self.counters.vrr_window_opportunities += 1,
            Err(VariableReservationFallback::NotAdaptiveSync) => {}
            Err(fallback) => {
                self.counters.vrr_fixed_fallback_reservations += 1;
                self.last_fixed_fallback = Some(fallback);
            }
        }
    }

    #[cfg(test)]
    fn observe_present(&mut self, observation: VrrPresentObservation) {
        self.observe_scheduler_present(observation);
        self.observe_floor_diagnostics(observation);
    }

    /// Confirmed presentation bookkeeping, independent of trace enablement.
    pub(crate) fn observe_scheduler_present(&mut self, observation: VrrPresentObservation) {
        self.observe_scheduler_present_with_content(observation, None);
    }

    pub(crate) fn observe_scheduler_present_with_content(
        &mut self, observation: VrrPresentObservation, owner_content: Option<u64>,
    ) {
        let now = observation.presented_at_ns;
        let vrr_active = observation.confirmed_mode.uses_vrr();
        let availability = self.update_refresh_control(
            observation.output_generation, observation.capabilities.control,
            observation.capabilities.generation_rejected, now,
        );
        let control_transaction_qualified = self.refresh_transaction_qualified(observation)
            && self.owner_transaction_qualified(observation);
        // Only bounded, forward observations may train or anchor the scheduler.
        // Transaction/cursor settlement must still happen for an uncertain event.
        let valid_time = observation.physical_qualified
            && observation.timestamp_uncertainty_ns.is_some()
            && self
                .last_physical_present_ns
                .is_none_or(|previous| now > previous);
        self.floor_transition.observe(
            observation,self.nominal_shortest_ns,self.nominal_longest_ns,
            valid_time && control_transaction_qualified && observation.capabilities.relevant(),
        );
        // Train only on a new, confirmed presentation of owner content.
        // The frozen submitted frame, not the current live scene, supplies
        // the sequence. Cursor/overlay-only presents cannot inflate cadence.
        if self.fullscreen_guard_root().is_some()
            && observation.kind == VrrPresentKind::Primary
        {
            if valid_time && control_transaction_qualified && observation.capabilities.relevant()
                && observation.timestamp_uncertainty_ns.is_some_and(|ns| ns <= 100_000)
                && let (Some(shortest), Some(floor)) = (self.nominal_shortest_ns, self.nominal_longest_ns)
            {
                if let Some(sequence) = owner_content
                    && self.fullscreen_guard_last_content.is_none_or(|last| sequence > last)
                {
                    self.fullscreen_guard_last_content = Some(sequence);
                    // The old floor detector can include secondary frames;
                    // this guard detects crossings in its own owner evidence.
                    self.fullscreen_guard.observe(now, vrr_active, shortest, floor, false);
                }
            } else {
                self.fullscreen_guard.break_training();
            }
        }
        // Do not preserve an armed speculative wake over a proven transition.
        if self.floor_transition_unstable(now) || self.fullscreen_guard.blocked() {
            self.overlap_wake = None;
        }
        // The overlap gate needs contiguous near-ceiling physical primary
        // evidence, not just a recent history that may include fixed/async
        // presentations, cursor flips, or unknown timestamp quality.
        if valid_time
            && availability.available()
            && observation.capabilities.relevant()
            && control_transaction_qualified
            && observation.kind == VrrPresentKind::Primary
            && observation.confirmed_mode == OutputPresentationMode::AdaptiveSync
            && observation
                .timestamp_uncertainty_ns
                .is_some_and(|ns| ns <= 100_000)
        {
            self.overlap_primary_streak =
                if self.overlap_generation == Some(observation.output_generation) {
                    self.overlap_primary_streak.saturating_add(1).min(5)
                } else {
                    1
                };
            self.overlap_generation = Some(observation.output_generation);
        } else {
            self.overlap_primary_streak = 0;
            self.overlap_generation = None;
        }
        if valid_time {
            if !self.physical_interval_interrupted
                && let Some(previous) = self.last_physical_present_ns
            {
                self.recent_physical_intervals.push(now - previous);
            }
            self.physical_interval_interrupted = false;
            self.last_physical_present_ns = Some(now);
            self.recent_presents_ns.rotate_left(1);
            self.recent_presents_ns[RECENT_PRESENTS - 1] = Some(now);
        } else {
            // Keep the last qualified anchor for monotonicity and late-anchor
            // evidence, but never train an interval across a rejected event.
            self.physical_interval_interrupted = true;
            self.recent_physical_intervals.clear();
        }
        if self.desktop_generation != Some(observation.output_generation) {
            self.reset_desktop_gate();
            self.desktop_generation = Some(observation.output_generation);
        }
        let desktop_qualified = valid_time
            && control_transaction_qualified
            && self.desktop_transaction_qualified(observation)
            && observation
                .timestamp_uncertainty_ns
                .is_some_and(|ns| ns <= 100_000)
            && observation.capabilities.policy == VrrPolicy::On
            && observation.capabilities.relevant();
        // Closed: content cadence from primary completions only.
        // Open: consecutive physical pageflip intervals, including cursor.
        // No cursor completion may open a closed gate.
        if desktop_qualified
            && (observation.kind == VrrPresentKind::Primary
                || (self.desktop_gate.open() && vrr_active))
        {
            if let Some(refresh_ns) = self.shortest_interval_ns() {
                match self.desktop_gate.observe_qualified(
                    now,
                    vrr_active,
                    refresh_ns,
                    self.nominal_longest_ns,
                ) {
                    Some(false) => {
                        self.counters.vrr_idle_fixed_fallback_entries += 1;
                        if matches!(
                            self.desktop_gate.last_close_reason,
                            Some(
                                GateCloseReason::RepeatedSwing
                                    | GateCloseReason::PeriodicSwing
                                    | GateCloseReason::RecurrentRateChanges
                                    | GateCloseReason::SparsePhysicalSwings
                            )
                        ) {
                            self.counters.vrr_predictive_fallback_entries += 1;
                        }
                    }
                    Some(true) => self.counters.vrr_idle_fixed_fallback_exits += 1,
                    None => {}
                }
            }
        } else if !desktop_qualified || self.desktop_gate.open() {
            // A rejected cursor can invalidate open physical evidence; a
            // qualified fixed cursor must not disrupt primary training.
            if observation.kind == VrrPresentKind::Primary || self.desktop_gate.open() {
                self.desktop_gate.break_training();
            }
        }
        if desktop_qualified && self.desktop_gate.open()
            && observation.kind == VrrPresentKind::Primary
            && observation.confirmed_mode == OutputPresentationMode::AdaptiveSync
            && self.desktop_gate.settle_remaining == 0
            && self.floor_transition_unstable(now)
        {
            self.desktop_gate.close(now, GateCloseReason::RepeatedFloorCrossings);
            self.counters.vrr_idle_fixed_fallback_entries += 1;
            self.counters.vrr_predictive_fallback_entries += 1;
            self.counters.vrr_floor_transition_fallback_entries += 1;
        }
        match observation.kind {
            VrrPresentKind::Primary => {
                if !valid_time {
                    // Fail closed, but do not erase a previously earned cooldown.
                    self.desktop_gate.open = false;
                    self.desktop_gate.stable_evidence_ns = 0;
                    self.desktop_gate.break_training();
                    self.last_primary_present_ns = None;
                    self.recent_content_intervals.clear();
                }
                if valid_time {
                    if let Some(previous) = self.last_primary_present_ns {
                        self.recent_content_intervals.push(now - previous);
                    }
                    self.last_primary_present_ns = Some(now);
                }
                self.quiescent_since_ns = None;
                if self
                    .last_confirmed_vrr
                    .is_some_and(|previous| previous != vrr_active)
                {
                    self.counters.vrr_state_transitions += 1;
                }
                self.last_confirmed_vrr = Some(vrr_active);
            }
            VrrPresentKind::CursorOnly => {
                let pending_since = self.cursor_submitted_pending_since_ns.take();
                if valid_time {
                    self.last_cursor_present_ns = Some(now);
                }
                self.last_cursor_age_ns = pending_since
                    .filter(|_| valid_time)
                    .map(|since| now.saturating_sub(since));
                if self.quiescent_since_ns.is_none() {
                    self.quiescent_since_ns = self.last_primary_present_ns;
                }
                if vrr_active {
                    self.counters.vrr_cursor_intermediate_updates += 1;
                }
            }
        }
    }

    fn reset_floor_evidence(&mut self) {
        self.last_observation = None;
        self.last_pageflip_evidence = VrrPageflipEvidence::default();
        self.last_primary_observation = None;
        self.primary_gap_below_floor = false;
        self.primary_long_gap = false;
        self.primary_below_floor_streak = 0;
    }

    /// Trace-only evidence, never used by scheduler or KMS admission.
    pub(crate) fn observe_floor_diagnostics(&mut self, observation: VrrPresentObservation) {
        if !observation.capabilities.relevant() || !self.refresh_transaction_qualified(observation)
            || !self.owner_transaction_qualified(observation) {
            self.reset_floor_evidence();
            return;
        }
        if self
            .last_observation
            .is_some_and(|prev| prev.output_generation != observation.output_generation)
        {
            self.reset_floor_evidence();
        }
        if !observation.physical_qualified {
            self.reset_floor_evidence();
            self.last_pageflip_evidence.floor = VrrFloorEvidence::PhysicalUnqualified;
            return;
        }
        let previous = self.last_observation;
        let evidence = VrrPageflipEvidence::classify(
            previous,
            observation,
            self.nominal_shortest_ns,
            self.nominal_longest_ns,
        );
        self.last_pageflip_evidence = evidence;
        self.primary_gap_below_floor = false;
        self.primary_long_gap = false;
        if previous.is_some_and(|prev| observation.presented_at_ns <= prev.presented_at_ns)
            || observation
                .timestamp_uncertainty_ns
                .is_none_or(|u| u > VRR_FLOOR_TOLERANCE_NS)
        {
            self.reset_floor_evidence();
            self.last_pageflip_evidence = if observation
                .timestamp_uncertainty_ns
                .is_none_or(|u| u > VRR_FLOOR_TOLERANCE_NS)
            {
                VrrPageflipEvidence {
                    floor: VrrFloorEvidence::TimestampUncertain,
                    ..evidence
                }
            } else {
                evidence
            };
            return;
        }
        self.last_observation = Some(observation);
        if observation.confirmed_mode != OutputPresentationMode::AdaptiveSync {
            self.last_primary_observation = None;
            self.primary_below_floor_streak = 0;
            return;
        }
        if evidence.floor == VrrFloorEvidence::LongGap {
            self.counters.vrr_long_gap_events = self.counters.vrr_long_gap_events.saturating_add(1);
        }
        if evidence.floor == VrrFloorEvidence::AboveCeiling {
            self.counters.vrr_above_ceiling_events =
                self.counters.vrr_above_ceiling_events.saturating_add(1);
        }
        if evidence.floor.below_floor() {
            self.counters.vrr_range_floor_events =
                self.counters.vrr_range_floor_events.saturating_add(1);
        }
        if evidence.floor == VrrFloorEvidence::BelowFloorMultipleSequencesInRange {
            self.counters.vrr_floor_multi_sequence_events = self
                .counters
                .vrr_floor_multi_sequence_events
                .saturating_add(1);
        }
        if observation.kind == VrrPresentKind::Primary {
            let primary = VrrPageflipEvidence::classify(
                self.last_primary_observation,
                observation,
                self.nominal_shortest_ns,
                self.nominal_longest_ns,
            );
            self.last_primary_observation = Some(observation);
            self.primary_gap_below_floor = primary.floor.below_floor();
            self.primary_long_gap = primary.floor == VrrFloorEvidence::LongGap;
            if self.primary_long_gap {
                self.counters.vrr_primary_long_gap_events =
                    self.counters.vrr_primary_long_gap_events.saturating_add(1);
            }
            if self.primary_gap_below_floor {
                self.counters.vrr_primary_below_floor_events = self
                    .counters
                    .vrr_primary_below_floor_events
                    .saturating_add(1);
                self.primary_below_floor_streak = self.primary_below_floor_streak.saturating_add(1);
                if self.primary_below_floor_streak >= 4 {
                    self.counters.vrr_primary_sustained_below_floor_events = self
                        .counters
                        .vrr_primary_sustained_below_floor_events
                        .saturating_add(1);
                }
            } else {
                self.primary_below_floor_streak = 0;
            }
        }
    }

    /// Explains the most recent presentation's VRR state.
    fn reason(observation: &VrrPresentObservation) -> &'static str {
        let capabilities = observation.capabilities;
        if matches!(capabilities.policy, VrrPolicy::Off) {
            "policy_disabled"
        } else if !capabilities.availability().available() {
            capabilities.availability().as_str()
        } else if observation.confirmed_mode.uses_vrr() {
            "adaptive_sync_confirmed"
        } else {
            // Per-decision blockers are in native.output_presentation_policy.
            "fixed_vsync_confirmed"
        }
    }

    pub(crate) fn trace_fields(
        &self,
        output_id: u64,
        observation: &VrrPresentObservation,
    ) -> Vec<NativePerfField> {
        let longest = self.longest_interval_ns();
        let evidence = self.last_pageflip_evidence;
        let counters = self.counters;
        vec![
            NativePerfField::u64("output_id", output_id),
            NativePerfField::u64("output_generation", observation.output_generation),
            NativePerfField::str(
                "configured_policy",
                observation.capabilities.policy.as_str(),
            ),
            NativePerfField::str("effective_mode", observation.confirmed_mode.as_str()),
            NativePerfField::str("refresh_control_method", observation.capabilities.control.method().as_str()),
            NativePerfField::str("refresh_control_availability", observation.capabilities.availability().as_str()),
            NativePerfField::bool("passive_vrr_supported", observation.capabilities.control.passive_signalling_supported()),
            NativePerfField::bool(
                "vrr_connector_capable",
                observation.capabilities.control.connector_vrr,
            ),
            NativePerfField::bool(
                "vrr_crtc_property_available",
                observation.capabilities.control.crtc_vrr,
            ),
            NativePerfField::u64("min_hz", self.range.min_hz.map_or(0, u64::from)),
            NativePerfField::u64("max_millihz", u64::from(self.range.max_millihz)),
            NativePerfField::u64(
                "edid_max_millihz",
                self.range.edid_max_millihz.map_or(0, u64::from),
            ),
            NativePerfField::u64(
                "nominal_shortest_interval_ns",
                self.nominal_shortest_ns.unwrap_or(0),
            ),
            NativePerfField::str("range_source", self.range.source.as_str()),
            NativePerfField::u64(
                "last_physical_interval_ns",
                self.recent_physical_intervals.last().unwrap_or(0),
            ),
            NativePerfField::u64(
                "content_interval_estimate_ns",
                self.recent_content_intervals.median().unwrap_or(0),
            ),
            NativePerfField::u64(
                "recent_physical_min_ns",
                self.recent_physical_intervals.iter().min().unwrap_or(0),
            ),
            NativePerfField::u64(
                "recent_physical_max_ns",
                self.recent_physical_intervals.iter().max().unwrap_or(0),
            ),
            NativePerfField::u64(
                "shortest_interval_ns",
                self.shortest_interval_ns().unwrap_or(0),
            ),
            NativePerfField::u64("longest_interval_ns", longest.unwrap_or(0)),
            NativePerfField::u64("presented_at_ns", observation.presented_at_ns),
            NativePerfField::u64(
                "last_primary_present_ns",
                self.last_primary_present_ns.unwrap_or(0),
            ),
            NativePerfField::u64(
                "last_cursor_present_ns",
                self.last_cursor_present_ns.unwrap_or(0),
            ),
            NativePerfField::u64("quiescent_since_ns", self.quiescent_since_ns.unwrap_or(0)),
            NativePerfField::u64("cursor_age_ns", self.last_cursor_age_ns.unwrap_or(0)),
            NativePerfField::str(
                "desktop_cadence_gate",
                if self.desktop_gate.open() {
                    "open"
                } else {
                    "closed"
                },
            ),
            NativePerfField::bool("desktop_cadence_context", self.desktop_context),
            NativePerfField::bool("fullscreen_antiflicker_enabled", self.fullscreen_guard.enabled()),
            NativePerfField::bool("fullscreen_antiflicker_stable_low", self.fullscreen_guard.stable_low_enabled()),
            NativePerfField::bool("fullscreen_antiflicker_blocked", self.fullscreen_guard.blocked()),
            NativePerfField::str("fullscreen_antiflicker_reason", self.fullscreen_guard.reason()),
            NativePerfField::u64("fullscreen_antiflicker_entries", self.fullscreen_guard.entries),
            NativePerfField::u64("fullscreen_antiflicker_recoveries", self.fullscreen_guard.recoveries),
            NativePerfField::u64("fullscreen_antiflicker_cooldown_until_ns", self.fullscreen_guard.cooldown_until_ns()),
            NativePerfField::bool(
                "vrr_predictive_governor",
                self.desktop_gate.predictive_enabled,
            ),
            NativePerfField::u64(
                "vrr_predicted_interval_ns",
                self.desktop_gate.predicted_interval_ns.unwrap_or(0),
            ),
            NativePerfField::str(
                "vrr_gate_last_close_reason",
                self.desktop_gate
                    .last_close_reason
                    .map_or("none", GateCloseReason::as_str),
            ),
            NativePerfField::u64(
                "vrr_predictive_fallback_entries",
                counters.vrr_predictive_fallback_entries,
            ),
            NativePerfField::u64(
                "vrr_gate_confidence_score",
                u64::from(self.desktop_gate.confidence),
            ),
            NativePerfField::u64("vrr_gate_median_ns", self.desktop_gate.estimate.median_ns),
            NativePerfField::u64("vrr_gate_mad_ns", self.desktop_gate.estimate.mad_ns),
            NativePerfField::u64("vrr_gate_fast_ewma_ns", self.desktop_gate.estimate.fast_ns),
            NativePerfField::u64("vrr_gate_slow_ewma_ns", self.desktop_gate.estimate.slow_ns),
            NativePerfField::u64(
                "vrr_gate_stable_evidence_ns",
                self.desktop_gate.stable_evidence_ns,
            ),
            NativePerfField::u64(
                "vrr_gate_qualified_samples",
                self.desktop_gate.quality_bits.count_ones() as u64,
            ),
            NativePerfField::u64(
                "vrr_gate_quality_window",
                self.desktop_gate.quality_count as u64,
            ),
            NativePerfField::u64(
                "vrr_gate_rate_transitions",
                self.desktop_gate.rate_transitions.count as u64,
            ),
            NativePerfField::u64(
                "vrr_gate_rate_reversals",
                self.desktop_gate.rate_transitions.reversals() as u64,
            ),
            NativePerfField::str(
                "vrr_gate_rate_direction",
                self.desktop_gate.rate_transitions.direction.map_or("unknown", RateDirection::as_str),
            ),
            NativePerfField::bool("primary_pending", observation.primary_pending),
            NativePerfField::bool("cursor_pending", observation.cursor_pending),
            // Compatibility field: there is no compositor pulse service.
            NativePerfField::bool("service_due", false),
            NativePerfField::u64("pageflip_interval_ns", evidence.interval_ns.unwrap_or(0)),
            NativePerfField::u64("raw_vblank_sequence", u64::from(observation.raw_sequence)),
            NativePerfField::u64(
                "raw_vblank_sequence_delta",
                evidence.sequence_delta.map_or(0, u64::from),
            ),
            NativePerfField::bool(
                "pageflip_gap_exceeds_vrr_floor",
                evidence.floor.below_floor(),
            ),
            NativePerfField::bool(
                "primary_gap_exceeds_vrr_floor",
                self.primary_gap_below_floor,
            ),
            NativePerfField::str("vrr_floor_evidence", evidence.floor.as_str()),
            NativePerfField::str("vrr_floor_transition_band", self.floor_transition.last_band.as_str()),
            NativePerfField::str("vrr_floor_stable_side", self.floor_transition.stable_side.as_str()),
            NativePerfField::u64("vrr_floor_recent_crossings", self.floor_transition.recent_crossings(observation.presented_at_ns) as u64),
            NativePerfField::bool("vrr_floor_transition_guard", self.floor_transition_unstable(observation.presented_at_ns)),
            NativePerfField::u64("vrr_floor_transition_fallback_entries", counters.vrr_floor_transition_fallback_entries),
            NativePerfField::u64(
                "vrr_above_ceiling_events",
                counters.vrr_above_ceiling_events,
            ),
            NativePerfField::bool("primary_long_gap", self.primary_long_gap),
            NativePerfField::u64(
                "primary_below_floor_streak",
                u64::from(self.primary_below_floor_streak),
            ),
            NativePerfField::bool(
                "timestamp_uncertainty_bounded",
                observation.timestamp_uncertainty_ns.is_some(),
            ),
            NativePerfField::bool("physical_qualified", observation.physical_qualified),
            NativePerfField::u64(
                "timestamp_uncertainty_ns",
                observation.timestamp_uncertainty_ns.unwrap_or(0),
            ),
            NativePerfField::u64("vrr_long_gap_events", counters.vrr_long_gap_events),
            NativePerfField::u64(
                "vrr_primary_long_gap_events",
                counters.vrr_primary_long_gap_events,
            ),
            NativePerfField::u64(
                "vrr_primary_sustained_below_floor_events",
                counters.vrr_primary_sustained_below_floor_events,
            ),
            NativePerfField::str("action", observation.kind.action()),
            NativePerfField::str("reason", Self::reason(observation)),
            NativePerfField::u64(
                "vrr_window_opportunities",
                counters.vrr_window_opportunities,
            ),
            NativePerfField::u64(
                "vrr_fixed_fallback_reservations",
                counters.vrr_fixed_fallback_reservations,
            ),
            NativePerfField::str(
                "last_fixed_fallback",
                self.last_fixed_fallback
                    .map_or("none", VariableReservationFallback::as_str),
            ),
            NativePerfField::u64("vrr_cursor_piggybacks", counters.vrr_cursor_piggybacks),
            NativePerfField::u64(
                "vrr_cursor_intermediate_updates",
                counters.vrr_cursor_intermediate_updates,
            ),
            NativePerfField::u64(
                "vrr_service_pulses_attempted",
                counters.vrr_service_pulses_attempted,
            ),
            NativePerfField::u64(
                "vrr_service_pulses_confirmed",
                counters.vrr_service_pulses_confirmed,
            ),
            NativePerfField::u64(
                "vrr_service_pulses_noop_or_rejected",
                counters.vrr_service_pulses_noop_or_rejected,
            ),
            NativePerfField::u64(
                "vrr_idle_fixed_fallback_entries",
                counters.vrr_idle_fixed_fallback_entries,
            ),
            NativePerfField::u64(
                "vrr_idle_fixed_fallback_exits",
                counters.vrr_idle_fixed_fallback_exits,
            ),
            NativePerfField::u64("vrr_state_transitions", counters.vrr_state_transitions),
            NativePerfField::u64("vrr_range_floor_events", counters.vrr_range_floor_events),
            NativePerfField::u64(
                "vrr_floor_multi_sequence_events",
                counters.vrr_floor_multi_sequence_events,
            ),
            NativePerfField::u64(
                "vrr_primary_below_floor_events",
                counters.vrr_primary_below_floor_events,
            ),
        ]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const VRR_CAPABLE: VrrCapabilities = VrrCapabilities {
        policy: VrrPolicy::Auto,
        control: RefreshControlCapabilities { connector_vrr:true, crtc_vrr:true, passive_connector:false, passive_crtc:false },
        generation_rejected: false,
    };

    #[test]
    fn vrr_piggyback_counts_visual_changes_not_coupling_metadata() {
        use crate::native_output::presentation::plane::{
            CursorCoupling, PresentedCursorDelivery, PresentedCursorState,
        };
        let mut recorder = VrrCadenceRecorder::new(VrrRange::discover(165_000, None, None));
        let previous = PresentedCursorState {
            visible: true,
            delivery: PresentedCursorDelivery::Hardware,
            framebuffer_id: Some(1),
            ..PresentedCursorState::hidden()
        };
        let mut next = PresentedCursorState {
            coupling: CursorCoupling::IndependentPlane,
            ..previous
        };
        recorder.note_primary_cursor_piggyback(
            OutputPresentationMode::AdaptiveSync,
            previous,
            next,
        );
        assert_eq!(recorder.counters.vrr_cursor_piggybacks, 0);
        next.output_position.x += 1;
        recorder.note_primary_cursor_piggyback(OutputPresentationMode::Vsync, previous, next);
        assert_eq!(recorder.counters.vrr_cursor_piggybacks, 0);
        recorder.note_primary_cursor_piggyback(
            OutputPresentationMode::AdaptiveSync,
            previous,
            next,
        );
        assert_eq!(recorder.counters.vrr_cursor_piggybacks, 1);
    }

    fn present(
        kind: VrrPresentKind,
        presented_at_ns: u64,
        confirmed_mode: OutputPresentationMode,
    ) -> VrrPresentObservation {
        VrrPresentObservation {
            kind,
            presented_at_ns,
            raw_sequence: 0,
            timestamp_uncertainty_ns: Some(0),
            physical_qualified: true,
            confirmed_mode,
            capabilities: VRR_CAPABLE,
            output_generation: 1,
            transaction_created_ns: Some(presented_at_ns),
            primary_pending: false,
            cursor_pending: false,
        }
    }

    #[test]
    fn stable_low_policy_survives_output_and_policy_reset() {
        let range = VrrRange::discover(165_000, None, Some(48));
        for enabled in [false, true] {
            let mut r = VrrCadenceRecorder::with_fullscreen_guard(range, true);
            r.fullscreen_guard.allow_stable_low(enabled);
            r.reset_for_output_or_policy(None);
            assert_eq!(r.fullscreen_guard.stable_low_enabled(), enabled);
            r.reset_for_output_or_policy(Some(VrrRange::discover(120_000, None, Some(48))));
            assert_eq!(r.fullscreen_guard.stable_low_enabled(), enabled);
        }
    }

    #[test]
    fn stable_low_owner_cadence_keeps_vrr_with_cursor_updates() {
        let mut r = VrrCadenceRecorder::with_fullscreen_guard(
            VrrRange::discover(165_000, None, Some(48)), true);
        r.fullscreen_guard.allow_stable_low(true);
        let mut now = 1_000_000_000;
        r.update_cadence_owner_context(VrrPolicy::Auto, Some(42), (1, 1), now);
        r.set_desktop_context(false, now);
        for sequence in 1..=100 {
            now += 20_000_000;
            r.observe_scheduler_present(present(VrrPresentKind::CursorOnly, now, OutputPresentationMode::AdaptiveSync));
            now += 20_000_000;
            r.observe_scheduler_present_with_content(present(VrrPresentKind::Primary, now, OutputPresentationMode::AdaptiveSync), Some(sequence));
        }
        assert!(!r.presentation_cadence_unstable());
        assert_eq!(r.fullscreen_guard.entries, 0);
    }

    #[test]
    fn fullscreen_guard_recorder_uses_qualified_primary_cadence_and_recovers() {
        let mut r = VrrCadenceRecorder::with_fullscreen_guard(
            VrrRange::discover(165_000, None, Some(48)), true);
        let mut now = 1_000_000_000;
        r.update_cadence_owner_context(VrrPolicy::Auto, Some(42), (1, 1), now);
        r.set_desktop_context(false, now);
        assert!(!r.presentation_cadence_unstable());
        for _ in 0..30 {
            now += 12_000_000;
            r.observe_scheduler_present(present(VrrPresentKind::CursorOnly, now, OutputPresentationMode::AdaptiveSync));
            now += 12_000_000;
            r.observe_scheduler_present_with_content(present(VrrPresentKind::Primary, now, OutputPresentationMode::AdaptiveSync), Some(now));
        }
        assert!(r.presentation_cadence_unstable());
        assert_eq!(VrrPolicy::Auto.cadence_blocker(true, r.presentation_cadence_unstable()),
            Some(oblivion_one::compositor::VrrBlocker::UnstableCadence));
        for _ in 0..500 {
            now += 10_000_000;
            r.observe_scheduler_present_with_content(present(VrrPresentKind::Primary, now, OutputPresentationMode::Vsync), Some(now));
        }
        assert!(!r.presentation_cadence_unstable());
        assert_eq!((r.fullscreen_guard.entries, r.fullscreen_guard.recoveries), (1, 1));
    }

    #[test]
    fn fullscreen_guard_never_trains_old_owner_transactions_or_carries_latch() {
        let mut r = VrrCadenceRecorder::with_fullscreen_guard(
            VrrRange::discover(165_000, None, Some(48)), true);
        let mut now = 1_000_000_000;
        r.update_cadence_owner_context(VrrPolicy::Auto, Some(42), (1, 1), now);
        for _ in 0..30 {
            now += 24_000_000;
            let mut o = present(VrrPresentKind::Primary, now, OutputPresentationMode::AdaptiveSync);
            o.transaction_created_ns = Some(1);
            r.observe_scheduler_present_with_content(o, Some(now));
        }
        assert!(!r.presentation_cadence_unstable());
        for _ in 0..30 {
            now += 24_000_000;
            r.observe_scheduler_present_with_content(present(VrrPresentKind::Primary, now, OutputPresentationMode::AdaptiveSync), Some(now));
        }
        assert!(r.presentation_cadence_unstable());
        r.update_cadence_owner_context(VrrPolicy::Auto, Some(43), (1, 2), now);
        assert!(!r.presentation_cadence_unstable());
        assert_eq!(r.fullscreen_guard.entries, 1);
    }

    #[test]
    fn fullscreen_guard_ignores_secondary_only_presents_and_preserves_same_root_latch() {
        let mut r = VrrCadenceRecorder::with_fullscreen_guard(
            VrrRange::discover(165_000, None, Some(48)), true);
        let mut now = 1_000_000_000;
        r.update_cadence_owner_context(VrrPolicy::Auto, Some(42), (1, 1), now);
        for sequence in 1..=30 {
            for _ in 0..2 {
                now += 8_000_000;
                r.observe_scheduler_present_with_content(present(VrrPresentKind::Primary, now, OutputPresentationMode::AdaptiveSync), Some(sequence-1));
            }
            now += 8_000_000;
            r.observe_scheduler_present_with_content(present(VrrPresentKind::Primary, now, OutputPresentationMode::AdaptiveSync), Some(sequence));
        }
        assert!(r.presentation_cadence_unstable());
        r.update_cadence_owner_context(VrrPolicy::Auto, Some(42), (1, 2), now);
        assert!(r.presentation_cadence_unstable());
        r.update_cadence_owner_context(VrrPolicy::Auto, None, (1, 3), now+1);
        r.update_cadence_owner_context(VrrPolicy::Auto, Some(42), (1, 4), now+2);
        assert!(r.presentation_cadence_unstable());
        r.update_cadence_owner_context(VrrPolicy::Auto, Some(43), (1, 5), now+3);
        assert!(!r.presentation_cadence_unstable());
    }

    #[test]
    fn fullscreen_guard_grace_begins_at_owner_loss_even_without_new_content() {
        let mut r = VrrCadenceRecorder::with_fullscreen_guard(
            VrrRange::discover(165_000, None, Some(48)), true);
        let mut now = 1_000_000_000;
        r.update_cadence_owner_context(VrrPolicy::Auto, Some(42), (1, 1), now);
        for _ in 0..30 {
            now += 24_000_000;
            r.observe_scheduler_present_with_content(
                present(VrrPresentKind::Primary, now, OutputPresentationMode::AdaptiveSync),
                Some(now),
            );
        }
        assert!(r.presentation_cadence_unstable());
        // A semantic epoch change clears samples but preserves the latch.
        r.update_cadence_owner_context(VrrPolicy::Auto, Some(42), (1, 2), now);
        now += 6_000_000_000;
        r.update_cadence_owner_context(VrrPolicy::Auto, None, (1, 3), now);
        r.update_cadence_owner_context(VrrPolicy::Auto, Some(42), (1, 4), now + 1);
        assert!(r.presentation_cadence_unstable());

        // Dormant desktop epochs must not extend the grace indefinitely.
        r.update_cadence_owner_context(VrrPolicy::Auto, None, (1, 5), now + 2);
        r.update_cadence_owner_context(VrrPolicy::Auto, None, (1, 6), now + 4_000_000_000);
        r.update_cadence_owner_context(VrrPolicy::Auto, Some(42), (1, 7), now + 6_000_000_000);
        assert!(!r.presentation_cadence_unstable());
    }

    #[test]
    fn vrr_overlap_wake_is_one_shot_and_predecessor_scoped() {
        let mut r=VrrCadenceRecorder::new(VrrRange::discover(165_000,None,Some(48)));
        r.arm_overlap_wake(1,100,10);
        assert_eq!(r.overlap_wake_ns(1,10),Some(100));
        assert_eq!(r.overlap_wake_ns(2,10),None);
        r.begin_overlap_cycle(50);
        r.arm_overlap_wake(1,100,50);
        assert_eq!(r.overlap_wake_ns(1,50),Some(100));
        assert_eq!(r.overlap_wake_ns(1,100),Some(100));
        assert_eq!(r.overlap_wake_ns(1,101),Some(101));
        r.begin_overlap_cycle(101);
        r.arm_overlap_wake(1,120,101);
        assert_eq!(r.overlap_wake_ns(1,100),None);
        r.arm_overlap_wake(2,150,100);
        assert_eq!(r.overlap_wake_ns(2,100),Some(150));
    }

    #[test]
    fn overlap_physical_evidence_requires_contiguous_bounded_adaptive_primaries() {
        let mut recorder = VrrCadenceRecorder::new(VrrRange::discover(165_000, None, None));
        let period = 6_060_606;
        let start = 1_000_000_000;
        for i in 0..4 {
            recorder.observe_scheduler_present(present(
                VrrPresentKind::Primary,
                start + i * period,
                OutputPresentationMode::AdaptiveSync,
            ));
        }
        assert_eq!(
            recorder.overlap_upper_interval_ns(start + 3 * period, period),
            None
        );
        let anchor = start + 4 * period + 40_000;
        recorder.observe_scheduler_present(present(
            VrrPresentKind::Primary,
            anchor,
            OutputPresentationMode::AdaptiveSync,
        ));
        assert_eq!(
            recorder.overlap_upper_interval_ns(anchor, period),
            Some(period + 40_000)
        );
        assert_eq!(recorder.overlap_upper_interval_ns(anchor - 1, period), None);
        recorder.observe_scheduler_present(present(
            VrrPresentKind::CursorOnly,
            anchor + period,
            OutputPresentationMode::AdaptiveSync,
        ));
        assert_eq!(recorder.overlap_upper_interval_ns(anchor, period), None);
        for i in 2..7 {
            recorder.observe_scheduler_present(present(
                VrrPresentKind::Primary,
                anchor + i * period,
                OutputPresentationMode::AdaptiveSync,
            ));
        }
        let next = anchor + 6 * period;
        assert_eq!(
            recorder.overlap_upper_interval_ns(next, period),
            Some(period)
        );
        let mut uncertain = present(
            VrrPresentKind::Primary,
            next + period,
            OutputPresentationMode::AdaptiveSync,
        );
        uncertain.timestamp_uncertainty_ns = Some(100_001);
        recorder.observe_scheduler_present(uncertain);
        assert_eq!(
            recorder.overlap_upper_interval_ns(next + period, period),
            None
        );
        for i in 2..7 {
            recorder.observe_scheduler_present(present(
                VrrPresentKind::Primary,
                next + i * period,
                OutputPresentationMode::AdaptiveSync,
            ));
        }
        let newest = next + 6 * period;
        assert_eq!(
            recorder.overlap_upper_interval_ns(newest, period),
            Some(period)
        );
        let mut changed = present(
            VrrPresentKind::Primary,
            newest + period,
            OutputPresentationMode::AdaptiveSync,
        );
        changed.output_generation = 2;
        recorder.observe_scheduler_present(changed);
        assert_eq!(
            recorder.overlap_upper_interval_ns(newest + period, period),
            None
        );
    }

    fn field<'a>(fields: &'a [NativePerfField], key: &str) -> &'a str {
        fields
            .iter()
            .find(|field| field.key == key)
            .map(|field| field.value.as_str())
            .unwrap_or_else(|| panic!("missing field {key}"))
    }

    #[test]
    fn physical_and_content_intervals_are_tracked_separately() {
        let mut recorder = VrrCadenceRecorder::new(VrrRange::discover(165_000, None, None));
        let mode = OutputPresentationMode::AdaptiveSync;
        recorder.observe_present(present(VrrPresentKind::Primary, 1_000_000, mode));
        recorder.observe_present(present(VrrPresentKind::CursorOnly, 4_000_000, mode));
        recorder.observe_present(present(VrrPresentKind::Primary, 11_000_000, mode));

        let observation = present(VrrPresentKind::Primary, 11_000_000, mode);
        let fields = recorder.trace_fields(7, &observation);
        assert_eq!(field(&fields, "last_physical_interval_ns"), "7000000");
        assert_eq!(field(&fields, "content_interval_estimate_ns"), "10000000");
        assert_eq!(field(&fields, "recent_physical_min_ns"), "3000000");
        assert_eq!(field(&fields, "recent_physical_max_ns"), "7000000");
        assert_eq!(field(&fields, "shortest_interval_ns"), "6060606");
        assert_eq!(field(&fields, "longest_interval_ns"), "0");
        assert_eq!(field(&fields, "action"), "primary_present");
        assert_eq!(field(&fields, "reason"), "adaptive_sync_confirmed");
    }

    #[test]
    fn cursor_only_presents_mark_quiescence_and_count_intermediate_updates_under_vrr() {
        let mut recorder = VrrCadenceRecorder::new(VrrRange::discover(165_000, None, None));
        let vrr = OutputPresentationMode::AdaptiveSync;
        recorder.observe_present(present(VrrPresentKind::Primary, 1_000, vrr));
        recorder.observe_present(present(VrrPresentKind::CursorOnly, 2_000, vrr));
        recorder.observe_present(present(VrrPresentKind::CursorOnly, 3_000, vrr));
        assert_eq!(recorder.quiescent_since_ns, Some(1_000));
        assert_eq!(recorder.counters().vrr_cursor_intermediate_updates, 2);

        recorder.observe_present(present(
            VrrPresentKind::CursorOnly,
            4_000,
            OutputPresentationMode::Vsync,
        ));
        assert_eq!(recorder.counters().vrr_cursor_intermediate_updates, 2);

        recorder.observe_present(present(VrrPresentKind::Primary, 5_000, vrr));
        assert_eq!(recorder.quiescent_since_ns, None);
    }

    #[test]
    fn state_transitions_count_confirmed_vrr_changes_only() {
        let mut recorder = VrrCadenceRecorder::new(VrrRange::discover(60_000, None, None));
        let vsync = OutputPresentationMode::Vsync;
        let vrr = OutputPresentationMode::AdaptiveSync;
        recorder.observe_present(present(VrrPresentKind::Primary, 1, vsync));
        recorder.observe_present(present(VrrPresentKind::Primary, 2, vsync));
        recorder.observe_present(present(VrrPresentKind::Primary, 3, vrr));
        recorder.observe_present(present(
            VrrPresentKind::Primary,
            4,
            OutputPresentationMode::AdaptiveAsync,
        ));
        recorder.observe_present(present(VrrPresentKind::Primary, 5, vsync));
        assert_eq!(recorder.counters().vrr_state_transitions, 2);
    }

    #[test]
    fn floor_events_require_a_known_minimum_refresh() {
        let mut recorder = VrrCadenceRecorder::new(VrrRange::discover(165_000, None, None));
        let vrr = OutputPresentationMode::AdaptiveSync;
        recorder.observe_present(present(VrrPresentKind::Primary, 0, vrr));
        recorder.observe_present(present(VrrPresentKind::Primary, 100_000_000, vrr));
        assert_eq!(recorder.counters().vrr_range_floor_events, 0);

        let mut recorder = VrrCadenceRecorder::new(VrrRange::discover(165_000, None, Some(48)));
        recorder.observe_present(present(VrrPresentKind::Primary, 100_000_000, vrr));
        recorder.observe_present(present(VrrPresentKind::Primary, 200_000_000, vrr));
        assert_eq!(recorder.counters().vrr_range_floor_events, 1);
        let observation = present(VrrPresentKind::Primary, 200_000_000, vrr);
        let fields = recorder.trace_fields(1, &observation);
        assert_eq!(field(&fields, "service_due"), "false");
        assert_eq!(field(&fields, "pageflip_gap_exceeds_vrr_floor"), "true");
        assert_eq!(
            field(&fields, "vrr_floor_evidence"),
            "below_floor_unknown_sequence"
        );
    }

    #[test]
    fn vrr_floor_evidence_distinguishes_raw_sequence_observations() {
        let first = VrrPresentObservation {
            raw_sequence: 100,
            ..present(
                VrrPresentKind::Primary,
                1_000_000_000,
                OutputPresentationMode::AdaptiveSync,
            )
        };
        for (delta, expected) in [
            (0, VrrFloorEvidence::BelowFloorUnknownSequence),
            (1, VrrFloorEvidence::BelowFloorSingleSequence),
            (2, VrrFloorEvidence::BelowFloorMultipleSequencesInRange),
            (5, VrrFloorEvidence::BelowFloorMultipleSequencesInRange),
            (6, VrrFloorEvidence::BelowFloorSequenceOutsideRange),
        ] {
            let second = VrrPresentObservation {
                raw_sequence: first.raw_sequence + delta,
                presented_at_ns: first.presented_at_ns + 33_333_333,
                ..first
            };
            let mut recorder = VrrCadenceRecorder::new(VrrRange::discover(165_000, None, Some(48)));
            recorder.observe_present(first);
            recorder.observe_present(second);
            assert_eq!(recorder.last_pageflip_evidence.floor, expected);
            assert_eq!(recorder.counters().vrr_range_floor_events, 1);
            assert_eq!(recorder.counters().vrr_primary_below_floor_events, 1);
            assert_eq!(
                recorder.counters().vrr_floor_multi_sequence_events,
                u64::from(expected == VrrFloorEvidence::BelowFloorMultipleSequencesInRange)
            );
        }
    }

    #[test]
    fn vrr_range_crossings_distinguish_ceiling_floor_and_lfc_evidence() {
        let mut recorder = VrrCadenceRecorder::new(VrrRange::discover(165_000, None, Some(48)));
        let mut observation = VrrPresentObservation {
            raw_sequence: 100,
            ..present(
                VrrPresentKind::Primary,
                1_000_000_000,
                OutputPresentationMode::AdaptiveSync,
            )
        };
        recorder.observe_present(observation);
        for (interval, delta, expected) in [
            (6_060_606, 1, VrrFloorEvidence::AtOrAboveFloor),
            (5_000_000, 1, VrrFloorEvidence::AboveCeiling),
            (6_010_606, 1, VrrFloorEvidence::AtOrAboveFloor),
            (16_666_667, 1, VrrFloorEvidence::AtOrAboveFloor),
            (20_833_333, 1, VrrFloorEvidence::AtOrAboveFloor),
            (
                22_222_222,
                2,
                VrrFloorEvidence::BelowFloorMultipleSequencesInRange,
            ),
            (
                33_333_333,
                2,
                VrrFloorEvidence::BelowFloorMultipleSequencesInRange,
            ),
            (16_666_667, 1, VrrFloorEvidence::AtOrAboveFloor),
        ] {
            observation.presented_at_ns += interval;
            observation.raw_sequence += delta;
            recorder.observe_present(observation);
            assert_eq!(recorder.last_pageflip_evidence.floor, expected);
        }
        assert_eq!(recorder.counters().vrr_above_ceiling_events, 1);
        assert_eq!(recorder.counters().vrr_range_floor_events, 2);
        assert_eq!(recorder.counters().vrr_floor_multi_sequence_events, 2);
        assert_eq!(recorder.primary_below_floor_streak, 0);
    }

    #[test]
    fn vrr_floor_diagnostics_separate_cursor_gaps_from_primary_cadence() {
        let first = VrrPresentObservation {
            raw_sequence: 10,
            ..present(
                VrrPresentKind::Primary,
                1_000_000_000,
                OutputPresentationMode::AdaptiveSync,
            )
        };
        let mut recorder = VrrCadenceRecorder::new(VrrRange::discover(165_000, None, Some(48)));
        recorder.observe_present(first);
        recorder.observe_present(VrrPresentObservation {
            kind: VrrPresentKind::CursorOnly,
            raw_sequence: 11,
            presented_at_ns: first.presented_at_ns + 16_666_667,
            ..first
        });
        recorder.observe_present(VrrPresentObservation {
            raw_sequence: 12,
            presented_at_ns: first.presented_at_ns + 33_333_333,
            ..first
        });
        assert_eq!(recorder.counters().vrr_range_floor_events, 0);
        assert_eq!(recorder.counters().vrr_primary_below_floor_events, 1);
        assert!(recorder.primary_gap_below_floor);
    }

    #[test]
    fn vrr_floor_diagnostics_ignore_mode_transitions_generations_and_invalid_sequences() {
        let first = VrrPresentObservation {
            raw_sequence: 100,
            ..present(
                VrrPresentKind::Primary,
                1_000_000_000,
                OutputPresentationMode::AdaptiveSync,
            )
        };
        let mut recorder = VrrCadenceRecorder::new(VrrRange::discover(165_000, None, Some(48)));
        recorder.observe_present(first);
        recorder.observe_present(VrrPresentObservation {
            raw_sequence: 101,
            presented_at_ns: first.presented_at_ns + 20_834_000,
            ..first
        });
        assert_eq!(
            recorder.last_pageflip_evidence.floor,
            VrrFloorEvidence::AtOrAboveFloor
        );
        let next = VrrPresentObservation {
            raw_sequence: 102,
            presented_at_ns: first.presented_at_ns + 80_000_000,
            confirmed_mode: OutputPresentationMode::Vsync,
            ..first
        };
        recorder.observe_present(next);
        assert_eq!(
            recorder.last_pageflip_evidence.floor,
            VrrFloorEvidence::Unobserved
        );
        let next = VrrPresentObservation {
            raw_sequence: 103,
            presented_at_ns: next.presented_at_ns + 50_000_000,
            ..first
        };
        recorder.observe_present(next);
        assert_eq!(recorder.counters().vrr_range_floor_events, 0);
        let next = VrrPresentObservation {
            output_generation: 2,
            raw_sequence: 1,
            presented_at_ns: next.presented_at_ns + 50_000_000,
            ..first
        };
        recorder.observe_present(next);
        assert_eq!(
            recorder.last_pageflip_evidence.floor,
            VrrFloorEvidence::Unobserved
        );
        recorder.observe_present(VrrPresentObservation {
            raw_sequence: 2,
            presented_at_ns: next.presented_at_ns - 1,
            ..next
        });
        assert_eq!(
            recorder.last_pageflip_evidence.floor,
            VrrFloorEvidence::Unobserved
        );
        assert_eq!(recorder.counters().vrr_primary_below_floor_events, 0);
        assert_eq!(recorder.counters().vrr_range_floor_events, 0);
        let reset = VrrPresentObservation {
            raw_sequence: 3,
            ..next
        };
        let evidence = VrrPageflipEvidence::classify(
            Some(reset),
            VrrPresentObservation {
                raw_sequence: 1,
                presented_at_ns: reset.presented_at_ns + 33_333_333,
                ..reset
            },
            Some(6_060_606),
            Some(20_833_333),
        );
        assert_eq!(evidence.floor, VrrFloorEvidence::BelowFloorUnknownSequence);
        let before_wrap = VrrPresentObservation {
            raw_sequence: u32::MAX,
            ..next
        };
        let evidence = VrrPageflipEvidence::classify(
            Some(before_wrap),
            VrrPresentObservation {
                raw_sequence: 1,
                presented_at_ns: before_wrap.presented_at_ns + 33_333_333,
                ..before_wrap
            },
            Some(6_060_606),
            Some(20_833_333),
        );
        assert_eq!(evidence.sequence_delta, Some(2));
        assert_eq!(
            evidence.floor,
            VrrFloorEvidence::BelowFloorMultipleSequencesInRange
        );
    }

    #[test]
    fn vrr_diagnostics_distinguish_sustained_below_floor_and_long_gaps() {
        let mut recorder = VrrCadenceRecorder::new(VrrRange::discover(165_000, None, Some(48)));
        let mode = OutputPresentationMode::AdaptiveSync;
        for i in 0..5 {
            recorder.observe_present(present(
                VrrPresentKind::Primary,
                1_000_000_000 + i * 33_333_333,
                mode,
            ));
        }
        assert_eq!(recorder.primary_below_floor_streak, 4);
        assert_eq!(
            recorder.counters().vrr_primary_sustained_below_floor_events,
            1
        );
        recorder.observe_present(present(VrrPresentKind::Primary, 6_000_000_000, mode));
        assert_eq!(
            recorder.last_pageflip_evidence.floor,
            VrrFloorEvidence::LongGap
        );
        assert_eq!(recorder.primary_below_floor_streak, 0);
        assert_eq!(recorder.counters().vrr_long_gap_events, 1);
        assert_eq!(recorder.counters().vrr_primary_long_gap_events, 1);
        assert_eq!(recorder.counters().vrr_range_floor_events, 4);
    }

    #[test]
    fn vrr_diagnostics_are_optional_and_uncertain_clocks_do_not_train_scheduler() {
        let mut recorder = VrrCadenceRecorder::new(VrrRange::discover(165_000, None, Some(48)));
        let first = present(
            VrrPresentKind::Primary,
            1_000_000_000,
            OutputPresentationMode::AdaptiveSync,
        );
        let second = VrrPresentObservation {
            presented_at_ns: 1_033_333_333,
            ..first
        };
        recorder.observe_scheduler_present(first);
        recorder.observe_scheduler_present(second);
        assert_eq!(recorder.counters().vrr_range_floor_events, 0);
        assert_eq!(
            recorder.latest_present_before(u64::MAX),
            Some(second.presented_at_ns)
        );
        recorder.observe_floor_diagnostics(second);
        let uncertain = VrrPresentObservation {
            presented_at_ns: 9_000_000_000,
            timestamp_uncertainty_ns: None,
            ..second
        };
        recorder.observe_present(uncertain);
        assert_eq!(
            recorder.last_pageflip_evidence.floor,
            VrrFloorEvidence::TimestampUncertain
        );
        assert_eq!(
            recorder.latest_present_before(u64::MAX),
            Some(second.presented_at_ns)
        );
        recorder.observe_present(VrrPresentObservation {
            presented_at_ns: second.presented_at_ns + 33_333_333,
            ..second
        });
        assert_eq!(recorder.counters().vrr_range_floor_events, 0);
        assert_eq!(recorder.primary_below_floor_streak, 0);
    }

    #[test]
    fn vrr_edid_max_bounds_diagnostics_without_changing_the_active_mode_clock() {
        let edid = EdidVrrRange {
            min_hz: 48,
            max_hz: 120,
            source: EdidVrrRangeSource::FreeSyncVsdb,
        };
        let recorder = VrrCadenceRecorder::new(VrrRange::discover(165_000, Some(edid), None));
        assert_eq!(recorder.shortest_interval_ns(), Some(6_060_606));
        assert_eq!(recorder.nominal_shortest_ns, Some(8_333_333));
        assert_eq!(recorder.longest_interval_ns(), Some(20_833_333));
        assert_eq!(
            VrrRange::discover(165_000, Some(edid), Some(140)).min_hz,
            Some(48)
        );
    }

    #[test]
    fn out_of_order_timestamps_produce_no_intervals() {
        let mut recorder = VrrCadenceRecorder::new(VrrRange::discover(60_000, None, None));
        let vsync = OutputPresentationMode::Vsync;
        recorder.observe_present(present(VrrPresentKind::Primary, 10, vsync));
        recorder.observe_present(present(VrrPresentKind::Primary, 5, vsync));
        assert_eq!(recorder.recent_physical_intervals.len, 0);
        assert_eq!(recorder.recent_content_intervals.len, 0);
    }

    #[test]
    fn reason_names_the_first_missing_capability() {
        let mut observation = present(VrrPresentKind::Primary, 1, OutputPresentationMode::Vsync);
        assert_eq!(
            VrrCadenceRecorder::reason(&observation),
            "fixed_vsync_confirmed"
        );
        observation.capabilities.control.crtc_vrr = false;
        assert_eq!(
            VrrCadenceRecorder::reason(&observation),
            "crtc_vrr_property_missing"
        );
        observation.capabilities.control.connector_vrr = false;
        assert_eq!(
            VrrCadenceRecorder::reason(&observation),
            "connector_not_vrr_capable"
        );
        observation.capabilities.policy = VrrPolicy::Off;
        assert_eq!(VrrCadenceRecorder::reason(&observation), "policy_disabled");
        assert!(!observation.capabilities.relevant());
    }

    #[test]
    fn range_discovery_prefers_override_then_edid_and_never_invents_a_minimum() {
        let edid = EdidVrrRange {
            min_hz: 48,
            max_hz: 165,
            source: EdidVrrRangeSource::FreeSyncVsdb,
        };
        let range = VrrRange::discover(164_999, Some(edid), None);
        assert_eq!(range.min_hz, Some(48));
        assert_eq!(range.max_millihz, 164_999);
        assert_eq!(range.source.as_str(), "edid_freesync_vsdb");

        let range = VrrRange::discover(164_999, Some(edid), Some(60));
        assert_eq!(
            (range.min_hz, range.source),
            (Some(60), VrrRangeSource::UserOverride)
        );

        // An override or EDID minimum at or above the active refresh is unusable.
        let range = VrrRange::discover(48_000, Some(edid), Some(50));
        assert_eq!(
            (range.min_hz, range.source),
            (None, VrrRangeSource::ActiveModeOnly)
        );
        assert_eq!(VrrRange::discover(60_000, None, None).min_hz, None);
    }

    #[test]
    fn composited_reservations_count_windows_and_fixed_fallbacks() {
        let mut recorder = VrrCadenceRecorder::new(VrrRange::discover(165_000, None, None));
        recorder.note_composited_reservation(Ok(()));
        recorder.note_composited_reservation(Ok(()));
        recorder.note_composited_reservation(Err(VariableReservationFallback::NotAdaptiveSync));
        recorder.note_composited_reservation(Err(VariableReservationFallback::CommitTiming));

        let counters = recorder.counters();
        assert_eq!(counters.vrr_window_opportunities, 2);
        assert_eq!(counters.vrr_fixed_fallback_reservations, 1);
        assert_eq!(
            recorder.last_fixed_fallback,
            Some(VariableReservationFallback::CommitTiming)
        );
    }

    #[test]
    fn latest_present_before_searches_recent_presents() {
        let mut recorder = VrrCadenceRecorder::new(VrrRange::discover(165_000, None, None));
        assert_eq!(recorder.latest_present_before(u64::MAX), None);
        for at in [100, 200, 300, 400, 500] {
            recorder.observe_present(present(
                VrrPresentKind::Primary,
                at,
                OutputPresentationMode::AdaptiveSync,
            ));
        }
        assert_eq!(recorder.latest_present_before(450), Some(400));
        assert_eq!(recorder.latest_present_before(400), Some(300));
        // Only the latest four presents are retained.
        assert_eq!(recorder.latest_present_before(200), None);
        assert!(!recorder.has_recorded_physical_anchor(100));
        assert!(!recorder.has_recorded_physical_anchor(401));
        assert!(recorder.has_recorded_physical_anchor(400));
    }

    #[test]
    fn cursor_age_spans_pending_change_to_cursor_pageflip() {
        let mut recorder = VrrCadenceRecorder::new(VrrRange::discover(165_000, None, None));
        let mode = OutputPresentationMode::AdaptiveSync;
        recorder.note_cursor_plane_delta_submitted(Some(1_000_000));
        recorder.observe_present(present(VrrPresentKind::Primary, 2_000_000, mode));
        recorder.observe_present(present(VrrPresentKind::CursorOnly, 4_500_000, mode));
        assert_eq!(recorder.last_cursor_age_ns, Some(3_500_000));
        // A cursor present without a recorded submission has no age.
        recorder.observe_present(present(VrrPresentKind::CursorOnly, 9_000_000, mode));
        assert_eq!(recorder.last_cursor_age_ns, None);
    }

    const REFRESH_165: u64 = 6_060_606;

    /// Feeds primary presents at the given intervals; returns the last flip.
    fn feed(
        gate: &mut DesktopCadenceGate,
        start: u64,
        intervals: &[u64],
        vrr: bool,
    ) -> (u64, Vec<bool>) {
        let mut now = start;
        let mut flips = Vec::new();
        for interval in intervals {
            now += interval;
            if let Some(open) = gate.observe_primary(now, vrr, REFRESH_165) {
                flips.push(open);
            }
        }
        (now, flips)
    }

    #[test]
    fn recorder_only_trains_desktop_gate_for_capable_on_policy() {
        for (policy, capable, expected_open) in [
            (VrrPolicy::Auto, true, false),
            (VrrPolicy::Off, true, false),
            (VrrPolicy::On, false, false),
            (VrrPolicy::On, true, true),
        ] {
            let mut recorder = VrrCadenceRecorder::new(VrrRange::discover(165_000, None, None));
            for i in 0..20 {
                let mut observation = present(
                    VrrPresentKind::Primary,
                    1_000_000_000 + i * 16_666_667,
                    OutputPresentationMode::Vsync,
                );
                observation.capabilities.policy = policy;
                observation.capabilities.control.connector_vrr = capable;
                recorder.observe_present(observation);
            }
            assert_eq!(!recorder.desktop_cadence_unstable(), expected_open);
        }
    }

    #[test]
    fn vrr_rejected_generation_never_earns_overlap_and_recovery_requires_new_history() {
        let mut r=VrrCadenceRecorder::new(VrrRange::discover(165_000,None,Some(48)));
        let mut now=1_000_000_000;
        let caps=VRR_CAPABLE.control;
        for _ in 0..6 {
            now+=REFRESH_165;
            r.observe_scheduler_present(present(VrrPresentKind::Primary,now,OutputPresentationMode::AdaptiveSync));
        }
        assert!(r.overlap_upper_interval_ns(now,REFRESH_165).is_some());
        r.arm_overlap_wake(9,now+100,now);
        r.update_refresh_control(1,caps,true,now);
        assert!(r.overlap_wake_ns(9,now).is_none());
        assert!(!r.has_recorded_physical_anchor(now));
        for _ in 0..8 {
            now+=REFRESH_165;
            let mut o=present(VrrPresentKind::Primary,now,OutputPresentationMode::AdaptiveSync);
            o.capabilities.generation_rejected=true;
            r.observe_scheduler_present(o);
            assert!(r.overlap_upper_interval_ns(now,REFRESH_165).is_none());
        }
        r.update_refresh_control(2,caps,false,now);
        for i in 0..5 {
            now+=REFRESH_165;
            let mut o=present(VrrPresentKind::Primary,now,OutputPresentationMode::AdaptiveSync);
            o.output_generation=2;
            r.observe_scheduler_present(o);
            assert_eq!(r.overlap_upper_interval_ns(now,REFRESH_165).is_some(),i==4);
        }
    }

    // Use primary completion gaps, not an inferred physical panel Hz.
    fn floor_sample(now:u64) -> VrrPresentObservation {
        present(VrrPresentKind::Primary,now,OutputPresentationMode::AdaptiveSync)
    }

    fn feed_floor(g:&mut FloorTransitionGovernor, now:&mut u64, interval:u64, count:usize) {
        for _ in 0..count {
            *now+=interval;
            g.observe(floor_sample(*now),Some(REFRESH_165),Some(20_833_333),true);
        }
    }

    #[test]
    fn vrr_feedback_is_scoped_to_live_owner_and_physical_output_lifetime() {
        use oblivion_one::native::vrr_window::VrrOverlapContext;
        use oblivion_one::native::presentation_deadline::MonotonicTimestampNs;
        let mut r=VrrCadenceRecorder::new(VrrRange::discover(165_000,None,Some(48)));
        let caps=VRR_CAPABLE.control;
        let now=1_000_000_000;
        let a=(1,1);
        let b=(1,2);
        let ctx=VrrOverlapContext {
            owner_root:7, owner_generation:Some(a), output_generation:1,
            admitted_at:MonotonicTimestampNs::new(now),
            expires_at:MonotonicTimestampNs::new(now+12_000_000),
        };
        r.update_refresh_control(1,caps,false,now);
        r.update_cadence_owner_context(VrrPolicy::Auto,Some(7),a,now);
        // Physical settlement may occur after the preparation deadline.
        let late=now+20_000_000;
        assert!(r.note_overlap_presented(ctx,a,1,late,Some(500_000)));
        assert_eq!(r.overlap_feedback().margin_ns(),100_000);
        // Epoch can change before the scheduler refreshes its cached owner.
        assert!(!r.note_overlap_discarded(ctx,b,1,late));
        assert_eq!(r.overlap_feedback().margin_ns(),100_000);
        r.update_cadence_owner_context(VrrPolicy::Auto,Some(8),b,late);
        for _ in 0..4 {
            assert!(!r.note_overlap_discarded(ctx,b,1,late));
            assert!(!r.note_overlap_presented(ctx,b,1,late,Some(500_000)));
        }
        assert_eq!(r.overlap_feedback().margin_ns(),0);
        assert!(r.overlap_feedback().permits(late));
        // Same root and generation after a physical requalification is
        // insufficient: the old admission must still be rejected.
        r.update_refresh_control(1,caps,true,late+1);
        r.update_refresh_control(1,caps,false,late+2);
        r.update_cadence_owner_context(VrrPolicy::Auto,Some(7),a,late+2);
        assert!(!r.note_overlap_presented(ctx,a,1,late+3,Some(500_000)));
        let fresh=VrrOverlapContext {admitted_at:MonotonicTimestampNs::new(late+2),
            expires_at:MonotonicTimestampNs::new(late+12_000_000),..ctx};
        assert!(!r.note_overlap_discarded(fresh,a,2,late+3));
        assert!(r.note_overlap_presented(fresh,a,1,late+3,Some(500_000)));
        assert_eq!(r.overlap_feedback().margin_ns(),100_000);
    }

    #[test]
    fn vrr_owner_context_switch_cannot_reuse_old_transaction_training() {
        let mut r=VrrCadenceRecorder::new(VrrRange::discover(165_000,None,Some(48)));
        let mut now=1_000_000_000;
        r.update_cadence_owner_context(VrrPolicy::Auto,Some(7),(1,1),now);
        for _ in 0..6 {
            now+=REFRESH_165;
            r.observe_scheduler_present(floor_sample(now));
        }
        assert!(r.overlap_upper_interval_ns(now,REFRESH_165).is_some());
        r.arm_overlap_wake(9,now+100,now);
        let old=now;
        now+=1;
        r.update_cadence_owner_context(VrrPolicy::Auto,Some(8),(1,2),now);
        assert!(r.overlap_wake_ns(9,now).is_none());
        assert!(r.has_recorded_physical_anchor(old));
        for _ in 0..8 {
            now+=REFRESH_165;
            let mut o=floor_sample(now);
            o.transaction_created_ns=Some(old);
            r.observe_scheduler_present(o);
            assert!(r.overlap_upper_interval_ns(now,REFRESH_165).is_none());
        }
        for i in 0..5 {
            now+=REFRESH_165;
            r.observe_scheduler_present(floor_sample(now));
            assert_eq!(r.overlap_upper_interval_ns(now,REFRESH_165).is_some(),i==4);
        }
        // ABA on the same root is still a different generation.
        r.update_cadence_owner_context(VrrPolicy::Auto,Some(7),(1,3),now);
        assert!(r.overlap_upper_interval_ns(now,REFRESH_165).is_none());
    }

    #[test]
    fn vrr_floor_guard_survives_cursor_without_extending_or_bridging_evidence() {
        let mut g=FloorTransitionGovernor::default();
        let mut now=1_000_000_000;
        feed_floor(&mut g,&mut now,19_500_000,10);
        for side in [22_200_000,19_500_000,22_200_000,19_500_000] {
            feed_floor(&mut g,&mut now,side,3);
        }
        assert!(g.unstable(now));
        let deadline=g.guard_until_ns.unwrap();
        for _ in 0..5 {
            now+=1_000_000;
            let mut cursor=floor_sample(now);
            cursor.kind=VrrPresentKind::CursorOnly;
            g.observe(cursor,Some(REFRESH_165),Some(20_833_333),true);
            assert!(g.unstable(now));
            assert_eq!(g.guard_until_ns,Some(deadline));
            assert_eq!(g.recent_crossings(now),0);
        }
        assert!(!g.unstable(deadline));
    }

    #[test]
    fn vrr_floor_transition_hysteresis_ignores_boundary_noise_and_stable_low_rate() {
        let mut g=FloorTransitionGovernor::default();
        let mut now=1_000_000_000;
        feed_floor(&mut g,&mut now,16_000_000,10);
        assert_eq!(g.stable_side,FloorBand::InRange);
        for i in 0..80 {
            feed_floor(&mut g,&mut now,if i%2==0 {20_500_000} else {21_100_000},1);
        }
        assert_eq!(g.last_band,FloorBand::Boundary);
        assert_eq!(g.recent_crossings(now),0);
        assert!(!g.unstable(now));
        feed_floor(&mut g,&mut now,33_333_333,10);
        assert_eq!(g.stable_side,FloorBand::BelowFloor);
        assert_eq!(g.recent_crossings(now),1);
        feed_floor(&mut g,&mut now,33_333_333,80);
        assert_eq!(g.recent_crossings(now),0);
        assert!(!g.unstable(now));
    }

    #[test]
    fn vrr_floor_transition_guard_requires_four_confirmed_crossings_in_live_window() {
        let mut g=FloorTransitionGovernor::default();
        let mut now=1_000_000_000;
        feed_floor(&mut g,&mut now,19_500_000,10);
        for side in [22_200_000,19_500_000,22_200_000,19_500_000] {
            feed_floor(&mut g,&mut now,side,2);
            assert!(!g.unstable(now));
            feed_floor(&mut g,&mut now,side,1);
        }
        assert!(g.unstable(now));
        assert_eq!(g.recent_crossings(now),4);
        assert!(!g.unstable(now+GATE_IDLE_GAP_NS+1));
        // A pause must not bridge cadence histories.
        feed_floor(&mut g,&mut now,GATE_IDLE_GAP_NS+1,1);
        assert_eq!(g.recent_crossings(now),0);
        assert!(!g.unstable(now));
    }

    #[test]
    fn vrr_floor_transition_never_bridges_cursor_unknown_range_or_unqualified_time() {
        let mut g=FloorTransitionGovernor::default();
        let mut now=1_000_000_000;
        feed_floor(&mut g,&mut now,16_000_000,10);
        feed_floor(&mut g,&mut now,33_000_000,3);
        assert_eq!(g.recent_crossings(now),1);
        let mut cursor=floor_sample(now+1_000_000);
        cursor.kind=VrrPresentKind::CursorOnly;
        g.observe(cursor,Some(REFRESH_165),Some(20_833_333),true);
        assert_eq!(g.stable_side,FloorBand::Unknown);
        assert_eq!(g.recent_crossings(now+1_000_000),0);
        now+=1_000_000;
        feed_floor(&mut g,&mut now,16_000_000,10);
        g.observe(floor_sample(now+33_000_000),Some(REFRESH_165),None,true);
        assert_eq!(g.stable_side,FloorBand::Unknown);
        now+=33_000_000;
        feed_floor(&mut g,&mut now,16_000_000,10);
        let mut uncertain=floor_sample(now+33_000_000);
        uncertain.timestamp_uncertainty_ns=Some(100_001);
        g.observe(uncertain,Some(REFRESH_165),Some(20_833_333),true);
        assert_eq!(g.stable_side,FloorBand::Unknown);
        now+=33_000_000;
        feed_floor(&mut g,&mut now,16_000_000,10);
        g.observe(floor_sample(now+33_000_000),Some(REFRESH_165),Some(20_833_333),false);
        assert_eq!(g.stable_side,FloorBand::Unknown);
    }

    #[test]
    fn vrr_floor_transition_fallback_is_desktop_only_and_does_not_infer_lfc() {
        for desktop in [true,false] {
            let mut r=VrrCadenceRecorder::new(VrrRange::discover(165_000,None,Some(48)));
            r.desktop_gate.predictive_enabled=true;
            let mut now=1_000_000_000;
            r.set_desktop_context(desktop,now);
            for _ in 0..20 {
                now+=16_666_667;
                let mut o=present(VrrPresentKind::Primary,now,OutputPresentationMode::Vsync);
                o.capabilities.policy=VrrPolicy::On;
                r.observe_scheduler_present(o);
            }
            assert_eq!(!r.desktop_cadence_unstable(),desktop);
            for interval in std::iter::repeat_n(19_500_000,10)
                .chain([22_200_000,19_500_000,22_200_000,19_500_000].into_iter().flat_map(|v|std::iter::repeat_n(v,3))) {
                now+=interval;
                let mut o=floor_sample(now);
                o.capabilities.policy=VrrPolicy::On;
                r.observe_scheduler_present(o);
            }
            assert!(r.floor_transition_unstable(now));
            assert_eq!(r.counters.vrr_floor_transition_fallback_entries,u64::from(desktop));
            if desktop {
                assert_eq!(r.desktop_gate.last_close_reason,Some(GateCloseReason::RepeatedFloorCrossings));
                assert!(r.desktop_cadence_unstable());
            }
            assert_eq!(r.counters.vrr_service_pulses_attempted,0);
        }
    }

    #[test]
    fn vrr_control_loss_requires_fresh_transaction_and_cadence_evidence() {
        let mut r=VrrCadenceRecorder::new(VrrRange::discover(165_000,None,Some(48)));
        let mut now=1_000_000_000;
        let mut caps=VRR_CAPABLE.control;
        let sample=|now,created,control,rejected| {
            let mut o=present(VrrPresentKind::Primary,now,OutputPresentationMode::Vsync);
            o.capabilities.policy=VrrPolicy::On;
            o.capabilities.control=control;
            o.capabilities.generation_rejected=rejected;
            o.transaction_created_ns=Some(created);
            o
        };
        for _ in 0..20 { now+=16_666_667; r.observe_scheduler_present(sample(now,now,caps,false)); }
        assert!(!r.desktop_cadence_unstable());
        let generation=sample(now,now,caps,false).output_generation;
        caps.passive_connector=true;
        caps.passive_crtc=true;
        r.update_refresh_control(generation,caps,false,now);
        assert!(!r.desktop_cadence_unstable());
        now+=1;
        caps.crtc_vrr=false;
        assert!(!r.update_refresh_control(generation,caps,false,now).available());
        assert!(r.desktop_cadence_unstable());
        assert!(r.recent_physical_intervals.len==0);
        assert!(r.overlap_upper_interval_ns(now,REFRESH_165).is_none());
        let old=now;
        now+=1;
        caps.crtc_vrr=true;
        r.update_refresh_control(generation,caps,false,now);
        for _ in 0..24 {now+=16_666_667;r.observe_scheduler_present(sample(now,old,caps,false));}
        assert!(r.desktop_cadence_unstable());
        for _ in 0..20 {now+=16_666_667;r.observe_scheduler_present(sample(now,now,caps,false));}
        assert!(!r.desktop_cadence_unstable());
        assert!(!r.update_refresh_control(generation,caps,true,now).available());
        assert!(r.desktop_cadence_unstable());
        for _ in 0..20 {now+=16_666_667;r.observe_scheduler_present(sample(now,now,caps,true));}
        assert!(r.desktop_cadence_unstable());
    }

    #[test]
    fn closed_gate_requires_contiguous_confirmed_fixed_intervals() {
        let mut gate = DesktopCadenceGate::default();
        let steady = [16_666_667; 20];
        let (now, flips) = feed(&mut gate, 1_000_000_000, &steady, true);
        assert!(flips.is_empty());
        assert!(!gate.open());
        assert_eq!(gate.intervals.len, 0);
        let (now, flips) = feed(&mut gate, now, &steady[..10], false);
        assert!(flips.is_empty());
        let (now, flips) = feed(&mut gate, now, &steady[..1], true);
        assert!(flips.is_empty());
        assert_eq!(gate.intervals.len, 0);
        let (now, flips) = feed(&mut gate, now, &steady[..16], false);
        assert!(
            flips.is_empty(),
            "first fixed completion is an anchor, not an interval"
        );
        let (_, flips) = feed(&mut gate, now, &steady[..1], false);
        assert_eq!(flips, [true]);
    }

    #[test]
    fn desktop_backoff_survives_late_vrr_and_invalid_observations() {
        let mut recorder = VrrCadenceRecorder::new(VrrRange::discover(165_000, None, Some(48)));
        let mut now = 1_000_000_000;
        let mut observation = present(VrrPresentKind::Primary, now, OutputPresentationMode::Vsync);
        observation.capabilities.policy = VrrPolicy::On;
        for _ in 0..20 {
            now += 16_666_667;
            observation.presented_at_ns = now;
            recorder.observe_present(observation);
        }
        assert!(!recorder.desktop_cadence_unstable());
        recorder
            .desktop_gate
            .close(now, GateCloseReason::RepeatedSwing);
        let cooldown = recorder.desktop_gate.reopen_not_before_ns;
        observation.confirmed_mode = OutputPresentationMode::AdaptiveSync;
        for _ in 0..20 {
            now += 16_666_667;
            observation.presented_at_ns = now;
            recorder.observe_present(observation);
        }
        assert!(recorder.desktop_cadence_unstable());
        assert_eq!(recorder.desktop_gate.intervals.len, 0);
        observation.physical_qualified = false;
        now += 16_666_667;
        observation.presented_at_ns = now;
        recorder.observe_present(observation);
        assert_eq!(recorder.desktop_gate.reopen_not_before_ns, cooldown);
        assert_eq!(
            recorder.desktop_gate.backoff_ns,
            2 * GATE_INITIAL_BACKOFF_NS
        );
    }

    #[test]
    fn desktop_context_rejects_pending_game_transactions_and_unknown_identity() {
        let mut recorder = VrrCadenceRecorder::new(VrrRange::discover(165_000, None, Some(48)));
        let mut now = 1_000_000_000;
        recorder.set_desktop_context(false, now);
        let old_created = now;
        now += 100_000_000;
        recorder.set_desktop_context(true, now);
        let mut observation = present(VrrPresentKind::Primary, now, OutputPresentationMode::Vsync);
        observation.capabilities.policy = VrrPolicy::On;
        for created in [Some(old_created), None] {
            observation.transaction_created_ns = created;
            for _ in 0..20 {
                now += 16_666_667;
                observation.presented_at_ns = now;
                recorder.observe_present(observation);
            }
            assert!(recorder.desktop_cadence_unstable());
            assert_eq!(recorder.desktop_gate.intervals.len, 0);
        }
        // New, but async: not a fixed-refresh qualification sample.
        observation.confirmed_mode = OutputPresentationMode::Async;
        for _ in 0..20 {
            now += 16_666_667;
            observation.presented_at_ns = now;
            observation.transaction_created_ns = Some(now - 1);
            recorder.observe_present(observation);
        }
        assert!(recorder.desktop_cadence_unstable());
        observation.confirmed_mode = OutputPresentationMode::Vsync;
        for _ in 0..20 {
            now += 16_666_667;
            observation.presented_at_ns = now;
            observation.transaction_created_ns = Some(now - 1);
            recorder.observe_present(observation);
        }
        assert!(!recorder.desktop_cadence_unstable());
    }

    #[test]
    fn vrr_cursor_physical_intervals_train_without_merging_primary_gaps() {
        let mut recorder = VrrCadenceRecorder::new(VrrRange::discover(165_000, None, Some(48)));
        let mut now = 1_000_000_000;
        let mut observation = present(VrrPresentKind::Primary, now, OutputPresentationMode::Vsync);
        observation.capabilities.policy = VrrPolicy::On;
        for _ in 0..20 {
            now += 16_000_000;
            observation.presented_at_ns = now;
            recorder.observe_present(observation);
        }
        assert!(!recorder.desktop_cadence_unstable());
        observation.confirmed_mode = OutputPresentationMode::AdaptiveSync;
        for i in 0..40 {
            now += 8_000_000;
            observation.presented_at_ns = now;
            observation.transaction_created_ns = Some(now - 1);
            observation.kind = if i % 2 == 0 {
                VrrPresentKind::Primary
            } else {
                VrrPresentKind::CursorOnly
            };
            recorder.observe_present(observation);
        }
        assert!(!recorder.desktop_cadence_unstable());
        assert_eq!(recorder.desktop_gate.intervals.last(), Some(8_000_000));
        assert_eq!(recorder.recent_content_intervals.last(), Some(16_000_000));
        for i in 0..20 {
            now += if i % 2 == 0 { 8_000_000 } else { 19_000_000 };
            observation.presented_at_ns = now;
            observation.transaction_created_ns = Some(now - 1);
            observation.kind = if i % 2 == 0 {
                VrrPresentKind::Primary
            } else {
                VrrPresentKind::CursorOnly
            };
            recorder.observe_present(observation);
            if recorder.desktop_cadence_unstable() {
                break;
            }
        }
        assert!(recorder.desktop_cadence_unstable());
        assert_eq!(recorder.counters().vrr_predictive_fallback_entries, 1);
    }

    #[test]
    fn forecast_requires_the_predicted_swing_to_exceed_threshold() {
        let mut ring = IntervalRing::default();
        for v in [10_000_000, 12_100_000, 10_000_000, 14_000_000, 11_600_000] {
            ring.push(v);
        }
        assert_eq!(predict_repeated_swing(&ring), None);
    }

    #[test]
    fn periodic_prediction_detects_three_phase_pattern_but_not_ramp() {
        let ms = 1_000_000;
        assert_eq!(
            predict_periodic_swing(&[8 * ms, 19 * ms, 12 * ms, 8 * ms, 19 * ms, 12 * ms, 8 * ms]),
            Some((19 * ms, 85))
        );
        assert_eq!(
            predict_periodic_swing(&[8 * ms, 10 * ms, 12 * ms, 14 * ms, 16 * ms, 18 * ms, 20 * ms]),
            None
        );
    }

    #[test]
    fn repeated_plateaus_trigger_fallback_without_treating_one_step_as_instability() {
        let mut gate = DesktopCadenceGate {
            predictive_enabled: true,
            ..Default::default()
        };
        let (now, _) = feed(&mut gate, 1_000_000_000, &[16_000_000; 20], false);
        let (mut now, _) = feed(&mut gate, now, &[16_000_000; 20], true);
        let mut closed = false;
        for i in 0..240 {
            now += if (i / 8) % 2 == 0 {
                9_000_000
            } else {
                19_000_000
            };
            if gate.observe_qualified(now, true, REFRESH_165, Some(20_833_333)) == Some(false) {
                closed = true;
                break;
            }
        }
        assert!(closed);
        assert_eq!(
            gate.last_close_reason,
            Some(GateCloseReason::RecurrentRateChanges)
        );
        assert_eq!(gate.rate_transitions.count, 3);
        assert_eq!(gate.rate_transitions.reversals(), 2);
    }

    #[test]
    fn vrr_monotonic_plateaus_do_not_trigger_recurrent_fallback() {
        for plateaus in [
            [7_000_000, 10_000_000, 14_000_000, 19_000_000],
            [19_000_000, 14_000_000, 10_000_000, 7_000_000],
        ] {
            let mut gate = DesktopCadenceGate {
                open: true,
                predictive_enabled: true,
                ..Default::default()
            };
            let mut now = 1_000_000_000;
            gate.observe_qualified(now, true, REFRESH_165, Some(20_833_333));
            for interval in plateaus {
                for i in 0..16 {
                    // Small bounded jitter must not manufacture a reversal.
                    now += interval + (i % 3) * 50_000;
                    assert_eq!(gate.observe_qualified(now,true,REFRESH_165,Some(20_833_333)),None);
                }
            }
            assert!(gate.open());
            assert_eq!(gate.rate_transitions.count,1);
            assert_eq!(gate.rate_transitions.reversals(),0);
        }
    }

    #[test]
    fn vrr_directional_transition_window_is_rolling_not_pairwise() {
        use RateDirection::*;
        let mut history=DirectionalRateTransitions::default();
        let ms=1_000_000;
        history.observe(100*ms,LongerInterval);
        history.observe(700*ms,ShorterInterval);
        history.observe(1300*ms,LongerInterval);
        // Both adjacent gaps are under 1s, but the three runs do not
        // fit in a single rolling second.
        assert_eq!(history.count,2);
        assert_eq!(history.reversals(),1);
        assert!(history.risk()<GATE_RISK_THRESHOLD);
        history.observe(1400*ms,ShorterInterval);
        assert_eq!(history.reversals(),2);
        assert!(history.risk()>=GATE_RISK_THRESHOLD);
        history.expire(2401*ms);
        assert_eq!(history.count,0);
        assert_eq!(history.direction,None);
    }

    #[test]
    fn vrr_directional_transitions_coalesce_monotonic_runs_and_reset_invalid_time() {
        use RateDirection::*;
        let mut history=DirectionalRateTransitions::default();
        for now in 1..=20 {
            history.observe(now,LongerInterval);
        }
        assert_eq!(history.count,1);
        assert_eq!(history.risk(),30);
        history.observe(21,ShorterInterval);
        history.observe(22,ShorterInterval);
        assert_eq!(history.reversals(),1);
        history.observe(23,LongerInterval);
        assert_eq!(history.reversals(),2);
        assert_eq!(history.risk(),90);
        history.observe(23,ShorterInterval);
        assert_eq!(history.count,1);
        assert_eq!(history.direction,Some(ShorterInterval));
    }

    #[test]
    fn vrr_directional_guard_does_not_hide_swing_on_a_rising_trend() {
        let mut gate=DesktopCadenceGate {open:true,predictive_enabled:true,..Default::default()};
        let mut now=1_000_000_000;
        gate.observe_qualified(now,true,REFRESH_165,Some(20_833_333));
        for i in 0..28 {
            now+=7_000_000+i*450_000+if i%2==0 {3_000_000} else {0};
            if gate.observe_qualified(now,true,REFRESH_165,Some(20_833_333))==Some(false) {break;}
        }
        assert!(!gate.open());
        assert_eq!(gate.last_close_reason,Some(GateCloseReason::RepeatedSwing));
    }

    #[test]
    fn sparse_in_range_swings_close_without_predicting_across_lfc_gaps() {
        let mut gate = DesktopCadenceGate {
            predictive_enabled: true,
            ..Default::default()
        };
        let (now, _) = feed(&mut gate, 1_000_000_000, &[16_000_000; 20], false);
        let (mut now, _) = feed(&mut gate, now, &[16_000_000; 20], true);
        for i in 0..240 {
            now += [8_000_000, 19_000_000, 8_000_000, 25_000_000][i % 4];
            if gate.observe_qualified(now, true, REFRESH_165, Some(20_833_333)) == Some(false) {
                break;
            }
        }
        assert!(!gate.open());
        assert_eq!(
            gate.last_close_reason,
            Some(GateCloseReason::SparsePhysicalSwings)
        );
        assert_eq!(gate.predicted_interval_ns, None);
    }

    #[test]
    fn sparse_stable_samples_and_lfc_only_do_not_prove_flicker() {
        let mut gate = DesktopCadenceGate {
            predictive_enabled: true,
            ..Default::default()
        };
        let (now, _) = feed(&mut gate, 1_000_000_000, &[16_000_000; 20], false);
        let (mut now, _) = feed(&mut gate, now, &[16_000_000; 20], true);
        for i in 0..80 {
            now += if i % 2 == 0 { 16_000_000 } else { 33_000_000 };
            assert_eq!(
                gate.observe_qualified(now, true, REFRESH_165, Some(20_833_333)),
                None
            );
        }
        assert!(gate.open());
        assert_eq!(gate.intervals.len, 8);
        assert_eq!(gate.quality_bits.count_ones(), 8);
        assert_eq!(gate.stable_evidence_ns, 0);
        for _ in 0..16 {
            now += 33_000_000;
            assert_eq!(
                gate.observe_qualified(now, true, REFRESH_165, Some(20_833_333)),
                None
            );
        }
        assert_eq!(gate.intervals.len, 0);
        assert_eq!(gate.estimate.fast_ns, 0);
        assert!(gate.open());
    }

    #[test]
    fn isolated_sparse_rate_step_does_not_close_vrr() {
        let mut gate = DesktopCadenceGate {
            predictive_enabled: true,
            ..Default::default()
        };
        let (now, _) = feed(&mut gate, 1_000_000_000, &[12_000_000; 20], false);
        let (mut now, _) = feed(&mut gate, now, &[9_000_000; 20], true);
        // Warm sparse history with 9 ms observations. Then make a single
        // change to 19 ms, keeping the same ambiguous LFC-gap cadence.
        for interval in [9_000_000, 19_000_000] {
            for i in 0..32 {
                now += if i % 4 == 3 { 33_000_000 } else { interval };
                assert_eq!(
                    gate.observe_qualified(now, true, REFRESH_165, Some(20_833_333)),
                    None
                );
            }
        }
        assert!(gate.open());
    }

    #[test]
    fn separate_rate_changes_expire_transition_risk() {
        let mut gate = DesktopCadenceGate {
            predictive_enabled: true,
            ..Default::default()
        };
        let (now, _) = feed(&mut gate, 1_000_000_000, &[16_000_000; 20], false);
        let (mut now, _) = feed(&mut gate, now, &[16_000_000; 20], true);
        for value in [9_000_000, 19_000_000, 9_000_000] {
            for _ in 0..180 {
                now += value;
                assert_eq!(
                    gate.observe_qualified(now, true, REFRESH_165, Some(20_833_333)),
                    None
                );
            }
        }
        assert!(gate.open());
    }

    #[test]
    fn fixed_grid_step_with_jitter_still_requires_requalification() {
        let mut gate = DesktopCadenceGate::default();
        let mut now = 1_000_000_000;
        gate.observe_qualified(now, false, REFRESH_165, None);
        for i in 0..16 {
            now += (if i < 8 {
                2 * REFRESH_165
            } else {
                3 * REFRESH_165
            }) + if i == 3 { 2_000_000 } else { 0 };
            assert_eq!(gate.observe_qualified(now, false, REFRESH_165, None), None);
        }
        assert!(!gate.open());
        let (_, flips) = feed(&mut gate, now, &[3 * REFRESH_165; 8], false);
        assert_eq!(flips, [true]);
    }

    #[test]
    fn adaptive_rate_step_is_not_periodic_instability() {
        let mut gate = DesktopCadenceGate {
            predictive_enabled: true,
            ..Default::default()
        };
        let (now, _) = feed(&mut gate, 1_000_000_000, &[16_000_000; 20], false);
        let (now, _) = feed(&mut gate, now, &[16_000_000; 20], true);
        let (_, flips) = feed(&mut gate, now, &[9_000_000; 20], true);
        assert!(flips.is_empty());
        assert!(gate.open());
        assert_eq!(gate.estimate.median_ns, 9_000_000);
    }

    #[test]
    fn fixed_rate_step_requires_a_new_stable_window() {
        let mut gate = DesktopCadenceGate::default();
        let (now, _) = feed(&mut gate, 1_000_000_000, &[0], false);
        let (now, _) = feed(&mut gate, now, &[2 * REFRESH_165; 8], false);
        let (now, flips) = feed(&mut gate, now, &[3 * REFRESH_165; 8], false);
        assert!(flips.is_empty());
        assert!(!gate.open());
        let (_, flips) = feed(&mut gate, now, &[3 * REFRESH_165; 8], false);
        assert_eq!(flips, [true]);
    }

    #[test]
    fn idle_does_not_repay_backoff_but_stable_evidence_does() {
        let mut gate = DesktopCadenceGate::default();
        let (now, _) = feed(&mut gate, 1_000_000_000, &[16_666_667; 20], false);
        let (now, _) = feed(&mut gate, now, &[16_666_667; 20], true);
        gate.backoff_ns = 16_000_000_000;
        let now = now + 31_000_000_000;
        gate.observe_primary(now, true, REFRESH_165);
        assert_eq!(gate.backoff_ns, 16_000_000_000);
        let (now, _) = feed(&mut gate, now, &[16_666_667; 2000], true);
        assert_eq!(gate.backoff_ns, GATE_INITIAL_BACKOFF_NS);
        assert!(gate.stable_evidence_ns >= GATE_BACKOFF_RESET_NS);
        gate.close(now, GateCloseReason::RepeatedSwing);
        assert_eq!(gate.reopen_not_before_ns - now, GATE_INITIAL_BACKOFF_NS);
    }

    #[test]
    fn below_floor_gaps_do_not_train_physical_oscillation_estimator() {
        let mut gate = DesktopCadenceGate::default();
        let (mut now, _) = feed(&mut gate, 1_000_000_000, &[33_333_333; 20], false);
        assert!(gate.open());
        for i in 0..60 {
            now += if i % 2 == 0 { 33_333_333 } else { 50_000_000 };
            assert_eq!(
                gate.observe_qualified(now, true, REFRESH_165, Some(20_833_333)),
                None
            );
        }
        assert!(gate.open());
        assert_eq!(gate.intervals.len, 0);
        assert_eq!(gate.stable_evidence_ns, 0);
    }

    #[test]
    fn predictive_gate_forecasts_repeated_swing_before_reactive_threshold() {
        let ms = 1_000_000;
        let steady = [16_666_667; 20];
        let mut predictive = DesktopCadenceGate {
            predictive_enabled: true,
            ..Default::default()
        };
        let mut reactive = DesktopCadenceGate {
            predictive_enabled: false,
            ..Default::default()
        };
        let (start, _) = feed(&mut predictive, 1_000_000_000, &steady, false);
        feed(&mut reactive, 1_000_000_000, &steady, false);
        let (now, _) = feed(&mut predictive, start, &steady, true);
        feed(&mut reactive, start, &steady, true);
        let swing = [16 * ms, 27 * ms, 17 * ms, 25 * ms, 16 * ms];
        let (now, flips) = feed(&mut predictive, now, &swing[..4], true);
        assert!(flips.is_empty());
        assert_eq!(predictive.predicted_interval_ns, None);
        let (_, flips) = feed(&mut predictive, now, &swing[4..], true);
        assert_eq!(flips, [false]);
        assert_eq!(predictive.predicted_interval_ns, Some(26 * ms));
        assert_eq!(
            predictive.last_close_reason,
            Some(GateCloseReason::RepeatedSwing)
        );
        let (_, flips) = feed(
            &mut reactive,
            start + steady.iter().sum::<u64>(),
            &swing,
            true,
        );
        assert!(flips.is_empty());
        assert!(reactive.open());
    }

    #[test]
    fn prediction_rejects_spikes_rate_steps_drift_and_idle_gaps() {
        let ms = 1_000_000;
        for samples in [
            [16, 16, 33, 16, 16],
            [16, 16, 33, 33, 33],
            [10, 14, 18, 22, 26],
            [10, 30, 13, 20, 10],
            [16, 12, 21, 33, 33],
        ] {
            let mut ring = IntervalRing::default();
            for sample in samples {
                ring.push(sample * ms);
            }
            assert_eq!(predict_repeated_swing(&ring), None, "{samples:?}");
        }
        let mut gate = DesktopCadenceGate {
            open: true,
            predictive_enabled: true,
            ..Default::default()
        };
        let (now, _) = feed(
            &mut gate,
            1_000_000_000,
            &[16 * ms, 10 * ms, 27 * ms, 11 * ms],
            true,
        );
        let (_, flips) = feed(&mut gate, now, &[500 * ms, 27 * ms, 11 * ms], true);
        assert!(flips.is_empty());
        assert!(gate.open());
        assert_eq!(gate.predicted_interval_ns, None);
    }

    #[test]
    fn desktop_prediction_does_not_learn_from_owner_or_previous_generation() {
        let mut recorder = VrrCadenceRecorder::new(VrrRange::discover(165_000, None, Some(48)));
        let mut now = 1_000_000_000;
        let sample = |now, generation, uncertainty| {
            let mut o = present(VrrPresentKind::Primary, now, OutputPresentationMode::Vsync);
            o.capabilities.policy = VrrPolicy::On;
            o.output_generation = generation;
            o.timestamp_uncertainty_ns = Some(uncertainty);
            o
        };
        recorder.set_desktop_context(false, now);
        for _ in 0..32 {
            now += 16_666_667;
            recorder.observe_present(sample(now, 1, 0));
        }
        assert!(recorder.desktop_cadence_unstable());
        recorder.set_desktop_context(true, now);
        for _ in 0..20 {
            now += 16_666_667;
            recorder.observe_present(sample(now, 1, 0));
        }
        assert!(!recorder.desktop_cadence_unstable());
        now += 16_666_667;
        recorder.observe_present(sample(now, 2, 0));
        assert!(recorder.desktop_cadence_unstable());
        for _ in 0..32 {
            now += 16_666_667;
            recorder.observe_present(sample(now, 2, 1_000_000));
        }
        assert!(recorder.desktop_cadence_unstable());
        assert_eq!(recorder.desktop_gate.intervals.len, 0);
        assert_eq!(recorder.counters().vrr_predictive_fallback_entries, 0);
    }

    #[test]
    fn desktop_gate_opens_for_stable_content_slower_than_the_panel() {
        let mut gate = DesktopCadenceGate::default();
        assert!(!gate.open());
        // 60 fps under fixed 165 Hz alternates two and three refreshes.
        let video: Vec<u64> = (0..20)
            .map(|i| {
                if i % 3 == 0 {
                    3 * REFRESH_165
                } else {
                    2 * REFRESH_165
                }
            })
            .collect();
        let (_, flips) = feed(&mut gate, 1_000_000_000, &[0], false);
        assert!(flips.is_empty());
        let (_, flips) = feed(&mut gate, 1_000_000_000, &video, false);
        assert_eq!(flips, [true]);
        assert!(gate.open());
    }

    #[test]
    fn policy_change_discards_secondary_owner_prediction_and_hold() {
        let mut recorder = VrrCadenceRecorder::new(VrrRange::discover(165_000, None, Some(48)));
        let start = 1_000_000_000;
        for seq in 1..=8 {
            let now = start + seq * 16_666_667;
            let hold = recorder.secondary_hold_mut();
            hold.observe_scene_owner(now, seq, Some((1, seq)));
            hold.note_admitted(seq);
        }
        let now = start + 8 * 16_666_667 + 1_000_000;
        assert!(
            recorder
                .secondary_hold_mut()
                .hold_until_ns(now, true, 9)
                .is_some()
        );
        assert!(recorder.secondary_hold().held());
        recorder.reset_for_output_or_policy(None);
        assert!(!recorder.secondary_hold().held());
        assert_eq!(recorder.secondary_hold().wake_deadline_ns(now), None);
        assert_eq!(
            recorder.secondary_hold().next_stable_owner_commit_ns(now),
            None
        );
    }

    #[test]
    fn policy_change_reset_closes_an_open_desktop_gate() {
        let mut recorder = VrrCadenceRecorder::new(VrrRange::discover(165_000, None, None));
        let video: Vec<u64> = (0..20)
            .map(|i| {
                if i % 3 == 0 {
                    3 * REFRESH_165
                } else {
                    2 * REFRESH_165
                }
            })
            .collect();
        feed(&mut recorder.desktop_gate, 1_000_000_000, &video, false);
        assert!(!recorder.desktop_cadence_unstable());
        recorder.reset_desktop_gate();
        assert!(recorder.desktop_cadence_unstable());
        // The reset gate reopens only after proving the cadence again.
        let (_, flips) = feed(&mut recorder.desktop_gate, 2_000_000_000, &video, false);
        assert_eq!(flips, [true]);
    }

    #[test]
    fn vrr_reset_distinguishes_policy_change_from_new_output_lifetime() {
        let mut recorder = VrrCadenceRecorder::new(VrrRange::discover(165_000, None, None));
        let mut now = 1_000_000_000;
        for _ in 0..20 {
            now += 16_666_667;
            let mut observation =
                present(VrrPresentKind::Primary, now, OutputPresentationMode::Vsync);
            observation.capabilities.policy = VrrPolicy::On;
            recorder.observe_present(observation);
        }
        assert!(!recorder.desktop_cadence_unstable());
        assert_eq!(recorder.latest_present_before(now + 1), Some(now));
        assert!(recorder.reset_for_output_or_policy(None));
        assert_eq!(recorder.latest_present_before(now + 1), Some(now));
        assert!(recorder.reset_for_output_or_policy(Some(VrrRange::discover(
            120_000,
            None,
            Some(48)
        ))));
        assert_eq!(recorder.latest_present_before(now + 1), None);
        assert_eq!(recorder.longest_interval_ns(), Some(20_833_333));
        assert_eq!(recorder.shortest_interval_ns(), Some(8_333_333));
    }

    #[test]
    fn desktop_gate_stays_closed_for_content_at_the_panel_maximum() {
        let mut gate = DesktopCadenceGate::default();
        let (_, flips) = feed(&mut gate, 1_000_000_000, &[REFRESH_165; 64], false);
        assert!(flips.is_empty());
        assert!(!gate.open());
    }

    #[test]
    fn desktop_gate_closes_on_swinging_vrr_intervals_and_backs_off() {
        let ms = 1_000_000;
        let steady = [16 * ms + 666_667; 20];
        let swinging = [
            10 * ms,
            27 * ms,
            12 * ms,
            25 * ms,
            11 * ms,
            26 * ms,
            13 * ms,
            24 * ms,
        ];
        let mut gate = DesktopCadenceGate::default();
        let (now, flips) = feed(&mut gate, 1_000_000_000, &steady, false);
        assert_eq!(flips, [true]);
        // A steady VRR cadence keeps it open.
        let (now, flips) = feed(&mut gate, now, &steady, true);
        assert!(flips.is_empty());
        let (now, flips) = feed(&mut gate, now, &swinging, true);
        assert_eq!(flips, [false]);
        let closed_at = now;
        // Stable slow content inside the 2 s backoff does not reopen it.
        let (now, flips) = feed(&mut gate, now, &steady, false);
        assert!(flips.is_empty() && now < closed_at + GATE_INITIAL_BACKOFF_NS);
        let (now, flips) = feed(
            &mut gate,
            closed_at + GATE_INITIAL_BACKOFF_NS,
            &steady,
            false,
        );
        assert_eq!(flips, [true]);
        let (now, flips) = feed(&mut gate, now, &steady, true);
        assert!(flips.is_empty());
        // The next close doubles the backoff.
        let mut now = now;
        let mut closed_at = None;
        for interval in swinging {
            now += interval;
            if gate.observe_primary(now, true, REFRESH_165) == Some(false) {
                closed_at = Some(now);
            }
        }
        let closed_at = closed_at.expect("swinging VRR intervals close the gate again");
        assert_eq!(
            gate.reopen_not_before_ns,
            closed_at + 2 * GATE_INITIAL_BACKOFF_NS
        );
    }

    #[test]
    fn desktop_gate_survives_the_vrr_switch_and_a_once_a_second_extra_frame() {
        let ms = 1_000_000;
        let us = 1_000;
        let mut gate = DesktopCadenceGate::default();
        // 30 fps under fixed 165 Hz: five and six refreshes.
        let fixed: Vec<u64> = (0..20)
            .map(|i| if i % 2 == 0 { 5 } else { 6 } * REFRESH_165)
            .collect();
        let (now, flips) = feed(&mut gate, 1_000_000_000, &fixed, false);
        assert_eq!(flips, [true]);
        // Live CRS24B trace: one more fixed frame, the frame the switch
        // delayed, its catch-up, then 30 fps with a stray frame.
        let (now, flips) = feed(&mut gate, now, &[36 * ms + 370 * us], false);
        assert!(flips.is_empty());
        let switch = [
            54 * ms + 550 * us,
            7 * ms + 530 * us,
            44 * ms + 220 * us,
            34 * ms + 960 * us,
            33 * ms + 270 * us,
            35 * ms,
            16 * ms + 590 * us,
            34 * ms + 930 * us,
        ];
        let (mut now, flips) = feed(&mut gate, now, &switch, true);
        assert!(flips.is_empty());
        // Ten seconds of 30 fps with a panel clock adding a frame each second.
        for _ in 0..10 {
            let mut second = vec![33 * ms + 333 * us; 28];
            second.extend([12 * ms, 21 * ms + 333 * us]);
            let flips;
            (now, flips) = feed(&mut gate, now, &second, true);
            assert!(flips.is_empty());
        }
        assert!(gate.open());
    }

    #[test]
    fn desktop_gate_ignores_idle_gaps() {
        let ms = 1_000_000;
        let mut gate = DesktopCadenceGate::default();
        let mut intervals = vec![16 * ms + 666_667; 10];
        intervals.push(2_000 * ms);
        intervals.extend([16 * ms + 666_667; 10]);
        let (_, flips) = feed(&mut gate, 1_000_000_000, &intervals, false);
        // Ten intervals on each side of the pause never form a full window.
        assert!(flips.is_empty());
    }

    #[test]
    fn interval_ring_iterates_oldest_first_after_wrapping() {
        let mut ring = IntervalRing::default();
        for value in 1..=20 {
            ring.push(value);
        }
        assert_eq!(
            ring.chronological().collect::<Vec<_>>(),
            (5..=20).collect::<Vec<_>>()
        );
    }

    #[test]
    fn known_minimum_sets_the_longest_interval() {
        let edid = EdidVrrRange {
            min_hz: 48,
            max_hz: 165,
            source: EdidVrrRangeSource::FreeSyncVsdb,
        };
        let recorder = VrrCadenceRecorder::new(VrrRange::discover(165_000, Some(edid), None));
        assert_eq!(recorder.longest_interval_ns(), Some(20_833_333));
    }
}

#[cfg(test)]
mod qualified_observation_tests {
    use super::*;
    fn observation(kind: VrrPresentKind, now: u64, qualified: bool) -> VrrPresentObservation {
        VrrPresentObservation {
            kind,
            presented_at_ns: now,
            raw_sequence: 1,
            timestamp_uncertainty_ns: Some(1_000),
            physical_qualified: qualified,
            confirmed_mode: OutputPresentationMode::AdaptiveSync,
            capabilities: VrrCapabilities {
                policy: VrrPolicy::On,
                control: RefreshControlCapabilities { connector_vrr:true, crtc_vrr:true, passive_connector:false, passive_crtc:false },
                generation_rejected: false,
            },
            output_generation: 1,
            transaction_created_ns: Some(now),
            primary_pending: false,
            cursor_pending: false,
        }
    }

    #[test]
    fn rejected_primary_does_not_become_an_anchor_or_bridge_intervals() {
        let mut recorder = VrrCadenceRecorder::new(VrrRange::discover(165_000, None, Some(48)));
        let start = 1_000_000_000;
        let period = 6_060_606;
        for i in 0..6 {
            recorder.observe_present(observation(
                VrrPresentKind::Primary,
                start + i * period,
                true,
            ));
        }
        let anchor = start + 5 * period;
        assert!(recorder.overlap_upper_interval_ns(anchor, period).is_some());
        let rejected = anchor + 2_000_000;
        recorder.observe_present(observation(VrrPresentKind::Primary, rejected, false));
        assert!(!recorder.has_recorded_physical_anchor(rejected));
        assert!(recorder.has_recorded_physical_anchor(anchor));
        assert_eq!(
            recorder.last_pageflip_evidence.floor,
            VrrFloorEvidence::PhysicalUnqualified
        );
        assert!(recorder.desktop_cadence_unstable());
        assert!(recorder.overlap_upper_interval_ns(anchor, period).is_none());
        let next = anchor + 2 * period;
        recorder.observe_present(observation(VrrPresentKind::Primary, next, true));
        assert!(recorder.has_recorded_physical_anchor(next));
        assert_eq!(recorder.recent_content_intervals.len, 0);
        assert_eq!(recorder.recent_physical_intervals.len, 0);
        recorder.observe_present(observation(VrrPresentKind::Primary, next + period, true));
        assert_eq!(recorder.recent_content_intervals.last(), Some(period));
        assert_eq!(recorder.recent_physical_intervals.last(), Some(period));
    }

    #[test]
    fn unqualified_cursor_retires_submission_without_training_physical_history() {
        let mut recorder = VrrCadenceRecorder::new(VrrRange::discover(165_000, None, Some(48)));
        let anchor = 1_000_000_000;
        recorder.observe_present(observation(VrrPresentKind::Primary, anchor, true));
        recorder.note_cursor_plane_delta_submitted(Some(anchor + 1000));
        let rejected = anchor + 2_000_000;
        recorder.observe_present(observation(VrrPresentKind::CursorOnly, rejected, false));
        assert!(!recorder.has_recorded_physical_anchor(rejected));
        assert_eq!(recorder.last_physical_present_ns, Some(anchor));
        assert_eq!(recorder.cursor_submitted_pending_since_ns, None);
        assert_eq!(recorder.last_cursor_age_ns, None);
        assert_eq!(recorder.counters.vrr_cursor_intermediate_updates, 1);
        assert_eq!(
            recorder.last_pageflip_evidence.floor,
            VrrFloorEvidence::PhysicalUnqualified
        );
        recorder.observe_present(observation(
            VrrPresentKind::Primary,
            anchor + 16_666_667,
            true,
        ));
        assert_eq!(recorder.recent_physical_intervals.len, 0);
        assert_eq!(recorder.recent_content_intervals.last(), Some(16_666_667));
    }
}
