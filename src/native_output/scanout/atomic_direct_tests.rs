use super::*;
use crate::native_output::kms_worker::{
    KmsBundleOwners, KmsCommitJob, KmsCursorUpdate, KmsPrimaryCursorPresentation, KmsPrimaryUpdate,
    KmsTestOnlyPolicy, KmsValidationBase,
};
use crate::native_output::runtime::AtomicCommitKind;
use crate::native_output::scanout::DirectPrimaryLease;
use oblivion_one::compositor::PresentationRect;
use oblivion_one::native::kms::FramebufferId;
use std::os::fd::AsFd;
use std::sync::atomic::Ordering;

fn test_key() -> DirectScanoutCandidateKey {
    DirectScanoutCandidateKey {
        primary_geometry: None,
        output_id: oblivion_one::core::OutputId::from_raw(1).expect("nonzero output id"),
        content: OutputContentKey::new(
            7,
            std::num::NonZeroU64::new(1).expect("test buffer ID"),
            ContentEpochId::new(std::num::NonZeroU64::new(3).expect("test content epoch")),
            1920,
            1080,
            0x3432_5241,
            0,
            0,
            1_000,
            0,
        ),
        output_generation: 1,
        cursor_content_key: None,
        color_epoch: 0,
    }
}

#[test]
fn direct_content_classifier_prefers_confirmed_presented_content() {
    let candidate = test_key();

    assert_eq!(
        classify_direct_content(candidate, Some(candidate), Some(candidate)),
        DirectContentDisposition::MatchesPresented
    );
}

#[test]
fn direct_content_classifier_treats_same_buffer_different_crop_as_new_content() {
    let presented = test_key();
    let candidate = DirectScanoutCandidateKey {
        primary_geometry: Some(oblivion_one::native::kms::AtomicPlaneGeometry::cropped_source_to_output(
            1920,1080,160,90,1600,900,1920,1080).unwrap()),
        ..presented
    };
    assert_eq!(classify_direct_content(candidate, Some(presented), None), DirectContentDisposition::NewContent);
}

#[test]
fn direct_content_classifier_treats_output_generation_change_as_new_content() {
    let presented = test_key();
    let candidate = DirectScanoutCandidateKey {
        output_generation: 2,
        ..presented
    };

    assert_eq!(
        classify_direct_content(candidate, Some(presented), None),
        DirectContentDisposition::NewContent
    );
}

#[test]
fn direct_primary_lease_keeps_source_and_owner_surface_ids_separate() {
    let key = test_key();
    let (lease, _cleanup_count) =
        DirectPrimaryLease::test_fixture_with_probe_and_root(key, 42, 9001);

    assert_eq!(lease.surface_id(), key.content.surface_id);
    assert_eq!(lease.root_surface_id(), 9001);
    assert!(lease.validate_against(key, key.content.surface_id, 42));
}

fn test_target() -> PresentationTarget {
    let now = MonotonicTimestampNs::new(10);
    PresentationTarget {
        sequence: 2,
        presentation_time: now,
        submit_not_before: now,
        render_start_deadline: now,
        refresh_interval: std::time::Duration::from_millis(10),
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

fn test_submitted(token: u64, lease: DirectPrimaryLease) -> SubmittedDirectPrimary {
    SubmittedDirectPrimary {
        transaction_id: OutputTransactionId::new(
            std::num::NonZeroU64::new(token).expect("test transaction ID"),
        ),
        token: PageFlipToken::new(token).expect("test token"),
        lease,
        submit_started_at: MonotonicTimestampNs::new(11),
        submit_returned_at: MonotonicTimestampNs::new(12),
        out_fence: None,
        frame_id: token,
        protocol_batch_id: CompositorFrameBatchId::new(
            std::num::NonZeroU64::new(token).expect("test batch ID"),
        ),
        reservation: FramePresentationReservation::Fixed(test_target()),
    }
}

fn presented_ownership_for_release_test() -> DirectPrimaryOwnership {
    let key = test_key();
    let (lease, _cleanup_count) = DirectPrimaryLease::test_fixture_with_probe(key, 43);
    let mut ownership = DirectPrimaryOwnership::default();
    ownership
        .accept_submitted(test_submitted(143, lease))
        .expect("accept direct resource");
    ownership
        .complete_pageflip(
            OutputTransactionId::new(std::num::NonZeroU64::new(143).unwrap()),
            PageFlipToken::new(143).unwrap(),
            MonotonicTimestampNs::new(14),
        )
        .expect("present direct resource");
    ownership
}

fn test_variable_direct_reservation() -> FramePresentationReservation {
    use crate::native_output::presentation::transaction::VariablePresentationReservation;
    use oblivion_one::native::buffering::{PresentationOpportunity, PresentationOpportunityId};
    use oblivion_one::native::presentation_timing::PresentationTiming;
    let anchor = MonotonicTimestampNs::new(1_000_000);
    let earliest = MonotonicTimestampNs::new(7_000_000);
    FramePresentationReservation::Variable(
        VariablePresentationReservation::try_new(
            PresentationOpportunity::new(
                PresentationOpportunityId::new(1, 2),
                PresentationTiming::VrrWindow {
                    anchor,
                    earliest_present: earliest,
                    preferred_present: earliest,
                    presentation_not_before: None,
                    service_deadline: None,
                    shortest_interval: std::time::Duration::from_millis(6),
                    longest_interval: Some(std::time::Duration::from_millis(20)),
                },
            ),
            PresentationTargetReason::ReactiveDouble,
        )
        .unwrap(),
    )
}

#[test]
fn direct_reservation_selection_preserves_confirmed_mode_and_commit_timing() {
    use crate::native_output::presentation::kms_timing::KmsSubmitWindow;
    use crate::native_output::presentation::transaction::OutputPresentationStateKey;
    use oblivion_one::compositor::{DrmContentType, OutputPresentationMode};
    let variable = test_variable_direct_reservation();
    let target = test_target();
    let options = DirectReservationOptions {
        fixed: Some((target, KmsSubmitWindow::try_new(100, 40, 20, 20).unwrap())),
        variable: variable.variable(),
    };
    let confirmed = OutputPresentationStateKey {
        mode: OutputPresentationMode::AdaptiveSync,
        content_type: DrmContentType::Graphics,
        output_generation: 1,
    };
    assert_eq!(options.select(confirmed, confirmed, false, NativeOutputPacingMode::ReactiveDouble), Some(variable));
    assert_eq!(
        options.select(confirmed, confirmed, true, NativeOutputPacingMode::ReactiveDouble),
        Some(FramePresentationReservation::Fixed(target))
    );
    for qualified in [
        OutputPresentationStateKey {
            mode: OutputPresentationMode::Vsync,
            ..confirmed
        },
        OutputPresentationStateKey {
            mode: OutputPresentationMode::AdaptiveAsync,
            ..confirmed
        },
        OutputPresentationStateKey {
            output_generation: 2,
            ..confirmed
        },
    ] {
        assert_eq!(
            options.select(qualified, confirmed, false, NativeOutputPacingMode::ReactiveDouble),
            Some(FramePresentationReservation::Fixed(target))
        );
    }
    let variable_only = DirectReservationOptions {
        fixed: None,
        ..options
    };
    assert_eq!(
        variable_only.select(confirmed, confirmed, false, NativeOutputPacingMode::ReactiveDouble),
        Some(variable)
    );
    assert_eq!(variable_only.select(confirmed, confirmed, true, NativeOutputPacingMode::ReactiveDouble), None);
    assert_eq!(
        options.select(confirmed, confirmed, false, NativeOutputPacingMode::PredictiveTriple),
        Some(FramePresentationReservation::Fixed(target))
    );
    assert_eq!(
        variable_only.select(confirmed, confirmed, false, NativeOutputPacingMode::PredictiveTriple),
        None
    );
    let overlapping = DirectReservationOptions {
        variable: variable.variable().map(|v| v.with_overlap_origin()),
        ..options
    };
    assert_eq!(
        overlapping.select(confirmed, confirmed, false, NativeOutputPacingMode::ReactiveDouble),
        Some(FramePresentationReservation::Fixed(target))
    );
    let fixed = OutputPresentationStateKey {
        mode: OutputPresentationMode::Vsync,
        ..confirmed
    };
    assert_eq!(variable_only.select(fixed, confirmed, false, NativeOutputPacingMode::ReactiveDouble), None);
}

#[test]
fn direct_ownership_preserves_exact_variable_reservation_through_pageflip() {
    let reservation = test_variable_direct_reservation();
    let earliest = MonotonicTimestampNs::new(7_000_000);
    let (lease, _) = DirectPrimaryLease::test_fixture_with_probe(test_key(), 43);
    let mut submitted = test_submitted(143, lease);
    submitted.reservation = reservation;
    let (transaction, token) = (submitted.transaction_id, submitted.token);
    let mut ownership = DirectPrimaryOwnership::default();
    ownership.accept_submitted(submitted).unwrap();
    assert_eq!(
        ownership
            .submitted_pageflip_info(transaction, token)
            .unwrap()
            .reservation,
        reservation
    );
    let (presented, replaced) = ownership
        .complete_pageflip(transaction, token, earliest)
        .unwrap();
    assert_eq!(presented.reservation, reservation);
    assert!(presented.reservation.fixed_target().is_none());
    assert!(replaced.is_none());

    let (lease, _) = DirectPrimaryLease::test_fixture_with_probe(test_key(), 44);
    let mut invalid = test_submitted(144, lease);
    invalid.reservation =
        crate::native_output::presentation::transaction::test_deferred_o1_reservation();
    let error = ownership.accept_submitted(invalid).unwrap_err();
    assert!(error.submitted.reservation.is_unbound());
    assert!(ownership.submitted.is_none());
}

#[test]
fn direct_pageflip_info_preserves_the_accepted_window_projection() {
    let key = test_key();
    let accepted_rect = PresentationRect::new(12.0, 34.0, 1920.0, 1080.0)
        .expect("valid accepted direct window rect");
    let (lease, _cleanup_count) = DirectPrimaryLease::test_fixture_with_probe_and_damage_and_rect(
        key,
        42,
        None,
        accepted_rect,
    );
    assert_eq!(lease.buffer_id().get(), lease.key().content.buffer_id.get(),);
    let mut ownership = DirectPrimaryOwnership::default();
    let submitted = test_submitted(91, lease);
    ownership
        .accept_submitted(submitted)
        .expect("accept direct candidate");

    let info = ownership
        .submitted_pageflip_info(
            OutputTransactionId::new(std::num::NonZeroU64::new(91).unwrap()),
            PageFlipToken::new(91).unwrap(),
        )
        .expect("submitted direct candidate");
    assert_eq!(info.root_surface_id, key.content.surface_id);
    assert_eq!(info.surface_id, key.content.surface_id);
    assert_eq!(info.buffer_id.get(), key.content.buffer_id.get());
    assert_eq!(info.candidate_key, key);
    assert_eq!(
        info.surface_scene_node_id,
        oblivion_one::core::SceneNodeId::from_raw(u64::from(key.content.surface_id))
            .expect("test surface scene node"),
    );
    assert_eq!(
        info.window_scene_node_id,
        oblivion_one::core::SceneNodeId::from_raw(u64::from(key.content.surface_id))
            .expect("test window scene node"),
    );
    assert_eq!(info.presented_window_rect, accepted_rect);
    assert_eq!(info.render_generation, 0);
    assert_eq!(info.effect_identity_signature, 0);
    assert_eq!(info.surface_presentation_generation, 1);
    assert_eq!(
        info.commit_sequence,
        oblivion_one::compositor::SurfaceCommitSequence::initial()
    );

    ownership
        .complete_pageflip(
            OutputTransactionId::new(std::num::NonZeroU64::new(91).unwrap()),
            PageFlipToken::new(91).unwrap(),
            MonotonicTimestampNs::new(92),
        )
        .expect("present direct candidate");
    let presented = ownership
        .presented
        .as_ref()
        .expect("presented direct lease");
    assert_eq!(presented.lease.presented_window_rect(), accepted_rect);
}

fn expected_presented_identity_for_release_test() -> ExpectedPresentedDirectPrimary {
    let key = test_key();
    ExpectedPresentedDirectPrimary {
        transaction_id: OutputTransactionId::new(std::num::NonZeroU64::new(143).unwrap()),
        token: PageFlipToken::new(143).unwrap(),
        surface_id: key.content.surface_id,
        candidate_key: key,
        framebuffer_id: 43,
    }
}

#[test]
fn exact_presented_direct_identity_retires_successfully() {
    let mut ownership = presented_ownership_for_release_test();

    let PresentedDirectRetirement::Retired { lease } =
        ownership.retire_presented_direct(expected_presented_identity_for_release_test(), false)
    else {
        panic!("exact presented direct identity should retire");
    };
    assert_eq!(lease.framebuffer_id(), 43);
    assert!(ownership.presented.is_none());
}

#[test]
fn presented_direct_identity_validation_uses_physical_ownership() {
    let ownership = presented_ownership_for_release_test();
    assert_eq!(
        ownership.validate_presented_identity(expected_presented_identity_for_release_test()),
        Ok(())
    );
    assert_eq!(
        ownership.validate_presented_identity(ExpectedPresentedDirectPrimary {
            framebuffer_id: 44,
            ..expected_presented_identity_for_release_test()
        }),
        Err(DirectRetirementMismatch::FramebufferId)
    );
}

#[test]
fn presented_direct_identity_validation_rejects_submitted_or_suspended_only_ownership() {
    let key = test_key();
    let (submitted_lease, _cleanup_count) = DirectPrimaryLease::test_fixture_with_probe(key, 43);
    let mut submitted_only = DirectPrimaryOwnership::default();
    submitted_only
        .accept_submitted(test_submitted(143, submitted_lease))
        .expect("submitted direct resource");
    assert_eq!(
        submitted_only.validate_presented_identity(expected_presented_identity_for_release_test()),
        Err(DirectRetirementMismatch::MissingOwnership)
    );

    let (suspended_lease, _cleanup_count) = DirectPrimaryLease::test_fixture_with_probe(key, 43);
    let mut suspended_only = DirectPrimaryOwnership::default();
    suspended_only.suspended.push(suspended_lease);
    assert_eq!(
        suspended_only.validate_presented_identity(expected_presented_identity_for_release_test()),
        Err(DirectRetirementMismatch::MissingOwnership)
    );
}

fn assert_retirement_mismatch(
    expected: ExpectedPresentedDirectPrimary,
    reason: DirectRetirementMismatch,
) {
    let mut ownership = presented_ownership_for_release_test();
    let PresentedDirectRetirement::Mismatch {
        retained,
        reason: actual,
        ..
    } = ownership.retire_presented_direct(expected, false)
    else {
        panic!("presented identity should be rejected");
    };
    assert_eq!(actual, reason);
    assert_eq!(retained.lease.framebuffer_id(), 43);
    ownership.presented = Some(*retained);
    assert!(ownership.presented.is_some());
}

#[test]
fn missing_presented_ownership_does_not_publish_composed_assignment() {
    let mut ownership = DirectPrimaryOwnership::default();
    assert!(matches!(
        ownership.retire_presented_direct(expected_presented_identity_for_release_test(), false,),
        PresentedDirectRetirement::Missing { .. }
    ));
}

#[test]
fn transaction_mismatch_does_not_retire_presented_lease() {
    let expected = ExpectedPresentedDirectPrimary {
        transaction_id: OutputTransactionId::new(std::num::NonZeroU64::new(144).unwrap()),
        ..expected_presented_identity_for_release_test()
    };
    assert_retirement_mismatch(expected, DirectRetirementMismatch::TransactionId);
}

#[test]
fn pageflip_token_mismatch_does_not_retire_presented_lease() {
    let expected = ExpectedPresentedDirectPrimary {
        token: PageFlipToken::new(144).unwrap(),
        ..expected_presented_identity_for_release_test()
    };
    assert_retirement_mismatch(expected, DirectRetirementMismatch::PageflipToken);
}

#[test]
fn candidate_key_mismatch_does_not_retire_presented_lease() {
    let key = expected_presented_identity_for_release_test().candidate_key;
    let expected = ExpectedPresentedDirectPrimary {
        candidate_key: DirectScanoutCandidateKey {
            content: OutputContentKey {
                content_epoch: ContentEpochId::new(std::num::NonZeroU64::new(4).unwrap()),
                ..key.content
            },
            ..key
        },
        ..expected_presented_identity_for_release_test()
    };
    assert_retirement_mismatch(expected, DirectRetirementMismatch::CandidateKey);
}

#[test]
fn surface_identity_mismatch_does_not_retire_presented_lease() {
    let expected = ExpectedPresentedDirectPrimary {
        surface_id: 8,
        ..expected_presented_identity_for_release_test()
    };
    assert_retirement_mismatch(expected, DirectRetirementMismatch::SurfaceId);
}

#[test]
fn framebuffer_identity_mismatch_does_not_retire_presented_lease() {
    let expected = ExpectedPresentedDirectPrimary {
        framebuffer_id: 44,
        ..expected_presented_identity_for_release_test()
    };
    assert_retirement_mismatch(expected, DirectRetirementMismatch::FramebufferId);
}

#[test]
fn content_epoch_mismatch_does_not_retire_presented_lease() {
    let key = expected_presented_identity_for_release_test().candidate_key;
    let expected = ExpectedPresentedDirectPrimary {
        candidate_key: DirectScanoutCandidateKey {
            content: OutputContentKey {
                content_epoch: ContentEpochId::new(std::num::NonZeroU64::new(4).unwrap()),
                ..key.content
            },
            ..key
        },
        ..expected_presented_identity_for_release_test()
    };
    assert_retirement_mismatch(expected, DirectRetirementMismatch::CandidateKey);
}

fn direct_control_for_transition_test() -> DirectScanoutControl {
    let drm = std::fs::File::open("/dev/null").expect("test DRM file");
    DirectScanoutControl::new(
        drm.as_fd(),
        crate::native_output::output::DrmSessionGeneration::new(1).unwrap(),
        oblivion_one::native::OutputEpochId::initial(),
        OutputId::from_raw(1).expect("nonzero output id"),
    )
}

#[test]
fn retirement_mismatch_enters_fatal_quarantine() {
    let mut control = direct_control_for_transition_test();
    control.ownership = presented_ownership_for_release_test();
    let expected = ExpectedPresentedDirectPrimary {
        framebuffer_id: 44,
        ..expected_presented_identity_for_release_test()
    };

    assert!(matches!(
        control.complete_composited_transition(expected, false),
        CompositedTransitionResult::Fatal {
            reason: DirectReleaseViolation::Retirement(DirectRetirementMismatch::FramebufferId)
        }
    ));
    assert!(control.ownership.presented.is_some());
    assert_eq!(control.counters.early_release_violations, 1);
}

#[test]
fn successful_retirement_releases_exact_lease_once() {
    let mut control = direct_control_for_transition_test();
    control.ownership = presented_ownership_for_release_test();

    let CompositedTransitionResult::Completed { released } = control
        .complete_composited_transition(expected_presented_identity_for_release_test(), false)
    else {
        panic!("exact presented direct identity should retire");
    };
    assert!(released.is_some());
    assert!(control.ownership.presented.is_none());
}

#[test]
fn queued_direct_release_is_deferred() {
    let mut ownership = DirectPrimaryOwnership::default();
    assert!(matches!(
        ownership.request_direct_release(DirectReleaseProof::Unproven, true),
        DirectReleaseOutcome::Deferred {
            reason: DirectReleaseDeferral::WorkerOwnership
        }
    ));
}

#[test]
fn executing_direct_release_is_deferred() {
    let mut ownership = DirectPrimaryOwnership::default();
    assert!(matches!(
        ownership.request_direct_release(DirectReleaseProof::Unproven, true),
        DirectReleaseOutcome::Deferred {
            reason: DirectReleaseDeferral::WorkerOwnership
        }
    ));
}

#[test]
fn submitted_event_release_is_deferred() {
    let mut ownership = DirectPrimaryOwnership::default();
    assert!(matches!(
        ownership.request_direct_release(DirectReleaseProof::Unproven, true),
        DirectReleaseOutcome::Deferred {
            reason: DirectReleaseDeferral::WorkerOwnership
        }
    ));
}

#[test]
fn physical_submitted_release_is_deferred() {
    let key = test_key();
    let (lease, _cleanup_count) = DirectPrimaryLease::test_fixture_with_probe(key, 144);
    let mut ownership = DirectPrimaryOwnership::default();
    ownership
        .accept_submitted(test_submitted(144, lease))
        .expect("accept direct resource");

    assert!(matches!(
        ownership.request_direct_release(DirectReleaseProof::Unproven, false),
        DirectReleaseOutcome::Deferred {
            reason: DirectReleaseDeferral::SubmittedOwnership
        }
    ));
}

#[test]
fn presented_direct_release_is_deferred_until_replacement() {
    let mut ownership = presented_ownership_for_release_test();

    assert!(matches!(
        ownership.request_direct_release(DirectReleaseProof::Unproven, false),
        DirectReleaseOutcome::Deferred {
            reason: DirectReleaseDeferral::UnprovenTeardown
        }
    ));
    assert!(matches!(
        ownership.request_direct_release(DirectReleaseProof::ComposedPageflip, false),
        DirectReleaseOutcome::Released { .. }
    ));
}

#[test]
fn synchronous_modeset_retires_direct_primary_once_after_proof() {
    let key = test_key();
    let (lease, cleanup_count) = DirectPrimaryLease::test_fixture_with_probe(key, 43);
    let mut ownership = DirectPrimaryOwnership::default();
    ownership
        .accept_submitted(test_submitted(143, lease))
        .expect("accept direct resource");
    ownership
        .complete_pageflip(
            OutputTransactionId::new(std::num::NonZeroU64::new(143).unwrap()),
            PageFlipToken::new(143).unwrap(),
            MonotonicTimestampNs::new(144),
        )
        .expect("present direct resource");

    assert!(matches!(
        ownership.request_direct_release(DirectReleaseProof::Unproven, false),
        DirectReleaseOutcome::Deferred {
            reason: DirectReleaseDeferral::UnprovenTeardown
        }
    ));
    assert_eq!(cleanup_count.load(Ordering::SeqCst), 0);
    assert!(ownership.presented.is_some());

    let DirectReleaseOutcome::Released {
        presented,
        suspended,
    } = ownership.request_direct_release(DirectReleaseProof::SynchronousModeset, false)
    else {
        panic!("synchronous modeset proves the old primary is no longer scanned out");
    };
    assert!(suspended.is_empty());
    assert!(ownership.presented.is_none());
    assert_eq!(cleanup_count.load(Ordering::SeqCst), 0);

    drop(presented);
    assert_eq!(cleanup_count.load(Ordering::SeqCst), 1);
    assert!(matches!(
        ownership.request_direct_release(DirectReleaseProof::SynchronousModeset, false),
        DirectReleaseOutcome::Released {
            presented: None,
            suspended
        } if suspended.is_empty()
    ));
    assert_eq!(cleanup_count.load(Ordering::SeqCst), 1);
}

#[test]
fn composed_assignment_is_published_only_after_direct_release() {
    let mut control = direct_control_for_transition_test();
    control.ownership = presented_ownership_for_release_test();
    let result = control
        .complete_composited_transition(expected_presented_identity_for_release_test(), false);

    assert!(matches!(
        result,
        CompositedTransitionResult::Completed { .. }
    ));
    assert!(control.ownership.presented.is_none());
}

#[test]
fn deferred_direct_release_does_not_publish_composed_assignment() {
    let mut ownership = presented_ownership_for_release_test();
    let result = ownership.request_direct_release(DirectReleaseProof::Unproven, false);

    assert!(matches!(result, DirectReleaseOutcome::Deferred { .. }));
    assert!(ownership.presented.is_some());
}

#[test]
fn direct_release_violation_does_not_publish_composed_assignment() {
    let mut control = direct_control_for_transition_test();
    control.ownership = presented_ownership_for_release_test();
    let result = control
        .complete_composited_transition(expected_presented_identity_for_release_test(), true);

    assert!(matches!(result, CompositedTransitionResult::Fatal { .. }));
    assert!(control.ownership.presented.is_some());
}

#[test]
fn failed_composited_transition_retains_presented_direct_lease() {
    let mut control = direct_control_for_transition_test();
    control.ownership = presented_ownership_for_release_test();
    let result = control
        .complete_composited_transition(expected_presented_identity_for_release_test(), true);

    assert!(matches!(result, CompositedTransitionResult::Fatal { .. }));
    assert!(control.ownership.presented.is_some());
}

#[test]
fn successful_composited_transition_releases_lease_once() {
    let mut control = direct_control_for_transition_test();
    control.ownership = presented_ownership_for_release_test();
    let result = control
        .complete_composited_transition(expected_presented_identity_for_release_test(), false);

    let CompositedTransitionResult::Completed { released } = result else {
        panic!("composited transition should release presented direct ownership")
    };
    drop(released);
    assert!(control.ownership.presented.is_none());
}

#[test]
fn successful_composited_transition_clears_inhibition() {
    let mut control = direct_control_for_transition_test();
    control.ownership = presented_ownership_for_release_test();
    control.inhibit_until_composited_present = true;

    assert!(matches!(
        control
            .complete_composited_transition(expected_presented_identity_for_release_test(), false,),
        CompositedTransitionResult::Completed { .. }
    ));
    assert!(!control.inhibit_until_composited_present);
}

#[test]
fn successful_composited_transition_updates_exit_metrics_once() {
    let mut control = direct_control_for_transition_test();
    control.ownership = presented_ownership_for_release_test();

    let expected = expected_presented_identity_for_release_test();
    let _ = control.complete_composited_transition(expected, false);
    let _ = control.complete_composited_transition(expected, false);

    assert_eq!(control.counters.exits, 1);
    assert_eq!(control.counters.fallback_cycles, 0);
    assert_eq!(control.counters.fallback_cycles_last, 0);
    assert_eq!(control.counters.fallback_cycles_max, 0);
}

#[test]
fn failed_composited_transition_enters_quarantine() {
    let mut control = direct_control_for_transition_test();
    control.ownership = presented_ownership_for_release_test();

    assert!(matches!(
        control
            .complete_composited_transition(expected_presented_identity_for_release_test(), true,),
        CompositedTransitionResult::Fatal { .. }
    ));
    assert!(control.ownership.presented.is_some());
    assert_eq!(control.counters.early_release_violations, 1);
    assert!(control.inhibit_until_composited_present);
}

#[test]
fn composed_transition_owner_mismatch_increments_release_violation() {
    let mut control = direct_control_for_transition_test();
    control.ownership = presented_ownership_for_release_test();
    assert!(matches!(
        control.request_direct_release(DirectReleaseProof::ComposedPageflip, true),
        DirectReleaseOutcome::Violation { .. }
    ));
    assert!(control.ownership.presented.is_some());
    assert_eq!(control.counters.early_release_violations, 1);
}

#[test]
fn submitted_owner_release_attempt_increments_release_violation() {
    let key = test_key();
    let (lease, _cleanup_count) = DirectPrimaryLease::test_fixture_with_probe(key, 145);
    let mut control = direct_control_for_transition_test();
    control
        .ownership
        .accept_submitted(test_submitted(145, lease))
        .expect("accept direct resource");

    assert!(matches!(
        control.request_direct_release(DirectReleaseProof::ComposedPageflip, false),
        DirectReleaseOutcome::Violation { .. }
    ));
    assert!(control.ownership.submitted.is_some());
    assert_eq!(control.counters.early_release_violations, 1);
}

#[test]
fn unsafe_release_never_drops_lease() {
    let mut ownership = presented_ownership_for_release_test();
    let _ = ownership.request_direct_release(DirectReleaseProof::ComposedPageflip, true);

    assert!(ownership.presented.is_some());
}

#[test]
fn unproven_teardown_release_is_deferred() {
    let mut control = direct_control_for_transition_test();
    control.ownership = presented_ownership_for_release_test();
    assert!(matches!(
        control.request_direct_release(DirectReleaseProof::Unproven, false),
        DirectReleaseOutcome::Deferred {
            reason: DirectReleaseDeferral::UnprovenTeardown
        }
    ));
    assert!(matches!(
        control.request_direct_release(DirectReleaseProof::Unproven, false),
        DirectReleaseOutcome::Deferred { .. }
    ));
    assert_eq!(control.counters.early_release_prevented, 2);
}

#[test]
fn restored_release_is_safe() {
    let mut control = direct_control_for_transition_test();
    control.ownership = presented_ownership_for_release_test();
    assert!(matches!(
        control.request_direct_release(DirectReleaseProof::Restored, false),
        DirectReleaseOutcome::Released { .. }
    ));
    assert_eq!(control.counters.early_release_prevented, 0);
    assert_eq!(control.counters.early_release_violations, 0);
}

#[test]
fn target_destroyed_release_is_safe() {
    let mut control = direct_control_for_transition_test();
    control.ownership = presented_ownership_for_release_test();
    assert!(matches!(
        control.request_direct_release(DirectReleaseProof::TargetDestroyed, false),
        DirectReleaseOutcome::Released { .. }
    ));
    assert_eq!(control.counters.early_release_prevented, 0);
    assert_eq!(control.counters.early_release_violations, 0);
}

#[test]
fn worker_queue_owns_direct_resource_before_submit() {
    let key = test_key();
    let (lease, cleanup_count) = DirectPrimaryLease::test_fixture_with_probe(key, 42);
    let job = KmsCommitJob {
        primary_coverage: Default::default(),
        primary_geometry: None,
        bundle_id:
            crate::native_output::presentation::plane::KmsCommitBundleId::from_pageflip_token(
                PageFlipToken::new(80).unwrap(),
            ),
        owners: KmsBundleOwners::legacy_unchecked(),
        output_id: oblivion_one::core::OutputId::from_raw(1).expect("nonzero output id"),
        transaction_id: OutputTransactionId::new(std::num::NonZeroU64::new(80).unwrap()),
        token: PageFlipToken::new(80).unwrap(),
        output_epoch: crate::native_output::OutputEpochId::initial(),
        crtc_id: 7,
        kind: AtomicCommitKind::DirectPrimary {
            transaction_id: OutputTransactionId::new(std::num::NonZeroU64::new(80).unwrap()),
            direct_token: PageFlipToken::new(80).unwrap(),
            framebuffer_id: 42,
        },
        reservation:
            crate::native_output::presentation::transaction::FramePresentationReservation::Fixed(
                test_target(),
            ),
        presentation_timing:
            crate::native_output::presentation::kms_timing::KmsPresentationTiming::Fixed(
                crate::native_output::presentation::kms_timing::KmsSubmitWindow::try_new(
                    0, 0, 0, 0,
                )
                .unwrap(),
            ),
        validation_base: KmsValidationBase::Presented {
            output_id: oblivion_one::core::OutputId::from_raw(1).expect("nonzero output id"),
            snapshot: crate::native_output::presentation::plane::PresentedPlaneSnapshot::legacy(
                None,
            ),
            output_generation: 1,
            crtc_id: 7,
        },
        queued_at: MonotonicTimestampNs::new(10),
        primary: KmsPrimaryUpdate::Framebuffer {
            framebuffer: FramebufferId::new(42).unwrap(),
            in_fence: None,
            request_out_fence: true,
        },
        cursor: KmsCursorUpdate::Unchanged,
        cursor_delivery: crate::native_output::presentation::plane::PresentedCursorDelivery::Hidden,
        primary_cursor_presentation: KmsPrimaryCursorPresentation::Preserve,
        cursor_pin: None,
        direct_primary_lease: Some(lease),
        overlay: Default::default(),
        fence_completion_prediction_ns: None,
        test_only_duration_ns: None,
        pacing_ticket: None,
        test_policy: crate::native_output::kms_worker::KmsCommitTestPolicy::from_primary(
            KmsTestOnlyPolicy::Required,
        ),
        ready_submit: false,
    };
    let ownership = DirectPrimaryOwnership::default();

    assert!(job.direct_primary_lease.is_some());
    assert!(ownership.submitted.is_none());
    assert!(ownership.presented.is_none());
    drop(job);
    assert_eq!(cleanup_count.load(Ordering::Acquire), 1);
}

#[test]
fn submitted_event_transfers_direct_resource_to_physical_ownership() {
    let key = test_key();
    let (lease, cleanup_count) = DirectPrimaryLease::test_fixture_with_probe(key, 42);
    let mut ownership = DirectPrimaryOwnership::default();
    let submitted = test_submitted(81, lease);

    ownership
        .accept_submitted(submitted)
        .expect("accept submitted direct resource");

    let stored = ownership.submitted.as_ref().expect("submitted ownership");
    assert_eq!(stored.transaction_id.get(), 81);
    assert_eq!(stored.token.get(), 81);
    assert_eq!(stored.lease.key(), key);
    assert_eq!(stored.lease.validation_key(), test_validation_key(1));
    assert_eq!(stored.lease.surface_id(), key.content.surface_id);
    assert_eq!(stored.lease.framebuffer_id(), 42);
    assert_eq!(stored.submit_started_at.get(), 11);
    assert_eq!(stored.submit_returned_at.get(), 12);
    assert!(stored.out_fence.is_none());
    assert!(ownership.presented.is_none());
    assert_eq!(cleanup_count.load(Ordering::Acquire), 0);
}

#[test]
fn presented_direct_ownership_matches_confirmed_assignment() {
    let key = test_key();
    let (lease, cleanup_count) = DirectPrimaryLease::test_fixture_with_probe(key, 42);
    let mut ownership = DirectPrimaryOwnership::default();
    ownership
        .accept_submitted(test_submitted(82, lease))
        .expect("accept submitted direct resource");

    let (presented, replaced) = ownership
        .complete_pageflip(
            OutputTransactionId::new(std::num::NonZeroU64::new(82).unwrap()),
            PageFlipToken::new(82).unwrap(),
            MonotonicTimestampNs::new(13),
        )
        .expect("complete direct pageflip");

    assert_eq!(presented.transaction_id.get(), 82);
    assert_eq!(presented.token.get(), 82);
    assert_eq!(presented.lease.key(), key);
    assert_eq!(presented.lease.surface_id(), key.content.surface_id);
    assert_eq!(presented.lease.framebuffer_id(), 42);
    assert_eq!(presented.lease.key().content.content_epoch.get(), 3);
    assert_eq!(presented.presented_at.get(), 13);
    assert!(replaced.is_none());
    assert!(ownership.submitted.is_none());
    assert_eq!(
        ownership
            .presented
            .as_ref()
            .expect("presented ownership")
            .lease
            .framebuffer_id(),
        42
    );
    assert_eq!(cleanup_count.load(Ordering::Acquire), 0);
}

#[test]
fn replacement_pageflip_releases_replaced_direct_lease() {
    let key = test_key();
    let (lease_a, cleanup_a) = DirectPrimaryLease::test_fixture_with_probe(key, 42);
    let (lease_b, cleanup_b) = DirectPrimaryLease::test_fixture_with_probe(key, 43);
    let mut ownership = DirectPrimaryOwnership::default();
    ownership
        .accept_submitted(test_submitted(83, lease_a))
        .expect("accept first submitted resource");
    ownership
        .complete_pageflip(
            OutputTransactionId::new(std::num::NonZeroU64::new(83).unwrap()),
            PageFlipToken::new(83).unwrap(),
            MonotonicTimestampNs::new(13),
        )
        .expect("present first direct resource");
    ownership
        .accept_submitted(test_submitted(84, lease_b))
        .expect("accept replacement resource");

    assert_eq!(cleanup_a.load(Ordering::Acquire), 0);
    assert_eq!(cleanup_b.load(Ordering::Acquire), 0);
    let (_presented, replaced) = ownership
        .complete_pageflip(
            OutputTransactionId::new(std::num::NonZeroU64::new(84).unwrap()),
            PageFlipToken::new(84).unwrap(),
            MonotonicTimestampNs::new(14),
        )
        .expect("present replacement direct resource");
    assert_eq!(cleanup_a.load(Ordering::Acquire), 0);
    drop(replaced);
    assert_eq!(cleanup_a.load(Ordering::Acquire), 1);
    assert_eq!(cleanup_b.load(Ordering::Acquire), 0);
}

#[test]
fn rejected_queued_direct_job_never_enters_submitted_ownership() {
    let key = test_key();
    let (lease, cleanup_count) = DirectPrimaryLease::test_fixture_with_probe(key, 42);
    let ownership = DirectPrimaryOwnership::default();
    assert!(ownership.submitted.is_none());
    assert!(ownership.presented.is_none());
    drop(lease);
    assert_eq!(cleanup_count.load(Ordering::Acquire), 1);
}

#[test]
fn exact_token_rejection_preserves_submitted_ownership() {
    let key = test_key();
    let (lease, cleanup_count) = DirectPrimaryLease::test_fixture_with_probe(key, 42);
    let mut ownership = DirectPrimaryOwnership::default();
    ownership
        .accept_submitted(test_submitted(85, lease))
        .expect("accept submitted direct resource");

    let error = ownership
        .complete_pageflip(
            OutputTransactionId::new(std::num::NonZeroU64::new(85).unwrap()),
            PageFlipToken::new(86).unwrap(),
            MonotonicTimestampNs::new(13),
        )
        .expect_err("wrong token must reject");

    assert!(error.error.to_string().contains("token"));
    assert_eq!(ownership.submitted.as_ref().unwrap().token.get(), 85);
    assert!(ownership.presented.is_none());
    assert_eq!(cleanup_count.load(Ordering::Acquire), 0);
}

#[test]
fn exact_transaction_rejection_preserves_submitted_ownership() {
    let key = test_key();
    let (lease, cleanup_count) = DirectPrimaryLease::test_fixture_with_probe(key, 42);
    let mut ownership = DirectPrimaryOwnership::default();
    ownership
        .accept_submitted(test_submitted(86, lease))
        .expect("accept submitted direct resource");

    let error = ownership
        .complete_pageflip(
            OutputTransactionId::new(std::num::NonZeroU64::new(87).unwrap()),
            PageFlipToken::new(86).unwrap(),
            MonotonicTimestampNs::new(13),
        )
        .expect_err("wrong transaction must reject");

    assert!(error.error.to_string().contains("transaction"));
    assert_eq!(
        ownership.submitted.as_ref().unwrap().transaction_id.get(),
        86
    );
    assert!(ownership.presented.is_none());
    assert_eq!(cleanup_count.load(Ordering::Acquire), 0);
}

#[test]
fn direct_pageflip_physical_prepare_failure_preserves_submitted_ownership() {
    let key = test_key();
    let (lease, cleanup_count) = DirectPrimaryLease::test_fixture_with_probe(key, 87);
    let mut ownership = DirectPrimaryOwnership::default();
    ownership
        .accept_submitted(test_submitted(87, lease))
        .expect("accept submitted direct resource");

    let error = ownership
        .prepare_pageflip(
            OutputTransactionId::new(std::num::NonZeroU64::new(88).unwrap()),
            PageFlipToken::new(87).unwrap(),
            MonotonicTimestampNs::new(13),
        )
        .expect_err("physical preparation must reject a wrong transaction");

    assert!(error.error.to_string().contains("transaction"));
    assert!(ownership.submitted.is_some());
    assert!(ownership.presented.is_none());
    assert_eq!(cleanup_count.load(Ordering::Acquire), 0);
}

#[test]
fn direct_pageflip_prepare_rejects_missing_surface_damage() {
    let key = test_key();
    let (lease, cleanup_count) =
        DirectPrimaryLease::test_fixture_with_probe_and_damage(key, 87, None);
    let mut ownership = DirectPrimaryOwnership::default();
    ownership
        .accept_submitted(test_submitted(87, lease))
        .expect("accept submitted direct resource");

    assert!(
        ownership
            .prepare_pageflip(
                OutputTransactionId::new(std::num::NonZeroU64::new(87).unwrap()),
                PageFlipToken::new(87).unwrap(),
                MonotonicTimestampNs::new(13),
            )
            .is_err()
    );
    assert!(ownership.submitted.is_some());
    assert!(ownership.presented.is_none());
    assert_eq!(cleanup_count.load(Ordering::Acquire), 0);
}

#[test]
fn restore_moves_submitted_direct_resource_to_suspended_ownership() {
    let key = test_key();
    let (lease, cleanup_count) = DirectPrimaryLease::test_fixture_with_probe(key, 88);
    let mut ownership = DirectPrimaryOwnership::default();
    ownership
        .accept_submitted(test_submitted(88, lease))
        .expect("accept submitted direct resource");

    ownership
        .abandon_submitted_for_restore(PageFlipToken::new(88).unwrap())
        .expect("move submitted resource to restore ownership");

    assert!(ownership.submitted.is_none());
    assert!(ownership.presented.is_none());
    assert_eq!(ownership.suspended.len(), 1);
    assert_eq!(cleanup_count.load(Ordering::Acquire), 0);
    let DirectReleaseOutcome::Released {
        presented,
        suspended,
    } = ownership.request_direct_release(DirectReleaseProof::Restored, false)
    else {
        panic!("restored ownership should be releasable")
    };
    drop(presented);
    drop(suspended);
    assert_eq!(cleanup_count.load(Ordering::Acquire), 1);
}

#[test]
fn second_submitted_direct_resource_is_returned_without_mutating_first() {
    let key = test_key();
    let (lease_a, cleanup_a) = DirectPrimaryLease::test_fixture_with_probe(key, 89);
    let (lease_b, cleanup_b) = DirectPrimaryLease::test_fixture_with_probe(key, 90);
    let mut ownership = DirectPrimaryOwnership::default();
    ownership
        .accept_submitted(test_submitted(89, lease_a))
        .expect("accept first submitted resource");

    let error = ownership
        .accept_submitted(test_submitted(90, lease_b))
        .expect_err("second submitted resource must be rejected");
    assert!(error.error.to_string().contains("already exists"));
    assert_eq!(ownership.submitted.as_ref().unwrap().token.get(), 89);
    assert_eq!(cleanup_a.load(Ordering::Acquire), 0);
    drop(error);
    assert_eq!(cleanup_b.load(Ordering::Acquire), 1);
    ownership
        .abandon_submitted_for_restore(PageFlipToken::new(89).unwrap())
        .expect("move first submitted resource to restore ownership");
    let DirectReleaseOutcome::Released {
        presented,
        suspended,
    } = ownership.request_direct_release(DirectReleaseProof::Restored, false)
    else {
        panic!("restored ownership should be releasable")
    };
    drop(presented);
    drop(suspended);
    assert_eq!(cleanup_a.load(Ordering::Acquire), 1);
}

#[test]
fn direct_to_composed_releases_direct_resource_after_composed_pageflip() {
    let key = test_key();
    let (lease, cleanup_count) = DirectPrimaryLease::test_fixture_with_probe(key, 91);
    let mut ownership = DirectPrimaryOwnership::default();
    ownership
        .accept_submitted(test_submitted(91, lease))
        .expect("accept direct resource");
    ownership
        .complete_pageflip(
            OutputTransactionId::new(std::num::NonZeroU64::new(91).unwrap()),
            PageFlipToken::new(91).unwrap(),
            MonotonicTimestampNs::new(15),
        )
        .expect("present direct resource");

    assert_eq!(cleanup_count.load(Ordering::Acquire), 0);
    let DirectReleaseOutcome::Released {
        presented: Some(released),
        suspended,
    } = ownership.request_direct_release(DirectReleaseProof::ComposedPageflip, false)
    else {
        panic!("release old direct resource after composed pageflip");
    };
    assert!(suspended.is_empty());
    assert_eq!(released.token.get(), 91);
    assert!(ownership.presented.is_none());
    drop(released);
    assert_eq!(cleanup_count.load(Ordering::Acquire), 1);
}

#[test]
fn legacy_direct_state_is_not_required_for_session_recovery() {
    let key = test_key();
    let (lease, cleanup_count) = DirectPrimaryLease::test_fixture_with_probe(key, 92);
    let mut ownership = DirectPrimaryOwnership::default();
    ownership
        .accept_submitted(test_submitted(92, lease))
        .expect("accept direct resource");

    ownership
        .suspend_for_restore()
        .expect("suspend direct ownership");
    assert!(ownership.submitted.is_none());
    assert!(ownership.presented.is_none());
    assert_eq!(ownership.suspended.len(), 1);
    let DirectReleaseOutcome::Released {
        presented,
        suspended,
    } = ownership.request_direct_release(DirectReleaseProof::Restored, false)
    else {
        panic!("restored ownership should be releasable")
    };
    drop(presented);
    drop(suspended);
    assert_eq!(cleanup_count.load(Ordering::Acquire), 1);
}

#[test]
fn direct_physical_ownership_rejects_second_submission() {
    let key = test_key();
    let (lease, cleanup_count) = DirectPrimaryLease::test_fixture_with_probe(key, 92);
    let mut ownership = DirectPrimaryOwnership::default();
    ownership
        .accept_submitted(test_submitted(92, lease))
        .expect("accept submitted direct resource");

    let (second_lease, second_cleanup) = DirectPrimaryLease::test_fixture_with_probe(key, 93);
    let error = ownership
        .accept_submitted(test_submitted(93, second_lease))
        .expect_err("a second direct physical owner must be rejected");

    assert!(error.error.to_string().contains("already exists"));
    assert!(ownership.submitted.is_some());
    drop(error);
    assert_eq!(cleanup_count.load(Ordering::Acquire), 0);
    assert_eq!(second_cleanup.load(Ordering::Acquire), 1);
}

#[test]
fn overlay_promotion_defaults_on_and_suspend_forgets_it() {
    let mut control = direct_control_for_transition_test();
    use std::ffi::OsStr;
    assert!(overlay_flag_enabled(None));
    assert!(overlay_flag_enabled(Some(OsStr::new("1"))));
    assert!(!overlay_flag_enabled(Some(OsStr::new("0"))));
    assert!(!overlay_flag_enabled(Some(OsStr::new("invalid"))));
    assert_eq!(control.overlay_promotion_enabled,
        overlay_flag_enabled(std::env::var_os("TYPHON_OVERLAY_PROMOTION").as_deref()));

    control.overlay_attached_plane = Some(8);
    control.overlay_promotion_last = Some(((1, 0, 0, 640, 480), 2));
    control.suspend().expect("suspend an idle control");
    assert_eq!(control.overlay_attached_plane, None);
    assert_eq!(control.overlay_promotion_last, None);
    assert!(control.overlay_ownership.is_empty());
}

#[test]
fn a_window_is_stable_only_after_enough_identical_offers() {
    let mut control = direct_control_for_transition_test();
    let offer = (7, 100, 60, 612, 452);
    for _ in 1..OVERLAY_STABLE_OFFERS {
        assert!(!control.overlay_offer_is_stable(offer), "still settling");
    }
    assert!(control.overlay_offer_is_stable(offer), "settled");
    assert!(control.overlay_offer_is_stable(offer));
    // Moving or resizing restarts the count: a dragged window is never promoted,
    // even when it jitters back to where it was.
    let moved = (7, 101, 60, 612, 452);
    assert!(!control.overlay_offer_is_stable(moved));
    assert!(!control.overlay_offer_is_stable(offer));
    for _ in 2..OVERLAY_STABLE_OFFERS {
        assert!(!control.overlay_offer_is_stable(offer));
    }
    assert!(control.overlay_offer_is_stable(offer));
    // Another surface also restarts the count.
    assert!(!control.overlay_offer_is_stable((8, 100, 60, 612, 452)));
}

#[test]
fn a_settling_window_keeps_counting_while_a_stale_overlay_is_detached() {
    use crate::native_output::kms_worker::KmsOverlayUpdate;
    let mut control = direct_control_for_transition_test();
    control.overlay_attached_plane = Some(8);
    let offer = (7, 100, 60, 612, 452);
    assert!(!control.overlay_offer_is_stable(offer));
    // The first settling commit detaches the stale overlay...
    assert!(matches!(
        control.take_overlay_detach("moved"),
        KmsOverlayUpdate::Detach { plane_id: 8 }
    ));
    // ...without losing the count, and later ones have nothing to detach.
    assert!(matches!(
        control.take_overlay_detach("moved"),
        KmsOverlayUpdate::Unchanged
    ));
    for _ in 2..OVERLAY_STABLE_OFFERS {
        assert!(!control.overlay_offer_is_stable(offer));
    }
    assert!(control.overlay_offer_is_stable(offer));
}

#[test]
fn overlay_migration_and_rejected_detach_keep_confirmed_plane_authority() {
    use crate::native_output::kms_worker::KmsOverlayUpdate;
    use crate::native_output::scanout::{OverlayPlaneLease, KmsBufferOwners, test_direct_primary_framebuffer};
    let mut control = direct_control_for_transition_test();
    let (framebuffer, buffer, cleanup) = test_direct_primary_framebuffer(70);
    let geometry = oblivion_one::native::kms::AtomicPlaneGeometry::fullscreen(640, 360).unwrap();
    let lease = OverlayPlaneLease::new(8, 1, geometry, buffer, framebuffer,
        std::sync::Arc::clone(&control.live_lease_count), &KmsBufferOwners::default());
    control.overlay_ownership.present_completed(Some(lease), None);
    control.overlay_attached_plane = Some(9);
    assert_eq!(control.overlay_planes_to_detach(Some(9)).as_slice(), &[8]);
    let detach = control.take_overlay_detach("test migration");
    assert_eq!(detach.kms_updates().unwrap().len(), 2);
    drop(detach); // No physical confirmation; the old overlay is still displayed.
    assert_eq!(cleanup.load(Ordering::Acquire), 0);
    assert!(matches!(control.take_overlay_detach("retry"), KmsOverlayUpdate::Detach { plane_id: 8 }));
    drop(control.overlay_ownership.present_completed(None, Some(8)));
    assert_eq!(cleanup.load(Ordering::Acquire), 1);
    assert!(matches!(control.take_overlay_detach("done"), KmsOverlayUpdate::Unchanged));
}

#[test]
fn the_ab_switch_file_turns_promotion_off_and_on_again() {
    let dir = std::env::temp_dir().join(format!("typhon-overlay-switch-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("typhon-overlay-promotion-off");
    // SAFETY: tests in this module that touch XDG_RUNTIME_DIR run serially via
    // this single test; the value is restored below.
    let previous = std::env::var_os("XDG_RUNTIME_DIR");
    unsafe { std::env::set_var("XDG_RUNTIME_DIR", &dir) };

    let mut control = direct_control_for_transition_test();
    assert!(!control.overlay_promotion_switched_off());

    std::fs::write(&file, b"").unwrap();
    control.overlay_switch_checked_at = None; // skip the poll interval
    assert!(control.overlay_promotion_switched_off());

    std::fs::remove_file(&file).unwrap();
    control.overlay_switch_checked_at = None;
    assert!(!control.overlay_promotion_switched_off());

    match previous {
        Some(value) => unsafe { std::env::set_var("XDG_RUNTIME_DIR", value) },
        None => unsafe { std::env::remove_var("XDG_RUNTIME_DIR") },
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn mixed_allocation_pool_stays_composited_until_four_distinct_qualified_publications() {
    let mut stability = DirectAllocationStability::default();
    assert!(stability.allow(7, 1, 10, 1, true));
    for epoch in 2..30 {
        let qualified = epoch % 3 != 0;
        if epoch == 2 {
            assert!(stability.allow(7, 1, 11, epoch, qualified));
        } else {
            assert!(!stability.allow(7, 1, 10 + epoch % 3, epoch, qualified));
        }
    }
    assert!(!stability.allow(7, 1, 20, 30, false));
    for _ in 0..8 {
        assert!(!stability.allow(7, 1, 21, 31, true));
    }
    assert!(!stability.allow(7, 1, 22, 32, true));
    assert!(!stability.allow(7, 1, 23, 33, true));
    assert!(stability.allow(7, 1, 21, 34, true));
    assert!(stability.allow(7, 1, 22, 35, true));
    assert!(!stability.allow(7, 1, 20, 36, false));
    assert!(!stability.allow(7, 1, 21, 37, true));
    assert!(stability.allow(7, 2, 24, 1, true));
    assert!(!stability.allow(7, 2, 25, 2, false));
    assert!(stability.allow(8, 1, 26, 1, true));
}

#[test]
fn predictive_preparation_respects_earliest_deadline_and_measured_import_cost() {
    use std::time::{Duration, Instant};
    let now = Instant::now();
    let mut p = DirectPreparationPredictor::default();
    let ms = Duration::from_millis;
    let us = Duration::from_micros;
    assert_eq!(p.budget(), us(750));
    assert!(!p.has_budget(now, us(749), None));
    assert!(p.has_budget(now, us(750), None));
    assert!(!p.has_budget(now, ms(16), Some(now + us(749))));
    assert!(p.has_budget(now, ms(16), Some(now + us(750))));
    assert!(!p.has_budget(now, ms(16), Some(now)));
    assert!(!p.has_budget(now, Duration::ZERO, None));
    p.observe_import(ms(3));
    assert_eq!(p.budget(), us(3250));
    assert!(!p.has_budget(now, ms(16), Some(now + ms(3))));
    p.observe_import(us(100));
    assert_eq!(p.budget(), us(2875));
    for _ in 0..100 {
        p.observe_import(us(100));
    }
    assert_eq!(p.budget(), us(750));
}

#[test]
fn predictive_preparation_backoff_is_bounded_and_reuse_resets_it() {
    use std::time::{Duration, Instant};
    let start = Instant::now();
    let mut p = DirectPreparationPredictor::default();
    let ms = Duration::from_millis;
    let mut now = start;
    for delay in [4, 8, 16, 32, 64, 64, 64] {
        p.observe_outcome(false, now);
        assert_eq!(p.backoff_until, Some(now + ms(delay)));
        assert!(!p.has_budget(now + ms(delay - 1), ms(16), None));
        now += ms(delay);
        assert!(p.has_budget(now, ms(16), None));
    }
    p.observe_outcome(true, now);
    assert_eq!(p.misses, 0);
    assert!(p.backoff_until.is_none());
    assert!(p.has_budget(now, ms(16), None));
    p.observe_outcome(false, now);
    assert_eq!(p.backoff_until, Some(now + ms(4)));
}

#[test]
fn predictive_preparation_does_not_advance_mixed_pool_recovery() {
    let mut stability = DirectAllocationStability::default();
    let owner = (7, 1);
    assert!(stability.may_prepare(owner));
    assert!(!stability.allow(7, 1, 10, 1, false));
    for _ in 0..100 {
        assert!(!stability.may_prepare(owner));
    }
    assert!(!stability.allow(7, 1, 11, 2, true));
    assert!(!stability.may_prepare(owner));
    assert!(!stability.allow(7, 1, 12, 3, true));
    assert!(!stability.may_prepare(owner));
    assert!(!stability.allow(7, 1, 13, 4, true));
    assert!(stability.may_prepare(owner));
    for _ in 0..100 {
        assert!(stability.may_prepare(owner));
    }
    assert!(!stability.allow(7, 1, 13, 4, true));
    assert!(stability.allow(7, 1, 11, 5, true));
    assert!(stability.may_prepare(owner));
    assert!(!stability.allow(7, 1, 20, 6, false));
    assert!(!stability.may_prepare(owner));
    assert!(stability.may_prepare((7, 2)));
    assert!(stability.may_prepare((8, 1)));
}

#[test]
#[ignore = "CPU preparation-policy microbenchmark"]
fn predictive_preparation_budget_microbenchmark() {
    use std::{hint::black_box, time::{Duration, Instant}};
    let now = Instant::now();
    let mut predictor = DirectPreparationPredictor::default();
    predictor.observe_import(Duration::from_millis(1));
    let deadlines = [now + Duration::from_micros(500),
        now + Duration::from_millis(2), now + Duration::from_millis(10)];
    let mut times = Vec::new();
    for _ in 0..8 {
        let start = Instant::now();
        let mut admitted = 0;
        for i in 0..120_000 {
            admitted += usize::from(black_box(&predictor).has_budget(
                black_box(now), black_box(Duration::from_millis(16)),
                Some(black_box(deadlines[i%3])),
            ));
        }
        times.push(start.elapsed().as_nanos() as f64 / 120_000.);
        assert_eq!(admitted, 80_000);
    }
    times.sort_by(f64::total_cmp);
    eprintln!("predictive preparation budget: {:.1} ns/decision; 80000/120000 synthetic opportunities admitted per round",times[4]);
}

#[test]
fn unchanged_variable_direct_transaction_does_not_claim_a_physical_presentation() {
    use crate::native_output::presentation::ledger::OutputTransactionLedger;
    use crate::native_output::presentation::transaction::{OutputReleasePlan, OutputTransaction};
    use crate::native_output::runtime::settle_no_visual_change_output_transaction;
    let mut ledger = OutputTransactionLedger::with_capacities(8, 64);
    let id = ledger.allocate_id().unwrap();
    let reservation = test_variable_direct_reservation();
    let batch = CompositorFrameBatchId::new(std::num::NonZeroU64::new(12).unwrap());
    let key = test_key();
    let transaction = OutputTransaction::direct_with_bound_reservation(
        ledger.output_id(),
        id,
        1,
        MonotonicTimestampNs::new(7_000_001),
        reservation,
        NativeOutputPacingMode::ReactiveDouble,
        21,
        key,
        0,
        None,
        batch,
        key.content.surface_id,
        OutputReleasePlan::Pageflip,
    )
    .unwrap();
    ledger.insert(transaction).unwrap();
    let mut settled = 0;
    settle_no_visual_change_output_transaction(
        &mut ledger,
        id,
        MonotonicTimestampNs::new(7_000_002),
        |obligations| {
            assert_eq!(obligations.frame_batch_id(), Some(batch));
            settled += 1;
            Ok(())
        },
    )
    .unwrap();
    assert_eq!(settled, 1);
    assert_eq!(ledger.active_count(), 0);
    assert_eq!(ledger.counters().presented, 0);
    assert_eq!(ledger.counters().submitted_direct, 0);
    assert_eq!(ledger.counters().dropped, 1);
    assert_eq!(
        ledger
            .recent_terminal()
            .back()
            .unwrap()
            .descriptor()
            .reservation(),
        reservation
    );
}


#[test]
fn multi_overlay_detach_set_preserves_other_selected_planes() {
    let mut control = direct_control_for_transition_test();
    control.overlay_multi_planned.extend([8, 9, 10]);
    control.overlay_attached_plane = Some(9);
    assert_eq!(control.overlay_planes_to_detach_except(&[8, 10]).as_slice(), &[9]);
    let update = control.take_overlay_detach("multi");
    assert_eq!(update.kms_updates().unwrap().len(), 3);
    assert!(control.overlay_multi_planned.is_empty());
    assert!(control.overlay_attached_plane.is_none());
}

#[test]
fn overlay_offer_history_is_inline_and_requires_consecutive_exact_geometry() {
    let a = (1, 0, 0, 100, 100);
    let b = (2, 100, 0, 100, 100);
    let moved = (1, 1, 0, 100, 100);
    let mut offers = OverlayOffers::new();
    assert_eq!(next_overlay_offer_count(&offers,a),1);
    offers.push((a,3));
    offers.push((b,u32::MAX));
    assert_eq!(next_overlay_offer_count(&offers,a),4);
    assert_eq!(next_overlay_offer_count(&offers,b),u32::MAX);
    assert_eq!(next_overlay_offer_count(&offers,moved),1);
    for id in 3..=8 { offers.push(((id,0,0,1,1),1)); }
    assert!(!offers.spilled());
    offers.clear();
    assert_eq!(next_overlay_offer_count(&offers,a),1);
}
