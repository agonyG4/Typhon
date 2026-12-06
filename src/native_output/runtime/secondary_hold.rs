//! Holds secondary-only frames for the fullscreen cadence owner (VRR Phase 4).
//!
//! Under VRR every composited frame starts a refresh. A shell overlay above a
//! fullscreen game (spotlight, notification) animating at the panel maximum
//! interleaves its own refreshes with the game's frames: max-refresh spikes in
//! a stable 60-90 Hz cadence. While only secondary work changed, the frame
//! waits for the owner's next expected frame and rides along with it; when
//! the owner is late, the secondary work presents on its own.

/// Owner intervals kept for the cadence estimate.
const OWNER_INTERVALS: usize = 8;
/// Intervals needed before the owner's cadence is trusted.
const MIN_OWNER_INTERVALS: usize = 4;
/// Owner intervals longer than this are pauses, not cadence.
const MAX_OWNER_INTERVAL_NS: u64 = 100_000_000;
/// Margin past the owner's expected frame before secondary work goes alone.
const HOLD_SLACK_NS: u64 = 2_000_000;
/// Longest a secondary frame waits after the owner's last frame.
const MAX_HOLD_NS: u64 = 50_000_000;

/// `OBLIVION_ONE_VRR_SECONDARY_HOLD=off` presents secondary work at once,
/// for an A/B against the hold.
pub(crate) fn secondary_hold_enabled() -> bool {
    static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ENABLED.get_or_init(|| {
        std::env::var("OBLIVION_ONE_VRR_SECONDARY_HOLD").map_or(true, |value| value != "off")
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SecondaryHoldRelease {
    /// The owner presented new content; the secondary work rides with it.
    Owner,
    /// The owner missed its expected frame; the secondary work goes alone.
    Deadline,
}

impl SecondaryHoldRelease {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Owner => "owner",
            Self::Deadline => "deadline",
        }
    }
}

#[derive(Debug, Clone, Default)]
pub(crate) struct SecondaryFrameHold {
    owner_root: Option<u32>,
    /// Latest owner content commit observed.
    owner_sequence: u64,
    /// Owner content commit included in the latest admitted repaint.
    admitted_sequence: u64,
    /// Last owner content actually included in a completed render.
    rendered_sequence: u64,
    receipt_sequence: Option<u64>,
    last_receipt_ns: Option<u64>,
    receipt_intervals: [u64; OWNER_INTERVALS],
    receipt_count: usize,
    receipt_next: usize,
    stable_receipt_interval_ns: Option<u64>,
    /// Scene render generation of the latest admitted repaint.
    admitted_generation: u64,
    last_owner_change_ns: Option<u64>,
    intervals: [u64; OWNER_INTERVALS],
    interval_count: usize,
    next_interval: usize,
    interval_estimate_ns: Option<u64>,
    stable_interval_ns: Option<u64>,
    observed_scene_generation: Option<u64>,
    held_until_ns: Option<u64>,
    held_since_ns: Option<u64>,
}

impl SecondaryFrameHold {
    /// Feeds the fullscreen cadence owner's root and newest content commit
    /// sequence (None without a cadence owner).
    pub(crate) fn observe_owner(&mut self, now_ns: u64, owner: Option<(u32, u64)>) {
        let Some((root, sequence)) = owner else {
            *self = Self::default();
            return;
        };
        if self.owner_root != Some(root) {
            *self = Self {
                owner_root: Some(root),
                owner_sequence: sequence,
                admitted_sequence: sequence,
                rendered_sequence: sequence,
                last_owner_change_ns: Some(now_ns),
                ..Self::default()
            };
            return;
        }
        if sequence == self.owner_sequence {
            return;
        }
        self.owner_sequence = sequence;
        if let Some(previous) = self.last_owner_change_ns.replace(now_ns) {
            let interval = now_ns.saturating_sub(previous);
            if interval == 0 || interval > MAX_OWNER_INTERVAL_NS {
                self.interval_count = 0;
                self.next_interval = 0;
            } else {
                self.intervals[self.next_interval] = interval;
                self.next_interval = (self.next_interval + 1) % OWNER_INTERVALS;
                self.interval_count = (self.interval_count + 1).min(OWNER_INTERVALS);
            }
            self.refresh_interval_estimate();
        }
    }

    /// Publish a fresh owner observation from the normal scene planning path.
    pub(crate) fn observe_scene_owner(
        &mut self,
        now_ns: u64,
        generation: u64,
        owner: Option<(u32, u64)>,
    ) {
        self.observe_owner(now_ns, owner);
        self.observed_scene_generation = Some(generation);
    }

    /// Fast cursor service never rescans the scene; stale evidence cannot hold it.
    pub(crate) fn cached_owner_prediction_ns(&self, generation: u64, now_ns: u64) -> Option<u64> {
        if self.observed_scene_generation != Some(generation) {
            return None;
        }
        self.next_stable_owner_commit_ns(now_ns)
    }

    fn refresh_interval_estimate(&mut self) {
        self.interval_estimate_ns = self.compute_owner_interval_ns();
        self.stable_interval_ns = self.interval_estimate_ns.filter(|&interval| {
            let tolerance = (interval / 5).max(500_000);
            self.intervals[..self.interval_count]
                .iter()
                .all(|sample| sample.abs_diff(interval) <= tolerance)
        });
    }

    fn compute_owner_interval_ns(&self) -> Option<u64> {
        if self.interval_count < MIN_OWNER_INTERVALS {
            return None;
        }
        let mut sorted = self.intervals;
        let sorted = &mut sorted[..self.interval_count];
        sorted.sort_unstable();
        Some(sorted[sorted.len() / 2])
    }

    /// Decides a pending repaint of scene `generation`. Returns the time to
    /// hold it until when only secondary work changed and the owner's next
    /// frame is still expected. A repaint of the generation already admitted
    /// (seen again before its render lands) is not secondary work.
    pub(crate) fn stable_cadence(&self) -> bool {
        self.stable_interval_ns.is_some()
    }

    pub(crate) fn hold_until_ns(
        &mut self,
        now_ns: u64,
        eligible: bool,
        generation: u64,
    ) -> Option<u64> {
        let hold = (|| {
            if !eligible
                || self.owner_sequence != self.admitted_sequence
                || generation == self.admitted_generation
            {
                return None;
            }
            let last_owner_change_ns = self.last_owner_change_ns?;
            let estimate = self.interval_estimate_ns?;
            let until = last_owner_change_ns
                .saturating_add(estimate.saturating_add(HOLD_SLACK_NS).min(MAX_HOLD_NS));
            (now_ns < until).then_some(until)
        })();
        if hold.is_some() {
            if self.held_until_ns.is_none() {
                self.held_since_ns = Some(now_ns);
            }
            self.held_until_ns = hold;
        }
        hold
    }

    /// Records an admitted repaint of scene `generation`; returns how a
    /// hold, if any, ended.
    pub(crate) fn note_admitted(&mut self, generation: u64) -> Option<SecondaryHoldRelease> {
        self.admitted_generation = generation;
        self.held_since_ns = None;
        let release = self.held_until_ns.take().map(|_| {
            if self.owner_sequence != self.admitted_sequence {
                SecondaryHoldRelease::Owner
            } else {
                SecondaryHoldRelease::Deadline
            }
        });
        self.admitted_sequence = self.owner_sequence;
        release
    }

    /// Wake deadline while a repaint is held.
    pub(crate) fn wake_deadline_ns(&self, now_ns: u64) -> Option<u64> {
        self.held_until_ns.filter(|until| *until > now_ns)
    }

    pub(crate) const fn held(&self) -> bool {
        self.held_until_ns.is_some()
    }

    /// When the current hold began.
    pub(crate) const fn held_since_ns(&self) -> Option<u64> {
        self.held_since_ns
    }

    /// When the owner's newest content was first observed.
    pub(crate) const fn last_owner_change_ns(&self) -> Option<u64> {
        self.last_owner_change_ns
    }

    pub(crate) fn needs_overlap_receipt(&self, sequence: u64) -> bool {
        self.receipt_sequence != Some(sequence)
    }

    /// Independent receipt-based cadence for overlap. Do not train from
    /// scene observation timestamps or perturb cursor/secondary hold policy.
    pub(crate) fn observe_overlap_receipt(&mut self, sequence: u64, receipt_ns: Option<u64>) {
        if self.receipt_sequence == Some(sequence) {
            return;
        }
        self.receipt_sequence = Some(sequence);
        let prior = self.last_receipt_ns;
        self.last_receipt_ns = receipt_ns;
        let interval = receipt_ns
            .zip(prior)
            .and_then(|(now, last)| now.checked_sub(last))
            .filter(|interval| *interval > 0 && *interval <= MAX_OWNER_INTERVAL_NS);
        if let Some(interval) = interval {
            self.receipt_intervals[self.receipt_next] = interval;
            self.receipt_next = (self.receipt_next + 1) % OWNER_INTERVALS;
            self.receipt_count = (self.receipt_count + 1).min(OWNER_INTERVALS);
        } else {
            self.receipt_count = 0;
            self.receipt_next = 0;
        }
        self.stable_receipt_interval_ns = if self.receipt_count >= MIN_OWNER_INTERVALS {
            let mut sorted = self.receipt_intervals;
            let samples = &mut sorted[..self.receipt_count];
            samples.sort_unstable();
            let median = samples[samples.len() / 2];
            let tolerance = (median / 5).max(500_000);
            samples
                .iter()
                .all(|sample| sample.abs_diff(median) <= tolerance)
                .then_some(median)
        } else {
            None
        };
    }

    /// A new, observed owner commit, with a stable and still fresh cadence.
    /// Queuing visual demand or holding it does not consume this evidence.
    pub(crate) fn fresh_new_owner_interval(&self, now_ns: u64) -> Option<std::time::Duration> {
        if self.owner_sequence == self.rendered_sequence {
            return None;
        }
        if self.receipt_sequence != Some(self.owner_sequence) {
            return None;
        }
        let interval = self.stable_receipt_interval_ns?;
        let last = self.last_receipt_ns?;
        if now_ns < last || now_ns - last > interval {
            return None;
        }
        Some(std::time::Duration::from_nanos(interval))
    }

    pub(crate) fn note_owner_rendered(&mut self) {
        self.rendered_sequence = self.owner_sequence;
    }

    pub(crate) fn owner_interval_ns(&self) -> u64 {
        self.interval_estimate_ns.unwrap_or(0)
    }

    /// Predict the next owner commit only for a reasonably stable cadence.
    /// Never extrapolate over a missed frame or paused owner.
    pub(crate) fn next_stable_owner_commit_ns(&self, now_ns: u64) -> Option<u64> {
        let interval = self.stable_interval_ns?;
        let next = self.last_owner_change_ns?.saturating_add(interval);
        (next >= now_ns).then_some(next)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MS: u64 = 1_000_000;
    const FRAME_60: u64 = 16_666_667;

    /// A 60 fps owner with `frames` content commits, starting at `start`;
    /// each repaint renders a new scene generation (its timestamp).
    fn owner_at_60(hold: &mut SecondaryFrameHold, start: u64, frames: u64) -> u64 {
        let mut now = start;
        for sequence in 1..=frames {
            hold.observe_owner(now, Some((7, sequence)));
            hold.observe_overlap_receipt(sequence, Some(now));
            assert_eq!(hold.hold_until_ns(now, true, now), None);
            hold.note_admitted(now);
            hold.note_owner_rendered();
            now += FRAME_60;
        }
        now - FRAME_60
    }

    #[test]
    fn vrr_overlap_requires_a_new_fresh_stable_owner_commit() {
        let mut hold = SecondaryFrameHold::default();
        let last = owner_at_60(&mut hold, 1_000 * MS, 8);
        assert_eq!(hold.fresh_new_owner_interval(last), None);
        let next = last + FRAME_60;
        hold.observe_owner(next, Some((7, 9)));
        hold.observe_overlap_receipt(9, Some(next));
        assert_eq!(
            hold.fresh_new_owner_interval(next),
            Some(std::time::Duration::from_nanos(FRAME_60))
        );
        assert_eq!(hold.fresh_new_owner_interval(next - 1), None);
        assert_eq!(hold.fresh_new_owner_interval(next + FRAME_60 + 1), None);
        hold.note_admitted(next);
        assert_eq!(
            hold.fresh_new_owner_interval(next),
            Some(std::time::Duration::from_nanos(FRAME_60))
        );
        hold.note_owner_rendered();
        assert_eq!(hold.fresh_new_owner_interval(next), None);
        hold.observe_owner(next + 30 * MS, Some((7, 10)));
        hold.observe_overlap_receipt(10, Some(next + 30 * MS));
        assert_eq!(hold.fresh_new_owner_interval(next + 30 * MS), None);
    }

    #[test]
    fn overlap_uses_receipt_cadence_independent_of_dispatch_jitter() {
        let mut hold = SecondaryFrameHold::default();
        let start = 1_000 * MS;
        for seq in 1..=8 {
            let receipt = start + seq * FRAME_60;
            let observed = receipt + if seq % 2 == 0 { 5 * MS } else { 0 };
            hold.observe_owner(observed, Some((7, seq)));
            hold.observe_overlap_receipt(seq, Some(receipt));
        }
        let latest = start + 8 * FRAME_60;
        assert_eq!(
            hold.fresh_new_owner_interval(latest + 5 * MS),
            Some(std::time::Duration::from_nanos(FRAME_60))
        );
        assert!(hold.next_stable_owner_commit_ns(latest + 5 * MS).is_none());
        let next = latest + FRAME_60;
        hold.observe_owner(next, Some((7, 9)));
        hold.observe_overlap_receipt(9, None);
        assert_eq!(hold.fresh_new_owner_interval(next), None);
        hold.observe_owner(next + FRAME_60, Some((7, 10)));
        hold.observe_overlap_receipt(10, Some(next + FRAME_60));
        assert_eq!(hold.fresh_new_owner_interval(next + FRAME_60), None);
    }

    #[test]
    fn cached_owner_prediction_requires_current_scene_generation() {
        let mut hold = SecondaryFrameHold::default();
        let last = owner_at_60(&mut hold, 1_000 * MS, 8);
        hold.observe_scene_owner(last, 42, Some((7, 8)));
        assert_eq!(
            hold.cached_owner_prediction_ns(42, last + MS),
            Some(last + FRAME_60)
        );
        assert_eq!(hold.cached_owner_prediction_ns(43, last + MS), None);
        hold.observe_scene_owner(last + MS, 43, None);
        assert_eq!(hold.cached_owner_prediction_ns(43, last + MS), None);
    }

    #[test]
    fn stable_owner_prediction_expires_and_rejects_jitter() {
        let mut hold = SecondaryFrameHold::default();
        let last = owner_at_60(&mut hold, 1_000 * MS, 8);
        assert_eq!(
            hold.next_stable_owner_commit_ns(last + MS),
            Some(last + FRAME_60)
        );
        assert_eq!(hold.next_stable_owner_commit_ns(last + FRAME_60 + 1), None);
        hold.observe_owner(last + 30 * MS, Some((7, 9)));
        assert_eq!(hold.next_stable_owner_commit_ns(last + 30 * MS), None);
        hold.observe_owner(last + 31 * MS, None);
        assert_eq!(hold.next_stable_owner_commit_ns(last + 31 * MS), None);
    }

    #[test]
    fn secondary_only_damage_waits_for_the_owner_and_rides_its_frame() {
        let mut hold = SecondaryFrameHold::default();
        let last = owner_at_60(&mut hold, 1_000 * MS, 8);
        // An overlay frame 4 ms after the owner's frame is held until the
        // owner's next expected frame plus slack.
        let overlay = last + 4 * MS;
        hold.observe_owner(overlay, Some((7, 8)));
        let until = hold.hold_until_ns(overlay, true, overlay).expect("held");
        assert_eq!(until, last + FRAME_60 + HOLD_SLACK_NS);
        assert_eq!(hold.wake_deadline_ns(overlay), Some(until));
        assert_eq!(hold.held_since_ns(), Some(overlay));
        // The owner commits on time: the repaint goes out with both.
        let next = last + FRAME_60;
        hold.observe_owner(next, Some((7, 9)));
        assert_eq!(hold.hold_until_ns(next, true, next), None);
        assert_eq!(hold.note_admitted(next), Some(SecondaryHoldRelease::Owner));
        assert!(!hold.held());
        assert_eq!(hold.held_since_ns(), None);
    }

    #[test]
    fn the_admitted_generation_seen_again_before_its_render_is_not_held() {
        let mut hold = SecondaryFrameHold::default();
        let last = owner_at_60(&mut hold, 1_000 * MS, 8);
        // The owner's frame was admitted at `last` as generation `last`; the
        // next cycle still sees that scene as unrendered.
        assert_eq!(hold.hold_until_ns(last + MS / 2, true, last), None);
        assert!(!hold.held());
    }

    #[test]
    fn a_late_owner_releases_the_secondary_frame_at_the_deadline() {
        let mut hold = SecondaryFrameHold::default();
        let last = owner_at_60(&mut hold, 1_000 * MS, 8);
        let overlay = last + 4 * MS;
        let until = hold.hold_until_ns(overlay, true, overlay).expect("held");
        assert_eq!(hold.hold_until_ns(until, true, overlay), None);
        assert_eq!(
            hold.note_admitted(overlay),
            Some(SecondaryHoldRelease::Deadline)
        );
        // A paused owner never holds again until it resumes its cadence.
        let later = until + 30 * MS;
        assert_eq!(hold.hold_until_ns(later, true, later), None);
    }

    #[test]
    fn no_hold_without_a_trusted_owner_cadence_or_eligibility() {
        let mut hold = SecondaryFrameHold::default();
        let last = owner_at_60(&mut hold, 1_000 * MS, 3);
        assert_eq!(hold.hold_until_ns(last + 4 * MS, true, last + 4 * MS), None);
        let mut hold = SecondaryFrameHold::default();
        let last = owner_at_60(&mut hold, 1_000 * MS, 8);
        assert_eq!(
            hold.hold_until_ns(last + 4 * MS, false, last + 4 * MS),
            None
        );
        // Losing the cadence owner forgets everything.
        hold.observe_owner(last + 5 * MS, None);
        assert_eq!(hold.hold_until_ns(last + 6 * MS, true, last + 6 * MS), None);
    }

    #[test]
    fn a_slow_owner_holds_at_most_the_cap() {
        let mut hold = SecondaryFrameHold::default();
        let mut now = 1_000 * MS;
        for sequence in 1..=8 {
            hold.observe_owner(now, Some((7, sequence)));
            hold.note_admitted(now);
            now += 80 * MS;
        }
        let last = now - 80 * MS;
        assert_eq!(
            hold.hold_until_ns(last + MS, true, last + MS),
            Some(last + MAX_HOLD_NS)
        );
    }

    #[test]
    fn a_new_owner_starts_a_fresh_estimate() {
        let mut hold = SecondaryFrameHold::default();
        let last = owner_at_60(&mut hold, 1_000 * MS, 8);
        hold.observe_owner(last + MS, Some((9, 100)));
        assert_eq!(hold.hold_until_ns(last + 2 * MS, true, last + 2 * MS), None);
    }
}
