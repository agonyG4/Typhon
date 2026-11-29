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
    pub(crate) connector_capable: bool,
    pub(crate) crtc_property_available: bool,
}

impl VrrCapabilities {
    /// Whether VRR could ever be enabled on this output.
    pub(crate) const fn relevant(self) -> bool {
        !matches!(self.policy, VrrPolicy::Off)
            && self.connector_capable
            && self.crtc_property_available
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
        *self = Self::default();
    }

    fn median(&self) -> Option<u64> {
        let mut sorted = self.values;
        let sorted = &mut sorted[..self.len];
        sorted.sort_unstable();
        sorted.get(self.len / 2).copied()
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
    opened_at_ns: Option<u64>,
    /// VRR intervals still to skip after opening.
    settle_remaining: usize,
}

impl Default for DesktopCadenceGate {
    fn default() -> Self {
        Self {
            open: false,
            intervals: IntervalRing::default(),
            last_primary_ns: None,
            reopen_not_before_ns: 0,
            backoff_ns: GATE_INITIAL_BACKOFF_NS,
            opened_at_ns: None,
            settle_remaining: 0,
        }
    }
}

/// Returns whether two frame intervals differ enough to change panel
/// brightness: more than 20% and more than 2 ms.
fn interval_change_is_large(a: u64, b: u64) -> bool {
    a.abs_diff(b) > (a.min(b) / 5).max(2_000_000)
}

impl DesktopCadenceGate {
    pub(crate) const fn open(&self) -> bool {
        self.open
    }

    /// Feeds one primary present; returns `Some(open)` when the gate flips.
    fn observe_primary(&mut self, now: u64, vrr_active: bool, refresh_ns: u64) -> Option<bool> {
        let previous = self.last_primary_ns.replace(now);
        let interval = previous
            .filter(|previous| now > *previous)
            .map(|previous| now - previous)?;
        if interval > GATE_IDLE_GAP_NS {
            self.intervals.clear();
            return None;
        }
        if self.open {
            // Judge only VRR intervals, and not those the switch itself
            // distorted.
            if !vrr_active {
                self.intervals.clear();
                self.settle_remaining = GATE_SETTLE_INTERVALS;
                return None;
            }
            if self.settle_remaining > 0 {
                self.settle_remaining -= 1;
                return None;
            }
            self.intervals.push(interval);
            if self.intervals.len < GATE_UNSTABLE_WINDOW {
                return None;
            }
            let mut recent = IntervalRing::default();
            for interval in self
                .intervals
                .chronological()
                .skip(self.intervals.len - GATE_UNSTABLE_WINDOW)
            {
                recent.push(interval);
            }
            let median = recent.median()?;
            let deviations = recent
                .iter()
                .filter(|interval| interval_change_is_large(median, *interval))
                .count();
            if deviations < GATE_UNSTABLE_DEVIATIONS {
                return None;
            }
            if self
                .opened_at_ns
                .is_some_and(|opened| now.saturating_sub(opened) >= GATE_BACKOFF_RESET_NS)
            {
                self.backoff_ns = GATE_INITIAL_BACKOFF_NS;
            }
            self.open = false;
            self.opened_at_ns = None;
            self.reopen_not_before_ns = now.saturating_add(self.backoff_ns);
            self.backoff_ns = self.backoff_ns.saturating_mul(2).min(GATE_MAX_BACKOFF_NS);
            self.intervals.clear();
            return Some(false);
        }
        self.intervals.push(interval);
        if now < self.reopen_not_before_ns || self.intervals.len < RECENT_INTERVALS {
            return None;
        }
        let median = self.intervals.median()?;
        let tolerance = (median / 5).max(refresh_ns.saturating_add(1_000_000));
        let stable = self
            .intervals
            .iter()
            .all(|interval| interval.abs_diff(median) <= tolerance);
        let slower_than_panel = median.saturating_mul(2) >= refresh_ns.saturating_mul(3);
        if !(stable && slower_than_panel) {
            return None;
        }
        self.open = true;
        self.opened_at_ns = Some(now);
        self.settle_remaining = GATE_SETTLE_INTERVALS;
        self.intervals.clear();
        Some(true)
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
    pub(crate) vrr_state_transitions: u64,
    /// Pageflip gaps beyond the nominal VRR floor, not LFC failures.
    pub(crate) vrr_range_floor_events: u64,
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
    last_cursor_present_ns: Option<u64>,
    recent_physical_intervals: IntervalRing,
    recent_content_intervals: IntervalRing,
    quiescent_since_ns: Option<u64>,
    last_confirmed_vrr: Option<bool>,
    last_fixed_fallback: Option<VariableReservationFallback>,
    /// Pending-since time of the cursor plane delta in flight.
    cursor_submitted_pending_since_ns: Option<u64>,
    desktop_gate: DesktopCadenceGate,
    /// Holds secondary-only frames for a fullscreen cadence owner.
    secondary_hold: super::secondary_hold::SecondaryFrameHold,
    /// Pointer-change-to-pageflip age of the latest cursor-only present.
    last_cursor_age_ns: Option<u64>,
    counters: VrrCadenceCounters,
}

impl VrrCadenceRecorder {
    pub(crate) fn new(range: VrrRange) -> Self {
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
            last_cursor_present_ns: None,
            recent_physical_intervals: IntervalRing::default(),
            recent_content_intervals: IntervalRing::default(),
            quiescent_since_ns: None,
            last_confirmed_vrr: None,
            last_fixed_fallback: None,
            cursor_submitted_pending_since_ns: None,
            desktop_gate: DesktopCadenceGate::default(),
            secondary_hold: super::secondary_hold::SecondaryFrameHold::default(),
            last_cursor_age_ns: None,
            counters: VrrCadenceCounters::default(),
        }
    }

    #[cfg(test)]
    pub(crate) const fn counters(&self) -> VrrCadenceCounters {
        self.counters
    }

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
        if shortest_ns == 0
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

    /// Whether the desktop cadence gate currently blocks `VRR=on` outside a
    /// solitary fullscreen tree.
    pub(crate) const fn desktop_cadence_unstable(&self) -> bool {
        !self.desktop_gate.open()
    }

    /// Forget the desktop cadence verdict after a live VRR policy change, as
    /// if the output had just started: the gate closes and must prove a
    /// stable cadence again before desktop VRR engages under `on`.
    pub(crate) fn reset_desktop_gate(&mut self) {
        self.desktop_gate = DesktopCadenceGate::default();
    }

    /// Reset the physical timeline on a new output lifetime, or only the
    /// policy-dependent gate. Return the verdict to publish to scanout.
    pub(crate) fn reset_for_output_or_policy(&mut self, range: Option<VrrRange>) -> bool {
        if let Some(range) = range {
            *self = Self::new(range);
        } else {
            self.reset_desktop_gate();
            self.reset_floor_evidence();
            self.overlap_primary_streak = 0;
            self.overlap_generation = None;
        }
        self.desktop_cadence_unstable()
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
        self.observe_floor_diagnostics(observation);
        self.observe_scheduler_present(observation);
    }

    /// Confirmed presentation bookkeeping, independent of trace enablement.
    pub(crate) fn observe_scheduler_present(&mut self, observation: VrrPresentObservation) {
        let now = observation.presented_at_ns;
        let vrr_active = observation.confirmed_mode.uses_vrr();
        // Only bounded, forward observations may train or anchor the scheduler.
        // Transaction/cursor settlement must still happen for an uncertain event.
        let valid_time = observation.physical_qualified
            && observation.timestamp_uncertainty_ns.is_some()
            && self
                .last_physical_present_ns
                .is_none_or(|previous| now > previous);
        // The overlap gate needs contiguous near-ceiling physical primary
        // evidence, not just a recent history that may include fixed/async
        // presentations, cursor flips, or unknown timestamp quality.
        if valid_time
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
        match observation.kind {
            VrrPresentKind::Primary => {
                // Auto is driven by the fullscreen owner. Only On trains the desktop gate.
                if !valid_time {
                    self.reset_desktop_gate();
                    self.last_primary_present_ns = None;
                    self.recent_content_intervals.clear();
                }
                if valid_time
                    && matches!(observation.capabilities.policy, VrrPolicy::On)
                    && observation.capabilities.relevant()
                    && let Some(refresh_ns) = self.shortest_interval_ns()
                {
                    match self
                        .desktop_gate
                        .observe_primary(now, vrr_active, refresh_ns)
                    {
                        Some(false) => self.counters.vrr_idle_fixed_fallback_entries += 1,
                        Some(true) => self.counters.vrr_idle_fixed_fallback_exits += 1,
                        None => {}
                    }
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
        if !observation.capabilities.relevant() {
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
        } else if !capabilities.connector_capable {
            "connector_not_vrr_capable"
        } else if !capabilities.crtc_property_available {
            "crtc_vrr_property_missing"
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
            NativePerfField::bool(
                "vrr_connector_capable",
                observation.capabilities.connector_capable,
            ),
            NativePerfField::bool(
                "vrr_crtc_property_available",
                observation.capabilities.crtc_property_available,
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
        connector_capable: true,
        crtc_property_available: true,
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
            primary_pending: false,
            cursor_pending: false,
        }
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
        observation.capabilities.crtc_property_available = false;
        assert_eq!(
            VrrCadenceRecorder::reason(&observation),
            "crtc_vrr_property_missing"
        );
        observation.capabilities.connector_capable = false;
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
                observation.capabilities.connector_capable = capable;
                recorder.observe_present(observation);
            }
            assert_eq!(!recorder.desktop_cadence_unstable(), expected_open);
        }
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
                connector_capable: true,
                crtc_property_available: true,
            },
            output_generation: 1,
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
