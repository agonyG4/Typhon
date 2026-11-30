use super::*;

#[test]
fn composited_variable_runtime_reservation_is_not_quantized_at_165_hz() {
    let anchor = MonotonicTimestampNs::new(1_000_000_000);
    let now = MonotonicTimestampNs::new(1_009_400_000);
    let interval = Duration::from_nanos(6_060_606);
    let mut deadline = PresentationDeadlinePlanner::new(interval);
    deadline.note_presented(anchor);

    let reservation = plan_composited_variable_reservation(
        prepared_adaptive_sync(Some(adaptive_sync_validation_key()), true, true, false),
        reactive_double_admission(),
        &deadline,
        Some(anchor),
        now,
        interval,
        None,
    )
    .expect("qualified steady-state AdaptiveSync is variable");
    let PresentationTiming::VrrWindow {
        earliest_present,
        preferred_present,
        presentation_not_before,
        ..
    } = reservation.timing()
    else {
        panic!("runtime reservation must retain VRR timing");
    };
    assert_eq!(earliest_present.get(), 1_006_060_606);
    assert_eq!(preferred_present.get(), 1_009_400_000);
    assert_eq!(presentation_not_before, None);
    assert_ne!(preferred_present.get(), 1_012_121_212);
    assert_eq!(
        reservation.opportunity().id(),
        oblivion_one::native::buffering::PresentationOpportunityId::new(1, 2)
    );

    let prepared = PreparedCompositedReservation::Variable { reservation };
    assert_eq!(
        prepared.presentation_timing(MonotonicTimestampNs::new(1_010_000_000)),
        KmsPresentationTiming::Variable {
            earliest_submit_ns: 1_010_000_000,
        }
    );
    assert_eq!(prepared.fixed_target(), None);
    assert_eq!(prepared.fixed_submit_window(), None);
}

#[test]
fn variable_admission_requires_exact_accepted_confirmed_adaptive_sync() {
    let anchor = MonotonicTimestampNs::new(10_000_000);
    let now = MonotonicTimestampNs::new(12_000_000);
    let interval = Duration::from_nanos(6_060_606);
    let deadline = PresentationDeadlinePlanner::new(interval);
    let key = adaptive_sync_validation_key();

    for state in [
        prepared_adaptive_sync(None, false, true, false),
        prepared_adaptive_sync(Some(key), false, true, false),
        prepared_adaptive_sync(Some(key), true, false, false),
        prepared_adaptive_sync(Some(key), true, true, true),
    ] {
        assert!(
            plan_composited_variable_reservation(
                state,
                reactive_double_admission(),
                &deadline,
                Some(anchor),
                now,
                interval,
                None,
            )
            .is_err()
        );
    }

    let mut async_state = prepared_adaptive_sync(Some(key), true, true, false);
    async_state.mode = OutputPresentationMode::AdaptiveAsync;
    assert!(
        plan_composited_variable_reservation(
            async_state,
            reactive_double_admission(),
            &deadline,
            Some(anchor),
            now,
            interval,
            None,
        )
        .is_err()
    );

    let mut excluded = [reactive_double_admission(); 6];
    excluded[0].reactive_double = false;
    excluded[1].desired_credit_one = false;
    excluded[2].render_ahead = true;
    excluded[3].fixed_target_owned = true;
    excluded[4].commit_timing_applies = true;
    excluded[5].deferred_o1 = true;
    let reasons = [
        VariableReservationFallback::NotReactiveDouble,
        VariableReservationFallback::CreditAboveOne,
        VariableReservationFallback::RenderAhead,
        VariableReservationFallback::FixedTargetOwned,
        VariableReservationFallback::CommitTiming,
        VariableReservationFallback::DeferredO1,
    ];
    for (admission, reason) in excluded.into_iter().zip(reasons) {
        assert_eq!(
            plan_composited_variable_reservation(
                prepared_adaptive_sync(Some(key), true, true, false),
                admission,
                &deadline,
                Some(anchor),
                now,
                interval,
                None,
            ),
            Err(reason)
        );
    }
}
