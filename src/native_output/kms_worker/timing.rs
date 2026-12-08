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

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct KmsDispatchModels {
    primary: KmsWorkerDispatchModel,
    cursor: KmsWorkerDispatchModel,
    direct: KmsWorkerDispatchModel,
    overlay: KmsWorkerDispatchModel,
    cursor_generation: Option<u64>,
    cursor_mode_key: Option<KmsModeTimingKey>,
    service_domains: [Option<DispatchDomain>; 4],
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct DispatchDomain {
    output: oblivion_one::core::OutputId,
    generation: u64,
    crtc: u32,
    mode: Option<KmsModeTimingKey>,
}

impl Default for KmsDispatchModels {
    fn default() -> Self {
        Self {
            primary: KmsWorkerDispatchModel::default(),
            cursor: KmsWorkerDispatchModel::cursor(),
            direct: KmsWorkerDispatchModel::default(),
            overlay: KmsWorkerDispatchModel::default(),
            cursor_generation: None,
            cursor_mode_key: None,
            service_domains: [None; 4],
        }
    }
}

impl KmsDispatchModels {
    pub(crate) fn model_mut(&mut self, class: KmsServiceClass) -> &mut KmsWorkerDispatchModel {
        match class {
            KmsServiceClass::Primary => &mut self.primary,
            KmsServiceClass::CursorPlaneDelta => &mut self.cursor,
            KmsServiceClass::DirectScanout => &mut self.direct,
            KmsServiceClass::OverlayDelta => &mut self.overlay,
        }
    }

    pub(crate) fn model(&self, class: KmsServiceClass) -> &KmsWorkerDispatchModel {
        match class {
            KmsServiceClass::Primary => &self.primary,
            KmsServiceClass::CursorPlaneDelta => &self.cursor,
            KmsServiceClass::DirectScanout => &self.direct,
            KmsServiceClass::OverlayDelta => &self.overlay,
        }
    }

    /// Scope measured costs to the exact output lifetime and known mode.
    /// Variable jobs carry no mode key; retain a known key until a new one
    /// is observed instead of discarding history on every VRR transition.
    pub(crate) fn bind_service_domain(
        &mut self,
        class: KmsServiceClass,
        output: oblivion_one::core::OutputId,
        generation: u64,
        crtc: u32,
        mode: Option<KmsModeTimingKey>,
    ) {
        let index = match class {
            KmsServiceClass::Primary => 0,
            KmsServiceClass::CursorPlaneDelta => 1,
            KmsServiceClass::DirectScanout => 2,
            KmsServiceClass::OverlayDelta => 3,
        };
        let previous = self.service_domains[index];
        let same_output = previous.is_some_and(|old| old.output == output
            && old.generation == generation && old.crtc == crtc);
        let mode = if same_output { mode.or(previous.and_then(|old| old.mode)) } else { mode };
        let next = DispatchDomain { output, generation, crtc, mode };
        if previous != Some(next) {
            if previous.is_some() {
                self.model_mut(class).reset_dispatch_state();
            }
            self.service_domains[index] = Some(next);
        }
    }

    pub(crate) fn rebind_cursor_generation(&mut self, generation: u64) {
        self.rebind_cursor_timing_domain(generation, None);
    }

    pub(crate) fn rebind_cursor_timing_domain(
        &mut self,
        generation: u64,
        mode_key: Option<KmsModeTimingKey>,
    ) {
        if self.cursor_generation != Some(generation) || self.cursor_mode_key != mode_key {
            self.cursor.reset_cursor_state();
            self.cursor_generation = Some(generation);
            self.cursor_mode_key = mode_key;
        }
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
    fn output_generation_rebind_resets_cursor_dispatch_history() {
        let mut models = KmsDispatchModels::default();
        models.rebind_cursor_generation(3);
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

        models.rebind_cursor_generation(4);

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
        models.rebind_cursor_timing_domain(3, Some(first_mode));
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

        models.rebind_cursor_timing_domain(3, Some(second_mode));

        let cursor = models.model(KmsServiceClass::CursorPlaneDelta);
        assert_eq!(cursor.adaptive_tail_guard_ns(), 0);
        assert_eq!(cursor.budget().wake_lateness_ns, 0);
        assert_eq!(cursor.budget().dispatch_budget_ns, DISPATCH_GUARD_NS);
    }
}
