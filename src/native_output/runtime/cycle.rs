use super::*;
use super::plan_memo::{PlanReuseMode, plan_reuse_mode};
use crate::native_output::screen_capture::{CaptureDimensions, deliver_screen_capture_payload};

const MAX_SCREEN_CAPTURES_FAILED_PER_TURN: usize = 16;
// Bounded fairness: an explicit capture cannot starve behind an animated
// scene. Grant at most one aged request before the next primary decision.
const CAPTURE_FAIRNESS_NS: u64 = 100_000_000;

fn capture_fairness_due(wait_since_ns: Option<u64>, now_ns: u64, worker_busy: bool) -> bool {
    !worker_busy && wait_since_ns.is_some_and(|since| now_ns.saturating_sub(since) >= CAPTURE_FAIRNESS_NS)
}

#[cfg(test)]
#[test]
fn aged_capture_only_preempts_when_worker_can_accept_it() {
    assert!(!capture_fairness_due(None, u64::MAX, false));
    assert!(!capture_fairness_due(Some(10), 100_000_009, false));
    assert!(capture_fairness_due(Some(10), 100_000_010, false));
    assert!(!capture_fairness_due(Some(10), 100_000_010, true));
}

pub(super) const fn screen_capture_delivery_is_allowed(
    shutdown_running: bool,
    session_permits_output: bool,
) -> bool {
    shutdown_running && session_permits_output
}

pub(super) const fn screen_capture_waits_for_render_worker(
    render_worker_active: bool,
    render_worker_busy: bool,
) -> bool {
    render_worker_active && render_worker_busy
}

pub(super) const fn screen_capture_backlog_needs_immediate_continuation(
    capture_pending: bool,
    render_worker_active: bool,
    render_worker_busy: bool,
) -> bool {
    capture_pending
        && !screen_capture_waits_for_render_worker(render_worker_active, render_worker_busy)
}

pub(super) const fn process_launch_backlog_needs_immediate_continuation(
    process_launch_backlog_pending: bool,
    shutdown_running: bool,
) -> bool {
    process_launch_backlog_pending && shutdown_running
}

#[path = "cycle_direct.rs"]
mod cycle_direct;
#[path = "cycle/fallback.rs"]
pub(super) mod direct_fallback;
#[path = "cycle/pageflip.rs"]
mod pageflip;
pub(crate) use pageflip::recover_or_arm_suspended_output_ownership;
pub(super) use pageflip::terminalize_suspended_frame_for_variable_retry;
pub(super) use pageflip::terminalize_unsubmitted_frame_for_reconfiguration;
#[cfg(test)]
pub(crate) use pageflip::validate_reconfiguration_frame_ownership_for_swapchain;
#[cfg(test)]
pub(crate) use pageflip::validate_reconfiguration_frame_ownership_for_swapchain_with_arbiter;
pub(crate) use pageflip::validate_reconfiguration_frame_ownership_with_arbiter;
pub(crate) use pageflip::{
    ExplicitWorkerReplanRequest, preflight_explicit_worker_replan, restore_explicit_worker_replan,
};
pub(super) use pageflip::{abandon_overtaken_ready, observe_pending_render_fence, retire_ready_for_presentation_retry, retire_split_primary_for_retry};
/// An explicitly selected terminal diagnostic, never a backend fallback.
/// Consume the startup seat and its DRM device; all descriptor aliases
/// are dropped before returning, and no worker or scanout pool is started.
fn qualify_modern_startup_master(
    server:&OwnCompositorServer,prepared_seat:Option<NativeSeatSession>,
)->NativeResult<()>{
    use oblivion_one::native::kms::color_pipeline::PlaneColorPipelines;
    let seat=match prepared_seat{
        Some(seat)=>{seat.dispatch()?;Some(seat)},
        None=>open_native_seat_session(&NativeSessionProbe::detect()),
    }.ok_or_else(||io::Error::other("modern master qualification requires an active seat"))?;
    if !seat.active.get() || seat.disable_pending.get(){
        return Err(io::Error::other("modern master qualification requires stable seat activation").into());
    }
    let bootstrap=NativeOutputBootstrap::discover();
    let path=bootstrap.kms_device.as_deref().ok_or_else(||io::Error::other("no KMS device for qualification"))?;
    // Never fall back to opening or taking an unrelated DRM master.
    let kms=NativeDrmDevice::open_kind(NativeDrmBackendKind::Libseat,path,Some(&seat))?;
    let target=select_kms_target_with_capabilities(kms.file(),NativeModePreference::from_env_override().unwrap_or(NativeModePreference::Auto))?.target;
    let output=server.native_output_id().ok_or_else(||io::Error::other("missing diagnostic output"))?;
    let connector=ConnectorId::new(target.connector_id).ok_or_else(||io::Error::other("invalid connector"))?;
    let crtc=CrtcId::new(target.crtc_id).ok_or_else(||io::Error::other("invalid CRTC"))?;
    seat.dispatch()?;
    if !seat.active.get()||seat.disable_pending.get(){
        return Err(io::Error::other("seat lost activation before qualification").into());
    }
    // Dup is intentional ONLY on this disposable startup description:
    // the seat lease outlives the diagnostic, and is closed below.
    let fd:std::os::fd::OwnedFd=kms.file().try_clone()?.into();
    let result=PlaneColorPipelines::qualify_on_disposable_startup_fd(fd,connector,crtc,u32::from_le_bytes(*b"XR24"),output);
    drop(kms);
    drop(seat);
    result?;
    println!("native modern color: startup master identity TEST_ONLY accepted; diagnostic complete, no real display commit");
    Ok(())
}

pub fn run(
    server: OwnCompositorServer,
    app: Vec<String>,
    app_gpu_preference: CompositorAppGpuPreference,
    prepared_seat: Option<NativeSeatSession>,
    activation_job: Option<crate::ActivationEnvironmentJob>,
) -> NativeResult<()> {
    if std::env::var_os("TYPHON_KMS_COLOR_PIPELINE").as_deref()==Some(std::ffi::OsStr::new("qualify-master")){
        if server.greeter_mode(){return Err(io::Error::other("master qualification is not a greeter mode").into());}
        return qualify_modern_startup_master(&server,prepared_seat);
    }
    let mut runtime = NativeRuntime::bootstrap(NativeRuntimeConfig {
        server,
        app,
        app_gpu_preference,
        prepared_seat,
        activation_job,
    })?;
    runtime.run()
}

#[cfg(test)]
mod dmem_shutdown_tests {
    use super::NativeRuntime;

    #[test]
    fn shutdown_request_disables_new_foreground_targets() {
        assert!(NativeRuntime::foreground_dmem_is_eligible(true, true));
        assert!(!NativeRuntime::foreground_dmem_is_eligible(true, false));
        assert!(!NativeRuntime::foreground_dmem_is_eligible(false, true));
    }
}

#[cfg(test)]
mod screen_capture_lifecycle_tests {
    use super::super::{session::NativeSessionState, shutdown::NativeShutdownLifecycle};
    use super::*;

    #[test]
    fn screen_capture_delivery_requires_running_shutdown_and_active_session() {
        let shutdown = NativeShutdownLifecycle::new();

        assert!(screen_capture_delivery_is_allowed(
            shutdown.is_running(),
            NativeSessionState::Active.permits_output(),
        ));
        for session in [
            NativeSessionState::Suspending,
            NativeSessionState::Suspended,
            NativeSessionState::Resuming,
            NativeSessionState::Failed,
        ] {
            assert!(!screen_capture_delivery_is_allowed(
                shutdown.is_running(),
                session.permits_output(),
            ));
        }
    }

    #[test]
    fn shutdown_request_rejects_and_terminalizes_pending_capture_before_progress() {
        let mut shutdown = NativeShutdownLifecycle::new();
        shutdown.request_shutdown(1, None).unwrap();
        let mut pending_captures = MAX_SCREEN_CAPTURES_FAILED_PER_TURN + 1;
        let mut terminal_captures = 0;
        let mut backlog_continuations = 0;

        assert!(!screen_capture_delivery_is_allowed(
            shutdown.is_running(),
            NativeSessionState::Active.permits_output(),
        ));
        assert!(!process_launch_backlog_needs_immediate_continuation(
            true,
            shutdown.is_running(),
        ));
        while pending_captures > 0 {
            let failed_this_turn = pending_captures.min(MAX_SCREEN_CAPTURES_FAILED_PER_TURN);
            pending_captures -= failed_this_turn;
            terminal_captures += failed_this_turn;
            backlog_continuations += usize::from(pending_captures > 0);
        }

        assert_eq!(terminal_captures, MAX_SCREEN_CAPTURES_FAILED_PER_TURN + 1);
        assert_eq!(backlog_continuations, 1);
        assert_eq!(
            shutdown.advance_requested().unwrap().to,
            ShutdownState::StoppingChildren
        );
    }

    #[test]
    fn busy_render_worker_keeps_capture_pending_without_immediate_continuation() {
        let render_worker_busy = screen_capture_waits_for_render_worker(true, true);

        assert!(render_worker_busy);
        assert!(!screen_capture_backlog_needs_immediate_continuation(
            true, true, true,
        ));
        assert!(screen_capture_backlog_needs_immediate_continuation(
            true, true, false,
        ));
        assert!(!screen_capture_backlog_needs_immediate_continuation(
            false, false, false,
        ));
    }

    #[test]
    fn repeated_capture_backlog_advances_one_request_per_turn() {
        let mut pending_captures = 128usize;
        let mut serviced_requests = 0;
        let mut continuations = 0;

        while pending_captures > 0 {
            pending_captures -= 1;
            serviced_requests += 1;
            continuations += usize::from(screen_capture_backlog_needs_immediate_continuation(
                pending_captures > 0,
                false,
                false,
            ));
        }

        assert_eq!(serviced_requests, 128);
        assert_eq!(continuations, 127);
        assert_eq!(pending_captures, 0);
    }
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct AcquirePrepareOutcome {
    acquire_service_ran: bool,
    acquire_state_changed: bool,
    frame_prepare_ran: bool,
    visual_work_created: bool,
}

/// Only allow a cursor commit to precede an unadmitted primary when the
/// physical refresh claims are strictly ordered and the earlier commit still
/// has its planned dispatch/apply window available. This is position-only
/// work; its preparation has no image upload or framebuffer allocation.
#[cfg(test)]
fn cursor_can_precede_ready_primary(
    cursor: super::planner::CursorServiceOpportunity,
    primary: PresentationTarget,
    now_ns: u64,
) -> bool {
    super::kms_worker::independent_plane_can_precede_ready(cursor.target, cursor.submit_window, primary, now_ns)
}

#[cfg(test)]
#[test]
fn ready_primary_reordering_requires_strict_refresh_order_and_remaining_dispatch_window() {
    use oblivion_one::native::presentation_deadline::{
        PrimaryRefreshClaim, PresentationTargetReason, TargetSelectionEvidence,
    };
    use crate::native_output::presentation::kms_timing::KmsSubmitWindow;
    let target = |sequence, timestamp, generation| PresentationTarget {
        sequence,
        presentation_time: MonotonicTimestampNs::new(timestamp),
        submit_not_before: MonotonicTimestampNs::new(0),
        render_start_deadline: MonotonicTimestampNs::new(0),
        refresh_interval: Duration::from_nanos(1_000_000),
        reason: PresentationTargetReason::Normal,
        clock_generation: generation,
        estimated: false,
        predicted_unreachable: false,
        physical_claim: PrimaryRefreshClaim {
            sequence,
            presentation_time: MonotonicTimestampNs::new(timestamp),
            clock_generation: generation,
        },
        selection_evidence: TargetSelectionEvidence {
            earliest_feasible_sequence: sequence,
            binding: true,
        },
    };
    let cursor = super::planner::CursorServiceOpportunity {
        target: target(2, 2_000_000, 1),
        submit_window: KmsSubmitWindow::try_new(2_000_000, 1_000_000, 200_000, 100_000).unwrap(),
        service_deadline_ns: 1_600_000,
        ordering_after_primary: None,
        prepare_budget_ns: 100_000,
        dispatch_budget_ns: 200_000,
        apply_guard_ns: 100_000,
        total_lead_ns: 400_000,
    };
    let primary = target(3, 3_000_000, 1);
    assert!(cursor_can_precede_ready_primary(cursor, primary, 1_600_000));
    assert!(cursor_can_precede_ready_primary(cursor, primary, 1_700_000));
    assert!(!cursor_can_precede_ready_primary(cursor, primary, 1_700_001));
    assert!(!cursor_can_precede_ready_primary(cursor, target(2, 2_000_000, 1), 1_600_000));
    assert!(!cursor_can_precede_ready_primary(cursor, target(3, 3_000_000, 2), 1_600_000));
    assert!(!cursor_can_precede_ready_primary(cursor, target(3, 1_999_999, 1), 1_600_000));

    let mut arbitration = NativeCursorOutputArbitration::default();
    let later = super::planner::CursorServiceOpportunity {
        target: primary,
        submit_window: KmsSubmitWindow::try_new(3_000_000, 2_000_000, 200_000, 100_000).unwrap(),
        service_deadline_ns: 2_600_000,
        ..cursor
    };
    arbitration.request_hardware_for_opportunity(7, 1_000_000, later);
    assert!(arbitration.pull_in_independent_cursor_opportunity(cursor, 1_600_000));
    assert_eq!(arbitration.service_opportunity(), Some(cursor));
    assert_eq!(arbitration.pending_since_ns(), Some(1_000_000));
    assert_eq!(arbitration.deadline_ns(), Some(1_600_000));
    assert!(!arbitration.pull_in_independent_cursor_opportunity(later, 1_600_000));
}

pub(super) fn ready_primary_reordering_enabled() -> bool {
    static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ENABLED.get_or_init(|| std::env::var_os("TYPHON_KMS_READY_REORDER").is_none_or(|value| value == "1"))
}

/// One authority for the temporal part of READY bypass. A stale target
/// must be repaired by the primary planner, not treated as available slack.
pub(super) fn protected_ready_bypass_claim(
    swap: &AtomicOutputSwapchain,
    transactions: &OutputTransactionLedger,
    planner: &oblivion_one::native::presentation_deadline::PresentationDeadlinePlanner,
    generation: u64,
    presentation_state: super::ConfirmedKmsPresentationState,
    scheduled: Option<PresentationTarget>,
) -> Option<crate::native_output::kms_worker::ProtectedFixedClaim> {
    let ready = swap.ready_identity()?;
    let target = ready.reservation.fixed_target()?;
    let record = transactions.transaction(ready.transaction_id)?;
    if target.estimated || !target.is_binding() || !planner.is_current(target)
        || presentation_state.mode != OutputPresentationMode::Vsync
        || presentation_state.output_generation != generation
        || ready.pool_generation != generation
        || ready.output_id != transactions.output_id()
        || record.descriptor().output_id() != ready.output_id
        || record.descriptor().output_generation() != generation
        || record.descriptor().reservation() != ready.reservation
        || !matches!(record.state(), OutputTransactionState::Ready { .. })
        || record.descriptor().presentation_state_key() != presentation_state.presentation_state_key()
        || !swap.ready_primary_coverage().is_some_and(|coverage| coverage.is_complete())
        || scheduled.is_some_and(|scheduled| scheduled.is_binding()
            && scheduled.physical_claim() != target.physical_claim())
    { return None; }
    crate::native_output::kms_worker::ProtectedFixedClaim::with_window(target, swap.ready_submit_window()?, None)
}

#[derive(Debug, Default)]
pub(super) struct ReadyBypassBudget {
    consumed: [Option<crate::native_output::scanout::OutputFrameKey>; 3],
}

impl ReadyBypassBudget {
    pub(super) fn available(&self, key: crate::native_output::scanout::OutputFrameKey) -> bool {
        !self.consumed.contains(&Some(key))
    }

    pub(super) fn consume(&mut self, key: crate::native_output::scanout::OutputFrameKey) {
        // The same physical slot cannot be reused while its old frame owns
        // it. Replacing the record on slot reuse is therefore safe.
        let index = self.consumed.iter().position(|entry| entry.is_some_and(|old| old.slot == key.slot))
            .or_else(|| self.consumed.iter().position(Option::is_none))
            .expect("three compositor slots bound bypass history");
        self.consumed[index] = Some(key);
    }
}

#[derive(Clone, Copy)]
pub(super) struct ReadyBypassOffer {
    pub(super) claim: crate::native_output::kms_worker::ProtectedFixedClaim,
    pub(super) key: crate::native_output::scanout::OutputFrameKey,
    pub(super) fence_pending: bool,
}

/// Probe only after structural qualification. No fence is consumed, no wait
/// and no additional slot is reserved. A failed probe disables speculation,
/// leaving the ordinary primary submit/error path untouched.
pub(super) fn ready_bypass_offer(
    claim: crate::native_output::kms_worker::ProtectedFixedClaim,
    swap: &AtomicOutputSwapchain,
    budget: &ReadyBypassBudget,
    worker: &crate::native_output::kms_worker::KmsCommitWorkerHandle,
) -> Option<ReadyBypassOffer> {
    let key = crate::native_output::scanout::OutputFrameKey::from(&swap.ready_identity()?);
    if !budget.available(key) {
        worker.record_hol_fairness_block();
        return None;
    }
    use oblivion_one::native::sync_file::FenceReadiness;
    let fence_pending = match swap.ready_fence_scheduling_readiness() {
        Ok(FenceReadiness::Pending) => true,
        Ok(FenceReadiness::Readable) => false,
        _ => {
            worker.record_fence_speculation_block();
            return None;
        }
    };
    let window = swap.ready_submit_window()?;
    let current_budget = worker.dispatch_budget_ns(
        crate::native_output::kms_worker::KmsServiceClass::Primary, key.pool_generation);
    let claim = claim.with_dispatch_floor(window, current_budget)?;
    Some(ReadyBypassOffer { claim: claim.with_release_guard(worker.hol_release_guard_ns()), key, fence_pending })
}

/// Pre-READY bypass is opt-in until real cursor/primary cadence is qualified.
fn pre_ready_cursor_bypass_policy() -> &'static std::sync::atomic::AtomicBool {
    static ENABLED: std::sync::OnceLock<std::sync::atomic::AtomicBool> = std::sync::OnceLock::new();
    ENABLED.get_or_init(|| std::sync::atomic::AtomicBool::new(
        std::env::var_os("TYPHON_KMS_PREREADY_CURSOR_BYPASS").is_some_and(|value| value == "1")))
}

pub(super) fn pre_ready_cursor_bypass_enabled() -> bool {
    pre_ready_cursor_bypass_policy().load(std::sync::atomic::Ordering::Relaxed)
}

pub(super) fn set_pre_ready_cursor_bypass(enabled: bool) {
    pre_ready_cursor_bypass_policy().store(enabled, std::sync::atomic::Ordering::Relaxed);
}

/// Avoid dropping the ordinary primary cursor carrier unless an earlier
/// independent cursor refresh is actually feasible at render admission.
/// Later admission still revalidates the frozen claim and live KMS lane.
pub(super) fn protected_render_has_cursor_headroom(
    worker: Option<&crate::native_output::kms_worker::KmsCommitWorkerHandle>,
    planner: &oblivion_one::native::presentation_deadline::PresentationDeadlinePlanner,
    timing: &crate::native_output::presentation::cursor_timing::CursorTimingDomain,
    target: PresentationTarget,
    window: crate::native_output::presentation::kms_timing::KmsSubmitWindow,
    generation: u64,
    now: MonotonicTimestampNs,
) -> bool {
    use crate::native_output::kms_worker::{KmsServiceClass, ProtectedFixedClaim};
    let Some(worker) = worker else { return false; };
    if target.estimated || !target.is_binding() || !planner.is_current(target)
        || !worker.cursor_admission_idle()
        || !worker.optional_admission_uncongested(generation, now.get())
    { return false; }
    let Some(claim) = ProtectedFixedClaim::with_window(target, window, None)
        .and_then(|claim| claim.with_dispatch_floor(window, worker.dispatch_budget_ns(KmsServiceClass::Primary, generation)))
        .map(|claim| claim.with_release_guard(worker.hol_release_guard_ns()))
    else { return false; };
    let budget = worker.optional_dispatch_budget_ns(KmsServiceClass::CursorPlaneDelta, generation);
    super::planner::plan_cursor_service_opportunity(planner, timing, now, None, budget)
        .and_then(|offer| super::planner::choose_protected_cursor_offer(planner, timing, now, offer, claim))
        .is_some()
}

/// The frozen render must not change the cursor plane or depend on overlay
/// composition. Unknown ownership fails closed before any KMS admission.
fn pre_ready_cursor_plan_independent(
    plan: crate::native_output::presentation::plane::FrozenPrimaryCursorPlan,
    owns_cursor: bool,
    has_overlay: bool,
    presentation_transition: bool,
) -> bool {
    use crate::native_output::presentation::plane::{FrozenPrimaryCursorPresentation, PresentedCursorDelivery};
    plan.delivery == PresentedCursorDelivery::Hardware
        && plan.primary_presentation == FrozenPrimaryCursorPresentation::Preserve
        && !owns_cursor
        && !has_overlay
        && !presentation_transition
}

#[cfg(test)]
#[test]
fn pre_ready_cursor_bypass_rejects_frozen_plane_dependencies() {
    use crate::native_output::presentation::plane::{FrozenCursorTestPolicy, FrozenPrimaryCursorPlan, FrozenPrimaryCursorPresentation, PresentedCursorDelivery};
    let hardware = FrozenPrimaryCursorPlan {
        delivery: PresentedCursorDelivery::Hardware,
        primary_presentation: FrozenPrimaryCursorPresentation::Preserve,
        cursor_test_policy: FrozenCursorTestPolicy::Skip,
    };
    assert!(pre_ready_cursor_plan_independent(hardware, false, false, false));
    assert!(!pre_ready_cursor_plan_independent(hardware, true, false, false));
    assert!(!pre_ready_cursor_plan_independent(hardware, false, true, false));
    assert!(!pre_ready_cursor_plan_independent(hardware, false, false, true));
    assert!(!pre_ready_cursor_plan_independent(FrozenPrimaryCursorPlan {
        delivery: PresentedCursorDelivery::Software, ..hardware
    }, false, false, false));
}

#[cfg(test)]
#[test]
fn pre_ready_cursor_bypass_shares_fairness_with_ready_and_protects_primary_window() {
    use crate::native_output::scanout::{OutputFrameKey, OutputSlotId};
    use crate::native_output::presentation::kms_timing::KmsSubmitWindow;
    use crate::native_output::kms_worker::{ProtectedFixedClaim, fixed_offer_can_admit_before};
    use oblivion_one::native::presentation_deadline::{PrimaryRefreshClaim, PresentationTargetReason, TargetSelectionEvidence};
    use std::num::NonZeroU64;
    let target = |sequence, timestamp| PresentationTarget {
        sequence,
        presentation_time: MonotonicTimestampNs::new(timestamp),
        submit_not_before: MonotonicTimestampNs::new(0),
        render_start_deadline: MonotonicTimestampNs::new(0),
        refresh_interval: Duration::from_nanos(6_000_000),
        reason: PresentationTargetReason::Normal,
        clock_generation: 1,
        estimated: false,
        predicted_unreachable: false,
        physical_claim: PrimaryRefreshClaim {
            sequence, presentation_time: MonotonicTimestampNs::new(timestamp), clock_generation: 1,
        },
        selection_evidence: TargetSelectionEvidence { earliest_feasible_sequence: sequence, binding: true },
    };
    let primary = target(2, 12_000_000);
    let primary_window = KmsSubmitWindow::try_new(12_000_000, 0, 300_000, 400_000).unwrap();
    let claim = ProtectedFixedClaim::with_window(primary, primary_window, None).unwrap()
        .with_dispatch_floor(primary_window, 500_000).unwrap().with_release_guard(500_000);
    let cursor = target(1, 6_000_000);
    let window = KmsSubmitWindow::try_new(6_000_000, 0, 200_000, 400_000).unwrap();
    assert!(fixed_offer_can_admit_before(cursor, window, 1_000_000, [claim]));
    assert!(!fixed_offer_can_admit_before(cursor, window, 5_900_000, [claim]));
    assert!(!fixed_offer_can_admit_before(primary, primary_window, 1_000_000, [claim]));
    let tight = claim.with_release_guard(6_000_000);
    assert!(!fixed_offer_can_admit_before(cursor, window, 1_000_000, [tight]));
    let key = OutputFrameKey {
        output_id: oblivion_one::core::OutputId::from_raw(1).unwrap(),
        frame_id: 1,
        protocol_batch_id: oblivion_one::compositor::CompositorFrameBatchId::new(NonZeroU64::new(1).unwrap()),
        transaction_id: crate::native_output::OutputTransactionId::new(NonZeroU64::new(1).unwrap()),
        slot: OutputSlotId::new(0).unwrap(),
        framebuffer_id: oblivion_one::native::kms::FramebufferId::new(1).unwrap(),
        render_generation: 1,
        pool_generation: 1,
    };
    let mut budget = ReadyBypassBudget::default();
    assert!(budget.available(key));
    budget.consume(key);
    assert!(!budget.available(key), "same frame cannot bypass again when it becomes READY");
    let reused_slot = OutputFrameKey { frame_id: 2, ..key };
    assert!(budget.available(reused_slot));
    budget.consume(reused_slot);
    assert!(!budget.available(reused_slot));
}

impl NativeRuntime {
    /// Only a concrete, immutable render reservation can grant earlier cursor
    /// service. A planned target or an unbound predictive render is not proof.
    fn protected_rendering_cursor_bypass_offer(
        &self,
        worker: &crate::native_output::kms_worker::KmsCommitWorkerHandle,
    ) -> Option<ReadyBypassOffer> {
        use crate::native_output::presentation::plane::PresentedCursorDelivery;
        use crate::native_output::presentation::transaction::{FramePresentationReservation, PrimaryPlaneAssignment};
        use crate::native_output::scanout::{OutputFrameKey, PreparedCompositedReservation};
        use crate::native_output::kms_worker::{KmsServiceClass, ProtectedFixedClaim};

        if !pre_ready_cursor_bypass_enabled()
            || !ready_primary_reordering_enabled()
            || self.head.modern_color.is_some()
            || self.head.scheduled_presentation_target.is_some()
            || self.head.render_latch_target.is_some()
            || self.head.pending_render_worker_completion.is_some()
            || self.head.confirmed_kms_presentation.mode != OutputPresentationMode::Vsync
            || self.head.confirmed_kms_presentation.output_generation != self.head.output_epoch.get()
            || self.head.frame_pacing.ready_worker_submission_reserved()
            || self.head.presented_planes.cursor.delivery != PresentedCursorDelivery::Hardware
            || !matches!(self.head.presented_planes.primary,
                Some(crate::native_output::presentation::pipeline::PresentedPrimaryState::Composed { .. }))
        { return None; }

        let context = self.head.pending_render_worker_context.as_ref()?;
        let identity = self.head.pending_render_worker_identity?;
        let outer = self.head.pending_render_worker_outer.as_ref()?;
        let swap = self.head.scanout.explicit_output_swapchain()?;
        let generation = self.head.output_epoch.get();
        let PreparedCompositedReservation::Fixed { target, submit_window } = context.reservation else { return None; };
        let cursor = self.head.atomic_cursor.as_ref()?;
        // First qualification scope: pure motion of an already presented
        // theme cursor. No client cursor buffer, split-primary/overlay or
        // presentation-state transition may be reordered while rendering.
        if target.estimated || !target.is_binding()
            || !self.head.presentation_deadline.is_current(target)
            || outer.render_ahead || context.prepare_intent.is_some()
            || !pre_ready_cursor_plan_independent(
                context.frozen_cursor_plan, context.frozen_cursor_plane_owner.is_some(),
                context.overlay_plan.is_some(), context.presentation_state_transition_required,
            )
            || cursor.client_source_key().is_some()
            || !super::presentation_cycle::cursor_position_only(cursor.current(), cursor.desired())
            || cursor.desired().framebuffer_id == Some(context.framebuffer_id)
            || cursor.desired().framebuffer_id != self.head.presented_planes.cursor.framebuffer_id
            || context.output_epoch != self.head.output_epoch
            || context.pool_generation != generation
            || identity.output_epoch != context.output_epoch
            || identity.frame_id != context.frame_id
            || identity.transaction_id != context.transaction_id
            || identity.render_generation != context.render_generation
            || context.render_target != Some(identity.target)
            || swap.output_id() != self.head.output_id
            || swap.pool_generation() != generation
            || swap.rendering_slot() != Some(context.slot)
            || swap.ready_slot().is_some()
            || swap.rendering_reservation() != Some(FramePresentationReservation::Fixed(target))
        { return None; }
        let record = self.head.output_transactions.transaction(context.transaction_id)?;
        let descriptor = record.descriptor();
        if !matches!(record.state(), OutputTransactionState::Built)
            || descriptor.output_id() != self.head.output_id
            || descriptor.output_generation() != generation
            || descriptor.reservation() != FramePresentationReservation::Fixed(target)
            || descriptor.presentation_state_key() != self.head.confirmed_kms_presentation.presentation_state_key()
            || !matches!(descriptor.planes().cursor(), crate::native_output::CursorPlaneAssignment::Unchanged)
            || descriptor.planes().primary() != (PrimaryPlaneAssignment::CompositorFramebuffer {
                slot: context.slot, framebuffer_id: context.framebuffer_id,
            })
            || !descriptor.planes().overlays().is_empty()
            || !descriptor.planes().detached_overlays().is_empty()
        { return None; }

        let key = OutputFrameKey {
            output_id: self.head.output_id,
            frame_id: context.frame_id,
            protocol_batch_id: context.protocol_batch_id,
            transaction_id: context.transaction_id,
            slot: context.slot,
            framebuffer_id: oblivion_one::native::kms::FramebufferId::new(context.framebuffer_id)?,
            render_generation: context.render_generation,
            pool_generation: generation,
        };
        // The same per-slot budget follows this exact owner into READY.
        if !self.head.ready_bypass_budget.available(key) {
            worker.record_hol_fairness_block();
            return None;
        }
        let claim = ProtectedFixedClaim::with_window(target, submit_window, None)?
            .with_dispatch_floor(submit_window, worker.dispatch_budget_ns(KmsServiceClass::Primary, generation))?
            .with_release_guard(worker.hol_release_guard_ns());
        Some(ReadyBypassOffer { claim, key, fence_pending: true })
    }

    /// An already admitted overlay owns the only KMS lane. A motion-only
    /// cursor may join its exact fixed refresh without spending another
    /// reservation or delaying the cursor's independent opportunity.
    fn service_overlay_cursor_fusion(&mut self) -> NativeResult<bool> {
        use crate::native_output::presentation::{plane::PresentedCursorDelivery, plane_policy::CursorPlaneAction};
        use crate::native_output::kms_worker::KmsServiceClass;
        if self.output_draining() || !self.shutdown.is_running() || !self.session.permits_output()
            || self.head.pending_output_configuration.is_some()
            || self.head.confirmed_kms_presentation.mode != OutputPresentationMode::Vsync
            || self.head.cursor_render_mode != NativeCursorRenderMode::Hardware
            || self.head.presented_planes.cursor.delivery != PresentedCursorDelivery::Hardware
            || !self.head.cursor_output_arbitration.pending()
            || !matches!(self.head.atomic_commit_arbiter.worker_queued_kind(), Some(AtomicCommitKind::OverlayDelta { .. }))
        { return Ok(false); }
        let Some(worker) = self.head.kms_commit_worker.as_ref() else { return Ok(false); };
        let Some(carrier) = worker.overlay_cursor_carrier() else { return Ok(false); };
        let Some(cursor) = self.head.atomic_cursor.as_mut() else { return Ok(false); };
        let desired = cursor.desired().clone();
        let epoch = cursor.desired_epoch();
        if cursor.pending_token().is_some()
            || epoch != self.head.cursor_output_arbitration.desired_epoch()
            || !super::presentation_cycle::cursor_position_only(cursor.current(), &desired)
            || worker.pending_cursor_sidecar_id().is_some_and(|id| id.get() == epoch)
        { return Ok(false); }
        let now = MonotonicTimestampNs::new(monotonic_now_ns()?);
        let budget = worker.dispatch_budget_ns(KmsServiceClass::CursorPlaneDelta, self.head.output_epoch.get());
        let Some(opportunity) = self.head.cursor_output_arbitration.service_opportunity()
            .or_else(|| super::planner::plan_cursor_service_opportunity(
                &self.head.presentation_deadline, &self.head.cursor_timing, now, None, budget))
        else { return Ok(false); };
        if carrier.bundle_identity.output_id != self.head.output_id
            || carrier.output_generation != self.head.output_epoch.get()
            || carrier.crtc_id != self.head.target.crtc_id
            || !self.head.presentation_deadline.is_current(carrier.target)
            || opportunity.ordering_after_primary.is_some()
            || carrier.target.clock_generation != opportunity.target.clock_generation
            || carrier.target.presentation_time > opportunity.target.presentation_time
            || carrier.target.presentation_time <= now
            || carrier.validation_base != (crate::native_output::kms_worker::KmsValidationBase::Presented {
                output_id: self.head.output_id, snapshot: self.head.presented_planes,
                output_generation: self.head.output_epoch.get(), crtc_id: self.head.target.crtc_id,
            })
        { return Ok(false); }
        let result = super::plane_cycle::prepare_plane_delta_with_presentation(
            worker, Some(&mut self.server), cursor, Some(desired),
            &mut self.head.output_transactions, &mut self.presentation_trace,
            carrier.target, carrier.crtc_id, carrier.output_generation,
            super::planner::pacing_mode_for_target(Some(carrier.target)), epoch,
            carrier.validation_base, Some(carrier), CursorPlaneAction::Independent,
            PresentedCursorDelivery::Hardware, OutputPresentationMode::Vsync,
            self.head.confirmed_kms_presentation.content_type, None, None,
        )?;
        match result {
            super::plane_cycle::PlaneDeltaPreparation::Return(super::plane_cycle::WorkerQueueOutcome::SidecarQueued { .. }) => Ok(true),
            super::plane_cycle::PlaneDeltaPreparation::Return(_) => Ok(false),
            super::plane_cycle::PlaneDeltaPreparation::Submit(_) => Err(io::Error::other("overlay carrier unexpectedly produced standalone cursor").into()),
        }
    }

    /// Admit a matured Auto cursor service before potentially expensive scene
    /// acquire/prepare work. This uses the ordinary arbiter and worker path;
    /// it does not resolve effects, render, or create a second KMS authority.
    fn service_matured_auto_cursor_before_prepare(
        &mut self,
        cycle: &NativeCycleState,
    ) -> NativeResult<bool> {
        if self.output_draining() || self.cursor_scheduling_policy != NativeCursorSchedulingPolicy::Auto
            || self.head.kms_commit_worker_transport
                != crate::native_output::kms_worker::KmsCommitWorkerTransport::Worker
            || !self.shutdown.is_running()
            || !self.session.permits_output()
            || self.head.pending_output_configuration.is_some()
            || self.head.atomic_commit_arbiter.atomic_commit_pending()
            || !self.head.cursor_output_arbitration.pending()
            || self.head.cursor_render_mode != NativeCursorRenderMode::Hardware
        {
            return Ok(false);
        }
        let Some(worker) = self.head.kms_commit_worker.as_ref() else { return Ok(false); };
        // An unadmitted READY primary can coexist with an earlier cursor
        // update only if its frozen payload does not own the cursor plane.
        // Never reorder predictive/variable reservations or kernel-owned work.
        let ready_primary = if self.head.scanout.ready_frame_queued() {
            if !ready_primary_reordering_enabled()
                || self.head.confirmed_kms_presentation.mode != OutputPresentationMode::Vsync
                || self.head.confirmed_kms_presentation.output_generation != self.head.output_epoch.get()
                || self.head.frame_pacing.ready_predictive_attempt_id().is_some()
                || self.head.frame_pacing.ready_worker_submission_reserved()
            {
                return Ok(false);
            }
            let Some(swapchain) = self.head.scanout.explicit_output_swapchain() else {
                return Ok(false);
            };
            let Some(ready) = swapchain.ready_identity() else { return Ok(false); };
            let Some(plan) = swapchain.ready_cursor_plan() else { return Ok(false); };
            use crate::native_output::presentation::plane::{FrozenPrimaryCursorPresentation, PresentedCursorDelivery};
            if plan.delivery != PresentedCursorDelivery::Hardware
                || plan.primary_presentation != FrozenPrimaryCursorPresentation::Preserve
                || swapchain.ready_cursor_plane_owner().is_some()
                || !self.head.output_transactions.transaction(ready.transaction_id).is_some_and(|record|
                    matches!(record.descriptor().planes().cursor(), crate::native_output::CursorPlaneAssignment::Unchanged))
            {
                return Ok(false);
            }
            let Some(claim) = protected_ready_bypass_claim(swapchain, &self.head.output_transactions,
                &self.head.presentation_deadline, self.head.output_epoch.get(),
                self.head.confirmed_kms_presentation, self.head.scheduled_presentation_target)
                else { return Ok(false); };
            let Some(offer) = ready_bypass_offer(claim, swapchain, &self.head.ready_bypass_budget, worker)
                else { return Ok(false); };
            Some(offer)
        } else {
            None
        };
        let pre_ready_primary = if ready_primary.is_none() && self.head.scanout.output_render_in_progress() {
            self.protected_rendering_cursor_bypass_offer(worker)
        } else { None };
        let ready_primary = ready_primary.or(pre_ready_primary);
        let effective_vrr_policy = self.effective_head_vrr_policy();
        let Some(cursor) = self.head.atomic_cursor.as_mut() else {
            return Ok(false);
        };
        if self.head.cursor_render_mode != NativeCursorRenderMode::Hardware
            || cursor.pending_token().is_some()
            || !self.head.cursor_output_arbitration.pending()
            || !cursor.needs_submission_for(Some(cursor.desired()))
            || (cursor.desired().visible && cursor.desired().framebuffer_id.is_none())
            || (ready_primary.is_some()
                && !super::presentation_cycle::cursor_position_only(cursor.current(), cursor.desired()))
        {
            return Ok(false);
        }
        if ready_primary.is_some() && !worker.hol_bypass_lane_available(false) {
            return Ok(false);
        }
        let now_ns = monotonic_now_ns()?;
        let now = MonotonicTimestampNs::new(now_ns);
        let pending_target = super::planner::pending_fixed_target_for_scanout(&self.head.scanout)?;
        let class = crate::native_output::kms_worker::KmsServiceClass::CursorPlaneDelta;
        let generation = self.head.output_epoch.get();
        let cursor_dispatch_budget_ns = if ready_primary.is_some() {
            if !worker.optional_admission_uncongested(generation, now_ns) { return Ok(false); }
            worker.optional_dispatch_budget_ns(class, generation)
        } else { worker.dispatch_budget_ns(class, generation) };
        let candidate = super::planner::plan_runtime_cursor_service_opportunity(
            &self.head.presentation_deadline,
            &self.head.cursor_timing,
            now,
            if ready_primary.is_some() {
                // The READY carrier has not been admitted. Independently
                // prove that an earlier cursor refresh is available.
                None
            } else {
                super::planner::cursor_primary_ordering_target(
                    self.head.scheduled_presentation_target,
                    pending_target,
                )
            },
            cursor_dispatch_budget_ns,
            self.head.cursor_output_arbitration.service_opportunity(),
            crate::native_output::kms_worker::KmsCommitWorkerTransport::Worker,
            self.head
                .confirmed_kms_presentation
                .vrr_request_confirmed_for(self.head.output_epoch.get()),
        );
        let candidate = if let Some(primary) = ready_primary {
            let Some(candidate) = candidate.and_then(|candidate| {
                super::planner::choose_protected_cursor_offer(
                    &self.head.presentation_deadline, &self.head.cursor_timing,
                    now, candidate, primary.claim,
                )
            }) else { return Ok(false); };
            Some(candidate)
        } else { candidate };
        if let Some(candidate) = candidate {
            if self.head.cursor_output_arbitration.pending()
                && self.head.cursor_output_arbitration.desired_epoch() == cursor.desired_epoch()
            {
                self.head
                    .cursor_output_arbitration
                    .reconcile_pending_service_opportunity(candidate, now_ns);
            } else {
                self.head
                    .cursor_output_arbitration
                    .request_hardware_for_opportunity(cursor.desired_epoch(), now_ns, candidate);
            }
            if ready_primary.is_some() {
                let arbitration = &mut self.head.cursor_output_arbitration;
                if !arbitration.pull_in_independent_cursor_opportunity(candidate, now_ns)
                    && arbitration.repair_protected_cursor_opportunity(candidate, now_ns, ready_primary.unwrap().claim)
                {
                    worker.record_deadline_opportunity_repair();
                }
            }
        } else if !self
            .head
            .cursor_output_arbitration
            .planning_retry_ns()
            .is_some_and(|retry_ns| retry_ns > now_ns)
        {
            // Do not fall through to a stale physical target when current
            // presentation authorities cannot produce a valid opportunity.
            self.head
                .cursor_output_arbitration
                .request_hardware_for_planning_retry(
                    cursor.desired_epoch(),
                    now_ns,
                    self.head.frame_scheduler.next_refresh_deadline_ns(now_ns),
                );
        }
        let Some(opportunity) = self.head.cursor_output_arbitration.service_opportunity() else {
            return Ok(false);
        };
        if let Some(primary) = ready_primary
            && !crate::native_output::kms_worker::fixed_offer_can_admit_before(opportunity.target, opportunity.submit_window, now_ns, [primary.claim])
        {
            return Ok(false);
        }
        let attachable_primary = worker.attachable_primary(
            self.head.output_epoch.get(),
            self.head.target.crtc_id,
            opportunity.target,
        );
        let independent_kms_admission = worker.cursor_admission_idle();
        if ready_primary.is_some() && !independent_kms_admission {
            return Ok(false);
        }
        let queued_kind = self.head.atomic_commit_arbiter.worker_queued_kind();
        let submitted_kind = self.head.atomic_commit_arbiter.kernel_submitted_kind();
        let primary_state = NativeCursorPrimaryState {
            primary_scene_work_pending: self.queued_redraw_requested
                || self.server.has_pending_frame_prepare_work()
                || self.head.frame_scheduler.visual_work_queued(),
            ready_primary_carrier_attachable: attachable_primary.is_some(),
            primary_target_owned: super::frame::cursor_primary_target_owned(
                self.head.scanout.ready_frame_queued(),
                self.head.scanout.output_render_in_progress() || self.head.scanout.render_worker_busy(),
                self.head.scheduled_presentation_target.is_some() || self.head.render_latch_target.is_some(),
                ready_primary.is_some(),
            ) && pre_ready_primary.is_none(),
            primary_worker_queued: queued_kind.is_some_and(|kind| {
                matches!(
                    kind,
                    AtomicCommitKind::CompositedPrimary { .. }
                        | AtomicCommitKind::DirectPrimary { .. }
                )
            }),
            primary_kernel_submitted: submitted_kind.is_some_and(|kind| {
                matches!(
                    kind,
                    AtomicCommitKind::CompositedPrimary { .. }
                        | AtomicCommitKind::DirectPrimary { .. }
                )
            }),
            independent_kms_admission,
            physical_admission: self
                .head
                .cursor_output_arbitration
                .physical_admission_for_transport(
                    crate::native_output::kms_worker::KmsCommitWorkerTransport::Worker,
                    now_ns,
                ),
        };
        let desired = cursor.desired().clone();
        let hardware_usable =
            !desired.visible || desired.framebuffer_id.is_some() || cursor.current().visible;
        // This early cursor service must obey the same bounded VRR hold as
        // the ordinary presentation path, before it can reserve the worker.
        let vrr_eligible = self
            .head
            .confirmed_kms_presentation
            .vrr_request_confirmed_for(self.head.output_epoch.get())
            && self.head.kms_backend.atomic_vrr_capable()
            && !matches!(effective_vrr_policy, VrrPolicy::Off)
            && !matches!(&*self.head.scanout, NativeScanoutBackend::AtomicEglGbm(explicit)
                if explicit.vrr_generation_rejected(self.head.output_epoch.get()))
            && !self.server.has_pending_interactive_visual_work()
            && super::presentation_cycle::vrr_cursor_piggyback_enabled()
            && super::presentation_cycle::cursor_position_only(cursor.current(), &desired);
        let expected_owner_ns = if vrr_eligible {
            self.head
                .vrr_cadence
                .secondary_hold()
                .cached_owner_prediction_ns(self.server.scene_render_generation(), now_ns)
        } else {
            None
        };
        self.head
            .cursor_output_arbitration
            .update_vrr_piggyback_hold(
                now_ns,
                vrr_eligible && expected_owner_ns.is_some(),
                expected_owner_ns,
                primary_state.primary_scene_work_pending,
            );
        // An unfinished primary cannot currently supply its own pixels.
        // Claim a proven earlier opportunity without waiting for the normal
        // response debt to mature. Keep backoff, software and VRR gates.
        let fence_bypass = ready_primary.is_some_and(|offer| offer.fence_pending)
            && hardware_usable
            && self.head.cursor_output_arbitration.can_use_early_fixed_bypass(now_ns)
            && primary_state.independent_kms_admission
            && !primary_state.primary_target_owned
            && !primary_state.primary_worker_queued && !primary_state.primary_kernel_submitted
            && !primary_state.ready_primary_carrier_attachable
            && primary_state.physical_admission == super::frame::NativeCursorPhysicalAdmission::WorkerQueueNow;
        let disposition = if fence_bypass {
            let disposition = super::frame::NativeCursorOutputDisposition::SubmitPlaneDelta;
            self.head.cursor_output_arbitration.note_policy_disposition(
                NativeCursorSchedulingPolicy::Auto, primary_state, disposition);
            disposition
        } else {
            super::frame::cursor_output_disposition_for_primary_state(
                &mut self.head.cursor_output_arbitration,
                NativeCursorSchedulingPolicy::Auto, now_ns, primary_state, hardware_usable)
        };
        self.cursor_responsiveness.record_arbitration_evidence(
            cycle.cursor_motion_sample_id,
            self.head.output_id,
            Some(cursor.desired_epoch()),
            now_ns,
            NativeCursorSchedulingPolicy::Auto,
            &self.head.cursor_output_arbitration,
            primary_state,
            Some(opportunity),
            disposition,
        );
        if disposition != super::frame::NativeCursorOutputDisposition::SubmitPlaneDelta {
            return Ok(false);
        }

        if let Some(primary) = ready_primary {
            let check_at = monotonic_now_ns()?;
            if !worker.optional_fixed_admission_fits(opportunity.target, opportunity.submit_window,
                crate::native_output::kms_worker::KmsServiceClass::CursorPlaneDelta,
                self.head.output_epoch.get(), check_at)
                || !crate::native_output::kms_worker::fixed_offer_can_admit_before(
                    opportunity.target, opportunity.submit_window, check_at, [primary.claim])
            { return Ok(false); }
        }
        let cursor_epoch = cursor.desired_epoch();
        let mut effective_cursor = Some(desired.clone());
        let validation_base = crate::native_output::kms_worker::KmsValidationBase::Presented {
            output_id: self.head.output_id,
            snapshot: self.head.presented_planes,
            output_generation: self.head.output_epoch.get(),
            crtc_id: self.head.target.crtc_id,
        };
        let cursor_pending_since_ns = self.head.cursor_output_arbitration.pending_since_ns();
        let decision = super::presentation_worker::present_cursor_for_presentation(
            true,
            Some(worker),
            &self.head.kms_backend,
            cursor,
            &mut self.head.cursor_timing,
            Some(desired),
            &mut self.head.atomic_commit_arbiter,
            &mut self.head.output_transactions,
            &mut self.presentation_trace,
            opportunity.target,
            Some(opportunity.submit_window),
            self.head.target.crtc_id,
            self.head.output_epoch.get(),
            super::planner::pacing_mode_for_target(Some(opportunity.target)),
            cursor_epoch,
            validation_base,
            &mut self.head.last_submitted_cursor_epoch,
            &mut self.head.cursor_output_arbitration,
            &mut self.head.frame_scheduler,
            now_ns,
            self.perf,
            false,
            &mut self.head.cursor_render_mode,
            &mut self.server,
            &mut effective_cursor,
            &mut self.queued_redraw_requested,
            &mut self.head.last_client_cursor_damage,
            &mut self.head.last_software_cursor_damage,
            None,
            None,
            None,
            &mut self.cursor_reveal_trace,
            self.head.confirmed_kms_presentation,
        )?;
        if decision.is_some() {
            if let Some(offer) = ready_primary.filter(|_| decision == Some(SchedulerDecision::WaitForPageFlip)) {
                self.head.ready_bypass_budget.consume(offer.key);
                if pre_ready_primary.is_some() {
                    self.perf.log("native.cursor_pre_ready_bypass", || vec![
                        NativePerfField::u64("frame_id", offer.key.frame_id),
                        NativePerfField::u64("cursor_epoch", cursor_epoch),
                    ]);
                } else {
                    worker.record_hol_ready_admission(true, offer.fence_pending);
                }
            }
            self.head
                .vrr_cadence
                .note_cursor_plane_delta_submitted(cursor_pending_since_ns);
            self.arm_runtime_deadline()?;
            return Ok(true);
        }
        // Admission can become unavailable between the lane snapshot and the
        // worker reservation. Back off until the next refresh while retaining
        // the original freshness deadline and pending cursor age.
        self.head
            .cursor_output_arbitration
            .set_retry_not_before(self.head.frame_scheduler.next_refresh_deadline_ns(now_ns));
        Ok(false)
    }

    fn queued_visual_work_deadline_due(&self, now_ns: u64) -> bool {
        let target = self
            .head
            .scheduled_presentation_target
            .or(self.head.render_latch_target);
        if self.head.frame_scheduler.visual_work_queued() {
            target.is_none_or(|target| target.render_start_deadline.get() <= now_ns)
        } else {
            self.queued_redraw_requested
        }
    }

    /// Refresh state of the primary the kernel holds, for the sync fast path.
    fn pending_primary_refresh(
        &self,
        reservation: crate::native_output::presentation::transaction::FramePresentationReservation,
    ) -> super::work_domains::PendingPrimaryRefresh {
        use super::work_domains::PendingPrimaryRefresh;
        let confirmed = &self.head.confirmed_kms_presentation;
        if reservation.variable().is_some() {
            return PendingPrimaryRefresh::Variable {
                policy_enabled: self.effective_head_vrr_policy() != VrrPolicy::Off,
                request_confirmed: confirmed
                    .vrr_request_confirmed_for(self.head.output_epoch.get()),
            };
        }
        let Some(target) = reservation.fixed_target() else {
            return PendingPrimaryRefresh::Deferred;
        };
        PendingPrimaryRefresh::Fixed {
            ordinary_vsync: confirmed.mode == OutputPresentationMode::Vsync,
            overlap_observed: self.head.adaptive_buffering.overlap_observed_for(target),
            direct_recovery_pending: self.head.direct_fallback_tracker.is_some()
                || self.head.scanout.direct_must_yield(),
        }
    }

    /// What a plan can move forward: the refresh targets it arms, the render
    /// lane, the KMS worker queue and the kernel. A plan that leaves all of
    /// them as they were decided nothing.
    #[allow(clippy::type_complexity)]
    fn presentation_progress(
        &self,
    ) -> (
        [Option<PresentationTarget>; 2],
        bool,
        Option<PageFlipToken>,
        Option<PageFlipToken>,
    ) {
        let arbiter = &self.head.atomic_commit_arbiter;
        (
            [
                self.head.scheduled_presentation_target,
                self.head.render_latch_target,
            ],
            self.head.pending_render_worker_identity.is_some(),
            arbiter.worker_queued_commit().map(|commit| commit.token),
            arbiter.kernel_submitted_commit().map(|commit| commit.token),
        )
    }

    /// A primary already owned by the kernel cannot accept another primary
    /// until its flip. If the only event was a submit acknowledgement or
    /// render-fence observation, and no independent demand exists, there is
    /// nothing for the full scene/presentation planner to decide. A fixed
    /// refresh also needs one earlier plan for the same target: that plan
    /// records the overlap evidence behind the triple-buffering credit.
    ///
    /// This does not bypass event settlement, pipeline validation in the
    /// tail wake planner, or any actual rendering/submission admission.
    fn settled_primary_sync_only(
        &mut self,
        cycle: &NativeCycleState,
        state: NativeRuntimeState,
        visual_work_created: bool,
        now_ns: u64,
    ) -> bool {
        if !super::work_domains::isolated_primary_sync_wake(&cycle.wakeup)
            || state.blocks_primary_sync_fast_path()
            || cycle.redraw_requested
            || cycle.frame_completed
            || cycle.frame_rendered
            || cycle.frame_submitted
            || cycle.pageflip_completed
            || visual_work_created
            || self.queued_redraw_requested
            || !self.shutdown.is_running()
            || !self.session.permits_output()
            || self.parked_head_count() != 0
            || self.head.pending_output_configuration.is_some()
            || self.head.render_worker_admission_stopped
            || self.head.pending_render_worker_completion.is_some()
            || self.head.scanout.render_worker_busy()
            || self.head.scanout.output_render_in_progress()
            || self.head.scanout.ready_frame_queued()
            || self.head.frame_scheduler.ready_frame_queued()
            || self.head.frame_scheduler.visual_work_queued()
            || self.head.frame_scheduler.protocol_work_queued()
            || self.head.frame_scheduler.worker_submission_queued()
            || self.head.atomic_commit_arbiter.worker_job_queued()
            || self.head.scheduled_presentation_target.is_some()
            || self.head.render_latch_target.is_some()
            || self.head.vrr_cadence.secondary_hold().held()
            || self.head.cursor_output_arbitration.pending()
            || self.head.cursor_render_mode.is_software()
            || self.server.client_cursor_request_active()
            || self.server.client_cursor_surface_active()
            || self.server.interaction_cursor_override_active()
            || self.server.wayland_pointer_dnd_cursor_active()
            || self.cursor_manager.next_animation_deadline().is_some()
            || self.cursor_manager.retired_generation_count() != 0
            || self.server.workspace_overview_active()
            || self.server.workspace_presentation_active()
            // Each plan refreshes the lead a client-led resize aims at.
            || self.server.client_led_resize_active()
        {
            return false;
        }
        let Some(swapchain) = self.head.scanout.explicit_output_swapchain() else {
            return false;
        };
        if swapchain.is_poisoned() || swapchain.has_suspended_ownership() {
            return false;
        }
        let (Some(pending), Some(kernel)) = (
            swapchain.pending_identity(),
            self.head.atomic_commit_arbiter.kernel_submitted_commit(),
        ) else {
            return false;
        };
        if !self
            .pending_primary_refresh(pending.frame.reservation)
            .planning_settled()
            || pending.frame.output_id != self.head.output_id
            || pending.frame.pool_generation != swapchain.pool_generation()
            || kernel.generation != self.head.output_epoch.get()
            || kernel.crtc_id != self.head.target.crtc_id
            || kernel.token != pending.token
            || self
                .head
                .frame_scheduler
                .pending_page_flip_token()
                .is_some_and(|token| token != pending.token.get())
            || self
                .head
                .frame_scheduler
                .page_flip_watchdog_deadline_ns()
                .is_some_and(|deadline| deadline <= now_ns)
            || kernel.watchdog_deadline_ns <= now_ns
            || !matches!(kernel.kind, AtomicCommitKind::CompositedPrimary {
                transaction_id, frame_id, framebuffer_id,
            } if transaction_id == pending.frame.transaction_id
                && frame_id == pending.frame.frame_id
                && framebuffer_id == pending.frame.framebuffer_id.get())
        {
            return false;
        }
        let Some(cursor) = self.head.atomic_cursor.as_ref() else {
            return false;
        };
        if cursor.desired_epoch() != self.head.last_submitted_cursor_epoch
            || !std::sync::Arc::ptr_eq(
                &self.cursor_image,
                &self
                    .cursor_manager
                    .active_image_for_shape(self.server.compositor_cursor_shape()),
            )
        {
            return false;
        }
        // This query also settles lifecycle no-visual-change work. Recheck
        // publication afterwards in case that settlement changed the scene.
        !self.server.has_unowned_frame_work()
            && self.head.last_rendered_scene_generation == self.server.scene_render_generation()
            && pending.frame.render_generation == self.server.render_generation()
            && !self
                .server
                .effect_frame_demand_snapshot()
                .continuous_visible
    }

    // Acquire/prepare uses only scene, capture and explicit sync readiness.
    // Leave callback, pacing and backend scans to the full classification.
    fn prepare_runtime_state(&self, cycle: &NativeCycleState, now_ns: u64) -> NativeRuntimeState {
        let visual_scene_debt = super::commit_timing::logical_scene_changed(
            self.head.last_rendered_scene_generation,
            self.server.scene_render_generation(),
        );
        NativeRuntimeState {
            scene_dirty: cycle.redraw_requested
                || self.server.has_pending_frame_prepare_work()
                || self.server.has_pending_gpu_screencopy()
                || self.head.scanout.has_staged_gpu_screencopy(),
            visual_scene_debt,
            visual_work_deadline_due: self.queued_visual_work_deadline_due(now_ns),
            screen_capture_pending: self.server.has_pending_screen_capture(),
            explicit_sync_service_due: cycle.wakeup.reasons.explicit_sync_acquire()
                || !cycle.wakeup.explicit_sync_acquire_tokens.is_empty()
                || self.server.has_pending_acquire_watch_changes()
                || (cycle.wakeup.reasons.timer()
                    && self
                        .acquire_watches
                        .next_fallback_deadline_ns()
                        .is_some_and(|deadline| deadline <= now_ns)),
            recovery_required: self.pending_session_recovery.is_some(),
            ..NativeRuntimeState::default()
        }
    }

    pub(super) fn native_runtime_state(&self, cycle: &NativeCycleState, now_ns: u64) -> NativeRuntimeState {
        let prepare = self.prepare_runtime_state(cycle, now_ns);
        NativeRuntimeState {
            callback_only_frame_work_pending: self
                .server
                .has_only_pending_surface_frame_callbacks(),
            cursor_only_due: self.head.cursor_output_arbitration.pending()
                && self.head.cursor_output_arbitration.due(now_ns),
            astrea_publication_due: cycle
                .wakeup
                .continuation
                .contains(NativeContinuationReason::AstreaPublication)
                || (cycle.wakeup.reasons.timer()
                    && self.server.has_pending_astrea_toplevel_publication()),
            commit_timing_planning_due: cycle
                .wakeup
                .continuation
                .contains(NativeContinuationReason::CommitTimingPlanning)
                || (cycle.wakeup.reasons.timer()
                    && self.server.has_pending_commit_timing_planning()),
            pacing_active: self.server.has_surface_pacing_work(),
            pacing_due: self.should_progress_surface_pacing(now_ns),
            xwayland_generation_changed: self.xwayland.reactor_registration_generation()
                != self.xwayland_reactor_generation,
            xwayland_backend_commands_pending: !cycle.shutdown_requested
                && self.xwayland.generation().is_some()
                && self.server.has_pending_xwayland_backend_commands(),
            shutdown_requested: cycle.shutdown_requested,
            input_backlog_pending: self.input_epoch.backlog_pending(),
            keyboard_repeat_due: !cycle.shutdown_requested
                && self.input_state.keyboard_repeat_due(now_ns),
            hot_corner_due: !cycle.shutdown_requested && self.input_state.hot_corner_due(now_ns),
            ..prepare
        }
    }

    pub(super) fn should_progress_surface_pacing(&self, now_ns: u64) -> bool {
        self.server.has_surface_pacing_readiness_pending()
            || self
                .server
                .next_surface_pacing_deadline_ns()
                .is_some_and(|deadline| deadline <= now_ns)
    }

    fn plan_pending_commit_timing(&mut self, now_ns: u64) {
        if !self.server.has_pending_commit_timing_planning() {
            return;
        }
        super::planner::plan_commit_timing_targets(
            &self.head.presentation_deadline,
            &mut self.server,
            MonotonicTimestampNs::new(now_ns),
        );
    }

    pub(super) fn run_native_cycle(&mut self) -> NativeResult<()> {
        oblivion_one::native::scheduling_qos::promote_current_reactor()?;
        while !self.shutdown.is_complete() {
            self.termination.set_phase(RuntimePhase::RuntimeCycle);
            oblivion_one::native::scheduling_qos::observe_rt_budget_event();
            oblivion_one::native::scheduling_qos::observe_rt_worker_budget_events();
            self.run_cycle()?;
        }
        oblivion_one::native::scheduling_qos::demote_current_reactor();
        self.termination.set_phase(RuntimePhase::Complete);
        native_shutdown_debug_log("shutdown_complete");
        Ok(())
    }

    fn run_cycle(&mut self) -> NativeResult<()> {
        let (mut cycle, mut parked_cycles) = self.wait_for_events_and_pageflips()?;
        if cycle.wakeup.reasons.night_shift_clock() {
            self.observe_greeter_night_shift_clock();
        }
        self.wake_dpms_if_needed()?;
        // Pageflip/worker ownership has just settled. Service color before
        // any new presentation or cursor admission can consume that boundary.
        if self.pending_night_shift.is_some() {
            if self.service_pending_night_shift()? { cycle.redraw_requested = true; }
            self.arm_runtime_deadline()?;
        }
        if self.greeter_night_shift.is_some() && self.session.permits_output()
            && !self.display_power.off() && self.shutdown.is_running() {
            let now_ns = monotonic_now_ns()?;
            if self.greeter_night_shift_ready(now_ns) {
                if self.service_greeter_night_shift(now_ns) { cycle.redraw_requested = true; }
                self.arm_runtime_deadline()?;
            }
        }
        if self.session.permits_output()&&self.shutdown.is_running()&&!self.display_power.off(){
            if self.server.service_login_reveal(Instant::now()){
                cycle.redraw_requested=true;
                self.queued_redraw_requested=true;
            }
        }
        #[cfg(feature = "wallpaper-runtime")]
        if cycle.wakeup.reasons.wallpaper_discovery() {
            if crate::egl_renderer::static_wallpaper::drain(){
                self.server.set_native_wallpaper_active(
                    crate::egl_renderer::static_wallpaper::paints_desktop());
                cycle.redraw_requested=true;
                self.queued_redraw_requested=true;
            }
            self.refresh_wallpaper_discovery();
        }
        // A worker completion returns ownership to the reactor before any
        // planner can admit work for this cycle. The planner below therefore
        // always sees the settled swapchain/transaction state and current
        // compositor state.
        self.settle_pending_render_worker_completion(&mut cycle)?;
        for (index, parked_cycle) in parked_cycles.iter_mut().enumerate() {
            self.with_parked_head(index, |runtime| {
                runtime.settle_pending_render_worker_completion(parked_cycle)
            })?;
        }
        self.settle_gpu_screencopy()?;
        let now_ns = monotonic_now_ns()?;
        if self
            .system_action_transport
            .next_deadline_ns()
            .is_some_and(|deadline| deadline <= now_ns)
        {
            cycle.wakeup.reasons.mark_system_action_transport();
        }
        self.service_system_action_transport(&cycle, now_ns);
        if cycle.wakeup.reasons.system_action_transport() {
            self.arm_runtime_deadline()?;
        }
        let slow_cycle_enabled = self.slow_cycle_trace.enabled();
        let mut render_attempted = false;
        if self.pointer_timing.enabled() {
            self.pointer_timing.record_next_reactor_wake(now_ns);
            self.pointer_timing.record_reactor_wake_return(now_ns);
        }
        let runtime_state = self.native_runtime_state(&cycle, now_ns);
        let work_domains = NativeWorkDomains::classify(&cycle.wakeup, &runtime_state);
        if slow_cycle_enabled {
            self.slow_cycle_trace
                .note_work_domains(work_domains.diagnostic_bits());
        }
        let operation_plan = work_domains.operation_plan();
        let wayland_client_work = work_domains.wayland_protocol;
        let xwayland_work = work_domains.xwayland;
        let work_decision = work_domains.decision();
        cycle.work_class = work_decision.work_class;
        {
            let metrics = self.resource_efficiency_mut();
            metrics.record_native_cycle();
            if cycle.wakeup.reasons.input() {
                metrics.record_input_ready();
            }
            metrics.record_work_decision(work_decision);
            super::resource_efficiency::note_wake_reasons(
                cycle.wakeup.reasons.bits(),
                work_decision.work_class == NativeWorkClass::NoOutputWork,
            );
            if operation_plan.service_input && !operation_plan.dispatch_wayland_read_side {
                metrics.record_input_only_cycle();
            }
            if operation_plan.dispatch_wayland_read_side {
                metrics.record_wayland_read_dispatch_cycle();
            }
        }
        if work_domains.only_controller_work()
            && !cycle.wakeup.reasons.wallpaper()
            && !cycle.wakeup.reasons.timer()
            && !self.dmabuf_gpu_release_registry.retry_due(now_ns)
        {
            if self.session.permits_output() && self.shutdown.is_running() {
                self.service_controller_work(&cycle)?;
            }
            self.finish_slow_cycle(&cycle, render_attempted)?;
            return Ok(());
        }
        if work_domains.only_system_action_transport_work() && !cycle.wakeup.reasons.wallpaper() {
            self.arm_runtime_deadline()?;
            self.finish_slow_cycle(&cycle, render_attempted)?;
            return Ok(());
        }
        self.service_due_dmabuf_release_retry(now_ns)?;
        self.server.set_commit_debug_pageflip_pending(
            self.head.scanout.page_flip_pending()
                || self.head.atomic_commit_arbiter.atomic_commit_pending(),
        );
        let mut signal_shutdown_requested = false;
        if work_domains.children || self.shutdown.state() == ShutdownState::StoppingChildren {
            let signal_poll_error = self.process_supervisor.poll_runtime_signals().err();
            if let Some(signal) = self.process_supervisor.take_termination_signal()
                && self.shutdown.is_running()
            {
                self.termination.record_signal_shutdown(signal.as_str());
                if let Err(error) = self.request_native_shutdown_before_child_processing() {
                    if let Some(signal_poll_error) = signal_poll_error {
                        self.termination.record_cleanup_error(&signal_poll_error);
                    }
                    return Err(error);
                }
                signal_shutdown_requested = true;
            }
            if let Some(error) = signal_poll_error {
                return Err(error.into());
            }
            self.reap_supervised_children(&cycle)?;
            if self.server.greeter_mode() && !self.shutdown.is_running() {signal_shutdown_requested=true;}
        }
        if signal_shutdown_requested {
            if !self.server.has_pending_screen_capture()
                && !self.server.has_pending_process_launches()
            {
                self.advance_shutdown_lifecycle_without_cycle()?;
            }
            self.finish_slow_cycle(&cycle, render_attempted)?;
            return Ok(());
        }
        self.sync_xwayland_selection_metadata()?;
        self.sync_xwayland_dnd()?;
        if work_domains.xwayland {
            let slow_phase_started_at_ns = slow_cycle_enabled.then(monotonic_now_ns).transpose()?;
            let xwm_drain_started = Instant::now();
            self.dispatch_xwayland_events(&cycle.wakeup)?;
            self.sync_xwayland_selection_metadata()?;
            self.sync_xwayland_dnd()?;
            self.service_xwayland_proxy_selection_data_requests()?;
            self.note_timing_scope("xwm_dispatch", xwm_drain_started.elapsed());
            if self.xwayland.generation().is_some() {
                self.attach_xwayland_private_client()?;
            } else {
                self.revoke_xwayland_private_client();
            }
            self.sync_xwayland_reactor_sources()?;
            if let Some(start_ns) = slow_phase_started_at_ns {
                self.slow_cycle_trace.record_phase(
                    SlowCyclePhase::XwaylandReactor,
                    start_ns,
                    monotonic_now_ns()?,
                );
            }
        }
        if cycle.wakeup.reasons.timer()
            || cycle
                .wakeup
                .continuation
                .contains(NativeContinuationReason::ControlTimeout)
        {
            oblivion_one::application_scope::poll_status();
            let slow_phase_started_at_ns = slow_cycle_enabled.then(monotonic_now_ns).transpose()?;
            self.control_server.expire_idle_clients(
                &mut self.event_loop,
                monotonic_now_ns()?,
                oblivion_one::native::control::MAX_CONTROL_OPERATIONS_PER_CYCLE,
            );
            self.xwayland
                .handle_deadline(monotonic_now_ns()?, &mut self.process_supervisor)?;
            self.sync_xwayland_selection_metadata()?;
            self.sync_xwayland_dnd()?;
            if self.xwayland.generation().is_none() {
                self.revoke_xwayland_private_client();
            }
            self.sync_xwayland_reactor_sources()?;
            if let Some(start_ns) = slow_phase_started_at_ns {
                self.slow_cycle_trace.record_phase(
                    SlowCyclePhase::TimerDeadline,
                    start_ns,
                    monotonic_now_ns()?,
                );
            }
        }
        if !screen_capture_delivery_is_allowed(
            self.shutdown.is_running(),
            self.session.permits_output(),
        ) && self.server.has_pending_screen_capture()
        {
            self.fail_pending_screen_captures("session_inactive");
            if self.server.has_pending_screen_capture() {
                self.finish_slow_cycle(&cycle, render_attempted)?;
                return Ok(());
            }
        }
        self.advance_shutdown_lifecycle(&cycle)?;
        self.wake_dpms_if_needed()?;
        self.sync_xwayland_selection_metadata()?;
        self.sync_xwayland_dnd()?;
        if cycle.wakeup.reasons.drm_hotplug() {
            self.service_drm_hotplug()?;
        }
        if self.display_power.off() && self.session.permits_output() && self.shutdown.is_running(){
            // Unlike a suspended seat, the DRM fd and acquire watches remain
            // live. Drain protocol, sync and housekeeping without rendering.
            if cycle.wakeup.reasons.wayland_listener() || cycle.wakeup.reasons.wayland_clients(){
                NativeSessionIo::progress_wayland(self)?;
            }
            if cycle.wakeup.reasons.input() || self.input_epoch.backlog_pending(){
                // At most one bounded semantic input chunk per wake.
                // Keep the continuation if libinput has an internal backlog.
                let continuation=self.input_epoch.backlog_pending();
                self.input_epoch.begin(continuation);
                if continuation||self.input_devices.begin_semantic_epoch(){
                    self.input_devices.drain_epoch_chunk_into(&mut self.input_batch);
                }else{
                    self.input_batch.reset();
                }
                let recovery_vt=self.display_power.recovery_vt(&self.input_batch.raw);
                // The input that wakes the panel is not forwarded.
                if self.input_batch.raw.iter().copied().any(NativeHardwareInputEvent::is_meaningful_user_activity){
                    self.server.notify_user_activity();
                }
                self.input_epoch.finish(self.input_batch.budget_exhausted);
                let _=self.input_epoch.take_deferred_wayland_progression();
                self.input_batch.reset();
                if let Some(vt)=recovery_vt{
                    self.request_native_vt_switch(vt)?;
                    if !self.session.permits_output(){
                        self.arm_suspended_deadline()?;
                        self.finish_slow_cycle(&cycle,render_attempted)?;
                        return Ok(());
                    }
                }
            }
            if work_domains.controller {self.service_controller_work(&cycle)?;}
            self.process_acquire_and_prepare(&cycle, true)?;
            self.server.progress_surface_pacing(monotonic_now_ns()?)?;
            if self.server.has_pending_astrea_toplevel_publication(){
                self.server.service_pending_astrea_toplevel_updates();
            }
            self.server.flush_wayland_clients()?;
            self.service_control_events(&cycle.wakeup)?;
            self.service_cursor_io_completions(&cycle.wakeup)?;
            self.service_keyboard_persistence_completions(&cycle.wakeup)?;
            self.service_output_persistence_completions(&cycle.wakeup)?;
            self.fail_pending_screen_captures("display_power_off");
            self.wake_dpms_if_needed()?;
            self.arm_runtime_deadline()?;
            self.finish_slow_cycle(&cycle,render_attempted)?;
            return Ok(());
        }
        if !self.session.permits_output() {
            if work_domains.wayland_dispatch
                || work_domains.astrea_publication
                || work_domains.commit_timing_planning
                || work_domains.presentation
                || work_domains.surface_pacing
                || work_domains.explicit_sync
                || work_domains.screen_capture
            {
                self.dispatch_suspended_sources(&cycle)?;
            }
            work_domains.service_surface_pacing_if_due(|| -> NativeResult<bool> {
                self.resource_efficiency_mut()
                    .record_surface_pacing_service_run();
                self.server
                    .progress_surface_pacing(monotonic_now_ns()?)
                    .map_err(Into::into)
            })?;
            if !self.shutdown.is_running() {
                self.fail_pending_screen_captures("session_inactive");
                self.quiesce_control_server()?;
                self.finish_slow_cycle(&cycle, render_attempted)?;
                return Ok(());
            }
            if work_domains.control {
                self.service_control_events(&cycle.wakeup)?;
            }
            if work_domains.cursor {
                self.service_cursor_io_completions(&cycle.wakeup)?;
            }
            self.service_keyboard_persistence_completions(&cycle.wakeup)?;
            self.service_output_persistence_completions(&cycle.wakeup)?;
            self.reconcile_dmem_foreground();
            self.arm_suspended_deadline()?;
            self.fail_pending_screen_captures("session_inactive");
            self.finish_slow_cycle(&cycle, render_attempted)?;
            return Ok(());
        }
        if !self.shutdown.is_running() {
            self.quiesce_control_server()?;
            self.finish_slow_cycle(&cycle, render_attempted)?;
            return Ok(());
        }
        if operation_plan.service_controller {
            self.service_controller_work(&cycle)?;
        }
        let slow_wayland_phase_started_at_ns = (slow_cycle_enabled
            && (work_domains.wayland_dispatch || work_domains.input))
            .then(monotonic_now_ns)
            .transpose()?;
        let wayland_dispatch_started = Instant::now();
        let dispatch_outcome =
            if operation_plan.dispatch_wayland_read_side || operation_plan.service_input {
                self.dispatch_wayland_and_input(
                    &mut cycle,
                    operation_plan.service_input,
                    operation_plan.service_hardware_input,
                    operation_plan.service_keyboard_repeat,
                    operation_plan.service_hot_corner,
                    operation_plan.dispatch_wayland_read_side,
                )?
            } else {
                NativeWaylandInputDispatchOutcome::default()
            };
        self.sync_xwayland_selection_metadata()?;
        self.sync_xwayland_dnd()?;
        self.submit_xwayland_selection_data_requests()?;
        if let Some(vt) = dispatch_outcome.vt_switch_requested {
            self.request_native_vt_switch(vt)?;
            if !self.session.permits_output() {
                self.fail_pending_screen_captures("session_inactive");
                self.quiesce_control_server()?;
                self.finish_slow_cycle(&cycle, render_attempted)?;
                return Ok(());
            }
        }
        let mut routing_guard = NativeInputTransitionLatencyGuard::default();
        if let Some(transition) = dispatch_outcome.routing_transition {
            routing_guard.arm(transition);
        }
        let mut wayland_pacing_readiness_changed = dispatch_outcome.pacing_readiness_changed;
        wayland_pacing_readiness_changed |= self.service_input_at_routing_guard_checkpoint(
            &mut routing_guard,
            &mut cycle,
            NativeInputRoutingGuardCheckpoint::AfterTransition,
        )?;
        if work_domains.commit_timing_planning
            || (work_domains.wayland_dispatch && self.server.has_pending_commit_timing_planning())
        {
            self.plan_pending_commit_timing(now_ns);
        }
        if work_domains.astrea_publication && !work_domains.wayland_dispatch {
            self.server.service_pending_astrea_toplevel_updates();
            self.server.flush_wayland_clients()?;
            self.resource_efficiency_mut().record_client_flush();
        }
        let pacing_visual_work = if work_domains
            .should_service_surface_pacing_after_wayland(wayland_pacing_readiness_changed)
        {
            let _ = self.service_input_at_routing_guard_checkpoint(
                &mut routing_guard,
                &mut cycle,
                NativeInputRoutingGuardCheckpoint::BeforeSurfacePacing,
            )?;
            let phase_started_at_ns = self
                .pointer_timing
                .enabled()
                .then(monotonic_now_ns)
                .transpose()?;
            self.resource_efficiency_mut()
                .record_surface_pacing_service_run();
            if let Some(worker) = self.head.kms_commit_worker.as_ref() { worker.revoke_cursor_motion(); }
            let result = self.server.progress_surface_pacing(monotonic_now_ns()?);
            let pacing_visual_work = result?;
            if let Some(start_ns) = phase_started_at_ns {
                self.pointer_timing.record_phase(
                    NativePointerTimingPhase::SurfacePacing,
                    start_ns,
                    monotonic_now_ns()?,
                );
            }
            pacing_visual_work
        } else {
            false
        };
        cycle.redraw_requested |= pacing_visual_work;
        // Re-evaluate after Wayland dispatch too: a client can hide its cursor
        // or enter fullscreen without any pointer motion.
        if self.cursor_manager.cursor_magnifier_engaged()
            && (self.server.client_cursor_suppresses_shake()
                || self.input_state.pointer_constraint != NativePointerConstraintState::None)
        {
            self.cursor_manager.interrupt_cursor_shake();
        }
        // An animated theme cursor advances on its own frame deadline; the
        // presentation step swaps in the next frame image.
        cycle.redraw_requested |= self
            .cursor_manager
            .animation_frame_due(std::time::Instant::now());
        if let Some(engaged) = self.cursor_manager.sync_cursor_magnifier_engagement() {
            self.server.set_cursor_magnifier_active(engaged);
            cycle.redraw_requested = true;
        }
        let post_service_state = self.native_runtime_state(&cycle, monotonic_now_ns()?);
        cycle.work_class =
            NativeWorkDomains::from_wakeup(&cycle.wakeup, &post_service_state).work_class;
        if work_domains.wayland_dispatch {
            self.note_timing_scope("wayland_dispatch", wayland_dispatch_started.elapsed());
        } else if work_domains.input {
            self.note_timing_scope("input_dispatch", wayland_dispatch_started.elapsed());
        }
        if let Some(start_ns) = slow_wayland_phase_started_at_ns {
            self.slow_cycle_trace.record_phase(
                SlowCyclePhase::WaylandInput,
                start_ns,
                monotonic_now_ns()?,
            );
        }
        let slow_cursor_phase_started_at_ns = (slow_cycle_enabled
            && (work_domains.control || work_domains.cursor))
            .then(monotonic_now_ns)
            .transpose()?;
        let cursor_control_started_at_ns = (self.pointer_timing.enabled()
            && (work_domains.control || work_domains.cursor))
            .then(monotonic_now_ns)
            .transpose()?;
        if work_domains.control || work_domains.cursor {
            let _ = self.service_input_at_routing_guard_checkpoint(
                &mut routing_guard,
                &mut cycle,
                NativeInputRoutingGuardCheckpoint::BeforeCursorAndControl,
            )?;
        }
        if work_domains.control {
            if let Some(worker) = self.head.kms_commit_worker.as_ref() { worker.revoke_cursor_motion(); }
            self.service_control_events(&cycle.wakeup)?;
        }
        if work_domains.cursor {
            if let Some(worker) = self.head.kms_commit_worker.as_ref() { worker.revoke_cursor_motion(); }
            self.service_cursor_io_completions(&cycle.wakeup)?;
        }
        self.service_keyboard_persistence_completions(&cycle.wakeup)?;
        self.service_output_persistence_completions(&cycle.wakeup)?;
        let output_configuration_cycle = output_configuration_cycle_is_due(
            self.head.pending_output_configuration.is_some(),
            self.head
                .output_configuration_transactions
                .deadline_ns()
                .is_some_and(|deadline| deadline <= monotonic_now_ns().unwrap_or(0)),
            self.output_persistence_compensation_required,
            self.head
                .output_reconfiguration_rearm_retry_deadline_ns
                .is_some_and(|deadline| deadline <= monotonic_now_ns().unwrap_or(0)),
        );
        if output_configuration_cycle {
            let now_ns = monotonic_now_ns()?;
            if let Some(worker) = self.head.kms_commit_worker.as_ref() { worker.revoke_cursor_motion(); }
            if self.advance_output_configuration(now_ns)?
                == super::output_configuration::OutputConfigurationAdvance::Waiting
            {
                self.report_stalled_output_configuration(now_ns);
            }
        }
        if let Some(start_ns) = cursor_control_started_at_ns {
            self.pointer_timing.record_phase(
                NativePointerTimingPhase::CursorAndControl,
                start_ns,
                monotonic_now_ns()?,
            );
        }
        if let Some(start_ns) = slow_cursor_phase_started_at_ns {
            self.slow_cycle_trace.record_phase(
                SlowCyclePhase::CursorControl,
                start_ns,
                monotonic_now_ns()?,
            );
        }
        let xwayland_scene_work =
            !self.xwayland.is_satellite() && (wayland_client_work || xwayland_work);
        if xwayland_scene_work {
            let _ = self.service_input_at_routing_guard_checkpoint(
                &mut routing_guard,
                &mut cycle,
                NativeInputRoutingGuardCheckpoint::BeforeXwaylandScene,
            )?;
        }
        if xwayland_scene_work {
            let slow_phase_started_at_ns = slow_cycle_enabled.then(monotonic_now_ns).transpose()?;
            let phase_started_at_ns = self
                .pointer_timing
                .enabled()
                .then(monotonic_now_ns)
                .transpose()?;
            if let Some(worker) = self.head.kms_commit_worker.as_ref() { worker.revoke_cursor_motion(); }
            self.dispatch_xwayland_client_disconnects()?;
            self.dispatch_xwayland_shell_binds()?;
            self.initialize_managed_xwayland()?;
            cycle.redraw_requested |= self.dispatch_xwayland_scene_batch()?;
            self.sync_xwayland_reactor_sources()?;
            if let Some(start_ns) = phase_started_at_ns {
                self.pointer_timing.record_phase(
                    NativePointerTimingPhase::XwaylandScene,
                    start_ns,
                    monotonic_now_ns()?,
                );
            }
            if let Some(start_ns) = slow_phase_started_at_ns {
                self.slow_cycle_trace.record_phase(
                    SlowCyclePhase::XwaylandScene,
                    start_ns,
                    monotonic_now_ns()?,
                );
            }
        }
        if cycle.shutdown_requested {
            self.request_native_shutdown()?;
        }
        self.reconcile_dmem_foreground();
        if !self.shutdown.is_running() || !self.session.permits_output() {
            if !self.shutdown.is_running() {
                self.quiesce_control_server()?;
            }
            self.finish_slow_cycle(&cycle, render_attempted)?;
            return Ok(());
        }
        if output_configuration_cycle || self.head.pending_output_configuration.is_some() {
            self.arm_runtime_deadline()?;
            self.finish_slow_cycle(&cycle, render_attempted)?;
            return Ok(());
        }
        if work_domains.wayland_dispatch
            || work_domains.control
            || xwayland_scene_work
            || cycle.wakeup.continuation.contains(
                oblivion_one::native::event_loop::NativeContinuationReason::ProcessLaunchBacklog,
            )
        {
            let launch_backlog_pending = if !self.shutdown.is_running() {
                self.fail_pending_process_launches_for_shutdown()
            } else {
                drain_pending_process_launches_with_xwayland_environment_and_cursor(
                    &mut self.server,
                    &mut self.process_supervisor,
                    &mut self.astrea_launch_tracker,
                    self.effective_app_gpu_policy,
                    self.perf,
                    &mut self.pending_launches,
                    self.xwayland.normal_app_environment(),
                    Some(self.cursor_manager.desired_configuration()),
                )
            };
            if process_launch_backlog_needs_immediate_continuation(
                launch_backlog_pending,
                self.shutdown.is_running(),
            ) {
                self.event_loop.request_continuation(
                    oblivion_one::native::event_loop::NativeContinuationReason::ProcessLaunchBacklog,
                )?;
            }
        }
        let commit_timing_planning_generation_before_prepare =
            self.server.commit_timing_planning_generation();
        let prepare_operation_plan = NativeWorkDomains::classify(
            &cycle.wakeup,
            &self.prepare_runtime_state(&cycle, monotonic_now_ns()?),
        )
        .operation_plan();
        if prepare_operation_plan.service_acquire_and_prepare {
            let _ = self.service_input_at_routing_guard_checkpoint(
                &mut routing_guard,
                &mut cycle,
                NativeInputRoutingGuardCheckpoint::BeforeAcquirePrepare,
            )?;
            if !self.service_overlay_cursor_fusion()? {
                let _ = self.service_matured_auto_cursor_before_prepare(&cycle)?;
            }
        } else {
            // A matured hardware cursor can bypass an unadmitted READY
            // carrier even when no scene acquire/prepare is requested.
            if !self.service_overlay_cursor_fusion()?
                && (self.head.scanout.ready_frame_queued()
                    || (pre_ready_cursor_bypass_enabled() && self.head.scanout.output_render_in_progress()))
                && self.head.cursor_output_arbitration.pending()
            {
                let _ = self.service_matured_auto_cursor_before_prepare(&cycle)?;
            }
        }
        if !self.output_draining() && !cycle.redraw_requested && !cycle.frame_submitted && !cycle.frame_rendered {
            let _ = self.service_idle_overlay_retirement()?;
        }
        let prepare_outcome = if prepare_operation_plan.service_acquire_and_prepare {
            let slow_phase_started_at_ns = slow_cycle_enabled.then(monotonic_now_ns).transpose()?;
            let phase_started_at_ns = self
                .pointer_timing
                .enabled()
                .then(monotonic_now_ns)
                .transpose()?;
            self.resource_efficiency_mut().record_acquire_prepare_run();
            if prepare_operation_plan.explicit_sync_service {
                self.resource_efficiency_mut()
                    .record_explicit_sync_service_run();
            }
            let prepare_started = Instant::now();
            let outcome = self.process_acquire_and_prepare(
                &cycle,
                prepare_operation_plan.explicit_sync_service,
            )?;
            self.note_timing_scope("prepare_frame", prepare_started.elapsed());
            if let Some(start_ns) = phase_started_at_ns {
                self.pointer_timing.record_phase(
                    NativePointerTimingPhase::AcquirePrepare,
                    start_ns,
                    monotonic_now_ns()?,
                );
            }
            if let Some(start_ns) = slow_phase_started_at_ns {
                self.slow_cycle_trace.record_phase(
                    SlowCyclePhase::AcquirePrepare,
                    start_ns,
                    monotonic_now_ns()?,
                );
            }
            outcome
        } else {
            self.resource_efficiency_mut().record_acquire_prepare_skip();
            AcquirePrepareOutcome::default()
        };
        if prepare_outcome.frame_prepare_ran {
            self.resource_efficiency_mut().record_frame_prepare_run();
        }
        if self.server.commit_timing_planning_generation()
            != commit_timing_planning_generation_before_prepare
            && self.server.has_pending_commit_timing_planning()
        {
            self.resource_efficiency_mut()
                .record_commit_timing_planning_replan();
            self.plan_pending_commit_timing(monotonic_now_ns()?);
        }
        if !self.shutdown.is_running() || !self.session.permits_output() {
            if !self.session.permits_output() {
                self.fail_pending_screen_captures("session_inactive");
            }
            self.finish_slow_cycle(&cycle, render_attempted)?;
            return Ok(());
        }
        let capture_now_ns = monotonic_now_ns()?;
        if self.server.has_pending_screen_capture() {
            self.head.capture_wait_since_ns.get_or_insert(capture_now_ns);
        } else {
            self.head.capture_wait_since_ns = None;
        }
        let capture_before_presentation = !self.head.scanout.render_worker_active()
            || capture_fairness_due(
                self.head.capture_wait_since_ns,
                capture_now_ns,
                self.head.scanout.render_worker_busy(),
            );
        if capture_before_presentation {
            if self.server.has_pending_screen_capture() {
                // Capture resolves and clones the whole scene on the reactor
                // and is the heaviest tail phase while a client records. Go
                // through the standing path directly: the armed guard's
                // budget has no room for a seventh point.
                let _ = self.service_standing_input_checkpoint(
                    &mut routing_guard,
                    &mut cycle,
                    NativeInputRoutingGuardCheckpoint::BeforeCaptureBacklog,
                )?;
            }
            self.service_capture_backlog(prepare_operation_plan)?;
        }
        self.stage_gpu_screencopy_requests(&mut cycle)?;
        self.release_superseded_dmabufs_at_last_use();
        let wallpaper_changed = self.service_wallpaper_tick(
            monotonic_now_ns()?,
            cycle.redraw_requested || prepare_outcome.visual_work_created,
        );
        cycle.redraw_requested |= wallpaper_changed;
        // These edges both admit presentation and exclude a sync-only wait.
        // Otherwise re-sample after prepare, including asynchronous publications.
        let explicit_demand = super::work_domains::NativeCycleOperationPlan::requires_presentation(
            cycle.redraw_requested,
            cycle.frame_completed,
            prepare_outcome.visual_work_created,
        );
        let (presentation_requested, settled_sync_only) = if explicit_demand {
            (true, false)
        } else {
            let now = monotonic_now_ns()?;
            let state = self.native_runtime_state(&cycle, now);
            let requested = NativeWorkDomains::classify(&cycle.wakeup, &state)
                .operation_plan()
                .presentation_admitted(false, false, false);
            let settled = requested
                && !routing_guard.armed()
                && self.settled_primary_sync_only(&cycle, state, false, now);
            (requested, settled)
        };
        let output_draining = self.output_draining();
        if output_draining {
            // Preserve the latest scene debt while physical ownership drains.
            self.queued_redraw_requested |= cycle.redraw_requested
                || prepare_outcome.visual_work_created;
        }
        let presentation_work = presentation_requested && !settled_sync_only && !output_draining;
        if settled_sync_only {
            self.resource_efficiency_mut()
                .record_presentation_sync_fast_path();
            if self.head.frame_pacing.trace_active() {
                self.head.frame_pacing.log(
                    "presentation_sync_fast_path",
                    vec![PacingField::u64(
                        "wake_mask",
                        u64::from(cycle.wakeup.reasons.bits()),
                    )],
                );
            }
            self.update_cycle_metrics(&cycle, SchedulerDecision::WaitForPageFlip)?;
            self.perf.log("native.presentation_sync_fast_path", || {
                vec![NativePerfField::u64(
                    "wake_mask",
                    u64::from(cycle.wakeup.reasons.bits()),
                )]
            });
        }
        cycle.presentation_admitted = presentation_work;
        if presentation_work {
            let _ = self.service_input_at_routing_guard_checkpoint(
                &mut routing_guard,
                &mut cycle,
                NativeInputRoutingGuardCheckpoint::BeforePresentation,
            )?;
        }
        if presentation_work {
            let _ = self.service_overlay_cursor_fusion()?;
        }
        let overlay_refresh_queued = presentation_work && !wallpaper_changed
            && !routing_guard.armed() && self.service_overlay_refresh()?;
        if overlay_refresh_queued {
            cycle.frame_submitted = true;
        } else if presentation_work && self.head.scene_history.overlay_scene_pending() {
            self.queued_redraw_requested |= cycle.redraw_requested;
        } else if presentation_work {
            render_attempted = true;
            let phase_started_at_ns = self
                .pointer_timing
                .enabled()
                .then(monotonic_now_ns)
                .transpose()?;
            let render_started = Instant::now();
            self.resource_efficiency_mut()
                .record_presentation_planning_run();
            // A render-worker completion settled earlier in this cycle has
            // already set these flags; only a change belongs to the plan.
            let flags_before = (cycle.frame_rendered, cycle.frame_submitted);
            let progress_before = self.presentation_progress();
            let reuse_mode = plan_reuse_mode();
            let reuse_key = if reuse_mode == PlanReuseMode::Off {
                None
            } else {
                let key = self.plan_reuse_key(&cycle, monotonic_now_ns()?);
                if key.is_none() {
                    self.head.plan_memo.note_ineligible();
                }
                key
            };
            let reuse = reuse_key
                .as_ref()
                .and_then(|key| self.head.plan_memo.admit(key));
            let reused = reuse.is_some() && !self.head.plan_memo.audit_due(reuse_mode);
            if reused {
                // The lane owner's completion plans in full. Other work in
                // this cycle may still have moved the reactor deadline.
                self.arm_runtime_deadline()?;
            } else {
                self.render_present_and_update_metrics(&mut cycle)?;
            }
            let plan_was_idle = (cycle.frame_rendered, cycle.frame_submitted) == flags_before
                && self.presentation_progress() == progress_before;
            if !reused {
                if let Some((key, reuse)) = reuse_key.as_ref().zip(reuse) {
                    self.settle_plan_audit(key, plan_was_idle, reuse);
                }
                let known = if reuse_mode != PlanReuseMode::Off && plan_was_idle {
                    self.plan_key()
                } else {
                    None
                };
                self.head.plan_memo.remember(known);
            }
            self.settle_gpu_screencopy()?;
            let metrics = self.resource_efficiency_mut();
            match cycle.work_class {
                NativeWorkClass::PrimaryScene => {
                    if cycle.frame_rendered {
                        metrics.record_primary_scene_render();
                    }
                    if cycle.frame_submitted {
                        metrics.record_primary_scene_submit();
                    }
                }
                NativeWorkClass::CursorOnly if cycle.frame_submitted => {
                    metrics.record_cursor_only_submit();
                }
                NativeWorkClass::NoOutputWork | NativeWorkClass::ProtocolOnly => {}
                NativeWorkClass::CursorOnly => {}
            }
            let elapsed = render_started.elapsed();
            self.note_timing_scope("egl_draw", elapsed);
            if plan_was_idle && !reused {
                self.note_timing_scope("presentation_plan_idle", elapsed);
            }
            self.perf.log("native.presentation_plan", || {
                vec![
                    NativePerfField::u64("wake_mask", u64::from(cycle.wakeup.reasons.bits())),
                    NativePerfField::bool("explicit_demand", explicit_demand),
                    NativePerfField::bool("rendered", cycle.frame_rendered),
                    NativePerfField::bool("submitted", cycle.frame_submitted),
                    NativePerfField::u64("elapsed_ns", elapsed.as_nanos() as u64),
                ]
            });
            if let Some(start_ns) = phase_started_at_ns {
                self.pointer_timing.record_phase(
                    NativePointerTimingPhase::RenderPresentKms,
                    start_ns,
                    monotonic_now_ns()?,
                );
            }
        } else {
            self.resource_efficiency_mut()
                .record_presentation_planning_skip();
        }
        let parked_presentation_work = self.present_parked_heads(
            &mut parked_cycles,
            &cycle,
            prepare_outcome.visual_work_created,
        )?;
        let presentation_work = presentation_work || parked_presentation_work;
        if !capture_before_presentation && self.server.has_pending_screen_capture() {
            self.service_cursor_gpu_schedule(true)?;
            if self.render_auxiliary_window(
                super::scene_liveness::RenderAuxiliaryClass::Capture, monotonic_now_ns()?, false,
            ) {
                self.service_capture_backlog(prepare_operation_plan)?;
            }
            // Otherwise the already admitted frame/target owns the next wake.
            // Do not request an immediate capture continuation while blocked.
        }
        let (mut visual_scene_debt, mut cursor_temporal_work) = self.head_cycle_tail_wake_work()?;
        for index in 0..self.parked_head_count() {
            let (debt, cursor) =
                self.with_parked_head(index, |runtime| runtime.head_cycle_tail_wake_work())?;
            visual_scene_debt |= debt;
            cursor_temporal_work |= cursor;
        }
        #[cfg(feature = "wallpaper-runtime")]
        let wallpaper_pointer_pending =
            crate::egl_renderer::wallpaper::has_active_pointer_sessions()
                && (self.head.wallpaper_pointer_next_ns.is_some()
                    || self
                        .parked_heads
                        .iter()
                        .any(|head| head.wallpaper_pointer_next_ns.is_some()));
        #[cfg(not(feature = "wallpaper-runtime"))]
        let wallpaper_pointer_pending = false;
        if super::wake_plan::cycle_tail_requires_runtime_wake_plan(
            presentation_work || settled_sync_only,
            self.input_epoch.backlog_pending(),
            visual_scene_debt,
            cursor_temporal_work,
        ) || self.server.has_pending_resize_configure_lead()
            || cycle.wakeup.reasons.wallpaper()
            || wallpaper_pointer_pending
            || (cycle.wakeup.reasons.timer()
                && (self.head.wallpaper_next_tick_ns.is_some()
                    || self
                        .parked_heads
                        .iter()
                        .any(|head| head.wallpaper_next_tick_ns.is_some())))
        {
            self.arm_runtime_deadline()?;
        }
        if !cycle.shutdown_requested
            && self.xwayland.generation().is_some()
            && self.server.has_pending_xwayland_backend_commands()
        {
            self.request_native_continuation(
                oblivion_one::native::event_loop::NativeContinuationReason::XwaylandContinuation,
            )?;
        }
        cycle.fast_path_completed = !prepare_outcome.acquire_service_ran && !presentation_work;
        if self.pointer_timing.enabled() {
            self.pointer_timing.record_cycle_return(monotonic_now_ns()?);
        }
        self.finish_slow_cycle(&cycle, render_attempted)?;
        Ok(())
    }

    /// Per head: whether the cycle tail must arm a wake for scene debt this
    /// head has not rendered yet, or for its cursor temporal work.
    fn head_cycle_tail_wake_work(&self) -> NativeResult<(bool, bool)> {
        let visual_scene_debt = super::commit_timing::logical_scene_changed(
            self.head.last_rendered_scene_generation,
            self.server.scene_render_generation(),
        );
        let cursor_temporal_work = self
            .head
            .cursor_output_arbitration
            .has_future_wake_requirement(
                monotonic_now_ns()?,
                self.head.kms_commit_worker_transport,
            );
        Ok((visual_scene_debt, cursor_temporal_work))
    }

    /// Runs presentation planning for each parked head with the scene work
    /// the global phase produced. Returns whether any head was admitted.
    fn present_parked_heads(
        &mut self,
        parked_cycles: &mut [NativeCycleState],
        primary_cycle: &NativeCycleState,
        visual_work_created: bool,
    ) -> NativeResult<bool> {
        let mut admitted = false;
        for (index, parked_cycle) in parked_cycles.iter_mut().enumerate() {
            parked_cycle.redraw_requested |= primary_cycle.redraw_requested;
            parked_cycle.shutdown_requested |= primary_cycle.shutdown_requested;
            admitted |= self.with_parked_head(index, |runtime| -> NativeResult<bool> {
                let now = monotonic_now_ns()?;
                let wallpaper_changed = runtime.service_wallpaper_tick(
                    now, parked_cycle.redraw_requested || visual_work_created,
                );
                parked_cycle.redraw_requested |= wallpaper_changed;
                let state = runtime.native_runtime_state(parked_cycle, now);
                let domains = NativeWorkDomains::classify(&parked_cycle.wakeup, &state);
                parked_cycle.work_class = domains.decision().work_class;
                let work = domains
                    .operation_plan()
                    .presentation_admitted(
                        parked_cycle.redraw_requested,
                        parked_cycle.frame_completed,
                        visual_work_created,
                    );
                parked_cycle.presentation_admitted = work;
                if work {
                    runtime.render_present_and_update_metrics(parked_cycle)?;
                }
                static PARKED_PRESENTS: std::sync::atomic::AtomicU64 =
                    std::sync::atomic::AtomicU64::new(0);
                let logged = PARKED_PRESENTS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                if logged < 60 || logged % 1200 == 0 {
                    println!(
                        "native output head present: output={:?} admitted={} redraw={} frame_index={}",
                        runtime.head.output_id,
                        work,
                        parked_cycle.redraw_requested,
                        runtime.head.frame_index,
                    );
                }
                Ok(work)
            })?;
        }
        Ok(admitted)
    }

    fn finish_slow_cycle(
        &mut self,
        cycle: &NativeCycleState,
        render_attempted: bool,
    ) -> NativeResult<()> {
        let maintenance_now = std::time::Instant::now();
        if self.display_power.off(){
            // Controller-only cycles end here without reaching the off path.
            self.wake_dpms_if_needed()?;
        }else if self.try_enter_dpms()?{self.arm_runtime_deadline()?;}
        if self.session.permits_output()&&self.shutdown.is_running()&&!self.display_power.off()
            && (self.server.login_reveal_active() || self.server.lock_scenery_active()){self.arm_runtime_deadline()?;}
        let scratch_maintenance_due = self.session.permits_output() && !self.display_power.off()
            && self.shutdown.is_running() && !self.head.scanout_destroyed && self
            .head
            .scanout
            .next_effect_scratch_maintenance_deadline()
            .is_some_and(|deadline| deadline <= maintenance_now);
        if scratch_maintenance_due {
            // This shared cycle tail follows pageflip settlement, input and
            // protocol work, and any frame/render work selected for the wake.
            // One bounded batch runs here, then the normal wake arbiter is
            // refreshed before the reactor can wait on a now-stale deadline.
            let phase_start_ns = self
                .slow_cycle_trace
                .enabled()
                .then(monotonic_now_ns)
                .transpose()?;
            self.head.scanout.maintain_effect_scratch(maintenance_now)?;
            if let Some(start_ns) = phase_start_ns {
                self.slow_cycle_trace.record_phase(
                    SlowCyclePhase::PostWakeMaintenance,
                    start_ns,
                    monotonic_now_ns()?,
                );
            }
            self.arm_runtime_deadline()?;
        }
        self.flush_presentation_trace();
        if !self.slow_cycle_trace.enabled() {
            return Ok(());
        }
        let (kms_queue_depth, kms_worker_active) = self
            .head
            .kms_commit_worker
            .as_ref()
            .map(|worker| {
                let (depth, active, _) = worker.activity_snapshot();
                (depth, active)
            })
            .unwrap_or_default();
        let xwayland_totals = self.xwayland.slow_cycle_totals();
        self.slow_cycle_trace.note_xwayland_totals(
            xwayland_totals.0,
            xwayland_totals.1,
            xwayland_totals.2,
        );
        self.slow_cycle_trace.note_input(
            cycle.raw_input_events,
            cycle.coalesced_input_events,
            cycle.wakeup.reasons.input(),
            self.input_epoch.backlog_pending(),
        );
        self.slow_cycle_trace
            .note_dispatch_timings(cycle.tick_us, cycle.input_drain_us);
        self.slow_cycle_trace.note_output(
            render_attempted,
            cycle.frame_rendered,
            cycle.frame_submitted,
            cycle.pageflip_pending_at_tick || self.head.scanout.page_flip_pending(),
            kms_queue_depth,
            kms_worker_active,
        );
        self.slow_cycle_trace.finish_cycle(monotonic_now_ns()?);
        Ok(())
    }

    /// Give newly readable native input one bounded microturn after a routing
    /// transition.  The checkpoint does not drain or acknowledge any other
    /// reactor source, so all cycle-tail work remains owned by this cycle.
    fn service_input_at_routing_guard_checkpoint(
        &mut self,
        guard: &mut NativeInputTransitionLatencyGuard,
        cycle: &mut NativeCycleState,
        checkpoint: NativeInputRoutingGuardCheckpoint,
    ) -> NativeResult<bool> {
        if !guard.armed() {
            return self.service_standing_input_checkpoint(guard, cycle, checkpoint);
        }
        let mut input_serviceable = false;
        let decision = guard.checkpoint_with_readiness(checkpoint, || {
            let ready = self.input_devices.ready_nonblocking()?;
            input_serviceable = ready;
            Ok::<bool, std::io::Error>(ready)
        })?;
        if self.pointer_timing.enabled() {
            self.pointer_timing.record_checkpoint(
                checkpoint.index(),
                input_serviceable,
                matches!(decision, NativeRoutingGuardDecision::ServiceFreshInput),
            );
        }
        if !matches!(decision, NativeRoutingGuardDecision::ServiceFreshInput) {
            return Ok(false);
        }
        let outcome = self.service_fresh_input_microturn_after_routing_transition(cycle)?;
        if let Some(transition) = outcome.routing_transition {
            guard.arm(transition);
        }
        Ok(outcome.pacing_readiness_changed)
    }

    /// Let input that arrived mid-cycle through before the next heavy tail
    /// phase, even though no routing transition armed the guard.
    ///
    /// The input worker stops dispatching libinput once its small queue is
    /// full, so a tail that never looks at the queue turns a few milliseconds
    /// of work into the same delay for every pointer event behind it (libinput
    /// reports it as "event processing lagging"). One non-blocking readiness
    /// check per heavy phase bounds that to the longest single phase. A phase
    /// that is itself long is not shortened by this.
    fn service_standing_input_checkpoint(
        &mut self,
        guard: &mut NativeInputTransitionLatencyGuard,
        cycle: &mut NativeCycleState,
        checkpoint: NativeInputRoutingGuardCheckpoint,
    ) -> NativeResult<bool> {
        let mut input_serviceable = false;
        let decision = guard.standing_checkpoint_with_readiness(checkpoint, || {
            let ready = self.input_devices.ready_nonblocking()?;
            input_serviceable = ready;
            Ok::<bool, std::io::Error>(ready)
        })?;
        if matches!(decision, NativeRoutingGuardDecision::NoBarrier) {
            return Ok(false);
        }
        let serviced = matches!(decision, NativeRoutingGuardDecision::ServiceFreshInput);
        if self.pointer_timing.enabled() {
            self.pointer_timing
                .record_checkpoint(checkpoint.index(), input_serviceable, serviced);
        }
        if !serviced {
            return Ok(false);
        }
        let outcome = self.service_fresh_input_microturn_after_routing_transition(cycle)?;
        if let Some(transition) = outcome.routing_transition {
            guard.arm(transition);
        }
        Ok(outcome.pacing_readiness_changed)
    }

    fn service_fresh_input_microturn_after_routing_transition(
        &mut self,
        cycle: &mut NativeCycleState,
    ) -> NativeResult<NativeWaylandInputDispatchOutcome> {
        let baseline = cycle.microturn_baseline();

        let outcome = self.dispatch_wayland_and_input(cycle, true, true, false, false, false)?;
        cycle.merge_input_microturn(baseline);
        Ok(outcome)
    }

    fn flush_presentation_trace(&mut self) {
        if let Some(writer) = self.presentation_trace_writer.as_mut() {
            writer.submit(&self.presentation_trace);
        }
    }

    pub(super) fn advance_shutdown_lifecycle(
        &mut self,
        cycle: &NativeCycleState,
    ) -> NativeResult<()> {
        loop {
            match self.shutdown.state() {
                ShutdownState::Running | ShutdownState::Complete => return Ok(()),
                ShutdownState::Requested => {
                    self.termination.set_phase(RuntimePhase::ShutdownRequest);
                    if let Some(transition) = self.shutdown.advance_requested() {
                        self.log_shutdown_transition(transition);
                        if self.shutdown.state() == ShutdownState::Draining {
                            native_shutdown_debug_log("pageflip_drain_begin");
                            self.arm_shutdown_deadline()?;
                            return Ok(());
                        }
                    }
                }
                ShutdownState::Draining => {
                    self.termination.set_phase(RuntimePhase::PageflipDrain);
                    if let Some(token) = cycle.completed_pageflip_token
                        && let Some(transition) = self.shutdown.note_pageflip_event(token)
                    {
                        native_shutdown_debug_log("pageflip_drain_confirmed");
                        self.log_shutdown_transition(transition);
                        continue;
                    }
                    if cycle.wakeup.reasons.drm() && !cycle.pageflip_completed {
                        let _ = self.shutdown.note_empty_nonblocking_drm_read();
                    }
                    let now_ns = monotonic_now_ns()?;
                    if let Some(transition) = self.shutdown.advance_pageflip_timeout(now_ns) {
                        native_shutdown_debug_log("pageflip_drain_forced_timeout");
                        self.log_shutdown_transition(transition);
                        self.perf.log("native.shutdown_pageflip_timeout", || {
                            vec![
                                NativePerfField::u64(
                                    "expected_token",
                                    self.shutdown.expected_pageflip_token().unwrap_or(0),
                                ),
                                NativePerfField::bool(
                                    "scanout_pageflip_pending",
                                    self.head.scanout.page_flip_pending(),
                                ),
                            ]
                        });
                        continue;
                    }
                    self.arm_shutdown_deadline()?;
                    return Ok(());
                }
                ShutdownState::StoppingChildren => {
                    self.termination.set_phase(RuntimePhase::StoppingChildren);
                    if self.shutdown.mark_child_stop_started() {
                        native_shutdown_debug_log("shell_children_stop");
                        self.perf.log("native.shutdown_children", || {
                            vec![NativePerfField::str("stage", "begin")]
                        });
                        self.revoke_xwayland_private_client();
                        self.xwayland.begin_shutdown(&mut self.process_supervisor)?;
                        self.sync_xwayland_reactor_sources()?;
                        self.process_supervisor.begin_shutdown(Instant::now())?;
                    }
                    if self.process_supervisor.advance_shutdown(Instant::now())?
                        && let Some(transition) = self.shutdown.note_session_children_stopped()
                    {
                        self.log_shutdown_transition(transition);
                        continue;
                    }
                    let now_ns = monotonic_now_ns()?;
                    let control_timeout_deadline = self.control_server.next_deadline_ns();
                    let plan = build_native_wake_plan(NativeWakePlanInputs {
                        now_ns,
                        primary_deadline: Some(NativeDeadline {
                            owner: NativeDeadlineOwner::ControlTimeout,
                            at_ns: now_ns.saturating_add(50_000_000),
                        }),
                        control_timeout_deadline_ns: control_timeout_deadline
                            .filter(|deadline| *deadline > now_ns),
                        surface_pacing_deadline_ns: (!self
                            .server
                            .has_surface_pacing_readiness_pending())
                        .then(|| self.server.next_surface_pacing_deadline_ns())
                        .flatten(),
                        ..NativeWakePlanInputs::default()
                    });
                    self.install_native_wake_plan(plan, now_ns)?;
                    return Ok(());
                }
                ShutdownState::Restoring => {
                    self.termination.set_phase(RuntimePhase::KmsTeardown);
                    self.restore_kms_for_shutdown()?;
                    return Ok(());
                }
            }
        }
    }

    fn arm_shutdown_deadline(&mut self) -> NativeResult<()> {
        self.suspend_wallpaper_watches();
        let now_ns = monotonic_now_ns()?;
        let control_timeout_deadline = self.control_server.next_deadline_ns();
        let plan = build_native_wake_plan(NativeWakePlanInputs {
            now_ns,
            primary_deadline: self
                .shutdown
                .pageflip_deadline_ns()
                .map(|at_ns| NativeDeadline {
                    owner: NativeDeadlineOwner::AtomicCommitWatchdog,
                    at_ns,
                }),
            control_timeout_deadline_ns: control_timeout_deadline
                .filter(|deadline| *deadline > now_ns),
            output_configuration_deadline_ns: self
                .head
                .output_configuration_transactions
                .deadline_ns()
                .filter(|deadline| *deadline > now_ns),
            surface_pacing_deadline_ns: (!self.server.has_surface_pacing_readiness_pending())
                .then(|| self.server.next_surface_pacing_deadline_ns())
                .flatten(),
            control_timeout_pending: control_timeout_deadline
                .is_some_and(|deadline| deadline <= now_ns),
            ..NativeWakePlanInputs::default()
        });
        self.install_native_wake_plan(plan, now_ns)
    }

    pub(super) fn arm_suspended_deadline(&mut self) -> NativeResult<()> {
        self.suspend_wallpaper_watches();
        let now_ns = monotonic_now_ns()?;
        if self.shutdown.is_running(){self.process_supervisor.service_security_restarts(Instant::now());}
        let control_timeout_deadline = self.control_server.next_deadline_ns();
        let system_action_transport_deadline = self.system_action_transport.next_deadline_ns();
        let power_deadline=self.dpms_wake_deadline().filter(|_|self.session.permits_output()&&self.display_power.off()&&self.shutdown.is_running()).map(|deadline|NativeDeadline{owner:NativeDeadlineOwner::IdleNotification,at_ns:self.event_loop.instant_deadline_ns(deadline)});
        // The panel being off does not stop the idle clock: later timers, such
        // as the one that suspends the computer, still have to fire.
        let idle_deadline=if self.session.permits_output()&&self.display_power.off()&&self.shutdown.is_running(){
            self.server.service_idle_notifications(Instant::now())
                .map(|deadline|NativeDeadline{owner:NativeDeadlineOwner::IdleNotification,at_ns:self.event_loop.instant_deadline_ns(deadline)})
        }else{None};
        let security_deadline=self.process_supervisor.next_security_restart().map(|deadline|NativeDeadline{owner:NativeDeadlineOwner::SecurityRestart,at_ns:self.event_loop.instant_deadline_ns(deadline)});
        let shutdown_deadline=self.shutdown.suspended_reactor_deadline_ns().map(|at_ns|NativeDeadline{owner:NativeDeadlineOwner::ControlTimeout,at_ns});
        let plan = build_native_wake_plan(NativeWakePlanInputs {
            now_ns,
            primary_deadline: [power_deadline,idle_deadline,security_deadline,shutdown_deadline].into_iter().flatten().min_by_key(|d|d.at_ns),
            control_timeout_deadline_ns: control_timeout_deadline
                .filter(|deadline| *deadline > now_ns),
            system_action_transport_deadline_ns: system_action_transport_deadline
                .filter(|deadline| *deadline > now_ns),
            output_configuration_deadline_ns: self
                .head
                .output_configuration_transactions
                .deadline_ns()
                .filter(|deadline| *deadline > now_ns),
            surface_pacing_deadline_ns: (!self.server.has_surface_pacing_readiness_pending())
                .then(|| self.server.next_surface_pacing_deadline_ns())
                .flatten(),
            explicit_sync_fallback_deadline_ns: (self.display_power.off()&&self.session.permits_output())
                .then(||self.acquire_watches.next_fallback_deadline_ns()).flatten(),
            input_backlog: self.input_epoch.backlog_pending(),
            astrea_publication: self.server.has_pending_astrea_toplevel_publication(),
            commit_timing_planning: !self.display_power.off()&&self.server.has_pending_commit_timing_planning(),
            control_timeout_pending: control_timeout_deadline
                .is_some_and(|deadline| deadline <= now_ns),
            ..NativeWakePlanInputs::default()
        });
        self.install_native_wake_plan(plan, now_ns)
    }

    fn quiesce_control_server(&mut self) -> NativeResult<()> {
        self.control_server.shutdown(&mut self.event_loop)?;
        Ok(())
    }

    pub(super) fn log_shutdown_transition(&self, transition: ShutdownTransition) {
        self.perf.log("native.shutdown_transition", || {
            vec![
                NativePerfField::str("from", transition.from.as_str()),
                NativePerfField::str("to", transition.to.as_str()),
                NativePerfField::str("reason", transition.reason.as_str()),
                NativePerfField::u64(
                    "pending_pageflip_token",
                    self.shutdown.expected_pageflip_token().unwrap_or(0),
                ),
            ]
        });
        native_shutdown_debug_log(&format!(
            "state_{}_to_{}",
            transition.from.as_str(),
            transition.to.as_str()
        ));
    }

    fn dispatch_runtime_seat_events(&mut self, wakeup: &NativeWakeup) -> NativeResult<bool> {
        if !wakeup.reasons.seat() {
            return Ok(false);
        }
        let Some(seat) = self.seat_session.clone() else {
            return Ok(false);
        };
        NativeSessionIo::observe(self, NativeIoOperation::SeatDispatch);
        seat.dispatch()?;
        self.consume_pending_seat_events(&seat)
    }

    fn consume_pending_seat_events(&mut self, seat: &NativeSeatSession) -> NativeResult<bool> {
        let mut disabled_observed = false;
        for event in seat.drain_events() {
            if matches!(event, NativeSeatEvent::Disabled) {
                disabled_observed = true;
                let (disable_sequence, worker_present) = seat.pre_disable_observation();
                self.perf.log("native.seat_pre_revoke", || {
                    vec![
                        NativePerfField::bool("worker_present", worker_present),
                        NativePerfField::bool("worker_quiesced", true),
                        NativePerfField::u64("disable_sequence", disable_sequence),
                    ]
                });
            }
            match self.session.begin_for_event(event) {
                Some(NativeSessionTransition::BeginSuspend) => self.suspend_native_session(seat)?,
                Some(NativeSessionTransition::BeginResume) if self.shutdown.is_running() => {
                    self.resume_native_session()?
                }
                Some(NativeSessionTransition::AbortResumeForSuspend) => {
                    abort_native_output_recovery_for_suspend(self)?;
                    if seat.acknowledge_disable()? {
                        NativeSessionIo::observe(self, NativeIoOperation::SeatDisableAcknowledged);
                    } else {
                        return Err(io::Error::other(
                            "stale libseat disable acknowledgment during recovery abort",
                        )
                        .into());
                    }
                    self.session
                        .finish_resume_abort_for_suspend()
                        .ok_or_else(|| {
                            io::Error::other("native session recovery abort lost Resuming state")
                        })?;
                    self.log_session_transition("resuming", "suspended", "disable_during_recovery");
                    self.arm_suspended_deadline()?;
                }
                Some(NativeSessionTransition::BeginResume) => {
                    self.session.cancel_resume_for_shutdown();
                    self.log_session_transition(
                        "suspended",
                        "suspended",
                        "enable_ignored_after_shutdown",
                    )
                }
                _ => {}
            }
        }
        Ok(disabled_observed)
    }

    fn request_native_vt_switch(&mut self, vt: u8) -> NativeResult<()> {
        let Some(seat) = self.seat_session.clone() else {
            self.perf.log("native.vt_switch_request", || {
                vec![
                    NativePerfField::u64("vt", u64::from(vt)),
                    NativePerfField::str("status", "failed"),
                    NativePerfField::bool("disabled_observed", false),
                    NativePerfField::str("error", "no seat session"),
                ]
            });
            eprintln!("native input: VT switch request vt={vt} failed: no seat session");
            return Ok(());
        };
        let outcome =
            request_native_vt_switch(&seat, vt, || self.consume_pending_seat_events(&seat))?;
        let status = match outcome.status {
            NativeVtSwitchRequestStatus::Requested => "requested",
            NativeVtSwitchRequestStatus::Failed => "failed",
        };
        self.perf.log("native.vt_switch_request", || {
            vec![
                NativePerfField::u64("vt", u64::from(vt)),
                NativePerfField::str("status", status),
                NativePerfField::bool("disabled_observed", outcome.disabled_observed),
                NativePerfField::str(
                    "error",
                    outcome.error.clone().unwrap_or_else(|| "none".to_string()),
                ),
            ]
        });
        if let Some(error) = outcome.error {
            eprintln!("native input: VT switch request vt={vt} failed: {error}");
        }
        Ok(())
    }

    fn reconcile_dmem_foreground(&mut self) {
        let target =
            Self::foreground_dmem_is_eligible(
                self.session.permits_output(),
                self.shutdown.is_running(),
            )
            .then(|| self.server.dmem_foreground_target())
            .flatten()
            .map(|(window_id, pid)| {
                oblivion_one::native::dmem_foreground::ForegroundTarget { window_id, pid }
            });
        self.dmem_foreground.submit(target);
    }

    fn foreground_dmem_is_eligible(session_permits_output: bool, shutdown_running: bool) -> bool {
        session_permits_output && shutdown_running
    }

    fn suspend_native_session(&mut self, seat: &NativeSeatSession) -> NativeResult<()> {
        self.fail_pending_screen_captures("session_inactive");
        self.dmem_foreground.submit(None);
        self.log_session_transition("active", "suspending", "seat_disable");
        self.perf.log("native.session_suspend", || {
            vec![
                NativePerfField::str("pageflip_policy", "quarantine_until_recovery_modeset"),
                NativePerfField::bool("pageflip_pending", self.head.scanout.page_flip_pending()),
                NativePerfField::str("explicit_sync_policy", "park_and_rearm"),
            ]
        });
        oblivion_one::native::scheduling_qos::prepare_current_reactor_for_session_suspend()
            .map_err(io::Error::other)?;
        quiesce_and_acknowledge(self, |io| {
            if seat.acknowledge_disable()? {
                io.observe(NativeIoOperation::SeatDisableAcknowledged);
                Ok(())
            } else {
                Err(io::Error::other("stale libseat disable acknowledgment").into())
            }
        })?;
        self.session.finish_suspend();
        self.log_session_transition("suspending", "suspended", "disable_acknowledged");
        self.arm_suspended_deadline()?;
        Ok(())
    }
    fn resume_native_session(&mut self) -> NativeResult<()> {
        self.log_session_transition("suspended", "resuming", "seat_enable");
        match recover_native_output(self) {
            Ok(NativeSessionRecoveryProgress::Complete) => {
                self.finish_native_session_recovery()?;
            }
            Ok(NativeSessionRecoveryProgress::WaitingForSuspendedFence) => {}
            Err(error) => return self.fail_native_session_recovery(error),
        }
        Ok(())
    }

    fn finish_native_session_recovery(&mut self) -> NativeResult<()> {
        self.head.render_worker_admission_stopped = false;
        self.session.finish_resume();
        self.display_power.recovered();
        self.greeter_night_shift_due = true;
        self.server.notify_user_activity();
        self.reconcile_dmem_foreground();
        oblivion_one::native::scheduling_qos::reacquire_current_reactor_after_session_resume()
            .map_err(|error| io::Error::other(error.to_string()))?;
        self.log_session_transition("resuming", "active", "output_recovered");
        // All quarantined ownership has been retired and input resumed.
        // Only now may normal presentation deadlines validate the live pipeline.
        self.arm_runtime_deadline()
    }

    fn fail_native_session_recovery(&mut self, error: Box<dyn Error>) -> NativeResult<()> {
        if let Some(token) = self.drm_reactor_token.take() {
            let _ = self.event_loop.unregister(token);
        }
        if let Some(token) = self.head.output_render_fence_token.take() {
            let _ = self.event_loop.unregister(token);
        }
        if let Ok(parked) = self
            .acquire_watches
            .park_for_session_suspend(&mut self.event_loop)
        {
            self.parked_acquire_watches.extend(parked);
        }
        if let Some(mut cursor) = self.head.legacy_cursor.take() {
            cursor.disarm_drm_cleanup();
        }
        self.pending_session_recovery = None;
        teardown_without_drm_io(self);
        self.session.fail_resume();
        self.log_session_transition("resuming", "failed", "recovery_failed");
        Err(error)
    }

    fn continue_native_session_recovery(&mut self) -> NativeResult<()> {
        match continue_native_output_recovery(self) {
            Ok(NativeSessionRecoveryProgress::Complete) => {
                self.finish_native_session_recovery()?;
                Ok(())
            }
            Ok(NativeSessionRecoveryProgress::WaitingForSuspendedFence) => Ok(()),
            Err(error) => self.fail_native_session_recovery(error),
        }
    }
    pub(super) fn rearm_parked_acquire_watches(&mut self) -> NativeResult<()> {
        let now_ns = monotonic_now_ns()?;
        let parked = std::mem::take(&mut self.parked_acquire_watches);
        let already_ready = match self.acquire_watches.rearm_parked_requests(
            parked,
            &mut self.event_loop,
            now_ns,
            &self.acquire_notifier,
        ) {
            Ok(already_ready) => already_ready,
            Err(failure) => {
                let (error, parked) = failure.into_parts();
                self.parked_acquire_watches = parked;
                return Err(error.into());
            }
        };
        for request in already_ready {
            let _ = self.server.mark_acquire_commit_ready(
                request.commit_id,
                request.surface_id,
                &request.acquire,
            );
        }
        self.head.output_reconfiguration_rearm_retry_deadline_ns = None;
        Ok(())
    }
    fn dispatch_suspended_sources(&mut self, cycle: &NativeCycleState) -> NativeResult<()> {
        service_suspended_sources(
            self,
            NativeSuspendedReadiness {
                wayland: cycle.wakeup.reasons.wayland_listener()
                    || cycle.wakeup.reasons.wayland_clients(),
                input: cycle.wakeup.reasons.input()
                    || cycle
                        .wakeup
                        .continuation
                        .contains(NativeContinuationReason::InputBacklog),
                drm: cycle.wakeup.reasons.drm(),
                timer: cycle.wakeup.reasons.timer(),
                explicit_sync: cycle.wakeup.reasons.explicit_sync_acquire(),
                redraw: false,
                cursor: false,
            },
        )?;
        if (cycle.wakeup.reasons.timer()
            || cycle
                .wakeup
                .continuation
                .contains(NativeContinuationReason::AstreaPublication))
            && self.server.has_pending_astrea_toplevel_publication()
        {
            self.server.service_pending_astrea_toplevel_updates();
            self.server.flush_wayland_clients()?;
            self.resource_efficiency_mut().record_client_flush();
        }
        Ok(())
    }
    fn log_session_transition(&self, from: &str, to: &str, reason: &str) {
        self.perf.log("native.session_transition", || {
            vec![
                NativePerfField::str("from", from),
                NativePerfField::str("to", to),
                NativePerfField::str("reason", reason),
                NativePerfField::bool("pageflip_pending", self.head.scanout.page_flip_pending()),
                NativePerfField::str("shutdown_state", self.shutdown.state().as_str()),
                NativePerfField::str("drm_backend", self.kms.kind().as_str()),
                NativePerfField::str("input_backend", self.input_devices.kind().as_str()),
            ]
        });
    }
    pub(super) fn fail_pending_screen_captures(&mut self, reason: &str) {
        self.fail_gpu_screencopy();
        if let Some(pending) = self.head.pending_render_worker_capture.as_mut()
            && !pending.cancelled
        {
            pending.pending.fail(reason);
            pending.cancelled = true;
        }
        for _ in 0..MAX_SCREEN_CAPTURES_FAILED_PER_TURN {
            let Some(pending) = self.server.take_pending_screen_capture() else {
                break;
            };
            pending.fail(reason);
        }
        if self.server.has_pending_screen_capture() {
            let _ = self.event_loop.request_continuation(
                oblivion_one::native::event_loop::NativeContinuationReason::ScreenCaptureBacklog,
            );
        }
    }

    fn service_capture_backlog(
        &mut self, prepare_operation_plan: super::work_domains::NativeCycleOperationPlan,
    ) -> NativeResult<()> {
        let capture_lane_idle = !self.head.scanout.render_worker_active()
            || !self.head.scanout.render_worker_busy();
        let capture_service_attempted = prepare_operation_plan
            .service_screen_capture_if_pending(self.server.has_pending_screen_capture(), || {
                self.service_pending_screen_capture()
            })?;
        if capture_service_attempted && capture_lane_idle {
            self.head.capture_wait_since_ns = if self.server.has_pending_screen_capture() {
                Some(monotonic_now_ns()?)
            } else {
                None
            };
        }
        if capture_service_attempted
            && screen_capture_backlog_needs_immediate_continuation(
                self.server.has_pending_screen_capture(),
                self.head.scanout.render_worker_active(),
                self.head.scanout.render_worker_busy(),
            )
        {
            self.event_loop.request_continuation(
                oblivion_one::native::event_loop::NativeContinuationReason::ScreenCaptureBacklog,
            )?;
        }
        Ok(())
    }

    fn service_pending_screen_capture(&mut self) -> NativeResult<()> {
        if !self.server.window_capture_is_allowed(){
            self.fail_pending_screen_captures("session_locked");
            return Ok(());
        }
        if !screen_capture_delivery_is_allowed(
            self.shutdown.is_running(),
            self.session.permits_output(),
        ) {
            self.fail_pending_screen_captures("session_inactive");
            return Ok(());
        }
        if screen_capture_waits_for_render_worker(
            self.head.scanout.render_worker_active(),
            self.head.scanout.render_worker_busy(),
        ) {
            // Keep the protocol request in the compositor backlog until the
            // serialized renderer command slot is available. The completion
            // fd will wake the reactor; no capture job is prepared here.
            return Ok(());
        }
        let Some(mut pending) = self.server.take_pending_screen_capture() else {
            return Ok(());
        };
        if !pending.is_current(&self.server) {
            return Ok(());
        }
        if !self
            .server
            .screen_capture_output_is_current(pending.output_id())
        {
            pending.fail("output_gone");
            return Ok(());
        }
        if !self.head.scanout.supports_gpu_buffer_protocols() {
            pending.fail("unsupported");
            return Ok(());
        }

        let (width, height) = self.head.scanout.dimensions();
        let mut dimensions = match CaptureDimensions::checked(width, height) {
            Ok(dimensions) => dimensions,
            Err(_) => {
                pending.fail("allocation_failed");
                return Ok(());
            }
        };
        let dmabuf = pending.dmabuf_target().map(|(buffer, identity)| {
            crate::native_output::screen_capture::WindowCaptureDmabuf {
                buffer: buffer.clone(),
                identity: identity.downgrade(),
            }
        });
        let resolved_scene = if let Some(target) = pending.window_preview_target() {
            if !self.server.window_capture_is_allowed() {
                pending.fail("session_locked");
                return Ok(());
            }
            let source = match self.server.window_preview_source(
                target.window_id,
                target.max_width.min(width),
                target.max_height.min(height),
            ) {
                Ok(source) => source,
                Err(reason) => {
                    pending.fail(reason);
                    return Ok(());
                }
            };
            if dmabuf.as_ref().is_some_and(|target| {
                let size = target.buffer.size();
                (size.width, size.height) != (source.width, source.height)
            }) {
                pending.fail("buffer_constraints");
                return Ok(());
            }
            pending.set_window_preview_size(
                source.width,
                source.height,
                (source.window_width, source.window_height),
            );
            dimensions = CaptureDimensions::checked(source.width, source.height)?;
            ResolvedNativeFrameScene::for_window_preview(&self.server, source)
        } else {
            ResolvedNativeFrameScene::from_server(&self.server).into_owned()
        };
        let include_cursor = pending.overlay_cursor();
        let cursor_mode = self.head.cursor_render_mode.for_capture(
            include_cursor,
            self.server.client_cursor_render_state().is_some(),
        );
        if self.head.scanout.render_worker_active() {
            let job_id = super::render_worker::next_render_worker_job_id()?;
            let frozen_frame = match &*self.head.scanout {
                crate::native_output::scanout::NativeScanoutBackend::AtomicEglGbm(scanout) => {
                    scanout.freeze_capture_frame(
                        resolved_scene,
                        &self.server,
                        &self.input_state,
                        cursor_mode,
                        include_cursor,
                    )
                }
                _ => {
                    pending.fail("unsupported");
                    return Ok(());
                }
            };
            let Some(ticket)=self.server.capture_ticket() else {pending.fail("session_locked");return Ok(());};
            let control_epoch =
                match self
                    .head
                    .scanout
                    .dispatch_render_worker_capture(job_id, frozen_frame, dmabuf,ticket.clone())
                {
                    Ok(epoch) => epoch,
                    Err(error) => {
                        eprintln!("native screen capture worker admission failed: {error}");
                        pending.fail("render_failed");
                        return Ok(());
                    }
                };
            if self.head.pending_render_worker_capture.is_some() {
                pending.fail("render_failed");
                return Err(io::Error::other(
                    "render worker admitted a second capture continuation",
                )
                .into());
            }
            self.head.pending_render_worker_capture =
                Some(super::render_worker::PendingWorkerCapture {
                    job_id,
                    control_epoch,
                    pending,
                    dimensions,
                    ticket,
                    cancelled: false,
                });
            return Ok(());
        }
        if let Some(target) = dmabuf {
            let result = match &mut *self.head.scanout {
                crate::native_output::scanout::NativeScanoutBackend::AtomicEglGbm(scanout) => {
                    let frozen_frame = scanout.freeze_capture_frame(
                        resolved_scene,
                        &self.server,
                        &self.input_state,
                        cursor_mode,
                        false,
                    );
                    scanout.capture_window_dmabuf(frozen_frame, &target)
                }
                _ => Err(io::Error::other(
                    "window DMA-BUF capture requires Atomic GLES",
                )),
            };
            match result {
                Ok(()) => pending.deliver_gpu_copy(),
                Err(error) => {
                    eprintln!("native window DMA-BUF capture failed: {error}");
                    pending.fail("render_failed");
                }
            }
            return Ok(());
        }
        let payload = match self.head.scanout.capture_scene(
            resolved_scene,
            &self.server,
            &self.input_state,
            cursor_mode,
            include_cursor,
        ) {
            Ok(payload) => payload,
            Err(error) => {
                eprintln!("native screen capture render failed: {error}");
                pending.fail("render_failed");
                return Ok(());
            }
        };
        deliver_screen_capture_payload(pending, &payload, dimensions);
        Ok(())
    }

    #[allow(unused_variables)]
    fn process_acquire_and_prepare(
        &mut self,
        cycle: &NativeCycleState,
        service_explicit_sync: bool,
    ) -> NativeResult<AcquirePrepareOutcome> {
        let wakeup = &cycle.wakeup;
        let mut outcome = AcquirePrepareOutcome {
            acquire_service_ran: service_explicit_sync,
            ..AcquirePrepareOutcome::default()
        };
        if service_explicit_sync {
            NativeSessionIo::observe(self, NativeIoOperation::ExplicitSyncNotifier);
        }
        let perf = self.perf;
        let Self {
            server,
            head:
                OutputHead {
                    kms_backend,
                    target,
                    mode_label,
                    output_epoch,
                    scanout,
                    cursor_render_mode,
                    legacy_cursor,
                    frame_scheduler,
                    scene_history: _,
                    frame_index,
                    mismatched_pageflip_events,
                    stale_pageflip_events,
                    presentation_cadence: _,
                    last_acquire_ready_at_ns,
                    ..
                },
            perf: _,
            kms,
            drm_timestamp_clock,
            presentation_clock,
            frame_renderer,
            input_state,
            cursor_preference,
            input_devices,
            acquire_notifier,
            acquire_watches,
            parked_acquire_watches: _,
            event_loop,
            drm_reactor_token: _,
            effective_app_gpu_policy,
            queued_redraw_requested,
            known_toplevels,
            pending_launches,
            resize_perf,
            pointer_constraint_backend,
            seat_session: _,
            process_supervisor: _,
            shutdown: _,
            session: _,
            ..
        } = self;
        let acquire_changes = if service_explicit_sync {
            server.take_acquire_watch_changes()
        } else {
            Default::default()
        };
        let acquire_change_count = acquire_changes.len();
        let acquire_ready_token_count = if service_explicit_sync {
            wakeup.explicit_sync_acquire_tokens.len()
        } else {
            0
        };
        let mut acquire_ready_count = 0usize;
        for change in acquire_changes {
            match change {
                AcquireWatchChange::Register(request) => {
                    match acquire_watches.register(
                        request,
                        event_loop,
                        monotonic_now_ns()?,
                        acquire_notifier,
                    )? {
                        AcquireRegistrationResult::AlreadyReady(request) => {
                            if server.mark_acquire_commit_ready(
                                request.commit_id,
                                request.surface_id,
                                &request.acquire,
                            ) {
                                acquire_ready_count = acquire_ready_count.saturating_add(1);
                            }
                        }
                        AcquireRegistrationResult::EventfdBacked(commit_id) => {
                            let _ = server.mark_acquire_commit_eventfd_backed(commit_id);
                        }
                        AcquireRegistrationResult::FallbackBacked(commit_id) => {
                            let _ = server.mark_acquire_commit_fallback_backed(commit_id);
                        }
                    }
                }
                AcquireWatchChange::Cancel { commit_id, reason } => {
                    let _ = acquire_watches.cancel_commit(commit_id, reason, event_loop)?;
                }
            }
        }
        if service_explicit_sync {
            for token in wakeup.explicit_sync_acquire_tokens.iter().copied() {
                match acquire_watches.handle_ready(
                    token,
                    event_loop,
                    *output_epoch,
                    acquire_notifier,
                )? {
                    AcquireReadyResult::Ready(request) => {
                        if server.mark_acquire_commit_ready(
                            request.commit_id,
                            request.surface_id,
                            &request.acquire,
                        ) {
                            acquire_ready_count = acquire_ready_count.saturating_add(1);
                        }
                    }
                    AcquireReadyResult::BackendMismatch(_) => {}
                    AcquireReadyResult::Pending | AcquireReadyResult::Stale => {}
                }
            }
        }
        if service_explicit_sync && acquire_watches.has_fallback_requests() {
            for request in acquire_watches.retry_fallback(monotonic_now_ns()?, acquire_notifier) {
                if server.mark_acquire_commit_ready(
                    request.commit_id,
                    request.surface_id,
                    &request.acquire,
                ) {
                    acquire_ready_count = acquire_ready_count.saturating_add(1);
                }
            }
        }
        outcome.acquire_state_changed = acquire_change_count > 0 || acquire_ready_count > 0;
        if acquire_change_count > 0 || acquire_ready_token_count > 0 || acquire_ready_count > 0 {
            if acquire_ready_count > 0 {
                *last_acquire_ready_at_ns = Some(monotonic_now_ns()?);
            }
            let metrics = acquire_watches.metrics();
            perf.log("native.explicit_sync", || {
                vec![
                    NativePerfField::usize("changes", acquire_change_count),
                    NativePerfField::usize("ready_tokens", acquire_ready_token_count),
                    NativePerfField::usize("ready_commits", acquire_ready_count),
                    NativePerfField::usize(
                        "active_eventfd_watches",
                        metrics.active_eventfd_watches,
                    ),
                    NativePerfField::usize(
                        "active_fallback_watches",
                        metrics.active_fallback_watches,
                    ),
                    NativePerfField::u64("registrations", metrics.registrations),
                    NativePerfField::u64("already_signaled", metrics.already_signaled),
                    NativePerfField::u64("eventfd_wakeups", metrics.eventfd_wakeups),
                    NativePerfField::u64("stale_wakeups", metrics.stale_wakeups),
                    NativePerfField::u64("duplicate_wakeups", metrics.duplicate_wakeups),
                    NativePerfField::u64("cancellations", metrics.cancellations),
                    NativePerfField::u64("registration_failures", metrics.registration_failures),
                    NativePerfField::u64(
                        "last_registration_errno",
                        metrics.last_registration_errno.max(0) as u64,
                    ),
                    NativePerfField::u64(
                        "commit_to_acquire_ready_us",
                        metrics.last_commit_to_ready_ns / 1_000,
                    ),
                    NativePerfField::u64("fallback_activations", metrics.fallback_activations),
                    NativePerfField::usize(
                        "maximum_simultaneous_watches",
                        metrics.maximum_simultaneous_watches,
                    ),
                    NativePerfField::u64(
                        "leaked_watch_assertions",
                        metrics.leaked_watch_assertions,
                    ),
                    NativePerfField::u64("canceled_superseded", metrics.cancellations_by_reason[0]),
                    NativePerfField::u64(
                        "canceled_surface_destroyed",
                        metrics.cancellations_by_reason[1],
                    ),
                    NativePerfField::u64(
                        "canceled_buffer_destroyed",
                        metrics.cancellations_by_reason[2],
                    ),
                    NativePerfField::u64(
                        "canceled_sync_surface_destroyed",
                        metrics.cancellations_by_reason[3],
                    ),
                    NativePerfField::u64(
                        "canceled_timeline_destroyed",
                        metrics.cancellations_by_reason[4],
                    ),
                    NativePerfField::u64(
                        "canceled_client_disconnected",
                        metrics.cancellations_by_reason[5],
                    ),
                    NativePerfField::u64(
                        "canceled_role_destroyed",
                        metrics.cancellations_by_reason[8],
                    ),
                ]
            });
        }
        if server.has_pending_frame_prepare_work() {
            outcome.frame_prepare_ran = true;
            let prepare_frame_start = Instant::now();
            let before_scene_generation = server.scene_render_generation();
            let before_generation = server.render_generation();
            server.prepare_frame();
            let after_scene_generation = server.scene_render_generation();
            outcome.visual_work_created = after_scene_generation != before_scene_generation;
            let after_generation = server.render_generation();
            let resize = server.resize_flow_metrics();
            let subsurface = server.subsurface_transaction_metrics();
            perf.log("native.prepare_frame", || {
                vec![
                    NativePerfField::u64("elapsed_us", elapsed_micros(prepare_frame_start)),
                    NativePerfField::u64("render_generation", after_generation),
                    NativePerfField::bool("render_changed", after_generation != before_generation),
                    NativePerfField::bool("pending_frame_work", server.has_unowned_frame_work()),
                    NativePerfField::u64(
                        "resize_configures_requested",
                        resize.configures_requested,
                    ),
                    NativePerfField::u64("resize_configures_sent", resize.configures_sent),
                    NativePerfField::u64(
                        "resize_geometries_coalesced",
                        resize.geometries_coalesced,
                    ),
                    NativePerfField::u64("resize_acks_matched", resize.acks_matched),
                    NativePerfField::u64("resize_acks_stale", resize.acks_stale),
                    NativePerfField::u64("resize_acks_unknown", resize.acks_unknown),
                    NativePerfField::u64("resize_commits_captured", resize.commits_captured),
                    NativePerfField::u64(
                        "resize_interactions_started",
                        resize.resize_interactions_started,
                    ),
                    NativePerfField::u64(
                        "resize_rapid_reresize_interactions",
                        resize.rapid_reresize_interactions,
                    ),
                    NativePerfField::u64(
                        "resize_obsolete_finals_discarded",
                        resize.obsolete_finals_discarded,
                    ),
                    NativePerfField::u64(
                        "resize_obsolete_queued_targets_discarded",
                        resize.obsolete_queued_targets_discarded,
                    ),
                    NativePerfField::u64(
                        "resize_obsolete_in_flight_configures_discarded",
                        resize.obsolete_in_flight_configures_discarded,
                    ),
                    NativePerfField::u64(
                        "resize_stale_interaction_commits_applied",
                        resize.stale_interaction_commits_applied,
                    ),
                    NativePerfField::u64(
                        "resize_stale_commits_preserved_preview",
                        resize.stale_commits_preserved_preview,
                    ),
                    NativePerfField::u64(
                        "resize_preview_ownership_transfers",
                        resize.preview_ownership_transfers,
                    ),
                    NativePerfField::u64(
                        "resize_final_configures_sent",
                        resize.final_configures_sent,
                    ),
                    NativePerfField::u64(
                        "resize_interactions_completed",
                        resize.resize_interactions_completed,
                    ),
                    NativePerfField::u64(
                        "resize_interactions_canceled",
                        resize.resize_interactions_canceled,
                    ),
                    NativePerfField::u64(
                        "resize_visual_geometry_starts",
                        resize.visual_geometry_resize_starts,
                    ),
                    NativePerfField::u64(
                        "resize_raw_pointer_updates",
                        resize.raw_pointer_resize_updates,
                    ),
                    NativePerfField::u64(
                        "resize_pending_updates_replaced",
                        resize.pending_resize_updates_replaced,
                    ),
                    NativePerfField::u64(
                        "resize_configure_capacity_blocked",
                        resize.resize_configure_capacity_blocked,
                    ),
                    NativePerfField::u64("resize_updates_applied", resize.resize_updates_applied),
                    NativePerfField::u64(
                        "resize_updates_skipped_unchanged",
                        resize.resize_updates_skipped_unchanged,
                    ),
                    NativePerfField::u64(
                        "resize_duplicate_configures_skipped",
                        resize.duplicate_configure_sizes_skipped,
                    ),
                    NativePerfField::usize(
                        "resize_max_retained_configures",
                        resize.maximum_retained_configures,
                    ),
                    NativePerfField::u64("resize_preview_max_age_ms", resize.max_preview_age_ms),
                    NativePerfField::usize("resize_max_in_flight", resize.max_in_flight_configures),
                    NativePerfField::usize(
                        "resize_max_pending_explicit_sync",
                        resize.max_pending_explicit_sync_commits,
                    ),
                    NativePerfField::u64(
                        "subsurface_commits_cached",
                        subsurface.synchronized_child_commits_cached,
                    ),
                    NativePerfField::u64(
                        "subsurface_commits_merged",
                        subsurface.cached_commits_merged,
                    ),
                    NativePerfField::u64(
                        "subsurface_trees_published",
                        subsurface.tree_transactions_published,
                    ),
                    NativePerfField::u64(
                        "subsurface_trees_waiting_acquire",
                        subsurface.tree_transactions_waiting_on_acquire,
                    ),
                    NativePerfField::u64(
                        "subsurface_bufferless_tree_commits_merged",
                        subsurface.bufferless_tree_commits_merged,
                    ),
                    NativePerfField::u64(
                        "subsurface_metadata_only_nodes_merged",
                        subsurface.metadata_only_nodes_merged,
                    ),
                    NativePerfField::u64(
                        "subsurface_attachments_replaced",
                        subsurface.attachments_replaced,
                    ),
                    NativePerfField::u64(
                        "subsurface_explicit_detaches",
                        subsurface.explicit_detaches,
                    ),
                    NativePerfField::u64(
                        "subsurface_acquire_dependencies_preserved",
                        subsurface.acquire_dependencies_preserved,
                    ),
                    NativePerfField::u64(
                        "subsurface_acquire_dependencies_replaced",
                        subsurface.acquire_dependencies_replaced,
                    ),
                    NativePerfField::u64(
                        "subsurface_ready_preserved_from_newer_unready",
                        subsurface.ready_transactions_preserved_from_newer_unready,
                    ),
                    NativePerfField::u64(
                        "subsurface_ready_preserved_from_newer_ready",
                        subsurface.ready_transactions_preserved_from_newer_ready,
                    ),
                    NativePerfField::u64(
                        "explicit_sync_queue_overflow",
                        subsurface.explicit_sync_queue_overflow,
                    ),
                    NativePerfField::u64(
                        "subsurface_callbacks_merged",
                        subsurface.callbacks_merged,
                    ),
                    NativePerfField::u64(
                        "subsurface_feedbacks_merged",
                        subsurface.feedbacks_merged,
                    ),
                    NativePerfField::u64(
                        "subsurface_resize_snapshots_preserved",
                        subsurface.resize_snapshots_preserved,
                    ),
                    NativePerfField::u64(
                        "subsurface_resize_snapshots_replaced",
                        subsurface.resize_snapshots_replaced,
                    ),
                    NativePerfField::u64(
                        "subsurface_root_wide_supersessions",
                        subsurface.root_wide_supersessions,
                    ),
                    NativePerfField::u64(
                        "subsurface_waiting_transactions_published",
                        subsurface.waiting_transactions_published,
                    ),
                    NativePerfField::usize(
                        "subsurface_max_ready_slots_per_root",
                        subsurface.maximum_ready_slots_per_root,
                    ),
                    NativePerfField::usize(
                        "subsurface_max_waiting_slots_per_root",
                        subsurface.maximum_waiting_slots_per_root,
                    ),
                    NativePerfField::usize(
                        "subsurface_max_cached_nodes",
                        subsurface.maximum_cached_nodes,
                    ),
                    NativePerfField::usize(
                        "subsurface_max_tree_depth",
                        subsurface.maximum_tree_depth,
                    ),
                    NativePerfField::u64(
                        "subsurface_max_wait_ms",
                        subsurface.maximum_transaction_wait_ms,
                    ),
                ]
            });
        }
        Ok(outcome)
    }
}

impl NativeRuntime {
    /// Superseded client DMA-BUFs go back at their last use. Buffers a KMS
    /// plane still holds through direct scanout (submitted or presented) keep
    /// waiting for the flip that replaces them; while a direct commit is still
    /// queued without a known buffer, or with more than one head, nothing is
    /// released early.
    fn release_superseded_dmabufs_at_last_use(&mut self) {
        if !crate::egl_renderer::dmabuf_release_at_last_use_enabled() {
            return;
        }
        // Another head could hold a client buffer on its own plane.
        if !self.parked_heads.is_empty() {
            return;
        }
        if let crate::native_output::scanout::NativeScanoutBackend::AtomicEglGbm(explicit) =
            &*self.head.scanout
            && explicit.overlay_may_hold_client_buffer()
        {
            return;
        }
        let submitted = self.head.scanout.direct_scanout_submitted_info();
        let presented = self.head.scanout.direct_scanout_presented_info();
        if submitted.is_none()
            && super::presentation_direct::direct_primary_in_flight_phase(
                &self.head.atomic_commit_arbiter,
            )
            .is_some()
        {
            return;
        }
        let held = [submitted, presented].map(|info| info.map(|(_, buffer_id, _, _)| buffer_id));
        self.server
            .release_superseded_dmabufs_at_last_use(|buffer_id| held.contains(&Some(buffer_id)));
    }
}
