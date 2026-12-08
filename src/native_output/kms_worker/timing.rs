//! Binary-runtime KMS worker integration for dispatch timing.

use crate::native_output::presentation::kms_timing::KmsModeTimingKey;
use crate::native_output::runtime::AtomicCommitKind;
pub(crate) use oblivion_one::native::kms_worker_dispatch_timing::{
    DISPATCH_GUARD_NS, KmsWorkerDispatchModel,
    KmsWorkerDispatchTailObservation, dispatch_fairness,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum KmsServiceClass {
    Primary,
    CursorPlaneDelta,
    DirectScanout,
    OverlayDelta,
}

impl KmsServiceClass {
    pub(crate) const fn from_kind(kind: AtomicCommitKind) -> Self {
        match kind {
            AtomicCommitKind::CompositedPrimary { .. } => Self::Primary,
            AtomicCommitKind::PlaneDelta { .. } => Self::CursorPlaneDelta,
            AtomicCommitKind::DirectPrimary { .. } => Self::DirectScanout,
            AtomicCommitKind::OverlayDelta { .. } => Self::OverlayDelta,
        }
    }
}

// Each worker owns one live DRM submitter. Histories are therefore
// device-local; never transfer measurements across GPU/driver lifetimes.
// Separate VSync, VRR, async and VRR+async cost distributions even when
// they share a CRTC. Allocate additional history only on first use.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct KmsDispatchModels {
    classes: [ServiceHistory; 4],
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct DispatchDomain {
    output: oblivion_one::core::OutputId,
    generation: u64,
    crtc: u32,
    mode: Option<KmsModeTimingKey>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ServiceHistory {
    cursor: bool,
    active: usize,
    domain: Option<DispatchDomain>,
    models: [Option<KmsWorkerDispatchModel>; 4],
    published: [(u64, u64); 4],
}

impl ServiceHistory {
    fn new(cursor: bool) -> Self {
        let mut history = Self {
            cursor,
            active: 0,
            domain: None,
            models: Default::default(),
            published: [(0, 0); 4],
        };
        history.select(0);
        history
    }

    fn select(&mut self, mode: usize) {
        self.active = mode;
        let cursor = self.cursor;
        self.models[mode].get_or_insert_with(|| {
            if cursor { KmsWorkerDispatchModel::cursor() } else { KmsWorkerDispatchModel::default() }
        });
    }

    fn reset(&mut self) {
        for model in self.models.iter_mut().flatten() {
            if self.cursor { model.reset_cursor_state(); } else { model.reset_dispatch_state(); }
        }
        self.published.fill((0, 0));
    }
}

impl Default for KmsDispatchModels {
    fn default() -> Self {
        Self { classes: std::array::from_fn(|index| ServiceHistory::new(index == 1)) }
    }
}

impl KmsDispatchModels {
    fn index(class: KmsServiceClass) -> usize {
        match class {
            KmsServiceClass::Primary => 0,
            KmsServiceClass::CursorPlaneDelta => 1,
            KmsServiceClass::DirectScanout => 2,
            KmsServiceClass::OverlayDelta => 3,
        }
    }

    pub(crate) fn model_mut(&mut self, class: KmsServiceClass) -> &mut KmsWorkerDispatchModel {
        let history = &mut self.classes[Self::index(class)];
        history.models[history.active].as_mut().expect("selected dispatch history")
    }

    pub(crate) fn model(&self, class: KmsServiceClass) -> &KmsWorkerDispatchModel {
        let history = &self.classes[Self::index(class)];
        history.models[history.active].as_ref().expect("selected dispatch history")
    }

    /// Fixed-mode compatibility for existing unit tests.
    #[cfg(test)]
    pub(crate) fn bind_service_domain(
        &mut self, class: KmsServiceClass, output: oblivion_one::core::OutputId,
        generation: u64, crtc: u32, mode: Option<KmsModeTimingKey>,
    ) {
        self.bind_presentation_domain(class, output, generation, crtc, mode,
            oblivion_one::compositor::OutputPresentationMode::Vsync);
    }

    pub(crate) fn bind_presentation_domain(
        &mut self,
        class: KmsServiceClass,
        output: oblivion_one::core::OutputId,
        generation: u64,
        crtc: u32,
        mode: Option<KmsModeTimingKey>,
        presentation: oblivion_one::compositor::OutputPresentationMode,
    ) {
        use oblivion_one::compositor::OutputPresentationMode::*;
        let history = &mut self.classes[Self::index(class)];
        let previous = history.domain;
        let same_output = previous.is_some_and(|old| old.output == output
            && old.generation == generation && old.crtc == crtc);
        let mode = if same_output { mode.or(previous.and_then(|old| old.mode)) } else { mode };
        let next = DispatchDomain { output, generation, crtc, mode };
        if previous != Some(next) {
            if previous.is_some() { history.reset(); }
            history.domain = Some(next);
        }
        history.select(match presentation {
            Vsync => 0, AdaptiveSync => 1, Async => 2, AdaptiveAsync => 3,
        });
    }

    /// The existing reactor API requests a class-only budget. Publish the
    /// conservative envelope of observed modes without recomputing their
    /// percentiles. The worker itself still uses only its active history.
    pub(crate) fn publish_active_budget(&mut self, class: KmsServiceClass, budget: u64, tail: u64) -> (u64, u64) {
        let history = &mut self.classes[Self::index(class)];
        history.published[history.active] = (budget, tail);
        history.published.iter().copied().fold((0, 0), |a, b| (a.0.max(b.0), a.1.max(b.1)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn primary_and_cursor_dispatch_histories_are_independent() {
        let mut models = KmsDispatchModels::default();
        let cursor_budget = models
            .model(KmsServiceClass::CursorPlaneDelta)
            .budget()
            .dispatch_budget_ns;
        let primary_budget = models
            .model(KmsServiceClass::Primary)
            .budget()
            .dispatch_budget_ns;

        for _ in 0..16 {
            let primary = models.model_mut(KmsServiceClass::Primary);
            primary.record_fixed_timed_wake(25_000_000);
            primary.record_worker_service(10_000_000, 10_000_000, 25_000_000);
            primary.observe_submission_deadline(1_000_000, 26_000_000, true, true);
        }

        assert_eq!(
            models
                .model(KmsServiceClass::CursorPlaneDelta)
                .budget()
                .dispatch_budget_ns,
            cursor_budget
        );
        assert!(
            models
                .model(KmsServiceClass::Primary)
                .budget()
                .dispatch_budget_ns
                > primary_budget
        );
    }

    #[test]
    fn service_domain_change_resets_only_affected_history() {
        let job = super::super::tests::test_job(1);
        let mut models = KmsDispatchModels::default();
        let class = KmsServiceClass::Primary;
        models.bind_service_domain(class, job.output_id, 1, 7, None);
        models.model_mut(class).record_worker_service(100, 200, 300);
        models.model_mut(KmsServiceClass::DirectScanout).record_worker_service(500, 500, 1000);
        models.bind_service_domain(class, job.output_id, 1, 7, None);
        assert_eq!(models.model(class).dispatch_budget_ns(), DISPATCH_GUARD_NS + 300);
        models.bind_service_domain(class, job.output_id, 1, 8, None);
        assert_eq!(models.model(class).dispatch_budget_ns(), DISPATCH_GUARD_NS);
        assert_eq!(models.model(KmsServiceClass::DirectScanout).dispatch_budget_ns(), DISPATCH_GUARD_NS + 1000);
    }

    #[test]
    fn vrr_and_fixed_histories_survive_switches_without_cross_training() {
        use oblivion_one::compositor::OutputPresentationMode::{Vsync, AdaptiveSync};
        let mut models = KmsDispatchModels::default();
        let class = KmsServiceClass::Primary;
        let output = super::super::tests::test_job(1).output_id;
        models.bind_presentation_domain(class, output, 1, 7, None, Vsync);
        models.model_mut(class).record_worker_service(100, 200, 300);
        assert_eq!(models.publish_active_budget(class, 50_300, 0), (50_300, 0));
        models.bind_presentation_domain(class, output, 1, 7, None, AdaptiveSync);
        assert_eq!(models.model(class).dispatch_budget_ns(), DISPATCH_GUARD_NS);
        models.model_mut(class).record_worker_service(1000, 2000, 3000);
        assert_eq!(models.publish_active_budget(class, 53_000, 0), (53_000, 0));
        models.bind_presentation_domain(class, output, 1, 7, None, Vsync);
        assert_eq!(models.model(class).dispatch_budget_ns(), DISPATCH_GUARD_NS + 300);
        assert_eq!(models.publish_active_budget(class, 50_300, 0), (53_000, 0));
        models.bind_presentation_domain(class, output, 2, 7, None, Vsync);
        assert_eq!(models.model(class).dispatch_budget_ns(), DISPATCH_GUARD_NS);
        assert_eq!(models.publish_active_budget(class, DISPATCH_GUARD_NS, 0), (DISPATCH_GUARD_NS, 0));
    }

    #[test]
    fn output_generation_rebind_resets_cursor_dispatch_history() {
        let mut models = KmsDispatchModels::default();
        models.bind_service_domain(KmsServiceClass::CursorPlaneDelta, oblivion_one::core::OutputId::from_raw(1).unwrap(), 3, 7, None);
        let cursor = models.model_mut(KmsServiceClass::CursorPlaneDelta);
        cursor.record_fixed_timed_wake(10_000_000);
        cursor.record_worker_service(2_000_000, 3_000_000, 4_000_000);
        cursor.observe_submission_deadline(1_000_000, 2_000_000, true, true);
        assert!(
            models
                .model(KmsServiceClass::CursorPlaneDelta)
                .adaptive_tail_guard_ns()
                > 0
        );

        models.bind_service_domain(KmsServiceClass::CursorPlaneDelta, oblivion_one::core::OutputId::from_raw(1).unwrap(), 4, 7, None);

        let cursor = models.model(KmsServiceClass::CursorPlaneDelta);
        assert_eq!(cursor.adaptive_tail_guard_ns(), 0);
        assert_eq!(cursor.budget().wake_lateness_ns, 0);
        assert_eq!(cursor.budget().dispatch_budget_ns, DISPATCH_GUARD_NS);
    }

    #[test]
    fn mode_rebind_resets_cursor_dispatch_history_without_changing_generation() {
        use crate::native_output::presentation::kms_timing::KmsModeTiming;
        use drm_sys::drm_mode_modeinfo;

        let first_mode = KmsModeTiming::from_mode(&drm_mode_modeinfo::default(), 16_000_000).key();
        let mut changed_mode = drm_mode_modeinfo::default();
        changed_mode.hdisplay = 1920;
        let second_mode = KmsModeTiming::from_mode(&changed_mode, 16_000_000).key();

        let mut models = KmsDispatchModels::default();
        models.bind_service_domain(KmsServiceClass::CursorPlaneDelta, oblivion_one::core::OutputId::from_raw(1).unwrap(), 3, 7, Some(first_mode));
        let cursor = models.model_mut(KmsServiceClass::CursorPlaneDelta);
        cursor.record_fixed_timed_wake(10_000_000);
        cursor.record_worker_service(2_000_000, 3_000_000, 4_000_000);
        cursor.observe_submission_deadline(1_000_000, 2_000_000, true, true);
        assert!(
            models
                .model(KmsServiceClass::CursorPlaneDelta)
                .adaptive_tail_guard_ns()
                > 0
        );

        models.bind_service_domain(KmsServiceClass::CursorPlaneDelta, oblivion_one::core::OutputId::from_raw(1).unwrap(), 3, 7, Some(second_mode));

        let cursor = models.model(KmsServiceClass::CursorPlaneDelta);
        assert_eq!(cursor.adaptive_tail_guard_ns(), 0);
        assert_eq!(cursor.budget().wake_lateness_ns, 0);
        assert_eq!(cursor.budget().dispatch_budget_ns, DISPATCH_GUARD_NS);
    }
}
