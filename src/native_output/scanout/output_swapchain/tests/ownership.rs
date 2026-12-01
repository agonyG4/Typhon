use super::*;

#[test]
fn output_slot_linear_payload_scales_with_resolution_and_capacity() {
    for (width, height, one_slot, two_slots, three_slots) in [
        (1920, 1080, 8_294_400, 16_588_800, 24_883_200),
        (2560, 1440, 14_745_600, 29_491_200, 44_236_800),
        (3840, 2160, 33_177_600, 66_355_200, 99_532_800),
    ] {
        assert_eq!(output_slot_linear_payload_bytes(width, height), one_slot);
        assert_eq!(output_pool_linear_payload_bytes(width, height), three_slots);
        assert_eq!(
            output_pool_linear_payload_bytes(width, height) - one_slot,
            two_slots
        );
        assert_eq!(
            incremental_third_slot_linear_payload_bytes(width, height),
            one_slot
        );
    }
}

#[test]
fn invariant_diagnostics_distinguish_aliases_from_generation_failures() {
    let current = OutputSlotId::new(0).expect("current slot");
    let mut aliased = AtomicOutputSwapchain::from_presented_slots(explicit_slot_set(), current, 1)
        .expect("test swapchain");
    aliased.rendering = Some(current);
    assert_eq!(
        aliased.validate_invariants_diagnostic(),
        Err(OutputSwapchainInvariantError::SlotAliasing {
            slot: current,
            first_role: OutputSwapchainRole::Current,
            second_role: OutputSwapchainRole::Rendering,
        }),
        "only the same physical slot held by two roles is classified as aliasing"
    );

    let mut wrong_generation =
        AtomicOutputSwapchain::from_presented_slots(explicit_slot_set(), current, 1)
            .expect("test swapchain");
    let ready_slot = wrong_generation.acquire_render_slot().unwrap();
    let frame = test_frame(
        &wrong_generation,
        ready_slot,
        test_target(1, 1, PresentationTargetReason::Normal),
    );
    wrong_generation.finish_render_owned(frame).unwrap();
    wrong_generation
        .ready
        .as_mut()
        .expect("READY frame")
        .pool_generation = 2;
    assert!(matches!(
        wrong_generation.validate_invariants_diagnostic(),
        Err(OutputSwapchainInvariantError::FramePoolGenerationMismatch {
            role: OutputSwapchainRole::Ready,
            expected_pool_generation: 1,
            actual_pool_generation: 2,
            ..
        })
    ));

    let mut inconsistent =
        AtomicOutputSwapchain::from_presented_slots(explicit_slot_set(), current, 1)
            .expect("test swapchain");
    inconsistent.rendering_reservation = Some(FramePresentationReservation::Fixed(test_target(
        1,
        1,
        PresentationTargetReason::Normal,
    )));
    assert_eq!(
        inconsistent.validate_invariants_diagnostic(),
        Err(OutputSwapchainInvariantError::RenderingReservationWithoutSlot)
    );
}

#[test]
fn physical_frame_key_is_qualified_by_logical_output() {
    let first = OutputFrameKey {
        output_id: OutputId::from_raw(1).expect("nonzero output id"),
        frame_id: 1,
        protocol_batch_id: CompositorFrameBatchId::new(
            NonZeroU64::new(1).expect("nonzero batch id"),
        ),
        transaction_id: OutputTransactionId::new(
            NonZeroU64::new(1).expect("nonzero transaction id"),
        ),
        slot: OutputSlotId::new(0).expect("output slot"),
        framebuffer_id: FramebufferId::new(1).expect("nonzero framebuffer id"),
        render_generation: 1,
        pool_generation: 1,
    };
    let second = OutputFrameKey {
        output_id: OutputId::from_raw(2).expect("nonzero output id"),
        ..first
    };

    assert_ne!(first, second);
}

#[test]
fn swapchain_rejects_a_frame_from_another_logical_output() {
    let slots = OutputSlotSet::new([
        OutputSlotId::new(0).expect("slot 0"),
        OutputSlotId::new(1).expect("slot 1"),
        OutputSlotId::new(2).expect("slot 2"),
    ])
    .expect("test slots");
    let first = OutputId::from_raw(1).expect("nonzero output id");
    let second = OutputId::from_raw(2).expect("nonzero output id");
    let mut swapchain = AtomicOutputSwapchain::from_presented_slots_for_output(
        first,
        slots,
        OutputSlotId::new(0).expect("current slot"),
        1,
    )
    .expect("test swapchain");
    let slot = swapchain.acquire_render_slot().expect("render slot");
    let mut frame = test_frame(
        &swapchain,
        slot,
        test_target(1, 1, PresentationTargetReason::ReactiveDouble),
    );
    frame.output_id = second;

    assert!(swapchain.finish_render_owned(frame).is_err());
}

#[test]
fn pending_frame_without_render_or_kms_completion_proof_is_not_releasable() {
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
    let slot = swapchain.acquire_render_slot().expect("render slot");
    let mut frame = test_frame(
        &swapchain,
        slot,
        test_target(1, 10, PresentationTargetReason::ReactiveDouble),
    );
    let _ = frame.render_fence.take_timing_fd();
    let _ = frame
        .render_fence
        .take_submission_fd()
        .expect("test submission fence");
    let token = PageFlipToken::new(101).expect("pageflip token");
    swapchain
        .submission_succeeded(frame, token, None, now(1), now(2))
        .expect("frame enters pending ownership");

    assert!(swapchain.pending_fence_signaled().is_err());
    assert_eq!(swapchain.pending_slot(), Some(slot));
}

#[test]
fn sustained_predictive_worker_move_recycles_primary_and_cursor_owners() {
    fn render_move_frame(
        swapchain: &mut AtomicOutputSwapchain,
        cursor: &mut crate::native_output::output::NativeAtomicCursor,
        frame_number: u64,
    ) {
        let slot = swapchain
            .acquire_render_slot_for_limit(2)
            .expect("predictive triple buffering must admit one future frame");
        let target = predictive_test_target(frame_number, frame_number.saturating_mul(10));
        let mut frame = test_frame(swapchain, slot, target);
        frame.render_generation = frame_number;
        cursor.set_position(
            i32::try_from(frame_number).expect("test pointer position fits"),
            40,
        );
        let mut cursor_state = cursor.desired().clone();
        cursor_state.visible = true;
        cursor_state.framebuffer_id = Some(91);
        frame.frozen_cursor_plan = FrozenPrimaryCursorPlan {
            delivery: PresentedCursorDelivery::Hardware,
            primary_presentation: FrozenPrimaryCursorPresentation::Preserve,
            cursor_test_policy: FrozenCursorTestPolicy::Skip,
        };
        frame.frozen_cursor_plane_owner = Some(FrozenCursorPlaneOwner {
            revision: cursor.desired_revision(),
            client_source_key: None,
            capability_key: None,
            pin: Some(
                cursor
                    .pin_framebuffer_for(&cursor_state)
                    .expect("cursor framebuffer must remain owned while rendering"),
            ),
        });
        swapchain
            .finish_render_owned(frame)
            .expect("rendered move frame becomes ready");
    }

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
    let mut cursor = crate::native_output::output::test_cursor_for_worker();
    let iterations = 512_u64;
    let mut latest_presented_geometry = 0;

    for frame_number in 1..=iterations {
        if frame_number == 1 {
            render_move_frame(&mut swapchain, &mut cursor, frame_number);
        }

        let token = PageFlipToken::new(frame_number.saturating_add(10_000)).expect("worker token");
        let (submission_fence, cursor_owner) = swapchain
            .take_ready_for_worker(token, now(frame_number.saturating_mul(10)))
            .expect("ready primary enters worker queue");
        drop(submission_fence);
        let cursor_owner = cursor_owner.expect("primary carries frozen cursor owner");
        assert_eq!(
            cursor_owner.pin.as_ref().map(|pin| pin.framebuffer_id()),
            Some(FramebufferId::new(91).unwrap())
        );

        if frame_number < iterations {
            render_move_frame(&mut swapchain, &mut cursor, frame_number + 1);
        }
        swapchain
            .validate_invariants_for(NativeOutputPacingMode::PredictiveTriple)
            .expect("worker queued primary plus one ready future remains bounded");

        swapchain
            .promote_worker_queued(
                token,
                None,
                now(frame_number.saturating_mul(10).saturating_add(1)),
                now(frame_number.saturating_mul(10).saturating_add(2)),
            )
            .expect("worker submission promotes exact primary");
        let completed = swapchain
            .complete_pageflip(token, 1)
            .expect("exact primary pageflip completes");
        assert_eq!(completed.frame.render_generation, frame_number);
        latest_presented_geometry = completed.frame.render_generation;
        swapchain
            .note_physical_primary_presentation(
                completed
                    .frame
                    .require_fixed_target()
                    .expect("bound target")
                    .physical_claim(),
            )
            .expect("physical primary claim remains ordered");
        drop(cursor_owner);
        swapchain
            .validate_invariants_for(NativeOutputPacingMode::PredictiveTriple)
            .expect("completed primary releases its slot exactly once");
    }

    assert_eq!(latest_presented_geometry, iterations);
    assert_eq!(swapchain.worker_queued_token(), None);
    assert_eq!(swapchain.pending_token(), None);
    assert_eq!(swapchain.ready_identity(), None);
    assert_eq!(swapchain.free_slot_count(), 2);
    assert!(swapchain.acquire_render_slot_for_limit(2).is_ok());
}

#[test]
fn ready_target_replacement_updates_target_and_submit_window_together() {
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
    let frontier = test_target(1, 10, PresentationTargetReason::ReactiveDouble);
    swapchain
        .note_physical_primary_presentation(frontier.physical_claim())
        .expect("frontier is the first physical presentation");
    let slot = swapchain.acquire_render_slot().expect("render slot");
    let old_target = test_target(3, 30, PresentationTargetReason::Normal);
    let frame = test_frame(&swapchain, slot, old_target);
    let transaction_id = frame.transaction_id;
    swapchain
        .finish_render_owned(frame)
        .expect("frame becomes ready");

    let mut new_target = test_target(2, 20, PresentationTargetReason::Normal);
    new_target.submit_not_before = MonotonicTimestampNs::new(15);
    new_target.render_start_deadline = new_target.submit_not_before;
    let submit_window = KmsSubmitWindow::try_new(20, 15, 1, 1)
        .expect("replacement target has a reachable KMS window");
    swapchain
        .replace_ready_target(transaction_id, old_target, new_target, submit_window)
        .expect("ready target replacement succeeds");

    let identity = swapchain.ready_identity().expect("ready identity");
    assert_eq!(identity.fixed_target(), Some(new_target));
    let window = swapchain.ready_submit_window().expect("ready window");
    assert_eq!(window.target_presentation_ns(), 20);
    assert_eq!(window.earliest_submit_ns(), 15);
    assert!(
        swapchain
            .validate_ready_target_replacement(transaction_id, old_target, new_target)
            .is_err()
    );
}

#[test]
fn ready_target_replacement_orders_after_a_worker_queued_predecessor() {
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
    let frontier = test_target(1, 10, PresentationTargetReason::ReactiveDouble);
    swapchain
        .note_physical_primary_presentation(frontier.physical_claim())
        .expect("frontier is the first physical presentation");

    let predecessor_slot = swapchain.acquire_render_slot().expect("predecessor slot");
    swapchain
        .finish_render_owned(test_frame(
            &swapchain,
            predecessor_slot,
            test_target(2, 20, PresentationTargetReason::Normal),
        ))
        .expect("predecessor becomes ready");
    let (submission_fence, _) = swapchain
        .take_ready_for_worker(PageFlipToken::new(21).expect("worker token"), now(21))
        .expect("predecessor enters the worker queue");
    drop(submission_fence);

    let ready_slot = swapchain.acquire_render_slot().expect("ready slot");
    let old_target = test_target(4, 40, PresentationTargetReason::Normal);
    let frame = test_frame(&swapchain, ready_slot, old_target);
    let transaction_id = frame.transaction_id;
    swapchain
        .finish_render_owned(frame)
        .expect("later frame becomes ready");
    let mut new_target = test_target(3, 30, PresentationTargetReason::Normal);
    new_target.submit_not_before = MonotonicTimestampNs::new(25);
    new_target.render_start_deadline = new_target.submit_not_before;
    let submit_window = KmsSubmitWindow::try_new(30, 25, 1, 1)
        .expect("replacement target has a reachable KMS window");

    swapchain
        .replace_ready_target(transaction_id, old_target, new_target, submit_window)
        .expect("replacement remains ordered after the worker predecessor");
    assert_eq!(
        swapchain
            .ready_identity()
            .and_then(|identity| identity.fixed_target()),
        Some(new_target)
    );
}

#[test]
fn admission_count_matches_double_and_triple_across_primary_ownership() {
    let slots = OutputSlotSet::new([
        OutputSlotId::new(0).unwrap(),
        OutputSlotId::new(1).unwrap(),
        OutputSlotId::new(2).unwrap(),
    ])
    .unwrap();
    let mut swapchain =
        AtomicOutputSwapchain::from_presented_slots(slots, OutputSlotId::new(0).unwrap(), 1)
            .unwrap();
    let check = |swapchain: &AtomicOutputSwapchain, double, triple| {
        for (limit, count) in [(1, double), (2, triple)] {
            assert_eq!(swapchain.admissible_free_slot_count(limit), count);
            assert_eq!(
                swapchain.render_target_available_for_limit(limit),
                count > 0
            );
        }
    };
    check(&swapchain, 2, 2);
    let slot = swapchain.acquire_render_slot_for_limit(1).unwrap();
    check(&swapchain, 0, 0);
    let frame = test_frame(
        &swapchain,
        slot,
        test_target(1, 10, PresentationTargetReason::ReactiveDouble),
    );
    swapchain.finish_render_owned(frame).unwrap();
    check(&swapchain, 0, 0);
    let token = PageFlipToken::new(41).unwrap();
    let (fence, _) = swapchain
        .take_ready_for_worker(token, MonotonicTimestampNs::new(2))
        .unwrap();
    drop(fence);
    check(&swapchain, 0, 1);
    swapchain
        .promote_worker_queued(
            token,
            None,
            MonotonicTimestampNs::new(3),
            MonotonicTimestampNs::new(4),
        )
        .unwrap();
    check(&swapchain, 0, 1);
    swapchain.complete_pageflip(token, 1).unwrap();
    check(&swapchain, 2, 2);
}

#[test]
fn residency_summary_protects_the_current_scanout_slot() {
    let slots = OutputSlotSet::new([
        OutputSlotId::new(0).expect("slot 0"),
        OutputSlotId::new(1).expect("slot 1"),
        OutputSlotId::new(2).expect("slot 2"),
    ])
    .expect("test slots");
    let swapchain = AtomicOutputSwapchain::from_presented_slots(
        slots,
        OutputSlotId::new(0).expect("current slot"),
        9,
    )
    .expect("test swapchain");
    let states = [
        OutputSlotId::new(0).expect("slot 0"),
        OutputSlotId::new(1).expect("slot 1"),
        OutputSlotId::new(2).expect("slot 2"),
    ]
    .map(|slot| swapchain.residency_protection(slot));
    let summary = crate::gpu_residency::output_pool_domain_snapshot(9, 10, 10, states);

    assert_eq!(summary.resource_count, 3);
    assert_eq!(summary.pinned_count, 1);
    assert_eq!(summary.active_count, 1);
    assert_eq!(summary.fixed_pool_reusable_count, 2);
    assert_eq!(summary.reusable_count, 0);
    assert_eq!(summary.compositor_owned_estimated_bytes, 3 * 10 * 10 * 4);
}

#[cfg(test)]
mod invariant_proof_tests {
    use super::*;

    #[test]
    fn structural_proof_cannot_hide_mutated_ownership_or_domain() {
        let current = OutputSlotId::new(0).unwrap();
        let mut swap =
            AtomicOutputSwapchain::from_presented_slots(explicit_slot_set(), current, 1).unwrap();
        assert!(swap.validate_invariants_diagnostic().is_ok());
        assert!(
            swap.invariant_proof
                .borrow()
                .as_ref()
                .unwrap()
                .matches(&swap)
        );
        swap.rendering = Some(current);
        assert_eq!(
            swap.validate_invariants_diagnostic(),
            swap.validate_invariants_uncached()
        );
        assert!(swap.invariant_proof.borrow().is_none());
        swap.rendering = None;
        let slot = swap.acquire_render_slot().unwrap();
        let frame = test_frame(
            &swap,
            slot,
            test_target(1, 1, PresentationTargetReason::Normal),
        );
        swap.finish_render_owned(frame).unwrap();
        assert!(swap.validate_invariants_diagnostic().is_ok());
        assert!(
            swap.invariant_proof
                .borrow()
                .as_ref()
                .unwrap()
                .matches(&swap)
        );
        let original_timing = swap.ready.as_ref().unwrap().presentation_timing;
        swap.ready.as_mut().unwrap().presentation_timing = KmsPresentationTiming::variable(1);
        assert!(matches!(
            swap.validate_invariants_diagnostic(),
            Err(OutputSwapchainInvariantError::FramePresentationDomainInvalid { .. })
        ));
        swap.ready.as_mut().unwrap().presentation_timing = original_timing;
        assert!(swap.validate_invariants_diagnostic().is_ok());
        swap.ready.as_mut().unwrap().pool_generation = 2;
        assert_eq!(
            swap.validate_invariants_diagnostic(),
            swap.validate_invariants_uncached()
        );
        assert!(swap.invariant_proof.borrow().is_none());
    }
}
