use super::output::test_renderable_surface;
use super::*;
use crate::native_output::runtime::{
    NativeCursorOutputArbitration, NativeCursorOutputDisposition, NativeVisualWorkQueueReason,
    admit_repaint_visual_work, earliest_native_deadline, primary_redraw_requested,
    queue_visual_work, update_cursor_output_arbitration,
};
use oblivion_one::native::presentation_deadline::{PresentationTargetReason, PrimaryRefreshClaim};
use oblivion_one::native::scheduler::SchedulerCapabilities;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ReactiveHandoffOperation {
    PageflipComplete,
    Render,
    AtomicSubmit,
}

#[test]
fn matching_pageflip_and_queued_reactive_work_render_and_submit_in_one_cycle() {
    let mut scheduler = NativeFrameScheduler::new(165, 0);
    scheduler.note_async_submission(41, 1).unwrap();
    scheduler.queue_visual_work();
    let mut operations = Vec::new();

    assert!(matches!(
        scheduler.note_page_flip_completion(41, 6_060_606),
        PageFlipCompletionResult::Completed { .. }
    ));
    operations.push(ReactiveHandoffOperation::PageflipComplete);
    let decision = scheduler.decision_with_context(SchedulerFrameContext {
        pacing_mode: NativeOutputPacingMode::ReactiveDouble,
        capabilities: SchedulerCapabilities::explicit_atomic(true, true),
        presentation_target: None,
        predicted_total_cost: Duration::from_millis(100),
        now: MonotonicTimestampNs::new(6_060_606),
        render_target_available: true,
        render_ahead_allowed: false,
        ready_frame_present: false,
        ready_target_current: true,
        worker_queue_available: false,
    });
    assert_eq!(decision, SchedulerDecision::Render);
    operations.push(ReactiveHandoffOperation::Render);
    scheduler.note_async_submission(42, 6_060_607).unwrap();
    operations.push(ReactiveHandoffOperation::AtomicSubmit);

    assert_eq!(
        operations,
        [
            ReactiveHandoffOperation::PageflipComplete,
            ReactiveHandoffOperation::Render,
            ReactiveHandoffOperation::AtomicSubmit,
        ]
    );
    assert!(scheduler.page_flip_pending());
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ReactiveOracleScenario {
    IdleVisual,
    VisualWhileWorkerQueued,
    VisualWhileKernelPending,
    SameWakePageflipAndVisual,
    ProtocolOnly,
    WorkerRejection,
    Watchdog,
    SuspendRecovery,
    DirectDisabled,
    DirectActive,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ReactiveOracleEvent {
    Decision(SchedulerDecision),
    Pageflip(PageFlipCompletionResult),
    WorkerQueued,
    WorkerRejected,
    Submitted(u64),
    Suspended,
    DirectPath(crate::native_output::runtime::NativePresentationPath),
}

fn reactive_context(now_ns: u64) -> SchedulerFrameContext {
    SchedulerFrameContext {
        pacing_mode: NativeOutputPacingMode::ReactiveDouble,
        capabilities: SchedulerCapabilities::explicit_atomic(true, true),
        presentation_target: None,
        predicted_total_cost: Duration::from_millis(100),
        now: MonotonicTimestampNs::new(now_ns),
        render_target_available: true,
        render_ahead_allowed: false,
        ready_frame_present: false,
        ready_target_current: true,
        worker_queue_available: false,
    }
}

fn predictive_render_ahead_context(now_ns: u64) -> SchedulerFrameContext {
    let presentation_time = MonotonicTimestampNs::new(now_ns.saturating_add(1_000_000));
    let target = PresentationTarget {
        sequence: 2,
        presentation_time,
        submit_not_before: MonotonicTimestampNs::new(now_ns),
        render_start_deadline: MonotonicTimestampNs::new(now_ns),
        refresh_interval: Duration::from_millis(10),
        reason: PresentationTargetReason::PredictedPressure,
        clock_generation: 1,
        estimated: false,
        predicted_unreachable: false,
        physical_claim: PrimaryRefreshClaim {
            sequence: 2,
            presentation_time,
            clock_generation: 1,
        },
        selection_evidence: Default::default(),
    };
    SchedulerFrameContext {
        pacing_mode: NativeOutputPacingMode::PredictiveTriple,
        capabilities: SchedulerCapabilities::explicit_atomic(true, true),
        presentation_target: Some(target),
        predicted_total_cost: Duration::from_millis(10),
        now: MonotonicTimestampNs::new(now_ns),
        render_target_available: true,
        render_ahead_allowed: true,
        ready_frame_present: false,
        ready_target_current: true,
        worker_queue_available: false,
    }
}

fn reactive_double_oracle(scenario: ReactiveOracleScenario) -> Vec<ReactiveOracleEvent> {
    use crate::native_output::runtime::{
        NativePresentationPlanInput, plan_native_presentation_path,
    };

    let mut scheduler = NativeFrameScheduler::new(60, 0);
    let mut trace = Vec::new();
    match scenario {
        ReactiveOracleScenario::IdleVisual => {
            scheduler.queue_visual_work();
            trace.push(ReactiveOracleEvent::Decision(
                scheduler.decision_with_context(reactive_context(0)),
            ));
            scheduler.note_async_submission(41, 1).unwrap();
            trace.push(ReactiveOracleEvent::Submitted(41));
            trace.push(ReactiveOracleEvent::Decision(
                scheduler.decision_with_context(reactive_context(2)),
            ));
        }
        ReactiveOracleScenario::VisualWhileWorkerQueued => {
            scheduler.reserve_worker_submission(41, 1001).unwrap();
            trace.push(ReactiveOracleEvent::WorkerQueued);
            scheduler.queue_visual_work();
            trace.push(ReactiveOracleEvent::Decision(
                scheduler.decision_with_context(reactive_context(2)),
            ));
            assert!(scheduler.visual_work_queued());
        }
        ReactiveOracleScenario::VisualWhileKernelPending => {
            scheduler.note_async_submission(41, 1).unwrap();
            trace.push(ReactiveOracleEvent::Submitted(41));
            scheduler.queue_visual_work();
            trace.push(ReactiveOracleEvent::Decision(
                scheduler.decision_with_context(reactive_context(2)),
            ));
            assert!(scheduler.visual_work_queued());
        }
        ReactiveOracleScenario::SameWakePageflipAndVisual => {
            scheduler.note_async_submission(41, 1).unwrap();
            trace.push(ReactiveOracleEvent::Submitted(41));
            scheduler.queue_visual_work();
            trace.push(ReactiveOracleEvent::Pageflip(
                scheduler.note_page_flip_completion(41, 2),
            ));
            trace.push(ReactiveOracleEvent::Decision(
                scheduler.decision_with_context(reactive_context(2)),
            ));
            scheduler.note_async_submission(42, 3).unwrap();
            trace.push(ReactiveOracleEvent::Submitted(42));
        }
        ReactiveOracleScenario::ProtocolOnly => {
            scheduler.queue_protocol_work(1);
            let deadline = scheduler.next_deadline_ns().unwrap();
            trace.push(ReactiveOracleEvent::Decision(
                scheduler.decision_with_context(reactive_context(deadline - 1)),
            ));
            trace.push(ReactiveOracleEvent::Decision(
                scheduler.decision_with_context(reactive_context(deadline)),
            ));
            scheduler.complete_protocol_only();
            trace.push(ReactiveOracleEvent::Decision(
                scheduler.decision_with_context(reactive_context(deadline)),
            ));
        }
        ReactiveOracleScenario::WorkerRejection => {
            scheduler.reserve_worker_submission(41, 1001).unwrap();
            trace.push(ReactiveOracleEvent::WorkerQueued);
            scheduler.cancel_worker_submission(41, 1001).unwrap();
            trace.push(ReactiveOracleEvent::WorkerRejected);
            trace.push(ReactiveOracleEvent::Decision(
                scheduler.decision_with_context(reactive_context(2)),
            ));
        }
        ReactiveOracleScenario::Watchdog => {
            scheduler.note_async_submission(41, 1).unwrap();
            trace.push(ReactiveOracleEvent::Submitted(41));
            let expired_at = 1_000_000_001;
            trace.push(ReactiveOracleEvent::Decision(
                scheduler.decision_with_context(reactive_context(expired_at)),
            ));
            trace.push(ReactiveOracleEvent::Decision(
                scheduler.decision_with_context(reactive_context(expired_at + 1)),
            ));
            assert_eq!(scheduler.watchdog_timeout_count(), 1);
            assert!(scheduler.page_flip_pending());
        }
        ReactiveOracleScenario::SuspendRecovery => {
            scheduler.note_async_submission(41, 1).unwrap();
            trace.push(ReactiveOracleEvent::Submitted(41));
            scheduler.abandon_for_session_suspend();
            trace.push(ReactiveOracleEvent::Suspended);
            trace.push(ReactiveOracleEvent::Pageflip(
                scheduler.note_page_flip_completion(41, 2),
            ));
            scheduler.queue_visual_work();
            trace.push(ReactiveOracleEvent::Decision(
                scheduler.decision_with_context(reactive_context(3)),
            ));
        }
        ReactiveOracleScenario::DirectDisabled | ReactiveOracleScenario::DirectActive => {
            let direct_active = scenario == ReactiveOracleScenario::DirectActive;
            trace.push(ReactiveOracleEvent::DirectPath(
                plan_native_presentation_path(NativePresentationPlanInput {
                    direct_active,
                    direct_candidate_changed: false,
                    direct_candidate_eligible: direct_active,
                    primary_visual_work_pending: !direct_active,
                    composition_required: !direct_active,
                    cursor_changed: false,
                    cursor_hardware_usable: true,
                    cursor_visible: false,
                    atomic_commit_pending: false,
                    plane_delta_allowed: true,
                    render_ahead_requested: false,
                }),
            ));
        }
    }
    trace
}

#[test]
fn reactive_oracle_idle_visual_renders_and_submits_immediately() {
    assert_eq!(
        reactive_double_oracle(ReactiveOracleScenario::IdleVisual),
        [
            ReactiveOracleEvent::Decision(SchedulerDecision::Render),
            ReactiveOracleEvent::Submitted(41),
            ReactiveOracleEvent::Decision(SchedulerDecision::WaitForPageFlip),
        ]
    );
}

#[test]
fn reactive_oracle_visual_work_waits_while_worker_queued() {
    assert_eq!(
        reactive_double_oracle(ReactiveOracleScenario::VisualWhileWorkerQueued),
        [
            ReactiveOracleEvent::WorkerQueued,
            ReactiveOracleEvent::Decision(SchedulerDecision::WaitForWorkerQueue),
        ]
    );
}

#[test]
fn reactive_oracle_visual_work_waits_while_kernel_pending() {
    assert_eq!(
        reactive_double_oracle(ReactiveOracleScenario::VisualWhileKernelPending),
        [
            ReactiveOracleEvent::Submitted(41),
            ReactiveOracleEvent::Decision(SchedulerDecision::WaitForBuffer),
        ]
    );
}

#[test]
fn reactive_oracle_same_wake_pageflip_and_visual_handoffs_immediately() {
    assert_eq!(
        reactive_double_oracle(ReactiveOracleScenario::SameWakePageflipAndVisual),
        [
            ReactiveOracleEvent::Submitted(41),
            ReactiveOracleEvent::Pageflip(PageFlipCompletionResult::Completed {
                submitted_at_ns: 1,
            }),
            ReactiveOracleEvent::Decision(SchedulerDecision::Render),
            ReactiveOracleEvent::Submitted(42),
        ]
    );
}

#[test]
fn reactive_oracle_protocol_only_waits_for_one_refresh() {
    assert_eq!(
        reactive_double_oracle(ReactiveOracleScenario::ProtocolOnly),
        [
            ReactiveOracleEvent::Decision(SchedulerDecision::WaitForRefresh),
            ReactiveOracleEvent::Decision(SchedulerDecision::CompleteProtocolOnly),
            ReactiveOracleEvent::Decision(SchedulerDecision::Idle),
        ]
    );
}

#[test]
fn reactive_oracle_worker_rejection_restores_visual_demand() {
    assert_eq!(
        reactive_double_oracle(ReactiveOracleScenario::WorkerRejection),
        [
            ReactiveOracleEvent::WorkerQueued,
            ReactiveOracleEvent::WorkerRejected,
            ReactiveOracleEvent::Decision(SchedulerDecision::Render),
        ]
    );
}

#[test]
fn reactive_oracle_watchdog_reports_without_fabricating_completion() {
    assert_eq!(
        reactive_double_oracle(ReactiveOracleScenario::Watchdog),
        [
            ReactiveOracleEvent::Submitted(41),
            ReactiveOracleEvent::Decision(SchedulerDecision::PageFlipWatchdogExpired),
            ReactiveOracleEvent::Decision(SchedulerDecision::PageFlipWatchdogExpired),
        ]
    );
}

#[test]
fn reactive_oracle_suspend_recovery_rejects_late_pageflip() {
    assert_eq!(
        reactive_double_oracle(ReactiveOracleScenario::SuspendRecovery),
        [
            ReactiveOracleEvent::Submitted(41),
            ReactiveOracleEvent::Suspended,
            ReactiveOracleEvent::Pageflip(PageFlipCompletionResult::Stale),
            ReactiveOracleEvent::Decision(SchedulerDecision::Render),
        ]
    );
}

#[test]
fn reactive_oracle_direct_disabled_selects_composition() {
    assert_eq!(
        reactive_double_oracle(ReactiveOracleScenario::DirectDisabled),
        [ReactiveOracleEvent::DirectPath(
            crate::native_output::runtime::NativePresentationPath::CompositedPrimary,
        )]
    );
}

#[test]
fn reactive_oracle_steady_direct_remains_idle() {
    assert_eq!(
        reactive_double_oracle(ReactiveOracleScenario::DirectActive),
        [ReactiveOracleEvent::DirectPath(
            crate::native_output::runtime::NativePresentationPath::IdleDirect,
        )]
    );
}
use crate::native_output::runtime::{
    NativeRepaintDecision, NativeRepaintInputs, native_repaint_decision,
};

#[test]
fn render_ahead_requires_atomic_in_fence_support() {
    let eligible = SchedulerCapabilities::explicit_atomic(true, true);
    let missing_in_fence = SchedulerCapabilities::explicit_atomic(false, true);
    let opaque_output = SchedulerCapabilities::explicit_atomic(true, false);
    let legacy = SchedulerCapabilities::legacy();

    assert!(eligible.render_ahead_allowed());
    assert!(!missing_in_fence.render_ahead_allowed());
    assert!(!opaque_output.render_ahead_allowed());
    assert!(!legacy.render_ahead_allowed());
}

#[test]
fn worker_queued_reservation_is_not_kernel_pageflip_pending() {
    let mut scheduler = oblivion_one::native::scheduler::NativeFrameScheduler::new(60, 0);
    scheduler
        .reserve_worker_submission(41, 1001)
        .expect("worker reservation should be accepted");

    assert!(!scheduler.page_flip_pending());
    assert!(scheduler.worker_submission_queued());
    assert_eq!(scheduler.pending_page_flip_token(), None);
    assert_eq!(
        scheduler.state(),
        oblivion_one::native::scheduler::SchedulerState::WorkerQueued
    );
    assert_eq!(
        scheduler.decision(1),
        oblivion_one::native::scheduler::SchedulerDecision::WaitForWorkerQueue
    );
}

#[test]
fn worker_success_confirms_kernel_submission() {
    let mut scheduler = oblivion_one::native::scheduler::NativeFrameScheduler::new(60, 0);
    scheduler.reserve_worker_submission(42, 1002).unwrap();
    scheduler
        .confirm_kernel_submission(42, 20)
        .expect("worker success should confirm kernel submission");

    assert!(!scheduler.worker_submission_queued());
    assert!(scheduler.page_flip_pending());
    assert_eq!(scheduler.pending_page_flip_token(), Some(42));
    assert_eq!(
        scheduler.state(),
        oblivion_one::native::scheduler::SchedulerState::PageFlipPending
    );
}

#[test]
fn worker_rejection_cancels_only_queued_reservation() {
    let mut scheduler = oblivion_one::native::scheduler::NativeFrameScheduler::new(60, 0);
    scheduler.reserve_worker_submission(43, 1003).unwrap();
    scheduler.cancel_worker_submission(43, 1003).unwrap();

    assert!(!scheduler.worker_submission_queued());
    assert!(!scheduler.page_flip_pending());
}

#[test]
fn queued_cancellation_restores_visual_work() {
    let mut scheduler = oblivion_one::native::scheduler::NativeFrameScheduler::new(60, 0);
    scheduler.reserve_worker_submission(44, 1004).unwrap();
    scheduler.cancel_worker_submission(44, 1004).unwrap();

    assert!(scheduler.visual_work_queued());
    assert_eq!(
        scheduler.decision(1),
        oblivion_one::native::scheduler::SchedulerDecision::Render
    );
}

#[test]
fn worker_success_confirms_kernel_submission_and_queued_cancel_is_rejected() {
    let mut scheduler = oblivion_one::native::scheduler::NativeFrameScheduler::new(60, 0);
    scheduler.reserve_worker_submission(42, 1002).unwrap();
    scheduler
        .confirm_kernel_submission(42, 20)
        .expect("worker success should confirm kernel submission");

    assert_eq!(
        scheduler.submission_reservation_state(),
        oblivion_one::native::scheduler::SubmissionReservationState::KernelSubmitted {
            token: 42,
            transaction_id: 1002,
        }
    );
    assert!(!scheduler.worker_submission_queued());
    assert!(scheduler.page_flip_pending());
    assert_eq!(scheduler.pending_page_flip_token(), Some(42));
    assert_eq!(
        scheduler.cancel_worker_submission(42, 1002),
        Err("worker reservation is not queued")
    );
}

#[test]
fn worker_rejection_cancels_reservation_and_restores_visual_work() {
    let mut scheduler = oblivion_one::native::scheduler::NativeFrameScheduler::new(60, 0);
    scheduler.reserve_worker_submission(43, 1003).unwrap();
    scheduler.cancel_worker_submission(43, 1003).unwrap();

    assert_eq!(
        scheduler.submission_reservation_state(),
        oblivion_one::native::scheduler::SubmissionReservationState::None
    );
    assert!(scheduler.visual_work_queued());
    assert!(!scheduler.page_flip_pending());
}

#[test]
fn shutdown_worker_abandonment_does_not_requeue_visual_work() {
    let mut scheduler = oblivion_one::native::scheduler::NativeFrameScheduler::new(60, 0);
    scheduler.reserve_worker_submission(44, 1004).unwrap();
    scheduler
        .abandon_worker_submission(44, 1004)
        .expect("shutdown abandonment should cancel the reservation");

    assert_eq!(
        scheduler.submission_reservation_state(),
        oblivion_one::native::scheduler::SubmissionReservationState::None
    );
    assert!(!scheduler.visual_work_queued());
    assert_eq!(scheduler.pending_page_flip_token(), None);
}

#[test]
fn kernel_submitted_token_cannot_be_canceled_as_queued() {
    let mut scheduler = oblivion_one::native::scheduler::NativeFrameScheduler::new(60, 0);
    scheduler.reserve_worker_submission(45, 1005).unwrap();
    scheduler.confirm_kernel_submission(45, 20).unwrap();

    assert_eq!(
        scheduler.cancel_worker_submission(45, 1005),
        Err("worker reservation is not queued")
    );
    assert!(scheduler.page_flip_pending());
}

#[test]
fn native_xrgb_copy_preserves_ignored_high_byte_for_fast_row_copy() {
    let frame = [0x7f11_2233];
    let mut bytes = [0; 4];

    copy_argb_frame_to_xrgb_mapping(&frame, 1, 1, 4, &mut bytes).unwrap();

    assert_eq!(bytes, 0x7f11_2233u32.to_ne_bytes());
}

#[test]
fn native_xrgb_copy_damage_updates_only_requested_rectangles() {
    let frame = [0xff00_0001, 0xff00_0002, 0xff00_0003, 0xff00_0004];
    let untouched = 0xa5;
    let mut bytes = [untouched; 16];

    let copied = copy_argb_frame_to_xrgb_mapping_damage(
        &frame,
        2,
        2,
        8,
        &mut bytes,
        NativeFrameCopyDamage::Rects(&[NativeDamageRect {
            x: 1,
            y: 0,
            width: 1,
            height: 2,
        }]),
    )
    .unwrap();

    assert_eq!(copied, 8);
    assert_eq!(&bytes[0..4], &[untouched; 4]);
    assert_eq!(&bytes[4..8], &0xff00_0002u32.to_ne_bytes());
    assert_eq!(&bytes[8..12], &[untouched; 4]);
    assert_eq!(&bytes[12..16], &0xff00_0004u32.to_ne_bytes());
}

#[test]
fn native_xrgb_copy_damage_caps_overlapping_rects_at_full_frame_copy() {
    let frame = [0xff00_0001, 0xff00_0002, 0xff00_0003, 0xff00_0004];
    let mut bytes = [0; 16];

    let copied = copy_argb_frame_to_xrgb_mapping_damage(
        &frame,
        2,
        2,
        8,
        &mut bytes,
        NativeFrameCopyDamage::Rects(&[
            NativeDamageRect {
                x: 0,
                y: 0,
                width: 2,
                height: 2,
            },
            NativeDamageRect {
                x: 0,
                y: 0,
                width: 2,
                height: 2,
            },
        ]),
    )
    .unwrap();

    assert_eq!(copied, 16);
    assert_eq!(&bytes[0..4], &0xff00_0001u32.to_ne_bytes());
    assert_eq!(&bytes[4..8], &0xff00_0002u32.to_ne_bytes());
    assert_eq!(&bytes[8..12], &0xff00_0003u32.to_ne_bytes());
    assert_eq!(&bytes[12..16], &0xff00_0004u32.to_ne_bytes());
}

#[test]
fn native_frame_renderer_repairs_surface_bounds_change_with_partial_scene_rebuild() {
    let mut renderer = NativeFrameRenderer::default();
    let initial_surface = test_renderable_surface(7, 0, 0, 4, 4, RenderableSurfaceDamage::Full);

    let initial = renderer.render_frame(NativeFrameRequest {
        width: 96,
        height: 96,
        surfaces: &[initial_surface],
        external_overlay_surface_ids: Vec::new(),
        special_workspace_dim: oblivion_one::compositor::SpecialWorkspaceDim::default(),
        visual_state: DesktopVisualState::wallpaper_only(),
        render_generation: 1,
        client_cursor: None,
    });
    assert_eq!(initial.scene_rebuild_kind, DesktopSceneRebuildKind::Full);

    let moved_surface = test_renderable_surface(
        7,
        2,
        0,
        4,
        4,
        RenderableSurfaceDamage::Partial(vec![SurfaceDamageRect {
            x: 0,
            y: 0,
            width: 1,
            height: 1,
        }]),
    );

    let moved = renderer.render_frame(NativeFrameRequest {
        width: 96,
        height: 96,
        surfaces: &[moved_surface],
        external_overlay_surface_ids: Vec::new(),
        special_workspace_dim: oblivion_one::compositor::SpecialWorkspaceDim::default(),
        visual_state: DesktopVisualState::wallpaper_only(),
        render_generation: 2,
        client_cursor: None,
    });

    assert_eq!(moved.scene_rebuild_kind, DesktopSceneRebuildKind::Partial);
    assert_eq!(moved.frame_copy_kind, DesktopFrameCopyKind::Partial);
}

#[test]
fn native_frame_renderer_reports_full_scene_rebuild_when_surface_identity_changes() {
    let mut renderer = NativeFrameRenderer::default();
    let initial_surface = test_renderable_surface(7, 0, 0, 4, 4, RenderableSurfaceDamage::Full);

    let initial = renderer.render_frame(NativeFrameRequest {
        width: 96,
        height: 96,
        surfaces: &[initial_surface],
        external_overlay_surface_ids: Vec::new(),
        special_workspace_dim: oblivion_one::compositor::SpecialWorkspaceDim::default(),
        visual_state: DesktopVisualState::wallpaper_only(),
        render_generation: 1,
        client_cursor: None,
    });
    assert_eq!(initial.scene_rebuild_kind, DesktopSceneRebuildKind::Full);

    let replacement_surface = test_renderable_surface(
        8,
        0,
        0,
        4,
        4,
        RenderableSurfaceDamage::Partial(vec![SurfaceDamageRect {
            x: 0,
            y: 0,
            width: 1,
            height: 1,
        }]),
    );

    let replacement = renderer.render_frame(NativeFrameRequest {
        width: 96,
        height: 96,
        surfaces: &[replacement_surface],
        external_overlay_surface_ids: Vec::new(),
        special_workspace_dim: oblivion_one::compositor::SpecialWorkspaceDim::default(),
        visual_state: DesktopVisualState::wallpaper_only(),
        render_generation: 2,
        client_cursor: None,
    });

    assert_eq!(
        replacement.scene_rebuild_kind,
        DesktopSceneRebuildKind::Full
    );
}

#[test]
fn atomic_cursor_upload_clears_unused_pixels() {
    let pixels = [0xff11_2233, 0x8044_5566, 0xff77_8899, 0];

    let bytes = native_cursor_argb_bytes(&pixels, 2, 2, 4, 4, 16).unwrap();

    assert_eq!(&bytes[0..4], &0xff11_2233u32.to_ne_bytes());
    assert_eq!(&bytes[4..8], &0x8044_5566u32.to_ne_bytes());
    assert_eq!(&bytes[16..20], &0xff77_8899u32.to_ne_bytes());
    assert_eq!(&bytes[20..24], &0u32.to_ne_bytes());
    assert!(bytes[24..].iter().all(|byte| *byte == 0));
}

#[test]
fn native_input_coalesces_consecutive_relative_motion_events() {
    let events = coalesce_pointer_motion_events(vec![
        NativeHardwareInputEvent::PointerMotion(PointerMotionSample::relative(
            10,
            RelativeMotion {
                dx: 1.0,
                dy: 0.0,
                dx_unaccelerated: 2.0,
                dy_unaccelerated: 0.0,
            },
        )),
        NativeHardwareInputEvent::PointerMotion(PointerMotionSample::relative(
            20,
            RelativeMotion {
                dx: 0.0,
                dy: 2.0,
                dx_unaccelerated: 0.0,
                dy_unaccelerated: 3.0,
            },
        )),
        NativeHardwareInputEvent::PointerMotion(PointerMotionSample::relative(
            30,
            RelativeMotion {
                dx: 3.0,
                dy: 4.0,
                dx_unaccelerated: 5.0,
                dy_unaccelerated: 6.0,
            },
        )),
    ]);

    assert_eq!(
        events,
        vec![NativeHardwareInputEvent::PointerMotion(
            PointerMotionSample::relative(
                30,
                RelativeMotion {
                    dx: 4.0,
                    dy: 6.0,
                    dx_unaccelerated: 7.0,
                    dy_unaccelerated: 9.0,
                },
            )
        )]
    );
}

#[test]
fn native_pointer_motion_sample_keeps_relative_delta_when_cursor_clamps_at_edge() {
    let mut input = NativeInputState::new(320, 200);
    let sample = PointerMotionSample::relative(
        42,
        RelativeMotion {
            dx: 1_000.0,
            dy: -1_000.0,
            dx_unaccelerated: 1_200.0,
            dy_unaccelerated: -1_200.0,
        },
    );

    let effect = input.handle_hardware_input_event(NativeHardwareInputEvent::PointerMotion(sample));

    assert_eq!(effect.pointer_motion, Some((319.0, 0.0)));
    assert_eq!(effect.relative_motion, Some(sample.relative.unwrap()));
}

#[test]
fn native_input_coalescing_preserves_button_boundaries() {
    let events = coalesce_pointer_motion_events(vec![
        NativeHardwareInputEvent::PointerMotion(PointerMotionSample::relative(
            10,
            RelativeMotion::accelerated_only(1.0, 0.0),
        )),
        NativeHardwareInputEvent::PointerButton {
            button: u32::from(BTN_LEFT),
            pressed: true,
        },
        NativeHardwareInputEvent::PointerMotion(PointerMotionSample::relative(
            20,
            RelativeMotion::accelerated_only(0.0, 2.0),
        )),
    ]);

    assert_eq!(
        events,
        vec![
            NativeHardwareInputEvent::PointerMotion(PointerMotionSample::relative(
                10,
                RelativeMotion::accelerated_only(1.0, 0.0),
            )),
            NativeHardwareInputEvent::PointerButton {
                button: u32::from(BTN_LEFT),
                pressed: true,
            },
            NativeHardwareInputEvent::PointerMotion(PointerMotionSample::relative(
                20,
                RelativeMotion::accelerated_only(0.0, 2.0),
            )),
        ]
    );
}

#[test]
fn native_input_coalesces_consecutive_absolute_motion_to_latest_position() {
    let events = coalesce_pointer_motion_events(vec![
        NativeHardwareInputEvent::PointerMotion(PointerMotionSample::absolute(10, 12.0, 30.0)),
        NativeHardwareInputEvent::PointerMotion(PointerMotionSample::absolute(20, 18.0, 35.0)),
    ]);

    assert_eq!(
        events,
        vec![NativeHardwareInputEvent::PointerMotion(
            PointerMotionSample::absolute(20, 18.0, 35.0)
        )]
    );
}

#[test]
fn input_event_paths_select_only_real_keyboard_and_mouse_devices() {
    let root = std::env::var_os("CARGO_TARGET_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("target"))
        .join("native-input-tests")
        .join(std::process::id().to_string());
    let dev_root = root.join("dev-input");
    let udev_root = root.join("udev-data");
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(&dev_root).unwrap();
    fs::create_dir_all(&udev_root).unwrap();
    fs::write(dev_root.join("event3"), "").unwrap();
    fs::write(dev_root.join("event4"), "").unwrap();
    fs::write(dev_root.join("event12"), "").unwrap();
    fs::write(dev_root.join("event13"), "").unwrap();
    fs::write(udev_root.join("c13:67"), "E:ID_INPUT_MOUSE=1\n").unwrap();
    fs::write(udev_root.join("c13:68"), "E:ID_INPUT_KEYBOARD=1\n").unwrap();
    fs::write(udev_root.join("c13:76"), "E:ID_INPUT=1\n").unwrap();
    fs::write(
        udev_root.join("c13:77"),
        "E:ID_INPUT_MOUSE=1\nE:LIBINPUT_IGNORE_DEVICE=1\n",
    )
    .unwrap();

    let paths = input_event_paths_with_udev(&dev_root, &udev_root);
    let names = paths
        .iter()
        .map(|path| path.file_name().unwrap().to_string_lossy().to_string())
        .collect::<Vec<_>>();
    let _ = fs::remove_dir_all(&root);

    assert_eq!(names, ["event3", "event4"]);
}

#[test]
fn native_repaint_decision_skips_visible_frame_callback_without_damage() {
    assert_eq!(
        native_repaint_decision(NativeRepaintInputs {
            accepted_clients: false,
            render_generation_changed: false,
            pending_frame_work: true,
            only_pending_surface_frame_callbacks: true,
            redraw_requested: false,
            cursor_work_pending: false,
            effect_work_pending: false,
            effect_dirty_region: oblivion_one::effects::EffectRegion::empty(),
            page_flip_pending: false,
            workspace_animation_work: false,
        }),
        NativeRepaintDecision {
            repaint: false,
            protocol_only_present: true,
        }
    );
}

#[test]
fn accepting_client_without_visual_work_does_not_request_repaint() {
    assert_eq!(
        native_repaint_decision(NativeRepaintInputs {
            accepted_clients: true,
            render_generation_changed: false,
            pending_frame_work: false,
            only_pending_surface_frame_callbacks: false,
            redraw_requested: false,
            cursor_work_pending: false,
            effect_work_pending: false,
            effect_dirty_region: oblivion_one::effects::EffectRegion::empty(),
            page_flip_pending: false,
            workspace_animation_work: false,
        }),
        NativeRepaintDecision {
            repaint: false,
            protocol_only_present: false,
        }
    );
}

#[test]
fn native_repaint_decision_paints_non_callback_pending_frame_work() {
    assert_eq!(
        native_repaint_decision(NativeRepaintInputs {
            accepted_clients: false,
            render_generation_changed: false,
            pending_frame_work: true,
            only_pending_surface_frame_callbacks: false,
            redraw_requested: false,
            cursor_work_pending: false,
            effect_work_pending: false,
            effect_dirty_region: oblivion_one::effects::EffectRegion::empty(),
            page_flip_pending: false,
            workspace_animation_work: false,
        }),
        NativeRepaintDecision {
            repaint: true,
            protocol_only_present: false,
        }
    );
}

#[test]
fn native_repaint_decision_paints_visual_changes_even_with_frame_callback() {
    assert_eq!(
        native_repaint_decision(NativeRepaintInputs {
            accepted_clients: false,
            render_generation_changed: true,
            pending_frame_work: true,
            only_pending_surface_frame_callbacks: true,
            redraw_requested: false,
            cursor_work_pending: false,
            effect_work_pending: false,
            effect_dirty_region: oblivion_one::effects::EffectRegion::empty(),
            page_flip_pending: false,
            workspace_animation_work: false,
        }),
        NativeRepaintDecision {
            repaint: true,
            protocol_only_present: false,
        }
    );
}

#[test]
fn native_repaint_decision_continues_workspace_animation_without_other_work() {
    let decision = native_repaint_decision(NativeRepaintInputs {
        accepted_clients: false,
        render_generation_changed: false,
        pending_frame_work: false,
        only_pending_surface_frame_callbacks: false,
        redraw_requested: false,
        cursor_work_pending: false,
        effect_work_pending: false,
        effect_dirty_region: oblivion_one::effects::EffectRegion::empty(),
        page_flip_pending: false,
        workspace_animation_work: true,
    });

    assert_eq!(
        decision,
        NativeRepaintDecision {
            repaint: true,
            protocol_only_present: false,
        }
    );
}

#[test]
fn native_repaint_decision_paints_cursor_work_without_primary_work() {
    assert_eq!(
        native_repaint_decision(NativeRepaintInputs {
            accepted_clients: false,
            render_generation_changed: false,
            pending_frame_work: false,
            only_pending_surface_frame_callbacks: false,
            redraw_requested: false,
            cursor_work_pending: true,
            effect_work_pending: false,
            effect_dirty_region: oblivion_one::effects::EffectRegion::empty(),
            page_flip_pending: false,
            workspace_animation_work: false,
        }),
        NativeRepaintDecision {
            repaint: true,
            protocol_only_present: false,
        }
    );
}

#[test]
fn native_repaint_decision_waits_for_pending_pageflip_before_repaint() {
    assert_eq!(
        native_repaint_decision(NativeRepaintInputs {
            accepted_clients: false,
            render_generation_changed: true,
            pending_frame_work: true,
            only_pending_surface_frame_callbacks: false,
            redraw_requested: true,
            cursor_work_pending: false,
            effect_work_pending: false,
            effect_dirty_region: oblivion_one::effects::EffectRegion::empty(),
            page_flip_pending: true,
            workspace_animation_work: false,
        }),
        NativeRepaintDecision {
            repaint: false,
            protocol_only_present: false,
        }
    );
}

#[test]
fn predictive_o1_retry_never_renders_without_active_frame() {
    let mut pacing = NativeFramePacing::from_env();
    let mut scheduler = NativeFrameScheduler::new(165, 0);
    pacing.queue_visual(1, 1);
    scheduler.queue_visual_work();

    // This is the recoverable, pre-backend exit from an unreachable submit
    // window.  It clears pacing ownership while the scheduler still owns the
    // visual retry.
    pacing.cancel_unsubmitted_render();
    let mut queued_redraw_requested = true;

    let primary_redraw = primary_redraw_requested(false, queued_redraw_requested, false, false);
    let repaint = native_repaint_decision(NativeRepaintInputs {
        accepted_clients: false,
        render_generation_changed: false,
        pending_frame_work: false,
        only_pending_surface_frame_callbacks: false,
        redraw_requested: primary_redraw,
        cursor_work_pending: false,
        effect_work_pending: false,
        effect_dirty_region: oblivion_one::effects::EffectRegion::empty(),
        page_flip_pending: false,
        workspace_animation_work: false,
    });
    assert!(
        queued_redraw_requested && repaint.repaint,
        "queued redraw retry must be admitted as visual work"
    );

    if repaint.repaint {
        admit_repaint_visual_work(
            &mut pacing,
            &mut scheduler,
            2,
            1,
            primary_redraw,
            repaint.repaint,
            &mut queued_redraw_requested,
            false,
            false,
        )
        .expect("retry admission pairs scheduler and pacing ownership");
    }
    assert!(scheduler.visual_work_queued());
    pacing.note_render_decision(NativeOutputPacingMode::PredictiveTriple, true);
    pacing
        .begin_render_attempt(NativeOutputPacingMode::PredictiveTriple, true)
        .expect("RenderAhead must have a pacing identity");
}

#[test]
fn worker_requeue_without_successor_restores_pacing_identity() {
    let mut pacing = NativeFramePacing::from_env();
    let mut scheduler = NativeFrameScheduler::new(165, 0);
    pacing.queue_visual(1, 1);
    scheduler.queue_visual_work();
    let ticket = pacing
        .reserve_worker_submission(false)
        .expect("pacing worker reservation")
        .expect("pacing worker ticket");
    scheduler
        .reserve_worker_submission(41, 1001)
        .expect("scheduler worker reservation");

    assert!(pacing.cancel_worker_submission(Some(ticket)));
    scheduler
        .cancel_worker_submission(41, 1001)
        .expect("scheduler cancellation requeues visual work");
    assert!(scheduler.visual_work_queued());
    assert!(pacing.active.is_none());

    queue_visual_work(
        &mut pacing,
        &mut scheduler,
        2,
        1,
        NativeVisualWorkQueueReason::WorkerRequeue,
    )
    .expect("worker retry pairs visual ownership");
    assert!(scheduler.visual_work_queued());
    assert!(pacing.active.is_some());
}

#[test]
fn safe_worker_abandonment_does_not_create_a_successor_identity() {
    let mut pacing = NativeFramePacing::from_env();
    let mut scheduler = NativeFrameScheduler::new(165, 0);
    pacing.queue_visual(1, 1);
    scheduler.queue_visual_work();
    let ticket = pacing
        .reserve_worker_submission(false)
        .expect("pacing worker reservation")
        .expect("pacing worker ticket");
    scheduler
        .reserve_worker_submission(41, 1001)
        .expect("scheduler worker reservation");

    assert!(pacing.abandon_worker_submission(Some(ticket)));
    scheduler
        .abandon_worker_submission(41, 1001)
        .expect("safe scheduler abandonment");
    assert!(!scheduler.visual_work_queued());
    assert!(pacing.active.is_none());
}

#[test]
fn predictive_o1_queue_ownership_seeded_stress() {
    let mut pacing = NativeFramePacing::from_env();
    let mut scheduler = NativeFrameScheduler::new(165, 0);
    let mut worker_ticket = None;
    let mut worker_identity = None;
    let mut pending_token = None;
    let mut queued_retry = false;
    let mut seed = 0x9e37_79b9_u64;

    for step in 0..5_000_u64 {
        seed = seed
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        let now_ns = step.saturating_add(1);

        // A recoverable render exit returns to the cycle boundary.  The next
        // admission must repair the pair before asking the scheduler for an
        // actionable decision.
        if queued_retry {
            queue_visual_work(
                &mut pacing,
                &mut scheduler,
                now_ns,
                step,
                NativeVisualWorkQueueReason::QueuedRedrawRetry,
            )
            .expect("retry admission preserves the visual ownership pair");
            queued_retry = false;
        }

        match seed % 7 {
            0 | 1 => {
                queue_visual_work(
                    &mut pacing,
                    &mut scheduler,
                    now_ns,
                    step,
                    NativeVisualWorkQueueReason::SceneRepaint,
                )
                .expect("scene repaint admission preserves the visual ownership pair");
            }
            2 if worker_ticket.is_none()
                && pending_token.is_none()
                && pacing.active.is_some()
                && scheduler.visual_work_queued() =>
            {
                let token = 10_000 + step;
                let transaction_id = 20_000 + step;
                let ticket = pacing
                    .reserve_worker_submission(false)
                    .expect("pacing worker reservation")
                    .expect("active visual has a worker ticket");
                scheduler
                    .reserve_worker_submission(token, transaction_id)
                    .expect("scheduler worker reservation");
                worker_ticket = Some(ticket);
                worker_identity = Some((token, transaction_id));
            }
            3 => {
                if let (Some(ticket), Some((token, transaction_id))) =
                    (worker_ticket.take(), worker_identity.take())
                {
                    if seed & 1 == 0 {
                        pacing
                            .note_worker_submit_exact(
                                Some(ticket),
                                token,
                                now_ns,
                                NativeOutputPacingMode::PredictiveTriple,
                            )
                            .expect("worker success settles the exact pacing ticket");
                        scheduler
                            .confirm_kernel_submission(token, now_ns)
                            .expect("worker success settles the exact scheduler ticket");
                        pending_token = Some(token);
                    } else if seed & 2 == 0 && !scheduler.visual_work_queued() {
                        assert!(pacing.abandon_worker_submission(Some(ticket)));
                        scheduler
                            .abandon_worker_submission(token, transaction_id)
                            .expect("safe worker abandonment does not requeue");
                    } else {
                        assert!(pacing.cancel_worker_submission(Some(ticket)));
                        scheduler
                            .cancel_worker_submission(token, transaction_id)
                            .expect("worker cancellation requeues visual work");
                        queue_visual_work(
                            &mut pacing,
                            &mut scheduler,
                            now_ns,
                            step,
                            NativeVisualWorkQueueReason::WorkerRequeue,
                        )
                        .expect("worker requeue restores pacing ownership");
                    }
                }
            }
            4 if pending_token.is_some() => {
                let token = pending_token.take().expect("pending token");
                assert!(matches!(
                    scheduler.complete_kernel_pageflip(token, now_ns),
                    PageFlipCompletionResult::Completed { .. }
                ));
            }
            5 if scheduler.visual_work_queued() && pending_token.is_some() => {
                let decision =
                    scheduler.decision_with_context(predictive_render_ahead_context(now_ns));
                if decision == SchedulerDecision::RenderAhead {
                    assert!(
                        pacing.active.is_some(),
                        "RenderAhead at step {step} lost its pacing identity"
                    );
                    pacing.cancel_unsubmitted_render();
                    queued_retry = true;
                }
            }
            6 if scheduler.visual_work_queued()
                && pending_token.is_some()
                && pacing.active.is_some() =>
            {
                pacing.note_render_decision(NativeOutputPacingMode::PredictiveTriple, true);
                pacing
                    .begin_render_attempt(NativeOutputPacingMode::PredictiveTriple, true)
                    .expect("ready transition starts from the paired active identity");
                scheduler.note_render_ahead_ready();
                pacing.note_ready_frame(now_ns, true);
                assert!(pacing.ready.is_some());
                assert!(pacing.abandon_ready_frame());
                scheduler.discard_ready_frame();
            }
            _ => {}
        }

        if !queued_retry && scheduler.visual_work_queued() && pending_token.is_some() {
            let decision = scheduler.decision_with_context(predictive_render_ahead_context(now_ns));
            if decision == SchedulerDecision::RenderAhead {
                assert!(
                    pacing.active.is_some(),
                    "RenderAhead at step {step} lost its pacing identity"
                );
            }
        }
    }
}

#[test]
fn continuous_effect_work_requests_a_compositor_owned_frame() {
    assert_eq!(
        native_repaint_decision(NativeRepaintInputs {
            accepted_clients: false,
            render_generation_changed: false,
            pending_frame_work: false,
            only_pending_surface_frame_callbacks: false,
            redraw_requested: false,
            cursor_work_pending: false,
            effect_work_pending: true,
            effect_dirty_region: oblivion_one::effects::EffectRegion::from_rect(
                oblivion_one::effects::EffectRect::new(10, 10, 20, 20).unwrap(),
            ),
            page_flip_pending: false,
            workspace_animation_work: false,
        }),
        NativeRepaintDecision {
            repaint: true,
            protocol_only_present: false,
        }
    );
}

#[test]
fn cursor_output_work_waits_for_the_next_output_deadline() {
    let mut arbitration = NativeCursorOutputArbitration::default();

    arbitration.request(1, 1_000, 2_000);

    assert_eq!(arbitration.deadline_ns(), Some(2_000));
    assert_eq!(arbitration.wake_deadline_ns(1_999), Some(2_000));
    assert_eq!(
        arbitration.disposition(1_999, false, true),
        NativeCursorOutputDisposition::DeferForPrimary
    );
    assert_eq!(
        arbitration.disposition(2_000, false, true),
        NativeCursorOutputDisposition::SubmitPlaneDelta
    );
}

#[test]
fn matured_cursor_debt_keeps_primary_progress_authority_without_timer_polling() {
    let mut arbitration = NativeCursorOutputArbitration::default();
    arbitration.request(7, 1_000, 2_000);

    assert!(arbitration.pending());
    assert!(arbitration.due(2_000));
    assert_eq!(
        arbitration.disposition(2_000, true, true),
        NativeCursorOutputDisposition::PiggybackPrimary
    );
    assert_eq!(arbitration.wake_deadline_ns(2_000), None);
    assert!(arbitration.pending());
}

#[test]
fn matured_hardware_cursor_debt_remains_actionable_without_a_timer() {
    let mut arbitration = NativeCursorOutputArbitration::default();
    arbitration.request(7, 1_000, 2_000);

    assert_eq!(
        arbitration.disposition(2_000, false, true),
        NativeCursorOutputDisposition::SubmitPlaneDelta
    );
    assert_eq!(arbitration.wake_deadline_ns(2_000), None);
    arbitration.consume(7);
    assert!(!arbitration.pending());
}

#[test]
fn matured_software_cursor_debt_progresses_without_a_timer() {
    let mut arbitration = NativeCursorOutputArbitration::default();
    arbitration.request(7, 1_000, 2_000);
    arbitration.set_software_overlay_pending(true);

    assert_eq!(
        arbitration.disposition(2_000, false, false),
        NativeCursorOutputDisposition::SoftwareOverlay
    );
    assert_eq!(arbitration.wake_deadline_ns(2_000), None);
    assert!(arbitration.pending());
}

#[test]
fn software_cursor_work_does_not_open_a_hardware_cursor_deadline() {
    let mut arbitration = NativeCursorOutputArbitration::default();
    let scheduler = NativeFrameScheduler::new(165, 0);

    let (changed, deadline_due, cursor_work_pending) = update_cursor_output_arbitration(
        &mut arbitration,
        crate::native_output::runtime::NativeCursorSchedulingPolicy::Software,
        2,
        1,
        1_000,
        &scheduler,
        false,
        false,
        None,
    );

    assert!(!changed);
    assert!(!deadline_due);
    assert!(!cursor_work_pending);
    assert!(!arbitration.pending());
}

#[test]
fn software_client_cursor_work_keeps_the_existing_deadline_path() {
    let mut arbitration = NativeCursorOutputArbitration::default();
    let scheduler = NativeFrameScheduler::new(165, 0);

    let (changed, deadline_due, cursor_work_pending) = update_cursor_output_arbitration(
        &mut arbitration,
        crate::native_output::runtime::NativeCursorSchedulingPolicy::Software,
        0,
        0,
        1_000,
        &scheduler,
        true,
        false,
        None,
    );

    assert!(changed);
    assert!(!deadline_due);
    assert!(!cursor_work_pending);
    assert!(arbitration.pending());
}

#[test]
fn primary_work_has_right_of_first_refusal_at_the_cursor_deadline() {
    let mut arbitration = NativeCursorOutputArbitration::default();
    arbitration.request(7, 1_000, 2_000);

    assert_eq!(
        arbitration.disposition(1_100, true, true),
        NativeCursorOutputDisposition::PiggybackPrimary
    );
    assert_eq!(
        arbitration.disposition(2_000, true, true),
        NativeCursorOutputDisposition::PiggybackPrimary
    );
}

#[test]
fn cursor_requests_coalesce_and_software_uses_the_same_deadline() {
    let mut arbitration = NativeCursorOutputArbitration::default();
    arbitration.request(1, 1_000, 2_000);
    arbitration.request(2, 1_100, 3_000);

    assert_eq!(arbitration.desired_epoch(), 2);
    assert_eq!(arbitration.deadline_ns(), Some(2_000));
    assert_eq!(arbitration.wake_deadline_ns(1_999), Some(2_000));
    assert_eq!(arbitration.wake_deadline_ns(2_000), None);
    assert_eq!(
        arbitration.disposition(2_000, false, false),
        NativeCursorOutputDisposition::SoftwareOverlay
    );
}

#[test]
fn consume_clears_pending_cursor_work_but_preserves_cumulative_metrics() {
    let mut arbitration = NativeCursorOutputArbitration::default();
    arbitration.request(1, 1_000, 2_000);
    arbitration.request(2, 1_100, 2_000);
    arbitration.note_disposition(NativeCursorOutputDisposition::SubmitPlaneDelta);
    arbitration.note_plane_delta_submission();

    arbitration.consume(2);

    assert!(!arbitration.pending());
    assert_eq!(arbitration.deadline_ns(), None);
    assert_eq!(arbitration.desired_epoch(), 0);
    assert_eq!(arbitration.response_windows_opened(), 1);
    assert_eq!(arbitration.changes_coalesced(), 1);
    assert_eq!(arbitration.plane_delta_plans(), 1);
    assert_eq!(arbitration.plane_delta_submissions(), 1);
    assert_eq!(arbitration.idle_hardware_updates(), 1);
}

#[test]
fn cursor_deadline_is_selected_for_an_idle_reactor_wakeup() {
    let mut arbitration = NativeCursorOutputArbitration::default();
    arbitration.request(1, 1_000, 2_000);

    assert_eq!(
        earliest_native_deadline(Some(10_000), arbitration.deadline_ns()),
        Some(2_000)
    );
}

#[test]
fn input_without_a_cursor_or_primary_response_produces_no_output_transaction() {
    let arbitration = NativeCursorOutputArbitration::default();

    assert_eq!(
        arbitration.disposition(3_000, false, true),
        NativeCursorOutputDisposition::Noop
    );
}

#[test]
fn button_cursor_and_later_primary_response_share_one_output_opportunity() {
    let mut arbitration = NativeCursorOutputArbitration::default();

    // Input delivery is immediate; only output submission is arbitrated.
    let button_delivered = true;
    arbitration.request(11, 100, 6_060_606);
    assert!(button_delivered);
    assert_eq!(
        arbitration.disposition(200, false, true),
        NativeCursorOutputDisposition::DeferForPrimary
    );
    assert_eq!(
        arbitration.disposition(3_000_000, true, true),
        NativeCursorOutputDisposition::PiggybackPrimary
    );
}

#[test]
fn one_thousand_pointer_updates_coalesce_before_the_primary_deadline() {
    let mut arbitration = NativeCursorOutputArbitration::default();
    for generation in 1..=1_000 {
        arbitration.request(generation, generation, 6_060_606);
    }

    assert_eq!(arbitration.desired_epoch(), 1_000);
    assert_eq!(arbitration.changes_coalesced(), 999);
    assert_eq!(
        arbitration.disposition(3_000_000, true, true),
        NativeCursorOutputDisposition::PiggybackPrimary
    );
}

#[test]
fn one_thousand_hardware_cursor_updates_keep_one_scheduler_window() {
    let mut arbitration = NativeCursorOutputArbitration::default();
    let scheduler = NativeFrameScheduler::new(165, 0);
    let first_deadline = scheduler.next_refresh_deadline_ns(1_000);

    arbitration.request_hardware(1, 1_001, first_deadline);
    for epoch in 2..=1_000 {
        arbitration.request_hardware(epoch, 1_000 + epoch, first_deadline.saturating_add(10_000));
    }

    assert_eq!(arbitration.deadline_ns(), Some(first_deadline));
    assert_eq!(arbitration.desired_epoch(), 1_000);
    assert_eq!(arbitration.response_windows_opened(), 1);
    assert_eq!(arbitration.changes_coalesced(), 999);
    assert_eq!(
        arbitration.disposition(first_deadline.saturating_sub(1), false, true),
        NativeCursorOutputDisposition::DeferForPrimary
    );
    assert_eq!(
        arbitration.disposition(first_deadline, false, true),
        NativeCursorOutputDisposition::SubmitPlaneDelta
    );
}

#[test]
fn one_hundred_cursor_changes_produce_one_plane_delta_plan() {
    let mut arbitration = NativeCursorOutputArbitration::default();
    for epoch in 1..=100 {
        arbitration.request(epoch, epoch, 6_060_606);
    }

    assert_eq!(arbitration.response_windows_opened(), 1);
    assert_eq!(arbitration.changes_coalesced(), 99);
    assert_eq!(
        arbitration.disposition(6_060_606, false, true),
        NativeCursorOutputDisposition::SubmitPlaneDelta
    );
    arbitration.note_disposition(NativeCursorOutputDisposition::SubmitPlaneDelta);
    arbitration.note_plane_delta_submission();
    arbitration.consume(100);

    assert_eq!(arbitration.plane_delta_plans(), 1);
    assert_eq!(arbitration.plane_delta_submissions(), 1);
    assert!(!arbitration.pending());
}

#[test]
fn busy_cursor_submission_moves_retry_without_sliding_freshness_deadline() {
    let mut arbitration = NativeCursorOutputArbitration::default();
    arbitration.request(1, 1_000, 2_000);
    arbitration.note_kms_busy_retry();
    arbitration.set_retry_not_before(3_000);

    assert_eq!(arbitration.deadline_ns(), Some(2_000));
    assert_eq!(arbitration.retry_not_before_ns(), Some(3_000));
    assert_eq!(arbitration.wake_deadline_ns(2_000), Some(3_000));
    assert_eq!(
        arbitration.disposition(2_001, false, true),
        NativeCursorOutputDisposition::DeferForPrimary
    );
}
