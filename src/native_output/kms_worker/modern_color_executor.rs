//! Explicit opt-in executor for color-program primary transitions.
//! No production startup path yet: mode restoration and all ordinary
//! modern-session presentation paths must be integrated first.
use super::super::payload::{KmsCursorUpdate, KmsPrimaryUpdate, KmsTestOnlyPolicy};
use super::{
    KmsCommitExecutor, KmsCommitJob, KmsCommitWorkerHandle, KmsCommitWorkerStartError,
    KmsWorkerSubmission, KmsWorkerSubmitFailure,
};
use oblivion_one::compositor::OutputPresentationMode;
use oblivion_one::native::kms::{
    AtomicKmsErrorKind,
    color_executor::{ModernPrimaryExecutor, ModernPrimaryQualification, ModernPrimaryRequest},
};
use std::{
    os::fd::AsFd,
    sync::{Arc, Mutex},
};

struct ModernColorWorkerExecutor {
    executor: ModernPrimaryExecutor,
    qualified: Mutex<Option<(super::KmsCommitBundleIdentity, ModernPrimaryQualification)>>,
}

fn unsupported(detail: &'static str) -> KmsWorkerSubmitFailure {
    KmsWorkerSubmitFailure::new(AtomicKmsErrorKind::Unsupported, detail)
}

fn args(job: &KmsCommitJob) -> Result<ModernPrimaryRequest<'_>, KmsWorkerSubmitFailure> {
    if job.presentation_mode() != OutputPresentationMode::Vsync
        || !job.overlay.is_unchanged()
        || job.test_policy.effective() != KmsTestOnlyPolicy::Required
        || !job.primary_coverage.is_complete()
        || job.validate_executable_contract().is_err()
    {
        return Err(unsupported(
            "modern color executor requires an exact fixed primary bundle",
        ));
    }
    let program = job
        .owners
        .color()
        .ok_or_else(|| unsupported("modern color executor requires explicit apply or restore"))?;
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
    let geometry = job
        .primary_geometry
        .ok_or_else(|| unsupported("modern color executor requires explicit primary geometry"))?;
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
        input_fence: in_fence.as_ref().map(AsFd::as_fd),
        request_out_fence: *request_out_fence,
        content_type: job.content_type(),
        scope: program.scope(),
        kind: program.kind(),
    })
}

impl KmsCommitExecutor for ModernColorWorkerExecutor {
    fn overlay_test_color_revision(&self) -> Option<u64> {
        None
    }

    fn test_only(&self, job: &KmsCommitJob) -> Result<(), KmsWorkerSubmitFailure> {
        let mut slot = self.qualified.lock().unwrap_or_else(|p| p.into_inner());
        // Never retain successful evidence from a different job when the
        // next candidate fails its local contract or atomic qualification.
        *slot = None;
        let args = args(job)?;
        let transition = job.owners.color().unwrap().transition_pin().clone();
        let proof = self
            .executor
            .test_primary(args, transition)
            .map_err(|error| KmsWorkerSubmitFailure { error })?;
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
        let args = args(job)?;
        job.validate_direct_fence_before_submit()
            .map_err(|error| KmsWorkerSubmitFailure { error })?;
        let result = self.executor.submit_primary(
            args,
            job.owners.color().unwrap().transition_pin(),
            &mut proof,
        );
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
    fn modern_color_worker_rejects_legacy_payload_without_qualification() {
        let job = crate::native_output::kms_worker::tests::test_job(99);
        assert!(args(&job).is_err());
    }
}
