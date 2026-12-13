//! Resource-level dependency proofs for the bounded KMS lane.
//! A disjoint footprint is necessary, never sufficient, for reordering:
//! output lifetime, exact validation base, scene proof and physical refresh
//! reservations must also agree. Resources are immutable until submission.

use super::{KmsCommitJob, KmsCursorUpdate, KmsPrimaryUpdate, KmsValidationBase};
use oblivion_one::native::presentation_deadline::PresentationTarget;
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
    source: Option<(u32, u64)>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum DependencyConflict {
    OutputDomain,
    ValidationBase,
    PresentationState,
    GlobalBarrier,
    SamePlane,
    SharedFramebuffer,
    SharedClientBuffer,
    SharedSurface,
    SharedFence,
}

impl PlaneAccess {
    fn conflict_with(self, other: Self, allow_cursor_replacement: bool) -> Option<DependencyConflict> {
        if self.plane == other.plane {
            return if allow_cursor_replacement && self.plane == Plane::Cursor {
                None
            } else {
                Some(DependencyConflict::SamePlane)
            };
        }
        if self.framebuffer.zip(other.framebuffer).is_some_and(|(a, b)| a == b) {
            return Some(DependencyConflict::SharedFramebuffer);
        }
        if let Some(((surface_a, buffer_a), (surface_b, buffer_b))) = self.source.zip(other.source) {
            if buffer_a == buffer_b {
                return Some(DependencyConflict::SharedClientBuffer);
            }
            if surface_a == surface_b {
                return Some(DependencyConflict::SharedSurface);
            }
        }
        None
    }
}

/// Immutable footprint of one commit. Inline common case; no kernel queries
/// or new references to framebuffer/fence ownership are required.
#[derive(Debug)]
pub(super) struct CommitDependencies {
    writes: smallvec::SmallVec<[PlaneAccess; 6]>,
    input_fence: Option<i32>,
    cursor_fence: Option<i32>,
    base: KmsValidationBase,
    output: (oblivion_one::core::OutputId, u64, u32),
    presentation: (oblivion_one::compositor::OutputPresentationMode, oblivion_one::compositor::DrmContentType),
    color_barrier: bool,
    required_overlay_coverage: bool,
}

impl CommitDependencies {
    pub(super) fn from_job(job: &KmsCommitJob) -> Option<Self> {
        let mut result = Self {
            writes: Default::default(),
            input_fence: None,
            cursor_fence: job.cursor_pin.as_ref().and_then(|pin| pin.acquire_fence()).map(|fd| fd.as_raw_fd()),
            base: job.validation_base,
            output: (job.output_id, job.output_epoch.get(), job.crtc_id),
            presentation: (job.presentation_mode(), job.content_type()),
            color_barrier: job.owners.color().is_some(),
            required_overlay_coverage: !job.primary_coverage.is_complete(),
        };
        if let KmsPrimaryUpdate::Framebuffer { framebuffer, in_fence, .. } = &job.primary {
            result.writes.push(PlaneAccess {
                plane: Plane::Primary, framebuffer: Some(framebuffer.get()),
                source: job.direct_primary_lease.as_ref().map(|lease| (lease.surface_id(), lease.buffer_id().get())),
            });
            result.input_fence = in_fence.as_ref().map(AsRawFd::as_raw_fd);
        }
        match &job.cursor {
            KmsCursorUpdate::Unchanged => {}
            KmsCursorUpdate::Disable => result.writes.push(PlaneAccess { plane: Plane::Cursor, framebuffer: None, source: None }),
            KmsCursorUpdate::Set(state) => result.writes.push(PlaneAccess {
                plane: Plane::Cursor, framebuffer: state.framebuffer_id,
                source: job.cursor_pin.as_ref().and_then(|pin| pin.client_source_identity()),
            }),
        }
        use super::KmsOverlayUpdate;
        let leaves = match &job.overlay {
            KmsOverlayUpdate::Unchanged => &[][..],
            KmsOverlayUpdate::Batch(leaves) if leaves.len() >= 2 => leaves.as_slice(),
            leaf => std::slice::from_ref(leaf),
        };
        // One traversal, rather than constructing and then traversing a
        // separate overlay update vector just to recover resource evidence.
        for leaf in leaves {
            let update = leaf.kms_update()?;
            let plane = Plane::Overlay(update.plane_id().get());
            if result.writes.iter().any(|write| write.plane == plane) {
                return None;
            }
            let (framebuffer, source) = match leaf {
                KmsOverlayUpdate::Attach { framebuffer, lease, .. } =>
                    (Some(framebuffer.get()), Some((lease.surface_id(), lease.buffer_id()))),
                KmsOverlayUpdate::Detach { .. } => (None, None),
                _ => return None,
            };
            result.writes.push(PlaneAccess { plane, framebuffer, source });
        }
        Some(result)
    }

    /// This is a necessary conflict proof, not authorization to reorder:
    /// separate imported buffers can alias memory and disjoint planes can
    /// still contend for driver resources. Scene proof and TEST_ONLY remain
    /// required for speculative ordering.
    pub(super) fn conflict_with(&self, other: &Self) -> Option<DependencyConflict> {
        if self.output != other.output { return Some(DependencyConflict::OutputDomain); }
        if self.base != other.base { return Some(DependencyConflict::ValidationBase); }
        if self.presentation != other.presentation { return Some(DependencyConflict::PresentationState); }
        if self.presentation.0.is_async() || self.color_barrier || other.color_barrier
            || self.required_overlay_coverage || other.required_overlay_coverage
        { return Some(DependencyConflict::GlobalBarrier); }
        for a in [self.input_fence, self.cursor_fence].into_iter().flatten() {
            if [other.input_fence, other.cursor_fence].into_iter().flatten().any(|b| a == b) {
                return Some(DependencyConflict::SharedFence);
            }
        }
        self.writes.iter().find_map(|a| other.writes.iter().find_map(|b| a.conflict_with(*b, false)))
    }

    pub(super) fn independent_of(&self, other: &Self) -> bool {
        self.conflict_with(other).is_none()
    }

    pub(super) fn cursor_conflict(
        &self, framebuffer: Option<u32>, source: Option<(u32, u64)>,
        acquire_fence: Option<i32>, replace: bool,
    ) -> Option<DependencyConflict> {
        if acquire_fence.zip(self.input_fence).is_some_and(|(a, b)| a == b) {
            return Some(DependencyConflict::SharedFence);
        }
        let incoming = PlaneAccess { plane: Plane::Cursor, framebuffer, source };
        self.writes.iter().find_map(|write| write.conflict_with(incoming, replace))
    }

    pub(super) fn can_add_independent_cursor(&self, framebuffer: Option<u32>) -> bool {
        self.cursor_conflict(framebuffer, None, None, false).is_none()
    }

    pub(super) fn can_replace_cursor(&self, framebuffer: Option<u32>) -> bool {
        self.cursor_conflict(framebuffer, None, None, true).is_none()
    }
}

/// Bounded precedence graph: one accepted predecessor, one executing
/// predecessor, one acknowledged base and one queued successor. A terminal
/// edge is remembered across contended publication; it cannot be resurrected
/// by an enqueue racing the invalidation.
#[derive(Debug, Clone, Copy)]
pub(super) struct PrecedenceGraph {
    pub(super) established: Option<super::EstablishedKmsBase>,
    pub(super) executing: Option<super::KmsCommitBundleIdentity>,
    pub(super) inflight: Option<super::KmsCommitBundleIdentity>,
    pub(super) invalidated: Option<super::KmsCommitBundleIdentity>,
}

impl PrecedenceGraph {
    pub(super) fn disposition(self, required: KmsValidationBase) -> super::ValidationBaseDisposition {
        use super::ValidationBaseDisposition::*;
        if let KmsValidationBase::Predecessor(owner) = required {
            if self.invalidated == Some(owner) { return Invalidated; }
            let live = self.inflight == Some(owner) || self.executing == Some(owner);
            if let Some(base) = self.established {
                return match super::validation_base_ready(base, required) {
                    Wait if !live => Invalidated,
                    other => other,
                };
            }
            return if live { Wait } else { Invalidated };
        }
        self.established.map_or(Ready, |base| super::validation_base_ready(base, required))
    }
}

/// The only candidates at the freeze boundary are the original immutable
/// job and the same job with the exact compatible cursor component. Neither
/// candidate obtains another physical reservation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum FusionCandidate {
    Qualified,
    Validate,
    PreservePrimary,
}

/// Cost of optional speculative TEST_ONLY work. Existing mandatory tests
/// remain legal even with no slack. The additional fallback test is charged
/// separately and saturating arithmetic fails closed on overflow.
pub(super) fn select_fusion_candidate(
    now_ns: u64, deadline_ns: Option<u64>, dispatch_ns: u64, test_ns: u64,
    requires_test: bool, original_requires_test: bool, reversible: bool,
) -> FusionCandidate {
    if !requires_test { return FusionCandidate::Qualified; }
    let Some(deadline) = deadline_ns else { return FusionCandidate::Validate; };
    if !reversible { return FusionCandidate::PreservePrimary; }
    let test = test_ns.max(100_000);
    let extra_tests = if original_requires_test { 1 } else { 2 };
    let budget = dispatch_ns.saturating_add(test.saturating_mul(extra_tests))
        .saturating_add(super::timing::DISPATCH_GUARD_NS);
    if now_ns < deadline && deadline - now_ns >= budget {
        FusionCandidate::Validate
    } else {
        FusionCandidate::PreservePrimary
    }
}

/// Worker-local, bounded cooldown for optional combined qualifications.
/// Never use negative evidence to authorize a hardware submission.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct FusionScope {
    output: oblivion_one::core::OutputId,
    generation: u64,
    crtc: u32,
    mode: oblivion_one::compositor::OutputPresentationMode,
    class: super::timing::KmsServiceClass,
    overlays: bool,
}

impl FusionScope {
    pub(super) fn for_job(job: &KmsCommitJob) -> Self {
        Self { output: job.output_id, generation: job.output_epoch.get(), crtc: job.crtc_id,
            mode: job.presentation_mode(), class: super::timing::KmsServiceClass::from_kind(job.kind),
            overlays: !job.overlay.is_unchanged() }
    }
}

#[derive(Default)]
pub(super) struct FusionBackoff {
    entries: smallvec::SmallVec<[(FusionScope, u64); 4]>,
}

impl FusionBackoff {
    pub(super) fn blocked(&mut self, scope: FusionScope, now: u64) -> bool {
        self.entries.retain(|(_, until)| now < *until);
        self.entries.iter().any(|(key, _)| *key == scope)
    }

    pub(super) fn reject(&mut self, scope: FusionScope, now: u64, interval: u64) {
        self.entries.retain(|(key, until)| *key != scope && now < *until);
        if self.entries.len() == 4 { self.entries.remove(0); }
        let hold = interval.saturating_mul(2).clamp(1_000_000, 32_000_000);
        self.entries.push((scope, now.saturating_add(hold)));
    }

    pub(super) fn clear(&mut self) { self.entries.clear(); }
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

/// A logical claim is not a queued job: no token, buffer lease, or kernel
/// ownership moves until the runtime admits it. The protected cutoff is
/// the earliest of the owner's service deadline and its submit wake.
#[derive(Clone, Copy, Debug)]
pub(crate) struct ProtectedFixedClaim {
    target: PresentationTarget,
    latest_start_ns: Option<u64>,
    mode: Option<crate::native_output::presentation::kms_timing::KmsModeTimingKey>,
    release_guard_ns: u64,
}

impl ProtectedFixedClaim {
    pub(crate) fn target_only(target: PresentationTarget) -> Self {
        Self { target, latest_start_ns: None, mode: None, release_guard_ns: super::timing::DISPATCH_GUARD_NS }
    }

    pub(crate) fn with_window(
        target: PresentationTarget,
        window: crate::native_output::presentation::kms_timing::KmsSubmitWindow,
        service_deadline_ns: Option<u64>,
    ) -> Option<Self> {
        (target.presentation_time.get() == window.target_presentation_ns()).then(|| Self {
            target,
            latest_start_ns: Some(service_deadline_ns.map_or(window.worker_wake_at_ns(),
                |deadline| deadline.min(window.worker_wake_at_ns()))),
            mode: window.mode_key(),
            release_guard_ns: super::timing::DISPATCH_GUARD_NS,
        })
    }

    pub(crate) fn with_dispatch_floor(mut self,
        window: crate::native_output::presentation::kms_timing::KmsSubmitWindow,
        budget_ns: u64,
    ) -> Option<Self> {
        if window.target_presentation_ns() != self.target.presentation_time.get() { return None; }
        let latest = window.commit_complete_deadline_ns().checked_sub(window.dispatch_budget_ns().max(budget_ns))?;
        if latest < window.earliest_submit_ns() { return None; }
        self.latest_start_ns = Some(self.latest_start_ns.map_or(latest, |old| old.min(latest)));
        Some(self)
    }

    pub(crate) fn with_release_guard(mut self, guard_ns: u64) -> Self {
        self.release_guard_ns = self.release_guard_ns.max(guard_ns);
        self
    }
}

/// Pre-admission scheduling over all already-known logical claims. A
/// candidate may consume a physical refresh only if every protected owner
/// still has a later refresh and a usable dispatch/preparation window.
/// Callers establish scene and plane independence before using this proof.
pub(crate) fn fixed_offer_can_admit_before(
    target: PresentationTarget,
    window: crate::native_output::presentation::kms_timing::KmsSubmitWindow,
    now_ns: u64,
    protected: impl IntoIterator<Item = ProtectedFixedClaim>,
) -> bool {
    plan_fixed_offer(target, window, now_ns, protected).is_ok()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FixedOfferBlocker {
    EstimatedTarget,
    TimingMismatch,
    CandidateDeadline,
    ProtectedRefresh,
    ModeMismatch,
    ProtectedDispatchWindow,
}

/// Strict admission proof for optional fixed-refresh work. Use the larger
/// of the frozen and newly published dispatch estimates; a newer estimate
/// cannot retroactively shorten a reservation's required service budget.
pub(crate) fn fixed_admission_fits(
    target: PresentationTarget,
    window: crate::native_output::presentation::kms_timing::KmsSubmitWindow,
    now_ns: u64,
    current_dispatch_ns: u64,
) -> bool {
    !target.estimated
        && target.presentation_time.get() == window.target_presentation_ns()
        && now_ns < window.commit_complete_deadline_ns()
        && now_ns <= window.worker_wake_at_ns()
        && window.worker_wake_at_ns().checked_add(window.dispatch_budget_ns().max(current_dispatch_ns))
            .is_some_and(|end| end <= window.commit_complete_deadline_ns())
}

/// Pre-admission temporal dependency proof. No mutation and no allocation;
/// a candidate must leave all protected owners' service windows reachable.
fn plan_fixed_offer(
    target: PresentationTarget,
    window: crate::native_output::presentation::kms_timing::KmsSubmitWindow,
    now_ns: u64,
    protected: impl IntoIterator<Item = ProtectedFixedClaim>,
) -> Result<(), FixedOfferBlocker> {
    use FixedOfferBlocker::*;
    if target.estimated { return Err(EstimatedTarget); }
    if window.target_presentation_ns() != target.presentation_time.get() {
        return Err(TimingMismatch);
    }
    // late_latch windows clamp wake to not-before, which by itself
    // does not prove the remaining dispatch budget fits. A bypass is
    // optional and must meet the stricter full-cost admission contract.
    if !fixed_admission_fits(target, window, now_ns, 0) {
        return Err(CandidateDeadline);
    }
    for claim in protected {
        if !fixed_refresh_precedes(target, claim.target) { return Err(ProtectedRefresh); }
        if window.mode_key().zip(claim.mode).is_some_and(|(a, b)| a != b) {
            return Err(ModeMismatch);
        }
        if !claim.latest_start_ns.is_none_or(|latest| {
            target.physical_claim().presentation_time.get()
                .checked_add(claim.release_guard_ns)
                .is_some_and(|release| release < latest)
        }) { return Err(ProtectedDispatchWindow); }
    }
    Ok(())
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
    fn precedence_graph_rejects_orphan_pending_and_terminal_edges() {
        use super::super::{EstablishedKmsBase, ValidationBaseDisposition::*};
        let identity = test_job(42).identity();
        let required = KmsValidationBase::Predecessor(identity);
        let mut graph = PrecedenceGraph { established: Some(EstablishedKmsBase::Pending(identity)),
            executing: None, inflight: None, invalidated: None };
        assert_eq!(graph.disposition(required), Invalidated);
        graph.inflight = Some(identity);
        assert_eq!(graph.disposition(required), Wait);
        graph.established = Some(EstablishedKmsBase::Bundle(identity));
        assert_eq!(graph.disposition(required), Ready);
        graph.invalidated = Some(identity);
        assert_eq!(graph.disposition(required), Invalidated);
    }

    #[test]
    fn optional_fusion_backoff_is_bounded_scoped_and_expires() {
        let scope = FusionScope::for_job(&test_job(42));
        let mut backoff = FusionBackoff::default();
        backoff.reject(scope, 100, 6_000_000);
        assert!(backoff.blocked(scope, 12_000_099));
        assert!(!backoff.blocked(FusionScope { overlays: !scope.overlays, ..scope }, 100));
        assert!(!backoff.blocked(FusionScope { generation: scope.generation + 1, ..scope }, 100));
        assert!(!backoff.blocked(scope, 12_000_100));
        for generation in 1..=12 {
            backoff.reject(FusionScope { generation, ..scope }, 200, u64::MAX);
        }
        assert_eq!(backoff.entries.len(), 4);
        backoff.clear();
        assert!(backoff.entries.is_empty());
    }

    #[test]
    fn speculative_fusion_budget_preserves_primary_on_late_or_irreversible_candidate() {
        use FusionCandidate::*;
        assert_eq!(select_fusion_candidate(100, Some(101), 500_000, 200_000, false, false, false), Qualified);
        assert_eq!(select_fusion_candidate(100, Some(2_000_000), 500_000, 200_000, true, false, true), Validate);
        assert_eq!(select_fusion_candidate(100, Some(500_000), 500_000, 200_000, true, false, true), PreservePrimary);
        assert_eq!(select_fusion_candidate(100, Some(2_000_000), 500_000, 200_000, true, false, false), PreservePrimary);
        assert_eq!(select_fusion_candidate(100, Some(2_000_000), u64::MAX, u64::MAX, true, false, true), PreservePrimary);
    }

    #[test]
    fn footprint_detects_shared_client_resources_even_with_distinct_framebuffers() {
        let primary = PlaneAccess { plane: Plane::Primary, framebuffer: Some(41), source: Some((9, 100)) };
        let mut cursor = PlaneAccess { plane: Plane::Cursor, framebuffer: Some(42), source: Some((10, 100)) };
        assert_eq!(primary.conflict_with(cursor, true), Some(DependencyConflict::SharedClientBuffer));
        cursor.source = Some((9, 101));
        assert_eq!(primary.conflict_with(cursor, true), Some(DependencyConflict::SharedSurface));
        cursor.source = Some((10, 101));
        assert_eq!(primary.conflict_with(cursor, true), None);
        cursor.framebuffer = Some(41);
        assert_eq!(primary.conflict_with(cursor, true), Some(DependencyConflict::SharedFramebuffer));
        assert_eq!(cursor.conflict_with(cursor, false), Some(DependencyConflict::SamePlane));
        assert_eq!(cursor.conflict_with(cursor, true), None);
    }

    #[test]
    fn distinct_overlay_framebuffers_with_same_client_buffer_conflict() {
        use crate::native_output::scanout::{OverlayPlaneLease, KmsBufferOwners, test_direct_primary_framebuffer};
        use oblivion_one::native::kms::{FramebufferId, AtomicPlaneGeometry};
        use std::sync::{Arc, atomic::AtomicU64};
        let attachment = |plane, framebuffer| {
            let (fb, buffer, _) = test_direct_primary_framebuffer(framebuffer);
            let geometry = AtomicPlaneGeometry::fullscreen(4, 4).unwrap();
            KmsOverlayUpdate::Attach {
                framebuffer: FramebufferId::new(framebuffer).unwrap(), geometry,
                lease: OverlayPlaneLease::new(plane, plane, geometry, buffer, fb,
                    Arc::new(AtomicU64::new(0)), &KmsBufferOwners::default()),
            }
        };
        // The test helper allocates the first BufferId in each fixture.
        let mut a = test_job(1);
        a.primary = KmsPrimaryUpdate::Unchanged;
        a.overlay = attachment(8, 70);
        let mut b = test_job(2);
        b.primary = KmsPrimaryUpdate::Unchanged;
        b.overlay = attachment(9, 71);
        let a = CommitDependencies::from_job(&a).unwrap();
        let b = CommitDependencies::from_job(&b).unwrap();
        assert_eq!(a.conflict_with(&b), Some(DependencyConflict::SharedClientBuffer));
        assert_eq!(b.conflict_with(&a), Some(DependencyConflict::SharedClientBuffer));
        let mut barrier = b;
        barrier.color_barrier = true;
        assert_eq!(a.conflict_with(&barrier), Some(DependencyConflict::GlobalBarrier));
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
    fn logical_offer_must_preserve_every_protected_service_window() {
        use crate::native_output::presentation::kms_timing::KmsSubmitWindow;
        use oblivion_one::native::presentation_deadline::{MonotonicTimestampNs, PresentationTargetReason};
        let target = |sequence: u64| {
            let mut t = test_job(sequence).reservation.fixed_target().unwrap();
            t.estimated = false;
            t.reason = PresentationTargetReason::Normal;
            t.presentation_time = MonotonicTimestampNs::new(sequence * 16_000_000);
            t.physical_claim.presentation_time = t.presentation_time;
            t
        };
        let first = target(1);
        let later = target(2);
        let last = target(3);
        let window = |t: PresentationTarget| KmsSubmitWindow::try_new(
            t.presentation_time.get(), 0, 300_000, 200_000).unwrap();
        let primary = ProtectedFixedClaim::with_window(last, window(last), None).unwrap();
        let cursor = ProtectedFixedClaim::with_window(later, window(later), Some(20_000_000)).unwrap();
        assert!(fixed_offer_can_admit_before(first, window(first), 1_000_000, [primary, cursor]));
        assert!(fixed_admission_fits(first, window(first), 1_000_000, 0));
        assert!(primary.with_dispatch_floor(window(primary.target), u64::MAX).is_none());
        assert!(primary.with_dispatch_floor(window(primary.target), 300_000).is_some());
        assert!(!fixed_admission_fits(first, window(first), 1_000_000, 300_001));
        assert!(!fixed_admission_fits(first, window(first), 1_000_000, u64::MAX));
        assert!(!fixed_admission_fits(first, window(first), window(first).worker_wake_at_ns() + 1, 0));
        assert!(!fixed_offer_can_admit_before(first, window(first), 1_000_000,
            [primary, cursor.with_release_guard(4_000_000)]));
        assert!(!fixed_offer_can_admit_before(first, window(first), 1_000_000,
            [primary.with_release_guard(u64::MAX)]));
        let urgent = ProtectedFixedClaim::with_window(later, window(later), Some(16_040_000)).unwrap();
        assert!(!fixed_offer_can_admit_before(first, window(first), 1_000_000, [primary, urgent]));
        assert_eq!(plan_fixed_offer(first, window(first), 1_000_000, [primary, urgent]),
            Err(FixedOfferBlocker::ProtectedDispatchWindow));
        assert_eq!(plan_fixed_offer(later, window(later), 1_000_000, [primary, cursor]),
            Err(FixedOfferBlocker::ProtectedRefresh));
        assert_eq!(plan_fixed_offer(first, window(later), 1_000_000, [primary]),
            Err(FixedOfferBlocker::TimingMismatch));
        assert!(!fixed_offer_can_admit_before(later, window(later), 1_000_000, [primary, cursor]));
        assert!(!fixed_offer_can_admit_before(first, window(first), 16_000_000, [primary]));
        assert!(ProtectedFixedClaim::with_window(last, window(later), None).is_none());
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
