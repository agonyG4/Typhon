//! Owned, immutable values that may cross into the Atomic submit thread.

use super::super::runtime::AtomicCommitKind;
use super::timing::KmsWorkerDispatchTailObservation;
use super::{KmsBundleOwners, KmsCommitBundleIdentity};
use crate::native_output::output::CursorFramebufferPin;
use crate::native_output::pacing::WorkerPacingTicket;
use crate::native_output::presentation::kms_timing::{KmsPresentationTiming, KmsSubmitWindow};
use crate::native_output::presentation::plane::{
    KmsCommitBundleId, PresentedCursorDelivery, PresentedCursorState, PresentedPlaneSnapshot,
};
use crate::native_output::presentation::transaction::FramePresentationReservation;
use crate::native_output::scanout::{DirectPrimaryLease, OverlayPlaneLease};
use crate::native_output::{
    CursorPlaneAssignment, OutputTransaction, OutputTransactionContent, OutputTransactionId,
    PrimaryPlaneAssignment,
};
use oblivion_one::compositor::{DrmContentType, OutputPresentationMode};
use oblivion_one::core::OutputId;
use oblivion_one::native::{
    OutputEpochId,
    buffering::PresentationOpportunity,
    kms::{AtomicCursorVisualState, FramebufferId, PageFlipToken},
    presentation_deadline::{MonotonicTimestampNs, PresentationTarget, PresentationTargetReason},
    presentation_timing::PresentationTiming,
};
use std::os::fd::OwnedFd;

#[derive(Debug)]
pub(crate) struct KmsCommitJob {
    pub(crate) primary_coverage: crate::egl_renderer::primary_coverage::PrimaryCoverage,
    pub(crate) bundle_id: KmsCommitBundleId,
    pub(crate) owners: KmsBundleOwners,
    pub(crate) output_id: OutputId,
    pub(crate) transaction_id: OutputTransactionId,
    pub(crate) token: PageFlipToken,
    pub(crate) output_epoch: OutputEpochId,
    pub(crate) crtc_id: u32,
    pub(crate) kind: AtomicCommitKind,
    pub(crate) reservation: FramePresentationReservation,
    pub(crate) presentation_timing: KmsPresentationTiming,
    pub(crate) validation_base: KmsValidationBase,
    pub(crate) queued_at: MonotonicTimestampNs,
    pub(crate) primary: KmsPrimaryUpdate,
    /// Explicit source/destination assignment, frozen for this output epoch.
    pub(crate) primary_geometry: Option<oblivion_one::native::kms::AtomicPlaneGeometry>,
    pub(crate) cursor: KmsCursorUpdate,
    pub(crate) cursor_delivery: PresentedCursorDelivery,
    pub(crate) primary_cursor_presentation: KmsPrimaryCursorPresentation,
    /// A Send-only lease marker for the exact DRM cursor framebuffer named by
    /// `cursor`. The framebuffer object remains compositor-thread-owned; the
    /// lease keeps it in the cursor resource registry until this job reaches a
    /// terminal point.
    pub(crate) cursor_pin: Option<CursorFramebufferPin>,
    pub(crate) direct_primary_lease: Option<DirectPrimaryLease>,
    /// The overlay-plane change committed together with the primary update.
    /// An attached lease rides here until the page flip completes, then moves
    /// to `OverlayPlaneOwnership`.
    pub(crate) overlay: KmsOverlayUpdate,
    /// Advisory absolute GPU completion estimate from this exact READY frame.
    pub(crate) fence_completion_prediction_ns: Option<u64>,
    pub(crate) test_only_duration_ns: Option<u64>,
    /// Exact pacing ownership captured when this job was admitted. The
    /// ticket carries logical, predictive, and physical metadata together so
    /// worker completion never has to rediscover ownership from current
    /// scheduler state.
    pub(crate) pacing_ticket: Option<WorkerPacingTicket>,
    pub(crate) test_policy: KmsCommitTestPolicy,
    pub(crate) ready_submit: bool,
}

impl KmsCommitJob {
    /// Only learn evidence from the actual tested bundle. A fused cursor,
    /// overlay detach, or changed presentation contract is not the same
    /// primary-only validation key that the reactor originally selected.
    pub(crate) fn tested_direct_validation_key(
        &self,
    ) -> Option<crate::native_output::scanout::DirectPlaneValidationKey> {
        use crate::native_output::scanout::CursorAtomicValidationKey;
        if self.owners.color().is_some()
            || self.test_policy.effective() != KmsTestOnlyPolicy::Required
            || self.test_only_duration_ns.is_none()
            || !self.overlay.is_unchanged()
            || self.owners.cursor().is_some_and(|owner| owner.sidecar_id.is_some())
        {
            return None;
        }
        let lease = self.direct_primary_lease.as_ref()?;
        let key = lease.validation_key();
        if key.synchronization_key & 1 != 0
            || key.primary_geometry != self.primary_geometry
            || key.output_id != self.output_id
            || key.output_generation != self.output_epoch.get()
            || key.crtc_id != self.crtc_id
            || key.presentation_mode != self.presentation_mode()
            || key.content_type != self.content_type()
        {
            return None;
        }
        match (&self.cursor, key.cursor_atomic_key) {
            (KmsCursorUpdate::Unchanged, None) => Some(key),
            (KmsCursorUpdate::Set(state), Some(cursor_key))
                if CursorAtomicValidationKey::from_state(state, cursor_key.cursor_plane_id)
                    == cursor_key => Some(key),
            _ => None,
        }
    }

    pub(crate) fn variable_preferred_present_ns(&self) -> Option<u64> {
        let FramePresentationReservation::Variable(reservation) = self.reservation else {
            return None;
        };

        match reservation.opportunity().timing() {
            PresentationTiming::VrrWindow {
                preferred_present, ..
            } => Some(preferred_present.get()),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum KmsPrimaryCursorPresentation {
    Preserve,
    Promote(PresentedCursorState),
}

#[expect(
    clippy::large_enum_variant,
    reason = "the presented snapshot remains inline so validation compares the exact immutable plane state"
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum KmsValidationBase {
    Presented {
        snapshot: PresentedPlaneSnapshot,
        output_id: oblivion_one::core::OutputId,
        output_generation: u64,
        crtc_id: u32,
    },
    Predecessor(KmsCommitBundleIdentity),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum EstablishedKmsBase {
    Presented {
        revision: crate::native_output::presentation::plane::PlaneStateRevision,
        output_id: oblivion_one::core::OutputId,
        output_generation: u64,
        crtc_id: u32,
    },
    Pending(KmsCommitBundleIdentity),
    Bundle(KmsCommitBundleIdentity),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ValidationBaseDisposition {
    Ready,
    Wait,
    Invalidated,
}

pub(crate) fn validation_base_ready(
    established: EstablishedKmsBase,
    required: KmsValidationBase,
) -> ValidationBaseDisposition {
    match (established, required) {
        (
            EstablishedKmsBase::Presented {
                revision,
                output_id,
                output_generation,
                crtc_id,
            },
            KmsValidationBase::Presented {
                snapshot,
                output_id: required_output_id,
                output_generation: required_generation,
                crtc_id: required_crtc,
            },
        ) if revision == snapshot.revision
            && output_id == required_output_id
            && output_generation == required_generation
            && crtc_id == required_crtc =>
        {
            ValidationBaseDisposition::Ready
        }
        (EstablishedKmsBase::Pending(pending), KmsValidationBase::Predecessor(required))
            if pending == required =>
        {
            ValidationBaseDisposition::Wait
        }
        (EstablishedKmsBase::Bundle(established), KmsValidationBase::Predecessor(required))
            if established == required =>
        {
            ValidationBaseDisposition::Ready
        }
        _ => ValidationBaseDisposition::Invalidated,
    }
}

#[derive(Debug)]
pub(crate) struct KmsSubmittedOwnership {
    pub(crate) job: KmsCommitJob,
    pub(crate) out_fence: Option<OwnedFd>,
    pub(crate) planned_worker_wake_at: MonotonicTimestampNs,
    pub(crate) actual_worker_wait_returned_at: MonotonicTimestampNs,
    pub(crate) submit_started_at: MonotonicTimestampNs,
    pub(crate) submit_returned_at: MonotonicTimestampNs,
    pub(crate) queue_residency_ns: u64,
    pub(crate) submit_wake_lateness_ns: Option<u64>,
    pub(crate) pre_submit_duration_ns: u64,
    pub(crate) ioctl_duration_ns: u64,
    pub(crate) dispatch_duration_ns: u64,
    pub(crate) submission_budget_ns: Option<u64>,
    pub(crate) dispatch_tail_observation: Option<KmsWorkerDispatchTailObservation>,
}

#[derive(Debug)]
pub(crate) enum KmsPrimaryUpdate {
    Unchanged,
    Framebuffer {
        framebuffer: FramebufferId,
        in_fence: Option<OwnedFd>,
        request_out_fence: bool,
    },
}

#[derive(Debug, Default)]
pub(crate) enum KmsOverlayUpdate {
    #[default]
    Unchanged,
    Batch(Vec<KmsOverlayUpdate>),
    Detach {
        plane_id: u32,
    },
    Attach {
        framebuffer: FramebufferId,
        geometry: oblivion_one::native::kms::AtomicPlaneGeometry,
        lease: OverlayPlaneLease,
    },
}

// The normal planner and pageflip consumer share the reactor thread.
// Recycle only empty storage, never a lease or a pending DRM assignment.
// A bounded thread-local pool avoids cross-thread locking and keeps the
// recursive payload (and thus every KmsCommitJob) at its original size.
const OVERLAY_BATCH_POOL_LIMIT: usize = 2;
const OVERLAY_BATCH_MAX_CACHED_CAPACITY: usize = 16;
thread_local! {
    static OVERLAY_BATCH_POOL: std::cell::RefCell<smallvec::SmallVec<[Vec<KmsOverlayUpdate>; OVERLAY_BATCH_POOL_LIMIT]>> =
        const { std::cell::RefCell::new(smallvec::SmallVec::new_const()) };
}

fn take_overlay_batch(minimum: usize) -> Vec<KmsOverlayUpdate> {
    let mut batch = OVERLAY_BATCH_POOL.try_with(|pool| {
        let mut pool = pool.try_borrow_mut().ok()?;
        let index = pool.iter().enumerate()
            .filter(|(_, batch)| batch.capacity() >= minimum)
            .min_by_key(|(_, batch)| batch.capacity()).map(|(i, _)| i)
            .or_else(|| pool.iter().enumerate().max_by_key(|(_, batch)| batch.capacity()).map(|(i, _)| i))?;
        Some(pool.swap_remove(index))
    }).ok().flatten().unwrap_or_else(|| Vec::with_capacity(minimum.max(4)));
    debug_assert!(batch.is_empty());
    if batch.capacity() < minimum { batch.reserve(minimum); }
    batch
}

fn recycle_overlay_batch(batch: Vec<KmsOverlayUpdate>) {
    debug_assert!(batch.is_empty());
    if !batch.is_empty() || batch.capacity() > OVERLAY_BATCH_MAX_CACHED_CAPACITY { return; }
    let _ = OVERLAY_BATCH_POOL.try_with(|pool| {
        let Ok(mut pool) = pool.try_borrow_mut() else { return; };
        if pool.len() < OVERLAY_BATCH_POOL_LIMIT { pool.push(batch); }
        else if let Some((index, smallest)) = pool.iter().enumerate().min_by_key(|(_, b)| b.capacity()) {
            if smallest.capacity() < batch.capacity() { pool[index] = batch; }
        }
    });
}

impl KmsOverlayUpdate {
    /// Append one validated leaf, without allocating for the first plane.
    /// On conflict return the original leaf, leaving the carrier untouched.
    pub(crate) fn try_push_leaf(&mut self, leaf: Self) -> Result<(), Self> {
        let Some(write) = leaf.kms_update() else { return Err(leaf); };
        let id = write.plane_id();
        let conflict = match &*self {
            Self::Unchanged => false,
            Self::Batch(batch) => batch.iter().any(|entry| entry.kms_update().is_none_or(|u| u.plane_id() == id)),
            existing => existing.kms_update().is_none_or(|u| u.plane_id() == id),
        };
        if conflict { return Err(leaf); }
        match self {
            Self::Unchanged => *self = leaf,
            Self::Batch(batch) => batch.push(leaf),
            _ => {
                let first = std::mem::take(self);
                let mut batch = take_overlay_batch(2);
                batch.push(first);
                batch.push(leaf);
                *self = Self::Batch(batch);
            }
        }
        Ok(())
    }

    pub(crate) fn from_detach_planes(planes: impl IntoIterator<Item = u32>) -> Result<Self, Self> {
        let mut update = Self::Unchanged;
        for plane_id in planes {
            // This constructor owns detach intents only. Avoid a second
            // vector of IDs by testing the already materialized leaves.
            if update.leaves().iter().any(|leaf| matches!(leaf,
                Self::Detach { plane_id: id } if *id == plane_id)) { continue; }
            if let Err(leaf) = update.try_push_leaf(Self::Detach { plane_id }) {
                // Only detach leaves can be present here; no lease to lose.
                if let Self::Batch(mut batch) = update {
                    batch.clear();
                    recycle_overlay_batch(batch);
                }
                return Err(leaf);
            }
        }
        Ok(update)
    }

    /// Construct a flat, conflict-free overlay batch. Errors return every
    /// lease to the caller; a rejected fusion never consumes ownership.
    #[cfg(test)]
    pub(crate) fn try_batch(updates: Vec<Self>) -> Result<Self, Vec<Self>> {
        let mut seen = smallvec::SmallVec::<[u32; 4]>::new();
        for update in &updates {
            let Some(kms) = update.kms_update() else { return Err(updates); };
            let id = kms.plane_id().get();
            if seen.contains(&id) {
                return Err(updates);
            }
            seen.push(id);
        }
        Ok(match updates.len() {
            0 => Self::Unchanged,
            1 => updates.into_iter().next().unwrap(),
            _ => Self::Batch(updates),
        })
    }

    /// Fuse already-owned overlay writes without changing their logical
    /// owner. Both inputs must belong to the same frame/reservation; that
    /// proof is supplied by the frame planner. On conflict return both
    /// original payloads, including every client-buffer lease.
    pub(crate) fn try_fuse_disjoint(self, other: Self) -> Result<Self, (Self, Self)> {
        // Validate exact leaf payloads, including duplicates within either
        // carrier, using IDs only. No temporary geometry/property vectors.
        let mut ids = smallvec::SmallVec::<[u32; 8]>::new();
        for leaf in self.leaves().iter().chain(other.leaves()) {
            let Some(write) = leaf.kms_update() else { return Err((self, other)); };
            let id = write.plane_id().get();
            if ids.contains(&id) { return Err((self, other)); }
            ids.push(id);
        }
        if self.is_unchanged() { return Ok(other); }
        if other.is_unchanged() { return Ok(self); }
        // Reuse whichever batch already owns storage. Preserve the
        // original write order and recycle a drained second batch.
        Ok(match (self, other) {
            (Self::Batch(mut left), Self::Batch(mut right)) => {
                let total = left.len().saturating_add(right.len());
                if left.capacity() >= total || left.capacity() >= right.capacity() {
                    left.append(&mut right);
                    recycle_overlay_batch(right);
                    Self::Batch(left)
                } else {
                    let right_len = right.len();
                    right.append(&mut left);
                    right.rotate_left(right_len);
                    recycle_overlay_batch(left);
                    Self::Batch(right)
                }
            }
            (Self::Batch(mut left), right) => {
                left.push(right);
                Self::Batch(left)
            }
            (left, Self::Batch(mut right)) => {
                right.insert(0, left);
                Self::Batch(right)
            }
            (left, right) => {
                let mut batch = take_overlay_batch(2);
                batch.push(left);
                batch.push(right);
                Self::Batch(batch)
            }
        })
    }

    // A malformed zero/one-element or nested batch must remain invalid,
    // not silently become an empty update.
    pub(super) fn leaves(&self) -> &[Self] {
        match self {
            Self::Unchanged => &[],
            Self::Batch(leaves) if leaves.len() >= 2 => leaves.as_slice(),
            leaf => std::slice::from_ref(leaf),
        }
    }

    /// Convert one leaf update. Batch validation happens before any ioctl.
    pub(crate) fn kms_update(&self) -> Option<oblivion_one::native::kms::AtomicOverlayUpdate> {
        use oblivion_one::native::kms::{AtomicOverlayUpdate, PlaneId};
        match self {
            Self::Unchanged | Self::Batch(_) => None,
            Self::Detach { plane_id } => Some(AtomicOverlayUpdate::Detach {
                plane_id: PlaneId::new(*plane_id)?,
            }),
            Self::Attach { framebuffer, geometry, lease }
                if framebuffer.get() == lease.framebuffer_id() && *geometry == lease.geometry() =>
            {
                Some(AtomicOverlayUpdate::Attach {
                    plane_id: PlaneId::new(lease.plane_id())?,
                    framebuffer: *framebuffer,
                    geometry: *geometry,
                })
            }
            Self::Attach { .. } => None,
        }
    }

    pub(crate) fn kms_updates(&self) -> Result<smallvec::SmallVec<[oblivion_one::native::kms::AtomicOverlayUpdate; 4]>, oblivion_one::native::kms::AtomicKmsError> {
        use oblivion_one::native::kms::{AtomicKmsError, AtomicKmsErrorKind};
        let leaves = self.leaves();
        let mut result = smallvec::SmallVec::<[oblivion_one::native::kms::AtomicOverlayUpdate; 4]>::new();
        for leaf in leaves {
            let update = leaf.kms_update().ok_or_else(|| AtomicKmsError::new(
                AtomicKmsErrorKind::InvalidGeometry,
                "invalid overlay plane, nested batch or lease mismatch",
            ))?;
            if result.iter().any(|earlier| earlier.plane_id() == update.plane_id()) {
                return Err(AtomicKmsError::new(AtomicKmsErrorKind::DuplicateAssignment, "duplicate overlay plane in commit"));
            }
            result.push(update);
        }
        Ok(result)
    }

    /// For a primary that still composes every window, detach all planes
    /// in the rejected optional update. Attached leases have never been
    /// submitted to the kernel and may be dropped.
    pub(crate) fn discard_batch_attachments(&mut self) -> bool {
        if let Self::Attach { lease, .. } = self {
            *self = Self::Detach { plane_id: lease.plane_id() };
            return true;
        }
        let Self::Batch(updates) = self else { return false; };
        if !updates.iter().any(|update| matches!(update, Self::Attach { .. })) {
            return false;
        }
        for update in updates.iter_mut() {
            if let Self::Attach { lease, .. } = update {
                let plane_id = lease.plane_id();
                *update = Self::Detach { plane_id };
            }
        }
        true
    }

    /// Remove one optional attachment, retaining the largest feasible
    /// cardinality for a *single* bounded retry. Prefer to relieve scaler/
    /// transform pressure, then minimize lost destination area. These are
    /// heuristics, not driver bandwidth measurements. Preserve every detach.
    pub(crate) fn reduce_optional_batch(&mut self) -> bool {
        let Self::Batch(updates) = self else { return false; };
        let mut attached = 0;
        let mut worst = None;
        for (index, update) in updates.iter().enumerate() {
            if let Self::Attach { geometry, lease, .. } = update {
                attached += 1;
                let transformed = !geometry.is_untransformed_one_to_one();
                let source_pixels = (geometry.src_w >> 16).saturating_mul(geometry.src_h >> 16);
                let destination_pixels = geometry.crtc_w.saturating_mul(geometry.crtc_h);
                let rank = (transformed, if transformed { source_pixels } else { 0 },
                    std::cmp::Reverse(destination_pixels), lease.plane_id());
                if worst.is_none_or(|(_, best)| rank > best) {
                    worst = Some((index, rank));
                }
            }
        }
        if attached < 2 { return false; }
        let index = worst.unwrap().0;
        let Self::Attach { lease, .. } = &updates[index] else { unreachable!() };
        updates[index] = Self::Detach { plane_id: lease.plane_id() };
        true
    }

    /// Exact allocation identity for cache entries; a recycled DRM ID
    /// alone cannot identify an attachment.
    pub(crate) fn attachment_buffer_id(&self, plane_id: u32) -> Option<u64> {
        match self {
            Self::Attach { lease, .. } if lease.plane_id() == plane_id => Some(lease.buffer_id()),
            Self::Batch(updates) => updates.iter().find_map(|update| update.attachment_buffer_id(plane_id)),
            _ => None,
        }
    }

    /// A new overlay attachment or combined overlay configuration must be
    /// qualified on the worker against the exact primary and cursor.
    fn refresh_anchors_match(&self, primary_token: PageFlipToken) -> bool {
        match self {
            Self::Attach { lease, geometry, .. } =>
                lease.refresh_matches(primary_token, lease.surface_id(), *geometry),
            Self::Batch(updates) => !updates.is_empty() && updates.iter().all(|update|
                update.refresh_anchors_match(primary_token)),
            _ => false,
        }
    }

    pub(crate) fn anchor_refresh_primary(&mut self, token: PageFlipToken, full_planes: &[u32]) {
        match self {
            Self::Attach { lease, .. } if full_planes.contains(&lease.plane_id()) => lease.set_refresh_primary(token),
            Self::Batch(updates) => {
                for update in updates { update.anchor_refresh_primary(token, full_planes); }
            }
            _ => {}
        }
    }

    pub(crate) const fn requires_combined_test(&self) -> bool {
        matches!(self, Self::Batch(_) | Self::Attach { .. })
    }

    pub(crate) const fn is_unchanged(&self) -> bool {
        matches!(self, Self::Unchanged)
    }

    /// Retire all affected overlays at the same confirmed pageflip. Return
    /// the old leases only after every new plane owner has been installed.
    pub(crate) fn complete<I: IntoIterator<Item = OverlayPlaneLease>>(
        self,
        mut present: impl FnMut(Option<OverlayPlaneLease>, Option<u32>) -> I,
    ) -> smallvec::SmallVec<[OverlayPlaneLease; 4]> {
        let mut retired = smallvec::SmallVec::new();
        fn apply<I: IntoIterator<Item = OverlayPlaneLease>>(
            update: KmsOverlayUpdate,
            present: &mut impl FnMut(Option<OverlayPlaneLease>, Option<u32>) -> I,
            retired: &mut smallvec::SmallVec<[OverlayPlaneLease; 4]>,
        ) {
            match update {
                KmsOverlayUpdate::Unchanged => {}
                KmsOverlayUpdate::Detach { plane_id } => retired.extend(present(None, Some(plane_id))),
                KmsOverlayUpdate::Attach { lease, .. } => retired.extend(present(Some(lease), None)),
                KmsOverlayUpdate::Batch(mut updates) => {
                    for update in updates.drain(..) { apply(update, present, retired); }
                    recycle_overlay_batch(updates);
                }
            }
        }
        apply(self, &mut present, &mut retired);
        retired
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum KmsCursorUpdate {
    Unchanged,
    Disable,
    Set(AtomicCursorVisualState),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum KmsTestOnlyPolicy {
    Skip,
    Required,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct KmsCommitTestPolicy {
    pub(crate) primary: KmsTestOnlyPolicy,
    pub(crate) cursor: KmsTestOnlyPolicy,
}

impl KmsCommitTestPolicy {
    pub(crate) const fn from_primary(primary: KmsTestOnlyPolicy) -> Self {
        Self {
            primary,
            cursor: KmsTestOnlyPolicy::Skip,
        }
    }

    pub(crate) const fn from_cursor(cursor: KmsTestOnlyPolicy) -> Self {
        Self {
            primary: KmsTestOnlyPolicy::Skip,
            cursor,
        }
    }

    pub(crate) const fn effective(self) -> KmsTestOnlyPolicy {
        if matches!(self.primary, KmsTestOnlyPolicy::Required)
            || matches!(self.cursor, KmsTestOnlyPolicy::Required)
        {
            KmsTestOnlyPolicy::Required
        } else {
            KmsTestOnlyPolicy::Skip
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum KmsCommitPayloadError {
    OutputMismatch,
    TransactionIdentityMismatch,
    GenerationMismatch,
    TargetMismatch,
    PrimaryAssignmentMismatch,
    CursorAssignmentMismatch,
    MissingExplicitInputFence,
    DirectAcquireFenceMismatch,
    PrimaryGeometryMismatch,
    ColorProgramMismatch,
    PlaneDeltaChangesPrimary,
    PlaneDeltaMissingCursorUpdate,
    UnexpectedCompatibilityImmediate,
    CursorResourceMismatch,
    DirectPrimaryResourceMismatch,
    MissingPrimaryOwner,
    MissingCursorOwner,
    CursorDeliveryMismatch,
    PrimaryCursorPresentationMismatch,
    OwnerIdentityMismatch,
    OwnerGenerationMismatch,
    OwnerTargetMismatch,
    DeferredO1Reservation,
    PresentationTimingMismatch,
    ValidationBaseMismatch,
    PacingReadySubmitMismatch,
    OverlayResourceMismatch,
    MissingRequiredOverlayCoverage,
}

impl KmsCommitJob {
    pub(crate) const fn fixed_target(&self) -> Option<PresentationTarget> {
        self.reservation.fixed_target()
    }

    pub(crate) const fn reason(&self) -> Option<PresentationTargetReason> {
        self.reservation.reason()
    }

    pub(crate) const fn physical_opportunity(&self) -> Option<PresentationOpportunity> {
        self.reservation.opportunity()
    }

    pub(crate) const fn fixed_submit_window(&self) -> Option<KmsSubmitWindow> {
        self.presentation_timing.fixed_submit_window()
    }

    pub(crate) fn validate_presentation_timing_domain(&self) -> Result<(), KmsCommitPayloadError> {
        match (self.reservation, self.presentation_timing) {
            (FramePresentationReservation::Fixed(_), KmsPresentationTiming::Fixed(_))
            | (FramePresentationReservation::Variable(_), KmsPresentationTiming::Variable { .. }) => {
                Ok(())
            }
            (
                FramePresentationReservation::DeferredO1(_)
                | FramePresentationReservation::DeferredVrr(_),
                _,
            ) => Err(KmsCommitPayloadError::DeferredO1Reservation),
            _ => Err(KmsCommitPayloadError::PresentationTimingMismatch),
        }
    }

    pub(crate) fn validate_reservation_owner(
        &self,
        reservation: FramePresentationReservation,
    ) -> Result<(), KmsCommitPayloadError> {
        self.validate_presentation_timing_domain()?;
        if self.reservation == reservation {
            Ok(())
        } else {
            Err(KmsCommitPayloadError::OwnerTargetMismatch)
        }
    }

    pub(crate) fn presentation_mode(&self) -> OutputPresentationMode {
        self.owners
            .primary()
            .map(|owner| owner.transaction.presentation_mode())
            .or_else(|| {
                self.owners
                    .cursor()
                    .map(|owner| owner.transaction.presentation_mode())
            })
            .or_else(|| self.owners.overlay().map(|owner| owner.presentation_mode()))
            .unwrap_or(OutputPresentationMode::Vsync)
    }

    pub(crate) fn content_type(&self) -> DrmContentType {
        self.owners
            .primary()
            .map(|owner| owner.transaction.content_type())
            .or_else(|| {
                self.owners
                    .cursor()
                    .map(|owner| owner.transaction.content_type())
            })
            .or_else(|| self.owners.overlay().map(|owner| owner.content_type()))
            .unwrap_or(DrmContentType::Graphics)
    }

    pub(crate) fn primary_frame_id(&self) -> Option<u64> {
        match self.kind {
            AtomicCommitKind::CompositedPrimary { frame_id, .. } => Some(frame_id),
            AtomicCommitKind::DirectPrimary { .. } | AtomicCommitKind::PlaneDelta { .. } | AtomicCommitKind::OverlayDelta { .. } => None,
        }
    }

    pub(crate) fn identity(&self) -> KmsCommitBundleIdentity {
        KmsCommitBundleIdentity {
            id: self.bundle_id,
            token: self.token,
            output_id: self.output_id,
            output_generation: self.output_epoch.get(),
            crtc_id: self.crtc_id,
            primary_transaction_id: self.owners.primary_transaction_id(),
            cursor_transaction_id: self.owners.cursor_transaction_id(),
            overlay_transaction_id: self.owners.overlay_transaction_id(),
        }
    }

    pub(crate) fn validate_against(
        &self,
        transaction: &OutputTransaction,
    ) -> Result<(), KmsCommitPayloadError> {
        self.validate_against_mode(transaction, false)
    }

    pub(crate) fn validate_pacing_ownership(&self) -> Result<(), KmsCommitPayloadError> {
        if self
            .pacing_ticket
            .is_some_and(|ticket| self.ready_submit != ticket.ready_submit())
        {
            return Err(KmsCommitPayloadError::PacingReadySubmitMismatch);
        }
        Ok(())
    }

    /// Client-controlled sync files have no portable cancellation guarantee
    /// after the real atomic ioctl. Check readiness at the irreversible
    /// boundary, without waiting or manufacturing a signal. TEST_ONLY may
    /// still inspect a pending fence; the real submission may not.
    pub(crate) fn validate_direct_fence_before_submit(
        &self,
    ) -> Result<(), oblivion_one::native::kms::AtomicKmsError> {
        use oblivion_one::native::kms::{AtomicKmsError, AtomicKmsErrorKind};
        use std::os::fd::AsFd;
        if !matches!(self.kind, AtomicCommitKind::DirectPrimary { .. }) {
            return Ok(());
        }
        self.validate_unsubmitted_direct_fence().map_err(|_| {
            AtomicKmsError::new(AtomicKmsErrorKind::InvalidPolicy,
                "direct acquire fence does not match frozen lease")
        })?;
        if let KmsPrimaryUpdate::Framebuffer { in_fence: Some(fence), .. } = &self.primary {
            oblivion_one::native::sync_file::query_sync_file_info(fence.as_fd())
                .map_err(|error| {
                    AtomicKmsError::new(AtomicKmsErrorKind::InvalidPolicy,
                        if error.kind() == std::io::ErrorKind::WouldBlock {
                            "direct acquire fence is still pending at real submission"
                        } else {
                            "direct acquire fence is invalid or failed at real submission"
                        })
                })?;
        }
        Ok(())
    }

    /// At enqueue the fence must match the immutable lease contract. A
    /// successfully submitted job may have already surrendered its FD.
    pub(crate) fn validate_unsubmitted_direct_fence(&self) -> Result<(), KmsCommitPayloadError> {
        let Some(lease) = self.direct_primary_lease.as_ref() else { return Ok(()); };
        let has_fence = matches!(&self.primary,
            KmsPrimaryUpdate::Framebuffer { in_fence: Some(_), .. });
        let requires_fence = lease.validation_key().synchronization_key & 1 != 0;
        if requires_fence != has_fence
            || (has_fence && (self.presentation_mode().is_async()
                || self.test_policy.primary != KmsTestOnlyPolicy::Required))
        {
            return Err(KmsCommitPayloadError::DirectAcquireFenceMismatch);
        }
        Ok(())
    }

    pub(crate) fn validate_executable_contract(&self) -> Result<(), KmsCommitPayloadError> {
        self.validate_pacing_ownership()?;
        if let Some(batch)=self.owners.color(){
            use oblivion_one::native::kms::{AtomicPlaneRole,AtomicOverlayUpdate,color_transaction::ColorTransitionKind};
            if self.owners.primary().is_none() || self.presentation_mode().is_async()
                || self.test_policy.effective()!=KmsTestOnlyPolicy::Required
                || !matches!(self.primary,KmsPrimaryUpdate::Framebuffer{..})
                || !self.primary_coverage.is_complete(){
                return Err(KmsCommitPayloadError::ColorProgramMismatch);
            }
            let overlays=self.overlay.kms_updates().map_err(|_|KmsCommitPayloadError::ColorProgramMismatch)?;
            for change in batch.changes(){
                let scope=change.scope();
                if scope.output!=self.output_id || scope.epoch!=self.output_epoch.get() || scope.crtc!=self.crtc_id
                    || match scope.role {
                        AtomicPlaneRole::Primary=>match change.kind{
                            ColorTransitionKind::Apply=>!matches!(self.kind,AtomicCommitKind::DirectPrimary{..})
                                || !self.overlay.is_unchanged()
                                || self.direct_primary_lease.as_ref().is_none_or(|lease|{
                                    let key=lease.validation_key();
                                    key.primary_plane_id!=scope.plane.get() || key.format!=scope.fourcc
                                        || key.modifier!=scope.modifier || key.color_revision!=scope.revision
                                }),
                            ColorTransitionKind::Restore=>!matches!(self.kind,AtomicCommitKind::CompositedPrimary{..}),
                        },
                        AtomicPlaneRole::Overlay=>!matches!(self.kind,AtomicCommitKind::CompositedPrimary{..})
                            || !overlays.iter().any(|update|matches!(update,AtomicOverlayUpdate::Attach{..}) && update.plane_id()==scope.plane),
                        AtomicPlaneRole::Cursor=>true,
                    }
                {return Err(KmsCommitPayloadError::ColorProgramMismatch);}
            }
        }
        if self.primary_geometry.is_some()
            && (matches!(self.primary, KmsPrimaryUpdate::Unchanged) || self.presentation_mode().is_async())
            || self.direct_primary_lease.as_ref().is_some_and(|lease|
                lease.validation_key().primary_geometry != self.primary_geometry
                    || lease.key().primary_geometry != self.primary_geometry)
        {
            return Err(KmsCommitPayloadError::PrimaryGeometryMismatch);
        }
        if !self.primary_coverage.is_complete()
            && (!matches!(self.kind, AtomicCommitKind::CompositedPrimary { .. })
                || !matches!(self.primary, KmsPrimaryUpdate::Framebuffer { .. })
                || self.presentation_mode() != OutputPresentationMode::Vsync
                || self.cursor_delivery == PresentedCursorDelivery::Software
                || self.test_policy.effective() != KmsTestOnlyPolicy::Required
                || !self.fixed_target().is_some_and(|target| target.is_binding() && !target.estimated)
                || !self.overlay.kms_updates().is_ok_and(|updates| self.primary_coverage.covers_with(&updates)))
        {
            return Err(KmsCommitPayloadError::MissingRequiredOverlayCoverage);
        }
        if matches!(self.kind, AtomicCommitKind::OverlayDelta { .. }) {
            self.validate_overlay_retirement()?;
        } else if !self.overlay.is_unchanged()
            && (matches!(self.primary, KmsPrimaryUpdate::Unchanged)
                || self.presentation_mode().is_async()
                || self.overlay.kms_updates().is_err())
        {
            return Err(KmsCommitPayloadError::OverlayResourceMismatch);
        }
        if kind_transaction_id(self.kind) != self.transaction_id {
            return Err(KmsCommitPayloadError::TransactionIdentityMismatch);
        }
        self.validate_presentation_timing_domain()?;
        // A bundle cannot establish its own prerequisite. Compare the stable
        // token, even if cursor fusion later changes the owner identity.
        if matches!(self.validation_base, KmsValidationBase::Predecessor(required) if required.token == self.token) {
            return Err(KmsCommitPayloadError::ValidationBaseMismatch);
        }
        match self.validation_base {
            KmsValidationBase::Presented {
                output_id,
                output_generation,
                crtc_id,
                ..
            }
            | KmsValidationBase::Predecessor(KmsCommitBundleIdentity {
                output_id,
                output_generation,
                crtc_id,
                ..
            }) if output_id != self.identity().output_id
                || output_generation != self.output_epoch.get()
                || crtc_id != self.crtc_id =>
            {
                return Err(KmsCommitPayloadError::ValidationBaseMismatch);
            }
            _ => {}
        }
        if !self.owners.is_legacy_unchecked() {
            let primary_changed = !matches!(self.primary, KmsPrimaryUpdate::Unchanged);
            let cursor_changed = !matches!(self.cursor, KmsCursorUpdate::Unchanged);
            if primary_changed && self.owners.primary().is_none() {
                return Err(KmsCommitPayloadError::MissingPrimaryOwner);
            }
            if cursor_changed && self.owners.cursor().is_none() {
                return Err(KmsCommitPayloadError::MissingCursorOwner);
            }
            for owner in [
                self.owners
                    .primary()
                    .map(|owner| owner.transaction.as_ref()),
                self.owners.cursor().map(|owner| owner.transaction.as_ref()),
                self.owners.overlay().map(|owner| owner.as_ref()),
            ]
            .into_iter()
            .flatten()
            {
                if owner.output_id() != self.output_id {
                    return Err(KmsCommitPayloadError::OutputMismatch);
                }
                if owner.output_generation() != self.output_epoch.get() {
                    return Err(KmsCommitPayloadError::OwnerGenerationMismatch);
                }
                self.validate_reservation_owner(owner.reservation())?;
            }
            let expected_legacy_owner = if matches!(self.kind, AtomicCommitKind::OverlayDelta { .. }) {
                self.owners.overlay_transaction_id()
            } else if matches!(self.kind, AtomicCommitKind::PlaneDelta { .. }) {
                self.owners.cursor_transaction_id()
            } else {
                self.owners.primary_transaction_id()
            };
            if expected_legacy_owner != Some(self.transaction_id) {
                return Err(KmsCommitPayloadError::OwnerIdentityMismatch);
            }
        }
        Ok(())
    }

    fn validate_overlay_retirement(&self) -> Result<(), KmsCommitPayloadError> {
        use oblivion_one::native::kms::AtomicOverlayUpdate;
        use crate::native_output::presentation::pipeline::PresentedPrimaryState;
        let invalid = KmsCommitPayloadError::OverlayResourceMismatch;
        let owner = self.owners.overlay().ok_or(invalid)?;
        let OutputTransactionContent::OverlayDelta { primary_token, plane_revision, refresh_frame_id } = owner.content() else { return Err(invalid); };
        let KmsValidationBase::Presented { snapshot, .. } = self.validation_base else { return Err(invalid); };
        if !matches!(snapshot.primary, Some(PresentedPrimaryState::Composed { token, .. }) if token == primary_token)
            || snapshot.revision != plane_revision
            || !matches!(self.primary, KmsPrimaryUpdate::Unchanged)
            || self.cursor_delivery != snapshot.cursor.delivery
            || self.pacing_ticket.is_some() || self.ready_submit
            || self.direct_primary_lease.is_some()
            || !matches!(self.primary_cursor_presentation, KmsPrimaryCursorPresentation::Preserve)
            || owner.obligations().presentation_feedback_batch_id().is_some()
            || owner.obligations().frame_batch_id().is_some() != refresh_frame_id.is_some()
            || self.owners.primary().is_some() || self.owners.color().is_some()
            || self.presentation_mode() != OutputPresentationMode::Vsync
            || self.test_policy.effective() != KmsTestOnlyPolicy::Required
            || !self.fixed_target().is_some_and(|target| target.is_binding() && !target.estimated
                && self.fixed_submit_window().is_some_and(|window| window.target_presentation_ns() == target.presentation_time.get()))
        { return Err(invalid); }
        if let Some(cursor_owner) = self.owners.cursor() {
            let cursor = cursor_owner.transaction.as_ref();
            if cursor_owner.sidecar_id.is_none()
                || cursor.id() == owner.id()
                || !matches!(cursor.content(), OutputTransactionContent::PlaneDelta { .. })
                || !matches!(cursor.planes().primary(), PrimaryPlaneAssignment::Unchanged)
                || cursor.presentation_state_key() != owner.presentation_state_key()
                || self.cursor_delivery == PresentedCursorDelivery::Software
                || matches!(self.cursor, KmsCursorUpdate::Unchanged)
                || !match (&self.cursor, cursor.planes().cursor()) {
                    (KmsCursorUpdate::Disable, CursorPlaneAssignment::Atomic { state: None, .. }) => self.cursor_pin.is_none(),
                    (KmsCursorUpdate::Set(state), CursorPlaneAssignment::Atomic { state: Some(planned), .. }) =>
                        state == planned && state.visible && self.cursor_delivery == PresentedCursorDelivery::Hardware
                        && self.cursor_pin.as_ref().is_some_and(|pin| Some(pin.framebuffer_id().get()) == state.framebuffer_id
                            && pin.matches_image_generation(state.image_generation)),
                    _ => false,
                }
            { return Err(invalid); }
        } else if !matches!(self.cursor, KmsCursorUpdate::Unchanged) || self.cursor_pin.is_some() {
            return Err(invalid);
        }
        let updates = self.overlay.kms_updates().map_err(|_| invalid)?;
        if refresh_frame_id.is_some() {
            let planned = owner.planes().overlays();
            if !self.overlay.refresh_anchors_match(primary_token)
                || updates.is_empty() || updates.len() != planned.len()
                || updates.iter().any(|update| !matches!(update, AtomicOverlayUpdate::Attach { plane_id, framebuffer, geometry }
                    if planned.iter().any(|plan| plan.plane_id == plane_id.get()
                        && plan.framebuffer_id == framebuffer.get() && plan.geometry == *geometry)))
            { return Err(invalid); }
        } else {
            let detached = owner.planes().detached_overlays();
            if updates.is_empty() || updates.len() != detached.len()
                || updates.iter().any(|update| !matches!(update, AtomicOverlayUpdate::Detach { plane_id } if detached.contains(&plane_id.get())))
            { return Err(invalid); }
        }
        Ok(())
    }

    pub(crate) fn validate_submitted_against(
        &self,
        transaction: &OutputTransaction,
    ) -> Result<(), KmsCommitPayloadError> {
        self.validate_against_mode(transaction, true)
    }

    fn validate_against_mode(
        &self,
        transaction: &OutputTransaction,
        submitted: bool,
    ) -> Result<(), KmsCommitPayloadError> {
        self.validate_executable_contract()?;
        if !submitted {
            self.validate_unsubmitted_direct_fence()?;
        }
        if self.output_id != transaction.output_id() {
            return Err(KmsCommitPayloadError::OutputMismatch);
        }
        if self.transaction_id != transaction.id() {
            return Err(KmsCommitPayloadError::TransactionIdentityMismatch);
        }
        if self.output_epoch.get() != transaction.output_generation() {
            return Err(KmsCommitPayloadError::GenerationMismatch);
        }
        if self.reservation != transaction.reservation() {
            return Err(KmsCommitPayloadError::TargetMismatch);
        }

        match (self.kind, self.direct_primary_lease.as_ref()) {
            (AtomicCommitKind::DirectPrimary { framebuffer_id, .. }, Some(lease)) => {
                let OutputTransactionContent::Direct {
                    key: expected_key, ..
                } = transaction.content()
                else {
                    return Err(KmsCommitPayloadError::DirectPrimaryResourceMismatch);
                };
                let Some(expected_surface_id) = transaction.obligations().direct_surface_id()
                else {
                    return Err(KmsCommitPayloadError::DirectPrimaryResourceMismatch);
                };
                if !lease.validate_against(expected_key, expected_surface_id, framebuffer_id)
                    || !matches!(
                        transaction.planes().primary(),
                        PrimaryPlaneAssignment::ClientFramebuffer {
                            key: primary_key,
                            framebuffer_id: expected_framebuffer,
                        } if primary_key == expected_key && expected_framebuffer == framebuffer_id
                    )
                {
                    return Err(KmsCommitPayloadError::DirectPrimaryResourceMismatch);
                }
            }
            (AtomicCommitKind::DirectPrimary { .. }, _) => {
                return Err(KmsCommitPayloadError::DirectPrimaryResourceMismatch);
            }
            (_, None) => {}
            (_, Some(_)) => {
                return Err(KmsCommitPayloadError::DirectPrimaryResourceMismatch);
            }
        }

        match (self.kind, transaction.content(), &self.primary) {
            (
                AtomicCommitKind::CompositedPrimary { framebuffer_id, .. },
                OutputTransactionContent::Composited { .. },
                KmsPrimaryUpdate::Framebuffer {
                    framebuffer,
                    in_fence,
                    ..
                },
            ) if matches!(
                transaction.planes().primary(),
                PrimaryPlaneAssignment::CompositorFramebuffer {
                    framebuffer_id: expected,
                    ..
                } if expected == framebuffer_id && framebuffer.get() == framebuffer_id
            ) && (in_fence.is_some() || submitted) => {}
            (
                AtomicCommitKind::CompositedPrimary { framebuffer_id, .. },
                OutputTransactionContent::Composited { .. },
                KmsPrimaryUpdate::Framebuffer {
                    framebuffer,
                    in_fence,
                    ..
                },
            ) if matches!(
                transaction.planes().primary(),
                PrimaryPlaneAssignment::CompatibilityFramebuffer {
                    framebuffer_id: expected,
                } if expected == framebuffer_id && framebuffer.get() == framebuffer_id
            ) && in_fence.is_none() => {}
            (
                AtomicCommitKind::DirectPrimary { framebuffer_id, .. },
                OutputTransactionContent::Direct { .. },
                KmsPrimaryUpdate::Framebuffer { framebuffer, .. },
            ) if matches!(
                transaction.planes().primary(),
                PrimaryPlaneAssignment::ClientFramebuffer {
                    framebuffer_id: expected,
                    ..
                } if expected == framebuffer_id && framebuffer.get() == framebuffer_id
            ) => {}
            (
                AtomicCommitKind::PlaneDelta { .. },
                OutputTransactionContent::PlaneDelta { .. },
                KmsPrimaryUpdate::Unchanged,
            ) => {}
            (AtomicCommitKind::OverlayDelta { .. },
                OutputTransactionContent::OverlayDelta { .. }, KmsPrimaryUpdate::Unchanged)
                if self.owners.overlay().is_some_and(|owner| owner.as_ref() == transaction) => {}

            (
                AtomicCommitKind::CompositedPrimary { .. } | AtomicCommitKind::DirectPrimary { .. },
                OutputTransactionContent::CompatibilityImmediate { .. },
                _,
            ) => return Err(KmsCommitPayloadError::UnexpectedCompatibilityImmediate),
            (AtomicCommitKind::PlaneDelta { .. }, _, KmsPrimaryUpdate::Framebuffer { .. }) => {
                return Err(KmsCommitPayloadError::PlaneDeltaChangesPrimary);
            }
            _ => return Err(KmsCommitPayloadError::PrimaryAssignmentMismatch),
        }

        match (
            self.primary_cursor_presentation,
            self.kind,
            &self.primary,
            self.cursor_delivery,
            &self.cursor,
        ) {
            (
                KmsPrimaryCursorPresentation::Promote(_),
                AtomicCommitKind::PlaneDelta { .. },
                _,
                _,
                _,
            ) => return Err(KmsCommitPayloadError::PrimaryCursorPresentationMismatch),
            (KmsPrimaryCursorPresentation::Promote(_), _, KmsPrimaryUpdate::Unchanged, _, _) => {
                return Err(KmsCommitPayloadError::PrimaryCursorPresentationMismatch);
            }
            (
                KmsPrimaryCursorPresentation::Promote(state),
                AtomicCommitKind::DirectPrimary { .. },
                _,
                _,
                _,
            ) if state.delivery == PresentedCursorDelivery::Software => {
                return Err(KmsCommitPayloadError::PrimaryCursorPresentationMismatch);
            }
            (
                KmsPrimaryCursorPresentation::Promote(state),
                _,
                KmsPrimaryUpdate::Framebuffer { .. },
                delivery,
                KmsCursorUpdate::Set(cursor),
            ) if state.delivery != delivery
                || (state.delivery == PresentedCursorDelivery::Software && cursor.visible) =>
            {
                return Err(KmsCommitPayloadError::PrimaryCursorPresentationMismatch);
            }
            (
                KmsPrimaryCursorPresentation::Promote(state),
                _,
                KmsPrimaryUpdate::Framebuffer { .. },
                delivery,
                _,
            ) if state.delivery != delivery => {
                return Err(KmsCommitPayloadError::PrimaryCursorPresentationMismatch);
            }
            _ => {}
        }

        if matches!(self.kind, AtomicCommitKind::PlaneDelta { .. })
            && matches!(self.cursor, KmsCursorUpdate::Unchanged)
        {
            return Err(KmsCommitPayloadError::PlaneDeltaMissingCursorUpdate);
        }
        let cursor_transaction = self
            .owners
            .cursor()
            .map_or(transaction, |owner| owner.transaction.as_ref());
        let cursor_matches = match (&self.cursor, cursor_transaction.planes().cursor()) {
            (KmsCursorUpdate::Unchanged, CursorPlaneAssignment::Unchanged) => true,
            (KmsCursorUpdate::Disable, CursorPlaneAssignment::Atomic { state: None, .. }) => true,
            (
                KmsCursorUpdate::Set(state),
                CursorPlaneAssignment::Atomic {
                    state: Some(planned),
                    ..
                },
            ) => state == planned,
            _ => false,
        };
        // A submitted position-only override is physical evidence, not a
        // replacement of the reactor's immutable logical transaction.
        if let Some(proof) = self.owners.late_motion() {
            let exact_carrier = if matches!(self.kind, AtomicCommitKind::CompositedPrimary { .. }) {
                self.owners.primary().is_some_and(|owner| owner.transaction.as_ref() == transaction)
            } else {
                cursor_transaction == transaction
            };
            if !submitted || !exact_carrier || !proof.matches_job(self) {
                return Err(KmsCommitPayloadError::CursorAssignmentMismatch);
            }
        } else if !cursor_matches {
            return Err(KmsCommitPayloadError::CursorAssignmentMismatch);
        }
        match (&self.kind, &self.cursor, self.cursor_delivery) {
            (_, KmsCursorUpdate::Set(state), delivery)
                if state.visible && delivery != PresentedCursorDelivery::Hardware =>
            {
                return Err(KmsCommitPayloadError::CursorDeliveryMismatch);
            }
            (
                AtomicCommitKind::PlaneDelta { .. },
                KmsCursorUpdate::Disable,
                PresentedCursorDelivery::Hardware,
            )
            | (AtomicCommitKind::PlaneDelta { .. }, _, PresentedCursorDelivery::Software)
            | (AtomicCommitKind::DirectPrimary { .. }, _, PresentedCursorDelivery::Software) => {
                return Err(KmsCommitPayloadError::CursorDeliveryMismatch);
            }
            _ => {}
        }
        match &self.cursor {
            KmsCursorUpdate::Set(state) if state.framebuffer_id.is_some() => {
                let Some(pin) = self.cursor_pin.as_ref() else {
                    return Err(KmsCommitPayloadError::CursorResourceMismatch);
                };
                if Some(pin.framebuffer_id().get()) != state.framebuffer_id
                    || !pin.matches_image_generation(state.image_generation)
                    || (pin.acquire_fence().is_some() && (!state.visible || self.presentation_mode().is_async()))
                {
                    return Err(KmsCommitPayloadError::CursorResourceMismatch);
                }
            }
            KmsCursorUpdate::Set(_) | KmsCursorUpdate::Disable | KmsCursorUpdate::Unchanged => {
                if self.cursor_pin.is_some() {
                    return Err(KmsCommitPayloadError::CursorResourceMismatch);
                }
            }
        }
        if let AtomicCommitKind::PlaneDelta { cursor_epoch, .. } = self.kind {
            if !matches!(
                transaction.planes().primary(),
                PrimaryPlaneAssignment::Unchanged
            ) {
                return Err(KmsCommitPayloadError::PlaneDeltaChangesPrimary);
            }
            if !matches!(
                transaction.planes().cursor(),
                CursorPlaneAssignment::Atomic {
                    desired_epoch,
                    ..
                } if *desired_epoch == cursor_epoch
            ) {
                return Err(KmsCommitPayloadError::CursorAssignmentMismatch);
            }
        }
        Ok(())
    }
}

fn kind_transaction_id(kind: AtomicCommitKind) -> OutputTransactionId {
    match kind {
        AtomicCommitKind::CompositedPrimary { transaction_id, .. }
        | AtomicCommitKind::DirectPrimary { transaction_id, .. }
        | AtomicCommitKind::PlaneDelta { transaction_id, .. }
        | AtomicCommitKind::OverlayDelta { transaction_id } => transaction_id,
    }
}

fn _assert_send<T: Send>() {}
fn _assert_sync<T: Sync>() {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_worker_payload_types_are_send() {
        _assert_send::<KmsCommitJob>();
        _assert_send::<KmsSubmittedOwnership>();
        _assert_send::<KmsPrimaryUpdate>();
        _assert_send::<KmsCursorUpdate>();
        _assert_send::<CursorFramebufferPin>();
        _assert_send::<KmsTestOnlyPolicy>();
        _assert_send::<DirectPrimaryLease>();
        _assert_send::<KmsCommitJob>();
    }

    #[test]
    fn worker_payload_types_with_shared_metadata_are_sync() {
        _assert_sync::<KmsTestOnlyPolicy>();
        _assert_sync::<KmsCursorUpdate>();
    }

    #[test]
    fn pre_recovery_presented_validation_base_is_invalid_after_snapshot_rebase() {
        let before = PresentedPlaneSnapshot::legacy(None);
        let mut after = before;
        after.rebase_after_session_recovery(PresentedCursorState::hidden());

        assert_ne!(before.revision, after.revision);
        assert_eq!(
            validation_base_ready(
                EstablishedKmsBase::Presented {
                    revision: before.revision,
                    output_id: oblivion_one::core::OutputId::from_raw(1)
                        .expect("single native output identity is nonzero"),
                    output_generation: 2,
                    crtc_id: 7,
                },
                KmsValidationBase::Presented {
                    snapshot: after,
                    output_id: oblivion_one::core::OutputId::from_raw(1)
                        .expect("single native output identity is nonzero"),
                    output_generation: 2,
                    crtc_id: 7,
                },
            ),
            ValidationBaseDisposition::Invalidated
        );
    }
}

#[cfg(test)]
mod overlay_update_tests {
    use super::*;
    use crate::native_output::scanout::test_direct_primary_framebuffer;
    use oblivion_one::native::kms::{AtomicOverlayUpdate, AtomicPlaneGeometry, PlaneId};
    use std::sync::{Arc, atomic::AtomicU64};

    #[test]
    fn unchanged_overlay_updates_nothing_and_detach_names_the_plane() {
        assert!(KmsOverlayUpdate::default().is_unchanged());
        assert_eq!(KmsOverlayUpdate::Unchanged.kms_update(), None);
        assert_eq!(
            KmsOverlayUpdate::Detach { plane_id: 8 }.kms_update(),
            Some(AtomicOverlayUpdate::Detach {
                plane_id: PlaneId::new(8).unwrap()
            })
        );
        assert_eq!(KmsOverlayUpdate::Detach { plane_id: 0 }.kms_update(), None);
    }

    #[test]
    fn overlay_batch_storage_reused_after_completion_and_single_leaf_stays_inline() {
        OVERLAY_BATCH_POOL.with(|pool| pool.borrow_mut().clear());
        let mut update = KmsOverlayUpdate::Unchanged;
        update.try_push_leaf(KmsOverlayUpdate::Detach { plane_id: 8 }).unwrap();
        assert!(matches!(update,KmsOverlayUpdate::Detach { .. }));
        OVERLAY_BATCH_POOL.with(|pool| assert!(pool.borrow().is_empty()));
        update.try_push_leaf(KmsOverlayUpdate::Detach { plane_id: 9 }).unwrap();
        let ptr = match &update { KmsOverlayUpdate::Batch(batch) => batch.as_ptr(), _ => panic!("expected batch") };
        assert!(update.try_push_leaf(KmsOverlayUpdate::Detach { plane_id: 9 }).is_err());
        let mut completed = Vec::new();
        let retired = update.complete(|_,plane| {
            completed.push(plane.unwrap());
            std::iter::empty::<OverlayPlaneLease>()
        });
        assert_eq!(completed,vec![8,9]);
        assert!(retired.is_empty());
        let mut next = KmsOverlayUpdate::from_detach_planes([10,11]).unwrap();
        let KmsOverlayUpdate::Batch(batch) = &mut next else { panic!("expected batch") };
        assert_eq!(batch.as_ptr(),ptr);
        assert_eq!(next.kms_updates().unwrap().len(),2);
        let retired = next.complete(|_,_| std::iter::empty::<OverlayPlaneLease>());
        assert!(retired.is_empty());
        OVERLAY_BATCH_POOL.with(|pool| {
            assert_eq!(pool.borrow().len(),1);
            assert!(pool.borrow().iter().all(Vec::is_empty));
        });
    }

    #[test]
    fn same_owner_retirement_coalesces_duplicate_detaches_in_first_seen_order() {
        let update = KmsOverlayUpdate::from_detach_planes([8, 9, 8, 10, 9, 8]).unwrap();
        let ids = update.kms_updates().unwrap().iter().map(|update| update.plane_id().get()).collect::<Vec<_>>();
        assert_eq!(ids, [8, 9, 10]);
        assert!(KmsOverlayUpdate::from_detach_planes([8, 0, 8]).is_err());
    }

    // Test-only allocator. The TLS counter is allocation-free and isolated
    // from other parallel tests, including allocations by their workers.
    struct CountingTestAllocator;
    thread_local! {
        static ALLOCATION_COUNT: std::cell::Cell<Option<usize>> = const { std::cell::Cell::new(None) };
    }
    #[global_allocator]
    static TEST_ALLOCATOR: CountingTestAllocator = CountingTestAllocator;
    fn count_allocation() {
        let _ = ALLOCATION_COUNT.try_with(|count| {
            if let Some(n) = count.get() { count.set(Some(n.saturating_add(1))); }
        });
    }
    unsafe impl std::alloc::GlobalAlloc for CountingTestAllocator {
        unsafe fn alloc(&self, layout: std::alloc::Layout) -> *mut u8 {
            count_allocation();
            unsafe { std::alloc::GlobalAlloc::alloc(&std::alloc::System, layout) }
        }
        unsafe fn alloc_zeroed(&self, layout: std::alloc::Layout) -> *mut u8 {
            count_allocation();
            unsafe { std::alloc::GlobalAlloc::alloc_zeroed(&std::alloc::System, layout) }
        }
        unsafe fn realloc(&self, ptr: *mut u8, layout: std::alloc::Layout, size: usize) -> *mut u8 {
            count_allocation();
            unsafe { std::alloc::GlobalAlloc::realloc(&std::alloc::System, ptr, layout, size) }
        }
        unsafe fn dealloc(&self, ptr: *mut u8, layout: std::alloc::Layout) {
            unsafe { std::alloc::GlobalAlloc::dealloc(&std::alloc::System, ptr, layout) }
        }
    }

    #[test]
    fn warmed_overlay_fusion_and_retirement_do_not_allocate() {
        OVERLAY_BATCH_POOL.with(|pool| pool.borrow_mut().clear());
        recycle_overlay_batch(Vec::with_capacity(4));
        recycle_overlay_batch(Vec::with_capacity(8));
        // Positive control: the allocator must actually observe allocations.
        ALLOCATION_COUNT.with(|count| count.set(Some(0)));
        let control = std::hint::black_box(Vec::<u8>::with_capacity(128));
        let control_count = ALLOCATION_COUNT.with(|count| count.replace(None).unwrap());
        drop(control);
        assert!(control_count > 0);
        ALLOCATION_COUNT.with(|count| count.set(Some(0)));
        for _ in 0..128 {
            let left = KmsOverlayUpdate::from_detach_planes([8, 9, 8]).unwrap();
            let right = KmsOverlayUpdate::from_detach_planes([10, 11, 12, 13, 14, 15]).unwrap();
            let fused = left.try_fuse_disjoint(right).unwrap();
            let mut next = 8;
            let retired = fused.complete(|_, plane| {
                assert_eq!(plane, Some(next));
                next += 1;
                std::iter::empty::<OverlayPlaneLease>()
            });
            assert_eq!(next, 16);
            assert!(retired.is_empty());
        }
        let allocations = ALLOCATION_COUNT.with(|count| count.replace(None).unwrap());
        assert_eq!(allocations, 0);
    }

    /// Compare the exact old two-vector validation/left append strategy
    /// with the current implementation. Inputs are identical and prepared
    /// outside timing and allocation tracking. Timing is diagnostic only.
    #[test]
    fn overlay_fusion_microbenchmark_against_previous_strategy() {
        use std::hint::black_box;
        use std::time::Instant;
        const TRIALS: usize = 7;
        const PAIRS: usize = 512;
        fn baseline(left: KmsOverlayUpdate, right: KmsOverlayUpdate) -> KmsOverlayUpdate {
            let a = left.kms_updates().unwrap();
            let b = right.kms_updates().unwrap();
            assert!(!a.iter().any(|a| b.iter().any(|b| a.plane_id() == b.plane_id())));
            let (KmsOverlayUpdate::Batch(mut left), KmsOverlayUpdate::Batch(mut right)) = (left, right)
                else { unreachable!() };
            left.append(&mut right);
            recycle_overlay_batch(right);
            KmsOverlayUpdate::Batch(left)
        }
        fn trial(old: bool) -> (u128, usize) {
            OVERLAY_BATCH_POOL.with(|pool| pool.borrow_mut().clear());
            let inputs: Vec<_> = (0..PAIRS).map(|_| {
                let mut left = Vec::with_capacity(4);
                left.extend([8, 9].map(|plane_id| KmsOverlayUpdate::Detach { plane_id }));
                let mut right = Vec::with_capacity(8);
                right.extend([10, 11, 12, 13, 14, 15].map(|plane_id| KmsOverlayUpdate::Detach { plane_id }));
                (KmsOverlayUpdate::Batch(left), KmsOverlayUpdate::Batch(right))
            }).collect();
            let mut outputs = Vec::with_capacity(PAIRS);
            struct Reset;
            impl Drop for Reset {
                fn drop(&mut self) { ALLOCATION_COUNT.set(None); }
            }
            ALLOCATION_COUNT.set(Some(0));
            let _reset = Reset;
            let start = Instant::now();
            for (left, right) in inputs {
                let output = if old { baseline(black_box(left), black_box(right)) }
                    else { black_box(left).try_fuse_disjoint(black_box(right)).unwrap() };
                outputs.push(black_box(output));
            }
            let elapsed = start.elapsed().as_nanos();
            let allocations = ALLOCATION_COUNT.replace(None).unwrap();
            for output in outputs {
                assert!(output.kms_updates().unwrap().iter().map(|u| u.plane_id().get()).eq(8..16));
                drop(output.complete(|_, _| std::iter::empty::<OverlayPlaneLease>()));
            }
            (elapsed / PAIRS as u128, allocations)
        }
        // Warm both paths, alternate order to reduce systematic timing bias.
        let _ = trial(true);
        let _ = trial(false);
        let mut old = [0u128; TRIALS];
        let mut new = [0u128; TRIALS];
        let (mut old_alloc, mut new_alloc) = (0, 0);
        for index in 0..TRIALS {
            let ((a, ac), (b, bc)) = if index % 2 == 0 { (trial(true), trial(false)) }
                else { let new = trial(false); (trial(true), new) };
            old[index] = a; new[index] = b;
            old_alloc += ac; new_alloc += bc;
        }
        old.sort_unstable(); new.sort_unstable();
        println!("render_queue_bench workload=overlay_fusion pairs_per_trial={PAIRS} trials={TRIALS} baseline_allocations={old_alloc} current_allocations={new_alloc} baseline_median_ns_per_pair={} current_median_ns_per_pair={} baseline_min_ns={} baseline_max_ns={} current_min_ns={} current_max_ns={}",
            old[TRIALS/2], new[TRIALS/2], old[0], old[TRIALS-1], new[0], new[TRIALS-1]);
        assert!(old_alloc >= TRIALS * PAIRS);
        assert_eq!(new_alloc, 0);
    }

    #[test]
    fn fusion_rejects_malformed_batches_without_losing_inputs() {
        let bad = KmsOverlayUpdate::Batch(vec![KmsOverlayUpdate::Detach { plane_id: 8 }]);
        let (bad, other) = bad.try_fuse_disjoint(KmsOverlayUpdate::Detach { plane_id: 9 }).unwrap_err();
        assert!(bad.kms_updates().is_err());
        assert_eq!(other.kms_updates().unwrap().len(), 1);
    }

    #[test]
    fn overlay_fusion_reuses_right_batch_and_preserves_write_order() {
        let right = KmsOverlayUpdate::from_detach_planes([9,10]).unwrap();
        let ptr = match &right { KmsOverlayUpdate::Batch(batch) => batch.as_ptr(), _ => unreachable!() };
        let fused = KmsOverlayUpdate::Detach { plane_id: 8 }.try_fuse_disjoint(right).unwrap();
        let KmsOverlayUpdate::Batch(batch) = &fused else { unreachable!() };
        assert_eq!(batch.as_ptr(),ptr);
        assert_eq!(fused.kms_updates().unwrap().iter().map(|u|u.plane_id().get()).collect::<Vec<_>>(),vec![8,9,10]);
        drop(fused.complete(|_,_| std::iter::empty::<OverlayPlaneLease>()));
    }

    #[test]
    fn disjoint_batch_fusion_returns_original_payloads_on_conflict() {
        let first = KmsOverlayUpdate::Detach { plane_id: 8 };
        let second = KmsOverlayUpdate::Detach { plane_id: 8 };
        let (first, second) = first.try_fuse_disjoint(second).unwrap_err();
        assert_eq!(first.kms_updates().unwrap(), second.kms_updates().unwrap());
        let fused = first.try_fuse_disjoint(KmsOverlayUpdate::Detach { plane_id: 9 }).unwrap();
        assert_eq!(fused.kms_updates().unwrap().len(), 2);
        let (fused, rejected) = fused.try_fuse_disjoint(KmsOverlayUpdate::Detach { plane_id: 9 }).unwrap_err();
        assert_eq!(fused.kms_updates().unwrap().len(), 2);
        assert_eq!(rejected.kms_updates().unwrap().len(), 1);
    }

    #[test]
    fn overlay_subset_retains_largest_and_preserves_detaches() {
        let live = Arc::new(AtomicU64::new(0));
        let attach = |id, fb_id, width| {
            let (framebuffer, buffer, cleanup) = test_direct_primary_framebuffer(fb_id);
            let geometry = AtomicPlaneGeometry::fullscreen(width, 360).unwrap();
            let update = KmsOverlayUpdate::Attach {
                framebuffer: FramebufferId::new(fb_id).unwrap(),
                geometry,
                lease: OverlayPlaneLease::new(id, 1, geometry, buffer, framebuffer,
                    Arc::clone(&live), &crate::native_output::scanout::KmsBufferOwners::default()),
            };
            (update, cleanup)
        };
        let (small, small_cleanup) = attach(8, 70, 320);
        let (large, large_cleanup) = attach(9, 71, 640);
        let mut batch = KmsOverlayUpdate::try_batch(vec![small, large, KmsOverlayUpdate::Detach { plane_id: 10 }]).unwrap();
        assert!(batch.reduce_optional_batch());
        assert!(!batch.reduce_optional_batch());
        assert_eq!(small_cleanup.load(std::sync::atomic::Ordering::Acquire), 1);
        assert_eq!(large_cleanup.load(std::sync::atomic::Ordering::Acquire), 0);
        assert_eq!(live.load(std::sync::atomic::Ordering::Acquire), 1);
        let writes = batch.kms_updates().unwrap();
        assert!(matches!(writes[0], AtomicOverlayUpdate::Detach { .. }));
        assert!(matches!(writes[1], AtomicOverlayUpdate::Attach { .. }));
        assert!(matches!(writes[2], AtomicOverlayUpdate::Detach { .. }));
        assert!(batch.discard_batch_attachments());
        assert_eq!(large_cleanup.load(std::sync::atomic::Ordering::Acquire), 1);
    }

    #[test]
    fn overlay_subset_relaxes_shared_scaler_pressure_without_discarding_other_planes() {
        let live = Arc::new(AtomicU64::new(0));
        let owners = crate::native_output::scanout::KmsBufferOwners::default();
        let attach = |id, fb_id, geometry| {
            let (fb, buffer, cleanup) = test_direct_primary_framebuffer(fb_id);
            let update = KmsOverlayUpdate::Attach {
                framebuffer: FramebufferId::new(fb_id).unwrap(), geometry,
                lease: OverlayPlaneLease::new(id, 1, geometry, buffer, fb,
                    Arc::clone(&live), &owners),
            };
            (update, cleanup)
        };
        let (a, a_cleanup) = attach(8, 70, AtomicPlaneGeometry::window_at(0,0,40,40).unwrap());
        let (b, b_cleanup) = attach(9, 71, AtomicPlaneGeometry::window_at(80,0,60,60).unwrap());
        let (c, c_cleanup) = attach(10, 72, AtomicPlaneGeometry::full_source_to_output(640,480,320,240).unwrap());
        let mut batch = KmsOverlayUpdate::try_batch(vec![a,b,c,KmsOverlayUpdate::Detach {plane_id:11}]).unwrap();
        assert!(batch.reduce_optional_batch());
        let writes = batch.kms_updates().unwrap();
        assert!(matches!(writes[0], AtomicOverlayUpdate::Attach { .. }));
        assert!(matches!(writes[1], AtomicOverlayUpdate::Attach { .. }));
        assert!(matches!(writes[2], AtomicOverlayUpdate::Detach { .. }));
        assert!(matches!(writes[3], AtomicOverlayUpdate::Detach { .. }));
        assert_eq!(live.load(std::sync::atomic::Ordering::Acquire),2);
        assert_eq!(c_cleanup.load(std::sync::atomic::Ordering::Acquire),1);
        assert_eq!(a_cleanup.load(std::sync::atomic::Ordering::Acquire),0);
        assert_eq!(b_cleanup.load(std::sync::atomic::Ordering::Acquire),0);
        assert!(batch.discard_batch_attachments());
        assert_eq!(live.load(std::sync::atomic::Ordering::Acquire),0);
    }

    #[test]
    fn malformed_overlay_payload_rejected_before_admission() {
        let mut job = crate::native_output::kms_worker::tests::test_job(1);
        job.overlay = KmsOverlayUpdate::Detach { plane_id: 0 };
        assert_eq!(job.validate_executable_contract(), Err(KmsCommitPayloadError::OverlayResourceMismatch));
        job.overlay = KmsOverlayUpdate::Detach { plane_id: 8 };
        job.primary = KmsPrimaryUpdate::Unchanged;
        assert_eq!(job.validate_executable_contract(), Err(KmsCommitPayloadError::OverlayResourceMismatch));
    }

    #[test]
    fn overlay_batch_rejects_conflicts_and_preserves_leases() {
        let (framebuffer, buffer, cleanup) = test_direct_primary_framebuffer(70);
        let geometry = AtomicPlaneGeometry::fullscreen(640, 360).unwrap();
        let live = Arc::new(AtomicU64::new(0));
        let attach = KmsOverlayUpdate::Attach {
            framebuffer: FramebufferId::new(70).unwrap(),
            geometry,
            lease: OverlayPlaneLease::new(8, 1, geometry, buffer, framebuffer, Arc::clone(&live),
                &crate::native_output::scanout::KmsBufferOwners::default()),
        };
        let returned = KmsOverlayUpdate::try_batch(vec![attach, KmsOverlayUpdate::Detach { plane_id: 8 }]).unwrap_err();
        assert_eq!(live.load(std::sync::atomic::Ordering::Acquire), 1);
        assert_eq!(cleanup.load(std::sync::atomic::Ordering::Acquire), 0);
        let mut returned = returned;
        returned.pop();
        returned.push(KmsOverlayUpdate::Detach { plane_id: 9 });
        let batch = KmsOverlayUpdate::try_batch(returned).unwrap();
        assert_eq!(batch.kms_updates().unwrap().len(), 2);
        let mut seen = Vec::new();
        let mut held = Vec::new();
        let retired = batch.complete(|attached, detached| {
            seen.push(attached.as_ref().map(|lease| lease.plane_id()).or(detached).unwrap());
            held.extend(attached);
            Vec::new()
        });
        assert_eq!(seen, vec![8, 9]);
        assert!(retired.is_empty());
        assert_eq!(live.load(std::sync::atomic::Ordering::Acquire), 1);
        drop(held);
        assert_eq!(live.load(std::sync::atomic::Ordering::Acquire), 0);
    }

    #[test]
    fn attach_carries_the_lease_plane_framebuffer_and_geometry() {
        let (framebuffer, buffer, _cleanup) = test_direct_primary_framebuffer(70);
        let geometry = AtomicPlaneGeometry::fullscreen(640, 360).unwrap();
        let lease = OverlayPlaneLease::new(
            8,
            1,
            geometry,
            buffer,
            framebuffer,
            Arc::new(AtomicU64::new(0)),
            &crate::native_output::scanout::KmsBufferOwners::default(),
        );
        let update = KmsOverlayUpdate::Attach {
            framebuffer: FramebufferId::new(70).unwrap(),
            geometry,
            lease,
        };
        assert!(!update.is_unchanged());
        assert_eq!(
            update.kms_update(),
            Some(AtomicOverlayUpdate::Attach {
                plane_id: PlaneId::new(8).unwrap(),
                framebuffer: FramebufferId::new(70).unwrap(),
                geometry,
            })
        );
    }
}
