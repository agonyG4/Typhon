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

#[test]
fn texture_producer_index_matches_linear_reference_for_sparse_and_malformed_graphs() {
    fn reference(graph: &CompiledFrameGraph) -> Vec<TextureProducer> {
        graph
            .textures
            .iter()
            .map(|texture| {
                if matches!(
                    texture.source,
                    GraphTextureSource::Output
                        | GraphTextureSource::PrecomputedBackdrop
                        | GraphTextureSource::Static(_)
                ) {
                    return TextureProducer {
                        pass_index: None,
                        valid: true,
                    };
                }
                let matches: Vec<_> = graph
                    .passes
                    .iter()
                    .enumerate()
                    .filter_map(|(index, pass)| (pass.output == Some(texture.id)).then_some(index))
                    .collect();
                TextureProducer {
                    pass_index: matches.last().copied(),
                    valid: matches.len() == 1,
                }
            })
            .collect()
    }
    assert_eq!(
        texture_producers(&demand_test_graph(Vec::new())),
        Vec::new()
    );
    let small = causal_blur_graph(&[EffectRect::new(100, 80, 320, 180).unwrap()]);
    assert_eq!(texture_producers(&small), reference(&small));
    let regions: Vec<_> = (0..6)
        .map(|index| EffectRect::new(100 + index * 60, 80 + index * 40, 320, 180).unwrap())
        .collect();
    let mut graph = causal_blur_graph(&regions);
    assert!(graph.passes.len() > 16 && graph.textures.len() > 16);
    assert_eq!(texture_producers(&graph), reference(&graph));

    let index = graph
        .textures
        .iter()
        .position(|texture| {
            texture.source == GraphTextureSource::Intermediate
                && graph
                    .passes
                    .iter()
                    .any(|pass| pass.output == Some(texture.id))
        })
        .unwrap();
    let old_id = graph.textures[index].id;
    let sparse_id = GraphTextureId::new(u16::MAX).unwrap();
    graph.textures[index].id = sparse_id;
    let producer_index = graph
        .passes
        .iter()
        .position(|pass| pass.output == Some(old_id))
        .unwrap();
    graph.passes[producer_index].output = Some(sparse_id);
    assert_eq!(texture_producers(&graph), reference(&graph));

    let mut duplicate_pass = graph.passes[producer_index].clone();
    duplicate_pass.id = GraphPassId::new(u16::MAX).unwrap();
    graph.passes.push(duplicate_pass);
    graph.textures.push(graph.textures[index].clone());
    assert_eq!(texture_producers(&graph), reference(&graph));
    assert!(!texture_producers(&graph)[index].valid);

    for source in [
        GraphTextureSource::Output,
        GraphTextureSource::PrecomputedBackdrop,
        GraphTextureSource::Static(StaticTextureId::new(9).unwrap()),
    ] {
        graph.textures[index].source = source;
        assert_eq!(texture_producers(&graph), reference(&graph));
        assert_eq!(
            texture_producers(&graph)[index],
            TextureProducer {
                pass_index: None,
                valid: true
            }
        );
    }

    graph.textures[index].source = GraphTextureSource::Intermediate;
    for pass in &mut graph.passes {
        if pass.output == Some(sparse_id) {
            pass.output = None;
        }
    }
    assert_eq!(texture_producers(&graph), reference(&graph));
    assert_eq!(texture_producers(&graph)[index], TextureProducer::default());
}

#[test]
fn metadata_id_index_preserves_first_unique_and_missing_positions() {
    for count in [0, 1, 4, 16, 17, 32, 128] {
        let mut ids: Vec<_> = (0..count).map(|index| u64::MAX - index * 31).collect();
        for malformed in [false, true] {
            if malformed && ids.len() > 2 {
                ids[1] = ids[0];
                let last = ids.len() - 1;
                ids[last] = ids[0];
            }
            let index = GraphIdIndex::new(ids.iter().copied());
            let mut any_duplicate = false;
            for id in ids.iter().copied().chain([0, 1, u64::MAX - 17]) {
                let positions: Vec<_> = ids
                    .iter()
                    .enumerate()
                    .filter_map(|(position, candidate)| (*candidate == id).then_some(position))
                    .collect();
                any_duplicate |= positions.len() > 1;
                assert_eq!(index.first(id), positions.first().copied());
                assert_eq!(
                    index.unique(id),
                    if positions.len() == 1 {
                        Some(positions[0])
                    } else {
                        None
                    }
                );
            }
            assert_eq!(index.has_duplicates(), any_duplicate);
        }
    }
}

#[test]
fn indexed_preflight_keeps_first_failure_for_large_sparse_instance_ids() {
    let mut graph = demand_test_graph(
        (0..20)
            .map(|index| {
                demand_test_instance(
                    u64::MAX - index,
                    EffectRegion::empty(),
                    EffectRegion::empty(),
                    Vec::new(),
                )
            })
            .collect(),
    );
    assert!(graph_execution_metadata_issue(&graph).is_none());
    let duplicate = graph.instances[19].id;
    graph.instances[0].dependencies.push(duplicate);
    graph.instances[18].id = duplicate;
    assert_metadata_issue(
        &graph,
        "dependency_missing_or_not_unique",
        Some(u64::MAX),
        Some(duplicate.get()),
        None,
        None,
    );
    graph.instances[0].dependencies.clear();
    assert_metadata_issue(
        &graph,
        "instance_id_not_unique",
        Some(duplicate.get()),
        None,
        None,
        None,
    );
}
