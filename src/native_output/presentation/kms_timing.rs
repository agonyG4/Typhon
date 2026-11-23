use drm_sys::drm_mode_modeinfo;

const NANOS_PER_KHZ_PIXEL: u64 = 1_000_000;
const UNKNOWN_BLANKING_GUARD_NS: u64 = 1_000_000;
const INITIAL_ADAPTIVE_APPLY_GUARD_NS: u64 = 1_000_000;
const APPLY_GUARD_STEP_NS: u64 = 50_000;
const APPLY_HIT_DECAY_SAMPLES: u32 = 16;
const MAX_ADAPTIVE_APPLY_GUARD_NS: u64 = 3_000_000;
/// Hit decay never takes the adaptive guard below this. Without a floor the
/// guard decays onto the hardware latch edge, where a few late applies per
/// thousand frames are guaranteed: on DP-1 165 Hz (NVIDIA, base guard 0.16 ms)
/// commits returning 0.2-0.4 ms before the target vblank missed ~1%, and none
/// of ~7500 returning >= 0.5 ms before it missed.
const MIN_ADAPTIVE_APPLY_GUARD_NS: u64 = 300_000;
/// Distance a late-latched render keeps beyond its predicted cost.
pub(crate) const RENDER_LATCH_BASE_MARGIN_NS: u64 = 250_000;
/// The learned latch margin halves every this long without a readiness miss.
const RENDER_LATCH_HALF_LIFE_NS: u64 = 2_000_000_000;
const MAX_RENDER_LATCH_EXTRA_NS: u64 = 3_000_000;

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub(crate) struct KmsModeTimingKey {
    clock: u32,
    hdisplay: u16,
    hsync_start: u16,
    hsync_end: u16,
    htotal: u16,
    hskew: u16,
    vdisplay: u16,
    vsync_start: u16,
    vsync_end: u16,
    vtotal: u16,
    vscan: u16,
    flags: u32,
    type_: u32,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct KmsModeTiming {
    key: KmsModeTimingKey,
    refresh_interval_ns: u64,
    blanking_interval_ns: Option<u64>,
}

impl KmsModeTiming {
    pub(crate) fn from_mode(mode: &drm_mode_modeinfo, fallback_refresh_interval_ns: u64) -> Self {
        let key = KmsModeTimingKey::from_mode(mode);
        let progressive = mode.clock != 0
            && mode.htotal >= mode.hdisplay
            && mode.vtotal >= mode.vdisplay
            && mode.htotal != 0
            && mode.vtotal != 0
            && mode.vscan <= 1
            && mode.flags & (drm_sys::DRM_MODE_FLAG_INTERLACE | drm_sys::DRM_MODE_FLAG_DBLSCAN)
                == 0;
        let refresh_interval_ns = progressive
            .then(|| {
                u64::from(mode.htotal)
                    .checked_mul(u64::from(mode.vtotal))
                    .and_then(|pixels| pixels.checked_mul(NANOS_PER_KHZ_PIXEL))
                    .and_then(|pixels| pixels.checked_div(u64::from(mode.clock)))
            })
            .flatten()
            .filter(|interval| *interval != 0)
            .unwrap_or(fallback_refresh_interval_ns.max(1));
        let blanking_interval_ns = progressive
            .then(|| {
                u64::from(mode.vtotal - mode.vdisplay)
                    .checked_mul(u64::from(mode.htotal))
                    .and_then(|pixels| pixels.checked_mul(NANOS_PER_KHZ_PIXEL))
                    .and_then(|pixels| pixels.checked_div(u64::from(mode.clock)))
            })
            .flatten();

        Self {
            key,
            refresh_interval_ns,
            blanking_interval_ns,
        }
    }

    pub(crate) const fn key(self) -> KmsModeTimingKey {
        self.key
    }

    pub(crate) const fn refresh_interval_ns(self) -> u64 {
        self.refresh_interval_ns
    }

    pub(crate) const fn blanking_interval_ns(self) -> Option<u64> {
        self.blanking_interval_ns
    }
}

impl KmsModeTimingKey {
    fn from_mode(mode: &drm_mode_modeinfo) -> Self {
        Self {
            clock: mode.clock,
            hdisplay: mode.hdisplay,
            hsync_start: mode.hsync_start,
            hsync_end: mode.hsync_end,
            htotal: mode.htotal,
            hskew: mode.hskew,
            vdisplay: mode.vdisplay,
            vsync_start: mode.vsync_start,
            vsync_end: mode.vsync_end,
            vtotal: mode.vtotal,
            vscan: mode.vscan,
            flags: mode.flags,
            type_: mode.type_,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct KmsSubmitWindow {
    mode_key: Option<KmsModeTimingKey>,
    target_presentation_ns: u64,
    earliest_submit_ns: u64,
    worker_wake_at_ns: u64,
    commit_complete_deadline_ns: u64,
    dispatch_budget_ns: u64,
    apply_guard_ns: u64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum KmsPresentationTiming {
    Fixed(KmsSubmitWindow),
    /// Variable KMS submissions have only a service not-before bound.
    Variable {
        earliest_submit_ns: u64,
    },
}

impl KmsPresentationTiming {
    pub(crate) const fn variable(earliest_submit_ns: u64) -> Self {
        Self::Variable { earliest_submit_ns }
    }

    pub(crate) const fn fixed_submit_window(self) -> Option<KmsSubmitWindow> {
        match self {
            Self::Fixed(window) => Some(window),
            Self::Variable { .. } => None,
        }
    }

    pub(crate) const fn earliest_submit_ns(self) -> u64 {
        match self {
            Self::Fixed(window) => window.earliest_submit_ns(),
            Self::Variable {
                earliest_submit_ns, ..
            } => earliest_submit_ns,
        }
    }

    pub(crate) const fn worker_wake_at_ns(self) -> u64 {
        match self {
            Self::Fixed(window) => window.worker_wake_at_ns(),
            Self::Variable {
                earliest_submit_ns, ..
            } => earliest_submit_ns,
        }
    }

    #[allow(dead_code, reason = "Reserved for alternate runtime paths")]
    pub(crate) const fn fixed_commit_complete_deadline_ns(self) -> Option<u64> {
        match self {
            Self::Fixed(window) => Some(window.commit_complete_deadline_ns()),
            Self::Variable { .. } => None,
        }
    }

    #[allow(dead_code, reason = "Reserved for alternate runtime paths")]
    pub(crate) const fn dispatch_budget_ns(self) -> Option<u64> {
        match self {
            Self::Fixed(window) => Some(window.dispatch_budget_ns()),
            Self::Variable { .. } => None,
        }
    }

    #[allow(dead_code, reason = "Reserved for alternate runtime paths")]
    pub(crate) const fn apply_guard_ns(self) -> Option<u64> {
        match self {
            Self::Fixed(window) => Some(window.apply_guard_ns()),
            Self::Variable { .. } => None,
        }
    }

    pub(crate) const fn is_eligible_at(self, now_ns: u64) -> bool {
        now_ns >= self.earliest_submit_ns()
    }

    #[cfg(test)]
    pub(crate) const fn fixed_deadline_miss_at(self, submit_returned_at_ns: u64) -> Option<bool> {
        match self {
            Self::Fixed(window) => Some(window.is_dispatch_miss_at(submit_returned_at_ns)),
            Self::Variable { .. } => None,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct KmsSubmitWindowError {
    earliest_submit_ns: u64,
    commit_complete_deadline_ns: u64,
}

impl KmsSubmitWindowError {
    #[allow(dead_code)]
    pub(crate) const fn earliest_submit_ns(self) -> u64 {
        self.earliest_submit_ns
    }

    #[allow(dead_code)]
    pub(crate) const fn commit_complete_deadline_ns(self) -> u64 {
        self.commit_complete_deadline_ns
    }
}

impl KmsSubmitWindow {
    pub(crate) fn try_new(
        target_presentation_ns: u64,
        earliest_submit_ns: u64,
        dispatch_budget_ns: u64,
        apply_guard_ns: u64,
    ) -> Result<Self, KmsSubmitWindowError> {
        let commit_complete_deadline_ns = target_presentation_ns.saturating_sub(apply_guard_ns);
        if earliest_submit_ns > commit_complete_deadline_ns {
            return Err(KmsSubmitWindowError {
                earliest_submit_ns,
                commit_complete_deadline_ns,
            });
        }
        let worker_wake_at_ns =
            earliest_submit_ns.max(commit_complete_deadline_ns.saturating_sub(dispatch_budget_ns));
        Ok(Self {
            mode_key: None,
            target_presentation_ns,
            earliest_submit_ns,
            worker_wake_at_ns,
            commit_complete_deadline_ns,
            dispatch_budget_ns,
            apply_guard_ns,
        })
    }

    /// Build a vblank-locked best-effort cursor window. A cursor payload whose
    /// soft deadline is already due is still eligible for immediate service;
    /// the pageflip sequence will record whether that late latch hit.
    pub(crate) fn late_latch(
        target_presentation_ns: u64,
        earliest_submit_ns: u64,
        dispatch_budget_ns: u64,
        apply_guard_ns: u64,
    ) -> Self {
        let commit_complete_deadline_ns = target_presentation_ns.saturating_sub(apply_guard_ns);
        let worker_wake_at_ns =
            earliest_submit_ns.max(commit_complete_deadline_ns.saturating_sub(dispatch_budget_ns));
        Self {
            mode_key: None,
            target_presentation_ns,
            earliest_submit_ns,
            worker_wake_at_ns,
            commit_complete_deadline_ns,
            dispatch_budget_ns,
            apply_guard_ns,
        }
    }

    pub(crate) const fn with_mode_key(mut self, mode_key: KmsModeTimingKey) -> Self {
        self.mode_key = Some(mode_key);
        self
    }

    pub(crate) const fn mode_key(self) -> Option<KmsModeTimingKey> {
        self.mode_key
    }

    #[allow(dead_code)]
    pub(crate) const fn target_presentation_ns(self) -> u64 {
        self.target_presentation_ns
    }

    #[allow(dead_code)]
    pub(crate) const fn earliest_submit_ns(self) -> u64 {
        self.earliest_submit_ns
    }

    pub(crate) const fn worker_wake_at_ns(self) -> u64 {
        self.worker_wake_at_ns
    }

    pub(crate) const fn commit_complete_deadline_ns(self) -> u64 {
        self.commit_complete_deadline_ns
    }

    #[allow(dead_code)]
    pub(crate) const fn dispatch_budget_ns(self) -> u64 {
        self.dispatch_budget_ns
    }

    #[allow(dead_code)]
    pub(crate) const fn apply_guard_ns(self) -> u64 {
        self.apply_guard_ns
    }

    pub(crate) fn rebind(
        self,
        target_presentation_ns: u64,
        earliest_submit_ns: u64,
    ) -> Result<Self, KmsSubmitWindowError> {
        let rebound = Self::try_new(
            target_presentation_ns,
            earliest_submit_ns,
            self.dispatch_budget_ns,
            self.apply_guard_ns,
        )?;
        Ok(match self.mode_key {
            Some(mode_key) => rebound.with_mode_key(mode_key),
            None => rebound,
        })
    }

    pub(crate) const fn is_dispatch_miss_at(self, submit_returned_at_ns: u64) -> bool {
        submit_returned_at_ns > self.commit_complete_deadline_ns
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum KmsPresentationOutcome {
    TargetHit,
    RenderReadinessMiss,
    KmsDispatchMiss,
    KmsApplyGuardMiss,
}

impl KmsPresentationOutcome {
    pub(crate) const fn classify(
        window: &KmsSubmitWindow,
        render_readiness_observed_at_ns: Option<u64>,
        submit_returned_at_ns: u64,
        target_sequence: u64,
        presented_sequence: u64,
    ) -> Self {
        if match render_readiness_observed_at_ns {
            Some(observed_at) => observed_at > window.commit_complete_deadline_ns,
            None => false,
        } {
            Self::RenderReadinessMiss
        } else if window.is_dispatch_miss_at(submit_returned_at_ns) {
            Self::KmsDispatchMiss
        } else if presented_sequence > target_sequence {
            Self::KmsApplyGuardMiss
        } else {
            Self::TargetHit
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct KmsPresentationTimingModel {
    mode: KmsModeTiming,
    output_generation: u64,
    base_mode_guard_ns: u64,
    adaptive_apply_guard_ns: u64,
    stable_target_hits: u32,
    target_hits: u64,
    render_readiness_misses: u64,
    dispatch_misses: u64,
    apply_guard_misses: u64,
    unreachable_targets: u64,
    /// Latch margin learned from late renders, as of `render_latch_raised_at_ns`.
    render_latch_extra_ns: u64,
    render_latch_raised_at_ns: u64,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct KmsPresentationTimingSnapshot {
    pub(crate) target_hits: u64,
    pub(crate) render_readiness_misses: u64,
    pub(crate) dispatch_misses: u64,
    pub(crate) apply_guard_misses: u64,
    pub(crate) unreachable_targets: u64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct KmsPresentationTimingObservation {
    pub(crate) accepted: bool,
    pub(crate) apply_guard_before_ns: u64,
    pub(crate) apply_guard_after_ns: u64,
    pub(crate) apply_guard_increased: bool,
    pub(crate) apply_guard_cap_hit: bool,
}

impl KmsPresentationTimingModel {
    pub(crate) fn new(mode: KmsModeTiming, output_generation: u64) -> Self {
        Self {
            mode,
            output_generation,
            base_mode_guard_ns: mode
                .blanking_interval_ns()
                .unwrap_or(UNKNOWN_BLANKING_GUARD_NS),
            adaptive_apply_guard_ns: INITIAL_ADAPTIVE_APPLY_GUARD_NS,
            stable_target_hits: 0,
            target_hits: 0,
            render_readiness_misses: 0,
            dispatch_misses: 0,
            apply_guard_misses: 0,
            unreachable_targets: 0,
            render_latch_extra_ns: 0,
            render_latch_raised_at_ns: 0,
        }
    }

    fn render_latch_extra_at(self, now_ns: u64) -> u64 {
        let elapsed = now_ns.saturating_sub(self.render_latch_raised_at_ns) as f64;
        (self.render_latch_extra_ns as f64
            * 0.5_f64.powf(elapsed / RENDER_LATCH_HALF_LIFE_NS as f64)) as u64
    }

    /// How far beyond its predicted cost a late-latched render starts. Like
    /// KWin's commit safety margin it jumps by the lateness of a late render
    /// and then decays, so a GPU clock phase that produces render spikes
    /// widens the latch instead of repeating the miss.
    pub(crate) fn render_latch_margin_ns(self, now_ns: u64) -> u64 {
        RENDER_LATCH_BASE_MARGIN_NS.saturating_add(self.render_latch_extra_at(now_ns))
    }

    /// Records a composited frame whose render became ready `lateness_ns`
    /// after its commit deadline.
    pub(crate) fn note_render_readiness_lateness(&mut self, at_ns: u64, lateness_ns: u64) {
        let cap = MAX_RENDER_LATCH_EXTRA_NS.min(self.mode.refresh_interval_ns() / 2);
        self.render_latch_extra_ns = self
            .render_latch_extra_at(at_ns)
            .saturating_add(lateness_ns)
            .saturating_add(RENDER_LATCH_BASE_MARGIN_NS)
            .min(cap);
        self.render_latch_raised_at_ns = at_ns;
    }

    pub(crate) const fn mode(self) -> KmsModeTiming {
        self.mode
    }

    pub(crate) const fn base_mode_guard_ns(self) -> u64 {
        self.base_mode_guard_ns
    }

    pub(crate) const fn adaptive_apply_guard_ns(self) -> u64 {
        self.adaptive_apply_guard_ns
    }

    pub(crate) const fn apply_guard_ns(self) -> u64 {
        self.base_mode_guard_ns
            .saturating_add(self.adaptive_apply_guard_ns)
    }

    pub(crate) fn reconfigure(&mut self, mode: KmsModeTiming, output_generation: u64) -> bool {
        if self.mode.key() == mode.key() && self.output_generation == output_generation {
            return false;
        }
        *self = Self::new(mode, output_generation);
        true
    }

    pub(crate) fn submit_window(
        &self,
        target_presentation_ns: u64,
        earliest_submit_ns: u64,
        dispatch_budget_ns: u64,
    ) -> Result<KmsSubmitWindow, KmsSubmitWindowError> {
        KmsSubmitWindow::try_new(
            target_presentation_ns,
            earliest_submit_ns,
            dispatch_budget_ns,
            self.apply_guard_ns(),
        )
        .map(|window| window.with_mode_key(self.mode.key()))
    }

    pub(crate) fn record_unreachable_target(&mut self) {
        self.unreachable_targets = self.unreachable_targets.saturating_add(1);
    }

    pub(crate) const fn snapshot(self) -> KmsPresentationTimingSnapshot {
        KmsPresentationTimingSnapshot {
            target_hits: self.target_hits,
            render_readiness_misses: self.render_readiness_misses,
            dispatch_misses: self.dispatch_misses,
            apply_guard_misses: self.apply_guard_misses,
            unreachable_targets: self.unreachable_targets,
        }
    }

    pub(crate) fn observe_pageflip(
        &mut self,
        output_generation: u64,
        mode_key: KmsModeTimingKey,
        outcome: KmsPresentationOutcome,
    ) -> bool {
        self.observe_pageflip_with_evidence(output_generation, mode_key, outcome)
            .accepted
    }

    pub(crate) fn observe_pageflip_with_evidence(
        &mut self,
        output_generation: u64,
        mode_key: KmsModeTimingKey,
        outcome: KmsPresentationOutcome,
    ) -> KmsPresentationTimingObservation {
        let apply_guard_before_ns = self.adaptive_apply_guard_ns;
        if self.output_generation != output_generation || self.mode.key() != mode_key {
            return KmsPresentationTimingObservation {
                accepted: false,
                apply_guard_before_ns,
                apply_guard_after_ns: apply_guard_before_ns,
                apply_guard_increased: false,
                apply_guard_cap_hit: false,
            };
        }
        let mut apply_guard_cap_hit = false;
        match outcome {
            KmsPresentationOutcome::TargetHit => {
                self.target_hits = self.target_hits.saturating_add(1);
                self.stable_target_hits = self.stable_target_hits.saturating_add(1);
                if self.stable_target_hits >= APPLY_HIT_DECAY_SAMPLES {
                    self.stable_target_hits = 0;
                    let decay = (self.adaptive_apply_guard_ns / APPLY_HIT_DECAY_SAMPLES as u64)
                        .max(APPLY_GUARD_STEP_NS);
                    self.adaptive_apply_guard_ns = self
                        .adaptive_apply_guard_ns
                        .saturating_sub(decay)
                        .max(MIN_ADAPTIVE_APPLY_GUARD_NS);
                }
            }
            KmsPresentationOutcome::RenderReadinessMiss => {
                self.render_readiness_misses = self.render_readiness_misses.saturating_add(1);
                self.stable_target_hits = 0;
            }
            KmsPresentationOutcome::KmsDispatchMiss => {
                self.dispatch_misses = self.dispatch_misses.saturating_add(1);
                self.stable_target_hits = 0;
            }
            KmsPresentationOutcome::KmsApplyGuardMiss => {
                self.apply_guard_misses = self.apply_guard_misses.saturating_add(1);
                self.stable_target_hits = 0;
                let requested_apply_guard_ns = self
                    .adaptive_apply_guard_ns
                    .saturating_add(APPLY_GUARD_STEP_NS);
                apply_guard_cap_hit = requested_apply_guard_ns > MAX_ADAPTIVE_APPLY_GUARD_NS;
                self.adaptive_apply_guard_ns =
                    requested_apply_guard_ns.min(MAX_ADAPTIVE_APPLY_GUARD_NS);
            }
        }
        let apply_guard_after_ns = self.adaptive_apply_guard_ns;
        KmsPresentationTimingObservation {
            accepted: true,
            apply_guard_before_ns,
            apply_guard_after_ns,
            apply_guard_increased: apply_guard_after_ns > apply_guard_before_ns,
            apply_guard_cap_hit,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::native_output::presentation::kms_timing::{
        KmsModeTiming, KmsPresentationOutcome, KmsPresentationTiming, KmsPresentationTimingModel,
        KmsSubmitWindow,
    };

    fn mode(clock: u32, htotal: u16, vtotal: u16) -> drm_mode_modeinfo {
        drm_mode_modeinfo {
            clock,
            hdisplay: 1920,
            hsync_start: 2008,
            hsync_end: 2052,
            htotal,
            vdisplay: 1080,
            vsync_start: 1084,
            vsync_end: 1089,
            vtotal,
            ..drm_mode_modeinfo::default()
        }
    }

    #[test]
    fn same_refresh_with_different_blanking_has_different_mode_identity() {
        let reduced = KmsModeTiming::from_mode(&mode(325_000, 2080, 1111), 6_060_606);
        let expanded = KmsModeTiming::from_mode(&mode(325_000, 2200, 1050), 6_060_606);

        assert_ne!(reduced.key(), expanded.key());
    }

    #[test]
    fn malformed_mode_does_not_panic_or_claim_known_blanking() {
        let timing = KmsModeTiming::from_mode(&mode(0, 0, 0), 6_060_606);

        assert_eq!(timing.blanking_interval_ns(), None);
        assert_eq!(timing.refresh_interval_ns(), 6_060_606);
    }

    #[test]
    fn earliest_submit_is_not_a_submit_deadline() {
        let window = KmsSubmitWindow::try_new(100, 40, 20, 20).unwrap();

        assert_eq!(window.earliest_submit_ns(), 40);
        assert_eq!(window.commit_complete_deadline_ns(), 80);
        assert_eq!(window.worker_wake_at_ns(), 60);
        assert!(!window.is_dispatch_miss_at(70));
    }

    #[test]
    fn fixed_kms_timing_preserves_the_exact_submit_window() {
        let window = KmsSubmitWindow::try_new(100, 40, 20, 20).unwrap();
        let timing = KmsPresentationTiming::Fixed(window);

        assert_eq!(timing.fixed_submit_window(), Some(window));
        assert_eq!(timing.earliest_submit_ns(), 40);
        assert_eq!(timing.worker_wake_at_ns(), 60);
        assert_eq!(timing.fixed_commit_complete_deadline_ns(), Some(80));
        assert_eq!(timing.dispatch_budget_ns(), Some(20));
        assert_eq!(timing.apply_guard_ns(), Some(20));
    }

    #[test]
    fn variable_kms_timing_has_no_fixed_deadline_or_dispatch_window() {
        let timing = KmsPresentationTiming::variable(40);

        assert_eq!(timing.earliest_submit_ns(), 40);
        assert_eq!(timing.worker_wake_at_ns(), 40);
        assert_eq!(timing.fixed_submit_window(), None);
        assert_eq!(timing.fixed_commit_complete_deadline_ns(), None);
        assert_eq!(timing.dispatch_budget_ns(), None);
        assert_eq!(timing.apply_guard_ns(), None);
        assert!(!timing.is_eligible_at(39));
        assert!(timing.is_eligible_at(40));
        assert_eq!(timing.fixed_deadline_miss_at(101), None);
    }

    #[test]
    fn impossible_window_is_explicit() {
        let error = KmsSubmitWindow::try_new(100, 90, 20, 20).unwrap_err();

        assert_eq!(error.earliest_submit_ns(), 90);
        assert_eq!(error.commit_complete_deadline_ns(), 80);
    }

    #[test]
    fn late_worker_wake_before_completion_deadline_is_not_dispatch_miss() {
        let window = KmsSubmitWindow::try_new(100, 40, 20, 20).unwrap();

        assert_eq!(
            KmsPresentationOutcome::classify(&window, Some(50), 79, 4, 4),
            KmsPresentationOutcome::TargetHit
        );
    }

    #[test]
    fn submit_after_completion_deadline_is_dispatch_miss() {
        let window = KmsSubmitWindow::try_new(100, 40, 20, 20).unwrap();

        assert_eq!(
            KmsPresentationOutcome::classify(&window, Some(50), 81, 4, 5),
            KmsPresentationOutcome::KmsDispatchMiss
        );
    }

    #[test]
    fn on_time_submit_with_target_miss_is_apply_guard_miss() {
        let window = KmsSubmitWindow::try_new(100, 40, 20, 20).unwrap();

        assert_eq!(
            KmsPresentationOutcome::classify(&window, Some(50), 79, 4, 5),
            KmsPresentationOutcome::KmsApplyGuardMiss
        );
    }

    #[test]
    fn late_payload_is_render_readiness_miss_before_worker_blame() {
        let window = KmsSubmitWindow::try_new(100, 40, 20, 20).unwrap();

        assert_eq!(
            KmsPresentationOutcome::classify(&window, Some(81), 90, 4, 5),
            KmsPresentationOutcome::RenderReadinessMiss
        );
    }

    #[test]
    fn render_latch_margin_jumps_on_a_late_render_and_halves_per_half_life() {
        let timing = KmsModeTiming::from_mode(&mode(325_000, 2200, 1125), 6_060_606);
        let mut model = KmsPresentationTimingModel::new(timing, 7);
        let start = 10_000_000_000;
        assert_eq!(
            model.render_latch_margin_ns(start),
            RENDER_LATCH_BASE_MARGIN_NS
        );

        model.note_render_readiness_lateness(start, 600_000);
        let raised = 600_000 + RENDER_LATCH_BASE_MARGIN_NS;
        assert_eq!(
            model.render_latch_margin_ns(start),
            RENDER_LATCH_BASE_MARGIN_NS + raised
        );
        let halved = model.render_latch_margin_ns(start + RENDER_LATCH_HALF_LIFE_NS);
        assert!(halved.abs_diff(RENDER_LATCH_BASE_MARGIN_NS + raised / 2) <= 1);

        // Misses accumulate on the decayed value, bounded by 3 ms or half a
        // refresh.
        for step in 1..=10 {
            model.note_render_readiness_lateness(start + step, 2_000_000);
        }
        assert_eq!(
            model.render_latch_margin_ns(start + 10),
            RENDER_LATCH_BASE_MARGIN_NS + MAX_RENDER_LATCH_EXTRA_NS
        );
    }

    #[test]
    fn apply_guard_learning_is_runtime_owned_and_bounded() {
        let timing = KmsModeTiming::from_mode(&mode(325_000, 2200, 1125), 6_060_606);
        let mut model = KmsPresentationTimingModel::new(timing, 7);
        let initial = model.adaptive_apply_guard_ns();

        assert!(model.observe_pageflip(7, timing.key(), KmsPresentationOutcome::KmsApplyGuardMiss));
        assert!(model.adaptive_apply_guard_ns() > initial);
        let after_miss = model.adaptive_apply_guard_ns();
        for _ in 0..16 {
            assert!(model.observe_pageflip(7, timing.key(), KmsPresentationOutcome::TargetHit));
        }
        assert!(model.adaptive_apply_guard_ns() < after_miss);
    }

    #[test]
    fn hit_decay_stops_at_the_latch_margin_floor() {
        let timing = KmsModeTiming::from_mode(&mode(325_000, 2200, 1125), 6_060_606);
        let mut model = KmsPresentationTimingModel::new(timing, 7);
        for _ in 0..10_000 {
            model.observe_pageflip(7, timing.key(), KmsPresentationOutcome::TargetHit);
        }
        assert_eq!(model.adaptive_apply_guard_ns(), MIN_ADAPTIVE_APPLY_GUARD_NS);

        model.observe_pageflip(7, timing.key(), KmsPresentationOutcome::KmsApplyGuardMiss);
        assert_eq!(
            model.adaptive_apply_guard_ns(),
            MIN_ADAPTIVE_APPLY_GUARD_NS + APPLY_GUARD_STEP_NS
        );
    }

    #[test]
    fn stale_pageflip_cannot_tune_current_apply_model() {
        let old_timing = KmsModeTiming::from_mode(&mode(325_000, 2200, 1125), 6_060_606);
        let new_timing = KmsModeTiming::from_mode(&mode(326_000, 2200, 1125), 6_060_606);
        let mut model = KmsPresentationTimingModel::new(new_timing, 8);
        let guard = model.adaptive_apply_guard_ns();

        assert!(!model.observe_pageflip(
            7,
            old_timing.key(),
            KmsPresentationOutcome::KmsApplyGuardMiss
        ));
        assert_eq!(model.adaptive_apply_guard_ns(), guard);
    }

    #[test]
    fn apply_observation_reports_acceptance_and_guard_change() {
        let timing = KmsModeTiming::from_mode(&mode(325_000, 2200, 1125), 6_060_606);
        let mut model = KmsPresentationTimingModel::new(timing, 7);
        let observation = model.observe_pageflip_with_evidence(
            7,
            timing.key(),
            KmsPresentationOutcome::KmsApplyGuardMiss,
        );

        assert!(observation.accepted);
        assert!(observation.apply_guard_increased);
        assert!(!observation.apply_guard_cap_hit);
        assert_eq!(
            observation.apply_guard_after_ns,
            observation
                .apply_guard_before_ns
                .saturating_add(APPLY_GUARD_STEP_NS)
        );
    }

    #[test]
    fn saturated_apply_guard_is_accepted_but_not_recovery_evidence() {
        let timing = KmsModeTiming::from_mode(&mode(325_000, 2200, 1125), 6_060_606);
        let mut model = KmsPresentationTimingModel::new(timing, 7);
        for _ in 0..100 {
            model.observe_pageflip(7, timing.key(), KmsPresentationOutcome::KmsApplyGuardMiss);
        }
        let observation = model.observe_pageflip_with_evidence(
            7,
            timing.key(),
            KmsPresentationOutcome::KmsApplyGuardMiss,
        );

        assert!(observation.accepted);
        assert!(!observation.apply_guard_increased);
        assert!(observation.apply_guard_cap_hit);
        assert_eq!(
            observation.apply_guard_after_ns,
            observation.apply_guard_before_ns
        );
    }

    #[test]
    fn partially_clipped_apply_guard_reports_cap_hit() {
        let timing = KmsModeTiming::from_mode(&mode(325_000, 2200, 1125), 6_060_606);
        let mut model = KmsPresentationTimingModel::new(timing, 7);

        for _ in 0..APPLY_HIT_DECAY_SAMPLES {
            model.observe_pageflip(7, timing.key(), KmsPresentationOutcome::TargetHit);
        }
        while model.adaptive_apply_guard_ns() + APPLY_GUARD_STEP_NS <= MAX_ADAPTIVE_APPLY_GUARD_NS {
            model.observe_pageflip(7, timing.key(), KmsPresentationOutcome::KmsApplyGuardMiss);
        }
        let before = model.adaptive_apply_guard_ns();
        assert!(before < MAX_ADAPTIVE_APPLY_GUARD_NS);
        assert!(MAX_ADAPTIVE_APPLY_GUARD_NS - before < APPLY_GUARD_STEP_NS);

        let observation = model.observe_pageflip_with_evidence(
            7,
            timing.key(),
            KmsPresentationOutcome::KmsApplyGuardMiss,
        );

        assert_eq!(observation.apply_guard_before_ns, before);
        assert_eq!(
            observation.apply_guard_after_ns,
            MAX_ADAPTIVE_APPLY_GUARD_NS
        );
        assert!(observation.apply_guard_increased);
        assert!(observation.apply_guard_cap_hit);
    }
}
