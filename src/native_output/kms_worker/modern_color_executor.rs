//! Explicit opt-in executor for full composed primary and color transitions.
//! No production startup path yet: mode restoration and all ordinary
//! modern-session presentation paths must be integrated first.
use super::super::payload::{KmsCursorUpdate, KmsPrimaryUpdate, KmsTestOnlyPolicy};
use super::{
    KmsCommitExecutor, KmsCommitJob, KmsCommitWorkerHandle, KmsCommitWorkerStartError,
    KmsWorkerSubmission, KmsWorkerSubmitFailure,
};
use crate::native_output::runtime::AtomicCommitKind;
use oblivion_one::compositor::OutputPresentationMode;
use oblivion_one::native::kms::color_transaction::ColorTransitionKind;
use oblivion_one::native::kms::{
    AtomicKmsErrorKind,
    color_executor::{
        ModernCursorQualification, ModernCursorRequest, ModernPrimaryExecutor,
        ModernPrimaryQualification, ModernPrimaryRequest,
    },
};
use std::{
    os::fd::AsFd,
    sync::{Arc, Mutex},
};

struct ModernColorWorkerExecutor {
    executor: ModernPrimaryExecutor,
    qualified: Mutex<Option<(super::KmsCommitBundleIdentity, ModernQualification)>>,
}

enum ModernQualification {
    Primary(ModernPrimaryQualification),
    Cursor(ModernCursorQualification),
}

fn cursor_args(job: &KmsCommitJob) -> Result<ModernCursorRequest<'_>, KmsWorkerSubmitFailure> {
    if !matches!(job.kind, AtomicCommitKind::PlaneDelta { .. })
        || !matches!(job.primary, KmsPrimaryUpdate::Unchanged)
        || job.owners.primary().is_some()
        || job.owners.cursor().is_none()
        || job.owners.color().is_some()
        || !job.overlay.is_unchanged()
        || job.presentation_mode() != OutputPresentationMode::Vsync
        || job.test_policy.effective() != KmsTestOnlyPolicy::Required
        || job.validate_executable_contract().is_err()
    {
        return Err(unsupported(
            "modern cursor requires exact independent fixed cursor ownership",
        ));
    }
    let cursor = match &job.cursor {
        KmsCursorUpdate::Set(state) => Some(state),
        KmsCursorUpdate::Disable => None,
        KmsCursorUpdate::Unchanged => {
            return Err(unsupported("modern cursor must change cursor state"));
        }
    };
    Ok(ModernCursorRequest {
        output: job.output_id,
        epoch: job.output_epoch.get(),
        crtc: job.crtc_id,
        token: job.token,
        cursor,
        cursor_input_fence: job.cursor_pin.as_ref().and_then(|pin| pin.acquire_fence()),
    })
}

fn unsupported(detail: &'static str) -> KmsWorkerSubmitFailure {
    KmsWorkerSubmitFailure::new(AtomicKmsErrorKind::Unsupported, detail)
}

fn validate_job(job: &KmsCommitJob) -> Result<(), KmsWorkerSubmitFailure> {
    if job.presentation_mode() != OutputPresentationMode::Vsync
        || job.test_policy.effective() != KmsTestOnlyPolicy::Required
        || !job.primary_coverage.is_complete()
        || job.validate_executable_contract().is_err()
    {
        return Err(unsupported(
            "modern color executor requires an exact fixed primary bundle",
        ));
    }
    if job.owners.color().is_none()
        && (!matches!(job.kind, AtomicCommitKind::CompositedPrimary { .. })
            || job.owners.primary().is_none())
    {
        return Err(unsupported(
            "modern executor requires explicit color or complete composed primary",
        ));
    }
    // The present renderer has no per-surface nonidentity color contract.
    // Numerical agreement and atomic TEST_ONLY are not renderer evidence.
    // Restoration/bypass stays legal; an Apply must fail before any ioctl.
    if job.owners.color().is_some_and(|batch| {
        batch
            .changes()
            .iter()
            .any(|change| change.kind == ColorTransitionKind::Apply)
    }) {
        return Err(unsupported(
            "nonidentity offload requires renderer equivalence evidence",
        ));
    }
    Ok(())
}

fn args<'a>(
    executor: &ModernPrimaryExecutor,
    job: &'a KmsCommitJob,
    overlays: &'a [oblivion_one::native::kms::AtomicOverlayUpdate],
) -> Result<ModernPrimaryRequest<'a>, KmsWorkerSubmitFailure> {
    validate_job(job)?;
    if !job
        .overlay
        .kms_updates()
        .is_ok_and(|updates| updates.as_slice() == overlays)
    {
        return Err(unsupported(
            "modern prepared overlays differ from owned job",
        ));
    }

    let KmsPrimaryUpdate::Framebuffer {
        framebuffer,
        in_fence,
        request_out_fence,
    } = &job.primary
    else {
        return Err(unsupported(
            "modern color executor requires a primary framebuffer",
        ));
    };
    let (scope, geometry, kind) = match job.owners.color().and_then(|batch| batch.primary()) {
        Some(program) => (
            program.scope(),
            job.primary_geometry.ok_or_else(|| {
                unsupported("modern color executor requires explicit primary geometry")
            })?,
            program.kind,
        ),
        None => {
            let (scope, geometry) = executor
                .identity_scope_geometry(*framebuffer, job.primary_geometry)
                .map_err(|error| KmsWorkerSubmitFailure { error })?;
            if scope.output != job.output_id
                || scope.epoch != job.output_epoch.get()
                || scope.crtc != job.crtc_id
            {
                return Err(unsupported("modern composed frame scope mismatch"));
            }
            (scope, geometry, ColorTransitionKind::Restore)
        }
    };
    let cursor = match &job.cursor {
        KmsCursorUpdate::Set(state) => Some(state),
        _ => None,
    };
    Ok(ModernPrimaryRequest {
        framebuffer: *framebuffer,
        token: job.token,
        geometry,
        cursor,
        touch_cursor: !matches!(job.cursor, KmsCursorUpdate::Unchanged),
        overlays,
        input_fence: in_fence.as_ref().map(AsFd::as_fd),
        cursor_input_fence: job.cursor_pin.as_ref().and_then(|pin| pin.acquire_fence()),
        request_out_fence: *request_out_fence,
        content_type: job.content_type(),
        scope,
        kind,
    })
}

impl KmsCommitExecutor for ModernColorWorkerExecutor {
    fn modern_color_contract(&self) -> bool {
        true
    }

    fn overlay_test_color_revision(&self) -> Option<u64> {
        None
    }

    fn test_with_prepared_overlays(
        &self,
        job: &KmsCommitJob,
        overlays: &[oblivion_one::native::kms::AtomicOverlayUpdate],
    ) -> Result<(), KmsWorkerSubmitFailure> {
        if !job
            .overlay
            .kms_updates()
            .is_ok_and(|updates| updates.as_slice() == overlays)
        {
            return Err(unsupported(
                "modern prepared overlay test differs from owned job",
            ));
        }
        self.test_only(job)
    }

    fn submit_with_prepared_overlays(
        &self,
        job: &KmsCommitJob,
        overlays: &[oblivion_one::native::kms::AtomicOverlayUpdate],
        _deltas: bool,
        _confirmed: Option<(
            OutputPresentationMode,
            oblivion_one::compositor::DrmContentType,
        )>,
        _confirmed_overlays: &[oblivion_one::native::kms::AtomicOverlayUpdate],
        _geometry: Option<oblivion_one::native::kms::AtomicPlaneGeometry>,
        _cursor: Option<oblivion_one::native::kms::AtomicCursorVisualState>,
    ) -> Result<KmsWorkerSubmission, KmsWorkerSubmitFailure> {
        if !job
            .overlay
            .kms_updates()
            .is_ok_and(|updates| updates.as_slice() == overlays)
        {
            return Err(unsupported(
                "modern prepared overlay submit differs from owned job",
            ));
        }
        self.submit(job)
    }

    fn test_only(&self, job: &KmsCommitJob) -> Result<(), KmsWorkerSubmitFailure> {
        let mut slot = self.qualified.lock().unwrap_or_else(|p| p.into_inner());
        // Never retain successful evidence from a different job when the
        // next candidate fails its local contract or atomic qualification.
        *slot = None;
        let proof = if matches!(job.kind, AtomicCommitKind::PlaneDelta { .. }) {
            ModernQualification::Cursor(
                self.executor
                    .test_cursor(cursor_args(job)?)
                    .map_err(|error| KmsWorkerSubmitFailure { error })?,
            )
        } else {
            let overlays = job
                .overlay
                .kms_updates()
                .map_err(|error| KmsWorkerSubmitFailure { error })?;
            let args = args(&self.executor, job, &overlays)?;
            let transition = job.owners.color().map(|program| program.batch().clone());
            ModernQualification::Primary(
                self.executor
                    .test_primary(args, transition)
                    .map_err(|error| KmsWorkerSubmitFailure { error })?,
            )
        };
        *slot = Some((job.identity(), proof));
        Ok(())
    }

    fn submit(&self, job: &KmsCommitJob) -> Result<KmsWorkerSubmission, KmsWorkerSubmitFailure> {
        let mut slot = self.qualified.lock().unwrap_or_else(|p| p.into_inner());
        let (identity, mut proof) = slot
            .take()
            .ok_or_else(|| unsupported("modern color submission lacks TEST_ONLY qualification"))?;
        if identity != job.identity() {
            return Err(unsupported(
                "modern color qualification belongs to a different bundle",
            ));
        }
        let result = match &mut proof {
            ModernQualification::Cursor(proof) => {
                self.executor.submit_cursor(cursor_args(job)?, proof)
            }
            ModernQualification::Primary(proof) => {
                let overlays = job
                    .overlay
                    .kms_updates()
                    .map_err(|error| KmsWorkerSubmitFailure { error })?;
                let args = args(&self.executor, job, &overlays)?;
                job.validate_direct_fence_before_submit()
                    .map_err(|error| KmsWorkerSubmitFailure { error })?;
                self.executor.submit_primary(
                    args,
                    job.owners.color().map(|program| program.batch()),
                    proof,
                )
            }
        };
        match result {
            Ok(submission) => Ok(KmsWorkerSubmission {
                out_fence: submission.out_fence,
                omitted_properties: 0,
            }),
            Err(error) => {
                // The bounded worker busy retry will re-test the complete
                // request. All other failures consume this qualification.
                if error.kind == AtomicKmsErrorKind::Busy {
                    *slot = Some((identity, proof));
                }
                Err(KmsWorkerSubmitFailure { error })
            }
        }
    }
}

impl KmsCommitWorkerHandle {
    /// The caller must have a fully initialized modern DRM session and
    /// own its teardown boundary. Not called by normal runtime startup.
    pub(crate) fn start_modern_color(
        executor: ModernPrimaryExecutor,
    ) -> Result<Self, KmsCommitWorkerStartError> {
        Self::start(Arc::new(ModernColorWorkerExecutor {
            executor,
            qualified: Mutex::new(None),
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn modern_color_worker_accepts_independent_owned_cursor_only() {
        use crate::native_output::kms_worker::KmsBundleOwners;
        use crate::native_output::presentation::plane::CursorRevision;
        use crate::native_output::{OutputReleasePlan, OutputTransaction};
        use oblivion_one::native::scheduler::NativeOutputPacingMode;
        let mut job = crate::native_output::kms_worker::tests::test_job(101);
        job.kind = AtomicCommitKind::PlaneDelta {
            transaction_id: job.transaction_id,
            cursor_epoch: 101,
            framebuffer_id: None,
        };
        job.primary = KmsPrimaryUpdate::Unchanged;
        job.cursor = KmsCursorUpdate::Disable;
        job.test_policy.primary = KmsTestOnlyPolicy::Required;
        let transaction = OutputTransaction::cursor_plane_delta(
            job.output_id,
            job.transaction_id,
            job.output_epoch.get(),
            job.queued_at,
            job.fixed_target().unwrap(),
            NativeOutputPacingMode::ReactiveDouble,
            101,
            None,
            OutputReleasePlan::Pageflip,
        )
        .unwrap();
        job.owners = KmsBundleOwners::for_transaction(
            job.kind,
            Arc::new(transaction),
            Some(CursorRevision::initial()),
            None,
        )
        .unwrap();
        assert!(cursor_args(&job).is_ok());
        job.cursor = KmsCursorUpdate::Unchanged;
        assert!(cursor_args(&job).is_err());
        job.cursor = KmsCursorUpdate::Disable;
        job.test_policy.primary = KmsTestOnlyPolicy::Skip;
        assert!(cursor_args(&job).is_err());
    }

    #[test]
    fn modern_color_worker_accepts_owned_full_composed_primary_without_color_pin() {
        use crate::native_output::kms_worker::KmsBundleOwners;
        use crate::native_output::{OutputSlotId, OutputTransaction};
        use oblivion_one::{
            compositor::CompositorFrameBatchId, native::scheduler::NativeOutputPacingMode,
        };
        use std::num::NonZeroU64;
        let mut job = crate::native_output::kms_worker::tests::test_job(100);
        let target = job.fixed_target().unwrap();
        job.kind = AtomicCommitKind::CompositedPrimary {
            transaction_id: job.transaction_id,
            frame_id: 100,
            framebuffer_id: 42,
        };
        let transaction = OutputTransaction::composited(
            job.output_id,
            job.transaction_id,
            job.output_epoch.get(),
            job.queued_at,
            target,
            NativeOutputPacingMode::ReactiveDouble,
            100,
            1,
            1,
            OutputSlotId::new(0).unwrap(),
            42,
            None,
            CompositorFrameBatchId::new(NonZeroU64::new(100).unwrap()),
        )
        .unwrap();
        job.owners =
            KmsBundleOwners::for_transaction(job.kind, Arc::new(transaction), None, None).unwrap();
        assert!(validate_job(&job).is_err());
        job.test_policy.primary = KmsTestOnlyPolicy::Required;
        assert!(validate_job(&job).is_ok());
        assert!(job.owners.color().is_none());
        job.kind = AtomicCommitKind::DirectPrimary {
            transaction_id: job.transaction_id,
            direct_token: job.token,
            framebuffer_id: 42,
        };
        assert!(validate_job(&job).is_err());
    }

    #[test]
    fn modern_color_worker_rejects_legacy_payload_without_qualification() {
        let job = crate::native_output::kms_worker::tests::test_job(99);
        assert!(validate_job(&job).is_err());
    }
}
