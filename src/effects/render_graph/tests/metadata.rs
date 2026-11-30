use super::*;

#[test]
fn graph_execution_metadata_reports_first_duplicate_instance_id() {
    let duplicate = EffectInstanceId::new(1).unwrap();
    let graph = demand_test_graph(vec![
        demand_test_instance(1, EffectRegion::empty(), EffectRegion::empty(), Vec::new()),
        demand_test_instance(1, EffectRegion::empty(), EffectRegion::empty(), Vec::new()),
    ]);

    assert_metadata_issue(
        &graph,
        "instance_id_not_unique",
        Some(duplicate.get()),
        None,
        None,
        None,
    );
}

#[test]
fn graph_execution_metadata_accepts_complete_fixture() {
    let graph = demand_test_graph(vec![demand_test_instance(
        1,
        EffectRegion::empty(),
        EffectRegion::empty(),
        Vec::new(),
    )]);

    let issue = graph_execution_metadata_issue(&graph);

    assert_eq!(issue, None);
    assert_eq!(
        graph_execution_metadata_is_complete(&graph),
        issue.is_none()
    );
}

#[test]
fn graph_execution_metadata_reports_missing_or_non_unique_dependency() {
    let missing = demand_test_graph(vec![demand_test_instance(
        1,
        EffectRegion::empty(),
        EffectRegion::empty(),
        vec![EffectInstanceId::new(9).unwrap()],
    )]);
    assert_metadata_issue(
        &missing,
        "dependency_missing_or_not_unique",
        Some(1),
        Some(9),
        None,
        None,
    );

    let ambiguous = demand_test_graph(vec![
        demand_test_instance(
            1,
            EffectRegion::empty(),
            EffectRegion::empty(),
            vec![EffectInstanceId::new(7).unwrap()],
        ),
        demand_test_instance(7, EffectRegion::empty(), EffectRegion::empty(), Vec::new()),
        demand_test_instance(7, EffectRegion::empty(), EffectRegion::empty(), Vec::new()),
    ]);
    assert_metadata_issue(
        &ambiguous,
        "dependency_missing_or_not_unique",
        Some(1),
        Some(7),
        None,
        None,
    );
}

#[test]
fn graph_execution_metadata_reports_dependency_that_is_not_earlier() {
    let graph = demand_test_graph(vec![
        demand_test_instance(
            1,
            EffectRegion::empty(),
            EffectRegion::empty(),
            vec![EffectInstanceId::new(2).unwrap()],
        ),
        demand_test_instance(2, EffectRegion::empty(), EffectRegion::empty(), Vec::new()),
    ]);
    assert_metadata_issue(
        &graph,
        "dependency_not_earlier",
        Some(1),
        Some(2),
        None,
        None,
    );
}

#[test]
fn graph_execution_metadata_reports_missing_pass_instance() {
    let mut graph = demand_test_graph(vec![demand_test_instance(
        1,
        EffectRegion::empty(),
        EffectRegion::empty(),
        Vec::new(),
    )]);
    graph.passes.push(metadata_test_pass(
        EffectInstanceId::new(9).unwrap(),
        Vec::new(),
        None,
    ));
    assert_metadata_issue(
        &graph,
        "pass_instance_missing_or_not_unique",
        Some(9),
        None,
        Some(1),
        None,
    );
}

#[test]
fn graph_execution_metadata_rejects_non_unique_pass_instance_during_preflight() {
    let repeated = EffectInstanceId::new(7).unwrap();
    let mut graph = demand_test_graph(vec![
        demand_test_instance(7, EffectRegion::empty(), EffectRegion::empty(), Vec::new()),
        demand_test_instance(7, EffectRegion::empty(), EffectRegion::empty(), Vec::new()),
    ]);
    graph
        .passes
        .push(metadata_test_pass(repeated, Vec::new(), None));

    let issue = graph_execution_metadata_issue(&graph).expect("duplicate id is invalid");

    assert_eq!(issue.kind.as_str(), "instance_id_not_unique");
    assert_eq!(issue.instance_id, Some(repeated));
    assert!(!graph_execution_metadata_is_complete(&graph));
}

#[test]
fn graph_execution_metadata_reports_missing_pass_texture() {
    let mut graph = demand_test_graph(vec![demand_test_instance(
        1,
        EffectRegion::empty(),
        EffectRegion::empty(),
        Vec::new(),
    )]);
    graph.passes.push(metadata_test_pass(
        EffectInstanceId::new(1).unwrap(),
        vec![GraphTextureId::new(7).unwrap()],
        None,
    ));
    assert_metadata_issue(&graph, "pass_texture_missing", None, None, Some(1), Some(7));

    graph.passes[0].inputs.clear();
    graph.passes[0].output = Some(GraphTextureId::new(8).unwrap());
    assert_metadata_issue(&graph, "pass_texture_missing", None, None, Some(1), Some(8));
}

#[test]
fn effect_demand_diagnostics_classify_explicit_caller_full() {
    let graph = demand_test_graph(Vec::new());
    let repair = EffectRegion::from_rect(EffectRect::new(1, 1, 1, 1).unwrap());

    let (demand, diagnostics) =
        plan_effect_execution_demand_with_diagnostics(&graph, &repair, true, false);

    assert!(demand.is_conservative_full());
    assert_eq!(diagnostics.cause.as_str(), "caller_conservative_full");
    assert_eq!(diagnostics.metadata_issue, None);
}

#[test]
fn effect_demand_conservative_cause_names_are_stable() {
    assert_eq!(EffectDemandConservativeCause::None.as_str(), "none");
    assert_eq!(
        EffectDemandConservativeCause::CallerConservativeFull.as_str(),
        "caller_conservative_full"
    );
    assert_eq!(
        EffectDemandConservativeCause::RepairRegionUnrepresentable.as_str(),
        "repair_region_unrepresentable"
    );
    assert_eq!(
        EffectDemandConservativeCause::GraphMetadataIncomplete.as_str(),
        "graph_metadata_incomplete"
    );
    assert_eq!(
        EffectDemandConservativeCause::DependencyLookupFailed.as_str(),
        "dependency_lookup_failed"
    );
}

#[test]
fn effect_demand_diagnostics_classify_unrepresentable_repair_region() {
    let graph = demand_test_graph(Vec::new());
    let mut repair = EffectRegion::empty();
    for y in 0..=MAX_EFFECT_REGION_RECTS {
        repair.push(EffectRect {
            x: 100,
            y: y as i32,
            width: u32::MAX,
            height: 1,
        });
    }
    assert!(!repair.is_empty());
    assert!(repair.bounding_rect().is_none());

    let (demand, diagnostics) =
        plan_effect_execution_demand_with_diagnostics(&graph, &repair, false, false);

    assert!(demand.is_conservative_full());
    assert_eq!(diagnostics.cause.as_str(), "repair_region_unrepresentable");
    assert_eq!(diagnostics.metadata_issue, None);
}

#[test]
fn effect_demand_diagnostics_classify_metadata_preflight_before_dependency_lookup() {
    let graph = demand_test_graph(vec![demand_test_instance(
        1,
        EffectRegion::from_rect(EffectRect::new(0, 0, 5, 5).unwrap()),
        EffectRegion::from_rect(EffectRect::new(0, 0, 5, 5).unwrap()),
        vec![EffectInstanceId::new(99).unwrap()],
    )]);
    let repair = EffectRegion::from_rect(EffectRect::new(0, 0, 5, 5).unwrap());

    let (demand, diagnostics) =
        plan_effect_execution_demand_with_diagnostics(&graph, &repair, false, false);

    assert!(demand.is_conservative_full());
    assert_eq!(diagnostics.cause.as_str(), "graph_metadata_incomplete");
    let issue = diagnostics
        .metadata_issue
        .expect("preflight issue is captured");
    assert_eq!(issue.kind.as_str(), "dependency_missing_or_not_unique");
    assert_eq!(issue.instance_id.map(EffectInstanceId::get), Some(1));
    assert_eq!(issue.dependency_id.map(EffectInstanceId::get), Some(99));
    // Every dependency is checked by the same preflight before reverse traversal,
    // so the defensive lookup fallback cannot be reached for an immutable graph.
}
