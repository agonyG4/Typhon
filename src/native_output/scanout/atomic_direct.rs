use std::os::fd::OwnedFd;

use crate::native_output::output::DrmSessionGeneration;
use oblivion_one::compositor::{
    CompositorFrameBatchId, DirectScanoutSceneCandidate, DirectScanoutSceneRejection,
    PresentationRect,
};
use oblivion_one::native::OutputEpochId;

use super::*;
use crate::native_output::presentation::transaction::FramePresentationReservation;

#[derive(Debug)]
pub(crate) struct SubmittedDirectPrimary {
    pub(crate) transaction_id: OutputTransactionId,
    pub(crate) token: PageFlipToken,
    pub(crate) lease: DirectPrimaryLease,
    pub(crate) submit_started_at: MonotonicTimestampNs,
    pub(crate) submit_returned_at: MonotonicTimestampNs,
    pub(crate) out_fence: Option<OwnedFd>,
    pub(crate) frame_id: u64,
    pub(crate) protocol_batch_id: CompositorFrameBatchId,
    pub(crate) reservation: FramePresentationReservation,
}

#[derive(Debug)]
pub(crate) struct PresentedDirectPrimary {
    pub(crate) transaction_id: OutputTransactionId,
    pub(crate) token: PageFlipToken,
    pub(crate) lease: DirectPrimaryLease,
    pub(crate) presented_at: MonotonicTimestampNs,
    pub(crate) frame_id: u64,
    pub(crate) protocol_batch_id: CompositorFrameBatchId,
    pub(crate) reservation: FramePresentationReservation,
    pub(crate) submit_started_at: MonotonicTimestampNs,
    pub(crate) submit_returned_at: MonotonicTimestampNs,
}

// The ledger owns logical obligations, the worker job owns queued resources,
// the arbiter owns kernel identity, and this type owns only submitted,
// presented, or suspended direct leases.
#[derive(Debug, Default)]
pub(crate) struct DirectPrimaryOwnership {
    pub(crate) submitted: Option<SubmittedDirectPrimary>,
    pub(crate) presented: Option<PresentedDirectPrimary>,
    pub(crate) suspended: Vec<DirectPrimaryLease>,
}

#[derive(Debug)]
pub(crate) struct SubmittedDirectPrimaryError {
    pub(crate) error: io::Error,
    pub(crate) submitted: SubmittedDirectPrimary,
}

#[derive(Debug)]
pub(crate) struct DirectOwnershipError {
    pub(crate) error: io::Error,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct DirectPageflipInfo {
    pub(crate) frame_id: u64,
    pub(crate) transaction_id: OutputTransactionId,
    pub(crate) token: PageFlipToken,
    pub(crate) surface_id: u32,
    pub(crate) root_surface_id: u32,
    pub(crate) buffer_id: oblivion_one::render_backend::buffer::BufferId,
    pub(crate) surface_scene_node_id: oblivion_one::core::SceneNodeId,
    pub(crate) window_scene_node_id: oblivion_one::core::SceneNodeId,
    pub(crate) presented_window_rect: PresentationRect,
    pub(crate) render_generation: u64,
    pub(crate) effect_identity_signature: u64,
    pub(crate) surface_presentation_generation: u64,
    pub(crate) commit_sequence: oblivion_one::compositor::SurfaceCommitSequence,
    pub(crate) candidate_key: DirectScanoutCandidateKey,
    pub(crate) protocol_batch_id: CompositorFrameBatchId,
    pub(crate) reservation: FramePresentationReservation,
    pub(crate) submit_started_at: MonotonicTimestampNs,
    pub(crate) submit_returned_at: MonotonicTimestampNs,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ExpectedPresentedDirectPrimary {
    pub(crate) transaction_id: OutputTransactionId,
    pub(crate) token: PageFlipToken,
    pub(crate) surface_id: u32,
    pub(crate) candidate_key: DirectScanoutCandidateKey,
    pub(crate) framebuffer_id: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DirectRetirementMismatch {
    MissingOwnership,
    SubmittedOwnership,
    WorkerOwnership,
    SuspendedOwnership,
    TransactionId,
    PageflipToken,
    CandidateKey,
    SurfaceId,
    FramebufferId,
}

#[derive(Debug)]
pub(crate) enum PresentedDirectRetirement {
    Retired {
        lease: Box<DirectPrimaryLease>,
    },
    Mismatch {
        expected: ExpectedPresentedDirectPrimary,
        retained: Box<PresentedDirectPrimary>,
        reason: DirectRetirementMismatch,
    },
    Missing {
        expected: ExpectedPresentedDirectPrimary,
    },
}

#[derive(Debug, Clone)]
pub(crate) struct PreparedDirectPageflip {
    pub(crate) transaction_id: OutputTransactionId,
    pub(crate) token: PageFlipToken,
    pub(crate) presented_at: MonotonicTimestampNs,
    pub(crate) surface_damage: oblivion_one::compositor::SurfaceDamagePresentation,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DirectReleaseProof {
    ComposedPageflip,
    SynchronousModeset,
    Restored,
    TargetDestroyed,
    Unproven,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DirectReleaseDeferral {
    SubmittedOwnership,
    WorkerOwnership,
    UnprovenTeardown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DirectReleaseViolation {
    Submitted,
    Worker,
    Suspended,
    Retirement(DirectRetirementMismatch),
}

#[derive(Debug)]
pub(crate) enum DirectReleaseOutcome {
    Released {
        presented: Option<Box<PresentedDirectPrimary>>,
        suspended: Vec<DirectPrimaryLease>,
    },
    Deferred {
        reason: DirectReleaseDeferral,
    },
    Violation {
        reason: DirectReleaseViolation,
    },
}

#[derive(Debug)]
pub(crate) enum CompositedTransitionResult {
    Completed {
        released: Option<Box<DirectPrimaryLease>>,
    },
    Fatal {
        reason: DirectReleaseViolation,
    },
}

#[derive(Debug)]
pub(crate) struct DirectPageflipCompletion {
    pub(crate) frame_id: u64,
    pub(crate) transaction_id: OutputTransactionId,
    pub(crate) token: PageFlipToken,
    pub(crate) surface_id: u32,
    pub(crate) root_surface_id: u32,
    pub(crate) presented_window_rect: PresentationRect,
    pub(crate) framebuffer_id: u32,
    pub(crate) candidate_key: DirectScanoutCandidateKey,
    pub(crate) protocol_batch_id: CompositorFrameBatchId,
    pub(crate) reservation: FramePresentationReservation,
    pub(crate) presented_at: MonotonicTimestampNs,
    pub(crate) submit_started_at: MonotonicTimestampNs,
    pub(crate) submit_returned_at: MonotonicTimestampNs,
    pub(crate) surface_damage: oblivion_one::compositor::SurfaceDamagePresentation,
    pub(crate) replaced: Option<PresentedDirectPrimary>,
}

/// Both domains are planned without consuming an opportunity. Select only
/// after exact mode qualification and before taking the protocol batch.
#[derive(Debug, Clone, Copy)]
pub(crate) struct DirectReservationOptions {
    pub(crate) fixed: Option<(
        PresentationTarget,
        crate::native_output::presentation::kms_timing::KmsSubmitWindow,
    )>,
    pub(crate) variable:
        Option<crate::native_output::presentation::transaction::VariablePresentationReservation>,
}

impl DirectReservationOptions {
    pub(crate) fn select(
        self,
        qualified: crate::native_output::presentation::transaction::OutputPresentationStateKey,
        confirmed: crate::native_output::presentation::transaction::OutputPresentationStateKey,
        commit_timing_owned: bool,
        pacing_mode: NativeOutputPacingMode,
    ) -> Option<FramePresentationReservation> {
        if qualified == confirmed
            && qualified.mode == oblivion_one::compositor::OutputPresentationMode::AdaptiveSync
            && !commit_timing_owned
            && pacing_mode == NativeOutputPacingMode::ReactiveDouble
            && let Some(variable) = self.variable
            && variable.reason() == PresentationTargetReason::ReactiveDouble
            && !variable.prepared_with_overlap()
            && variable.overlap_context().is_none()
        {
            return Some(FramePresentationReservation::Variable(variable));
        }
        self.fixed
            .map(|(target, _)| FramePresentationReservation::Fixed(target))
    }
}

#[derive(Debug)]
pub(crate) enum DirectScanoutAttempt {
    Rejected(DirectScanoutSceneRejection),
    Fallback(&'static str),
    TimingDeferred,
    Unchanged,
    AdmissionRejected {
        transaction_id: OutputTransactionId,
        reason: crate::native_output::kms_worker::KmsWorkerAdmissionError,
    },
    WorkerQueued {
        transaction_id: OutputTransactionId,
        token: u64,
        framebuffer_id: u32,
        cursor_revision: Option<crate::native_output::presentation::plane::CursorRevision>,
        lease: Box<DirectPrimaryLease>,
        admission: crate::native_output::kms_worker::KmsCommitAdmissionPermit,
        test_only: crate::native_output::kms_worker::KmsTestOnlyPolicy,
        presentation_timing: crate::native_output::presentation::kms_timing::KmsPresentationTiming,
    },
}

#[derive(Debug, Default, Clone, Copy)]
pub(crate) struct DirectScanoutCounters {
    pub(crate) candidate_checks: u64,
    pub(crate) candidates_accepted: u64,
    pub(crate) import_attempts: u64,
    pub(crate) import_cache_hits: u64,
    pub(crate) import_failures: u64,
    pub(crate) test_only_attempts: u64,
    pub(crate) test_only_rejections: u64,
    pub(crate) submit_rejections: u64,
    pub(crate) submissions: u64,
    pub(crate) presentations: u64,
    pub(crate) entries: u64,
    pub(crate) direct_replacements: u64,
    pub(crate) exits: u64,
    pub(crate) combined_cursor_rejections: u64,
    pub(crate) fallback_redraws: u64,
    pub(crate) same_buffer_resubmissions: u64,
    pub(crate) same_buffer_suppressed: u64,
    pub(crate) out_fences_received: u64,
    pub(crate) out_fence_missing: u64,
    pub(crate) test_only_timing: TimingSummary,
    pub(crate) real_submit_timing: TimingSummary,
    pub(crate) composited_fallbacks: u64,
    pub(crate) stale_candidate_rejections: u64,
    pub(crate) cleanup_failures: u64,
    pub(crate) composited_render_ahead_suppressed: u64,
    pub(crate) worker_admission_rejected: u64,
    pub(crate) live_leases: u64,
    pub(crate) validation_cache_hits: u64,
    /// Includes bypasses for compatibility with existing performance traces.
    pub(crate) validation_cache_misses: u64,
    pub(crate) validation_overlay_bypasses: u64,
    pub(crate) validation_in_fence_bypasses: u64,
    pub(crate) validation_rejection_cooldown_hits: u64,
    pub(crate) pending_prepare_imports: u64,
    pub(crate) pending_prepare_reuses: u64,
    pub(crate) pending_prepare_failures: u64,
    pub(crate) real_submit_attempts: u64,
    pub(crate) fallback_cycles: u64,
    pub(crate) fallback_cycles_current: u64,
    pub(crate) fallback_cycles_last: u64,
    pub(crate) fallback_cycles_max: u64,
    pub(crate) duplicate_feedback: u64,
    pub(crate) early_release_prevented: u64,
    pub(crate) early_release_violations: u64,
    pub(crate) dmabuf_feedback_unchanged_rebuilds: u64,
    pub(crate) worker_queue_overflow: u64,
    pub(crate) callback_owner_leak_events: u64,
    pub(crate) callback_owner_leaked_callbacks: u64,
    pub(crate) first_blocker: Option<&'static str>,
    pub(crate) last_blocker: Option<&'static str>,
    pub(crate) blocker_set: u64,
}

impl DirectScanoutCounters {
    pub(crate) fn record_test_only(&mut self, duration_ns: u64, rejected: bool) {
        self.test_only_attempts = self.test_only_attempts.saturating_add(1);
        self.test_only_timing.record(duration_ns);
        if rejected {
            self.test_only_rejections = self.test_only_rejections.saturating_add(1);
        }
    }

    pub(crate) fn record_real_submit_attempt(&mut self, rejected: bool) {
        self.real_submit_attempts = self.real_submit_attempts.saturating_add(1);
        if rejected {
            self.submit_rejections = self.submit_rejections.saturating_add(1);
        }
    }
}

/// Require several distinct qualified publications after an unqualified
/// buffer. This is only an anti-oscillation policy, never allocation proof.
/// No timers, extra wakeups, retained buffer handles or per-frame allocation.
#[derive(Debug, Default)]
pub(crate) struct DirectAllocationStability {
    owner: Option<(u32, u64)>,
    last_content: Option<(u64, u64)>,
    recovering: bool,
    qualified_streak: u8,
}

impl DirectAllocationStability {
    const REQUIRED: u8 = 4;

    /// A prediction cannot count as a qualified publication. During mixed
    /// pool recovery, only prepare when the next distinct qualified
    /// publication could actually leave recovery.
    pub(crate) fn may_prepare(&self, owner: (u32, u64)) -> bool {
        self.owner != Some(owner)
            || !self.recovering
            || self.qualified_streak >= Self::REQUIRED - 1
    }

    pub(crate) fn allow(
        &mut self,
        surface_id: u32,
        surface_generation: u64,
        buffer_id: u64,
        content_epoch: u64,
        qualified: bool,
    ) -> bool {
        let owner = (surface_id, surface_generation);
        if self.owner != Some(owner) {
            *self = Self {
                owner: Some(owner),
                ..Self::default()
            };
        }
        let content = (buffer_id, content_epoch);
        if !qualified {
            self.last_content = Some(content);
            self.recovering = true;
            self.qualified_streak = 0;
            return false;
        }
        if !self.recovering {
            return true;
        }
        if self.last_content != Some(content) {
            self.last_content = Some(content);
            self.qualified_streak = self.qualified_streak.saturating_add(1);
        }
        if self.qualified_streak >= Self::REQUIRED {
            self.recovering = false;
            return true;
        }
        false
    }
}

/// Allocation-only prediction. No queue ownership, extra wakeup, or
/// relaxation of the real presentation gates. Learn from measured import
/// time and actual reuse, not from repeated scheduler observations.
#[derive(Debug, Default)]
pub(crate) struct DirectPreparationPredictor {
    last_attempt: Option<oblivion_one::compositor::PendingDirectReservation>,
    estimated_ns: u64,
    misses: u8,
    backoff_until: Option<std::time::Instant>,
}

impl DirectPreparationPredictor {
    const INITIAL_NS: u64 = 500_000;
    const GUARD_NS: u64 = 250_000;

    pub(crate) fn budget(&self) -> std::time::Duration {
        std::time::Duration::from_nanos(
            self.estimated_ns
                .max(Self::INITIAL_NS)
                .saturating_add(Self::GUARD_NS),
        )
    }

    pub(crate) fn permit(
        &mut self,
        reservation: oblivion_one::compositor::PendingDirectReservation,
        now: std::time::Instant,
        deadline: Option<std::time::Instant>,
    ) -> bool {
        if self.last_attempt == Some(reservation)
            || !self.has_budget(now, reservation.remaining(now), deadline)
        {
            return false;
        }
        self.last_attempt = Some(reservation);
        true
    }

    fn has_budget(
        &self,
        now: std::time::Instant,
        remaining: std::time::Duration,
        deadline: Option<std::time::Instant>,
    ) -> bool {
        if self.backoff_until.is_some_and(|until| now < until) {
            return false;
        }
        let available = deadline.map_or(remaining, |at| {
            remaining.min(at.saturating_duration_since(now))
        });
        available >= self.budget()
    }

    pub(crate) fn observe_import(&mut self, cost: std::time::Duration) {
        let sample = u64::try_from(cost.as_nanos()).unwrap_or(u64::MAX);
        // Fast increase, slow decay. No speculative measurement can
        // shorten the actual presentation reservation or guarantee an ioctl bound.
        self.estimated_ns = sample.max(self.estimated_ns.saturating_sub(self.estimated_ns / 8));
    }

    pub(crate) fn observe_outcome(&mut self, reused: bool, now: std::time::Instant) {
        if reused {
            self.misses = 0;
            self.backoff_until = None;
        } else {
            self.misses = self.misses.saturating_add(1).min(5);
            self.backoff_until =
                now.checked_add(std::time::Duration::from_millis(2 << self.misses));
        }
    }
}

/// The record owns neither client pixels nor a physical presentation slot.
pub(crate) struct PendingDirectPreparationRecord {
    pub(crate) reservation: oblivion_one::compositor::PendingDirectReservation,
    pub(crate) framebuffer: Option<std::sync::Weak<super::ImportedDirectFramebuffer>>,
}

impl PendingDirectPreparationRecord {
    pub(crate) fn take_for_published(
        self,
        candidate: &DirectScanoutSceneCandidate,
        now: std::time::Instant,
    ) -> Option<std::sync::Weak<super::ImportedDirectFramebuffer>> {
        if !self.reservation.expired(now) && self.reservation.matches_published(candidate) {
            self.framebuffer
        } else {
            None
        }
    }
}

pub(crate) struct DirectScanoutControl {
    pub(crate) output_id: OutputId,
    pub(crate) ownership: DirectPrimaryOwnership,
    pub(crate) framebuffer_cache: DirectFramebufferCache,
    pub(crate) pending_preparation: Option<PendingDirectPreparationRecord>,
    pub(crate) preparation_predictor: DirectPreparationPredictor,
    pub(crate) inhibit_until_composited_present: bool,
    /// The panel is about to be turned off: no client buffer may be put on a
    /// plane, and those on one are replaced by a composed frame.
    pub(crate) composited_only: bool,
    pub(crate) counters: DirectScanoutCounters,
    pub(crate) drm_session_generation: DrmSessionGeneration,
    pub(crate) output_epoch: OutputEpochId,
    pub(crate) validation_cache: DirectPlaneValidationCache,
    /// TEST_ONLY verdicts for client buffers on the overlay plane; diagnostic.
    pub(crate) overlay_client_probe: OverlayClientProbe,
    /// Client buffers currently scanned out on overlay planes.
    pub(crate) overlay_ownership: OverlayPlaneOwnership,
    pub(crate) overlay_learning: super::OverlayLearning,
    /// Window promotion is enabled by default; set TYPHON_OVERLAY_PROMOTION=0 to disable.
    pub(crate) overlay_promotion_enabled: bool,
    /// A rejected split frame disarms exclusion until output recreation.
    pub(crate) split_primary_inhibited: bool,
    /// A rejected content refresh disables independent replacement for this output.
    pub(crate) overlay_refresh_inhibited: bool,
    /// The last window the scene offered for promotion. A window is promoted
    /// only once it has been offered twice in a row at the same place, so a
    /// window being dragged never is.
    pub(crate) overlay_promotion_last: Option<((u32, u32, u32, u32, u32), u32)>,
    /// A/B switch: while the file named by `overlay_promotion_off_path()`
    /// exists promotion is off and any attached overlay is detached. Checked
    /// at most every `OVERLAY_SWITCH_POLL`.
    pub(crate) overlay_switch_checked_at: Option<std::time::Instant>,
    pub(crate) overlay_switched_off: bool,
    /// The overlay plane an attach was queued for, until a detach is queued.
    pub(crate) overlay_attached_plane: Option<u32>,
    pub(crate) overlay_multi_planned: smallvec::SmallVec<[u32; 4]>,
    pub(crate) overlay_multi_offers: OverlayOffers,
    pub(crate) live_lease_count: std::sync::Arc<std::sync::atomic::AtomicU64>,
    pub(super) identity_viewport_metadata_logged: bool,
    pub(super) last_debug_candidate: Option<(u32, u64, u64, u64)>,
    pub(crate) allocation_stability: DirectAllocationStability,
}

pub(super) fn direct_candidate_key(
    candidate: &DirectScanoutSceneCandidate,
    output_id: OutputId,
    output_epoch: OutputEpochId,
    cursor: Option<&AtomicCursorVisualState>,
) -> Option<DirectScanoutCandidateKey> {
    DirectScanoutCandidateKey::from_candidate(
        candidate,
        output_id,
        output_epoch.get(),
        direct_cursor_content_key(cursor, true),
        0,
    )
}

/// How often the A/B switch file is looked for.
pub(crate) const OVERLAY_SWITCH_POLL: std::time::Duration = std::time::Duration::from_millis(200);

/// `$XDG_RUNTIME_DIR/typhon-overlay-promotion-off`: create it to turn overlay
/// promotion off at runtime, remove it to turn it back on.
pub(crate) fn overlay_promotion_off_path() -> Option<std::path::PathBuf> {
    std::env::var_os("XDG_RUNTIME_DIR")
        .map(|dir| std::path::PathBuf::from(dir).join("typhon-overlay-promotion-off"))
}

/// Consecutive identical offers before a window is promoted to an overlay.
pub(crate) const OVERLAY_STABLE_OFFERS: u32 = 4;

/// The scene planner examines at most eight candidates per frame.
pub(crate) type OverlayOffer = ((u32, u32, u32, u32, u32), u32);
pub(crate) type OverlayOffers = smallvec::SmallVec<[OverlayOffer; 8]>;

pub(crate) fn next_overlay_offer_count(previous: &[OverlayOffer], offer: (u32,u32,u32,u32,u32)) -> u32 {
    previous.iter().find(|(last, _)| *last == offer)
        .map_or(1, |(_, count)| count.saturating_add(1))
}


/// Absent means enabled; explicit values other than 1 disable the feature.
pub(crate) fn overlay_flag_enabled(value: Option<&std::ffi::OsStr>) -> bool {
    value.is_none_or(|value| value == "1")
}

pub(crate) fn multi_overlay_enabled() -> bool {
    static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ENABLED.get_or_init(|| overlay_flag_enabled(std::env::var_os("TYPHON_MULTI_OVERLAY").as_deref()))
}


pub(super) fn direct_scanout_debug(message: impl std::fmt::Display) {
    // Called on every direct-scanout evaluation; read the environment once.
    static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    if *ENABLED
        .get_or_init(|| std::env::var("TYPHON_DIRECT_SCANOUT_DEBUG").ok().as_deref() == Some("1"))
    {
        eprintln!("direct scanout: {message}");
    }
}

impl DirectPrimaryOwnership {
    fn presented_identity_mismatch(
        &self,
        expected: ExpectedPresentedDirectPrimary,
    ) -> Option<DirectRetirementMismatch> {
        let presented = self
            .presented
            .as_ref()
            .expect("presented ownership checked");
        (presented.transaction_id != expected.transaction_id)
            .then_some(DirectRetirementMismatch::TransactionId)
            .or_else(|| {
                (presented.token != expected.token)
                    .then_some(DirectRetirementMismatch::PageflipToken)
            })
            .or_else(|| {
                (presented.lease.key() != expected.candidate_key)
                    .then_some(DirectRetirementMismatch::CandidateKey)
            })
            .or_else(|| {
                (presented.lease.surface_id() != expected.surface_id)
                    .then_some(DirectRetirementMismatch::SurfaceId)
            })
            .or_else(|| {
                (presented.lease.framebuffer_id() != expected.framebuffer_id)
                    .then_some(DirectRetirementMismatch::FramebufferId)
            })
    }

    fn retirement_mismatch(
        &self,
        expected: ExpectedPresentedDirectPrimary,
        worker_owns_current: bool,
    ) -> Option<DirectRetirementMismatch> {
        if self.presented.is_none() {
            return Some(DirectRetirementMismatch::MissingOwnership);
        }
        if self.submitted.is_some() {
            return Some(DirectRetirementMismatch::SubmittedOwnership);
        }
        if worker_owns_current {
            return Some(DirectRetirementMismatch::WorkerOwnership);
        }
        if !self.suspended.is_empty() {
            return Some(DirectRetirementMismatch::SuspendedOwnership);
        }
        self.presented_identity_mismatch(expected)
    }

    pub(crate) fn validate_presented_direct(
        &self,
        expected: ExpectedPresentedDirectPrimary,
        worker_owns_current: bool,
    ) -> Result<(), DirectRetirementMismatch> {
        self.retirement_mismatch(expected, worker_owns_current)
            .map_or(Ok(()), Err)
    }

    pub(crate) fn validate_presented_identity(
        &self,
        expected: ExpectedPresentedDirectPrimary,
    ) -> Result<(), DirectRetirementMismatch> {
        if self.presented.is_none() {
            return Err(DirectRetirementMismatch::MissingOwnership);
        }
        self.presented_identity_mismatch(expected)
            .map_or(Ok(()), Err)
    }

    pub(crate) fn retire_presented_direct(
        &mut self,
        expected: ExpectedPresentedDirectPrimary,
        worker_owns_current: bool,
    ) -> PresentedDirectRetirement {
        let reason = self.retirement_mismatch(expected, worker_owns_current);
        if matches!(reason, Some(DirectRetirementMismatch::MissingOwnership)) {
            return PresentedDirectRetirement::Missing { expected };
        }
        if let Some(reason) = reason {
            return PresentedDirectRetirement::Mismatch {
                expected,
                retained: Box::new(self.presented.take().expect("presented ownership checked")),
                reason,
            };
        }
        PresentedDirectRetirement::Retired {
            lease: Box::new(
                self.presented
                    .take()
                    .expect("presented ownership checked")
                    .lease,
            ),
        }
    }

    pub(crate) fn request_direct_release(
        &mut self,
        proof: DirectReleaseProof,
        worker_owns_current: bool,
    ) -> DirectReleaseOutcome {
        match proof {
            DirectReleaseProof::ComposedPageflip => {
                if self.submitted.is_some() {
                    return DirectReleaseOutcome::Violation {
                        reason: DirectReleaseViolation::Submitted,
                    };
                }
                if worker_owns_current {
                    return DirectReleaseOutcome::Violation {
                        reason: DirectReleaseViolation::Worker,
                    };
                }
                if !self.suspended.is_empty() {
                    return DirectReleaseOutcome::Violation {
                        reason: DirectReleaseViolation::Suspended,
                    };
                }
                DirectReleaseOutcome::Released {
                    presented: self.presented.take().map(Box::new),
                    suspended: Vec::new(),
                }
            }
            DirectReleaseProof::Unproven => {
                if self.submitted.is_some() {
                    DirectReleaseOutcome::Deferred {
                        reason: DirectReleaseDeferral::SubmittedOwnership,
                    }
                } else if worker_owns_current {
                    DirectReleaseOutcome::Deferred {
                        reason: DirectReleaseDeferral::WorkerOwnership,
                    }
                } else if self.presented.is_some() || !self.suspended.is_empty() {
                    DirectReleaseOutcome::Deferred {
                        reason: DirectReleaseDeferral::UnprovenTeardown,
                    }
                } else {
                    DirectReleaseOutcome::Released {
                        presented: None,
                        suspended: Vec::new(),
                    }
                }
            }
            DirectReleaseProof::SynchronousModeset
            | DirectReleaseProof::Restored
            | DirectReleaseProof::TargetDestroyed => {
                if self.submitted.is_some() {
                    return DirectReleaseOutcome::Deferred {
                        reason: DirectReleaseDeferral::SubmittedOwnership,
                    };
                }
                if worker_owns_current {
                    return DirectReleaseOutcome::Deferred {
                        reason: DirectReleaseDeferral::WorkerOwnership,
                    };
                }
                DirectReleaseOutcome::Released {
                    presented: self.presented.take().map(Box::new),
                    suspended: std::mem::take(&mut self.suspended),
                }
            }
        }
    }

    fn validate_submitted_pageflip(
        &self,
        transaction_id: OutputTransactionId,
        token: PageFlipToken,
    ) -> Result<&SubmittedDirectPrimary, DirectOwnershipError> {
        let Some(submitted) = self.submitted.as_ref() else {
            return Err(DirectOwnershipError {
                error: io::Error::other("direct pageflip has no submitted ownership"),
            });
        };
        if submitted.transaction_id != transaction_id {
            return Err(DirectOwnershipError {
                error: io::Error::other(
                    "direct pageflip transaction does not match submitted ownership",
                ),
            });
        }
        if submitted.token != token {
            return Err(DirectOwnershipError {
                error: io::Error::other("direct pageflip token does not match submitted ownership"),
            });
        }
        Ok(submitted)
    }

    pub(crate) fn submitted_pageflip_info(
        &self,
        transaction_id: OutputTransactionId,
        token: PageFlipToken,
    ) -> Result<DirectPageflipInfo, DirectOwnershipError> {
        Ok(self
            .validate_submitted_pageflip(transaction_id, token)?
            .pageflip_info())
    }

    pub(crate) fn accept_submitted(
        &mut self,
        submitted: SubmittedDirectPrimary,
    ) -> Result<(), Box<SubmittedDirectPrimaryError>> {
        if submitted.reservation.is_unbound() {
            return Err(Box::new(SubmittedDirectPrimaryError {
                error: io::Error::other("direct submitted ownership has an unbound reservation"),
                submitted,
            }));
        }
        if self.submitted.is_some() {
            return Err(Box::new(SubmittedDirectPrimaryError {
                error: io::Error::other("direct submitted ownership already exists"),
                submitted,
            }));
        }
        self.submitted = Some(submitted);
        Ok(())
    }

    pub(crate) fn complete_pageflip(
        &mut self,
        transaction_id: OutputTransactionId,
        token: PageFlipToken,
        presented_at: MonotonicTimestampNs,
    ) -> Result<(&PresentedDirectPrimary, Option<PresentedDirectPrimary>), DirectOwnershipError>
    {
        self.validate_submitted_pageflip(transaction_id, token)?;
        let mut submitted = self
            .submitted
            .take()
            .expect("submitted ownership was validated above");
        submitted.out_fence.take();
        let presented = PresentedDirectPrimary {
            transaction_id: submitted.transaction_id,
            token: submitted.token,
            lease: submitted.lease,
            presented_at,
            frame_id: submitted.frame_id,
            protocol_batch_id: submitted.protocol_batch_id,
            reservation: submitted.reservation,
            submit_started_at: submitted.submit_started_at,
            submit_returned_at: submitted.submit_returned_at,
        };
        let replaced = self.presented.replace(presented);
        Ok((
            self.presented
                .as_ref()
                .expect("presented ownership was just installed"),
            replaced,
        ))
    }

    pub(crate) fn prepare_pageflip(
        &self,
        transaction_id: OutputTransactionId,
        token: PageFlipToken,
        presented_at: MonotonicTimestampNs,
    ) -> Result<PreparedDirectPageflip, DirectOwnershipError> {
        let submitted = self.validate_submitted_pageflip(transaction_id, token)?;
        let surface_damage = submitted
            .lease
            .clone_surface_damage()
            .map_err(|error| DirectOwnershipError { error })?;
        Ok(PreparedDirectPageflip {
            transaction_id,
            token,
            presented_at,
            surface_damage,
        })
    }

    pub(crate) fn commit_prepared_pageflip(
        &mut self,
        prepared: PreparedDirectPageflip,
    ) -> (
        Option<PresentedDirectPrimary>,
        oblivion_one::compositor::SurfaceDamagePresentation,
    ) {
        let mut submitted = self
            .submitted
            .take()
            .expect("submitted ownership was validated during pageflip preparation");
        submitted.out_fence.take();
        let damage = submitted
            .lease
            .take_surface_damage()
            .expect("surface damage was validated during pageflip preparation");
        let presented = PresentedDirectPrimary {
            transaction_id: submitted.transaction_id,
            token: submitted.token,
            lease: submitted.lease,
            presented_at: prepared.presented_at,
            frame_id: submitted.frame_id,
            protocol_batch_id: submitted.protocol_batch_id,
            reservation: submitted.reservation,
            submit_started_at: submitted.submit_started_at,
            submit_returned_at: submitted.submit_returned_at,
        };
        let replaced = self.presented.replace(presented);
        debug_assert!(replaced.as_ref().is_none_or(|old| {
            old.transaction_id != prepared.transaction_id || old.token != prepared.token
        }));
        debug_assert_eq!(damage, prepared.surface_damage);
        (replaced, damage)
    }

    pub(crate) fn abandon_submitted_for_restore(
        &mut self,
        token: PageFlipToken,
    ) -> Result<(), DirectOwnershipError> {
        let Some(submitted) = self.submitted.as_ref() else {
            return Err(DirectOwnershipError {
                error: io::Error::other("direct restore has no submitted ownership"),
            });
        };
        if submitted.token != token {
            return Err(DirectOwnershipError {
                error: io::Error::other("direct restore token does not match submitted ownership"),
            });
        }
        let submitted = self
            .submitted
            .take()
            .expect("submitted ownership was validated above");
        drop(submitted.out_fence);
        self.suspended.push(submitted.lease);
        Ok(())
    }

    pub(crate) fn suspend_for_restore(&mut self) -> io::Result<()> {
        if let Some(token) = self.submitted.as_ref().map(|submitted| submitted.token) {
            self.abandon_submitted_for_restore(token)
                .map_err(|error| error.error)?;
        }
        if let Some(presented) = self.presented.take() {
            self.suspended.push(presented.lease);
        }
        Ok(())
    }

    pub(crate) fn disarm_drm_cleanup(&mut self) {
        if let Some(submitted) = self.submitted.as_ref() {
            submitted.lease.disarm_drm_cleanup();
        }
        if let Some(presented) = self.presented.as_ref() {
            presented.lease.disarm_drm_cleanup();
        }
        for lease in &self.suspended {
            lease.disarm_drm_cleanup();
        }
    }
}

impl SubmittedDirectPrimary {
    fn pageflip_info(&self) -> DirectPageflipInfo {
        DirectPageflipInfo {
            frame_id: self.frame_id,
            transaction_id: self.transaction_id,
            token: self.token,
            surface_id: self.lease.surface_id(),
            root_surface_id: self.lease.root_surface_id(),
            buffer_id: self.lease.buffer_id(),
            surface_scene_node_id: self.lease.surface_scene_node_id(),
            window_scene_node_id: self.lease.window_scene_node_id(),
            presented_window_rect: self.lease.presented_window_rect(),
            render_generation: self.lease.render_generation(),
            effect_identity_signature: self.lease.effect_identity_signature(),
            surface_presentation_generation: self.lease.surface_presentation_generation(),
            commit_sequence: self.lease.commit_sequence(),
            candidate_key: self.lease.key(),
            protocol_batch_id: self.protocol_batch_id,
            reservation: self.reservation,
            submit_started_at: self.submit_started_at,
            submit_returned_at: self.submit_returned_at,
        }
    }
}

impl PresentedDirectPrimary {
    fn pageflip_info(&self) -> DirectPageflipInfo {
        DirectPageflipInfo {
            frame_id: self.frame_id,
            transaction_id: self.transaction_id,
            token: self.token,
            surface_id: self.lease.surface_id(),
            root_surface_id: self.lease.root_surface_id(),
            buffer_id: self.lease.buffer_id(),
            surface_scene_node_id: self.lease.surface_scene_node_id(),
            window_scene_node_id: self.lease.window_scene_node_id(),
            presented_window_rect: self.lease.presented_window_rect(),
            render_generation: self.lease.render_generation(),
            effect_identity_signature: self.lease.effect_identity_signature(),
            surface_presentation_generation: self.lease.surface_presentation_generation(),
            commit_sequence: self.lease.commit_sequence(),
            candidate_key: self.lease.key(),
            protocol_batch_id: self.protocol_batch_id,
            reservation: self.reservation,
            submit_started_at: self.submit_started_at,
            submit_returned_at: self.submit_returned_at,
        }
    }
}

impl DirectScanoutControl {
    pub(crate) fn validate_composited_transition(
        &mut self,
        expected: ExpectedPresentedDirectPrimary,
        worker_owns_current: bool,
    ) -> Result<(), DirectReleaseViolation> {
        match self
            .ownership
            .validate_presented_direct(expected, worker_owns_current)
        {
            Ok(()) => Ok(()),
            Err(reason) => {
                self.counters.early_release_violations =
                    self.counters.early_release_violations.saturating_add(1);
                Err(DirectReleaseViolation::Retirement(reason))
            }
        }
    }

    pub(super) fn new(
        drm: std::os::fd::BorrowedFd<'_>,
        drm_session_generation: DrmSessionGeneration,
        output_epoch: OutputEpochId,
        output_id: OutputId,
    ) -> Self {
        Self {
            output_id,
            ownership: DirectPrimaryOwnership::default(),
            framebuffer_cache: DirectFramebufferCache::new(drm, drm_session_generation),
            pending_preparation: None,
            preparation_predictor: DirectPreparationPredictor::default(),
            inhibit_until_composited_present: true,
            composited_only: false,
            counters: DirectScanoutCounters::default(),
            drm_session_generation,
            output_epoch,
            validation_cache: DirectPlaneValidationCache::default(),
            overlay_client_probe: OverlayClientProbe::default(),
            overlay_ownership: OverlayPlaneOwnership::default(),
            overlay_learning: Default::default(),
            overlay_promotion_enabled: overlay_flag_enabled(std::env::var_os("TYPHON_OVERLAY_PROMOTION").as_deref()),
            split_primary_inhibited: false,
            overlay_refresh_inhibited: false,
            overlay_promotion_last: None,
            overlay_attached_plane: None,
            overlay_multi_planned: Default::default(),
            overlay_multi_offers: Default::default(),
            overlay_switch_checked_at: None,
            overlay_switched_off: false,
            live_lease_count: std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0)),
            identity_viewport_metadata_logged: false,
            last_debug_candidate: None,
            allocation_stability: DirectAllocationStability::default(),
        }
    }

    /// Whether the A/B switch file currently turns overlay promotion off.
    pub(crate) fn overlay_promotion_switched_off(&mut self) -> bool {
        if self.composited_only {
            return true;
        }
        let now = std::time::Instant::now();
        if self
            .overlay_switch_checked_at
            .is_none_or(|at| now.duration_since(at) >= OVERLAY_SWITCH_POLL)
        {
            self.overlay_switch_checked_at = Some(now);
            let off = overlay_promotion_off_path().is_some_and(|path| path.exists());
            if off != self.overlay_switched_off {
                direct_scanout_debug(format_args!(
                    "overlay promotion: switch {}",
                    if off { "OFF" } else { "ON" }
                ));
            }
            self.overlay_switched_off = off;
        }
        self.overlay_switched_off
    }

    /// Collect the confirmed and potentially queued planes, excluding the
    /// next attachment. A migration detaches old planes in the same ioctl.
    pub(crate) fn overlay_planes_may_need_retirement(&self) -> bool {
        self.overlay_attached_plane.is_some() || !self.overlay_multi_planned.is_empty()
            || self.overlay_ownership.presented_plane_ids().next().is_some()
    }

    pub(crate) fn overlay_planes_to_detach(&self, keep: Option<u32>) -> smallvec::SmallVec<[u32; 4]> {
        self.overlay_planes_to_detach_except(keep.as_slice())
    }

    pub(crate) fn overlay_planes_to_detach_except(&self, keep: &[u32]) -> smallvec::SmallVec<[u32; 4]> {
        let mut planes = smallvec::SmallVec::new();
        for id in self.overlay_attached_plane.into_iter()
            .chain(self.overlay_multi_planned.iter().copied())
            .chain(self.overlay_ownership.presented_plane_ids())
        {
            if !keep.contains(&id) && !planes.contains(&id) {
                planes.push(id);
            }
        }
        planes
    }

    /// The detach to carry with the next commit when an overlay may still be
    /// attached; `Unchanged` otherwise. Leaves the settling count alone, since
    /// a window that is still settling keeps counting.
    pub(crate) fn take_overlay_detach(
        &mut self,
        reason: &str,
    ) -> crate::native_output::kms_worker::KmsOverlayUpdate {
        use crate::native_output::kms_worker::KmsOverlayUpdate;
        // A queued detach is not physical evidence. Include every plane
        // still confirmed on screen so rejected detaches are retried.
        let planes = self.overlay_planes_to_detach(None);
        self.overlay_attached_plane = None;
        self.overlay_multi_planned.clear();
        match planes.as_slice() {
            [] => KmsOverlayUpdate::Unchanged,
            &[plane_id] => {
                direct_scanout_debug(format_args!("overlay promotion: detach plane={plane_id} ({reason})"));
                KmsOverlayUpdate::Detach { plane_id }
            }
            _ => KmsOverlayUpdate::from_detach_planes(planes.into_iter().inspect(|plane_id| {
                direct_scanout_debug(format_args!("overlay promotion: detach plane={plane_id} ({reason})"));
            })).expect("unique nonzero overlay planes"),
        }
    }

    /// Record that the scene offered `offer` (surface and promoted rectangle)
    /// for overlay promotion and report whether the window has now held still
    /// for `OVERLAY_STABLE_OFFERS` consecutive offers.
    ///
    /// The overlay intent is frozen before rendering. Consecutive offers
    /// additionally avoid promoting actively moving windows.
    pub(crate) fn overlay_offer_is_stable(&mut self, offer: (u32, u32, u32, u32, u32)) -> bool {
        let seen = match self.overlay_promotion_last {
            Some((previous, count)) if previous == offer => count.saturating_add(1),
            _ => 1,
        };
        self.overlay_promotion_last = Some((offer, seen));
        seen >= OVERLAY_STABLE_OFFERS
    }

    pub(crate) fn pending_token(&self) -> Option<PageFlipToken> {
        self.ownership.submitted.as_ref().map(|frame| frame.token)
    }

    pub(crate) fn page_flip_pending(&self) -> bool {
        self.ownership.submitted.is_some()
    }

    pub(crate) fn record_direct_validation_success(&mut self, key: DirectPlaneValidationKey) {
        self.validation_cache.record_success(key);
    }

    pub(crate) fn invalidate_direct_validation(&mut self, key: DirectPlaneValidationKey) {
        self.validation_cache.invalidate(key);
    }

    pub(crate) fn invalidate_direct_validation_cache(&mut self) {
        self.validation_cache.invalidate_all();
        self.pending_preparation = None;
        self.preparation_predictor = DirectPreparationPredictor::default();
        self.overlay_client_probe.invalidate();
        self.overlay_learning.clear();
    }

    pub(crate) fn active_surface(&self) -> Option<u32> {
        self.ownership
            .submitted
            .as_ref()
            .map(|frame| frame.lease.surface_id())
            .or_else(|| {
                self.ownership
                    .presented
                    .as_ref()
                    .map(|frame| frame.lease.surface_id())
            })
    }

    pub(crate) fn disarm_drm_cleanup(&mut self) {
        self.pending_preparation = None;
        self.preparation_predictor = DirectPreparationPredictor::default();
        self.framebuffer_cache.clear_disarmed();
        self.overlay_learning.clear();
        self.ownership.disarm_drm_cleanup();
        self.overlay_ownership.disarm_drm_cleanup();
    }

    pub(crate) fn complete_composited_transition(
        &mut self,
        expected: ExpectedPresentedDirectPrimary,
        worker_owns_current: bool,
    ) -> CompositedTransitionResult {
        match self
            .ownership
            .retire_presented_direct(expected, worker_owns_current)
        {
            PresentedDirectRetirement::Retired { lease } => {
                self.counters.exits = self.counters.exits.saturating_add(1);
                self.inhibit_until_composited_present = false;
                CompositedTransitionResult::Completed {
                    released: Some(lease),
                }
            }
            PresentedDirectRetirement::Mismatch {
                retained, reason, ..
            } => {
                self.ownership.presented = Some(*retained);
                self.counters.early_release_violations =
                    self.counters.early_release_violations.saturating_add(1);
                CompositedTransitionResult::Fatal {
                    reason: DirectReleaseViolation::Retirement(reason),
                }
            }
            PresentedDirectRetirement::Missing { .. } => {
                self.counters.early_release_violations =
                    self.counters.early_release_violations.saturating_add(1);
                CompositedTransitionResult::Fatal {
                    reason: DirectReleaseViolation::Retirement(
                        DirectRetirementMismatch::MissingOwnership,
                    ),
                }
            }
        }
    }

    pub(crate) fn request_direct_release(
        &mut self,
        proof: DirectReleaseProof,
        worker_owns_current: bool,
    ) -> DirectReleaseOutcome {
        let outcome = self
            .ownership
            .request_direct_release(proof, worker_owns_current);
        match outcome {
            DirectReleaseOutcome::Deferred { reason } => {
                self.counters.early_release_prevented =
                    self.counters.early_release_prevented.saturating_add(1);
                DirectReleaseOutcome::Deferred { reason }
            }
            DirectReleaseOutcome::Violation { reason } => {
                self.counters.early_release_violations =
                    self.counters.early_release_violations.saturating_add(1);
                DirectReleaseOutcome::Violation { reason }
            }
            DirectReleaseOutcome::Released {
                presented,
                suspended,
            } => DirectReleaseOutcome::Released {
                presented,
                suspended,
            },
        }
    }

    pub(super) fn complete_suspended(&mut self) -> DirectReleaseOutcome {
        self.overlay_ownership.release_suspended();
        self.request_direct_release(DirectReleaseProof::Restored, false)
    }

    pub(super) fn suspend(&mut self) -> io::Result<()> {
        self.overlay_ownership.suspend_for_restore();
        self.overlay_attached_plane = None;
        self.overlay_multi_planned.clear();
        self.overlay_promotion_last = None;
        self.overlay_multi_offers.clear();
        self.ownership.suspend_for_restore()?;
        self.inhibit_until_composited_present = true;
        Ok(())
    }
}

#[cfg(test)]
#[path = "atomic_direct_tests.rs"]
mod tests;
