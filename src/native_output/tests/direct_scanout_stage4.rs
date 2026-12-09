use super::{
    ContentEpochId, DirectContentDisposition, DirectPlaneValidationKey,
    DirectPresentationStateDisposition, DirectScanoutCandidateKey,
    DirectScanoutFeedbackCapabilities, DirectScanoutFormatCapability, OutputContentKey,
    OutputPresentationStateKey, OutputReleasePlan, OutputTransaction, OutputTransactionError,
    OutputTransactionFailureStage, OutputTransactionId, OutputTransactionLedger,
    OutputTransactionQueuedPredecessor, OutputTransactionState, OutputTransactionTerminal,
    PrimaryPlaneAssignment, classify_direct_content, classify_direct_presentation_state,
    feedback_capabilities_changed, first_qualified_direct_presentation_state,
};
use oblivion_one::compositor::{CompositorFrameBatchId, DrmContentType, OutputPresentationMode};
use oblivion_one::native::kms::PageFlipToken;
use oblivion_one::native::presentation_deadline::{
    MonotonicTimestampNs, PresentationTarget, PresentationTargetReason,
};
use oblivion_one::native::scheduler::NativeOutputPacingMode;
use oblivion_one::render_backend::buffer::DrmFormat;
use std::num::NonZeroU64;
use std::time::Duration;

fn test_target() -> PresentationTarget {
    let now = MonotonicTimestampNs::new(10);
    PresentationTarget {
        sequence: 2,
        presentation_time: now,
        submit_not_before: now,
        render_start_deadline: now,
        refresh_interval: Duration::from_millis(10),
        reason: PresentationTargetReason::ReactiveDouble,
        clock_generation: 1,
        estimated: false,
        predicted_unreachable: false,
        physical_claim: oblivion_one::native::presentation_deadline::PrimaryRefreshClaim {
            sequence: 2,
            presentation_time: now,
            clock_generation: 1,
        },
        selection_evidence: Default::default(),
    }
}

fn test_direct_key(content_epoch: u64) -> DirectScanoutCandidateKey {
    let content = OutputContentKey::new(
        7,
        NonZeroU64::new(42).expect("buffer id"),
        ContentEpochId::new(NonZeroU64::new(content_epoch).expect("content epoch")),
        1920,
        1080,
        0x3432_5241,
        0,
        0,
        1_000,
        0,
    );
    DirectScanoutCandidateKey {
        primary_geometry: None,
        output_id: oblivion_one::core::OutputId::from_raw(1).expect("nonzero output id"),
        content,
        output_generation: 1,
        cursor_content_key: None,
        color_epoch: 0,
    }
}

fn test_transaction_id(value: u64) -> OutputTransactionId {
    OutputTransactionId::new(NonZeroU64::new(value).expect("transaction id"))
}

fn test_frame_batch_id(value: u64) -> CompositorFrameBatchId {
    CompositorFrameBatchId::new(NonZeroU64::new(value).expect("frame batch id"))
}

fn physical_state(
    mode: OutputPresentationMode,
    content_type: DrmContentType,
    output_generation: u64,
) -> OutputPresentationStateKey {
    OutputPresentationStateKey {
        mode,
        content_type,
        output_generation,
    }
}

#[test]
fn direct_transaction_uses_client_primary_assignment() {
    let key = test_direct_key(3);
    let transaction = OutputTransaction::direct(
        key.output_id,
        test_transaction_id(1),
        1,
        MonotonicTimestampNs::new(10),
        test_target(),
        NativeOutputPacingMode::ReactiveDouble,
        21,
        key,
        92,
        None,
        test_frame_batch_id(11),
        7,
        OutputReleasePlan::Pageflip,
    )
    .expect("direct transaction");

    assert_eq!(
        transaction.planes().primary(),
        PrimaryPlaneAssignment::ClientFramebuffer {
            key,
            framebuffer_id: 92,
        }
    );
}

#[test]
fn same_buffer_new_content_epoch_has_a_distinct_candidate_key() {
    let first = test_direct_key(3);
    let second = DirectScanoutCandidateKey {
        content: OutputContentKey {
            content_epoch: ContentEpochId::new(NonZeroU64::new(4).expect("content epoch")),
            ..first.content
        },
        ..first
    };

    assert_eq!(first.content.buffer_id, second.content.buffer_id);
    assert_ne!(first, second);
}

#[test]
fn identical_content_epoch_reuses_the_same_candidate_key() {
    let first = test_direct_key(3);
    let second = test_direct_key(3);

    assert_eq!(first, second);
}

#[test]
fn same_buffer_and_same_content_epoch_does_not_submit() {
    let candidate = test_direct_key(3);

    assert_eq!(
        classify_direct_content(candidate, Some(candidate), None),
        DirectContentDisposition::MatchesPresented
    );
}

#[test]
fn same_direct_visual_assignment_requires_each_physical_state_transition() {
    let candidate = test_direct_key(3);
    assert_eq!(
        classify_direct_content(candidate, Some(candidate), None),
        DirectContentDisposition::MatchesPresented,
        "physical presentation state is not part of visual identity",
    );

    for (confirmed, desired) in [
        (
            physical_state(OutputPresentationMode::Vsync, DrmContentType::Graphics, 1),
            physical_state(
                OutputPresentationMode::AdaptiveSync,
                DrmContentType::Graphics,
                1,
            ),
        ),
        (
            physical_state(
                OutputPresentationMode::AdaptiveSync,
                DrmContentType::Graphics,
                1,
            ),
            physical_state(OutputPresentationMode::Vsync, DrmContentType::Graphics, 1),
        ),
        (
            physical_state(
                OutputPresentationMode::AdaptiveSync,
                DrmContentType::Graphics,
                1,
            ),
            physical_state(
                OutputPresentationMode::AdaptiveAsync,
                DrmContentType::Graphics,
                1,
            ),
        ),
        (
            physical_state(
                OutputPresentationMode::AdaptiveAsync,
                DrmContentType::Graphics,
                1,
            ),
            physical_state(
                OutputPresentationMode::AdaptiveSync,
                DrmContentType::Graphics,
                1,
            ),
        ),
        (
            physical_state(OutputPresentationMode::Vsync, DrmContentType::Graphics, 1),
            physical_state(OutputPresentationMode::Vsync, DrmContentType::Game, 1),
        ),
    ] {
        assert_eq!(
            classify_direct_presentation_state(desired, confirmed, None),
            DirectPresentationStateDisposition::TransitionRequired,
            "{confirmed:?} -> {desired:?} must reach KMS",
        );
    }
}

#[test]
fn same_direct_visual_assignment_is_suppressed_only_for_matching_physical_state() {
    let candidate = test_direct_key(3);
    let state = physical_state(
        OutputPresentationMode::AdaptiveSync,
        DrmContentType::Game,
        1,
    );

    assert_eq!(
        classify_direct_content(candidate, Some(candidate), None),
        DirectContentDisposition::MatchesPresented
    );
    assert_eq!(
        classify_direct_presentation_state(state, state, None),
        DirectPresentationStateDisposition::AlreadyRepresented
    );
}

#[test]
fn pending_direct_state_change_waits_for_pageflip_without_claiming_no_visual_change() {
    let candidate = test_direct_key(3);
    let confirmed = physical_state(OutputPresentationMode::Vsync, DrmContentType::Graphics, 1);
    let submitted = physical_state(
        OutputPresentationMode::AdaptiveSync,
        DrmContentType::Graphics,
        1,
    );
    let desired = physical_state(OutputPresentationMode::Vsync, DrmContentType::Graphics, 1);

    assert_eq!(
        classify_direct_content(candidate, None, Some(candidate)),
        DirectContentDisposition::MatchesQueuedOrSubmitted
    );
    assert_eq!(
        classify_direct_presentation_state(desired, confirmed, Some(submitted)),
        DirectPresentationStateDisposition::DeferUntilPageflip
    );
    assert_eq!(
        classify_direct_presentation_state(submitted, confirmed, Some(submitted)),
        DirectPresentationStateDisposition::AlreadyRepresented
    );
    assert_eq!(
        classify_direct_presentation_state(desired, submitted, None),
        DirectPresentationStateDisposition::TransitionRequired,
        "after pageflip confirms the submitted state, retry the still-desired state change",
    );
}

#[test]
fn queued_and_submitted_direct_state_changes_defer_without_mutating_owned_transaction() {
    let key = test_direct_key(3);
    let id = test_transaction_id(45);
    let token = PageFlipToken::new(46).expect("pageflip token");
    let adaptive = physical_state(
        OutputPresentationMode::AdaptiveSync,
        DrmContentType::Graphics,
        1,
    );
    let vsync = physical_state(OutputPresentationMode::Vsync, DrmContentType::Graphics, 1);
    let transaction = OutputTransaction::direct(
        key.output_id,
        id,
        1,
        MonotonicTimestampNs::new(10),
        test_target(),
        NativeOutputPacingMode::ReactiveDouble,
        21,
        key,
        92,
        None,
        test_frame_batch_id(11),
        7,
        OutputReleasePlan::Pageflip,
    )
    .expect("Direct transaction")
    .with_presentation_state(adaptive.mode, adaptive.content_type)
    .expect("Adaptive Direct transaction");
    let mut ledger = OutputTransactionLedger::with_capacities(8, 64);
    ledger
        .insert(transaction)
        .expect("insert Direct transaction");
    ledger
        .mark_ready(id, MonotonicTimestampNs::new(11))
        .expect("ready Direct transaction");
    ledger
        .mark_queued(id, 1, MonotonicTimestampNs::new(12))
        .expect("queue Direct transaction");

    assert!(ledger.has_queued_direct_candidate(key));
    assert_eq!(ledger.pending_direct_presentation_state(key), None);

    ledger
        .mark_submitted(id, token, MonotonicTimestampNs::new(13))
        .expect("KMS owns Direct transaction");
    assert_eq!(
        ledger.pending_direct_presentation_state(key),
        Some(adaptive)
    );
    assert_eq!(
        classify_direct_presentation_state(vsync, vsync, Some(adaptive)),
        DirectPresentationStateDisposition::DeferUntilPageflip,
    );
    assert_eq!(
        ledger
            .transaction(id)
            .expect("submitted Direct transaction remains active")
            .descriptor()
            .presentation_state_key(),
        adaptive,
    );
    assert_eq!(
        ledger.replace_presentation_state_before_submit(
            id,
            OutputPresentationMode::Vsync,
            DrmContentType::Graphics,
            None,
        ),
        Err(OutputTransactionError::PresentationStateAlreadyOwned),
    );

    ledger
        .mark_presented(id, token, 1, MonotonicTimestampNs::new(14), Some(2))
        .expect("matching pageflip confirms the submitted state");
    assert_eq!(
        classify_direct_presentation_state(vsync, adaptive, None),
        DirectPresentationStateDisposition::TransitionRequired,
        "retry after confirmation must submit the still-desired Vsync state",
    );
}

#[test]
fn output_generation_invalidates_matching_physical_presentation_state() {
    let confirmed = physical_state(OutputPresentationMode::Vsync, DrmContentType::Graphics, 1);
    let desired = physical_state(OutputPresentationMode::Vsync, DrmContentType::Graphics, 2);

    assert_eq!(
        classify_direct_presentation_state(desired, confirmed, None),
        DirectPresentationStateDisposition::TransitionRequired
    );
}

#[test]
fn direct_adaptive_test_only_fallback_keeps_same_buffer_and_requires_vsync_commit() {
    let key = test_direct_key(3);
    let confirmed = physical_state(
        OutputPresentationMode::AdaptiveSync,
        DrmContentType::Graphics,
        1,
    );
    let mut tested = Vec::new();
    let (qualified_state, disposition) = first_qualified_direct_presentation_state(
        OutputPresentationMode::AdaptiveSync,
        DrmContentType::Graphics,
        1,
        confirmed,
        |mode| {
            tested.push(mode);
            mode == OutputPresentationMode::Vsync
        },
    )
    .expect("the exact Vsync TEST_ONLY candidate is accepted");

    assert_eq!(
        tested,
        [
            OutputPresentationMode::AdaptiveSync,
            OutputPresentationMode::Vsync
        ]
    );
    assert_eq!(
        classify_direct_content(key, Some(key), None),
        DirectContentDisposition::MatchesPresented
    );
    assert_eq!(qualified_state.mode, OutputPresentationMode::Vsync);
    assert_eq!(
        disposition,
        DirectPresentationStateDisposition::TransitionRequired
    );

    let transaction = OutputTransaction::direct(
        key.output_id,
        test_transaction_id(44),
        1,
        MonotonicTimestampNs::new(10),
        test_target(),
        NativeOutputPacingMode::ReactiveDouble,
        21,
        key,
        92,
        None,
        test_frame_batch_id(11),
        7,
        OutputReleasePlan::Pageflip,
    )
    .expect("same Direct assignment remains valid")
    .with_presentation_state(qualified_state.mode, qualified_state.content_type)
    .expect("qualified Vsync state is valid");
    assert_eq!(
        transaction.presentation_mode(),
        OutputPresentationMode::Vsync
    );
    assert_eq!(
        transaction.planes().primary(),
        PrimaryPlaneAssignment::ClientFramebuffer {
            key,
            framebuffer_id: 92,
        }
    );
}

#[test]
fn same_buffer_with_new_content_epoch_submits_new_direct_transaction() {
    let presented = test_direct_key(3);
    let candidate = test_direct_key(4);

    assert_ne!(candidate, presented);
    assert_eq!(
        classify_direct_content(candidate, Some(presented), None),
        DirectContentDisposition::NewContent
    );
}

#[test]
fn same_content_matching_queued_or_submitted_job_is_not_admitted_twice() {
    let candidate = test_direct_key(3);

    assert_eq!(
        classify_direct_content(candidate, None, Some(candidate)),
        DirectContentDisposition::MatchesQueuedOrSubmitted
    );
}

#[test]
fn identical_direct_candidate_key_proves_the_visual_content_epoch_is_unchanged() {
    let candidate = test_direct_key(3);

    assert_eq!(
        classify_direct_content(candidate, Some(candidate), None),
        DirectContentDisposition::MatchesPresented
    );
    assert_eq!(
        classify_direct_content(candidate, None, Some(candidate)),
        DirectContentDisposition::MatchesQueuedOrSubmitted
    );
    assert_eq!(candidate.content.content_epoch.get(), 3);
}

#[test]
fn new_content_epoch_can_reuse_validation_key_but_still_submits() {
    let first = test_direct_key(3);
    let second = test_direct_key(4);
    let validation_key = DirectPlaneValidationKey {
        output_id: oblivion_one::core::OutputId::from_raw(1).expect("nonzero output id"),
        output_generation: 1,
        crtc_id: 7,
        primary_plane_id: 8,
        mode_width: 1920,
        mode_height: 1080,
        format: 0x3432_5241,
        modifier: 0,
        buffer_width: 1920,
        buffer_height: 1080,
        plane_layout_hash: 9,
        primary_geometry: None,
        color_revision: 0,
        cursor_atomic_key: None,
        synchronization_key: 10,
        presentation_mode: OutputPresentationMode::Vsync,
        content_type: DrmContentType::Graphics,
    };

    assert_eq!(first.output_generation, second.output_generation);
    assert_eq!(validation_key.output_generation, 1);
    assert_ne!(first, second);
    assert_eq!(
        classify_direct_content(second, Some(first), None),
        DirectContentDisposition::NewContent
    );
}

#[test]
fn direct_test_rejection_never_marks_transaction_presented() {
    let mut ledger = OutputTransactionLedger::with_capacities(8, 64);
    let transaction_id = test_transaction_id(1);
    let transaction = OutputTransaction::direct(
        test_direct_key(3).output_id,
        transaction_id,
        1,
        MonotonicTimestampNs::new(10),
        test_target(),
        NativeOutputPacingMode::ReactiveDouble,
        21,
        test_direct_key(3),
        92,
        None,
        test_frame_batch_id(11),
        7,
        OutputReleasePlan::Pageflip,
    )
    .expect("direct transaction");
    ledger
        .insert(transaction)
        .expect("insert direct transaction");

    ledger
        .mark_failed(
            transaction_id,
            OutputTransactionFailureStage::KmsSubmit,
            MonotonicTimestampNs::new(30),
        )
        .expect("direct test rejection");

    assert_eq!(ledger.counters().presented, 0);
    assert_eq!(ledger.counters().presented_direct, 0);
    assert_eq!(ledger.active_count(), 0);
    assert_eq!(
        ledger
            .recent_terminal()
            .back()
            .expect("terminal record")
            .state(),
        OutputTransactionState::Terminal(OutputTransactionTerminal::Failed {
            stage: OutputTransactionFailureStage::KmsSubmit,
            at: MonotonicTimestampNs::new(30),
        })
    );
}

#[test]
fn terminal_direct_transaction_is_not_still_active() {
    let mut ledger = OutputTransactionLedger::with_capacities(8, 64);
    let transaction_id = test_transaction_id(94);
    ledger
        .insert(
            OutputTransaction::direct(
                test_direct_key(3).output_id,
                transaction_id,
                1,
                MonotonicTimestampNs::new(10),
                test_target(),
                NativeOutputPacingMode::ReactiveDouble,
                94,
                test_direct_key(3),
                42,
                None,
                test_frame_batch_id(94),
                7,
                OutputReleasePlan::Pageflip,
            )
            .expect("direct transaction"),
        )
        .expect("insert direct transaction");

    ledger
        .mark_failed(
            transaction_id,
            OutputTransactionFailureStage::KmsSubmit,
            MonotonicTimestampNs::new(30),
        )
        .expect("terminalize direct transaction");

    assert_eq!(ledger.active_count(), 0);
    assert_eq!(
        ledger.submitted_transaction(PageFlipToken::new(94).unwrap(), 1),
        None
    );
}

#[test]
fn direct_pageflip_is_the_only_presented_transition() {
    let mut ledger = OutputTransactionLedger::with_capacities(8, 64);
    let transaction_id = test_transaction_id(1);
    let generation = 1;
    let token = PageFlipToken::new(51).expect("pageflip token");
    let transaction = OutputTransaction::direct(
        test_direct_key(3).output_id,
        transaction_id,
        generation,
        MonotonicTimestampNs::new(10),
        test_target(),
        NativeOutputPacingMode::ReactiveDouble,
        21,
        test_direct_key(3),
        92,
        None,
        test_frame_batch_id(11),
        7,
        OutputReleasePlan::Pageflip,
    )
    .expect("direct transaction");
    ledger
        .insert(transaction)
        .expect("insert direct transaction");

    assert_eq!(
        ledger.mark_presented(
            transaction_id,
            token,
            generation,
            MonotonicTimestampNs::new(30),
            Some(2),
        ),
        Err(OutputTransactionError::InvalidTransition {
            from: super::OutputTransactionStateKind::Built,
            requested: super::OutputTransactionTransitionKind::Presented,
        })
    );

    ledger
        .mark_submitted(transaction_id, token, MonotonicTimestampNs::new(20))
        .expect("submit direct transaction");
    assert_eq!(
        ledger.submitted_transaction(token, generation),
        Some(transaction_id)
    );

    ledger
        .mark_presented(
            transaction_id,
            token,
            generation,
            MonotonicTimestampNs::new(30),
            Some(2),
        )
        .expect("present direct transaction");

    assert_eq!(ledger.counters().presented_direct, 1);
    assert_eq!(ledger.active_count(), 0);
    assert_eq!(
        ledger
            .recent_terminal()
            .back()
            .expect("terminal record")
            .state(),
        OutputTransactionState::Terminal(OutputTransactionTerminal::Presented {
            presented_at: MonotonicTimestampNs::new(30),
            actual_sequence: Some(2),
        })
    );
}

#[test]
fn direct_admission_rollback_restores_built_transaction_before_enqueue() {
    let mut ledger = OutputTransactionLedger::with_capacities(8, 64);
    let transaction_id = test_transaction_id(52);
    ledger
        .insert(
            OutputTransaction::direct(
                test_direct_key(3).output_id,
                transaction_id,
                1,
                MonotonicTimestampNs::new(10),
                test_target(),
                NativeOutputPacingMode::ReactiveDouble,
                52,
                test_direct_key(3),
                92,
                None,
                test_frame_batch_id(52),
                7,
                OutputReleasePlan::Pageflip,
            )
            .expect("direct transaction"),
        )
        .expect("insert direct transaction");
    ledger
        .mark_queued(transaction_id, 1, MonotonicTimestampNs::new(11))
        .expect("queue direct transaction");
    assert_eq!(
        ledger
            .transaction(transaction_id)
            .expect("queued transaction")
            .state(),
        OutputTransactionState::Queued {
            queued_at: MonotonicTimestampNs::new(11),
            worker_generation: 1,
            predecessor: OutputTransactionQueuedPredecessor::Built,
        }
    );

    ledger
        .rollback_queued(transaction_id)
        .expect("rollback direct queue admission");

    assert!(matches!(
        ledger
            .transaction(transaction_id)
            .expect("transaction")
            .state(),
        OutputTransactionState::Built
    ));
    assert_eq!(ledger.counters().queued, 0);
}

#[test]
fn duplicate_transaction_settlement_is_counted_and_suppressed() {
    let mut ledger = OutputTransactionLedger::with_capacities(8, 64);
    let transaction_id = test_transaction_id(53);
    let token = PageFlipToken::new(53).expect("pageflip token");
    ledger
        .insert(
            OutputTransaction::direct(
                test_direct_key(3).output_id,
                transaction_id,
                1,
                MonotonicTimestampNs::new(10),
                test_target(),
                NativeOutputPacingMode::ReactiveDouble,
                53,
                test_direct_key(3),
                92,
                None,
                test_frame_batch_id(53),
                7,
                OutputReleasePlan::Pageflip,
            )
            .expect("direct transaction"),
        )
        .expect("insert direct transaction");
    ledger
        .mark_submitted(transaction_id, token, MonotonicTimestampNs::new(11))
        .expect("submit direct transaction");
    ledger
        .mark_presented(
            transaction_id,
            token,
            1,
            MonotonicTimestampNs::new(12),
            Some(4),
        )
        .expect("present direct transaction");

    assert!(
        ledger
            .mark_presented(
                transaction_id,
                token,
                1,
                MonotonicTimestampNs::new(13),
                Some(5),
            )
            .is_err()
    );
    assert_eq!(ledger.counters().duplicate_settlement_attempts, 1);
    assert_eq!(ledger.counters().presented_direct, 1);
}

fn test_feedback_capabilities() -> DirectScanoutFeedbackCapabilities {
    DirectScanoutFeedbackCapabilities::new(
        7,
        1,
        42,
        vec![DirectScanoutFormatCapability {
            format: 0x3432_5241,
            modifier: 7,
        }],
    )
}

#[test]
fn feedback_capabilities_require_exact_primary_plane_format_modifier() {
    let capabilities = DirectScanoutFeedbackCapabilities::new(
        7,
        1,
        42,
        vec![
            DirectScanoutFormatCapability {
                format: 0x3432_5241,
                modifier: 7,
            },
            DirectScanoutFormatCapability {
                format: 0x3432_5241,
                modifier: 3,
            },
        ],
    );

    assert!(capabilities.supports(0x3432_5241, 3));
    assert!(capabilities.supports(0x3432_5241, 7));
    assert!(!capabilities.supports(0x3432_5241, 5));
    assert!(!capabilities.supports(0x3432_5258, 3));
}

#[test]
fn feedback_capabilities_accept_exact_xbgr_pair_and_reject_xrgb_substitution() {
    let capabilities = DirectScanoutFeedbackCapabilities::new(
        7,
        1,
        42,
        vec![DirectScanoutFormatCapability {
            format: DrmFormat::XBGR8888_FOURCC,
            modifier: 9,
        }],
    );

    assert!(capabilities.supports(DrmFormat::XBGR8888_FOURCC, 9));
    assert!(!capabilities.supports(DrmFormat::XBGR8888_FOURCC, 7));
    assert!(!capabilities.supports(DrmFormat::XRGB8888_FOURCC, 9));
}

#[test]
fn feedback_identity_unchanged_does_not_rebuild() {
    let capabilities = test_feedback_capabilities();

    assert!(!feedback_capabilities_changed(
        Some(&capabilities),
        &capabilities,
    ));
}

#[test]
fn feedback_rebuilds_after_output_generation_change() {
    let previous = test_feedback_capabilities();
    let current = DirectScanoutFeedbackCapabilities {
        output_generation: 2,
        ..previous.clone()
    };

    assert!(feedback_capabilities_changed(Some(&previous), &current));
}

#[test]
fn feedback_rebuilds_after_primary_plane_capability_change() {
    let previous = test_feedback_capabilities();
    let current = DirectScanoutFeedbackCapabilities {
        primary_plane_id: 43,
        ..previous.clone()
    };

    assert!(feedback_capabilities_changed(Some(&previous), &current));
}

#[test]
fn feedback_rebuilds_after_selected_device_change() {
    let previous = test_feedback_capabilities();
    let current = DirectScanoutFeedbackCapabilities {
        drm_device: 8,
        ..previous.clone()
    };

    assert!(feedback_capabilities_changed(Some(&previous), &current));
}
