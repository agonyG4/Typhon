use super::*;
use oblivion_one::effects::{EffectInstanceId, RenderPassKind};

fn replay_config() -> effects::EffectDebugConfig {
    effects::EffectDebugConfig::new_with_checkpoint_capture_path(
        effects::EffectDebugCaptureMode::Replay,
        effects::EffectDebugKawaseMode::Partial,
        effects::CheckpointCapturePath::FramebufferShaderCopy,
    )
}

fn root_capture(
    graph: &oblivion_one::effects::CompiledFrameGraph,
) -> &oblivion_one::effects::CompiledRenderPass {
    graph
        .passes
        .iter()
        .find(|pass| {
            pass.kind == RenderPassKind::SceneCapture
                && pass.instance == EffectInstanceId::new(31).unwrap()
                && pass.checkpoint_dependencies.is_empty()
        })
        .expect("A is the dependency-free root SceneCapture")
}

fn checkpoint_capture_for_instance(
    graph: &oblivion_one::effects::CompiledFrameGraph,
    instance_id: u64,
) -> &oblivion_one::effects::CompiledRenderPass {
    let instance = EffectInstanceId::new(instance_id).expect("checkpoint instance id");
    graph
        .passes
        .iter()
        .find(|pass| pass.kind == RenderPassKind::SceneCapture && pass.instance == instance)
        .expect("checkpoint SceneCapture exists for instance")
}

fn checkpoint_dependency_pass<'a>(
    graph: &'a oblivion_one::effects::CompiledFrameGraph,
    capture: &oblivion_one::effects::CompiledRenderPass,
) -> &'a oblivion_one::effects::CompiledRenderPass {
    let dependency = capture
        .checkpoint_dependencies
        .first()
        .expect("dependent checkpoint has a producer pass");
    graph
        .passes
        .iter()
        .find(|pass| pass.id == *dependency)
        .expect("checkpoint dependency pass exists")
}

fn root_key(graph: &oblivion_one::effects::CompiledFrameGraph) -> impl std::fmt::Debug + PartialEq {
    effects::checkpoint_capture_cache_key(graph, root_capture(graph))
        .expect("root Replay capture has a semantic cache key")
}

fn root_domain_pixels(graph: &oblivion_one::effects::CompiledFrameGraph) -> u64 {
    let output = root_capture(graph).output.unwrap();
    let texture = graph
        .textures
        .iter()
        .find(|texture| texture.id == output)
        .unwrap();
    u64::from(texture.width).saturating_mul(u64::from(texture.height))
}

fn root_capture_domain(graph: &oblivion_one::effects::CompiledFrameGraph) -> EffectRect {
    let output = root_capture(graph).output.unwrap();
    graph
        .textures
        .iter()
        .find(|texture| texture.id == output)
        .expect("root capture texture plan exists")
        .domain
}

fn checkpoint_capture_domain(
    graph: &oblivion_one::effects::CompiledFrameGraph,
    instance_id: u64,
) -> EffectRect {
    let output = checkpoint_capture_for_instance(graph, instance_id)
        .output
        .expect("checkpoint capture output exists");
    graph
        .textures
        .iter()
        .find(|texture| texture.id == output)
        .expect("checkpoint capture texture plan exists")
        .domain
}

fn capture_domain_is_within_output(domain: EffectRect, output: EffectRect) -> bool {
    let domain_left = i64::from(domain.x);
    let domain_top = i64::from(domain.y);
    let domain_right = domain_left + i64::from(domain.width);
    let domain_bottom = domain_top + i64::from(domain.height);
    let output_left = i64::from(output.x);
    let output_top = i64::from(output.y);
    let output_right = output_left + i64::from(output.width);
    let output_bottom = output_top + i64::from(output.height);
    domain.width > 0
        && domain.height > 0
        && domain_left >= output_left
        && domain_top >= output_top
        && domain_right <= output_right
        && domain_bottom <= output_bottom
}

fn root_capture_snapshot(
    harness: &mut GlesEffectTestHarness,
    graph: &oblivion_one::effects::CompiledFrameGraph,
) -> (u64, Vec<u8>) {
    let pass = root_capture(graph);
    let key = effects::checkpoint_capture_cache_key(graph, pass).unwrap();
    let plan = graph
        .textures
        .iter()
        .find(|texture| Some(texture.id) == pass.output)
        .unwrap();
    let texture = harness
        .renderer
        .effect_runtime
        .effect_resources
        .checkpoint_capture_texture(&key)
        .expect("dependency-free Replay cache entry exists");
    let pixels = read_effect_texture_pixels(harness, &texture, plan.width, plan.height);
    (texture.id, pixels)
}

fn checkpoint_capture_snapshot(
    harness: &mut GlesEffectTestHarness,
    graph: &oblivion_one::effects::CompiledFrameGraph,
    instance_id: u64,
) -> Vec<u8> {
    let pass = checkpoint_capture_for_instance(graph, instance_id);
    let key = effects::checkpoint_capture_cache_key(graph, pass)
        .expect("checkpoint capture has a semantic cache key");
    let plan = graph
        .textures
        .iter()
        .find(|texture| Some(texture.id) == pass.output)
        .expect("checkpoint capture texture plan exists");
    let texture = harness
        .renderer
        .effect_runtime
        .effect_resources
        .checkpoint_capture_texture(&key)
        .expect("checkpoint capture cache entry exists");
    read_effect_texture_pixels(harness, &texture, plan.width, plan.height)
}

fn root_cache_needs_full_refresh(
    harness: &GlesEffectTestHarness,
    graph: &oblivion_one::effects::CompiledFrameGraph,
    frame_serial: u64,
) -> bool {
    let key = effects::checkpoint_capture_cache_key(graph, root_capture(graph)).unwrap();
    harness
        .renderer
        .effect_runtime
        .effect_resources
        .checkpoint_capture_needs_full_refresh(&key, frame_serial)
}

fn surface_signature(surface_id: u32, generation: u64) -> EglSceneSurfaceSignature {
    EglSceneSurfaceSignature {
        surface_id,
        commit_sequence: generation,
        buffer_id: u64::from(surface_id) * 100 + generation,
        buffer_width: 160,
        buffer_height: 120,
        buffer_scale: 1,
        buffer_transform: wayland_server::protocol::wl_output::Transform::Normal,
        x: 0,
        y: 0,
        width: 160,
        height: 120,
        render_x: 0,
        render_y: 0,
        clip_x: 0,
        clip_y: 0,
        clip_width: 160,
        clip_height: 120,
        opaque_region_hash: 0,
        geometry_extension_hash: 0,
        generation,
    }
}

fn signatures(
    scene: NativeThreeCheckpointSceneSpec,
    changed_surface: Option<u32>,
) -> Vec<EglSceneSurfaceSignature> {
    [
        scene.background_surface,
        scene.a_surface,
        scene.c_surface,
        scene.b_surface,
    ]
    .into_iter()
    .map(|surface_id| {
        surface_signature(
            surface_id,
            if changed_surface == Some(surface_id) {
                2
            } else {
                1
            },
        )
    })
    .collect()
}

fn set_current_snapshot(
    renderer: &mut GlesSceneRenderer,
    surface_signatures: &[EglSceneSurfaceSignature],
) {
    renderer
        .scene_state
        .current_checkpoint_scene_causal_snapshot = Some(EglCheckpointSceneCausalSnapshot::new(
        renderer.scene_state.current_size,
        &renderer.scene_state.commands,
        &renderer.scene_state.vertices,
        surface_signatures,
        &renderer.scene_state.presentation_opacities,
        &renderer.scene_state.presentation_visual_group_owners,
    ));
}

fn render_root_frame(
    harness: &mut GlesEffectTestHarness,
    fixture: NativeThreeCheckpointFixture,
    graph: &oblivion_one::effects::CompiledFrameGraph,
    surface_signatures: &[EglSceneSurfaceSignature],
    region: &EffectRegion,
    full: bool,
) -> RendererResult<effects::EffectExecutionStats> {
    set_current_snapshot(&mut harness.renderer, surface_signatures);
    harness
        .renderer
        .effect_runtime
        .effect_resources
        .begin_checkpoint_frame();
    let config = replay_config();
    let demand = oblivion_one::effects::plan_effect_execution_demand_with_kawase_mode(
        graph, region, full, false,
    );
    let selection = effects::select_effect_execution(graph, &demand);
    effects::execute_effect_graph_with_debug_config(
        &mut harness.renderer,
        graph,
        OutputFramebufferOrigin::TopLeftScanout,
        &diagnostic_repaint_plan_for_repairs_in_size(&[fixture.repair], full, fixture.output_size),
        &demand,
        &selection,
        config,
    )
}

fn compile_two_checkpoint_graph(
    fixture: NativeThreeCheckpointFixture,
    source_damage: &EffectRegion,
) -> oblivion_one::effects::CompiledFrameGraph {
    let (scene, registry) =
        native_stacked_backdrop_scene(fixture.effect_a, fixture.effect_c, 4.0, 2, 1.0);
    let plan = oblivion_one::effects::compile_frame_execution_plan(
        &scene,
        source_damage,
        fixture.output_bounds,
        &registry,
    )
    .expect("two-checkpoint Replay graph compiles from scene geometry");
    let oblivion_one::effects::FrameExecutionPlan::EffectGraph(graph) = plan else {
        panic!("two-checkpoint Replay fixture must compile as an effect graph");
    };
    graph
}

fn new_harness(
    fixture: NativeThreeCheckpointFixture,
    background_color: [u8; 4],
) -> GlesEffectTestHarness {
    let mut harness = GlesEffectTestHarness::new(fixture.output_size.0, fixture.output_size.1);
    harness.install_texture_backed_output();
    install_native_three_checkpoint_diagnostic_scene(&mut harness, fixture.scene);
    update_diagnostic_background_for_surface(
        &harness,
        fixture.scene.background_surface,
        fixture.repair,
        background_color,
    );
    harness
}

fn full_replay_reference(
    fixture: NativeThreeCheckpointFixture,
    background_color: [u8; 4],
    surface_signatures: &[EglSceneSurfaceSignature],
) -> (Vec<u8>, Vec<u8>) {
    full_replay_reference_with_patch(fixture, background_color, None, surface_signatures)
}

fn full_two_checkpoint_replay_reference(
    fixture: NativeThreeCheckpointFixture,
    background_color: [u8; 4],
    surface_signatures: &[EglSceneSurfaceSignature],
) -> (Vec<u8>, Vec<u8>, Vec<u8>) {
    let mut reference = new_harness(fixture, background_color);
    let full_region = EffectRegion::from_rect(fixture.output_bounds);
    let graph = compile_two_checkpoint_graph(fixture, &EffectRegion::empty());
    render_root_frame(
        &mut reference,
        fixture,
        &graph,
        surface_signatures,
        &full_region,
        true,
    )
    .expect("fresh two-checkpoint Replay reference renders");
    let output = read_diagnostic_pixels(&reference);
    let root_capture = checkpoint_capture_snapshot(&mut reference, &graph, 31);
    let dependent_capture = checkpoint_capture_snapshot(&mut reference, &graph, 32);
    (output, root_capture, dependent_capture)
}

fn full_replay_reference_with_patch(
    fixture: NativeThreeCheckpointFixture,
    background_color: [u8; 4],
    patched_background_color: Option<[u8; 4]>,
    surface_signatures: &[EglSceneSurfaceSignature],
) -> (Vec<u8>, Vec<u8>) {
    let mut reference = new_harness(fixture, background_color);
    if let Some(patched_background_color) = patched_background_color {
        update_diagnostic_background_for_surface(
            &reference,
            fixture.scene.background_surface,
            fixture.repair,
            patched_background_color,
        );
    }
    let full_region = EffectRegion::from_rect(fixture.output_bounds);
    let graph = compile_native_three_checkpoint_graph(fixture, &EffectRegion::empty());
    render_root_frame(
        &mut reference,
        fixture,
        &graph,
        surface_signatures,
        &full_region,
        true,
    )
    .expect("full Replay reference renders");
    let output = read_diagnostic_pixels(&reference);
    let (_, capture) = root_capture_snapshot(&mut reference, &graph);
    (output, capture)
}

fn assert_pixel_buffers_match(actual: &[u8], expected: &[u8]) {
    if actual == expected {
        return;
    }
    assert_eq!(actual.len(), expected.len(), "pixel buffer lengths differ");
    let mismatches = actual
        .chunks_exact(4)
        .zip(expected.chunks_exact(4))
        .enumerate()
        .filter(|(_, (actual, expected))| actual != expected)
        .collect::<Vec<_>>();
    let (first_index, (first_actual, first_expected)) = mismatches[0];
    panic!(
        "{} pixels differ; first pixel index {first_index}: actual={first_actual:?}, expected={first_expected:?}",
        mismatches.len()
    );
}

#[test]
fn dependency_free_replay_cache_first_population_replays_full_domain() {
    let fixture = native_three_checkpoint_fixture();
    let surface_signatures = signatures(fixture.scene, None);
    let mut harness = new_harness(fixture, [30, 50, 70, 255]);
    let full_region = EffectRegion::from_rect(fixture.output_bounds);
    let graph = compile_native_three_checkpoint_graph(fixture, &EffectRegion::empty());

    let stats = render_root_frame(
        &mut harness,
        fixture,
        &graph,
        &surface_signatures,
        &full_region,
        true,
    )
    .expect("first full Replay refresh succeeds");

    let frame_serial = harness
        .renderer
        .effect_runtime
        .effect_resources
        .checkpoint_frame_serial();
    assert_eq!(
        stats.replay_capture_execution_pixels,
        root_domain_pixels(&graph)
    );
    assert!(stats.replay_capture_commands > 0);
    assert!(
        !root_cache_needs_full_refresh(&harness, &graph, frame_serial + 1),
        "the complete first Replay population is current"
    );
}

#[test]
fn dependency_free_replay_unchanged_source_zero_copies_and_matches_full_output() {
    let fixture = native_three_checkpoint_fixture();
    let surface_signatures = signatures(fixture.scene, None);
    let mut harness = new_harness(fixture, [30, 50, 70, 255]);
    let full_region = EffectRegion::from_rect(fixture.output_bounds);
    let graph = compile_native_three_checkpoint_graph(fixture, &EffectRegion::empty());

    render_root_frame(
        &mut harness,
        fixture,
        &graph,
        &surface_signatures,
        &full_region,
        true,
    )
    .expect("initial full Replay population succeeds");
    let (texture_id_before, pixels_before) = root_capture_snapshot(&mut harness, &graph);
    let stats = render_root_frame(
        &mut harness,
        fixture,
        &graph,
        &surface_signatures,
        &full_region,
        true,
    )
    .expect("unchanged Replay cache hit succeeds");

    assert_eq!(stats.replay_capture_execution_pixels, 0);
    assert_eq!(stats.replay_capture_commands, 0);
    assert_eq!(stats.replay_capture_draw_calls, 0);
    assert_eq!(stats.replay_capture_scene_scan_pairs, 0);
    assert_eq!(stats.replay_capture_command_region_pairs, 0);
    assert_eq!(stats.replay_capture_planner_commands_visited, 0);
    let (texture_id_after, pixels_after) = root_capture_snapshot(&mut harness, &graph);
    assert_eq!(texture_id_after, texture_id_before);
    assert_eq!(pixels_after, pixels_before);

    let actual_output = read_diagnostic_pixels(&harness);
    drop(harness);
    let (reference_output, reference_capture) =
        full_replay_reference(fixture, [30, 50, 70, 255], &surface_signatures);
    assert_pixel_buffers_match(&actual_output, &reference_output);
    assert_pixel_buffers_match(&pixels_after, &reference_capture);
}

#[test]
fn dependency_free_replay_changed_source_refreshes_entire_capture_domain() {
    let fixture = native_three_checkpoint_fixture();
    let initial_signatures = signatures(fixture.scene, None);
    let changed_signatures = signatures(fixture.scene, Some(fixture.scene.background_surface));
    let mut harness = new_harness(fixture, [30, 50, 70, 255]);
    let full_region = EffectRegion::from_rect(fixture.output_bounds);
    let graph = compile_native_three_checkpoint_graph(fixture, &EffectRegion::empty());
    render_root_frame(
        &mut harness,
        fixture,
        &graph,
        &initial_signatures,
        &full_region,
        true,
    )
    .expect("initial Replay population succeeds");

    update_diagnostic_background_for_surface(
        &harness,
        fixture.scene.background_surface,
        fixture.repair,
        [220, 24, 36, 255],
    );
    let current_damage = diagnostic_region(fixture.repair);
    let changed_graph = compile_native_three_checkpoint_graph(fixture, &current_damage);
    assert_eq!(root_key(&graph), root_key(&changed_graph));
    let stats = render_root_frame(
        &mut harness,
        fixture,
        &changed_graph,
        &changed_signatures,
        &current_damage,
        false,
    )
    .expect("changed source forces a complete Replay refresh");

    assert_eq!(
        stats.replay_capture_execution_pixels,
        root_domain_pixels(&changed_graph)
    );
    let (_, actual_capture) = root_capture_snapshot(&mut harness, &changed_graph);
    drop(harness);
    let (_, reference_capture) = full_replay_reference_with_patch(
        fixture,
        [30, 50, 70, 255],
        Some([220, 24, 36, 255]),
        &changed_signatures,
    );
    assert_pixel_buffers_match(&actual_capture, &reference_capture);
}

#[test]
fn dependency_free_replay_without_causal_baseline_refreshes_entire_domain() {
    let fixture = native_three_checkpoint_fixture();
    let surface_signatures = signatures(fixture.scene, None);
    let mut harness = new_harness(fixture, [30, 50, 70, 255]);
    let full_region = EffectRegion::from_rect(fixture.output_bounds);
    let current_damage = diagnostic_region(fixture.repair);
    let graph = compile_native_three_checkpoint_graph(fixture, &current_damage);
    render_root_frame(
        &mut harness,
        fixture,
        &graph,
        &surface_signatures,
        &full_region,
        true,
    )
    .expect("initial Replay population succeeds");

    harness
        .renderer
        .effect_runtime
        .effect_resources
        .invalidate_checkpoint_causal_state();
    let stats = render_root_frame(
        &mut harness,
        fixture,
        &graph,
        &surface_signatures,
        &current_damage,
        false,
    )
    .expect("missing causal baseline forces a complete Replay refresh");

    assert_eq!(
        stats.replay_capture_execution_pixels,
        root_domain_pixels(&graph)
    );
}

#[test]
fn dependency_free_replay_domain_change_requires_full_new_population() {
    let mut fixture = native_three_checkpoint_fixture();
    fixture.output_size = (320, 240);
    fixture.output_bounds = EffectRect::new(0, 0, 320, 240).unwrap();
    let surface_signatures = signatures(fixture.scene, None);
    let mut harness = new_harness(fixture, [30, 50, 70, 255]);
    let full_region = EffectRegion::from_rect(fixture.output_bounds);
    let first_graph = compile_two_checkpoint_graph(fixture, &EffectRegion::empty());
    let first_domain = root_capture_domain(&first_graph);
    assert!(capture_domain_is_within_output(
        first_domain,
        fixture.output_bounds
    ));
    assert!(first_domain.width < fixture.output_bounds.width);
    let first_dependent_domain = checkpoint_capture_domain(&first_graph, 32);
    assert!(capture_domain_is_within_output(
        first_dependent_domain,
        fixture.output_bounds
    ));
    assert!(
        root_capture(&first_graph)
            .checkpoint_dependencies
            .is_empty()
    );
    let first_dependent_capture = checkpoint_capture_for_instance(&first_graph, 32);
    let first_dependency = checkpoint_dependency_pass(&first_graph, first_dependent_capture);
    assert_eq!(
        first_dependency.instance,
        root_capture(&first_graph).instance
    );
    assert_eq!(first_dependency.kind, RenderPassKind::Composite);
    render_root_frame(
        &mut harness,
        fixture,
        &first_graph,
        &surface_signatures,
        &full_region,
        true,
    )
    .expect("initial Replay population succeeds");

    let mut changed_fixture = fixture;
    changed_fixture.effect_a.target_bounds.x += 1;
    let changed_graph = compile_two_checkpoint_graph(changed_fixture, &EffectRegion::empty());
    let changed_domain = root_capture_domain(&changed_graph);
    assert!(capture_domain_is_within_output(
        changed_domain,
        changed_fixture.output_bounds
    ));
    assert!(changed_domain.width < changed_fixture.output_bounds.width);
    let changed_dependent_domain = checkpoint_capture_domain(&changed_graph, 32);
    assert!(capture_domain_is_within_output(
        changed_dependent_domain,
        changed_fixture.output_bounds
    ));
    assert_ne!(first_domain, changed_domain);
    assert_ne!(root_key(&first_graph), root_key(&changed_graph));
    assert_eq!(first_dependent_domain, changed_dependent_domain);
    let changed_dependent_capture = checkpoint_capture_for_instance(&changed_graph, 32);
    let changed_dependency = checkpoint_dependency_pass(&changed_graph, changed_dependent_capture);
    assert_eq!(
        changed_dependency.instance,
        root_capture(&changed_graph).instance
    );
    assert_eq!(changed_dependency.kind, RenderPassKind::Composite);
    assert_ne!(
        effects::checkpoint_capture_cache_key(&first_graph, first_dependent_capture),
        effects::checkpoint_capture_cache_key(&changed_graph, changed_dependent_capture),
        "the dependent cache identity includes its producer's capture layout"
    );
    let changed_region = EffectRegion::from_rect(changed_fixture.output_bounds);
    let stats = render_root_frame(
        &mut harness,
        changed_fixture,
        &changed_graph,
        &surface_signatures,
        &changed_region,
        true,
    )
    .expect("changed capture identity receives a full Replay population");

    assert_eq!(
        stats.replay_capture_execution_pixels,
        root_domain_pixels(&changed_graph)
    );
    assert!(stats.replay_capture_commands > 0);
    let next_serial = harness
        .renderer
        .effect_runtime
        .effect_resources
        .checkpoint_frame_serial()
        + 1;
    assert!(!root_cache_needs_full_refresh(
        &harness,
        &changed_graph,
        next_serial
    ));

    let actual_output = read_diagnostic_pixels(&harness);
    let actual_root_capture = checkpoint_capture_snapshot(&mut harness, &changed_graph, 31);
    let actual_dependent_capture = checkpoint_capture_snapshot(&mut harness, &changed_graph, 32);
    drop(harness);
    let (reference_output, reference_root_capture, reference_dependent_capture) =
        full_two_checkpoint_replay_reference(
            changed_fixture,
            [30, 50, 70, 255],
            &surface_signatures,
        );
    assert_pixel_buffers_match(&actual_dependent_capture, &reference_dependent_capture);
    assert_pixel_buffers_match(&actual_root_capture, &reference_root_capture);
    assert_pixel_buffers_match(&actual_output, &reference_output);
}

#[test]
fn dependency_free_replay_cannot_reuse_stale_presented_cache_state() {
    let fixture = native_three_checkpoint_fixture();
    let initial_signatures = signatures(fixture.scene, None);
    let changed_signatures = signatures(fixture.scene, Some(fixture.scene.background_surface));
    let mut harness = new_harness(fixture, [30, 50, 70, 255]);
    let full_region = EffectRegion::from_rect(fixture.output_bounds);
    let current_damage = diagnostic_region(fixture.repair);
    let graph = compile_native_three_checkpoint_graph(fixture, &full_region);

    render_root_frame(
        &mut harness,
        fixture,
        &graph,
        &initial_signatures,
        &full_region,
        true,
    )
    .expect("presented P=X populates the cache");
    harness
        .renderer
        .commit_presented(EglSceneFrameCommit::empty_for_test(), OutputDamage::Empty);

    update_diagnostic_background_for_surface(
        &harness,
        fixture.scene.background_surface,
        fixture.repair,
        [220, 24, 36, 255],
    );
    render_root_frame(
        &mut harness,
        fixture,
        &graph,
        &changed_signatures,
        &current_damage,
        false,
    )
    .expect("unpresented A=Y renders into the physical cache");

    update_diagnostic_background_for_surface(
        &harness,
        fixture.scene.background_surface,
        fixture.repair,
        [30, 50, 70, 255],
    );
    let stats = render_root_frame(
        &mut harness,
        fixture,
        &graph,
        &initial_signatures,
        &current_damage,
        false,
    )
    .expect("B=X refreshes from its changed current source");

    assert_eq!(
        stats.replay_capture_execution_pixels,
        root_domain_pixels(&graph)
    );
    let (actual_output, actual_capture) = {
        let output = read_diagnostic_pixels(&harness);
        let (_, capture) = root_capture_snapshot(&mut harness, &graph);
        (output, capture)
    };
    drop(harness);
    let mut reference = new_harness(fixture, [30, 50, 70, 255]);
    render_root_frame(
        &mut reference,
        fixture,
        &graph,
        &initial_signatures,
        &full_region,
        true,
    )
    .expect("reference P=X populates the cache");
    reference
        .renderer
        .commit_presented(EglSceneFrameCommit::empty_for_test(), OutputDamage::Empty);
    update_diagnostic_background_for_surface(
        &reference,
        fixture.scene.background_surface,
        fixture.repair,
        [220, 24, 36, 255],
    );
    render_root_frame(
        &mut reference,
        fixture,
        &graph,
        &changed_signatures,
        &current_damage,
        false,
    )
    .expect("reference A=Y renders the changed source");
    update_diagnostic_background_for_surface(
        &reference,
        fixture.scene.background_surface,
        fixture.repair,
        [30, 50, 70, 255],
    );
    let stats = render_root_frame(
        &mut reference,
        fixture,
        &graph,
        &initial_signatures,
        &current_damage,
        false,
    )
    .expect("reference B=X performs a full source refresh");
    assert_eq!(
        stats.replay_capture_execution_pixels,
        root_domain_pixels(&graph)
    );
    let reference_output = read_diagnostic_pixels(&reference);
    let (_, reference_capture) = root_capture_snapshot(&mut reference, &graph);
    assert_pixel_buffers_match(&actual_output, &reference_output);
    assert_pixel_buffers_match(&actual_capture, &reference_capture);
}

#[test]
fn dependency_free_replay_can_use_immediately_previous_unpresented_cache_state() {
    let fixture = native_three_checkpoint_fixture();
    let initial_signatures = signatures(fixture.scene, None);
    let changed_signatures = signatures(fixture.scene, Some(fixture.scene.background_surface));
    let mut harness = new_harness(fixture, [30, 50, 70, 255]);
    let full_region = EffectRegion::from_rect(fixture.output_bounds);
    let current_damage = diagnostic_region(fixture.repair);
    let graph = compile_native_three_checkpoint_graph(fixture, &full_region);

    render_root_frame(
        &mut harness,
        fixture,
        &graph,
        &initial_signatures,
        &full_region,
        true,
    )
    .expect("presented P=X populates the cache");
    harness
        .renderer
        .commit_presented(EglSceneFrameCommit::empty_for_test(), OutputDamage::Empty);

    update_diagnostic_background_for_surface(
        &harness,
        fixture.scene.background_surface,
        fixture.repair,
        [220, 24, 36, 255],
    );
    render_root_frame(
        &mut harness,
        fixture,
        &graph,
        &changed_signatures,
        &current_damage,
        false,
    )
    .expect("unpresented A=Y writes its physical Replay cache");
    let (texture_id_before, pixels_before) = root_capture_snapshot(&mut harness, &graph);

    let stats = render_root_frame(
        &mut harness,
        fixture,
        &graph,
        &changed_signatures,
        &current_damage,
        false,
    )
    .expect("B=Y can reuse immediately preceding unpresented A=Y");

    assert_eq!(stats.replay_capture_execution_pixels, 0);
    assert_eq!(stats.replay_capture_commands, 0);
    assert_eq!(stats.replay_capture_draw_calls, 0);
    assert_eq!(stats.replay_capture_scene_scan_pairs, 0);
    assert_eq!(stats.replay_capture_command_region_pairs, 0);
    assert_eq!(stats.replay_capture_planner_commands_visited, 0);
    let (texture_id_after, pixels_after) = root_capture_snapshot(&mut harness, &graph);
    assert_eq!(texture_id_after, texture_id_before);
    assert_eq!(pixels_after, pixels_before);
    let actual_output = read_diagnostic_pixels(&harness);
    drop(harness);
    let mut reference = new_harness(fixture, [30, 50, 70, 255]);
    render_root_frame(
        &mut reference,
        fixture,
        &graph,
        &initial_signatures,
        &full_region,
        true,
    )
    .expect("reference P=X populates the cache");
    reference
        .renderer
        .commit_presented(EglSceneFrameCommit::empty_for_test(), OutputDamage::Empty);
    update_diagnostic_background_for_surface(
        &reference,
        fixture.scene.background_surface,
        fixture.repair,
        [220, 24, 36, 255],
    );
    render_root_frame(
        &mut reference,
        fixture,
        &graph,
        &changed_signatures,
        &current_damage,
        false,
    )
    .expect("reference A=Y renders the changed source");
    let root_key = effects::checkpoint_capture_cache_key(&graph, root_capture(&graph))
        .expect("reference root capture cache key");
    reference
        .renderer
        .effect_runtime
        .effect_resources
        .invalidate_checkpoint_capture(&root_key);
    let stats = render_root_frame(
        &mut reference,
        fixture,
        &graph,
        &changed_signatures,
        &current_damage,
        false,
    )
    .expect("reference B=Y forces a complete Replay refresh");
    assert_eq!(
        stats.replay_capture_execution_pixels,
        root_domain_pixels(&graph)
    );
    let reference_output = read_diagnostic_pixels(&reference);
    let (_, reference_capture) = root_capture_snapshot(&mut reference, &graph);
    assert_pixel_buffers_match(&actual_output, &reference_output);
    assert_pixel_buffers_match(&pixels_after, &reference_capture);
}

#[test]
fn dependency_free_replay_discard_requires_full_refresh() {
    let fixture = native_three_checkpoint_fixture();
    let surface_signatures = signatures(fixture.scene, None);
    let mut harness = new_harness(fixture, [30, 50, 70, 255]);
    let full_region = EffectRegion::from_rect(fixture.output_bounds);
    let current_damage = diagnostic_region(fixture.repair);
    let graph = compile_native_three_checkpoint_graph(fixture, &full_region);
    render_root_frame(
        &mut harness,
        fixture,
        &graph,
        &surface_signatures,
        &full_region,
        true,
    )
    .expect("initial Replay population succeeds");

    harness
        .renderer
        .discard_rendered(EglSceneFrameCommit::empty_for_test());
    let stats = render_root_frame(
        &mut harness,
        fixture,
        &graph,
        &surface_signatures,
        &current_damage,
        false,
    )
    .expect("discarded cache history forces a full Replay refresh");

    assert_eq!(
        stats.replay_capture_execution_pixels,
        root_domain_pixels(&graph)
    );
}

#[test]
fn failed_dependency_free_replay_refresh_leaves_cache_invalid() {
    let fixture = native_three_checkpoint_fixture();
    let initial_signatures = signatures(fixture.scene, None);
    let changed_signatures = signatures(fixture.scene, Some(fixture.scene.background_surface));
    let mut harness = new_harness(fixture, [30, 50, 70, 255]);
    let full_region = EffectRegion::from_rect(fixture.output_bounds);
    let current_damage = diagnostic_region(fixture.repair);
    let graph = compile_native_three_checkpoint_graph(fixture, &full_region);
    render_root_frame(
        &mut harness,
        fixture,
        &graph,
        &initial_signatures,
        &full_region,
        true,
    )
    .expect("initial Replay population succeeds");

    update_diagnostic_background_for_surface(
        &harness,
        fixture.scene.background_surface,
        fixture.repair,
        [220, 24, 36, 255],
    );
    harness
        .renderer
        .effect_runtime
        .fail_next_dependency_free_replay_capture = true;
    assert!(
        render_root_frame(
            &mut harness,
            fixture,
            &graph,
            &changed_signatures,
            &current_damage,
            false,
        )
        .is_err()
    );

    let failed_frame_serial = harness
        .renderer
        .effect_runtime
        .effect_resources
        .checkpoint_frame_serial();
    assert!(root_cache_needs_full_refresh(
        &harness,
        &graph,
        failed_frame_serial
    ));
    let next = render_root_frame(
        &mut harness,
        fixture,
        &graph,
        &changed_signatures,
        &current_damage,
        false,
    )
    .expect("the next frame retries a full Replay refresh");
    assert_eq!(
        next.replay_capture_execution_pixels,
        root_domain_pixels(&graph)
    );
}

#[test]
fn dependency_free_replay_zero_copy_preserves_complete_effect_output() {
    let fixture = native_three_checkpoint_fixture();
    let surface_signatures = signatures(fixture.scene, None);
    let mut harness = new_harness(fixture, [30, 50, 70, 255]);
    let full_region = EffectRegion::from_rect(fixture.output_bounds);
    let graph = compile_native_three_checkpoint_graph(fixture, &EffectRegion::empty());
    render_root_frame(
        &mut harness,
        fixture,
        &graph,
        &surface_signatures,
        &full_region,
        true,
    )
    .expect("initial Replay population succeeds");
    let second = render_root_frame(
        &mut harness,
        fixture,
        &graph,
        &surface_signatures,
        &full_region,
        true,
    )
    .expect("unchanged root source zero-copies");
    assert_eq!(second.replay_capture_execution_pixels, 0);

    let output = read_diagnostic_pixels(&harness);
    let (_, capture) = root_capture_snapshot(&mut harness, &graph);
    drop(harness);
    let mut reference = new_harness(fixture, [30, 50, 70, 255]);
    render_root_frame(
        &mut reference,
        fixture,
        &graph,
        &surface_signatures,
        &full_region,
        true,
    )
    .expect("full reference first population succeeds");
    let root_key = effects::checkpoint_capture_cache_key(&graph, root_capture(&graph))
        .expect("reference root capture cache key");
    reference
        .renderer
        .effect_runtime
        .effect_resources
        .invalidate_checkpoint_capture(&root_key);
    let full_refresh = render_root_frame(
        &mut reference,
        fixture,
        &graph,
        &surface_signatures,
        &full_region,
        true,
    )
    .expect("forced full Replay reference succeeds");
    assert_eq!(
        full_refresh.replay_capture_execution_pixels,
        root_domain_pixels(&graph)
    );
    let reference_output = read_diagnostic_pixels(&reference);
    let (_, reference_capture) = root_capture_snapshot(&mut reference, &graph);
    assert_pixel_buffers_match(&output, &reference_output);
    assert_pixel_buffers_match(&capture, &reference_capture);
}

// The shared older fixture builds BottomLeft vertices but render_root_frame
// executes TopLeftScanout. A full capture hides that mismatch; partial repair
// requires command coordinates and the uploaded surface damage to agree.
fn new_regional_replay_harness(fixture: NativeThreeCheckpointFixture) -> GlesEffectTestHarness {
    let mut harness = new_harness(fixture, [30, 50, 70, 255]);
    for vertex in &mut harness.renderer.scene_state.vertices {
        vertex.position[1] = -vertex.position[1];
    }
    harness.renderer.scene_state.scene_geometry_dirty = true;
    harness
}

#[test]
fn regional_replay_repairs_certified_surface_damage_and_preserves_cache_pixels() {
    let fixture = native_three_checkpoint_fixture();
    let initial = signatures(fixture.scene, None);
    let changed = signatures(fixture.scene, Some(fixture.scene.background_surface));
    let mut harness = new_regional_replay_harness(fixture);
    harness.renderer.effect_runtime.regional_replay_capture = true;
    // The first P11 path requires exact sampling. No projection of a
    // scaled/animated surface is used as a capture validity proof.
    harness.renderer.scene_state.commands[0].sampling = SurfaceSampling::ExactNearest;
    let full = EffectRegion::from_rect(fixture.output_bounds);
    let graph = compile_native_three_checkpoint_graph(fixture, &EffectRegion::empty());
    let cold = render_root_frame(&mut harness, fixture, &graph, &initial, &full, true).unwrap();
    assert_eq!(
        cold.replay_capture_execution_pixels,
        root_domain_pixels(&graph)
    );
    let (id, _) = root_capture_snapshot(&mut harness, &graph);
    update_diagnostic_background_for_surface(
        &harness,
        fixture.scene.background_surface,
        fixture.repair,
        [220, 24, 36, 255],
    );
    let damage = diagnostic_region(fixture.repair);
    harness.renderer.scene_state.current_surface_damage = Some(
        [(fixture.scene.background_surface, damage.clone())]
            .into_iter()
            .collect(),
    );
    let graph = compile_native_three_checkpoint_graph(fixture, &damage);
    let stats = render_root_frame(&mut harness, fixture, &graph, &changed, &damage, false).unwrap();
    assert_eq!(stats.replay_capture_execution_pixels, 36);
    println!(
        "regional replay capture pixels: {} -> {}",
        cold.replay_capture_execution_pixels, stats.replay_capture_execution_pixels
    );
    let (after_id, actual_capture) = root_capture_snapshot(&mut harness, &graph);
    assert_eq!(id, after_id);
    let actual_output = read_diagnostic_pixels(&harness);
    // A new full rendering on the same harness exercises the exact same
    // sampler and all dependent checkpoints.
    harness
        .renderer
        .effect_runtime
        .effect_resources
        .invalidate_checkpoint_capture_contents();
    render_root_frame(&mut harness, fixture, &graph, &changed, &full, true).unwrap();
    let (_, reference_capture) = root_capture_snapshot(&mut harness, &graph);
    assert_pixel_buffers_match(&actual_capture, &reference_capture);
    let reference_output = read_diagnostic_pixels(&harness);
    // The partial frame is authoritative inside the presentation repair.
    let (_, inside) = diagnostic_matrix_mismatch_counts_for_origin(
        &actual_output,
        &actual_output,
        &reference_output,
        fixture.output_size.0,
        fixture.output_size.1,
        &[fixture.repair],
        0,
        OutputFramebufferOrigin::TopLeftScanout,
    );
    assert_eq!(inside, 0);
}

#[test]
fn regional_replay_falls_back_for_missing_damage_or_scaled_sampling() {
    let fixture = native_three_checkpoint_fixture();
    for (exact, evidence) in [(true, false), (false, true)] {
        let initial = signatures(fixture.scene, None);
        let changed = signatures(fixture.scene, Some(fixture.scene.background_surface));
        let mut harness = new_regional_replay_harness(fixture);
        harness.renderer.effect_runtime.regional_replay_capture = true;
        if exact {
            harness.renderer.scene_state.commands[0].sampling = SurfaceSampling::ExactNearest;
        }
        let full = EffectRegion::from_rect(fixture.output_bounds);
        let graph = compile_native_three_checkpoint_graph(fixture, &EffectRegion::empty());
        render_root_frame(&mut harness, fixture, &graph, &initial, &full, true).unwrap();
        update_diagnostic_background_for_surface(
            &harness,
            fixture.scene.background_surface,
            fixture.repair,
            [220, 24, 36, 255],
        );
        let damage = diagnostic_region(fixture.repair);
        harness.renderer.scene_state.current_surface_damage = evidence.then(|| {
            [(fixture.scene.background_surface, damage.clone())]
                .into_iter()
                .collect()
        });
        let graph = compile_native_three_checkpoint_graph(fixture, &damage);
        let stats =
            render_root_frame(&mut harness, fixture, &graph, &changed, &damage, false).unwrap();
        assert_eq!(
            stats.replay_capture_execution_pixels,
            root_domain_pixels(&graph)
        );
    }
}

#[test]
fn regional_replay_failed_partial_update_invalidates_cache_and_retries_full() {
    let fixture = native_three_checkpoint_fixture();
    let initial = signatures(fixture.scene, None);
    let changed = signatures(fixture.scene, Some(fixture.scene.background_surface));
    let mut harness = new_regional_replay_harness(fixture);
    harness.renderer.effect_runtime.regional_replay_capture = true;
    harness.renderer.scene_state.commands[0].sampling = SurfaceSampling::ExactNearest;
    let full = EffectRegion::from_rect(fixture.output_bounds);
    let graph = compile_native_three_checkpoint_graph(fixture, &EffectRegion::empty());
    render_root_frame(&mut harness, fixture, &graph, &initial, &full, true).unwrap();
    update_diagnostic_background_for_surface(
        &harness,
        fixture.scene.background_surface,
        fixture.repair,
        [220, 24, 36, 255],
    );
    let damage = diagnostic_region(fixture.repair);
    harness.renderer.scene_state.current_surface_damage = Some(
        [(fixture.scene.background_surface, damage.clone())]
            .into_iter()
            .collect(),
    );
    let graph = compile_native_three_checkpoint_graph(fixture, &damage);
    harness
        .renderer
        .effect_runtime
        .fail_next_dependency_free_replay_capture = true;
    assert!(render_root_frame(&mut harness, fixture, &graph, &changed, &damage, false).is_err());
    let serial = harness
        .renderer
        .effect_runtime
        .effect_resources
        .checkpoint_frame_serial();
    assert!(root_cache_needs_full_refresh(&harness, &graph, serial + 1));
    let stats = render_root_frame(&mut harness, fixture, &graph, &changed, &damage, false).unwrap();
    assert_eq!(
        stats.replay_capture_execution_pixels,
        root_domain_pixels(&graph)
    );
}

#[test]
fn regional_replay_repairs_all_changed_pixels_not_only_presentation_damage() {
    let fixture = native_three_checkpoint_fixture();
    let initial = signatures(fixture.scene, None);
    let changed = signatures(fixture.scene, Some(fixture.scene.background_surface));
    let mut harness = new_regional_replay_harness(fixture);
    harness.renderer.effect_runtime.regional_replay_capture = true;
    harness.renderer.scene_state.commands[0].sampling = SurfaceSampling::ExactNearest;
    let full = EffectRegion::from_rect(fixture.output_bounds);
    let graph = compile_native_three_checkpoint_graph(fixture, &EffectRegion::empty());
    render_root_frame(&mut harness, fixture, &graph, &initial, &full, true).unwrap();
    // This change is outside the current presentation repair but must be
    // committed to the persistent full-domain capture for future consumers.
    let other = OutputRect::new(4, 4, 4, 4);
    for patch in [fixture.repair, other] {
        update_diagnostic_background_for_surface(
            &harness,
            fixture.scene.background_surface,
            patch,
            [200, 40, 70, 255],
        );
    }
    let repair = diagnostic_region(fixture.repair);
    let source_damage = repair.union(&diagnostic_region(other));
    harness.renderer.scene_state.current_surface_damage = Some(
        [(fixture.scene.background_surface, source_damage.clone())]
            .into_iter()
            .collect(),
    );
    let graph = compile_native_three_checkpoint_graph(fixture, &source_damage);
    let stats = render_root_frame(&mut harness, fixture, &graph, &changed, &repair, false).unwrap();
    assert_eq!(stats.replay_capture_execution_pixels, 72);
    let (_, actual) = root_capture_snapshot(&mut harness, &graph);
    harness
        .renderer
        .effect_runtime
        .effect_resources
        .invalidate_checkpoint_capture_contents();
    render_root_frame(&mut harness, fixture, &graph, &changed, &full, true).unwrap();
    let (_, reference) = root_capture_snapshot(&mut harness, &graph);
    assert_pixel_buffers_match(&actual, &reference);
}

#[test]
fn adaptive_capture_cost_keeps_small_repair_and_selects_dense_full_replay() {
    let fixture = native_three_checkpoint_fixture();
    let initial = signatures(fixture.scene, None);
    let changed = signatures(fixture.scene, Some(fixture.scene.background_surface));
    for (adaptive, dense) in [(false, true), (true, true), (true, false)] {
        let mut harness = new_regional_replay_harness(fixture);
        harness.renderer.effect_runtime.regional_replay_capture = true;
        harness.renderer.effect_runtime.adaptive_capture_cost = adaptive;
        harness.renderer.scene_state.commands[0].sampling = SurfaceSampling::ExactNearest;
        let full = EffectRegion::from_rect(fixture.output_bounds);
        let graph = compile_native_three_checkpoint_graph(fixture, &EffectRegion::empty());
        render_root_frame(&mut harness, fixture, &graph, &initial, &full, true).unwrap();
        let patches: Vec<_> = if dense {
            (0..8)
                .map(|i| OutputRect::new(0, i * 15 + 1, 160, 12))
                .collect()
        } else {
            vec![fixture.repair]
        };
        let mut damage = EffectRegion::empty();
        for patch in patches {
            update_diagnostic_background_for_surface(
                &harness,
                fixture.scene.background_surface,
                patch,
                [220, 24, 36, 255],
            );
            damage = damage.union(&diagnostic_region(patch));
        }
        harness.renderer.scene_state.current_surface_damage = Some(
            [(fixture.scene.background_surface, damage.clone())]
                .into_iter()
                .collect(),
        );
        let graph = compile_native_three_checkpoint_graph(fixture, &damage);
        let stats =
            render_root_frame(&mut harness, fixture, &graph, &changed, &full, true).unwrap();
        let expected = if dense {
            if adaptive { 19200 } else { 17920 }
        } else {
            36
        };
        assert_eq!(stats.replay_capture_execution_pixels, expected);
        let (_, actual) = root_capture_snapshot(&mut harness, &graph);
        let actual_output = read_diagnostic_pixels(&harness);
        harness
            .renderer
            .effect_runtime
            .effect_resources
            .invalidate_checkpoint_capture_contents();
        render_root_frame(&mut harness, fixture, &graph, &changed, &full, true).unwrap();
        let (_, reference) = root_capture_snapshot(&mut harness, &graph);
        assert_pixel_buffers_match(&actual, &reference);
        assert_pixel_buffers_match(&actual_output, &read_diagnostic_pixels(&harness));
        println!("adaptive={adaptive} dense={dense} pixels={expected}");
    }
}

// Cold policy A/B: use real timer queries but no learned override, so the
// same workload compares P11 regional repair against P12 geometry selection.
#[test]
#[ignore = "manual headless GPU capture cost benchmark"]
fn benchmark_adaptive_capture_cost_headless() {
    let fixture = native_three_checkpoint_fixture();
    let mut harness = new_regional_replay_harness(fixture);
    harness.renderer.effect_runtime.regional_replay_capture = true;
    assert!(
        !harness
            .renderer
            .effect_runtime
            .effect_gpu_profiler
            .capture_cost_history_enabled(),
        "run with TYPHON_EFFECT_ADAPTIVE_CAPTURE_COST=0 to isolate geometry"
    );
    harness.renderer.scene_state.commands[0].sampling = SurfaceSampling::ExactNearest;
    println!("capture benchmark renderer={}", unsafe {
        harness.gl.get_parameter_string(glow::RENDERER)
    });
    let full = EffectRegion::from_rect(fixture.output_bounds);
    let mut current = signatures(fixture.scene, None);
    let graph = compile_native_three_checkpoint_graph(fixture, &EffectRegion::empty());
    render_root_frame(&mut harness, fixture, &graph, &current, &full, true).unwrap();
    let mut frame = 0u64;
    for dense in [false, true] {
        let patches: Vec<_> = if dense {
            (0..8)
                .map(|i| OutputRect::new(0, i * 15 + 1, 160, 12))
                .collect()
        } else {
            vec![fixture.repair]
        };
        let damage = patches.iter().fold(EffectRegion::empty(), |region, patch| {
            region.union(&diagnostic_region(*patch))
        });
        let graph = compile_native_three_checkpoint_graph(fixture, &damage);
        for adaptive in [false, true, true, false] {
            harness.renderer.effect_runtime.adaptive_capture_cost = adaptive;
            for index in 0..32 {
                frame += 1;
                for patch in &patches {
                    update_diagnostic_background_for_surface(
                        &harness,
                        fixture.scene.background_surface,
                        *patch,
                        if frame % 2 == 0 {
                            [220, 24, 36, 255]
                        } else {
                            [30, 50, 70, 255]
                        },
                    );
                }
                current[0].generation += 1;
                current[0].commit_sequence += 1;
                current[0].buffer_id += 1;
                harness.renderer.scene_state.current_surface_damage = Some(
                    [(fixture.scene.background_surface, damage.clone())]
                        .into_iter()
                        .collect(),
                );
                let trace = effects::EffectExecutionTrace::disabled_for_test().with_frame_context(
                    Some(frame),
                    None,
                    None,
                    None,
                );
                harness.renderer.effect_runtime.effect_trace = trace;
                let stats = render_root_frame(&mut harness, fixture, &graph, &current, &full, true)
                    .unwrap();
                assert_eq!(
                    stats.replay_capture_execution_pixels,
                    if dense {
                        if adaptive { 19200 } else { 17920 }
                    } else {
                        36
                    }
                );
                // Test-only drain, never added to compositor execution.
                unsafe {
                    harness.gl.finish();
                }
                harness
                    .renderer
                    .effect_runtime
                    .effect_gpu_profiler
                    .collect(&harness.gl, &trace);
                println!(
                    "capture_bench frame={frame} dense={dense} adaptive={adaptive} warmup={} pixels={} host_ns={}",
                    index < 8,
                    stats.replay_capture_execution_pixels,
                    stats.replay_capture_host_cpu_ns
                );
            }
        }
    }
}

fn shared_capture_test_graph(
    fixture: NativeThreeCheckpointFixture,
    target_content: bool,
    different_source: bool,
) -> (CompiledFrameGraph, EffectRegistry) {
    use oblivion_one::compositor::{EffectAnchor, EffectAnchorScope};
    use oblivion_one::effects::{BlendMode, BlendSpec};
    let program_id = EffectProgramId::new(501).unwrap();
    let source = EffectNodeId::new(1).unwrap();
    let output = EffectNodeId::new(3).unwrap();
    let mut nodes = vec![EffectNode::source(
        source,
        if target_content {
            EffectSource::TargetContent
        } else {
            EffectSource::Backdrop
        },
    )];
    if target_content {
        nodes.push(
            EffectNode::color_matrix(
                output,
                source,
                oblivion_one::effects::ColorMatrixSpec {
                    matrix: [
                        0.0, 1.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0,
                        1.0,
                    ],
                    bias: [0.0; 4],
                },
            )
            .unwrap(),
        );
    } else {
        let other = EffectNodeId::new(2).unwrap();
        nodes.push(EffectNode::source(other, EffectSource::Backdrop));
        nodes.push(EffectNode::blend(
            output,
            vec![source, other],
            BlendSpec {
                mode: BlendMode::SourceOver,
                opacity: 0.5,
            },
        ));
    }
    let mut registry = EffectRegistry::empty();
    registry
        .insert(
            validate_effect_program(EffectProgram {
                id: program_id,
                nodes,
                output,
                working_space: EffectWorkingSpace::OutputEncodedSrgb,
                alpha_mode: EffectAlphaMode::Preserve,
                outsets: oblivion_one::effects::EffectOutsets::ZERO,
                frame_demand: EffectFrameDemand::OnDamage,
                failure_policy: EffectFailurePolicy::Passthrough,
            })
            .unwrap(),
        )
        .unwrap();
    let mut spec = fixture.effect_a;
    spec.anchor = if target_content {
        EffectAnchor::AfterSurface(fixture.scene.a_surface)
    } else {
        EffectAnchor::BeforeSurface(fixture.scene.a_surface)
    };
    spec.anchor_scope = EffectAnchorScope::Surface;
    spec.target_bounds = if target_content {
        fixture.scene.a_content_bounds
    } else {
        fixture.output_bounds
    };
    let first = native_backdrop_effect_instance(spec, program_id);
    let mut instances = vec![first.clone()];
    if target_content {
        let mut second = first;
        second.id = EffectInstanceId::new(32).unwrap();
        second.scene_order.phase = second.scene_order.phase.saturating_add(1);
        if different_source {
            second.anchor = EffectAnchor::AfterSurface(fixture.scene.c_surface);
        }
        instances.push(second);
    }
    let scene = ResolvedEffectScene::new(1, instances);
    let oblivion_one::effects::FrameExecutionPlan::EffectGraph(graph) =
        oblivion_one::effects::compile_frame_execution_plan(
            &scene,
            &EffectRegion::from_rect(fixture.output_bounds),
            fixture.output_bounds,
            &registry,
        )
        .unwrap()
    else {
        panic!("expected graph");
    };
    (graph, registry)
}

#[test]
fn shared_capture_dedup_preserves_target_content_across_instances() {
    let fixture = native_three_checkpoint_fixture();
    let full = EffectRegion::from_rect(fixture.output_bounds);
    for different_source in [false, true] {
        let (graph, registry) = shared_capture_test_graph(fixture, true, different_source);
        assert_eq!(
            graph
                .passes
                .iter()
                .filter(|p| p.kind == RenderPassKind::SurfaceCapture)
                .count(),
            2
        );
        let mut harness = new_regional_replay_harness(fixture);
        harness.renderer.set_effect_registry(registry);
        let signatures = signatures(fixture.scene, None);
        let baseline =
            render_root_frame(&mut harness, fixture, &graph, &signatures, &full, true).unwrap();
        let expected = read_diagnostic_pixels(&harness);
        harness.renderer.effect_runtime.shared_capture_dedup = true;
        let result =
            render_root_frame(&mut harness, fixture, &graph, &signatures, &full, true).unwrap();
        assert_eq!(result.shared_capture_reuses, usize::from(!different_source));
        assert_eq!(
            baseline.replay_capture_execution_pixels - result.replay_capture_execution_pixels,
            result.shared_capture_saved_pixels
        );
        assert_eq!(
            baseline.resource_acquisitions - result.resource_acquisitions,
            usize::from(!different_source)
        );
        assert_pixel_buffers_match(&expected, &read_diagnostic_pixels(&harness));
        println!(
            "target content different_source={different_source} reuses={} pixels {} -> {}",
            result.shared_capture_reuses,
            baseline.replay_capture_execution_pixels,
            result.replay_capture_execution_pixels
        );
    }
}

#[test]
fn shared_capture_dedup_keeps_one_persistent_scene_owner() {
    let fixture = native_three_checkpoint_fixture();
    let full = EffectRegion::from_rect(fixture.output_bounds);
    let (graph, registry) = shared_capture_test_graph(fixture, false, false);
    assert_eq!(
        graph
            .passes
            .iter()
            .filter(|p| p.kind == RenderPassKind::SceneCapture)
            .count(),
        2
    );
    let mut harness = new_regional_replay_harness(fixture);
    harness.renderer.set_effect_registry(registry);
    let signatures = signatures(fixture.scene, None);
    let reference =
        render_root_frame(&mut harness, fixture, &graph, &signatures, &full, true).unwrap();
    let expected = read_diagnostic_pixels(&harness);
    harness
        .renderer
        .effect_runtime
        .effect_resources
        .clear_checkpoint_capture_cache();
    harness.renderer.effect_runtime.shared_capture_dedup = true;
    let actual =
        render_root_frame(&mut harness, fixture, &graph, &signatures, &full, true).unwrap();
    assert_eq!(actual.shared_capture_reuses, 1);
    assert_eq!(actual.shared_capture_saved_pixels, 19200);
    assert_eq!(actual.replay_capture_execution_pixels, 19200);
    assert_pixel_buffers_match(&expected, &read_diagnostic_pixels(&harness));
    println!(
        "scene capture pixels {} -> {}",
        reference.replay_capture_execution_pixels, actual.replay_capture_execution_pixels
    );
}

#[test]
fn shared_capture_dedup_falls_back_under_transient_budget_pressure() {
    let fixture = native_three_checkpoint_fixture();
    let full = EffectRegion::from_rect(fixture.output_bounds);
    let (graph, registry) = shared_capture_test_graph(fixture, true, false);
    let mut harness = new_regional_replay_harness(fixture);
    harness.renderer.set_effect_registry(registry);
    // The original sequential graph fits, but a held capture would consume
    // additional storage. Budget pressure must preserve independent replay.
    let budget = 60_000;
    harness.renderer.effect_runtime.effect_resources =
        EffectGlResourceCache::with_budget(budget).unwrap();
    let signatures = signatures(fixture.scene, None);
    let baseline =
        render_root_frame(&mut harness, fixture, &graph, &signatures, &full, true).unwrap();
    let expected = read_diagnostic_pixels(&harness);
    harness.renderer.effect_runtime.shared_capture_dedup = true;
    let result =
        render_root_frame(&mut harness, fixture, &graph, &signatures, &full, true).unwrap();
    assert_eq!(result.shared_capture_reuses, 0);
    assert_eq!(
        result.replay_capture_execution_pixels,
        baseline.replay_capture_execution_pixels
    );
    assert_eq!(
        harness
            .renderer
            .effect_runtime
            .effect_resources
            .metrics()
            .checked_out_texture_count,
        0
    );
    assert_pixel_buffers_match(&expected, &read_diagnostic_pixels(&harness));
}

#[test]
#[ignore = "manual headless GPU shared capture A/B"]
fn benchmark_shared_capture_dedup_headless() {
    let fixture = native_three_checkpoint_fixture();
    let full = EffectRegion::from_rect(fixture.output_bounds);
    let mut frame = 0u64;
    for target_content in [true, false] {
        let (graph, registry) = shared_capture_test_graph(fixture, target_content, false);
        let mut harness = new_regional_replay_harness(fixture);
        harness.renderer.set_effect_registry(registry);
        let signatures = signatures(fixture.scene, None);
        println!("shared_capture_bench renderer={}", unsafe {
            harness.gl.get_parameter_string(glow::RENDERER)
        });
        for enabled in [false, true, true, false] {
            harness.renderer.effect_runtime.shared_capture_dedup = enabled;
            for i in 0..32 {
                frame += 1;
                if !target_content {
                    harness
                        .renderer
                        .effect_runtime
                        .effect_resources
                        .invalidate_checkpoint_capture_contents();
                }
                let trace = effects::EffectExecutionTrace::disabled_for_test().with_frame_context(
                    Some(frame),
                    None,
                    None,
                    None,
                );
                harness.renderer.effect_runtime.effect_trace = trace;
                let started = std::time::Instant::now();
                let stats =
                    render_root_frame(&mut harness, fixture, &graph, &signatures, &full, true)
                        .unwrap();
                let host_total = started.elapsed().as_nanos();
                // Test-only query drain; not part of the production path.
                unsafe {
                    harness.gl.finish();
                }
                harness
                    .renderer
                    .effect_runtime
                    .effect_gpu_profiler
                    .collect(&harness.gl, &trace);
                assert_eq!(stats.shared_capture_reuses, usize::from(enabled));
                println!(
                    "shared_bench frame={frame} target={target_content} enabled={enabled} warmup={} pixels={} host_ns={} total_host_ns={host_total} acquires={} reuses={}",
                    i < 8,
                    stats.replay_capture_execution_pixels,
                    stats.replay_capture_host_cpu_ns,
                    stats.resource_acquisitions,
                    stats.shared_capture_reuses
                );
            }
        }
    }
}

fn shared_blur_test_graph(
    fixture: NativeThreeCheckpointFixture,
    radius: f32,
    scale: f32,
    different_source: bool,
) -> (CompiledFrameGraph, EffectRegistry) {
    shared_blur_test_graph_with_damage(
        fixture,
        radius,
        scale,
        different_source,
        &EffectRegion::from_rect(fixture.output_bounds),
    )
}

fn shared_blur_test_graph_with_damage(
    fixture: NativeThreeCheckpointFixture,
    radius: f32,
    scale: f32,
    different_source: bool,
    source_damage: &EffectRegion,
) -> (CompiledFrameGraph, EffectRegistry) {
    let mut registry = EffectRegistry::empty();
    let mut instances = Vec::new();
    for (index, (r, s)) in [(4.0, 1.0), (radius, scale)].into_iter().enumerate() {
        let id = EffectProgramId::new(601 + index as u64).unwrap();
        let source = EffectNodeId::new(1).unwrap();
        let blur = EffectNodeId::new(2).unwrap();
        registry
            .insert(
                validate_effect_program(EffectProgram {
                    id,
                    nodes: vec![
                        EffectNode::source(source, EffectSource::TargetContent),
                        EffectNode::dual_kawase(
                            blur,
                            source,
                            DualKawaseBlurSpec::new(r, 2, s).unwrap(),
                        ),
                    ],
                    output: blur,
                    working_space: EffectWorkingSpace::LinearSrgb,
                    alpha_mode: EffectAlphaMode::Preserve,
                    outsets: oblivion_one::effects::EffectOutsets::ZERO,
                    frame_demand: EffectFrameDemand::OnDamage,
                    failure_policy: EffectFailurePolicy::Passthrough,
                })
                .unwrap(),
            )
            .unwrap();
        let mut spec = fixture.effect_a;
        spec.id += index as u64;
        spec.target_bounds = fixture.scene.a_content_bounds;
        spec.anchor = oblivion_one::compositor::EffectAnchor::AfterSurface(
            if different_source && index == 1 {
                fixture.scene.c_surface
            } else {
                fixture.scene.a_surface
            },
        );
        spec.scene_order.phase += index as u8;
        instances.push(native_backdrop_effect_instance(spec, id));
    }
    let scene = ResolvedEffectScene::new(1, instances);
    let oblivion_one::effects::FrameExecutionPlan::EffectGraph(graph) =
        oblivion_one::effects::compile_frame_execution_plan(
            &scene,
            source_damage,
            fixture.output_bounds,
            &registry,
        )
        .unwrap()
    else {
        panic!("expected graph");
    };
    (graph, registry)
}

#[test]
fn shared_blur_dedup_matches_pixels_and_rejects_different_inputs_or_uniforms() {
    let fixture = native_three_checkpoint_fixture();
    let full = EffectRegion::from_rect(fixture.output_bounds);
    for (radius, scale, different_source, expected_reuses) in [
        (4.0, 1.0, false, 4),
        (5.0, 1.0, false, 0),
        (4.0, 0.5, false, 0),
        (4.0, 1.0, true, 0),
    ] {
        let (graph, registry) = shared_blur_test_graph(fixture, radius, scale, different_source);
        let mut harness = new_regional_replay_harness(fixture);
        harness.renderer.set_effect_registry(registry);
        harness.renderer.effect_runtime.shared_capture_dedup = true;
        let signatures = signatures(fixture.scene, None);
        let baseline =
            render_root_frame(&mut harness, fixture, &graph, &signatures, &full, true).unwrap();
        let pixels = read_diagnostic_pixels(&harness);
        harness.renderer.effect_runtime.shared_blur_dedup = true;
        let result =
            render_root_frame(&mut harness, fixture, &graph, &signatures, &full, true).unwrap();
        assert_eq!(
            result.shared_blur_reuses, expected_reuses,
            "radius={radius} scale={scale} different_source={different_source}"
        );
        assert_eq!(
            baseline.blur_downsamples + baseline.blur_upsamples
                - result.blur_downsamples
                - result.blur_upsamples,
            expected_reuses
        );
        assert_eq!(
            baseline.resource_acquisitions - result.resource_acquisitions,
            expected_reuses
        );
        assert_pixel_buffers_match(&pixels, &read_diagnostic_pixels(&harness));
        assert_eq!(
            harness
                .renderer
                .effect_runtime
                .effect_resources
                .metrics()
                .checked_out_texture_count,
            0
        );
        println!(
            "blur radius={radius} scale={scale} different_source={different_source} reuses={} pixels_saved={} passes {} -> {}",
            result.shared_blur_reuses,
            result.shared_blur_saved_pixels,
            baseline.passes,
            result.passes
        );
    }
}

#[test]
fn shared_blur_dedup_budget_fallback_preserves_output() {
    let fixture = native_three_checkpoint_fixture();
    let full = EffectRegion::from_rect(fixture.output_bounds);
    let (graph, registry) = shared_blur_test_graph(fixture, 4.0, 1.0, false);
    let mut harness = new_regional_replay_harness(fixture);
    harness.renderer.set_effect_registry(registry);
    harness.renderer.effect_runtime.effect_resources =
        EffectGlResourceCache::with_budget(100_000).unwrap();
    let signatures = signatures(fixture.scene, None);
    render_root_frame(&mut harness, fixture, &graph, &signatures, &full, true).unwrap();
    let pixels = read_diagnostic_pixels(&harness);
    harness.renderer.effect_runtime.shared_capture_dedup = true;
    harness.renderer.effect_runtime.shared_blur_dedup = true;
    let result =
        render_root_frame(&mut harness, fixture, &graph, &signatures, &full, true).unwrap();
    assert_eq!(result.shared_capture_reuses, 0);
    assert_eq!(result.shared_blur_reuses, 0);
    assert_eq!(
        harness
            .renderer
            .effect_runtime
            .effect_resources
            .metrics()
            .checked_out_texture_count,
        0
    );
    assert_pixel_buffers_match(&pixels, &read_diagnostic_pixels(&harness));
}

#[test]
#[ignore = "manual headless GPU shared blur A/B"]
fn benchmark_shared_blur_dedup_headless() {
    let fixture = native_three_checkpoint_fixture();
    let full = EffectRegion::from_rect(fixture.output_bounds);
    let (graph, registry) = shared_blur_test_graph(fixture, 4.0, 1.0, false);
    let mut harness = new_regional_replay_harness(fixture);
    harness.renderer.set_effect_registry(registry);
    harness.renderer.effect_runtime.shared_capture_dedup = true;
    let signatures = signatures(fixture.scene, None);
    let mut frame = 0;
    println!("shared_blur_bench renderer={}", unsafe {
        harness.gl.get_parameter_string(glow::RENDERER)
    });
    for enabled in [false, true, true, false] {
        harness.renderer.effect_runtime.shared_blur_dedup = enabled;
        for i in 0..64 {
            frame += 1;
            let trace = effects::EffectExecutionTrace::disabled_for_test().with_frame_context(
                Some(frame),
                None,
                None,
                None,
            );
            harness.renderer.effect_runtime.effect_trace = trace;
            let start = std::time::Instant::now();
            let stats =
                render_root_frame(&mut harness, fixture, &graph, &signatures, &full, true).unwrap();
            let host = start.elapsed().as_nanos();
            unsafe {
                harness.gl.finish();
            }
            harness
                .renderer
                .effect_runtime
                .effect_gpu_profiler
                .collect(&harness.gl, &trace);
            assert_eq!(stats.shared_capture_reuses, 1);
            assert_eq!(stats.shared_blur_reuses, if enabled { 4 } else { 0 });
            println!(
                "blur_bench frame={frame} enabled={enabled} warmup={} host_ns={host} passes={} blur_passes={} saved_pixels={} acquires={} bytes={}",
                i < 16,
                stats.passes,
                stats.blur_downsamples + stats.blur_upsamples,
                stats.shared_blur_saved_pixels,
                stats.resource_acquisitions,
                harness
                    .renderer
                    .effect_runtime
                    .effect_resources
                    .metrics()
                    .current_bytes
            );
        }
    }
}

#[test]
fn shared_blur_dedup_respects_canonical_final_upsample_variant() {
    let fixture = native_three_checkpoint_fixture();
    let full = EffectRegion::from_rect(fixture.output_bounds);
    let (mut graph, registry) = shared_blur_test_graph(fixture, 4.0, 1.0, false);
    // Same radius and layout, but a different physical shader/rounding
    // boundary. Keep the first three stages shareable, not the final Up2.
    let last = graph
        .passes
        .iter_mut()
        .filter(|p| p.kind == RenderPassKind::DualKawaseUpsample)
        .last()
        .unwrap();
    assert!(last.final_kawase_upsample);
    last.final_kawase_upsample = false;
    let mut harness = new_regional_replay_harness(fixture);
    harness.renderer.set_effect_registry(registry);
    harness
        .renderer
        .effect_runtime
        .canonical_blur_semantics_policy = effects::CanonicalBlurSemanticsPolicy::Canonical;
    harness.renderer.effect_runtime.shared_capture_dedup = true;
    let signatures = signatures(fixture.scene, None);
    let baseline =
        render_root_frame(&mut harness, fixture, &graph, &signatures, &full, true).unwrap();
    let pixels = read_diagnostic_pixels(&harness);
    harness.renderer.effect_runtime.shared_blur_dedup = true;
    harness.renderer.effect_runtime.whole_chain_dedup = true;
    let result =
        render_root_frame(&mut harness, fixture, &graph, &signatures, &full, true).unwrap();
    assert_eq!(result.shared_blur_reuses, 3);
    assert_eq!(result.whole_chain_reuses, 0);
    assert_eq!(baseline.passes - result.passes, 3);
    assert_pixel_buffers_match(&pixels, &read_diagnostic_pixels(&harness));
}

#[test]
fn shared_blur_dedup_never_claims_partial_regional_outputs_as_full() {
    use oblivion_one::effects::{
        EffectDemandPlannerPolicy, plan_effect_execution_demand_with_policy_and_diagnostics,
    };
    let fixture = native_three_checkpoint_fixture();
    let full = EffectRegion::from_rect(fixture.output_bounds);
    let (graph, registry) =
        shared_blur_test_graph_with_damage(fixture, 4.0, 1.0, false, &EffectRegion::empty());
    let mut harness = new_regional_replay_harness(fixture);
    harness.renderer.set_effect_registry(registry);
    let signatures = signatures(fixture.scene, None);
    let region = diagnostic_region(fixture.repair);
    let (demand, _) = plan_effect_execution_demand_with_policy_and_diagnostics(
        &graph,
        &region,
        false,
        false,
        EffectDemandPlannerPolicy::Regional,
    );
    assert!(!demand.plan_stats().regional_fallback);
    let selection = effects::select_effect_execution(&graph, &demand);
    assert!(
        graph
            .passes
            .iter()
            .any(|p| p.kind == RenderPassKind::DualKawaseUpsample
                && demand
                    .pass_output_region(p.id)
                    .is_some_and(|r| !r.is_empty()
                        && r.rects()
                            != [graph
                                .textures
                                .iter()
                                .find(|t| Some(t.id) == p.output)
                                .unwrap()
                                .domain]))
    );
    let mut reference: Option<Vec<u8>> = None;
    for enabled in [false, true] {
        render_root_frame(&mut harness, fixture, &graph, &signatures, &full, true).unwrap();
        harness.renderer.effect_runtime.shared_capture_dedup = enabled;
        harness.renderer.effect_runtime.shared_blur_dedup = enabled;
        harness.renderer.effect_runtime.whole_chain_dedup = enabled;
        set_current_snapshot(&mut harness.renderer, &signatures);
        harness
            .renderer
            .effect_runtime
            .effect_resources
            .begin_checkpoint_frame();
        let result = effects::execute_effect_graph_with_debug_config(
            &mut harness.renderer,
            &graph,
            OutputFramebufferOrigin::TopLeftScanout,
            &diagnostic_repaint_plan_for_repairs_in_size(
                &[fixture.repair],
                false,
                fixture.output_size,
            ),
            &demand,
            &selection,
            replay_config(),
        )
        .unwrap();
        assert!(result.shared_blur_reuses < 4);
        assert_eq!(result.whole_chain_reuses, 0);
        let pixels = read_diagnostic_pixels(&harness);
        if let Some(reference) = &reference {
            assert_pixel_buffers_match(reference, &pixels);
        } else {
            reference = Some(pixels);
        }
    }
}

#[test]
fn whole_chain_dedup_preserves_pixels_and_reduces_held_storage() {
    let fixture = native_three_checkpoint_fixture();
    let full = EffectRegion::from_rect(fixture.output_bounds);
    let (graph, registry) = shared_blur_test_graph(fixture, 4.0, 1.0, false);
    let mut reference: Option<Vec<u8>> = None;
    let mut baseline = None;
    for enabled in [false, true] {
        let mut harness = new_regional_replay_harness(fixture);
        harness.renderer.set_effect_registry(registry.clone());
        harness.renderer.effect_runtime.shared_capture_dedup = true;
        harness.renderer.effect_runtime.shared_blur_dedup = true;
        harness.renderer.effect_runtime.whole_chain_dedup = enabled;
        let sig = signatures(fixture.scene, None);
        let stats = render_root_frame(&mut harness, fixture, &graph, &sig, &full, true).unwrap();
        let pixels = read_diagnostic_pixels(&harness);
        let metrics = harness.renderer.effect_runtime.effect_resources.metrics();
        assert_eq!(stats.shared_capture_reuses, 1);
        assert_eq!(stats.shared_blur_reuses, 4);
        assert_eq!(stats.whole_chain_reuses, usize::from(enabled));
        assert_eq!(stats.whole_chain_elided_passes, if enabled { 5 } else { 0 });
        assert_eq!(metrics.checked_out_texture_count, 0);
        println!(
            "whole_chain enabled={enabled} held={} peak={} current={} passes={} acquisitions={}",
            stats.shared_owner_bytes,
            metrics.peak_bytes,
            metrics.current_bytes,
            stats.passes,
            stats.resource_acquisitions
        );
        if let Some((held, passes, acquires, peak)) = baseline {
            assert!(stats.shared_owner_bytes < held);
            assert_eq!(stats.passes, passes);
            assert_eq!(stats.resource_acquisitions, acquires);
            assert!(metrics.peak_bytes < peak);
            assert_pixel_buffers_match(reference.as_ref().unwrap(), &pixels);
        } else {
            baseline = Some((
                stats.shared_owner_bytes,
                stats.passes,
                stats.resource_acquisitions,
                metrics.peak_bytes,
            ));
            reference = Some(pixels);
        }
    }
}

#[test]
fn whole_chain_dedup_falls_back_for_nonidentical_chain_or_budget() {
    let fixture = native_three_checkpoint_fixture();
    let full = EffectRegion::from_rect(fixture.output_bounds);
    for (radius, budget) in [(5.0, 128 * 1024 * 1024), (4.0, 60_000)] {
        let (graph, registry) = shared_blur_test_graph(fixture, radius, 1.0, false);
        let mut harness = new_regional_replay_harness(fixture);
        harness.renderer.set_effect_registry(registry);
        harness.renderer.effect_runtime.effect_resources =
            EffectGlResourceCache::with_budget(budget).unwrap();
        let sig = signatures(fixture.scene, None);
        render_root_frame(&mut harness, fixture, &graph, &sig, &full, true).unwrap();
        let pixels = read_diagnostic_pixels(&harness);
        harness.renderer.effect_runtime.shared_capture_dedup = true;
        harness.renderer.effect_runtime.shared_blur_dedup = true;
        harness.renderer.effect_runtime.whole_chain_dedup = true;
        let stats = render_root_frame(&mut harness, fixture, &graph, &sig, &full, true).unwrap();
        assert_eq!(stats.whole_chain_reuses, 0);
        assert_eq!(
            harness
                .renderer
                .effect_runtime
                .effect_resources
                .metrics()
                .checked_out_texture_count,
            0
        );
        assert_pixel_buffers_match(&pixels, &read_diagnostic_pixels(&harness));
    }
}

#[test]
#[ignore = "manual whole-chain headless GPU A/B"]
fn benchmark_whole_chain_dedup_headless() {
    let fixture = native_three_checkpoint_fixture();
    let full = EffectRegion::from_rect(fixture.output_bounds);
    let (graph, registry) = shared_blur_test_graph(fixture, 4.0, 1.0, false);
    let mut frame = 0;
    for enabled in [false, true, true, false] {
        // Fresh pool per phase: old retained scratch must not contaminate
        // the comparison of allocation peaks.
        let mut harness = new_regional_replay_harness(fixture);
        harness.renderer.set_effect_registry(registry.clone());
        harness.renderer.effect_runtime.shared_capture_dedup = true;
        harness.renderer.effect_runtime.shared_blur_dedup = true;
        harness.renderer.effect_runtime.whole_chain_dedup = enabled;
        let sig = signatures(fixture.scene, None);
        println!("chain_bench renderer={}", unsafe {
            harness.gl.get_parameter_string(glow::RENDERER)
        });
        for i in 0..64 {
            frame += 1;
            let trace = effects::EffectExecutionTrace::disabled_for_test().with_frame_context(
                Some(frame),
                None,
                None,
                None,
            );
            harness.renderer.effect_runtime.effect_trace = trace;
            let start = std::time::Instant::now();
            let stats =
                render_root_frame(&mut harness, fixture, &graph, &sig, &full, true).unwrap();
            let host = start.elapsed().as_nanos();
            unsafe {
                harness.gl.finish();
            }
            harness
                .renderer
                .effect_runtime
                .effect_gpu_profiler
                .collect(&harness.gl, &trace);
            assert_eq!(stats.whole_chain_reuses, usize::from(enabled));
            let m = harness.renderer.effect_runtime.effect_resources.metrics();
            println!(
                "chain_bench frame={frame} enabled={enabled} warmup={} host_ns={host} passes={} held_bytes={} pool_peak={} pool_bytes={} acquisitions={} chains={}",
                i < 16,
                stats.passes,
                stats.shared_owner_bytes,
                m.peak_bytes,
                m.current_bytes,
                stats.resource_acquisitions,
                stats.whole_chain_reuses
            );
        }
    }
}

#[test]
fn adaptive_graph_resources_admits_warm_pool_under_tighter_budget() {
    let fixture = native_three_checkpoint_fixture();
    let full = EffectRegion::from_rect(fixture.output_bounds);
    let (graph, registry) = shared_blur_test_graph(fixture, 4.0, 1.0, false);
    let sig = signatures(fixture.scene, None);
    for budget in [80_640, 90_000, 100_000] {
        let mut harness = new_regional_replay_harness(fixture);
        harness.renderer.set_effect_registry(registry.clone());
        harness.renderer.effect_runtime.effect_resources =
            EffectGlResourceCache::with_budget(budget).unwrap();
        render_root_frame(&mut harness, fixture, &graph, &sig, &full, true).unwrap();
        let reference = read_diagnostic_pixels(&harness);
        harness.renderer.effect_runtime.shared_capture_dedup = true;
        harness.renderer.effect_runtime.shared_blur_dedup = true;
        harness.renderer.effect_runtime.whole_chain_dedup = true;
        let baseline = render_root_frame(&mut harness, fixture, &graph, &sig, &full, true).unwrap();
        assert_eq!(baseline.whole_chain_reuses, 0);
        harness.renderer.effect_runtime.adaptive_graph_resources = true;
        for frame in 0..4 {
            let stats =
                render_root_frame(&mut harness, fixture, &graph, &sig, &full, true).unwrap();
            let metrics = harness.renderer.effect_runtime.effect_resources.metrics();
            println!(
                "adaptive_budget={budget} frame={frame} fallback_peak={:?} chains={} passes={} pool={} peak={} evictions={}",
                stats.shared_fallback_peak_bytes,
                stats.whole_chain_reuses,
                stats.passes,
                metrics.current_bytes,
                metrics.peak_bytes,
                metrics.eviction_count
            );
            assert_eq!(stats.whole_chain_reuses, 1);
            assert_eq!(stats.passes, 7);
            assert!(stats.shared_fallback_peak_bytes.unwrap() <= budget);
            assert!(metrics.peak_bytes <= budget);
            assert_eq!(metrics.checked_out_texture_count, 0);
            assert_pixel_buffers_match(&reference, &read_diagnostic_pixels(&harness));
        }
    }
}

#[test]
fn adaptive_graph_resources_respects_non_evictable_leases() {
    let fixture = native_three_checkpoint_fixture();
    let full = EffectRegion::from_rect(fixture.output_bounds);
    let (graph, registry) = shared_blur_test_graph(fixture, 4.0, 1.0, false);
    let mut harness = new_regional_replay_harness(fixture);
    harness.renderer.set_effect_registry(registry);
    let budget = 100_000;
    harness.renderer.effect_runtime.effect_resources =
        EffectGlResourceCache::with_budget(budget).unwrap();
    let sig = signatures(fixture.scene, None);
    render_root_frame(&mut harness, fixture, &graph, &sig, &full, true).unwrap();
    let reference = read_diagnostic_pixels(&harness);
    // Hold an unrelated 32 KiB scratch lease. It cannot be evicted.
    let lease = harness
        .renderer
        .effect_runtime
        .effect_resources
        .acquire(
            &harness.gl,
            crate::egl_renderer::EffectTextureKey::new(
                128,
                64,
                crate::egl_renderer::EffectTextureFormat::Rgba8,
                crate::egl_renderer::EffectTextureFilter::Linear,
                EffectWorkingSpace::OutputEncodedSrgb,
            ),
        )
        .unwrap();
    harness.renderer.effect_runtime.shared_capture_dedup = true;
    harness.renderer.effect_runtime.shared_blur_dedup = true;
    harness.renderer.effect_runtime.whole_chain_dedup = true;
    harness.renderer.effect_runtime.adaptive_graph_resources = true;
    let result = render_root_frame(&mut harness, fixture, &graph, &sig, &full, true).unwrap();
    println!(
        "external lease fallback_peak={:?} chains={}",
        result.shared_fallback_peak_bytes, result.whole_chain_reuses
    );
    assert_eq!(result.whole_chain_reuses, 0);
    assert_pixel_buffers_match(&reference, &read_diagnostic_pixels(&harness));
    harness
        .renderer
        .effect_runtime
        .effect_resources
        .release(lease)
        .unwrap();
    assert_eq!(
        harness
            .renderer
            .effect_runtime
            .effect_resources
            .metrics()
            .checked_out_texture_count,
        0
    );
}

#[test]
#[ignore = "manual adaptive resource scheduling headless GPU A/B"]
fn benchmark_adaptive_graph_resources_headless() {
    let fixture = native_three_checkpoint_fixture();
    let full = EffectRegion::from_rect(fixture.output_bounds);
    let (graph, registry) = shared_blur_test_graph(fixture, 4.0, 1.0, false);
    let mut frame = 0;
    for budget in [90_000, 128 * 1024 * 1024] {
        for adaptive in [false, true, true, false] {
            let mut harness = new_regional_replay_harness(fixture);
            harness.renderer.set_effect_registry(registry.clone());
            harness.renderer.effect_runtime.effect_resources =
                EffectGlResourceCache::with_budget(budget).unwrap();
            let sig = signatures(fixture.scene, None);
            // Start each phase with the same independent-capture pool.
            render_root_frame(&mut harness, fixture, &graph, &sig, &full, true).unwrap();
            harness.renderer.effect_runtime.shared_capture_dedup = true;
            harness.renderer.effect_runtime.shared_blur_dedup = true;
            harness.renderer.effect_runtime.whole_chain_dedup = true;
            harness.renderer.effect_runtime.adaptive_graph_resources = adaptive;
            println!("resource_bench renderer={}", unsafe {
                harness.gl.get_parameter_string(glow::RENDERER)
            });
            for i in 0..64 {
                frame += 1;
                let trace = effects::EffectExecutionTrace::disabled_for_test().with_frame_context(
                    Some(frame),
                    None,
                    None,
                    None,
                );
                harness.renderer.effect_runtime.effect_trace = trace;
                let start = std::time::Instant::now();
                let stats =
                    render_root_frame(&mut harness, fixture, &graph, &sig, &full, true).unwrap();
                let host = start.elapsed().as_nanos();
                unsafe {
                    harness.gl.finish();
                }
                harness
                    .renderer
                    .effect_runtime
                    .effect_gpu_profiler
                    .collect(&harness.gl, &trace);
                let metrics = harness.renderer.effect_runtime.effect_resources.metrics();
                assert_eq!(
                    stats.whole_chain_reuses,
                    usize::from(adaptive || budget > 90_000)
                );
                assert_eq!(metrics.checked_out_texture_count, 0);
                assert!(metrics.peak_bytes <= budget);
                println!(
                    "resource_bench frame={frame} budget={budget} adaptive={adaptive} warmup={} host_ns={host} passes={} chains={} pool_bytes={} peak_bytes={} evictions={} acquisitions={} fallback_peak={:?}",
                    i < 16,
                    stats.passes,
                    stats.whole_chain_reuses,
                    metrics.current_bytes,
                    metrics.peak_bytes,
                    metrics.eviction_count,
                    stats.resource_acquisitions,
                    stats.shared_fallback_peak_bytes
                );
            }
        }
    }
}

// Interleave A, B, A', B' so retaining both final results increases
// the fallback peak, whereas either independent group fits.
fn selective_admission_graph(
    fixture: NativeThreeCheckpointFixture,
) -> (CompiledFrameGraph, EffectRegistry) {
    let mut registry = EffectRegistry::empty();
    let id = EffectProgramId::new(701).unwrap();
    let source = EffectNodeId::new(1).unwrap();
    let blur = EffectNodeId::new(2).unwrap();
    registry
        .insert(
            validate_effect_program(EffectProgram {
                id,
                nodes: vec![
                    EffectNode::source(source, EffectSource::TargetContent),
                    EffectNode::dual_kawase(
                        blur,
                        source,
                        DualKawaseBlurSpec::new(4.0, 2, 1.0).unwrap(),
                    ),
                ],
                output: blur,
                working_space: EffectWorkingSpace::LinearSrgb,
                alpha_mode: EffectAlphaMode::Preserve,
                outsets: oblivion_one::effects::EffectOutsets::ZERO,
                frame_demand: EffectFrameDemand::OnDamage,
                failure_policy: EffectFailurePolicy::Passthrough,
            })
            .unwrap(),
        )
        .unwrap();
    let mut instances = Vec::new();
    for index in 0..4 {
        let mut spec = fixture.effect_a;
        spec.id += index as u64;
        spec.scene_order.phase += index as u8;
        spec.anchor = oblivion_one::compositor::EffectAnchor::AfterSurface(fixture.scene.a_surface);
        spec.target_bounds = if index % 2 == 0 {
            fixture.scene.a_content_bounds
        } else {
            EffectRect::new(8, 8, 64, 48).unwrap()
        };
        instances.push(native_backdrop_effect_instance(spec, id));
    }
    let scene = ResolvedEffectScene::new(1, instances);
    let oblivion_one::effects::FrameExecutionPlan::EffectGraph(graph) =
        oblivion_one::effects::compile_frame_execution_plan(
            &scene,
            &EffectRegion::from_rect(fixture.output_bounds),
            fixture.output_bounds,
            &registry,
        )
        .unwrap()
    else {
        panic!("expected graph");
    };
    (graph, registry)
}

#[test]
fn selective_resource_admission_keeps_independent_groups_under_pressure() {
    let fixture = native_three_checkpoint_fixture();
    let (graph, registry) = selective_admission_graph(fixture);
    let full = EffectRegion::from_rect(fixture.output_bounds);
    let sig = signatures(fixture.scene, None);
    for budget in [60_000, 90_000, 100_000, 110_000, 130_000] {
        let mut harness = new_regional_replay_harness(fixture);
        harness.renderer.set_effect_registry(registry.clone());
        harness.renderer.effect_runtime.effect_resources =
            EffectGlResourceCache::with_budget(budget).unwrap();
        render_root_frame(&mut harness, fixture, &graph, &sig, &full, true).unwrap();
        let reference = read_diagnostic_pixels(&harness);
        harness.renderer.effect_runtime.shared_capture_dedup = true;
        harness.renderer.effect_runtime.shared_blur_dedup = true;
        harness.renderer.effect_runtime.whole_chain_dedup = true;
        harness.renderer.effect_runtime.adaptive_graph_resources = true;
        let baseline = render_root_frame(&mut harness, fixture, &graph, &sig, &full, true).unwrap();
        harness.renderer.effect_runtime.selective_resource_admission = true;
        let stats = render_root_frame(&mut harness, fixture, &graph, &sig, &full, true).unwrap();
        println!(
            "selective budget={budget} baseline_chains={} peak={:?} groups={} admitted={} chains={} selected_bytes={} peak={:?} passes={} pool_peak={}",
            baseline.whole_chain_reuses,
            baseline.shared_fallback_peak_bytes,
            stats.shared_admission_groups,
            stats.shared_admitted_groups,
            stats.whole_chain_reuses,
            stats.shared_admitted_owner_bytes,
            stats.shared_fallback_peak_bytes,
            stats.passes,
            harness
                .renderer
                .effect_runtime
                .effect_resources
                .metrics()
                .peak_bytes
        );
        if budget < 105216 {
            assert_eq!(baseline.whole_chain_reuses, 0);
            assert_eq!(stats.shared_admission_groups, 2);
            let expected = usize::from(budget >= 90_000);
            assert_eq!(stats.shared_admitted_groups, expected);
            assert_eq!(stats.whole_chain_reuses, expected);
            if expected != 0 {
                assert_eq!(stats.shared_admitted_owner_bytes, 24576);
                assert_eq!(stats.shared_fallback_peak_bytes, Some(69376));
            }
        } else {
            assert_eq!(baseline.whole_chain_reuses, 2);
            assert_eq!(stats.whole_chain_reuses, 2);
            assert_eq!(stats.shared_admission_groups, 0);
        }

        assert_eq!(
            harness
                .renderer
                .effect_runtime
                .effect_resources
                .metrics()
                .checked_out_texture_count,
            0
        );
        assert!(
            harness
                .renderer
                .effect_runtime
                .effect_resources
                .metrics()
                .peak_bytes
                <= budget
        );
        assert_pixel_buffers_match(&reference, &read_diagnostic_pixels(&harness));
    }
}

#[test]
#[ignore = "manual selective admission headless GPU A/B"]
fn benchmark_selective_resource_admission_headless() {
    let fixture = native_three_checkpoint_fixture();
    let (graph, registry) = selective_admission_graph(fixture);
    let full = EffectRegion::from_rect(fixture.output_bounds);
    let sig = signatures(fixture.scene, None);
    let mut frame = 0;
    for budget in [90_000, 128 * 1024 * 1024] {
        for selective in [false, true, true, false] {
            let mut harness = new_regional_replay_harness(fixture);
            harness.renderer.set_effect_registry(registry.clone());
            harness.renderer.effect_runtime.effect_resources =
                EffectGlResourceCache::with_budget(budget).unwrap();
            render_root_frame(&mut harness, fixture, &graph, &sig, &full, true).unwrap();
            harness.renderer.effect_runtime.shared_capture_dedup = true;
            harness.renderer.effect_runtime.shared_blur_dedup = true;
            harness.renderer.effect_runtime.whole_chain_dedup = true;
            harness.renderer.effect_runtime.adaptive_graph_resources = true;
            harness.renderer.effect_runtime.selective_resource_admission = selective;
            println!("selective_bench renderer={}", unsafe {
                harness.gl.get_parameter_string(glow::RENDERER)
            });
            for i in 0..64 {
                frame += 1;
                let trace = effects::EffectExecutionTrace::disabled_for_test().with_frame_context(
                    Some(frame),
                    None,
                    None,
                    None,
                );
                harness.renderer.effect_runtime.effect_trace = trace;
                let start = std::time::Instant::now();
                let stats =
                    render_root_frame(&mut harness, fixture, &graph, &sig, &full, true).unwrap();
                let host = start.elapsed().as_nanos();
                unsafe {
                    harness.gl.finish();
                }
                harness
                    .renderer
                    .effect_runtime
                    .effect_gpu_profiler
                    .collect(&harness.gl, &trace);
                let m = harness.renderer.effect_runtime.effect_resources.metrics();
                assert_eq!(
                    stats.whole_chain_reuses,
                    if budget > 90_000 {
                        2
                    } else {
                        usize::from(selective)
                    }
                );
                assert_eq!(m.checked_out_texture_count, 0);
                assert!(m.peak_bytes <= budget);
                println!(
                    "selective_bench frame={frame} budget={budget} selective={selective} warmup={} host_ns={host} passes={} acquisitions={} chains={} groups={} admitted={} peak_bytes={} evictions={} fallback_peak={:?}",
                    i < 16,
                    stats.passes,
                    stats.resource_acquisitions,
                    stats.whole_chain_reuses,
                    stats.shared_admission_groups,
                    stats.shared_admitted_groups,
                    m.peak_bytes,
                    m.eviction_count,
                    stats.shared_fallback_peak_bytes
                );
            }
        }
    }
}

#[test]
fn graph_eviction_forecast_preserves_output_and_scope_cleanup() {
    let fixture = native_three_checkpoint_fixture();
    let (graph, registry) = selective_admission_graph(fixture);
    let full = EffectRegion::from_rect(fixture.output_bounds);
    let sig = signatures(fixture.scene, None);
    for budget in [90_000, 128 * 1024 * 1024] {
        let mut harness = new_regional_replay_harness(fixture);
        harness.renderer.set_effect_registry(registry.clone());
        harness.renderer.effect_runtime.effect_resources =
            EffectGlResourceCache::with_budget(budget).unwrap();
        render_root_frame(&mut harness, fixture, &graph, &sig, &full, true).unwrap();
        let reference = read_diagnostic_pixels(&harness);
        harness.renderer.effect_runtime.shared_capture_dedup = true;
        harness.renderer.effect_runtime.shared_blur_dedup = true;
        harness.renderer.effect_runtime.whole_chain_dedup = true;
        harness.renderer.effect_runtime.adaptive_graph_resources = true;
        harness.renderer.effect_runtime.selective_resource_admission = true;
        harness.renderer.effect_runtime.graph_eviction_forecast = true;
        for i in 0..8 {
            harness.renderer.effect_runtime.cost_aware_eviction = i >= 4;
            let stats =
                render_root_frame(&mut harness, fixture, &graph, &sig, &full, true).unwrap();
            let cache = &harness.renderer.effect_runtime.effect_resources;
            assert_eq!(stats.graph_eviction_forecast_active, budget == 90_000);
            assert_eq!(
                stats.whole_chain_reuses,
                if budget == 90_000 { 1 } else { 2 }
            );
            assert!(!cache.has_graph_eviction_forecast());
            assert_eq!(cache.metrics().checked_out_texture_count, 0);
            assert!(cache.metrics().peak_bytes <= budget);
            assert_pixel_buffers_match(&reference, &read_diagnostic_pixels(&harness));
        }
    }
}

#[test]
#[ignore = "manual graph eviction forecast headless GPU A/B"]
fn benchmark_graph_eviction_forecast_headless() {
    let fixture = native_three_checkpoint_fixture();
    let (graph, registry) = selective_admission_graph(fixture);
    let full = EffectRegion::from_rect(fixture.output_bounds);
    let sig = signatures(fixture.scene, None);
    let mut frame = 0;
    for budget in [90_000, 128 * 1024 * 1024] {
        for forecast in [false, true, true, false] {
            let mut harness = new_regional_replay_harness(fixture);
            harness.renderer.set_effect_registry(registry.clone());
            harness.renderer.effect_runtime.effect_resources =
                EffectGlResourceCache::with_budget(budget).unwrap();
            render_root_frame(&mut harness, fixture, &graph, &sig, &full, true).unwrap();
            harness.renderer.effect_runtime.shared_capture_dedup = true;
            harness.renderer.effect_runtime.shared_blur_dedup = true;
            harness.renderer.effect_runtime.whole_chain_dedup = true;
            harness.renderer.effect_runtime.adaptive_graph_resources = true;
            harness.renderer.effect_runtime.selective_resource_admission = true;
            harness.renderer.effect_runtime.graph_eviction_forecast = forecast;
            println!("eviction_bench renderer={}", unsafe {
                harness.gl.get_parameter_string(glow::RENDERER)
            });
            for i in 0..64 {
                frame += 1;
                let trace = effects::EffectExecutionTrace::disabled_for_test().with_frame_context(
                    Some(frame),
                    None,
                    None,
                    None,
                );
                harness.renderer.effect_runtime.effect_trace = trace;
                let start = std::time::Instant::now();
                let stats =
                    render_root_frame(&mut harness, fixture, &graph, &sig, &full, true).unwrap();
                let host = start.elapsed().as_nanos();
                unsafe {
                    harness.gl.finish();
                }
                harness
                    .renderer
                    .effect_runtime
                    .effect_gpu_profiler
                    .collect(&harness.gl, &trace);
                let cache = &harness.renderer.effect_runtime.effect_resources;
                let m = cache.metrics();
                assert_eq!(
                    stats.whole_chain_reuses,
                    if budget == 90_000 { 1 } else { 2 }
                );
                assert_eq!(m.checked_out_texture_count, 0);
                assert!(!cache.has_graph_eviction_forecast());
                assert!(m.peak_bytes <= budget);
                println!(
                    "eviction_bench frame={frame} budget={budget} forecast={forecast} warmup={} host_ns={host} passes={} acquisitions={} chains={} peak_bytes={} evictions={} allocations={} reuse={} active={}",
                    i < 16,
                    stats.passes,
                    stats.resource_acquisitions,
                    stats.whole_chain_reuses,
                    m.peak_bytes,
                    m.eviction_count,
                    m.allocation_count,
                    m.reuse_count,
                    stats.graph_eviction_forecast_active
                );
            }
        }
    }
}

#[test]
#[ignore = "manual cost-aware eviction headless GPU A/B"]
fn benchmark_cost_aware_eviction_headless() {
    let fixture = native_three_checkpoint_fixture();
    let (graph, registry) = selective_admission_graph(fixture);
    let full = EffectRegion::from_rect(fixture.output_bounds);
    let sig = signatures(fixture.scene, None);
    let mut frame = 0;
    for budget in [90_000, 128 * 1024 * 1024] {
        for mode in [0, 1, 2, 2, 1, 0] {
            let forecast = mode != 0;
            let mut harness = new_regional_replay_harness(fixture);
            harness.renderer.set_effect_registry(registry.clone());
            harness.renderer.effect_runtime.effect_resources =
                EffectGlResourceCache::with_budget(budget).unwrap();
            render_root_frame(&mut harness, fixture, &graph, &sig, &full, true).unwrap();
            harness.renderer.effect_runtime.shared_capture_dedup = true;
            harness.renderer.effect_runtime.shared_blur_dedup = true;
            harness.renderer.effect_runtime.whole_chain_dedup = true;
            harness.renderer.effect_runtime.adaptive_graph_resources = true;
            harness.renderer.effect_runtime.selective_resource_admission = true;
            harness.renderer.effect_runtime.graph_eviction_forecast = forecast;
            harness.renderer.effect_runtime.cost_aware_eviction = mode == 2;
            println!("cost_evict_bench renderer={}", unsafe {
                harness.gl.get_parameter_string(glow::RENDERER)
            });
            for i in 0..64 {
                frame += 1;
                let trace = effects::EffectExecutionTrace::disabled_for_test().with_frame_context(
                    Some(frame),
                    None,
                    None,
                    None,
                );
                harness.renderer.effect_runtime.effect_trace = trace;
                let start = std::time::Instant::now();
                let stats =
                    render_root_frame(&mut harness, fixture, &graph, &sig, &full, true).unwrap();
                let host = start.elapsed().as_nanos();
                unsafe {
                    harness.gl.finish();
                }
                harness
                    .renderer
                    .effect_runtime
                    .effect_gpu_profiler
                    .collect(&harness.gl, &trace);
                let cache = &harness.renderer.effect_runtime.effect_resources;
                let m = cache.metrics();
                assert_eq!(
                    stats.whole_chain_reuses,
                    if budget == 90_000 { 1 } else { 2 }
                );
                assert_eq!(m.checked_out_texture_count, 0);
                assert!(!cache.has_graph_eviction_forecast());
                assert!(m.peak_bytes <= budget);
                println!(
                    "cost_evict_bench frame={frame} budget={budget} mode={mode} warmup={} host_ns={host} passes={} acquisitions={} chains={} peak_bytes={} evictions={} allocations={} reuse={} active={} formats={:?} evicted_bytes={}",
                    i < 16,
                    stats.passes,
                    stats.resource_acquisitions,
                    stats.whole_chain_reuses,
                    m.peak_bytes,
                    m.eviction_count,
                    m.allocation_count,
                    m.reuse_count,
                    stats.graph_eviction_forecast_active,
                    cache.graph_allocation_formats(),
                    m.scratch_residency.pressure_evicted_estimated_bytes
                );
            }
        }
    }
}

#[test]
#[ignore = "manual GPU completion residency headless GPU A/B"]
fn benchmark_gpu_residency_headless() {
    benchmark_gpu_residency_modes(false);
}

#[test]
#[ignore = "manual P35 opportunity-only residency A/B"]
fn benchmark_opportunity_gpu_residency_headless() {
    benchmark_gpu_residency_modes(true);
}

fn benchmark_gpu_residency_modes(opportunity_comparison: bool) {
    let fixture = native_three_checkpoint_fixture();
    let (graph, registry) = selective_admission_graph(fixture);
    let full = EffectRegion::from_rect(fixture.output_bounds);
    let sig = signatures(fixture.scene, None);
    let mut frame = 0;
    for budget in [90_000, 128 * 1024 * 1024] {
        for enabled in [false, true, true, false] {
            let forecast = true;
            let mut harness = new_regional_replay_harness(fixture);
            harness.renderer.set_effect_registry(registry.clone());
            harness.renderer.effect_runtime.effect_resources =
                EffectGlResourceCache::with_budget(budget).unwrap();
            render_root_frame(&mut harness, fixture, &graph, &sig, &full, true).unwrap();
            harness.renderer.effect_runtime.shared_capture_dedup = true;
            harness.renderer.effect_runtime.shared_blur_dedup = true;
            harness.renderer.effect_runtime.whole_chain_dedup = true;
            harness.renderer.effect_runtime.adaptive_graph_resources = true;
            harness.renderer.effect_runtime.selective_resource_admission = true;
            harness.renderer.effect_runtime.graph_eviction_forecast = forecast;
            harness.renderer.effect_runtime.cost_aware_eviction = true;
            harness.renderer.effect_runtime.gpu_aware_residency = enabled || opportunity_comparison;
            harness.renderer.effect_runtime.opportunity_gpu_residency =
                enabled && opportunity_comparison;
            let reference = read_diagnostic_pixels(&harness);
            println!("residency_bench renderer={}", unsafe {
                harness.gl.get_parameter_string(glow::RENDERER)
            });
            for i in 0..64 {
                frame += 1;
                let trace = effects::EffectExecutionTrace::disabled_for_test().with_frame_context(
                    Some(frame),
                    None,
                    None,
                    None,
                );
                harness.renderer.effect_runtime.effect_trace = trace;
                let start = std::time::Instant::now();
                let stats =
                    render_root_frame(&mut harness, fixture, &graph, &sig, &full, true).unwrap();
                let host = start.elapsed().as_nanos();
                unsafe {
                    harness.gl.finish();
                }
                harness
                    .renderer
                    .effect_runtime
                    .effect_gpu_profiler
                    .collect(&harness.gl, &trace);
                let cache = &harness.renderer.effect_runtime.effect_resources;
                let m = cache.metrics();
                assert_eq!(
                    stats.whole_chain_reuses,
                    if budget == 90_000 { 1 } else { 2 }
                );
                assert_eq!(m.checked_out_texture_count, 0);
                assert!(!cache.has_graph_eviction_forecast());
                assert!(m.peak_bytes <= budget);
                assert!(!cache.gpu_residency_active());
                if i == 63 {
                    assert_pixel_buffers_match(&reference, &read_diagnostic_pixels(&harness));
                }
                if enabled && i > 16 {
                    if opportunity_comparison {
                        assert!(stats.gpu_residency.bypassed_reuses > 0);
                    } else {
                        assert!(stats.gpu_residency.ready_reuses > 0);
                    }
                }
                println!(
                    "residency_bench frame={frame} budget={budget} enabled={enabled} warmup={} host_ns={host} passes={} acquisitions={} chains={} peak_bytes={} evictions={} allocations={} reuse={} active={} formats={:?} evicted_bytes={} ready={} unobserved={} unknown={} preferred={} pending_evictions={} bypassed={} opportunities={}",
                    i < 16,
                    stats.passes,
                    stats.resource_acquisitions,
                    stats.whole_chain_reuses,
                    m.peak_bytes,
                    m.eviction_count,
                    m.allocation_count,
                    m.reuse_count,
                    stats.graph_eviction_forecast_active,
                    cache.graph_allocation_formats(),
                    m.scratch_residency.pressure_evicted_estimated_bytes,
                    stats.gpu_residency.ready_reuses,
                    stats.gpu_residency.unobserved_reuses,
                    stats.gpu_residency.unknown_reuses,
                    stats.gpu_residency.preferred_reuses,
                    stats.gpu_residency.unobserved_evictions,
                    stats.gpu_residency.bypassed_reuses,
                    stats.gpu_residency.choice_opportunities
                );
            }
        }
    }
}

// A real GL case deliberately offering two idle allocations of the same
// exact key. The first is returned within the current graph, the other
// completed in a prior graph. Test-only finish drains existing queries.
#[test]
#[ignore = "requires enabled GPU timestamp profiler"]
fn gpu_residency_real_gl_prefers_completed_texture() {
    gpu_residency_real_gl_preference(false);
}
#[test]
#[ignore = "requires enabled GPU timestamp profiler"]
fn opportunity_gpu_residency_real_gl_prefers_completed_texture() {
    gpu_residency_real_gl_preference(true);
}
fn gpu_residency_real_gl_preference(opportunity_only: bool) {
    use glow::HasContext;
    let fixture = native_three_checkpoint_fixture();
    let mut harness = new_regional_replay_harness(fixture);
    let runtime = &mut harness.renderer.effect_runtime;
    let gl = &harness.gl;
    let key = crate::egl_renderer::EffectTextureKey::new(
        16,
        16,
        crate::egl_renderer::EffectTextureFormat::Rgba8,
        crate::egl_renderer::EffectTextureFilter::Linear,
        EffectWorkingSpace::OutputEncodedSrgb,
    );
    let a = runtime.effect_resources.acquire(gl, key).unwrap();
    let b = runtime.effect_resources.acquire(gl, key).unwrap();
    let scope = runtime
        .effect_gpu_profiler
        .begin_graph(gl, Some(1))
        .expect("enable GPU timing");
    let history = runtime
        .effect_gpu_profiler
        .residency_completion_history()
        .unwrap();
    runtime.effect_resources.begin_gpu_residency_with_policy(
        scope.residency_scope_id(),
        history,
        opportunity_only,
    );
    runtime.effect_resources.bind_render_target(gl, &b).unwrap();
    unsafe {
        gl.disable(glow::SCISSOR_TEST);
        gl.clear_color(1., 0., 0., 1.);
        gl.clear(glow::COLOR_BUFFER_BIT);
    }
    runtime.effect_resources.release(b.clone()).unwrap();
    assert!(runtime.effect_gpu_profiler.end_graph(gl, Some(scope)));
    runtime
        .effect_resources
        .end_gpu_residency(scope.residency_scope_id());
    unsafe {
        gl.finish();
    }
    runtime
        .effect_gpu_profiler
        .collect(gl, &runtime.effect_trace);
    let history = runtime
        .effect_gpu_profiler
        .residency_completion_history()
        .unwrap();
    assert!(history.contains(scope.residency_scope_id()));
    let next = runtime
        .effect_gpu_profiler
        .begin_graph(gl, Some(2))
        .unwrap();
    runtime.effect_resources.begin_gpu_residency_with_policy(
        next.residency_scope_id(),
        history,
        opportunity_only,
    );
    runtime.effect_resources.bind_render_target(gl, &a).unwrap();
    unsafe {
        gl.clear_color(0., 1., 0., 1.);
        gl.clear(glow::COLOR_BUFFER_BIT);
    }
    runtime.effect_resources.release(a.clone()).unwrap();
    let ready = runtime.effect_resources.acquire(gl, key).unwrap();
    assert_eq!(ready.id, b.id);
    let unobserved = runtime.effect_resources.acquire(gl, key).unwrap();
    assert_eq!(unobserved.id, a.id);
    runtime.effect_resources.release(ready).unwrap();
    runtime.effect_resources.release(unobserved).unwrap();
    assert!(runtime.effect_gpu_profiler.end_graph(gl, Some(next)));
    let stats = runtime
        .effect_resources
        .end_gpu_residency(next.residency_scope_id());
    assert_eq!(
        (
            stats.ready_reuses,
            stats.unobserved_reuses + stats.bypassed_reuses,
            stats.preferred_reuses
        ),
        (1, 1, 1)
    );
    if opportunity_only {
        assert_eq!(stats.bypassed_reuses, 1);
        assert_eq!(stats.choice_opportunities, 1);
    }
    assert_eq!(runtime.effect_resources.metrics().allocation_count, 2);
    assert_eq!(
        runtime.effect_resources.metrics().checked_out_texture_count,
        0
    );
    unsafe {
        gl.finish();
    }
    runtime
        .effect_gpu_profiler
        .collect(gl, &runtime.effect_trace);
}

fn adaptive_texture_format_graph(
    fixture: NativeThreeCheckpointFixture,
    scalar: bool,
    levels: u8,
) -> (CompiledFrameGraph, EffectRegistry) {
    adaptive_texture_format_graph_with_instances(fixture, scalar, levels, 1)
}

fn adaptive_texture_format_graph_with_instances(
    fixture: NativeThreeCheckpointFixture,
    scalar: bool,
    levels: u8,
    count: usize,
) -> (CompiledFrameGraph, EffectRegistry) {
    let mut registry = EffectRegistry::empty();
    let id = EffectProgramId::new(801).unwrap();
    let source = EffectNodeId::new(1).unwrap();
    let matrix = EffectNodeId::new(2).unwrap();
    let blur = EffectNodeId::new(3).unwrap();
    let mut spec = oblivion_one::effects::ColorMatrixSpec {
        matrix: [
            0.25, 0.25, 0.25, 0.25, 0.5, 0.5, 0.5, 0.5, 0.125, 0.125, 0.125, 0.125, 0.125, 0.125,
            0.125, 0.125,
        ],
        bias: [0.0001; 4],
    };
    if !scalar {
        spec.matrix[3] = 0.5;
    }
    let mut nodes = vec![
        EffectNode::source(source, EffectSource::TargetContent),
        EffectNode::color_matrix(matrix, source, spec).unwrap(),
    ];
    if levels != 0 {
        nodes.push(EffectNode::dual_kawase(
            blur,
            matrix,
            DualKawaseBlurSpec::new(4., levels, 1.).unwrap(),
        ));
    }
    registry
        .insert(
            validate_effect_program(EffectProgram {
                id,
                nodes,
                output: if levels == 0 { matrix } else { blur },
                working_space: EffectWorkingSpace::LinearSrgb,
                alpha_mode: EffectAlphaMode::Preserve,
                outsets: oblivion_one::effects::EffectOutsets::ZERO,
                frame_demand: EffectFrameDemand::OnDamage,
                failure_policy: EffectFailurePolicy::Passthrough,
            })
            .unwrap(),
        )
        .unwrap();
    let mut spec = fixture.effect_a;
    spec.target_bounds = fixture.scene.a_content_bounds;
    spec.anchor = oblivion_one::compositor::EffectAnchor::AfterSurface(fixture.scene.a_surface);
    let instances = (0..count)
        .map(|index| {
            let mut instance = spec;
            instance.id += index as u64;
            instance.scene_order.phase += index as u8;
            native_backdrop_effect_instance(instance, id)
        })
        .collect();
    let scene = ResolvedEffectScene::new(1, instances);
    let oblivion_one::effects::FrameExecutionPlan::EffectGraph(graph) =
        oblivion_one::effects::compile_frame_execution_plan(
            &scene,
            &EffectRegion::from_rect(fixture.output_bounds),
            fixture.output_bounds,
            &registry,
        )
        .unwrap()
    else {
        panic!("expected graph");
    };
    (graph, registry)
}

fn adaptive_texture_format_pattern(
    harness: &GlesEffectTestHarness,
    fixture: NativeThreeCheckpointFixture,
    seed: u8,
) {
    let rgba = [
        seed / 4,
        seed / 8,
        seed / 16,
        seed,
        3,
        1,
        0,
        19,
        16,
        32,
        11,
        64,
        130,
        43,
        120,
        213,
    ];
    harness.renderer.resources.test_write_surface_rgba(
        &harness.gl,
        fixture.scene.a_surface,
        oblivion_one::compositor::SurfaceDamageRect {
            x: 0,
            y: 0,
            width: 2,
            height: 2,
        },
        &rgba,
    );
}

#[test]
fn adaptive_texture_format_scalar_blur_preserves_pixels_and_pool_budget() {
    let fixture = native_three_checkpoint_fixture();
    let full = EffectRegion::from_rect(fixture.output_bounds);
    let sig = signatures(fixture.scene, None);
    for (scalar, levels) in [(true, 0), (true, 2), (true, 3), (false, 2)] {
        let (graph, registry) = adaptive_texture_format_graph(fixture, scalar, levels);
        let mut baseline: Option<(Vec<u8>, u64, usize)> = None;
        for enabled in [false, true] {
            let mut harness = new_regional_replay_harness(fixture);
            if !harness
                .gl
                .supported_extensions()
                .contains("GL_EXT_color_buffer_float")
            {
                eprintln!("R16F renderable capability unavailable; skipping positive GL case");
                return;
            }
            harness.renderer.set_effect_registry(registry.clone());
            harness.renderer.effect_runtime.adaptive_texture_formats = enabled;
            harness
                .renderer
                .effect_runtime
                .canonical_blur_semantics_policy = effects::CanonicalBlurSemanticsPolicy::Canonical;
            adaptive_texture_format_pattern(&harness, fixture, 127);
            let stats =
                render_root_frame(&mut harness, fixture, &graph, &sig, &full, true).unwrap();
            let m = harness.renderer.effect_runtime.effect_resources.metrics();
            let pixels = read_diagnostic_pixels(&harness);
            println!(
                "compact scalar={scalar} levels={levels} enabled={enabled} bindings={} saved={} pool_peak={} pool_bytes={} passes={}",
                stats.compact_texture_bindings,
                stats.compact_nominal_bytes_saved,
                m.peak_bytes,
                m.current_bytes,
                stats.passes
            );
            assert_eq!(m.checked_out_texture_count, 0);
            if enabled && scalar {
                assert_eq!(stats.compact_texture_bindings, 1 + usize::from(levels) * 2);
                assert!(stats.compact_nominal_bytes_saved > 0);
            } else {
                assert_eq!(stats.compact_texture_bindings, 0);
            }
            if let Some((expected, peak, passes)) = &baseline {
                assert_pixel_buffers_match(expected, &pixels);
                assert_eq!(*passes, stats.passes);
                if scalar {
                    assert!(m.peak_bytes < *peak);
                }
            } else {
                baseline = Some((pixels, m.peak_bytes, stats.passes));
            }
        }
    }
}

#[test]
fn adaptive_texture_format_rejects_ordinary_color_blur_and_legacy_semantics() {
    let fixture = native_three_checkpoint_fixture();
    let full = EffectRegion::from_rect(fixture.output_bounds);
    let sig = signatures(fixture.scene, None);
    let (graph, registry) = shared_blur_test_graph(fixture, 4.0, 1.0, false);
    let mut harness = new_regional_replay_harness(fixture);
    harness.renderer.set_effect_registry(registry);
    harness.renderer.effect_runtime.adaptive_texture_formats = true;
    let stats = render_root_frame(&mut harness, fixture, &graph, &sig, &full, true).unwrap();
    assert_eq!(stats.compact_texture_bindings, 0);
    let (graph, registry) = adaptive_texture_format_graph(fixture, true, 2);
    harness.renderer.set_effect_registry(registry);
    harness
        .renderer
        .effect_runtime
        .canonical_blur_semantics_policy = effects::CanonicalBlurSemanticsPolicy::Legacy;
    let stats = render_root_frame(&mut harness, fixture, &graph, &sig, &full, true).unwrap();
    assert_eq!(stats.compact_texture_bindings, 0);
}

#[test]
#[ignore = "manual scalar FP16 intermediate headless GPU A/B"]
fn benchmark_adaptive_texture_format_headless() {
    let fixture = native_three_checkpoint_fixture();
    let (graph, registry) = adaptive_texture_format_graph(fixture, true, 3);
    let full = EffectRegion::from_rect(fixture.output_bounds);
    let sig = signatures(fixture.scene, None);
    let mut frame = 0;
    for enabled in [false, true, true, false] {
        let mut harness = new_regional_replay_harness(fixture);
        assert!(
            harness
                .gl
                .supported_extensions()
                .contains("GL_EXT_color_buffer_float")
        );
        harness.renderer.set_effect_registry(registry.clone());
        harness.renderer.effect_runtime.adaptive_texture_formats = enabled;
        adaptive_texture_format_pattern(&harness, fixture, 127);
        println!("format_bench renderer={}", unsafe {
            harness.gl.get_parameter_string(glow::RENDERER)
        });
        for i in 0..64 {
            frame += 1;
            let trace = effects::EffectExecutionTrace::disabled_for_test().with_frame_context(
                Some(frame),
                None,
                None,
                None,
            );
            harness.renderer.effect_runtime.effect_trace = trace;
            let start = std::time::Instant::now();
            let stats =
                render_root_frame(&mut harness, fixture, &graph, &sig, &full, true).unwrap();
            let host = start.elapsed().as_nanos();
            unsafe {
                harness.gl.finish();
            }
            harness
                .renderer
                .effect_runtime
                .effect_gpu_profiler
                .collect(&harness.gl, &trace);
            let m = harness.renderer.effect_runtime.effect_resources.metrics();
            assert_eq!(m.checked_out_texture_count, 0);
            assert_eq!(stats.compact_texture_bindings, if enabled { 7 } else { 0 });
            println!(
                "format_bench frame={frame} enabled={enabled} warmup={} host_ns={host} passes={} bindings={} saved={} peak_bytes={} pool_bytes={} allocations={}",
                i < 16,
                stats.passes,
                stats.compact_texture_bindings,
                stats.compact_nominal_bytes_saved,
                m.peak_bytes,
                m.current_bytes,
                m.allocation_count
            );
        }
    }
}

#[test]
fn adaptive_texture_format_multiple_effects_keep_independent_owners() {
    let fixture = native_three_checkpoint_fixture();
    let (graph, registry) = adaptive_texture_format_graph_with_instances(fixture, true, 2, 2);
    let full = EffectRegion::from_rect(fixture.output_bounds);
    let sig = signatures(fixture.scene, None);
    let mut harness = new_regional_replay_harness(fixture);
    if !harness
        .gl
        .supported_extensions()
        .contains("GL_EXT_color_buffer_float")
    {
        return;
    }
    harness.renderer.set_effect_registry(registry);
    harness.renderer.effect_runtime.shared_capture_dedup = true;
    harness.renderer.effect_runtime.shared_blur_dedup = true;
    harness.renderer.effect_runtime.whole_chain_dedup = true;
    harness.renderer.effect_runtime.adaptive_graph_resources = true;
    harness.renderer.effect_runtime.selective_resource_admission = true;
    harness.renderer.effect_runtime.graph_eviction_forecast = true;
    harness.renderer.effect_runtime.cost_aware_eviction = true;
    adaptive_texture_format_pattern(&harness, fixture, 7);
    let before = render_root_frame(&mut harness, fixture, &graph, &sig, &full, true).unwrap();
    let expected = read_diagnostic_pixels(&harness);
    harness.renderer.effect_runtime.adaptive_texture_formats = true;
    let after = render_root_frame(&mut harness, fixture, &graph, &sig, &full, true).unwrap();
    assert_eq!(after.compact_texture_bindings, 10);
    assert_eq!(before.shared_capture_reuses, after.shared_capture_reuses);
    assert_eq!(before.passes, after.passes);
    assert_eq!(
        harness
            .renderer
            .effect_runtime
            .effect_resources
            .metrics()
            .checked_out_texture_count,
        0
    );
    assert_pixel_buffers_match(&expected, &read_diagnostic_pixels(&harness));
}

#[test]
fn physical_plan_memo_preserves_selective_admission_under_changing_budget() {
    let fixture = native_three_checkpoint_fixture();
    let (graph, registry) = selective_admission_graph(fixture);
    let full = EffectRegion::from_rect(fixture.output_bounds);
    let sig = signatures(fixture.scene, None);
    for budget in [90_000, 128 * 1024 * 1024] {
        let mut harness = new_regional_replay_harness(fixture);
        harness.renderer.set_effect_registry(registry.clone());
        harness.renderer.effect_runtime.effect_resources =
            EffectGlResourceCache::with_budget(budget).unwrap();
        harness.renderer.effect_runtime.shared_capture_dedup = true;
        harness.renderer.effect_runtime.shared_blur_dedup = true;
        harness.renderer.effect_runtime.whole_chain_dedup = true;
        harness.renderer.effect_runtime.adaptive_graph_resources = true;
        harness.renderer.effect_runtime.selective_resource_admission = true;
        let baseline = render_root_frame(&mut harness, fixture, &graph, &sig, &full, true).unwrap();
        let expected = read_diagnostic_pixels(&harness);
        harness.renderer.effect_runtime.physical_plan_memo = true;
        for _ in 0..3 {
            let stats =
                render_root_frame(&mut harness, fixture, &graph, &sig, &full, true).unwrap();
            assert!(stats.physical_plan_memo_hit);
            assert_eq!(stats.whole_chain_reuses, baseline.whole_chain_reuses);
            assert_eq!(
                stats.shared_fallback_peak_bytes,
                baseline.shared_fallback_peak_bytes
            );
            assert_eq!(stats.passes, baseline.passes);
            assert_eq!(
                harness
                    .renderer
                    .effect_runtime
                    .effect_resources
                    .metrics()
                    .checked_out_texture_count,
                0
            );
            assert_pixel_buffers_match(&expected, &read_diagnostic_pixels(&harness));
        }
    }
}

#[test]
fn physical_plan_memo_rechecks_scalar_proof_after_matrix_change() {
    let fixture = native_three_checkpoint_fixture();
    let full = EffectRegion::from_rect(fixture.output_bounds);
    let sig = signatures(fixture.scene, None);
    let mut harness = new_regional_replay_harness(fixture);
    if !harness
        .gl
        .supported_extensions()
        .contains("GL_EXT_color_buffer_float")
    {
        return;
    }
    harness.renderer.effect_runtime.physical_plan_memo = true;
    harness.renderer.effect_runtime.adaptive_texture_formats = true;
    for scalar in [true, true, false, true] {
        let (graph, registry) = adaptive_texture_format_graph(fixture, scalar, 2);
        harness.renderer.set_effect_registry(registry);
        let stats = render_root_frame(&mut harness, fixture, &graph, &sig, &full, true).unwrap();
        assert_eq!(stats.compact_texture_bindings, if scalar { 5 } else { 0 });
        assert_eq!(
            harness
                .renderer
                .effect_runtime
                .effect_resources
                .metrics()
                .checked_out_texture_count,
            0
        );
        let expected = read_diagnostic_pixels(&harness);
        harness.renderer.effect_runtime.physical_plan_memo = false;
        let fresh = render_root_frame(&mut harness, fixture, &graph, &sig, &full, true).unwrap();
        assert_eq!(
            stats.compact_texture_bindings,
            fresh.compact_texture_bindings
        );
        assert_pixel_buffers_match(&expected, &read_diagnostic_pixels(&harness));
        harness.renderer.effect_runtime.physical_plan_memo = true;
    }
}

#[test]
fn incremental_sharing_plan_reuses_static_spans_and_rejects_new_checkpoint_pins() {
    let fixture = native_three_checkpoint_fixture();
    let (graph, _) = shared_blur_test_graph(fixture, 4., 1., false);
    let mut cache = EffectGlResourceCache::with_budget(128 * 1024 * 1024).unwrap();
    let root = graph
        .passes
        .iter()
        .position(|p| p.kind == RenderPassKind::SurfaceCapture)
        .unwrap();
    let root_id = graph.passes[root].id;
    let (plan, hit) = cache.physical_resource_plan(&graph, true);
    assert!(!hit);
    let plan = plan.unwrap();
    let (topology, hit) = plan.sharing_topology(&graph);
    assert!(!hit);
    assert_eq!(topology.chain(root).unwrap().len(), 5);
    assert_eq!(topology.position(root_id), Some(root));
    assert!(plan.sharing_topology(&graph).1);
    let mut damage = graph.clone();
    damage.passes[root].damage = EffectRegion::empty();
    let (next, hit) = cache.physical_resource_plan(&damage, true);
    assert!(hit && std::sync::Arc::ptr_eq(&plan, &next.unwrap()));
    // Two nonempty pin sets are distinct, even though P22's old
    // checkpoint_free predicate would have treated them as equivalent.
    let end = graph.passes.len() - 1;
    let mut pinned = graph.clone();
    pinned.passes[end].checkpoint_dependencies.push(root_id);
    let (next, hit) = cache.physical_resource_plan(&pinned, true);
    assert!(!hit);
    assert!(
        next.unwrap()
            .sharing_topology(&pinned)
            .0
            .chain(root)
            .is_none()
    );
    pinned.passes[end].checkpoint_dependencies[0] = graph.passes[root + 1].id;
    assert!(!cache.physical_resource_plan(&pinned, true).1);
    let mut moved = graph.clone();
    moved.passes[root + 1].instance = graph.passes.last().unwrap().instance;
    let (next, hit) = cache.physical_resource_plan(&moved, true);
    assert!(!hit);
    assert!(
        next.unwrap()
            .sharing_topology(&moved)
            .0
            .chain(root)
            .is_none()
    );
}

#[test]
fn incremental_sharing_plan_revalidates_radius_source_and_partial_damage() {
    use oblivion_one::effects::{
        EffectDemandPlannerPolicy, plan_effect_execution_demand_with_policy_and_diagnostics,
    };
    let fixture = native_three_checkpoint_fixture();
    let full = EffectRegion::from_rect(fixture.output_bounds);
    let sig = signatures(fixture.scene, None);
    let mut harness = new_regional_replay_harness(fixture);
    harness.renderer.effect_runtime.physical_plan_memo = true;
    harness.renderer.effect_runtime.shared_capture_dedup = true;
    harness.renderer.effect_runtime.shared_blur_dedup = true;
    harness.renderer.effect_runtime.whole_chain_dedup = true;
    for (radius, different, expected) in [
        (4., false, 1),
        (5., false, 0),
        (4., true, 0),
        (4., false, 1),
    ] {
        let (graph, registry) = shared_blur_test_graph_with_damage(
            fixture,
            radius,
            1.,
            different,
            &EffectRegion::empty(),
        );
        harness.renderer.set_effect_registry(registry);
        harness.renderer.effect_runtime.incremental_sharing_plan = false;
        let baseline = render_root_frame(&mut harness, fixture, &graph, &sig, &full, true).unwrap();
        assert_eq!(baseline.whole_chain_reuses, expected);
        let pixels = read_diagnostic_pixels(&harness);
        harness.renderer.effect_runtime.incremental_sharing_plan = true;
        for _ in 0..2 {
            let stats =
                render_root_frame(&mut harness, fixture, &graph, &sig, &full, true).unwrap();
            assert_eq!(stats.whole_chain_reuses, baseline.whole_chain_reuses);
            assert_eq!(stats.shared_blur_reuses, baseline.shared_blur_reuses);
            assert_eq!(stats.shared_capture_reuses, baseline.shared_capture_reuses);
            assert_eq!(stats.shared_owner_bytes, baseline.shared_owner_bytes);
            assert_eq!(stats.passes, baseline.passes);
            assert_pixel_buffers_match(&pixels, &read_diagnostic_pixels(&harness));
        }
        let stats = render_root_frame(&mut harness, fixture, &graph, &sig, &full, true).unwrap();
        assert!(stats.sharing_topology_memo_hit);
        assert_eq!(
            harness
                .renderer
                .effect_runtime
                .effect_resources
                .metrics()
                .checked_out_texture_count,
            0
        );
    }
    let (graph, registry) =
        shared_blur_test_graph_with_damage(fixture, 4., 1., false, &EffectRegion::empty());
    harness.renderer.set_effect_registry(registry);
    let region = diagnostic_region(fixture.repair);
    let (demand, _) = plan_effect_execution_demand_with_policy_and_diagnostics(
        &graph,
        &region,
        false,
        false,
        EffectDemandPlannerPolicy::Regional,
    );
    let selection = effects::select_effect_execution(&graph, &demand);
    let mut reference: Option<Vec<u8>> = None;
    for enabled in [false, true] {
        render_root_frame(&mut harness, fixture, &graph, &sig, &full, true).unwrap();
        harness.renderer.effect_runtime.incremental_sharing_plan = enabled;
        set_current_snapshot(&mut harness.renderer, &sig);
        harness
            .renderer
            .effect_runtime
            .effect_resources
            .begin_checkpoint_frame();
        let stats = effects::execute_effect_graph_with_debug_config(
            &mut harness.renderer,
            &graph,
            OutputFramebufferOrigin::TopLeftScanout,
            &diagnostic_repaint_plan_for_repairs_in_size(
                &[fixture.repair],
                false,
                fixture.output_size,
            ),
            &demand,
            &selection,
            replay_config(),
        )
        .unwrap();
        assert_eq!(stats.whole_chain_reuses, 0);
        assert!(stats.shared_blur_reuses < 4);
        let pixels = read_diagnostic_pixels(&harness);
        if let Some(reference) = &reference {
            assert_pixel_buffers_match(reference, &pixels);
        } else {
            reference = Some(pixels);
        }
    }
}

#[test]
#[ignore = "manual sharing topology headless GPU A/B"]
fn benchmark_incremental_sharing_plan_headless() {
    benchmark_sharing_plan_modes(false);
}
#[test]
#[ignore = "manual P36 unified physical plan A/B"]
fn benchmark_unified_physical_plan_headless() {
    benchmark_sharing_plan_modes(true);
}
fn benchmark_sharing_plan_modes(unified: bool) {
    let fixture = native_three_checkpoint_fixture();
    let (graph, registry) = selective_admission_graph(fixture);
    let full = EffectRegion::from_rect(fixture.output_bounds);
    let sig = signatures(fixture.scene, None);
    let mut frame = 0;
    for enabled in [false, true, true, false] {
        let mut harness = new_regional_replay_harness(fixture);
        harness.renderer.set_effect_registry(registry.clone());
        harness.renderer.effect_runtime.shared_capture_dedup = true;
        harness.renderer.effect_runtime.shared_blur_dedup = true;
        harness.renderer.effect_runtime.whole_chain_dedup = true;
        harness.renderer.effect_runtime.adaptive_graph_resources = true;
        harness.renderer.effect_runtime.selective_resource_admission = true;
        harness.renderer.effect_runtime.physical_plan_memo = true;
        harness.renderer.effect_runtime.incremental_sharing_plan = enabled && !unified;
        harness.renderer.effect_runtime.unified_physical_plan = enabled && unified;
        let mut reference: Option<Vec<u8>> = None;
        for i in 0..64 {
            frame += 1;
            let trace = effects::EffectExecutionTrace::disabled_for_test().with_frame_context(
                Some(frame),
                None,
                None,
                None,
            );
            harness.renderer.effect_runtime.effect_trace = trace;
            let start = std::time::Instant::now();
            let stats =
                render_root_frame(&mut harness, fixture, &graph, &sig, &full, true).unwrap();
            let host = start.elapsed().as_nanos();
            unsafe {
                harness.gl.finish();
            }
            harness
                .renderer
                .effect_runtime
                .effect_gpu_profiler
                .collect(&harness.gl, &trace);
            assert_eq!(stats.whole_chain_reuses, 2);
            assert_eq!(stats.sharing_topology_memo_hit, enabled && i > 0);
            if unified && enabled {
                assert_eq!(stats.physical_plan_memo_hit, i > 0);
            }
            if i == 0 || i == 63 {
                let pixels = read_diagnostic_pixels(&harness);
                if let Some(expected) = reference.as_ref() {
                    assert_pixel_buffers_match(expected, &pixels);
                } else {
                    reference = Some(pixels);
                }
            }
            assert_eq!(
                harness
                    .renderer
                    .effect_runtime
                    .effect_resources
                    .metrics()
                    .checked_out_texture_count,
                0
            );
            println!(
                "sharing_memo_bench frame={frame} enabled={enabled} warmup={} host_ns={host} passes={} chains={} acquisitions={} hit={}",
                i < 16,
                stats.passes,
                stats.whole_chain_reuses,
                stats.resource_acquisitions,
                stats.sharing_topology_memo_hit
            );
        }
    }
}

#[test]
fn incremental_resource_admission_matches_selective_admission_pixels_and_budget() {
    let fixture = native_three_checkpoint_fixture();
    let (graph, registry) = selective_admission_graph(fixture);
    let full = EffectRegion::from_rect(fixture.output_bounds);
    let sig = signatures(fixture.scene, None);
    for budget in [60_000, 90_000, 100_000, 110_000, 128 * 1024 * 1024] {
        let mut harness = new_regional_replay_harness(fixture);
        harness.renderer.set_effect_registry(registry.clone());
        harness.renderer.effect_runtime.effect_resources =
            EffectGlResourceCache::with_budget(budget).unwrap();
        render_root_frame(&mut harness, fixture, &graph, &sig, &full, true).unwrap();
        let expected = read_diagnostic_pixels(&harness);
        harness.renderer.effect_runtime.shared_capture_dedup = true;
        harness.renderer.effect_runtime.shared_blur_dedup = true;
        harness.renderer.effect_runtime.whole_chain_dedup = true;
        harness.renderer.effect_runtime.adaptive_graph_resources = true;
        harness.renderer.effect_runtime.selective_resource_admission = true;
        harness.renderer.effect_runtime.physical_plan_memo = true;
        harness.renderer.effect_runtime.incremental_sharing_plan = true;
        let baseline = render_root_frame(&mut harness, fixture, &graph, &sig, &full, true).unwrap();
        harness
            .renderer
            .effect_runtime
            .incremental_resource_admission = true;
        for _ in 0..3 {
            let stats =
                render_root_frame(&mut harness, fixture, &graph, &sig, &full, true).unwrap();
            assert!(
                !stats.incremental_admission_used,
                "small two-group fixture uses prepared sweep"
            );
            assert_eq!(
                stats.shared_admission_groups,
                baseline.shared_admission_groups
            );
            assert_eq!(
                stats.shared_admitted_groups,
                baseline.shared_admitted_groups
            );
            assert_eq!(
                stats.shared_admitted_owner_bytes,
                baseline.shared_admitted_owner_bytes
            );
            assert_eq!(
                stats.shared_fallback_peak_bytes,
                baseline.shared_fallback_peak_bytes
            );
            assert_eq!(stats.whole_chain_reuses, baseline.whole_chain_reuses);
            assert_eq!(stats.passes, baseline.passes);
            let m = harness.renderer.effect_runtime.effect_resources.metrics();
            assert_eq!(m.checked_out_texture_count, 0);
            assert!(m.peak_bytes <= budget);
            assert_pixel_buffers_match(&expected, &read_diagnostic_pixels(&harness));
        }
    }
}

#[test]
fn adaptive_admission_cost_cold_history_preserves_nominal_selection() {
    let fixture = native_three_checkpoint_fixture();
    let (graph, registry) = selective_admission_graph(fixture);
    let full = EffectRegion::from_rect(fixture.output_bounds);
    let sig = signatures(fixture.scene, None);
    let mut harness = new_regional_replay_harness(fixture);
    harness.renderer.set_effect_registry(registry);
    harness.renderer.effect_runtime.effect_resources =
        EffectGlResourceCache::with_budget(90_000).unwrap();
    harness.renderer.effect_runtime.shared_capture_dedup = true;
    harness.renderer.effect_runtime.shared_blur_dedup = true;
    harness.renderer.effect_runtime.whole_chain_dedup = true;
    harness.renderer.effect_runtime.adaptive_graph_resources = true;
    harness.renderer.effect_runtime.selective_resource_admission = true;
    harness.renderer.effect_runtime.physical_plan_memo = true;
    harness
        .renderer
        .effect_runtime
        .incremental_resource_admission = true;
    let baseline = render_root_frame(&mut harness, fixture, &graph, &sig, &full, true).unwrap();
    let pixels = read_diagnostic_pixels(&harness);
    harness.renderer.effect_runtime.adaptive_admission_cost = true;
    let actual = render_root_frame(&mut harness, fixture, &graph, &sig, &full, true).unwrap();
    assert!(!actual.adaptive_admission_cost_used);
    assert_eq!(
        actual.shared_admitted_owner_bytes,
        baseline.shared_admitted_owner_bytes
    );
    assert_eq!(
        actual.shared_fallback_peak_bytes,
        baseline.shared_fallback_peak_bytes
    );
    assert_eq!(actual.whole_chain_reuses, baseline.whole_chain_reuses);
    assert_eq!(
        harness
            .renderer
            .effect_runtime
            .effect_resources
            .metrics()
            .checked_out_texture_count,
        0
    );
    assert_pixel_buffers_match(&pixels, &read_diagnostic_pixels(&harness));
}

#[test]
#[ignore = "manual P7 calibrated admission headless A/B"]
fn benchmark_adaptive_admission_cost_headless() {
    let fixture = native_three_checkpoint_fixture();
    let (graph, registry) = selective_admission_graph(fixture);
    let full = EffectRegion::from_rect(fixture.output_bounds);
    let sig = signatures(fixture.scene, None);
    let mut frame = 0;
    for enabled in [false, true, true, false] {
        let mut harness = new_regional_replay_harness(fixture);
        harness.renderer.set_effect_registry(registry.clone());
        assert!(
            harness
                .renderer
                .effect_runtime
                .effect_gpu_profiler
                .cost_model_enabled(),
            "enable P7"
        );
        // Train independently executed ordinary passes without tight-pool
        // allocation churn. No exploratory production rendering is added.
        for _ in 0..12 {
            frame += 1;
            let trace = effects::EffectExecutionTrace::disabled_for_test().with_frame_context(
                Some(frame),
                None,
                None,
                None,
            );
            harness.renderer.effect_runtime.effect_trace = trace;
            render_root_frame(&mut harness, fixture, &graph, &sig, &full, true).unwrap();
            unsafe {
                harness.gl.finish();
            }
            harness
                .renderer
                .effect_runtime
                .effect_gpu_profiler
                .collect(&harness.gl, &trace);
        }
        let reference = read_diagnostic_pixels(&harness);
        // Existing cache APIs own GL resources; avoid replacing a nonempty
        // cache without its context-aware teardown.
        harness
            .renderer
            .effect_runtime
            .effect_resources
            .destroy(&harness.gl);
        harness.renderer.effect_runtime.effect_resources =
            EffectGlResourceCache::with_budget(90_000).unwrap();
        harness.renderer.effect_runtime.shared_capture_dedup = true;
        harness.renderer.effect_runtime.shared_blur_dedup = true;
        harness.renderer.effect_runtime.whole_chain_dedup = true;
        harness.renderer.effect_runtime.adaptive_graph_resources = true;
        harness.renderer.effect_runtime.selective_resource_admission = true;
        harness.renderer.effect_runtime.physical_plan_memo = true;
        harness.renderer.effect_runtime.incremental_sharing_plan = true;
        harness
            .renderer
            .effect_runtime
            .incremental_resource_admission = true;
        harness.renderer.effect_runtime.adaptive_admission_cost = enabled;
        let mut calibrated = 0;
        for i in 0..64 {
            frame += 1;
            let trace = effects::EffectExecutionTrace::disabled_for_test().with_frame_context(
                Some(frame),
                None,
                None,
                None,
            );
            harness.renderer.effect_runtime.effect_trace = trace;
            let start = std::time::Instant::now();
            let stats =
                render_root_frame(&mut harness, fixture, &graph, &sig, &full, true).unwrap();
            let host = start.elapsed().as_nanos();
            unsafe {
                harness.gl.finish();
            }
            harness
                .renderer
                .effect_runtime
                .effect_gpu_profiler
                .collect(&harness.gl, &trace);
            let m = harness.renderer.effect_runtime.effect_resources.metrics();
            calibrated += usize::from(stats.adaptive_admission_cost_used);
            assert_eq!(stats.whole_chain_reuses, 1);
            assert!(!stats.incremental_admission_used);
            assert_eq!(m.checked_out_texture_count, 0);
            assert!(m.peak_bytes <= 90_000);
            if i == 63 {
                assert_pixel_buffers_match(&reference, &read_diagnostic_pixels(&harness));
            }
            println!(
                "admission_cost_bench frame={frame} enabled={enabled} warmup={} host_ns={host} calibrated={} owner_bytes={} fallback_peak={:?} passes={} acquisitions={} evictions={} predicted_passes={}",
                i < 16,
                stats.adaptive_admission_cost_used,
                stats.shared_admitted_owner_bytes,
                stats.shared_fallback_peak_bytes,
                stats.passes,
                stats.resource_acquisitions,
                m.eviction_count,
                stats.cost_predicted_passes
            );
        }
        if enabled {
            assert!(calibrated > 0, "trained model never used");
        } else {
            assert_eq!(calibrated, 0);
        }
    }
}

#[test]
#[ignore = "manual capture-aware admission headless A/B"]
fn benchmark_capture_aware_admission_cost_headless() {
    let fixture = native_three_checkpoint_fixture();
    let (graph, registry) = selective_admission_graph(fixture);
    let full = EffectRegion::from_rect(fixture.output_bounds);
    let sig = signatures(fixture.scene, None);
    let mut frame = 0;
    for enabled in [false, true, true, false] {
        let mut harness = new_regional_replay_harness(fixture);
        harness.renderer.set_effect_registry(registry.clone());
        harness.renderer.effect_runtime.capture_aware_admission_cost = true;
        assert!(
            harness
                .renderer
                .effect_runtime
                .effect_gpu_profiler
                .cost_model_enabled(),
            "enable P7"
        );
        // Train independently executed ordinary passes without tight-pool
        // allocation churn. No exploratory production rendering is added.
        for _ in 0..12 {
            frame += 1;
            let trace = effects::EffectExecutionTrace::disabled_for_test().with_frame_context(
                Some(frame),
                None,
                None,
                None,
            );
            harness.renderer.effect_runtime.effect_trace = trace;
            render_root_frame(&mut harness, fixture, &graph, &sig, &full, true).unwrap();
            unsafe {
                harness.gl.finish();
            }
            harness
                .renderer
                .effect_runtime
                .effect_gpu_profiler
                .collect(&harness.gl, &trace);
        }
        let reference = read_diagnostic_pixels(&harness);
        // Existing cache APIs own GL resources; avoid replacing a nonempty
        // cache without its context-aware teardown.
        harness
            .renderer
            .effect_runtime
            .effect_resources
            .destroy(&harness.gl);
        harness.renderer.effect_runtime.effect_resources =
            EffectGlResourceCache::with_budget(90_000).unwrap();
        harness.renderer.effect_runtime.shared_capture_dedup = true;
        harness.renderer.effect_runtime.shared_blur_dedup = true;
        harness.renderer.effect_runtime.whole_chain_dedup = true;
        harness.renderer.effect_runtime.adaptive_graph_resources = true;
        harness.renderer.effect_runtime.selective_resource_admission = true;
        harness.renderer.effect_runtime.physical_plan_memo = true;
        harness.renderer.effect_runtime.incremental_sharing_plan = true;
        harness
            .renderer
            .effect_runtime
            .incremental_resource_admission = true;
        harness.renderer.effect_runtime.adaptive_admission_cost = true;
        harness.renderer.effect_runtime.capture_aware_admission_cost = enabled;
        let mut calibrated = 0;
        for i in 0..64 {
            frame += 1;
            let trace = effects::EffectExecutionTrace::disabled_for_test().with_frame_context(
                Some(frame),
                None,
                None,
                None,
            );
            harness.renderer.effect_runtime.effect_trace = trace;
            let start = std::time::Instant::now();
            let stats =
                render_root_frame(&mut harness, fixture, &graph, &sig, &full, true).unwrap();
            let host = start.elapsed().as_nanos();
            unsafe {
                harness.gl.finish();
            }
            harness
                .renderer
                .effect_runtime
                .effect_gpu_profiler
                .collect(&harness.gl, &trace);
            let m = harness.renderer.effect_runtime.effect_resources.metrics();
            calibrated += usize::from(stats.capture_aware_admission_cost_used);
            assert!(stats.adaptive_admission_cost_used);
            assert_eq!(stats.whole_chain_reuses, 1);
            assert!(!stats.incremental_admission_used);
            assert_eq!(m.checked_out_texture_count, 0);
            assert!(m.peak_bytes <= 90_000);
            if i == 63 {
                assert_pixel_buffers_match(&reference, &read_diagnostic_pixels(&harness));
            }
            println!(
                "capture_admission_bench frame={frame} enabled={enabled} warmup={} host_ns={host} calibrated={} owner_bytes={} fallback_peak={:?} passes={} acquisitions={} evictions={} predicted_passes={}",
                i < 16,
                stats.capture_aware_admission_cost_used,
                stats.shared_admitted_owner_bytes,
                stats.shared_fallback_peak_bytes,
                stats.passes,
                stats.resource_acquisitions,
                m.eviction_count,
                stats.cost_predicted_passes
            );
        }
        if enabled {
            assert!(calibrated > 0, "trained model never used");
        } else {
            assert_eq!(calibrated, 0);
        }
    }
}

#[test]
#[ignore = "manual pressure-aware admission headless A/B/C"]
fn benchmark_pressure_aware_admission_headless() {
    admission_residency_benchmark(&[0, 1, 2, 2, 1, 0]);
}

#[test]
#[ignore = "manual residency-aware allocation forecast A/B"]
fn benchmark_residency_aware_allocation_cost_headless() {
    admission_residency_benchmark(&[2, 3, 3, 2]);
}

#[test]
#[ignore = "manual incremental residency forecast headless A/B"]
fn benchmark_incremental_residency_forecast_headless() {
    admission_residency_benchmark(&[3, 4, 4, 3]);
}

#[test]
#[ignore = "manual decision-relevant residency forecast A/B"]
fn benchmark_lazy_residency_forecast_headless() {
    admission_residency_benchmark(&[4, 5, 5, 4]);
}

#[test]
#[ignore = "manual opportunity-gated calibrated admission A/B"]
fn benchmark_opportunity_admission_cost_headless() {
    admission_residency_benchmark(&[5, 6, 6, 5]);
}

#[test]
#[ignore = "manual policy-faithful residency forecast A/B"]
fn benchmark_policy_residency_forecast_headless() {
    admission_residency_benchmark(&[7, 8, 8, 7]);
}

fn admission_residency_benchmark(modes: &[u8]) {
    let fixture = native_three_checkpoint_fixture();
    let (graph, registry) = selective_admission_graph(fixture);
    let full = EffectRegion::from_rect(fixture.output_bounds);
    let sig = signatures(fixture.scene, None);
    let mut frame = 0;
    for &mode in modes {
        let enabled = mode != 0;
        let mut harness = new_regional_replay_harness(fixture);
        harness.renderer.set_effect_registry(registry.clone());
        harness.renderer.effect_runtime.capture_aware_admission_cost = true;
        assert!(
            harness
                .renderer
                .effect_runtime
                .effect_gpu_profiler
                .cost_model_enabled(),
            "enable P7"
        );
        // Train independently executed ordinary passes without tight-pool
        // allocation churn. No exploratory production rendering is added.
        for _ in 0..12 {
            frame += 1;
            let trace = effects::EffectExecutionTrace::disabled_for_test().with_frame_context(
                Some(frame),
                None,
                None,
                None,
            );
            harness.renderer.effect_runtime.effect_trace = trace;
            render_root_frame(&mut harness, fixture, &graph, &sig, &full, true).unwrap();
            unsafe {
                harness.gl.finish();
            }
            harness
                .renderer
                .effect_runtime
                .effect_gpu_profiler
                .collect(&harness.gl, &trace);
        }
        let reference = read_diagnostic_pixels(&harness);
        // Existing cache APIs own GL resources; avoid replacing a nonempty
        // cache without its context-aware teardown.
        harness
            .renderer
            .effect_runtime
            .effect_resources
            .destroy(&harness.gl);
        harness.renderer.effect_runtime.effect_resources =
            EffectGlResourceCache::with_budget(90_000).unwrap();
        harness.renderer.effect_runtime.shared_capture_dedup = true;
        harness.renderer.effect_runtime.shared_blur_dedup = true;
        harness.renderer.effect_runtime.whole_chain_dedup = true;
        harness.renderer.effect_runtime.adaptive_graph_resources = true;
        harness.renderer.effect_runtime.selective_resource_admission = true;
        harness.renderer.effect_runtime.physical_plan_memo = true;
        harness.renderer.effect_runtime.incremental_sharing_plan = true;
        harness
            .renderer
            .effect_runtime
            .incremental_resource_admission = true;
        harness.renderer.effect_runtime.adaptive_admission_cost = true;
        harness.renderer.effect_runtime.capture_aware_admission_cost = enabled;
        harness.renderer.effect_runtime.pressure_aware_admission = mode >= 2;
        harness.renderer.effect_runtime.residency_aware_admission = mode >= 3;
        harness
            .renderer
            .effect_runtime
            .incremental_residency_forecast = (4..=6).contains(&mode);
        harness.renderer.effect_runtime.lazy_residency_forecast = (5..=6).contains(&mode);
        harness.renderer.effect_runtime.graph_eviction_forecast = mode >= 7;
        harness.renderer.effect_runtime.cost_aware_eviction = mode >= 7;
        harness.renderer.effect_runtime.policy_residency_forecast = mode == 8;
        harness.renderer.effect_runtime.opportunity_admission_cost = mode == 6;
        let mut cost_bypassed = 0;
        let mut bypassed = 0;
        let mut forecasts = 0;
        let mut checked = 0;
        let mut rejected = 0;
        let mut calibrated = 0;
        for i in 0..64 {
            frame += 1;
            let trace = effects::EffectExecutionTrace::disabled_for_test().with_frame_context(
                Some(frame),
                None,
                None,
                None,
            );
            harness.renderer.effect_runtime.effect_trace = trace;
            let before = harness.renderer.effect_runtime.effect_resources.metrics();
            let start = std::time::Instant::now();
            let stats =
                render_root_frame(&mut harness, fixture, &graph, &sig, &full, true).unwrap();
            let host = start.elapsed().as_nanos();
            unsafe {
                harness.gl.finish();
            }
            harness
                .renderer
                .effect_runtime
                .effect_gpu_profiler
                .collect(&harness.gl, &trace);
            let m = harness.renderer.effect_runtime.effect_resources.metrics();
            calibrated += usize::from(stats.capture_aware_admission_cost_used);
            checked += usize::from(stats.pressure_admission_checked);
            rejected += usize::from(stats.pressure_admission_rejected);
            if stats.admission_cost_bypassed {
                cost_bypassed += 1;
                assert_eq!(mode, 6);
                assert!(!stats.adaptive_admission_cost_used);
                assert!(!stats.capture_aware_admission_cost_used);
                assert!(!stats.pressure_admission_checked);
                assert!(stats.residency_admission_forecasts.is_none());
                assert_eq!(stats.shared_admitted_owner_bytes, 24576);
            } else {
                assert!(stats.adaptive_admission_cost_used);
            }
            assert_eq!(stats.whole_chain_reuses, 1);
            assert_eq!(
                stats.incremental_admission_used,
                mode >= 2 && stats.pressure_admission_checked
            );
            assert_eq!(m.checked_out_texture_count, 0);
            assert!(m.peak_bytes <= 90_000);
            if i == 63 {
                assert_pixel_buffers_match(&reference, &read_diagnostic_pixels(&harness));
            }
            if stats.residency_forecast_bypassed {
                bypassed += 1;
                assert!(mode >= 5);
                assert!(stats.pressure_admission_checked);
                assert!(!stats.capture_aware_admission_cost_used);
                assert!(!stats.residency_admission_rejected);
                assert!(stats.residency_admission_forecasts.is_none());
                assert!(stats.residency_shared_prefix.is_none());
            }
            if let Some((base, alternative)) = stats.residency_admission_forecasts {
                forecasts += 1;
                assert_eq!(
                    stats.residency_shared_prefix.is_some(),
                    (4..=6).contains(&mode)
                );
                let chosen = if stats.capture_aware_admission_cost_used {
                    alternative
                } else {
                    base
                };
                println!(
                    "residency_forecast frame={frame} warmup={} base_alloc={} alt_alloc={} base_evict={} alt_evict={} base_bytes={} alt_bytes={} base_host_ns={} alt_host_ns={} chosen_alloc={} chosen_evict={} actual_alloc={} actual_evict={} residency_rejected={} prefix={:?}",
                    i < 16,
                    base.allocations,
                    alternative.allocations,
                    base.evictions,
                    alternative.evictions,
                    base.evicted_bytes,
                    alternative.evicted_bytes,
                    base.recreation_host_ns,
                    alternative.recreation_host_ns,
                    chosen.allocations,
                    chosen.evictions,
                    m.allocation_count - before.allocation_count,
                    m.eviction_count - before.eviction_count,
                    stats.residency_admission_rejected,
                    stats.residency_shared_prefix
                );
            }
            println!(
                "pressure_admission_bench frame={frame} mode={mode} warmup={} host_ns={host} calibrated={} owner_bytes={} fallback_peak={:?} passes={} acquisitions={} evictions={} predicted_passes={} checked={} rejected={} bypassed={} forecast={} cost_bypassed={}",
                i < 16,
                stats.capture_aware_admission_cost_used,
                stats.shared_admitted_owner_bytes,
                stats.shared_fallback_peak_bytes,
                stats.passes,
                stats.resource_acquisitions,
                m.eviction_count,
                stats.cost_predicted_passes,
                stats.pressure_admission_checked,
                stats.pressure_admission_rejected,
                stats.residency_forecast_bypassed,
                stats.residency_admission_forecasts.is_some(),
                stats.admission_cost_bypassed
            );
        }
        if (5..=6).contains(&mode) {
            assert!(bypassed + cost_bypassed > 0);
            assert_eq!(forecasts + bypassed, checked);
        } else if mode >= 3 {
            assert!(forecasts > 0, "eligible residency forecast never produced");
        } else {
            assert_eq!(forecasts, 0);
        }
        if mode >= 2 {
            assert_eq!(checked + cost_bypassed, 64);
            // Clean capture history can legitimately lead both rankings to
            // the same owner set. Do not require a stochastic rejection in
            // a latency benchmark. The deterministic pressure-guard test
            // still requires rejection of higher-pressure alternatives.
            assert!(rejected <= checked);
            println!("pressure_admission_phase mode={mode} checked={checked} rejected={rejected}");
        } else {
            assert_eq!(checked, 0);
            assert_eq!(calibrated, if enabled { 64 } else { 0 });
        }
    }
}

/// Full-stack profile exercise in an isolated context, not the live DRM
/// session. Timing can be enabled externally to cover P7/P12/P20/P25-P30.
#[test]
#[ignore = "manual combined render graph profile qualification"]
fn render_graph_audit_combined_profile() {
    run_render_graph_audit_profile(false);
}

#[test]
#[ignore = "manual qualified render graph profile A/B"]
fn render_graph_audit_qualified_profile() {
    run_render_graph_audit_profile(true);
}

fn run_render_graph_audit_profile(qualified_only: bool) {
    use oblivion_one::effects::{
        EffectDemandPlannerPolicy, plan_effect_execution_demand_with_policy_and_diagnostics,
    };
    let fixture = native_three_checkpoint_fixture();
    let full = EffectRegion::from_rect(fixture.output_bounds);
    let sig = signatures(fixture.scene, None);
    for (scalar, budget) in [
        (false, 60_000),
        (false, 90_000),
        (false, 128 * 1024 * 1024),
        (true, 128 * 1024 * 1024),
    ] {
        let (graph, registry) = if scalar {
            adaptive_texture_format_graph_with_instances(fixture, true, 2, 2)
        } else {
            selective_admission_graph(fixture)
        };
        let mut reference: Option<Vec<u8>> = None;
        for enabled in [false, true] {
            let mut harness = new_regional_replay_harness(fixture);
            harness.renderer.set_effect_registry(registry.clone());
            let rt = &mut harness.renderer.effect_runtime;
            rt.effect_resources = EffectGlResourceCache::with_budget(budget).unwrap();
            rt.regional_replay_capture = enabled;
            rt.adaptive_capture_cost = enabled;
            rt.shared_capture_dedup = enabled;
            rt.shared_blur_dedup = enabled;
            rt.whole_chain_dedup = enabled;
            rt.adaptive_graph_resources = enabled;
            rt.selective_resource_admission = enabled;
            rt.graph_eviction_forecast = enabled;
            rt.cost_aware_eviction = enabled;
            rt.gpu_aware_residency = enabled;
            rt.adaptive_texture_formats = enabled;
            rt.physical_plan_memo = enabled;
            rt.incremental_sharing_plan = enabled;
            rt.incremental_resource_admission = enabled;
            rt.adaptive_admission_cost = enabled;
            rt.capture_aware_admission_cost = enabled;
            rt.pressure_aware_admission = enabled;
            rt.residency_aware_admission = enabled;
            rt.incremental_residency_forecast = enabled;
            rt.lazy_residency_forecast = enabled;
            if qualified_only && enabled {
                rt.apply_qualified_profile_for_test();
            }
            if scalar {
                adaptive_texture_format_pattern(&harness, fixture, 7);
            }
            let policy = if enabled {
                EffectDemandPlannerPolicy::Regional
            } else {
                EffectDemandPlannerPolicy::Legacy
            };
            let (demand, _) = plan_effect_execution_demand_with_policy_and_diagnostics(
                &graph, &full, true, false, policy,
            );
            let selection = effects::select_effect_execution(&graph, &demand);
            let mut last_stats = None;
            for frame in 1..=12 {
                let trace = effects::EffectExecutionTrace::disabled_for_test().with_frame_context(
                    Some(frame),
                    None,
                    None,
                    None,
                );
                harness.renderer.effect_runtime.effect_trace = trace;
                set_current_snapshot(&mut harness.renderer, &sig);
                harness
                    .renderer
                    .effect_runtime
                    .effect_resources
                    .begin_checkpoint_frame();
                let stats = effects::execute_effect_graph_with_debug_config(
                    &mut harness.renderer,
                    &graph,
                    OutputFramebufferOrigin::TopLeftScanout,
                    &diagnostic_repaint_plan_for_repairs_in_size(
                        &[fixture.repair],
                        true,
                        fixture.output_size,
                    ),
                    &demand,
                    &selection,
                    replay_config(),
                )
                .unwrap();
                unsafe {
                    harness.gl.finish();
                }
                harness
                    .renderer
                    .effect_runtime
                    .effect_gpu_profiler
                    .collect(&harness.gl, &trace);
                let metrics = harness.renderer.effect_runtime.effect_resources.metrics();
                assert_eq!(metrics.checked_out_texture_count, 0);
                assert!(metrics.peak_bytes <= budget);
                assert!(
                    !harness
                        .renderer
                        .effect_runtime
                        .effect_resources
                        .gpu_residency_active()
                );
                if enabled && frame > 1 {
                    assert!(stats.physical_plan_memo_hit);
                }
                let pixels = read_diagnostic_pixels(&harness);
                if let Some(expected) = reference.as_ref() {
                    assert_pixel_buffers_match(expected, &pixels);
                } else {
                    reference = Some(pixels);
                }
                last_stats = Some(stats);
            }
            let stats = last_stats.unwrap();
            let cost = harness
                .renderer
                .effect_runtime
                .effect_gpu_profiler
                .cost_model_enabled();
            let physical_cost = harness
                .renderer
                .effect_runtime
                .effect_gpu_profiler
                .physical_cost_formats_enabled();
            if scalar && enabled && cost && !physical_cost {
                assert_eq!(stats.compact_texture_bindings, 0);
            }
            if scalar
                && enabled
                && (!cost || physical_cost)
                && harness
                    .gl
                    .supported_extensions()
                    .contains("GL_EXT_color_buffer_float")
            {
                assert!(stats.compact_texture_bindings > 0);
                if physical_cost {
                    assert!(stats.cost_eligible_passes > 0);
                }
            }
            println!(
                "combined_profile scalar={scalar} budget={budget} enabled={enabled} cost={cost} passes={} shared_chains={} compact={} peak={} calibrated={} pressure_checked={} bypassed={}",
                stats.passes,
                stats.whole_chain_reuses,
                stats.compact_texture_bindings,
                harness
                    .renderer
                    .effect_runtime
                    .effect_resources
                    .metrics()
                    .peak_bytes,
                stats.adaptive_admission_cost_used,
                stats.pressure_admission_checked,
                stats.residency_forecast_bypassed
            );
        }
    }
}

/// Qualification of grouped policies in one executable. The only waits are
/// test-side drains of asynchronous timer queries, outside host timing.
#[test]
#[ignore = "manual release profile qualification; enable GPU timing"]
fn qualify_render_graph_release_profiles() {
    use oblivion_one::effects::{
        EffectDemandPlannerPolicy, plan_effect_execution_demand_with_policy_and_diagnostics,
    };
    let fixture = native_three_checkpoint_fixture();
    let full = EffectRegion::from_rect(fixture.output_bounds);
    let sig = signatures(fixture.scene, None);
    let mut frame = 0u64;
    for (scalar, budget) in [
        (false, 60_000),
        (false, 90_000),
        (false, 128 * 1024 * 1024),
        (true, 128 * 1024 * 1024),
    ] {
        let (graph, registry) = if scalar {
            adaptive_texture_format_graph_with_instances(fixture, true, 2, 2)
        } else {
            selective_admission_graph(fixture)
        };
        let mut reference: Option<Vec<u8>> = None;
        for mode in [0, 1, 2, 3, 3, 2, 1, 0] {
            let mut harness = new_regional_replay_harness(fixture);
            harness.renderer.set_effect_registry(registry.clone());
            let rt = &mut harness.renderer.effect_runtime;
            rt.effect_resources = EffectGlResourceCache::with_budget(budget).unwrap();
            rt.regional_replay_capture = mode >= 1;
            rt.adaptive_capture_cost = mode >= 1;
            rt.shared_capture_dedup = mode >= 1;
            rt.shared_blur_dedup = mode >= 1;
            rt.whole_chain_dedup = mode >= 1;
            rt.adaptive_graph_resources = mode >= 1;
            rt.selective_resource_admission = mode >= 1;
            rt.physical_plan_memo = mode >= 1;
            rt.incremental_sharing_plan = mode >= 1;
            rt.incremental_resource_admission = mode >= 1;
            rt.graph_eviction_forecast = mode >= 2;
            rt.cost_aware_eviction = mode >= 2;
            rt.gpu_aware_residency = mode >= 3;
            rt.adaptive_texture_formats = mode >= 3;
            rt.adaptive_admission_cost = mode >= 3;
            rt.capture_aware_admission_cost = mode >= 3;
            rt.pressure_aware_admission = mode >= 3;
            rt.residency_aware_admission = mode >= 3;
            rt.incremental_residency_forecast = mode >= 3;
            rt.lazy_residency_forecast = mode >= 3;
            let cost = rt.effect_gpu_profiler.cost_model_enabled();
            if scalar {
                adaptive_texture_format_pattern(&harness, fixture, 7);
            }
            let policy = if mode == 0 {
                EffectDemandPlannerPolicy::Legacy
            } else {
                EffectDemandPlannerPolicy::Regional
            };
            println!(
                "release_profile_phase scalar={scalar} budget={budget} mode={mode} cost={cost} renderer={}",
                unsafe { harness.gl.get_parameter_string(glow::RENDERER) }
            );
            for i in 0..64 {
                frame += 1;
                let trace = effects::EffectExecutionTrace::disabled_for_test().with_frame_context(
                    Some(frame),
                    None,
                    None,
                    None,
                );
                harness.renderer.effect_runtime.effect_trace = trace;
                let before = harness.renderer.effect_runtime.effect_resources.metrics();
                let start = std::time::Instant::now();
                let (demand, _) = plan_effect_execution_demand_with_policy_and_diagnostics(
                    &graph, &full, true, false, policy,
                );
                let selection = effects::select_effect_execution(&graph, &demand);
                set_current_snapshot(&mut harness.renderer, &sig);
                harness
                    .renderer
                    .effect_runtime
                    .effect_resources
                    .begin_checkpoint_frame();
                let stats = effects::execute_effect_graph_with_debug_config(
                    &mut harness.renderer,
                    &graph,
                    OutputFramebufferOrigin::TopLeftScanout,
                    &diagnostic_repaint_plan_for_repairs_in_size(
                        &[fixture.repair],
                        true,
                        fixture.output_size,
                    ),
                    &demand,
                    &selection,
                    replay_config(),
                )
                .unwrap();
                let host = start.elapsed().as_nanos();
                unsafe {
                    harness.gl.finish();
                }
                harness
                    .renderer
                    .effect_runtime
                    .effect_gpu_profiler
                    .collect(&harness.gl, &trace);
                let cache = &harness.renderer.effect_runtime.effect_resources;
                let m = cache.metrics();
                assert_eq!(m.checked_out_texture_count, 0);
                assert!(m.peak_bytes <= budget);
                assert!(!cache.gpu_residency_active());
                assert!(!cache.has_graph_eviction_forecast());
                if i == 0 || i == 63 {
                    let pixels = read_diagnostic_pixels(&harness);
                    if let Some(expected) = reference.as_ref() {
                        assert_pixel_buffers_match(expected, &pixels);
                    } else {
                        reference = Some(pixels);
                    }
                }
                println!(
                    "release_profile frame={frame} scalar={scalar} budget={budget} mode={mode} cost={cost} warmup={} host_ns={host} passes={} acquisitions={} allocations={} evictions={} peak={} compact={} chains={} calibrated={} pressure_checked={} bypassed={}",
                    i < 16,
                    stats.passes,
                    stats.resource_acquisitions,
                    m.allocation_count - before.allocation_count,
                    m.eviction_count - before.eviction_count,
                    m.peak_bytes,
                    stats.compact_texture_bindings,
                    stats.whole_chain_reuses,
                    stats.adaptive_admission_cost_used,
                    stats.pressure_admission_checked,
                    stats.residency_forecast_bypassed
                );
            }
        }
    }
}

#[test]
#[ignore = "manual P34 physical cost and sampled timing qualification"]
fn qualify_physical_gpu_cost_sampling_headless() {
    let fixture = native_three_checkpoint_fixture();
    let (graph, registry) = adaptive_texture_format_graph_with_instances(fixture, true, 2, 2);
    let full = EffectRegion::from_rect(fixture.output_bounds);
    let sig = signatures(fixture.scene, None);
    let mut harness = new_regional_replay_harness(fixture);
    harness.renderer.set_effect_registry(registry);
    let rt = &mut harness.renderer.effect_runtime;
    assert!(rt.effect_gpu_profiler.physical_cost_formats_enabled());
    assert!(
        harness
            .gl
            .supported_extensions()
            .contains("GL_EXT_color_buffer_float")
    );
    rt.adaptive_texture_formats = true;
    rt.gpu_aware_residency = false;
    rt.adaptive_admission_cost = false;
    rt.capture_aware_admission_cost = false;
    rt.physical_plan_memo = true;
    let mut reference: Option<Vec<u8>> = None;
    let mut sampled = 0;
    let interval = std::env::var("TYPHON_EFFECT_GPU_SAMPLE_INTERVAL")
        .ok()
        .and_then(|v| v.parse::<u64>().ok())
        .unwrap_or(4);
    for frame in 1..=64u64 {
        let trace = effects::EffectExecutionTrace::disabled_for_test().with_frame_context(
            Some(frame),
            None,
            None,
            None,
        );
        harness.renderer.effect_runtime.effect_trace = trace;
        let start = std::time::Instant::now();
        let stats = render_root_frame(&mut harness, fixture, &graph, &sig, &full, true).unwrap();
        let host = start.elapsed().as_nanos();
        unsafe {
            harness.gl.finish();
        }
        harness
            .renderer
            .effect_runtime
            .effect_gpu_profiler
            .collect(&harness.gl, &trace);
        let metrics = harness.renderer.effect_runtime.effect_resources.metrics();
        assert_eq!(metrics.checked_out_texture_count, 0);
        assert!(stats.compact_texture_bindings > 0);
        let observed = stats.cost_eligible_passes > 0;
        assert_eq!(observed, frame <= 8 || (frame - 8) % interval == 0);
        sampled += usize::from(observed);
        let pixels = read_diagnostic_pixels(&harness);
        if let Some(expected) = reference.as_ref() {
            assert_pixel_buffers_match(expected, &pixels);
        } else {
            reference = Some(pixels);
        }
        println!(
            "p34_sampling frame={frame} interval={interval} host_ns={host} sampled={observed} eligible={} predicted={} compact={} peak={}",
            stats.cost_eligible_passes,
            stats.cost_predicted_passes,
            stats.compact_texture_bindings,
            metrics.peak_bytes
        );
    }
    assert_eq!(sampled, 8 + 56 / interval as usize);
}

#[test]
fn unified_physical_plan_preserves_pixels_and_true_cold_hit_even_without_sharing() {
    let fixture = native_three_checkpoint_fixture();
    let (graph, registry) = selective_admission_graph(fixture);
    let full = EffectRegion::from_rect(fixture.output_bounds);
    let sig = signatures(fixture.scene, None);
    for sharing in [false, true] {
        let mut harness = new_regional_replay_harness(fixture);
        harness.renderer.set_effect_registry(registry.clone());
        let rt = &mut harness.renderer.effect_runtime;
        rt.physical_plan_memo = false;
        rt.shared_capture_dedup = sharing;
        rt.shared_blur_dedup = sharing;
        rt.whole_chain_dedup = sharing;
        rt.adaptive_graph_resources = sharing;
        rt.selective_resource_admission = sharing;
        let baseline = render_root_frame(&mut harness, fixture, &graph, &sig, &full, true).unwrap();
        let expected = read_diagnostic_pixels(&harness);
        harness.renderer.effect_runtime.physical_plan_memo = true;
        harness.renderer.effect_runtime.unified_physical_plan = true;
        for i in 0..3 {
            let stats =
                render_root_frame(&mut harness, fixture, &graph, &sig, &full, true).unwrap();
            assert_eq!(stats.physical_plan_memo_hit, i > 0);
            assert_eq!(stats.sharing_topology_memo_hit, sharing && i > 0);
            assert_eq!(stats.passes, baseline.passes);
            assert_eq!(stats.whole_chain_reuses, baseline.whole_chain_reuses);
            assert_eq!(stats.shared_capture_reuses, baseline.shared_capture_reuses);
            assert_eq!(
                harness
                    .renderer
                    .effect_runtime
                    .effect_resources
                    .metrics()
                    .checked_out_texture_count,
                0
            );
            assert_pixel_buffers_match(&expected, &read_diagnostic_pixels(&harness));
        }
    }
}
