use oblivion_one::native::presentation_deadline::{
    MonotonicTimestampNs, PresentationDeadlinePlanner,
};
use oblivion_one::native::presentation_timing::{PresentationDomain, PresentationTiming};
use oblivion_one::native::vrr_window::{VrrWindowPlanInput, VrrWindowPlanner};
use std::time::Duration;

const ANCHOR_NS: u64 = 1_000_000_000;
const REFRESH_165_HZ_NS: u64 = 6_060_606;

fn input(now: u64, not_before: Option<u64>) -> VrrWindowPlanInput {
    VrrWindowPlanInput {
        anchor: MonotonicTimestampNs::new(ANCHOR_NS),
        now: MonotonicTimestampNs::new(now),
        not_before: not_before.map(MonotonicTimestampNs::new),
        shortest_interval: Duration::from_nanos(REFRESH_165_HZ_NS),
        longest_interval: None,
    }
}

fn vrr_fields(
    timing: PresentationTiming,
) -> (
    MonotonicTimestampNs,
    MonotonicTimestampNs,
    Option<MonotonicTimestampNs>,
    Duration,
    Option<Duration>,
) {
    match timing {
        PresentationTiming::VrrWindow {
            earliest_present,
            preferred_present,
            service_deadline,
            shortest_interval,
            longest_interval,
            ..
        } => (
            earliest_present,
            preferred_present,
            service_deadline,
            shortest_interval,
            longest_interval,
        ),
        other => panic!("expected a VRR window, got {other:?}"),
    }
}

#[test]
fn vrr_window_at_165_hz_preserves_non_grid_now_and_unknown_minimum() {
    let timing = VrrWindowPlanner::plan(input(1_009_400_000, None)).unwrap();

    assert_eq!(timing.domain(), PresentationDomain::VrrWindow);
    assert_eq!(
        vrr_fields(timing),
        (
            MonotonicTimestampNs::new(1_006_060_606),
            MonotonicTimestampNs::new(1_009_400_000),
            None,
            Duration::from_nanos(6_060_606),
            None,
        )
    );
    let (earliest, preferred, _, _, _) = vrr_fields(timing);
    assert!(MonotonicTimestampNs::new(ANCHOR_NS) <= earliest);
    assert!(earliest <= preferred);
    assert_ne!(
        MonotonicTimestampNs::new(1_009_400_000),
        MonotonicTimestampNs::new(1_012_121_212),
    );
}

#[test]
fn vrr_window_before_physical_earliest_uses_earliest_as_preferred() {
    let timing = VrrWindowPlanner::plan(input(1_002_000_000, None)).unwrap();

    assert_eq!(
        vrr_fields(timing).1,
        MonotonicTimestampNs::new(1_006_060_606)
    );
}

#[test]
fn vrr_window_preserves_non_grid_commit_timing_lower_bound() {
    let not_before = 1_010_333_333;
    let timing = VrrWindowPlanner::plan(input(1_002_000_000, Some(not_before))).unwrap();

    assert_eq!(vrr_fields(timing).1, MonotonicTimestampNs::new(not_before));
    let PresentationTiming::VrrWindow {
        presentation_not_before,
        preferred_present,
        ..
    } = timing
    else {
        panic!("expected a VRR window");
    };
    assert_eq!(
        presentation_not_before,
        Some(MonotonicTimestampNs::new(not_before))
    );
    assert_eq!(preferred_present.get() - ANCHOR_NS, 10_333_333);
}

#[test]
fn vrr_window_keeps_physical_earliest_separate_from_missing_logical_bound() {
    let timing = VrrWindowPlanner::plan(input(1_002_000_000, None)).unwrap();

    let PresentationTiming::VrrWindow {
        earliest_present,
        presentation_not_before,
        preferred_present,
        ..
    } = timing
    else {
        panic!("expected a VRR window");
    };

    assert_eq!(earliest_present.get() - ANCHOR_NS, 6_060_606);
    assert_eq!(presentation_not_before, None);
    assert_eq!(preferred_present, earliest_present);
}

#[test]
fn vrr_window_keeps_six_ms_physical_and_ten_ms_logical_bounds_distinct() {
    let mut input = input(ANCHOR_NS, None);
    input.shortest_interval = Duration::from_millis(6);
    let physical_only = VrrWindowPlanner::plan(input).unwrap();
    input.not_before = Some(MonotonicTimestampNs::new(1_010_333_333));
    let logically_delayed = VrrWindowPlanner::plan(input).unwrap();

    let PresentationTiming::VrrWindow {
        earliest_present: physical_earliest,
        presentation_not_before: no_logical_bound,
        preferred_present: physical_preferred,
        ..
    } = physical_only
    else {
        panic!("expected a VRR window");
    };
    let PresentationTiming::VrrWindow {
        earliest_present: delayed_earliest,
        presentation_not_before: logical_bound,
        preferred_present: delayed_preferred,
        ..
    } = logically_delayed
    else {
        panic!("expected a VRR window");
    };

    assert_eq!(physical_earliest.get(), 1_006_000_000);
    assert_eq!(physical_preferred, physical_earliest);
    assert_eq!(no_logical_bound, None);
    assert_eq!(delayed_earliest, physical_earliest);
    assert_eq!(
        logical_bound,
        Some(MonotonicTimestampNs::new(1_010_333_333))
    );
    assert_eq!(delayed_preferred, MonotonicTimestampNs::new(1_010_333_333));
}

#[test]
fn vrr_window_current_time_dominates_stale_not_before() {
    let timing = VrrWindowPlanner::plan(input(1_009_400_000, Some(1_003_000_000))).unwrap();

    assert_eq!(
        vrr_fields(timing).1,
        MonotonicTimestampNs::new(1_009_400_000)
    );
    let PresentationTiming::VrrWindow {
        presentation_not_before,
        preferred_present,
        ..
    } = timing
    else {
        panic!("expected a VRR window");
    };
    assert_eq!(
        presentation_not_before,
        Some(MonotonicTimestampNs::new(1_003_000_000))
    );
    assert!(presentation_not_before.unwrap() <= preferred_present);
}

#[test]
fn vrr_window_after_long_idle_uses_now_without_refresh_cycle_search() {
    let now = ANCHOR_NS + 100_000_000;
    let timing = VrrWindowPlanner::plan(input(now, None)).unwrap();

    assert_eq!(vrr_fields(timing).1, MonotonicTimestampNs::new(now));
}

#[test]
fn vrr_window_rejects_zero_shortest_interval() {
    let mut input = input(ANCHOR_NS, None);
    input.shortest_interval = Duration::ZERO;

    assert_eq!(VrrWindowPlanner::plan(input), None);
}

#[test]
fn vrr_window_rejects_interval_outside_timestamp_domain() {
    let mut input = input(ANCHOR_NS, None);
    input.shortest_interval = Duration::from_secs(u64::MAX);

    assert_eq!(VrrWindowPlanner::plan(input), None);
}

#[test]
fn vrr_window_rejects_timestamp_overflow() {
    let anchor = MonotonicTimestampNs::new(u64::MAX - REFRESH_165_HZ_NS + 1);
    let input = VrrWindowPlanInput {
        anchor,
        now: anchor,
        not_before: None,
        shortest_interval: Duration::from_nanos(REFRESH_165_HZ_NS),
        longest_interval: None,
    };

    assert_eq!(VrrWindowPlanner::plan(input), None);
}

#[test]
fn vrr_window_rejects_now_before_physical_anchor() {
    let mut input = input(ANCHOR_NS, None);
    input.now = MonotonicTimestampNs::new(ANCHOR_NS - 1);

    assert_eq!(VrrWindowPlanner::plan(input), None);
}

#[test]
fn fixed_grid_and_vrr_window_choose_distinct_165_hz_times() {
    let now = MonotonicTimestampNs::new(1_009_400_000);
    let mut fixed_planner =
        PresentationDeadlinePlanner::new(Duration::from_nanos(REFRESH_165_HZ_NS));
    fixed_planner.note_presented(MonotonicTimestampNs::new(ANCHOR_NS));
    let fixed = fixed_planner.plan_normal(now, Duration::ZERO).unwrap();
    let vrr = VrrWindowPlanner::plan(input(now.get(), None)).unwrap();

    assert_eq!(
        fixed.presentation_time,
        MonotonicTimestampNs::new(1_012_121_212)
    );
    assert_eq!(vrr_fields(vrr).1, MonotonicTimestampNs::new(1_009_400_000));
}

#[test]
fn vrr_window_carries_a_known_minimum_refresh_and_drops_an_inverted_one() {
    let floor_48_hz = Duration::from_nanos(20_833_333);
    let mut known = input(1_009_400_000, None);
    known.longest_interval = Some(floor_48_hz);
    let (.., longest) = vrr_fields(VrrWindowPlanner::plan(known).unwrap());
    assert_eq!(longest, Some(floor_48_hz));

    let (.., longest) = vrr_fields(VrrWindowPlanner::plan(input(1_009_400_000, None)).unwrap());
    assert_eq!(longest, None);

    let mut inverted = input(1_009_400_000, None);
    inverted.longest_interval = Some(Duration::from_nanos(REFRESH_165_HZ_NS));
    let (.., longest) = vrr_fields(VrrWindowPlanner::plan(inverted).unwrap());
    assert_eq!(longest, None);
}

#[test]
fn vrr_window_does_not_synthesize_service_below_the_edid_floor() {
    let floor = Duration::from_nanos(1_000_000_000 / 48);
    for fps in [20, 30, 40, 45, 48, 60, 90, 120, 165] {
        let now = ANCHOR_NS + 1_000_000_000 / fps;
        let mut plan = input(now, None);
        plan.longest_interval = Some(floor);
        let (earliest, preferred, service, _, longest) =
            vrr_fields(VrrWindowPlanner::plan(plan).unwrap());
        assert_eq!(earliest.get(), ANCHOR_NS + REFRESH_165_HZ_NS);
        assert_eq!(preferred.get(), now, "{fps} fps must not be quantized");
        assert_eq!(service, None, "{fps} fps must not create a service pulse");
        assert_eq!(longest, Some(floor));
    }
}

mod vrr_overlap {
    use super::*;
    use oblivion_one::core::OutputId;
    use oblivion_one::native::buffering::PresentationOpportunityId;
    use oblivion_one::native::kms::PageFlipToken;
    use oblivion_one::native::vrr_window::{
        VrrOverlapAdmission, VrrOverlapIntent, VrrOverlapPredecessor, VrrOverlapRejection,
    };
    use std::num::NonZeroU64;

    fn eligible() -> VrrOverlapAdmission {
        VrrOverlapAdmission {
            confirmed_adaptive_sync: true,
            predecessor_is_variable_composited: true,
            worker_transport_healthy: true,
            triple_slots_available: true,
            new_owner_content: true,
            no_prepared_primary: true,
            no_queued_commit: true,
            no_interactive_or_timed_work: true,
            stable_owner_interval: Some(Duration::from_nanos(REFRESH_165_HZ_NS)),
        }
    }

    fn clock_and_predecessor() -> (PresentationDeadlinePlanner, VrrOverlapPredecessor) {
        let mut clock = PresentationDeadlinePlanner::new(Duration::from_nanos(REFRESH_165_HZ_NS));
        clock.note_presented(MonotonicTimestampNs::new(ANCHOR_NS));
        let predecessor = VrrOverlapPredecessor {
            output: OutputId::from_raw(1).unwrap(),
            output_generation: 3,
            transaction: NonZeroU64::new(42).unwrap(),
            token: PageFlipToken::new(23).unwrap(),
            opportunity: clock.next_variable_opportunity_id().unwrap(),
        };
        (clock, predecessor)
    }

    fn prepare(
        predecessor: VrrOverlapPredecessor,
        admission: VrrOverlapAdmission,
    ) -> Result<VrrOverlapIntent, VrrOverlapRejection> {
        VrrOverlapIntent::prepare(
            predecessor,
            MonotonicTimestampNs::new(ANCHOR_NS + 2_000_000),
            Duration::from_nanos(REFRESH_165_HZ_NS),
            Some(Duration::from_nanos(20_833_333)),
            admission,
        )
    }

    fn settle(clock: &mut PresentationDeadlinePlanner, at: u64) {
        let presented = clock
            .prepare_variable_presented(MonotonicTimestampNs::new(at))
            .unwrap();
        clock.commit_presented(presented);
    }

    #[test]
    fn overlap_admission_only_accepts_near_ceiling_stable_demand() {
        let (_, predecessor) = clock_and_predecessor();
        for fps in [20, 30, 48, 60, 90, 120, 150, 165, 240] {
            let admission = VrrOverlapAdmission {
                stable_owner_interval: Some(Duration::from_nanos(1_000_000_000 / fps)),
                ..eligible()
            };
            assert_eq!(
                prepare(predecessor, admission).is_ok(),
                fps == 150 || fps == 165,
                "fps {fps}"
            );
        }
        assert_eq!(
            prepare(
                predecessor,
                VrrOverlapAdmission {
                    stable_owner_interval: None,
                    ..eligible()
                }
            ),
            Err(VrrOverlapRejection::CadenceNotNearCeiling)
        );
    }

    #[test]
    fn overlap_admission_fails_closed_for_every_pipeline_guard() {
        let (_, predecessor) = clock_and_predecessor();
        let a = eligible();
        for invalid in [
            VrrOverlapAdmission {
                confirmed_adaptive_sync: false,
                ..a
            },
            VrrOverlapAdmission {
                predecessor_is_variable_composited: false,
                ..a
            },
            VrrOverlapAdmission {
                worker_transport_healthy: false,
                ..a
            },
            VrrOverlapAdmission {
                triple_slots_available: false,
                ..a
            },
            VrrOverlapAdmission {
                new_owner_content: false,
                ..a
            },
            VrrOverlapAdmission {
                no_prepared_primary: false,
                ..a
            },
            VrrOverlapAdmission {
                no_queued_commit: false,
                ..a
            },
            VrrOverlapAdmission {
                no_interactive_or_timed_work: false,
                ..a
            },
        ] {
            assert_eq!(
                prepare(predecessor, invalid),
                Err(VrrOverlapRejection::UnsafePipeline)
            );
        }
    }

    #[test]
    fn overlap_binds_only_after_actual_predecessor_completion() {
        let (mut clock, predecessor) = clock_and_predecessor();
        let intent = prepare(predecessor, eligible()).unwrap();
        let actual = MonotonicTimestampNs::new(ANCHOR_NS + 7_425_000);
        let rendered = MonotonicTimestampNs::new(ANCHOR_NS + 4_000_000);
        let now = MonotonicTimestampNs::new(ANCHOR_NS + 7_600_000);
        assert_eq!(
            intent.bind_after_pageflip(predecessor, actual, rendered, now, &clock),
            Err(VrrOverlapRejection::ClockOrSequenceMismatch)
        );
        settle(&mut clock, actual.get());
        let opportunity = intent
            .bind_after_pageflip(predecessor, actual, rendered, now, &clock)
            .unwrap();
        assert_eq!(
            opportunity.id(),
            PresentationOpportunityId::new(
                predecessor.opportunity.clock_generation(),
                predecessor.opportunity.sequence() + 1
            )
        );
        assert_eq!(
            vrr_fields(opportunity.timing()).0.get(),
            actual.get() + REFRESH_165_HZ_NS
        );
        assert_eq!(
            vrr_fields(opportunity.timing()).1.get(),
            actual.get() + REFRESH_165_HZ_NS
        );
        assert_eq!(vrr_fields(opportunity.timing()).2, None);
        assert_eq!(clock.next_variable_opportunity_id(), Some(opportunity.id()));
    }

    #[test]
    fn overlap_late_render_remains_continuously_eligible_without_grid_rounding() {
        let (mut clock, predecessor) = clock_and_predecessor();
        let intent = prepare(predecessor, eligible()).unwrap();
        let actual = MonotonicTimestampNs::new(ANCHOR_NS + 8_000_000);
        settle(&mut clock, actual.get());
        let rendered = MonotonicTimestampNs::new(ANCHOR_NS + 16_300_000);
        let now = MonotonicTimestampNs::new(ANCHOR_NS + 16_500_000);
        let opportunity = intent
            .bind_after_pageflip(predecessor, actual, rendered, now, &clock)
            .unwrap();
        assert_eq!(vrr_fields(opportunity.timing()).1, now);
    }

    #[test]
    fn overlap_rejects_foreign_completion_and_overtaken_clock() {
        let (mut clock, predecessor) = clock_and_predecessor();
        let intent = prepare(predecessor, eligible()).unwrap();
        let actual = MonotonicTimestampNs::new(ANCHOR_NS + 7_000_000);
        let rendered = MonotonicTimestampNs::new(ANCHOR_NS + 4_000_000);
        settle(&mut clock, actual.get());
        for completed in [
            VrrOverlapPredecessor {
                output: OutputId::from_raw(2).unwrap(),
                ..predecessor
            },
            VrrOverlapPredecessor {
                output_generation: 4,
                ..predecessor
            },
            VrrOverlapPredecessor {
                transaction: NonZeroU64::new(43).unwrap(),
                ..predecessor
            },
            VrrOverlapPredecessor {
                token: PageFlipToken::new(24).unwrap(),
                ..predecessor
            },
            VrrOverlapPredecessor {
                opportunity: PresentationOpportunityId::new(
                    predecessor.opportunity.clock_generation() + 1,
                    predecessor.opportunity.sequence(),
                ),
                ..predecessor
            },
        ] {
            assert_eq!(
                intent.bind_after_pageflip(completed, actual, rendered, actual, &clock),
                Err(VrrOverlapRejection::PredecessorMismatch)
            );
        }
        settle(&mut clock, actual.get() + REFRESH_165_HZ_NS);
        assert_eq!(
            intent.bind_after_pageflip(
                predecessor,
                actual,
                rendered,
                MonotonicTimestampNs::new(actual.get() + REFRESH_165_HZ_NS),
                &clock
            ),
            Err(VrrOverlapRejection::ClockOrSequenceMismatch)
        );
    }

    #[test]
    fn overlap_rejects_non_monotonic_render_or_bind_time() {
        let (mut clock, predecessor) = clock_and_predecessor();
        let intent = prepare(predecessor, eligible()).unwrap();
        let actual = MonotonicTimestampNs::new(ANCHOR_NS + 7_000_000);
        settle(&mut clock, actual.get());
        for (rendered, now) in [
            (ANCHOR_NS, actual.get()),
            (actual.get() + 1, actual.get()),
            (ANCHOR_NS + 4_000_000, actual.get() - 1),
        ] {
            assert_eq!(
                intent.bind_after_pageflip(
                    predecessor,
                    actual,
                    MonotonicTimestampNs::new(rendered),
                    MonotonicTimestampNs::new(now),
                    &clock
                ),
                Err(VrrOverlapRejection::InvalidTiming)
            );
        }
    }
}

mod overlap_cost {
    use oblivion_one::native::vrr_window::{
        VrrOverlapCostInput, VrrOverlapCostRejection, qualify_overlap_cost,
    };
    const A: u64 = 1_000_000_000;
    const P: u64 = 6_060_606;

    fn input(elapsed: u64, cost: u64) -> VrrOverlapCostInput {
        VrrOverlapCostInput {
            now_ns: A + elapsed,
            anchor_ns: A,
            shortest_interval_ns: P,
            observed_upper_interval_ns: P + 50_000,
            preferred_present_ns: A + P,
            render_p90_ns: cost,
        }
    }

    #[test]
    fn cheap_render_does_not_create_a_ready_queue() {
        assert_eq!(
            qualify_overlap_cost(input(P - 100_000, 100_000)),
            Err(VrrOverlapCostRejection::PreparationTooCheap)
        );
    }

    #[test]
    fn rejects_the_measured_five_ms_early_render_pattern() {
        assert_eq!(
            qualify_overlap_cost(input(600_000, 600_000)),
            Err(VrrOverlapCostRejection::TooEarly)
        );
    }

    #[test]
    fn material_preparation_near_completion_can_overlap() {
        let decision = qualify_overlap_cost(input(P - 400_000, 700_000)).unwrap();
        assert_eq!(decision.remaining_ns, 700_000);
        assert_eq!(decision.max_lead_ns, 950_000);
    }

    #[test]
    fn very_expensive_render_does_not_expand_speculation_beyond_one_third_period() {
        assert_eq!(
            qualify_overlap_cost(input(P - 3_000_000, 8_000_000)),
            Err(VrrOverlapCostRejection::TooEarly)
        );
        let decision = qualify_overlap_cost(input(P - 500_000, 8_000_000)).unwrap();
        assert_eq!(decision.max_lead_ns, P / 3);
    }

    #[test]
    fn stale_physical_bound_and_unstable_cadence_fail_closed() {
        assert_eq!(
            qualify_overlap_cost(input(P, 700_000)),
            Err(VrrOverlapCostRejection::PredecessorAlreadyEligible)
        );
        let mut x = input(P - 400_000, 700_000);
        x.observed_upper_interval_ns = 2 * P;
        assert_eq!(
            qualify_overlap_cost(x),
            Err(VrrOverlapCostRejection::InvalidEvidence)
        );
        x = input(P - 400_000, 700_000);
        x.preferred_present_ns = A + 2 * P;
        assert_eq!(
            qualify_overlap_cost(x),
            Err(VrrOverlapCostRejection::InvalidEvidence)
        );
        x = input(P - 400_000, 700_000);
        x.now_ns = A - 1;
        assert_eq!(
            qualify_overlap_cost(x),
            Err(VrrOverlapCostRejection::InvalidEvidence)
        );
    }
}
