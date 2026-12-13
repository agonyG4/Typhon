//! A one-shot admission reservation for a future independent cursor job.
//! The reactor must first own the logical transaction, arbiter token and
//! framebuffer pin. No DRM submission is performed by this module.
use super::cursor_motion::{LateCursorMotion, claim_early_preview};
use super::queue::WorkerShared;
use super::{KmsCommitAdmissionPermit, KmsCommitJob, KmsValidationBase, KmsWorkerAdmissionError};
use crate::native_output::runtime::AtomicCommitKind;
use std::sync::{Arc, Mutex, TryLockError};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum DeferredCursorError {
    InvalidBaseline,
    Admission(KmsWorkerAdmissionError),
}

#[derive(Debug)]
struct Reservation {
    job: KmsCommitJob,
    permit: Option<KmsCommitAdmissionPermit>,
}

/// A shared, bounded slot. The reactor can recover unused ownership; the
/// acquisition thread never waits on the lock to try to claim a reservation.
#[derive(Debug)]
pub(crate) struct DeferredCursorAdmission {
    reservation: Mutex<Option<Reservation>>,
    shared: Arc<WorkerShared>,
}

/// This is a prepared transfer, not a submitted transaction. The next
/// admission stage must recheck the lifecycle and timing before ioctl.
#[derive(Debug)]
pub(super) struct ActivatedCursorAdmission {
    pub(super) job: KmsCommitJob,
    pub(super) permit: KmsCommitAdmissionPermit,
    pub(super) proof: LateCursorMotion,
}

/// A speculative job needs enough time for a complete ioctl, not merely
/// a timestamp preceding its deadline. Honor the physical not-before bound.
pub(crate) fn deferred_cursor_has_headroom(
    timing: crate::native_output::presentation::kms_timing::KmsPresentationTiming,
    now_ns: u64,
) -> bool {
    timing.fixed_submit_window().is_some_and(|window| {
        now_ns
            .max(window.earliest_submit_ns())
            .checked_add(window.dispatch_budget_ns())
            .is_some_and(|completion| completion <= window.commit_complete_deadline_ns())
    })
}

/// Final-gate qualification uses only remaining service, never the work
/// already spent on dequeue, wake and pre-submit. Admission above still
/// reserves the entire dispatch cost. No speculative early ioctl.
pub(super) fn final_cursor_latch_fits(
    timing: crate::native_output::presentation::kms_timing::KmsPresentationTiming,
    now_ns: u64,
    remaining_ns: u64,
) -> bool {
    timing.fixed_submit_window().is_some_and(|window| {
        now_ns >= window.earliest_submit_ns()
            && now_ns.checked_add(remaining_ns)
                .is_some_and(|completion| completion <= window.commit_complete_deadline_ns())
    })
}

/// A combined hardware motion update does not acquire another physical
/// refresh. On a known, elapsed ReactiveDouble opportunity, permit it to
/// ride the mandatory primary ioctl if the immediately following refresh
/// still has sufficient service margin. Never change the primary target,
/// wait policy, or accounting, and never extend a binding claim.
pub(super) fn combined_cursor_latch_deadline(
    timing: crate::native_output::presentation::kms_timing::KmsPresentationTiming,
    target: Option<oblivion_one::native::presentation_deadline::PresentationTarget>,
    now_ns: u64,
    allow_reactive_rollover: bool,
) -> Option<u64> {
    use oblivion_one::native::presentation_deadline::PresentationTargetReason;
    let window = timing.fixed_submit_window()?;
    if now_ns < window.earliest_submit_ns() {
        return None;
    }
    let original = window.commit_complete_deadline_ns();
    if now_ns <= original {
        return Some(original);
    }
    let target = target?;
    if !allow_reactive_rollover
        || target.reason != PresentationTargetReason::ReactiveDouble
        || target.estimated
        || target.is_binding()
        || target.presentation_time.get() != window.target_presentation_ns()
        || target.physical_claim().presentation_time != target.presentation_time
        || now_ns <= target.presentation_time.get()
    {
        return None;
    }
    // At most one refresh. Beyond this, the frozen clock evidence is too
    // old for optional work. A partially elapsed original window is not
    // rolled over: the primary may still hit that physical refresh.
    let interval = u64::try_from(target.refresh_interval.as_nanos()).ok()?;
    let next = target.presentation_time.get().checked_add(interval)?;
    let deadline = next.checked_sub(window.apply_guard_ns())?;
    (interval != 0 && now_ns <= deadline).then_some(deadline)
}

/// The deadline is frozen before the optional mailbox claim. Rechecking
/// after that claim must not roll forward again and hide time spent on it.
pub(super) fn combined_cursor_latch_fits(
    deadline: Option<u64>,
    now_ns: u64,
    remaining_ns: u64,
) -> bool {
    deadline.is_some_and(|deadline| now_ns.checked_add(remaining_ns)
        .is_some_and(|completion| completion <= deadline))
}

impl DeferredCursorAdmission {
    pub(super) fn reserve(
        shared: &Arc<WorkerShared>,
        job: KmsCommitJob,
    ) -> Result<Self, (KmsCommitJob, DeferredCursorError)> {
        let valid = matches!(job.kind, AtomicCommitKind::PlaneDelta { .. })
            && matches!(job.validation_base, KmsValidationBase::Presented { .. })
            && job.owners.late_motion().is_none()
            && job.fixed_target().is_some()
            && job.presentation_timing.fixed_submit_window().is_some()
            && job
                .owners
                .cursor()
                .is_some_and(|owner| job.validate_against(&owner.transaction).is_ok());
        if !valid {
            return Err((job, DeferredCursorError::InvalidBaseline));
        }
        let permit = match shared.try_reserve_idle_cursor() {
            Ok(permit) => permit,
            Err(error) => return Err((job, DeferredCursorError::Admission(error))),
        };
        Ok(Self {
            reservation: Mutex::new(Some(Reservation {
                job,
                permit: Some(permit),
            })),
            shared: shared.clone(),
        })
    }

    pub(crate) fn from_reserved(permit: KmsCommitAdmissionPermit, job: KmsCommitJob) -> Self {
        let shared = permit.shared.clone();
        Self {
            reservation: Mutex::new(Some(Reservation {
                job,
                permit: Some(permit),
            })),
            shared,
        }
    }

    /// Publish the baseline job only when an exact prospective motion exists.
    /// The worker must claim the still-live authorization at the ioctl gate.
    pub(crate) fn enqueue_if_preview(&self, now_ns: u64) -> bool {
        let mut slot = match self.reservation.try_lock() {
            Ok(slot) => slot,
            Err(TryLockError::Poisoned(p)) => p.into_inner(),
            Err(TryLockError::WouldBlock) => return false,
        };
        let Some(reservation) = slot.as_ref() else {
            return false;
        };
        if reservation.permit.is_none()
            || !deferred_cursor_has_headroom(reservation.job.presentation_timing, now_ns)
            || self.shared.cursor_preview_window.available().is_none()
            || self
                .shared
                .cursor_preview
                .authorized_sample()
                .is_none_or(|(sample, _)| {
                    LateCursorMotion::for_job(&reservation.job, sample).is_none()
                })
        {
            return false;
        }
        let Reservation { mut job, permit } = slot.take().unwrap();
        let mut permit = permit.unwrap();
        job.owners.mark_deferred_cursor();
        match permit.try_enqueue_deferred(job) {
            Ok(()) => true,
            Err(job) => {
                *slot = Some(Reservation {
                    job,
                    permit: Some(permit),
                });
                false
            }
        }
    }

    /// No publication, expired deadline, invalid geometry or lock contention
    /// leave the reservation available for exact cancellation by the reactor.
    pub(super) fn try_activate(&self, now_ns: u64) -> Option<ActivatedCursorAdmission> {
        let mut slot = match self.reservation.try_lock() {
            Ok(slot) => slot,
            Err(TryLockError::Poisoned(poisoned)) => poisoned.into_inner(),
            Err(TryLockError::WouldBlock) => return None,
        };
        let reservation = slot.as_ref()?;
        if reservation
            .job
            .presentation_timing
            .fixed_commit_complete_deadline_ns()?
            < now_ns
        {
            return None;
        }
        let proof = claim_early_preview(
            &self.shared.cursor_preview_window,
            &self.shared.cursor_preview,
            &reservation.job,
        )?;
        let Reservation { job, permit } = slot.take()?;
        Some(ActivatedCursorAdmission {
            job,
            permit: permit.expect("test activation has reservation"),
            proof,
        })
    }

    /// Drop the transport reservation but return the exact unsubmitted job.
    /// Only the reactor can settle its transaction and arbiter ownership.
    pub(crate) fn cancel(&self) -> Option<KmsCommitJob> {
        let mut slot = self.reservation.lock().unwrap_or_else(|p| p.into_inner());
        let Reservation { job, permit } = slot.take()?;
        drop(slot);
        drop(permit);
        Some(job)
    }
}

#[cfg(test)]
mod tests {
    use super::super::cursor_motion::{CursorPreviewWindow, tests::qualified_job};
    use super::super::queue::create_eventfd;
    use super::*;

    fn shared() -> Arc<WorkerShared> {
        Arc::new(WorkerShared::new(create_eventfd().unwrap()))
    }

    #[test]
    fn reactive_combined_latch_preserves_the_next_physical_window() {
        use oblivion_one::native::presentation_deadline::{MonotonicTimestampNs, PresentationTargetReason};
        use crate::native_output::presentation::kms_timing::{KmsPresentationTiming, KmsSubmitWindow};
        use std::time::Duration;
        let (job, _) = qualified_job();
        let mut target = job.fixed_target().unwrap();
        target.presentation_time = MonotonicTimestampNs::new(12_000_000);
        target.physical_claim.presentation_time = target.presentation_time;
        target.refresh_interval = Duration::from_nanos(6_000_000);
        target.estimated = false;
        let timing = KmsPresentationTiming::Fixed(KmsSubmitWindow::try_new(12_000_000, 0, 300_000, 500_000).unwrap());
        let select = |now, enabled| combined_cursor_latch_deadline(timing, Some(target), now, enabled);
        assert_eq!(select(11_000_000, false), Some(11_500_000));
        assert_eq!(select(11_600_000, true), None, "do not cross the still-reachable original refresh");
        assert_eq!(select(12_000_000, true), None);
        assert_eq!(select(12_000_001, false), None);
        let deadline = select(12_100_000, true);
        assert_eq!(deadline, Some(17_500_000));
        assert!(combined_cursor_latch_fits(deadline, 17_200_000, 300_000));
        assert!(!combined_cursor_latch_fits(deadline, 17_200_001, 300_000));
        assert!(!combined_cursor_latch_fits(deadline, 18_100_000, 1));
        assert_eq!(select(18_100_000, true), None);
        let mut binding = target;
        binding.reason = PresentationTargetReason::PredictedPressure;
        assert_eq!(combined_cursor_latch_deadline(timing, Some(binding), 12_100_000, true), None);
        let mut estimated = target;
        estimated.estimated = true;
        assert_eq!(combined_cursor_latch_deadline(timing, Some(estimated), 12_100_000, true), None);
        assert!(!combined_cursor_latch_fits(deadline, 12_100_000, u64::MAX));
    }

    #[test]
    fn deferred_cursor_cancel_returns_exact_job_and_slot() {
        let shared = shared();
        let (job, _) = qualified_job();
        let identity = job.identity();
        let ticket = DeferredCursorAdmission::reserve(&shared, job).unwrap();
        assert_eq!(
            shared.try_reserve().unwrap_err(),
            KmsWorkerAdmissionError::QueueFull
        );
        assert!(ticket.try_activate(0).is_none());
        assert_eq!(ticket.cancel().unwrap().identity(), identity);
        assert!(ticket.cancel().is_none());
        assert!(shared.try_reserve().is_ok());
    }

    #[test]
    fn deferred_cursor_requires_fresh_preview_and_preserves_ownership() {
        let shared = shared();
        let (job, latest) = qualified_job();
        let identity = job.identity();
        let ticket = DeferredCursorAdmission::reserve(&shared, job).unwrap();
        shared.cursor_preview.publish(Some(latest));
        assert!(ticket.try_activate(0).is_none());
        let _window = CursorPreviewWindow::open(&shared.cursor_preview_window);
        assert!(ticket.try_activate(1).is_none()); // deadline in fixture is zero
        let activation = ticket.try_activate(0).unwrap();
        assert_eq!(activation.job.identity(), identity);
        assert_eq!(activation.proof.latest, latest);
        assert!(activation.proof.early);
        assert!(ticket.try_activate(0).is_none());
        assert!(ticket.cancel().is_none());
        assert_eq!(
            shared.try_reserve().unwrap_err(),
            KmsWorkerAdmissionError::QueueFull
        );
        drop(activation);
        assert!(shared.try_reserve().is_ok());
    }

    #[test]
    fn deferred_cursor_activation_and_cancellation_have_one_owner() {
        let shared = shared();
        let (job, latest) = qualified_job();
        let identity = job.identity();
        let ticket = DeferredCursorAdmission::reserve(&shared, job).unwrap();
        shared.cursor_preview.publish(Some(latest));
        let _window = CursorPreviewWindow::open(&shared.cursor_preview_window);
        std::thread::scope(|scope| {
            let activate = scope.spawn(|| ticket.try_activate(0));
            let cancel = scope.spawn(|| ticket.cancel());
            let a = activate.join().unwrap();
            let c = cancel.join().unwrap();
            assert_ne!(a.is_some(), c.is_some());
            if let Some(a) = a {
                assert_eq!(a.job.identity(), identity);
            }
            if let Some(c) = c {
                assert_eq!(c.identity(), identity);
            }
        });
        assert!(shared.try_reserve().is_ok());
    }

    #[test]
    fn deferred_cursor_enqueue_uses_existing_ownership_and_requires_live_window() {
        let shared = shared();
        let (job, latest) = qualified_job();
        let identity = job.identity();
        let ticket = DeferredCursorAdmission::reserve(&shared, job).unwrap();
        shared.cursor_preview.publish(Some(latest));
        assert!(!ticket.enqueue_if_preview(0));
        let window = CursorPreviewWindow::open(&shared.cursor_preview_window);
        assert!(!ticket.enqueue_if_preview(1));
        assert!(ticket.enqueue_if_preview(0));
        assert!(!ticket.enqueue_if_preview(0));
        assert!(ticket.cancel().is_none());
        let state = shared.state.lock().unwrap();
        let queued = state.queued.as_ref().unwrap();
        assert_eq!(queued.identity(), identity);
        assert!(queued.owners.deferred_cursor());
        assert!(queued.owners.late_motion().is_none());
        drop(state);
        drop(window);
    }

    #[test]
    fn deferred_cursor_admission_contention_keeps_exact_reservation() {
        let shared = shared();
        let (job, latest) = qualified_job();
        let identity = job.identity();
        let ticket = DeferredCursorAdmission::reserve(&shared, job).unwrap();
        shared.cursor_preview.publish(Some(latest));
        let _window = CursorPreviewWindow::open(&shared.cursor_preview_window);
        // Calling with the same thread holding state would deadlock if the
        // input fast path regressed to the blocking enqueue API.
        let state = shared.state.lock().unwrap();
        assert!(!ticket.enqueue_if_preview(0));
        assert_eq!(state.reserved_count(), 1);
        assert!(state.queued.is_none());
        drop(state);
        assert_eq!(ticket.cancel().unwrap().identity(), identity);
        assert!(shared.try_reserve().is_ok());
    }

    #[test]
    fn deferred_cursor_headroom_accounts_for_dispatch_and_not_before() {
        use crate::native_output::presentation::kms_timing::{
            KmsPresentationTiming, KmsSubmitWindow,
        };
        let timing =
            KmsPresentationTiming::Fixed(KmsSubmitWindow::late_latch(10_000, 6_000, 1_000, 500));
        assert!(deferred_cursor_has_headroom(timing, 1_000));
        assert!(deferred_cursor_has_headroom(timing, 8_500));
        assert!(!deferred_cursor_has_headroom(timing, 8_501));
        assert!(!deferred_cursor_has_headroom(timing, u64::MAX));
        assert!(!final_cursor_latch_fits(timing, 5_999, 100));
        assert!(final_cursor_latch_fits(timing, 9_300, 200));
        assert!(!final_cursor_latch_fits(timing, 9_301, 200));
        assert!(!final_cursor_latch_fits(timing, 9_300, u64::MAX));
        assert!(!final_cursor_latch_fits(timing, u64::MAX, 100));
        let impossible =
            KmsPresentationTiming::Fixed(KmsSubmitWindow::late_latch(10_000, 9_000, 1_000, 500));
        assert!(!deferred_cursor_has_headroom(impossible, 0));
        assert!(!deferred_cursor_has_headroom(
            KmsPresentationTiming::Variable {
                earliest_submit_ns: 0
            },
            0
        ));
    }

    #[test]
    fn deferred_cursor_reservation_refuses_busy_lane() {
        let shared = shared();
        let permit = shared.try_reserve().unwrap();
        let (job, _) = qualified_job();
        let identity = job.identity();
        let (returned, reason) = DeferredCursorAdmission::reserve(&shared, job).unwrap_err();
        assert_eq!(returned.identity(), identity);
        assert_eq!(
            reason,
            DeferredCursorError::Admission(KmsWorkerAdmissionError::QueueFull)
        );
        drop(permit);
    }
}
