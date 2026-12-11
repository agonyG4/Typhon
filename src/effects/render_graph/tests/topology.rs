use super::*;
use crate::effects::render_graph::{
    demand::plan_effect_execution_demand_with_topology,
    topology::{PreparedGraphTopology, TopologyMemo},
};
use std::rc::Rc;

fn fixture() -> CompiledFrameGraph {
    causal_blur_graph(&[
        EffectRect::new(100, 80, 320, 180).unwrap(),
        EffectRect::new(120, 100, 320, 180).unwrap(),
        EffectRect::new(140, 120, 320, 180).unwrap(),
    ])
}

fn assert_cached_matches_fresh(graph: &CompiledFrameGraph, repair: &EffectRegion) {
    for policy in [
        EffectDemandPlannerPolicy::Legacy,
        EffectDemandPlannerPolicy::Regional,
    ] {
        for (conservative, full_kawase) in [(false, false), (false, true), (true, false)] {
            let (cached, cached_diagnostics) =
                plan_effect_execution_demand_with_policy_and_diagnostics(
                    graph,
                    repair,
                    conservative,
                    full_kawase,
                    policy,
                );
            let topology = PreparedGraphTopology::new(graph);
            let mut fresh_diagnostics = EffectExecutionDemandDiagnostics::default();
            let fresh = plan_effect_execution_demand_with_topology(
                graph,
                &topology,
                repair,
                conservative,
                full_kawase,
                policy,
                Some(&mut fresh_diagnostics),
            );
            assert_eq!(cached, fresh);
            assert_eq!(cached_diagnostics, fresh_diagnostics);
        }
    }
}

#[test]
fn topology_reuses_metadata_across_compilation_damage_misses() {
    let (scene, registry) = synthesized_builtin_blur_scene(3);
    let bounds = EffectRect::new(0, 0, 640, 480).unwrap();
    let options = FrameExecutionCompileOptions::default();
    let compile = |damage: &EffectRegion| {
        compile_shared_frame_execution_variants_with_options(
            &scene, damage, bounds, &registry, options,
        )
        .unwrap()
    };
    let damage_a = EffectRegion::from_rect(EffectRect::new(30, 40, 3, 4).unwrap());
    let damage_b = EffectRegion::from_rect(EffectRect::new(35, 45, 6, 7).unwrap());
    let a = compile(&damage_a);
    let b = compile(&damage_b);
    assert!(!Arc::ptr_eq(&a.exact, &b.exact));
    let (FrameExecutionPlan::EffectGraph(a), FrameExecutionPlan::EffectGraph(b)) =
        (a.exact.as_ref(), b.exact.as_ref())
    else {
        panic!("expected effect graphs");
    };
    let mut memo = TopologyMemo::default();
    let topology_a = memo.get(a);
    let topology_b = memo.get(b);
    assert!(Rc::ptr_eq(&topology_a, &topology_b));
    assert_cached_matches_fresh(a, &damage_a);
    assert_cached_matches_fresh(b, &damage_b);
}

#[test]
fn topology_reuses_only_structure_and_never_caches_frame_demand() {
    let mut graph = fixture();
    let mut memo = TopologyMemo::default();
    let a = memo.get(&graph);
    let repair_a = EffectRegion::from_rect(EffectRect::new(125, 105, 5, 5).unwrap());
    assert_cached_matches_fresh(&graph, &repair_a);
    let before = plan_effect_execution_demand_with_policy(
        &graph,
        &repair_a,
        false,
        false,
        EffectDemandPlannerPolicy::Regional,
    );
    // Remove all influence and compiled damage. The cached structural proof
    // remains valid, but the demanded pixels must change.
    for instance in &mut graph.instances {
        instance.output_influence_region = EffectRegion::empty();
        instance.capture_region = EffectRegion::empty();
    }
    for pass in &mut graph.passes {
        pass.damage = EffectRegion::empty();
    }
    graph.final_damage = EffectRegion::empty();
    let b = memo.get(&graph);
    assert!(Rc::ptr_eq(&a, &b));
    assert_cached_matches_fresh(&graph, &repair_a);
    let after = plan_effect_execution_demand_with_policy(
        &graph,
        &repair_a,
        false,
        false,
        EffectDemandPlannerPolicy::Regional,
    );
    assert!(!before.instances.is_empty());
    assert!(after.instances.is_empty());
}

#[test]
fn topology_does_not_cache_region_domain_failures() {
    let mut graph = fixture();
    let repair = EffectRegion::from_rect(EffectRect::new(125, 105, 5, 5).unwrap());
    let mut memo = TopologyMemo::default();
    let a = memo.get(&graph);
    let (_, initial) = plan_effect_execution_demand_with_policy_and_diagnostics(
        &graph,
        &repair,
        false,
        false,
        EffectDemandPlannerPolicy::Regional,
    );
    assert!(!initial.regional_fallback);
    let final_output = graph
        .passes
        .iter()
        .find(|pass| pass.kind == RenderPassKind::Composite)
        .unwrap()
        .output
        .unwrap();
    graph
        .textures
        .iter_mut()
        .find(|texture| texture.id == final_output)
        .unwrap()
        .domain = EffectRect::new(0, 0, 1, 1).unwrap();
    assert!(Rc::ptr_eq(&a, &memo.get(&graph)));
    let (_, invalid) = plan_effect_execution_demand_with_policy_and_diagnostics(
        &graph,
        &repair,
        false,
        false,
        EffectDemandPlannerPolicy::Regional,
    );
    assert_eq!(
        invalid.regional_fallback_reason,
        EffectDemandRegionalFallbackReason::RegionOutsideDomain
    );
    assert_cached_matches_fresh(&graph, &repair);
    let graph = fixture();
    let (_, restored) = plan_effect_execution_demand_with_policy_and_diagnostics(
        &graph,
        &repair,
        false,
        false,
        EffectDemandPlannerPolicy::Regional,
    );
    assert!(!restored.regional_fallback);
}

#[test]
fn topology_invalidates_every_structural_field_and_order() {
    type Mutation = fn(&mut CompiledFrameGraph);
    let mutations: &[Mutation] = &[
        |g| g.instances[0].id = EffectInstanceId::new(u64::MAX).unwrap(),
        |g| g.instances.swap(0, 1),
        |g| {
            let id = g.instances[1].id;
            g.instances[0].dependencies.push(id);
        },
        |g| {
            let i = g
                .instances
                .iter_mut()
                .find(|i| !i.dependencies.is_empty())
                .unwrap();
            i.dependencies[0] = EffectInstanceId::new(u64::MAX).unwrap();
        },
        |g| g.passes[0].id = GraphPassId::new(u16::MAX).unwrap(),
        |g| g.passes[0].kind = RenderPassKind::SurfaceCapture,
        |g| g.passes[0].instance = EffectInstanceId::new(u64::MAX).unwrap(),
        |g| g.passes[0].output = None,
        |g| {
            g.passes[0]
                .inputs
                .push(GraphTextureId::new(u16::MAX).unwrap())
        },
        |g| {
            let p = g.passes.iter_mut().find(|p| !p.inputs.is_empty()).unwrap();
            p.inputs[0] = GraphTextureId::new(u16::MAX).unwrap();
        },
        |g| {
            g.passes[0]
                .checkpoint_dependencies
                .push(GraphPassId::new(u16::MAX).unwrap())
        },
        |g| {
            let p = g
                .passes
                .iter_mut()
                .find(|p| !p.checkpoint_dependencies.is_empty())
                .unwrap();
            p.checkpoint_dependencies[0] = GraphPassId::new(u16::MAX).unwrap();
        },
        |g| g.passes.swap(0, 1),
        |g| g.textures[0].id = GraphTextureId::new(u16::MAX).unwrap(),
        |g| g.textures[0].source = GraphTextureSource::PrecomputedBackdrop,
        |g| g.textures.swap(0, 1),
    ];
    let graph = fixture();
    let repair = EffectRegion::from_rect(EffectRect::new(125, 105, 5, 5).unwrap());
    let mut memo = TopologyMemo::default();
    let original = memo.get(&graph);
    assert_cached_matches_fresh(&graph, &repair);
    for mutate in mutations {
        let mut changed = graph.clone();
        mutate(&mut changed);
        assert!(!Rc::ptr_eq(&original, &memo.get(&changed)));
        assert_cached_matches_fresh(&changed, &repair);
        assert!(Rc::ptr_eq(&original, &memo.get(&graph)));
    }
}

#[test]
fn topology_memo_is_bounded_lru_and_bypasses_oversized_keys() {
    let graph = fixture();
    let mut memo = TopologyMemo::default();
    let variants: Vec<_> = (0..4)
        .map(|offset| {
            let mut graph = graph.clone();
            graph.passes[0].id = GraphPassId::new(60_000 + offset).unwrap();
            graph
        })
        .collect();
    let a = memo.get(&variants[0]);
    let b = memo.get(&variants[1]);
    let c = memo.get(&variants[2]);
    assert!(Rc::ptr_eq(&a, &memo.get(&variants[0])));
    let _d = memo.get(&variants[3]);
    assert!(Rc::ptr_eq(&a, &memo.get(&variants[0])));
    assert!(Rc::ptr_eq(&c, &memo.get(&variants[2])));
    assert!(!Rc::ptr_eq(&b, &memo.get(&variants[1])));
    let mut oversized = graph;
    oversized.passes[0].inputs = vec![GraphTextureId::new(1).unwrap(); 65_537];
    let first = memo.get(&oversized);
    let second = memo.get(&oversized);
    assert!(!Rc::ptr_eq(&first, &second));
}

#[test]
#[ignore = "manual CPU topology microbenchmark"]
fn benchmark_prepared_topology_reuse() {
    use std::{hint::black_box, time::Instant};
    for windows in [1, 3, 8, 15, 32] {
        let regions: Vec<_> = (0..windows)
            .map(|index| {
                EffectRect::new(100 + (index % 6) * 60, 80 + (index / 6) * 50, 320, 180).unwrap()
            })
            .collect();
        let graph = causal_blur_graph(&regions);
        let mut memo = TopologyMemo::default();
        let warm = memo.get(&graph);
        assert!(warm.regional_topology(&graph).is_ok());
        let loops = 2000;
        let mut cold_ns = Vec::new();
        let mut hot_ns = Vec::new();
        for round in 0..5 {
            let mut run = |cold: bool| {
                let start = Instant::now();
                for _ in 0..loops {
                    if cold {
                        let topology = PreparedGraphTopology::new(black_box(&graph));
                        black_box(topology.regional_topology(&graph).unwrap());
                    } else {
                        let topology = memo.get(black_box(&graph));
                        black_box(topology.regional_topology(&graph).unwrap());
                    }
                }
                start.elapsed().as_nanos() as f64 / loops as f64
            };
            if round % 2 == 0 {
                cold_ns.push(run(true));
                hot_ns.push(run(false));
            } else {
                hot_ns.push(run(false));
                cold_ns.push(run(true));
            }
        }
        cold_ns.sort_by(f64::total_cmp);
        hot_ns.sort_by(f64::total_cmp);
        println!(
            "{windows:2} windows / {:3} passes: cold {:.0} ns, hot {:.0} ns, {:.2}x",
            graph.passes.len(),
            cold_ns[2],
            hot_ns[2],
            cold_ns[2] / hot_ns[2]
        );
    }
}
