use super::*;

#[test]
fn reserved_claim_order_is_rejected_even_when_metadata_looks_later() {
    let predecessor_claim = PrimaryRefreshClaim {
        sequence: 4,
        presentation_time: MonotonicTimestampNs::new(40),
        clock_generation: 1,
    };
    let (mut swapchain, _) = swapchain_with_submitted_claim(predecessor_claim);
    let successor_slot = swapchain.acquire_render_slot().expect("successor slot");
    let successor = test_target(3, 30, PresentationTargetReason::PredictedPressure);

    let error = swapchain
        .finish_render_owned(test_frame(&swapchain, successor_slot, successor))
        .expect_err("a reserved successor behind its predecessor must be rejected");
    assert!(error.to_string().contains("physical claim"));
}

#[test]
fn duplicate_physical_claim_is_rejected() {
    let predecessor_claim = PrimaryRefreshClaim {
        sequence: 2,
        presentation_time: MonotonicTimestampNs::new(20),
        clock_generation: 1,
    };
    let (mut swapchain, _) = swapchain_with_submitted_claim(predecessor_claim);
    let successor_slot = swapchain.acquire_render_slot().expect("successor slot");
    let mut successor = test_target(3, 30, PresentationTargetReason::PredictedPressure);
    successor.physical_claim = predecessor_claim;

    let error = swapchain
        .finish_render_owned(test_frame(&swapchain, successor_slot, successor))
        .expect_err("two live frames cannot claim the same physical refresh");
    assert!(!error.to_string().is_empty());
}

#[test]
fn physical_claim_revalidation_classifies_generation_and_regression_violations() {
    let claim = PrimaryRefreshClaim {
        sequence: 2,
        presentation_time: MonotonicTimestampNs::new(20),
        clock_generation: 1,
    };
    let (mut swapchain, predecessor_token) = swapchain_with_submitted_claim(claim);

    assert_eq!(
        swapchain.revalidate_physical_primary_presentation(PrimaryRefreshClaim {
            clock_generation: 2,
            ..claim
        }),
        PhysicalPrimaryClaimRevalidation::Fatal(PhysicalPrimaryClaimViolation::GenerationMismatch)
    );
    swapchain
        .complete_pageflip(predecessor_token, 1)
        .expect("predecessor pageflip");
    swapchain
        .note_physical_primary_presentation(claim)
        .expect("first physical claim");
    assert_eq!(
        swapchain.revalidate_physical_primary_presentation(claim),
        PhysicalPrimaryClaimRevalidation::Fatal(PhysicalPrimaryClaimViolation::Regression)
    );
}

#[test]
fn pending_claim_allows_physical_pageflip_before_predicted_time() {
    let claim = PrimaryRefreshClaim {
        sequence: 1,
        presentation_time: MonotonicTimestampNs::new(20),
        clock_generation: 1,
    };
    let target = test_target(1, 20, PresentationTargetReason::Normal);
    let (mut swapchain, predecessor_token) = swapchain_with_submitted_target(target);

    let actual_claim = PrimaryRefreshClaim {
        presentation_time: MonotonicTimestampNs::new(10),
        ..claim
    };
    assert_eq!(
        swapchain.revalidate_physical_primary_presentation(actual_claim),
        PhysicalPrimaryClaimRevalidation::Valid
    );
    swapchain
        .complete_pageflip(predecessor_token, 1)
        .expect("pending predecessor pageflip");
    swapchain
        .note_physical_primary_presentation(actual_claim)
        .expect("first physical claim");
}

#[test]
fn physical_predecessor_miss_revalidates_ready_without_mutating_its_claim() {
    let slots = OutputSlotSet::new([
        OutputSlotId::new(0).expect("slot 0"),
        OutputSlotId::new(1).expect("slot 1"),
        OutputSlotId::new(2).expect("slot 2"),
    ])
    .expect("test slots");
    let mut swapchain = AtomicOutputSwapchain::from_presented_slots(
        slots,
        OutputSlotId::new(0).expect("current slot"),
        1,
    )
    .expect("test swapchain");

    let predecessor_slot = swapchain.acquire_render_slot().expect("predecessor slot");
    let mut predecessor = test_target(4, 40, PresentationTargetReason::ReactiveDouble);
    predecessor.physical_claim = PrimaryRefreshClaim {
        sequence: 2,
        presentation_time: MonotonicTimestampNs::new(20),
        clock_generation: 1,
    };
    swapchain
        .finish_render_owned(test_frame(&swapchain, predecessor_slot, predecessor))
        .expect("predecessor ready");
    let predecessor_token = PageFlipToken::new(20).expect("predecessor token");
    swapchain
        .submit_ready(predecessor_token, None)
        .expect("predecessor submitted");

    let successor_slot = swapchain.acquire_render_slot().expect("successor slot");
    let mut successor = test_target(3, 30, PresentationTargetReason::PredictedPressure);
    successor.physical_claim = PrimaryRefreshClaim {
        sequence: 3,
        presentation_time: MonotonicTimestampNs::new(30),
        clock_generation: 1,
    };
    swapchain
        .finish_render_owned(test_frame(&swapchain, successor_slot, successor))
        .expect("successor ready");
    let ready_before_miss = swapchain.ready_identity().expect("ready identity");
    swapchain
        .complete_pageflip(predecessor_token, 1)
        .expect("predecessor pageflip");

    let result = swapchain.revalidate_physical_primary_presentation(PrimaryRefreshClaim {
        sequence: 3,
        presentation_time: MonotonicTimestampNs::new(30),
        clock_generation: 1,
    });
    assert_eq!(
        result,
        PhysicalPrimaryClaimRevalidation::OvertakesReady {
            owner: ready_before_miss
        }
    );
    assert_eq!(swapchain.ready_identity(), Some(ready_before_miss));
}

#[test]
fn physical_predecessor_miss_revalidates_worker_claim_without_duplicate_submit() {
    let slots = OutputSlotSet::new([
        OutputSlotId::new(0).expect("slot 0"),
        OutputSlotId::new(1).expect("slot 1"),
        OutputSlotId::new(2).expect("slot 2"),
    ])
    .expect("test slots");
    let mut swapchain = AtomicOutputSwapchain::from_presented_slots(
        slots,
        OutputSlotId::new(0).expect("current slot"),
        1,
    )
    .expect("test swapchain");

    let predecessor_slot = swapchain.acquire_render_slot().expect("predecessor slot");
    let mut predecessor = test_target(4, 40, PresentationTargetReason::ReactiveDouble);
    predecessor.physical_claim = PrimaryRefreshClaim {
        sequence: 2,
        presentation_time: MonotonicTimestampNs::new(20),
        clock_generation: 1,
    };
    swapchain
        .finish_render_owned(test_frame(&swapchain, predecessor_slot, predecessor))
        .expect("predecessor ready");
    let predecessor_token = PageFlipToken::new(21).expect("predecessor token");
    swapchain
        .submit_ready(predecessor_token, None)
        .expect("predecessor submitted");

    let successor_slot = swapchain.acquire_render_slot().expect("successor slot");
    let mut successor = test_target(3, 30, PresentationTargetReason::PredictedPressure);
    successor.physical_claim = PrimaryRefreshClaim {
        sequence: 3,
        presentation_time: MonotonicTimestampNs::new(30),
        clock_generation: 1,
    };
    swapchain
        .finish_render_owned(test_frame(&swapchain, successor_slot, successor))
        .expect("successor ready");
    swapchain
        .take_ready_for_worker(PageFlipToken::new(22).expect("worker token"), now(1))
        .expect("successor worker queued");
    let worker_before_miss = swapchain.worker_queued_identity().expect("worker identity");

    let result = swapchain.revalidate_physical_primary_presentation(PrimaryRefreshClaim {
        sequence: 3,
        presentation_time: MonotonicTimestampNs::new(30),
        clock_generation: 1,
    });
    assert_eq!(
        result,
        PhysicalPrimaryClaimRevalidation::OvertakesWorkerQueued {
            owner: worker_before_miss
        }
    );
    assert_eq!(swapchain.worker_queued_identity(), Some(worker_before_miss));
}
