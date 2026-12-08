//! Resource-level dependency proofs for the bounded KMS lane.
//! A disjoint footprint is necessary, never sufficient, for reordering:
//! output lifetime, exact validation base, scene proof and physical refresh
//! reservations must also agree. Resources are immutable until submission.

use super::{KmsCommitJob, KmsCursorUpdate, KmsPrimaryUpdate, KmsValidationBase};
use oblivion_one::native::presentation_deadline::PresentationTarget;
use oblivion_one::native::kms::AtomicOverlayUpdate;
use std::os::fd::AsRawFd;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Plane {
    Primary,
    Cursor,
    Overlay(u32),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct PlaneAccess {
    plane: Plane,
    framebuffer: Option<u32>,
}

#[derive(Debug)]
pub(super) struct CommitDependencies {
    writes: smallvec::SmallVec<[PlaneAccess; 6]>,
    input_fence: Option<i32>,
    base: KmsValidationBase,
    output: (oblivion_one::core::OutputId, u64, u32),
    presentation: (oblivion_one::compositor::OutputPresentationMode, oblivion_one::compositor::DrmContentType),
}

impl CommitDependencies {
    pub(super) fn from_job(job: &KmsCommitJob) -> Option<Self> {
        let mut result = Self {
            writes: Default::default(),
            input_fence: None,
            base: job.validation_base,
            output: (job.output_id, job.output_epoch.get(), job.crtc_id),
            presentation: (job.presentation_mode(), job.content_type()),
        };
        if let KmsPrimaryUpdate::Framebuffer { framebuffer, in_fence, .. } = &job.primary {
            result.writes.push(PlaneAccess { plane: Plane::Primary, framebuffer: Some(framebuffer.get()) });
            result.input_fence = in_fence.as_ref().map(AsRawFd::as_raw_fd);
        }
        match &job.cursor {
            KmsCursorUpdate::Unchanged => {}
            KmsCursorUpdate::Disable => result.writes.push(PlaneAccess { plane: Plane::Cursor, framebuffer: None }),
            KmsCursorUpdate::Set(state) => result.writes.push(PlaneAccess { plane: Plane::Cursor, framebuffer: state.framebuffer_id }),
        }
        for update in job.overlay.kms_updates().ok()? {
            let framebuffer = match update {
                AtomicOverlayUpdate::Attach { framebuffer, .. } => Some(framebuffer.get()),
                AtomicOverlayUpdate::Detach { .. } => None,
            };
            result.writes.push(PlaneAccess { plane: Plane::Overlay(update.plane_id().get()), framebuffer });
        }
        Some(result)
    }

    /// Independent writes must share an exact validation domain and not
    /// mutate the same plane or reference the same framebuffer/fence.
    /// A different framebuffer ID is NOT proof of different dma-buf memory;
    /// callers must still establish independent scene/buffer ownership.
    pub(super) fn independent_of(&self, other: &Self) -> bool {
        self.output == other.output && self.base == other.base
            && self.presentation == other.presentation
            && !self.presentation.0.is_async()
            && !self.input_fence.zip(other.input_fence).is_some_and(|(a,b)| a == b)
            && !self.writes.iter().any(|a| other.writes.iter().any(|b|
                a.plane == b.plane || a.framebuffer.zip(b.framebuffer).is_some_and(|(a,b)| a == b)))
    }

    pub(super) fn can_add_independent_cursor(&self, framebuffer: Option<u32>) -> bool {
        !self.writes.iter().any(|write| write.plane == Plane::Cursor
            || framebuffer.zip(write.framebuffer).is_some_and(|(a,b)| a == b))
    }

    /// Replacing an existing cursor write may reuse its own framebuffer,
    /// but never the primary or an overlay framebuffer.
    pub(super) fn can_replace_cursor(&self, framebuffer: Option<u32>) -> bool {
        !self.writes.iter().any(|write| write.plane != Plane::Cursor
            && framebuffer.zip(write.framebuffer).is_some_and(|(a,b)| a == b))
    }
}

/// A physical refresh claim cannot be overtaken by an equal or later claim.
/// The primary must own a binding claim. An earlier cursor can be advisory
/// if its fixed-grid physical opportunity is known (not estimated).
pub(crate) fn fixed_refresh_precedes(earlier: PresentationTarget, later: PresentationTarget) -> bool {
    let a = earlier.physical_claim();
    let b = later.physical_claim();
    !earlier.estimated && !later.estimated && later.is_binding()
        && earlier.refresh_interval == later.refresh_interval
        && a.clock_generation == b.clock_generation
        && a.sequence < b.sequence
        && a.presentation_time < b.presentation_time
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::native_output::kms_worker::{KmsOverlayUpdate, tests::test_job};

    #[test]
    fn dependency_graph_distinguishes_planes_and_shared_resources() {
        let mut primary = test_job(1);
        let base = CommitDependencies::from_job(&primary).unwrap();
        assert!(base.can_add_independent_cursor(Some(43)));
        assert!(!base.can_add_independent_cursor(Some(42)));
        assert!(base.can_replace_cursor(Some(43)));
        assert!(!base.can_replace_cursor(Some(42)));
        primary.cursor = KmsCursorUpdate::Disable;
        let replacement = CommitDependencies::from_job(&primary).unwrap();
        assert!(!replacement.can_add_independent_cursor(Some(43)));
        assert!(replacement.can_replace_cursor(Some(43)));
        assert!(!replacement.can_replace_cursor(Some(42)));
        primary.overlay = KmsOverlayUpdate::Detach { plane_id: 8 };
        let a = CommitDependencies::from_job(&primary).unwrap();
        let mut overlay = test_job(2);
        overlay.primary = KmsPrimaryUpdate::Unchanged;
        overlay.overlay = KmsOverlayUpdate::Detach { plane_id: 9 };
        let b = CommitDependencies::from_job(&overlay).unwrap();
        assert!(a.independent_of(&b));
        overlay.overlay = KmsOverlayUpdate::Detach { plane_id: 8 };
        assert!(!a.independent_of(&CommitDependencies::from_job(&overlay).unwrap()));
        overlay.overlay = KmsOverlayUpdate::Detach { plane_id: 0 };
        assert!(CommitDependencies::from_job(&overlay).is_none());
    }

    #[test]
    fn refresh_order_rejects_estimated_and_mismatched_cadence() {
        use oblivion_one::native::presentation_deadline::MonotonicTimestampNs;
        use std::time::Duration;
        let mut earlier = test_job(1).reservation.fixed_target().unwrap();
        earlier.estimated = false;
        earlier.presentation_time = MonotonicTimestampNs::new(16_000_000);
        earlier.physical_claim.presentation_time = earlier.presentation_time;
        let mut later = earlier;
        later.sequence += 1;
        later.physical_claim.sequence += 1;
        later.presentation_time = MonotonicTimestampNs::new(32_000_000);
        later.physical_claim.presentation_time = later.presentation_time;
        later.reason = oblivion_one::native::presentation_deadline::PresentationTargetReason::Normal;
        later.selection_evidence.binding = true;
        assert!(fixed_refresh_precedes(earlier, later));
        later.estimated = true;
        assert!(!fixed_refresh_precedes(earlier, later));
        later.estimated = false;
        later.refresh_interval = Duration::from_millis(8);
        assert!(!fixed_refresh_precedes(earlier, later));
    }

    #[test]
    fn dependency_graph_does_not_cross_output_or_predecessor() {
        let job = test_job(1);
        let a = CommitDependencies::from_job(&job).unwrap();
        let mut other = test_job(2);
        other.primary = KmsPrimaryUpdate::Unchanged;
        other.cursor = KmsCursorUpdate::Disable;
        assert!(a.independent_of(&CommitDependencies::from_job(&other).unwrap()));
        other.crtc_id += 1;
        assert!(!a.independent_of(&CommitDependencies::from_job(&other).unwrap()));
        other.crtc_id = job.crtc_id;
        other.validation_base = KmsValidationBase::Predecessor(job.identity());
        assert!(!a.independent_of(&CommitDependencies::from_job(&other).unwrap()));
    }
}
