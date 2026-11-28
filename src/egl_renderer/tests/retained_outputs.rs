use super::*;

fn retained_surface_signature(surface_id: u32, generation: u64) -> EglSceneSurfaceSignature {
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

fn retained_signatures(
    scene: NativeThreeCheckpointSceneSpec,
    changed: &[u32],
) -> Vec<EglSceneSurfaceSignature> {
    [
        scene.background_surface,
        scene.a_surface,
        scene.c_surface,
        scene.b_surface,
    ]
    .into_iter()
    .map(|surface_id| {
        retained_surface_signature(
            surface_id,
            if changed.contains(&surface_id) { 2 } else { 1 },
        )
    })
    .collect()
}

/// Renders one frame like the ordinary planner does, optionally letting the
/// retained output cache skip passes. Returns the retained hits.
#[allow(clippy::too_many_arguments)]
fn render_retained_test_frame(
    harness: &mut GlesEffectTestHarness,
    graph: &oblivion_one::effects::CompiledFrameGraph,
    surface_signatures: &[EglSceneSurfaceSignature],
    repair: OutputRect,
    output_size: (u32, u32),
    region: EffectRegion,
    full: bool,
    retained: bool,
    rerun_invalidated: bool,
    scene_damage: Option<EffectRegion>,
) -> (usize, usize) {
    harness.renderer.scene_state.current_scene_damage = scene_damage;
    let config = effects::EffectDebugConfig::new_with_checkpoint_capture_path(
        effects::EffectDebugCaptureMode::Replay,
        effects::EffectDebugKawaseMode::Partial,
        effects::CheckpointCapturePath::FramebufferShaderCopy,
    );
    let snapshot = EglCheckpointSceneCausalSnapshot::new(
        harness.renderer.scene_state.current_size,
        &harness.renderer.scene_state.commands,
        &harness.renderer.scene_state.vertices,
        surface_signatures,
        &harness.renderer.scene_state.presentation_opacities,
        &harness
            .renderer
            .scene_state
            .presentation_visual_group_owners,
    );
    harness
        .renderer
        .scene_state
        .current_checkpoint_scene_causal_snapshot = Some(snapshot);
    harness
        .renderer
        .effect_runtime
        .effect_resources
        .begin_checkpoint_frame();
    let demand = oblivion_one::effects::plan_effect_execution_demand_with_kawase_mode(
        graph, &region, full, false,
    );
    let mut selection = effects::select_effect_execution(graph, &demand);
    let mut hits = 0;
    if retained {
        effects::plan_retained_effect_outputs(
            &harness.renderer.scene_state,
            &mut harness.renderer.effect_runtime,
            graph,
            &demand,
            &mut selection,
            false,
        );
        hits = harness
            .renderer
            .effect_runtime
            .retained_output_plan
            .as_ref()
            .map_or(0, |plan| plan.hits());
    }
    let passes = selection.executed_passes.len();
    effects::execute_effect_graph_with_debug_config(
        &mut harness.renderer,
        graph,
        OutputFramebufferOrigin::TopLeftScanout,
        &diagnostic_repaint_plan_for_repairs_in_size(&[repair], full, output_size),
        &demand,
        &selection,
        config,
    )
    .expect("retained output test frame renders");
    if rerun_invalidated {
        // A lifecycle baseline executes the same graph and selection again in
        // the same frame, possibly after an effect path invalidated the cache.
        harness
            .renderer
            .effect_runtime
            .effect_resources
            .invalidate_checkpoint_capture_contents();
        effects::execute_effect_graph_with_debug_config(
            &mut harness.renderer,
            graph,
            OutputFramebufferOrigin::TopLeftScanout,
            &diagnostic_repaint_plan_for_repairs_in_size(&[repair], full, output_size),
            &demand,
            &selection,
            config,
        )
        .expect("retained output test frame renders again");
    }
    (hits, passes)
}

struct RetainedRun {
    pixels: [Vec<u8>; 3],
    hits: [usize; 3],
    passes: [usize; 3],
    entries_after_first: usize,
}

/// Renders the same three frames as the ordinary planner would. The harness
/// holds the global EGL test lock, so each run owns the GPU alone.
fn run_retained_sequence(retained: bool, rerun_invalidated: bool) -> RetainedRun {
    let fixture = native_three_checkpoint_fixture();
    let full_region = EffectRegion::from_rect(fixture.output_bounds);
    let damage = diagnostic_region(fixture.repair);
    let mut harness = GlesEffectTestHarness::new(fixture.output_size.0, fixture.output_size.1);
    harness.install_texture_backed_output();
    install_native_three_checkpoint_diagnostic_scene(&mut harness, fixture.scene);
    update_diagnostic_background_for_surface(
        &harness,
        fixture.scene.background_surface,
        fixture.repair,
        [30, 50, 70, 255],
    );

    // Frame 1: everything renders and the cache fills.
    let first_graph = compile_native_three_checkpoint_graph(fixture, &full_region);
    let (hits_1, passes_1) = render_retained_test_frame(
        &mut harness,
        &first_graph,
        &retained_signatures(fixture.scene, &[]),
        fixture.repair,
        fixture.output_size,
        full_region.clone(),
        true,
        retained,
        false,
        None,
    );
    let pixels_1 = read_diagnostic_pixels(&harness);
    let (entries_after_first, _) = harness
        .renderer
        .effect_runtime
        .effect_resources
        .retained_effect_output_stats();

    // Frame 2: the topmost surface changes; earlier backdrops do not.
    let second_graph = compile_native_three_checkpoint_graph(fixture, &damage);
    update_diagnostic_background_for_surface(
        &harness,
        fixture.scene.b_surface,
        OutputRect::new(0, 0, 2, 2),
        [236, 28, 42, 255],
    );
    let (hits_2, passes_2) = render_retained_test_frame(
        &mut harness,
        &second_graph,
        &retained_signatures(fixture.scene, &[fixture.scene.b_surface]),
        fixture.repair,
        fixture.output_size,
        damage.clone(),
        false,
        retained,
        rerun_invalidated,
        None,
    );
    let pixels_2 = read_diagnostic_pixels(&harness);

    // Frame 3: the background below every effect changes, so nothing is
    // proven unchanged.
    update_diagnostic_background_for_surface(
        &harness,
        fixture.scene.background_surface,
        fixture.repair,
        [200, 180, 20, 255],
    );
    let (hits_3, passes_3) = render_retained_test_frame(
        &mut harness,
        &second_graph,
        &retained_signatures(
            fixture.scene,
            &[fixture.scene.b_surface, fixture.scene.background_surface],
        ),
        fixture.repair,
        fixture.output_size,
        damage,
        false,
        retained,
        false,
        None,
    );
    let pixels_3 = read_diagnostic_pixels(&harness);
    RetainedRun {
        pixels: [pixels_1, pixels_2, pixels_3],
        hits: [hits_1, hits_2, hits_3],
        passes: [passes_1, passes_2, passes_3],
        entries_after_first,
    }
}

#[test]
fn retained_outputs_match_uncached_pixels_and_fail_closed_on_backdrop_change() {
    let cached = run_retained_sequence(true, false);
    let uncached = run_retained_sequence(false, false);

    assert_eq!(
        cached.hits[0], 0,
        "nothing is retained before the first frame"
    );
    assert!(
        cached.entries_after_first > 0,
        "the first frame retains outputs"
    );
    assert!(
        cached.hits[1] > 0,
        "unchanged backdrops composite from retained outputs"
    );
    assert!(
        cached.passes[1] < uncached.passes[1],
        "retained hits skip passes: cached={:?} uncached={:?}",
        cached.passes,
        uncached.passes
    );
    assert_eq!(
        cached.hits[2], 0,
        "a changed backdrop never reuses retained pixels"
    );
    for frame in 0..3 {
        assert!(
            cached.pixels[frame] == uncached.pixels[frame],
            "frame {} {}",
            frame + 1,
            diagnostic_difference(&cached.pixels[frame], &uncached.pixels[frame])
        );
    }
}

/// The lifecycle baseline runs the main graph twice in one frame, and an
/// effect path may invalidate the caches in between. Hit instances have no
/// capture or blur passes left, so both runs must still composite from the
/// retained pixels instead of an unrendered texture.
#[test]
fn retained_outputs_survive_a_second_execution_in_the_same_frame() {
    let cached = run_retained_sequence(true, true);
    let uncached = run_retained_sequence(false, true);
    assert!(
        cached.hits[1] > 0,
        "unchanged backdrops composite from retained outputs"
    );
    for frame in 0..3 {
        assert!(
            cached.pixels[frame] == uncached.pixels[frame],
            "frame {} {}",
            frame + 1,
            diagnostic_difference(&cached.pixels[frame], &uncached.pixels[frame])
        );
    }
}

/// The three-checkpoint scene on an output wide enough that its far corner
/// lies beyond every effect's sampling footprint.
fn wide_three_checkpoint_fixture() -> NativeThreeCheckpointFixture {
    let mut fixture = native_three_checkpoint_fixture();
    fixture.output_size = (480, 360);
    fixture.output_bounds =
        EffectRect::new(0, 0, 480, 360).expect("wide three-checkpoint output bounds");
    fixture
}

/// A full repaint where only the background surface's pixels change inside
/// `changed`, as when a window below a shell blur scrolls. Returns the second
/// frame's pixels and retained hits.
fn run_surface_content_change(
    retained: bool,
    changed: OutputRect,
) -> (Vec<u8>, usize, oblivion_one::effects::CompiledFrameGraph) {
    run_surface_content_change_with_damage(retained, changed, None)
}

/// [`run_surface_content_change`] with the background surface's own damage
/// known, and the frame's scene damage widened by `damage_above`: damage of
/// content drawn above every effect, which no backdrop samples.
fn run_surface_content_change_with_damage(
    retained: bool,
    changed: OutputRect,
    damage_above: Option<OutputRect>,
) -> (Vec<u8>, usize, oblivion_one::effects::CompiledFrameGraph) {
    run_surface_content_change_with_policy(
        wide_three_checkpoint_fixture(),
        retained,
        changed,
        damage_above,
        false,
    )
}

fn run_surface_content_change_with_policy(
    fixture: NativeThreeCheckpointFixture,
    retained: bool,
    changed: OutputRect,
    damage_above: Option<OutputRect>,
    regional: bool,
) -> (Vec<u8>, usize, oblivion_one::effects::CompiledFrameGraph) {
    let full_region = EffectRegion::from_rect(fixture.output_bounds);
    let full_repair = OutputRect::new(0, 0, fixture.output_size.0, fixture.output_size.1);
    let mut harness = GlesEffectTestHarness::new(fixture.output_size.0, fixture.output_size.1);
    harness.install_texture_backed_output();
    install_native_three_checkpoint_diagnostic_scene(&mut harness, fixture.scene);

    harness.renderer.effect_runtime.regional_retained_damage = regional;
    let first_graph = compile_native_three_checkpoint_graph(fixture, &full_region);
    render_retained_test_frame(
        &mut harness,
        &first_graph,
        &retained_signatures(fixture.scene, &[]),
        full_repair,
        fixture.output_size,
        full_region.clone(),
        true,
        retained,
        false,
        None,
    );

    let surface_damage = diagnostic_region(changed);
    let damage = damage_above.map_or_else(
        || surface_damage.clone(),
        |above| surface_damage.union(&diagnostic_region(above)),
    );
    let second_graph = compile_native_three_checkpoint_graph(fixture, &damage);
    harness.renderer.scene_state.current_surface_damage = damage_above.map(|_| {
        std::iter::once((fixture.scene.background_surface, surface_damage.clone())).collect()
    });
    update_diagnostic_background_for_surface(
        &harness,
        fixture.scene.background_surface,
        changed,
        [236, 28, 42, 255],
    );
    let (hits, _) = render_retained_test_frame(
        &mut harness,
        &second_graph,
        &retained_signatures(fixture.scene, &[fixture.scene.background_surface]),
        full_repair,
        fixture.output_size,
        full_region,
        true,
        retained,
        false,
        Some(damage),
    );
    (read_diagnostic_pixels(&harness), hits, second_graph)
}

#[test]
fn retained_outputs_hit_when_surface_damage_misses_the_sampled_region() {
    let fixture = wide_three_checkpoint_fixture();
    let far_corner = OutputRect::new(
        fixture.output_size.0 as i32 - 4,
        fixture.output_size.1 as i32 - 4,
        4,
        4,
    );
    let (cached, hits, graph) = run_surface_content_change(true, far_corner);
    let (uncached, _, _) = run_surface_content_change(false, far_corner);
    let effect_a = graph
        .instances
        .iter()
        .find(|instance| instance.id.get() == fixture.effect_a.id)
        .expect("effect A is compiled");
    assert!(
        !effect_a
            .capture_region
            .intersects(&diagnostic_region(far_corner)),
        "the fixture's far corner must lie outside A's sampled region: {:?}",
        graph
            .instances
            .iter()
            .map(|i| (i.id, i.capture_region.bounding_rect()))
            .collect::<Vec<_>>()
    );
    assert!(
        hits > 0,
        "a backdrop whose sampled pixels saw no damage composites from retained output"
    );
    assert!(
        cached == uncached,
        "{}",
        diagnostic_difference(&cached, &uncached)
    );
}

#[test]
fn retained_outputs_ignore_damage_from_content_above_the_backdrop() {
    let fixture = wide_three_checkpoint_fixture();
    let far_corner = OutputRect::new(
        fixture.output_size.0 as i32 - 4,
        fixture.output_size.1 as i32 - 4,
        4,
        4,
    );
    // Frame damage covers every sampled region, but only the far corner of
    // the background surface below the effects changed.
    let above = Some(fixture.repair);
    let (cached, hits, _) = run_surface_content_change_with_damage(true, far_corner, above);
    let (uncached, _, _) = run_surface_content_change_with_damage(false, far_corner, above);
    assert!(
        hits > 0,
        "damage above the backdrop never invalidates retained output"
    );
    assert!(
        cached == uncached,
        "{}",
        diagnostic_difference(&cached, &uncached)
    );
}

#[test]
fn retained_outputs_keep_unreached_pixels_when_backdrop_content_changes() {
    let fixture = wide_three_checkpoint_fixture();
    let (cached, _, _) =
        run_surface_content_change_with_damage(true, fixture.repair, Some(fixture.repair));
    let (uncached, _, _) =
        run_surface_content_change_with_damage(false, fixture.repair, Some(fixture.repair));
    assert!(
        cached == uncached,
        "{}",
        diagnostic_difference(&cached, &uncached)
    );
}

#[test]
fn retained_outputs_miss_when_surface_damage_reaches_the_sampled_region() {
    let fixture = wide_three_checkpoint_fixture();
    let (cached, hits, _) = run_surface_content_change(true, fixture.repair);
    let (uncached, _, _) = run_surface_content_change(false, fixture.repair);
    assert_eq!(
        hits, 0,
        "damage inside every sampled region never reuses retained pixels"
    );
    assert!(
        cached == uncached,
        "{}",
        diagnostic_difference(&cached, &uncached)
    );
}

#[test]
fn regional_retained_damage_avoids_cascading_misses_and_matches_uncached_pixels() {
    let mut fixture = wide_three_checkpoint_fixture();
    // The declared two-level footprint is 88 px. Keep the capture domains
    // overlapping the preceding composites, but the changed pixels and
    // their expanded influence outside C's sampled domain.
    fixture.effect_c.target_bounds = EffectRect::new(200, 24, 96, 72).unwrap();
    fixture.effect_b.target_bounds = EffectRect::new(380, 32, 96, 72).unwrap();
    let changed = OutputRect::new(4, 32, 2, 2);
    let (legacy, legacy_hits, _) =
        run_surface_content_change_with_policy(fixture, true, changed, Some(fixture.repair), false);
    let (regional, regional_hits, graph) =
        run_surface_content_change_with_policy(fixture, true, changed, Some(fixture.repair), true);
    let (uncached, _, _) =
        run_surface_content_change_with_policy(fixture, false, changed, Some(fixture.repair), true);
    assert!(
        !graph.instances[1].dependencies.is_empty(),
        "C must depend on A"
    );
    assert!(
        !graph.instances[2].dependencies.is_empty(),
        "B must depend on C"
    );
    assert!(
        regional_hits > legacy_hits,
        "regional hits={regional_hits}, legacy hits={legacy_hits}"
    );
    assert_eq!(
        regional,
        uncached,
        "regional vs uncached: {}",
        diagnostic_difference(&regional, &uncached)
    );
    assert_eq!(
        legacy,
        uncached,
        "legacy vs uncached: {}",
        diagnostic_difference(&legacy, &uncached)
    );
}

#[test]
fn regional_retained_damage_updates_overlapping_pixels() {
    let fixture = wide_three_checkpoint_fixture();
    let (cached, _, _) = run_surface_content_change_with_policy(
        fixture,
        true,
        fixture.repair,
        Some(fixture.repair),
        true,
    );
    let (uncached, _, _) = run_surface_content_change_with_policy(
        fixture,
        false,
        fixture.repair,
        Some(fixture.repair),
        true,
    );
    assert_eq!(
        cached,
        uncached,
        "{}",
        diagnostic_difference(&cached, &uncached)
    );
}

fn diagnostic_difference(left: &[u8], right: &[u8]) -> String {
    let differing = left
        .chunks_exact(4)
        .zip(right.chunks_exact(4))
        .filter(|(left, right)| left != right)
        .count();
    format!("differing_pixels={differing}")
}

/// With a shell bar on the shared below-windows backdrop, an ordinary window
/// blur in the same graph is still retained, the shell consumer (which
/// samples the shared texture) never is, and the plan made for the shared
/// graph is never applied to the frame's exact fallback graph.
#[test]
fn window_blur_stays_retained_beside_a_shared_shell_backdrop() {
    let output_bounds = EffectRect::new(0, 0, 320, 240).expect("output bounds");
    let window_group = oblivion_one::compositor::VisualGroupId::new(1).expect("window group");
    let shell_group = oblivion_one::compositor::VisualGroupId::new(2).expect("shell group");
    let program = oblivion_one::effects::builtin_background_material_program_with_passes(
        oblivion_one::material::MaterialConfiguration::default()
            .effective()
            .expect("default material validates"),
        2,
    );
    let program_id = program.program.id;
    let mut registry = oblivion_one::effects::EffectRegistry::empty();
    registry.insert(program).expect("built-in blur registry");
    let instance = |id: u64, surface: u32, bounds: EffectRect, group, scope, reuse| {
        let anchor = oblivion_one::compositor::EffectAnchor::BeforeSurface(surface);
        oblivion_one::compositor::ResolvedEffectInstance {
            stable_backdrop_signature: None,
            composite_opacity: None,
            id: oblivion_one::effects::EffectInstanceId::new(id).expect("non-zero id"),
            program: program_id,
            anchor,
            target_bounds: bounds,
            region: EffectRegion::from_rect(bounds),
            parameter_block: oblivion_one::effects::EffectParameterBlock::default(),
            coverage: None,
            signature: id,
            frame_demand: EffectFrameDemand::OnDamage,
            visual_group: Some(group),
            anchor_scope: scope,
            backdrop_reuse: reuse,
            scene_order: oblivion_one::compositor::EffectSceneOrder::for_anchor(anchor),
        }
    };
    let window_anchor = oblivion_one::compositor::EffectAnchor::BeforeSurface(42);
    let scene = ResolvedEffectScene::new(
        1,
        vec![
            instance(
                1,
                42,
                EffectRect::new(12, 12, 32, 24).expect("window bounds"),
                window_group,
                oblivion_one::compositor::EffectAnchorScope::VisualGroup,
                oblivion_one::compositor::EffectBackdropReuse::Exact,
            ),
            instance(
                2,
                43,
                EffectRect::new(232, 112, 32, 24).expect("shell bounds"),
                shell_group,
                oblivion_one::compositor::EffectAnchorScope::Surface,
                oblivion_one::compositor::EffectBackdropReuse::PrecomputedShellCandidate,
            ),
        ],
    )
    .with_shared_backdrop_point(Some(oblivion_one::compositor::SharedBackdropPoint {
        anchor: window_anchor,
        visual_group: window_group,
        scene_order: oblivion_one::compositor::EffectSceneOrder::for_anchor(window_anchor),
    }));
    let variants = oblivion_one::effects::compile_frame_execution_variants_with_options(
        &scene,
        &EffectRegion::from_rect(output_bounds),
        output_bounds,
        &registry,
        oblivion_one::effects::FrameExecutionCompileOptions::default(),
    )
    .expect("variants compile");
    assert!(variants.precomputed_backdrop.is_some());
    let shared = variants
        .precomputed_graph
        .expect("the shell bar compiles a shared-backdrop graph");
    let oblivion_one::effects::FrameExecutionPlan::EffectGraph(exact) = &variants.exact else {
        panic!("the exact fallback is an effect graph");
    };

    let candidates = |shared_backdrop_unchanged| {
        effects::retained_output_candidates(&shared, shared_backdrop_unchanged)
            .into_iter()
            .map(|candidate| (candidate.instance.get(), candidate.shared_consumer))
            .collect::<Vec<_>>()
    };
    assert_eq!(
        candidates(false),
        vec![(1, false)],
        "only the window blur is a retained candidate while the shared backdrop may change"
    );
    assert_eq!(
        candidates(true),
        vec![(1, false), (2, true)],
        "an unchanged shared backdrop makes its consumer a retained candidate"
    );

    let plan = effects::RetainedOutputPlan::empty_for_graph(&shared);
    assert!(plan.planned_for(&shared));
    assert!(
        !plan.planned_for(exact),
        "a plan for the shared graph must not skip passes of the exact graph"
    );
}
