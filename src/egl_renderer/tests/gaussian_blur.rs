use super::*;

const WIDTH: u32 = 320;
const HEIGHT: u32 = 240;

fn gaussian_scene(rect: EffectRect, sigma: f32) -> (ResolvedEffectScene, EffectRegistry) {
    let source = EffectNodeId::new(1).expect("source id");
    let blur = EffectNodeId::new(2).expect("blur id");
    let program = validate_effect_program(EffectProgram {
        id: EffectProgramId::new(1).expect("program id"),
        nodes: vec![
            EffectNode::source(source, EffectSource::Backdrop),
            EffectNode::gaussian(
                blur,
                source,
                oblivion_one::effects::GaussianBlurSpec::new(sigma).expect("gaussian spec"),
            ),
        ],
        output: blur,
        working_space: EffectWorkingSpace::LinearSrgb,
        alpha_mode: EffectAlphaMode::Opaque,
        outsets: oblivion_one::effects::EffectOutsets::ZERO,
        frame_demand: EffectFrameDemand::OnDamage,
        failure_policy: EffectFailurePolicy::Passthrough,
    })
    .expect("gaussian program validates");
    scene_for_program(rect, program)
}

fn scene_for_program(
    rect: EffectRect,
    program: oblivion_one::effects::ValidatedEffectProgram,
) -> (ResolvedEffectScene, EffectRegistry) {
    let program_id = program.program.id;
    let mut registry = EffectRegistry::empty();
    registry.insert(program).expect("gaussian program inserts");
    let instance = oblivion_one::compositor::ResolvedEffectInstance {
        stable_backdrop_signature: None,
        composite_opacity: None,
        id: oblivion_one::effects::EffectInstanceId::new(1).expect("instance id"),
        program: program_id,
        anchor: oblivion_one::compositor::EffectAnchor::OutputPostProcess,
        target_bounds: rect,
        region: oblivion_one::effects::EffectRegion::from_rect(rect),
        parameter_block: EffectParameterBlock::default(),
        coverage: None,
        signature: 21,
        frame_demand: EffectFrameDemand::OnDamage,
        visual_group: None,
        anchor_scope: oblivion_one::compositor::EffectAnchorScope::VisualGroup,
        backdrop_reuse: oblivion_one::compositor::EffectBackdropReuse::Exact,
        scene_order: oblivion_one::compositor::EffectSceneOrder::for_anchor(
            oblivion_one::compositor::EffectAnchor::OutputPostProcess,
        ),
    };
    (ResolvedEffectScene::new(1, vec![instance]), registry)
}

/// High-contrast strokes plus a hard edge, like text over a flat panel.
fn background_pattern() -> Vec<u8> {
    let mut pixels = Vec::with_capacity((WIDTH * HEIGHT * 4) as usize);
    for y in 0..HEIGHT {
        for x in 0..WIDTH {
            let ink = (x * 7 + y * 13) % 23 < 3 || (x / 5 + y / 3) % 11 == 0 || x > 250;
            let value: u8 = if ink { 16 } else { 236 };
            pixels.extend_from_slice(&[value, value / 2 + 90, value.saturating_sub(20), 255]);
        }
    }
    pixels
}

fn pattern_harness() -> GlesEffectTestHarness {
    let mut harness = GlesEffectTestHarness::new(WIDTH, HEIGHT);
    harness
        .renderer
        .resources
        .test_create_surface_texture(&harness.gl, 7, WIDTH, HEIGHT, Some(&background_pattern()))
        .expect("pattern background texture creates");
    harness.renderer.scene_state.vertices.clear();
    harness.renderer.scene_state.commands.clear();
    push_draw_command(
        &mut harness.renderer.scene_state.vertices,
        &mut harness.renderer.scene_state.commands,
        EglDrawLayer::Surface(7),
        EglRect::new(0.0, 0.0, WIDTH as f32, HEIGHT as f32),
        WIDTH,
        HEIGHT,
        OutputFramebufferOrigin::BottomLeft,
    );
    harness.renderer.scene_state.scene_geometry_dirty = true;
    harness
}

fn gaussian_graph(
    harness: &mut GlesEffectTestHarness,
    rect: EffectRect,
    sigma: f32,
    source_damage: &EffectRegion,
) -> oblivion_one::effects::CompiledFrameGraph {
    let output_bounds = EffectRect::new(0, 0, WIDTH, HEIGHT).expect("output bounds");
    let (scene, registry) = gaussian_scene(rect, sigma);
    harness.renderer.set_effect_registry(registry.clone());
    let plan = oblivion_one::effects::compile_frame_execution_plan(
        &scene,
        source_damage,
        output_bounds,
        &registry,
    )
    .expect("gaussian graph compiles");
    let oblivion_one::effects::FrameExecutionPlan::EffectGraph(graph) = plan else {
        panic!("gaussian blur must compile to an effect graph");
    };
    graph
}

fn run_frame(
    harness: &mut GlesEffectTestHarness,
    graph: &oblivion_one::effects::CompiledFrameGraph,
    repairs: &[OutputRect],
    damage: EffectRegion,
    full: bool,
) {
    execute_diagnostic_frame(
        harness,
        graph,
        &diagnostic_repaint_plan_for_repairs_in_size(repairs, full, (WIDTH, HEIGHT)),
        damage,
        full,
        effects::EffectDebugConfig::new(
            effects::EffectDebugCaptureMode::Replay,
            effects::EffectDebugKawaseMode::Partial,
        ),
    );
}

/// Frame as RGBA8 rows in top-left order.
fn read_frame(harness: &GlesEffectTestHarness) -> Vec<u8> {
    let row_bytes = (WIDTH * 4) as usize;
    read_diagnostic_pixels(harness)
        .chunks_exact(row_bytes)
        .rev()
        .flatten()
        .copied()
        .collect()
}

/// Renders the pattern blurred over `rect` in one full frame.
fn render_gaussian_frame(rect: EffectRect, sigma: f32) -> Vec<u8> {
    let output_bounds = EffectRect::new(0, 0, WIDTH, HEIGHT).expect("output bounds");
    let full = EffectRegion::from_rect(output_bounds);
    let mut harness = pattern_harness();
    let graph = gaussian_graph(&mut harness, rect, sigma, &full);
    run_frame(&mut harness, &graph, &[], full, true);
    read_frame(&harness)
}

fn srgb_to_linear(value: u8) -> f64 {
    let c = f64::from(value) / 255.0;
    if c <= 0.04045 {
        c / 12.92
    } else {
        ((c + 0.055) / 1.055).powf(2.4)
    }
}

fn linear_to_srgb(value: f64) -> u8 {
    let c = value.clamp(0.0, 1.0);
    let encoded = if c <= 0.0031308 {
        c * 12.92
    } else {
        1.055 * c.powf(1.0 / 2.4) - 0.055
    };
    (encoded * 255.0).round() as u8
}

/// Separable Gaussian in linear light with clamp-to-edge borders. `support`
/// is the kernel half-width in pixels.
fn reference_gaussian(source: &[u8], sigma: f64, support: i32) -> Vec<[f64; 3]> {
    let (w, h) = (WIDTH as i32, HEIGHT as i32);
    let weights: Vec<f64> = (-support..=support)
        .map(|k| (-f64::from(k * k) / (2.0 * sigma * sigma)).exp())
        .collect();
    let total: f64 = weights.iter().sum();
    let linear = |x: i32, y: i32, channel: usize| {
        let x = x.clamp(0, w - 1);
        let y = y.clamp(0, h - 1);
        srgb_to_linear(source[((y * w + x) * 4) as usize + channel])
    };
    let mut horizontal = vec![[0.0; 3]; (w * h) as usize];
    for y in 0..h {
        for x in 0..w {
            for channel in 0..3 {
                let mut sum = 0.0;
                for (i, weight) in weights.iter().enumerate() {
                    sum += weight * linear(x + i as i32 - support, y, channel);
                }
                horizontal[(y * w + x) as usize][channel] = sum / total;
            }
        }
    }
    let mut result = vec![[0.0; 3]; (w * h) as usize];
    for y in 0..h {
        for x in 0..w {
            for channel in 0..3 {
                let mut sum = 0.0;
                for (i, weight) in weights.iter().enumerate() {
                    let yy = (y + i as i32 - support).clamp(0, h - 1);
                    sum += weight * horizontal[(yy * w + x) as usize][channel];
                }
                result[(y * w + x) as usize][channel] = sum / total;
            }
        }
    }
    result
}

struct Comparison {
    max_delta: u8,
    mean_delta: f64,
}

fn compare_inside(frame: &[u8], reference: &[[f64; 3]], rect: EffectRect) -> Comparison {
    let mut max_delta = 0u8;
    let mut total = 0u64;
    let mut count = 0u64;
    for y in rect.y..rect.y + rect.height as i32 {
        for x in rect.x..rect.x + rect.width as i32 {
            let index = (y as usize * WIDTH as usize + x as usize) * 4;
            for channel in 0..3 {
                let expected =
                    linear_to_srgb(reference[y as usize * WIDTH as usize + x as usize][channel]);
                let delta = frame[index + channel].abs_diff(expected);
                max_delta = max_delta.max(delta);
                total += u64::from(delta);
                count += 1;
            }
        }
    }
    Comparison {
        max_delta,
        mean_delta: total as f64 / count as f64,
    }
}

/// The kernel texels the shader evaluates, so the reference truncates the
/// same way and the comparison isolates implementation error.
fn shader_support(sigma: f32) -> i32 {
    let spec = oblivion_one::effects::GaussianBlurSpec::new(sigma).expect("gaussian spec");
    oblivion_one::effects::gaussian_kernel_support_texels(spec.reduced_sigma()) as i32
        * (1 << spec.reduction_levels())
}

#[test]
fn narrow_gaussian_matches_a_linear_light_reference_without_reduction() {
    // Sigma 3 needs no reduction: one exact horizontal pass (sRGB decode) and
    // one paired-bilinear vertical pass.
    let rect = EffectRect::new(121, 33, 77, 90).expect("panel");
    let sigma = 3.0_f32;
    let frame = render_gaussian_frame(rect, sigma);
    let reference = reference_gaussian(
        &background_pattern(),
        f64::from(sigma),
        shader_support(sigma),
    );
    let result = compare_inside(&frame, &reference, rect);
    eprintln!(
        "gaussian sigma={sigma} max_delta={} mean_delta={:.3}",
        result.max_delta, result.mean_delta
    );
    assert!(result.max_delta <= 2, "max delta {}", result.max_delta);
    assert!(result.mean_delta <= 0.3, "mean delta {}", result.mean_delta);
}

#[test]
fn wide_gaussians_track_the_true_gaussian_through_reduced_levels() {
    let rect = EffectRect::new(100, 30, 120, 150).expect("panel");
    for sigma in [8.0_f32, 16.0, 32.0] {
        let frame = render_gaussian_frame(rect, sigma);
        let reference = reference_gaussian(
            &background_pattern(),
            f64::from(sigma),
            (3.0 * f64::from(sigma)).ceil() as i32,
        );
        let result = compare_inside(&frame, &reference, rect);
        eprintln!(
            "gaussian sigma={sigma} max_delta={} mean_delta={:.3}",
            result.max_delta, result.mean_delta
        );
        assert!(
            result.max_delta <= 2,
            "sigma {sigma}: max {}",
            result.max_delta
        );
        assert!(
            result.mean_delta <= 1.0,
            "sigma {sigma}: mean {}",
            result.mean_delta
        );
    }
}

#[test]
fn gaussian_leaves_pixels_outside_its_region_untouched() {
    let rect = EffectRect::new(121, 33, 77, 90).expect("panel");
    let frame = render_gaussian_frame(rect, 12.0);
    let background = background_pattern();
    for y in 0..HEIGHT as i32 {
        for x in 0..WIDTH as i32 {
            let inside = x >= rect.x
                && x < rect.x + rect.width as i32
                && y >= rect.y
                && y < rect.y + rect.height as i32;
            if inside {
                continue;
            }
            let index = (y as usize * WIDTH as usize + x as usize) * 4;
            assert_eq!(
                frame[index..index + 3],
                background[index..index + 3],
                "pixel ({x}, {y}) outside the blur region changed"
            );
        }
    }
}

const REPAIR_COLOR: [u8; 4] = [250, 12, 200, 255];

/// A partial repaint must leave the blur exactly where a full repaint of the
/// same content puts it. Pixels near the repair read it through the kernel, so
/// any footprint that falls short leaves them stale.
fn assert_partial_repaint_matches_full(rect: EffectRect, sigma: f32, repair: OutputRect) {
    let output_bounds = EffectRect::new(0, 0, WIDTH, HEIGHT).expect("output bounds");
    let full_region = EffectRegion::from_rect(output_bounds);

    let mut partial = pattern_harness();
    let initial = gaussian_graph(&mut partial, rect, sigma, &full_region);
    run_frame(&mut partial, &initial, &[], full_region.clone(), true);
    update_diagnostic_background_for_surface(&partial, 7, repair, REPAIR_COLOR);
    let source_damage = diagnostic_region(repair);
    let repair_graph = gaussian_graph(&mut partial, rect, sigma, &source_damage);
    assert!(
        repair_graph
            .final_damage
            .subtract(&source_damage)
            .rects()
            .iter()
            .any(|damage| damage.width > 0 && damage.height > 0),
        "the kernel footprint must widen the composite beyond the repair"
    );
    // The compositor repaints the effect's whole output damage, not just the
    // source repair: that is the region the footprint must make correct.
    let repaint: Vec<OutputRect> = repair_graph
        .final_damage
        .rects()
        .iter()
        .map(|damage| OutputRect::new(damage.x, damage.y, damage.width, damage.height))
        .collect();
    run_frame(&mut partial, &repair_graph, &repaint, source_damage, false);
    let partial_frame = read_frame(&partial);
    // One GLES harness at a time: each holds the process-wide EGL test lock.
    drop(partial);

    let mut reference = pattern_harness();
    update_diagnostic_background_for_surface(&reference, 7, repair, REPAIR_COLOR);
    let graph = gaussian_graph(&mut reference, rect, sigma, &full_region);
    run_frame(&mut reference, &graph, &[], full_region, true);
    let full_frame = read_frame(&reference);

    let mut worst = 0u8;
    let mut worst_at = (0, 0);
    for y in rect.y..rect.y + rect.height as i32 {
        for x in rect.x..rect.x + rect.width as i32 {
            let index = (y as usize * WIDTH as usize + x as usize) * 4;
            for channel in 0..3 {
                let delta = partial_frame[index + channel].abs_diff(full_frame[index + channel]);
                if delta > worst {
                    worst = delta;
                    worst_at = (x, y);
                }
            }
        }
    }
    assert!(
        worst <= 1,
        "sigma {sigma}: partial repaint differs from a full repaint by {worst} at {worst_at:?}"
    );
}

#[test]
fn partial_repaint_reaches_exactly_what_the_kernel_reads() {
    let rect = EffectRect::new(100, 30, 120, 150).expect("panel");
    // Interior repair, plus one against the region's top-left corner.
    for sigma in [3.0_f32, 12.0, 30.0] {
        assert_partial_repaint_matches_full(rect, sigma, OutputRect::new(150, 90, 6, 6));
        assert_partial_repaint_matches_full(rect, sigma, OutputRect::new(101, 31, 5, 5));
    }
}

/// The fixed-depth presets a surface gets from `set_blur_kind(gaussian)` run the
/// same chain with the standard deviation the Kawase blur of that level reaches.
#[test]
fn fixed_depth_gaussian_presets_match_a_reference_at_the_kawase_sigma() {
    let rect = EffectRect::new(100, 30, 120, 150).expect("panel");
    let output_bounds = EffectRect::new(0, 0, WIDTH, HEIGHT).expect("output bounds");
    let full = EffectRegion::from_rect(output_bounds);
    for level in [2_u8, 3] {
        let sigma = oblivion_one::effects::builtin_material_blur_sigma(0.8, level);
        let program = oblivion_one::effects::gaussian_blur_program(level);
        let (scene, registry) = scene_for_program(rect, program);
        let mut harness = pattern_harness();
        harness.renderer.set_effect_registry(registry.clone());
        let plan = oblivion_one::effects::compile_frame_execution_plan(
            &scene,
            &full,
            output_bounds,
            &registry,
        )
        .expect("preset graph compiles");
        let oblivion_one::effects::FrameExecutionPlan::EffectGraph(graph) = plan else {
            panic!("a Gaussian preset must compile to an effect graph");
        };
        run_frame(&mut harness, &graph, &[], full.clone(), true);
        let frame = read_frame(&harness);
        drop(harness);
        let reference = reference_gaussian(
            &background_pattern(),
            f64::from(sigma),
            (3.0 * f64::from(sigma)).ceil() as i32,
        );
        let result = compare_inside(&frame, &reference, rect);
        eprintln!(
            "preset level={level} sigma={sigma:.2} max_delta={} mean_delta={:.3}",
            result.max_delta, result.mean_delta
        );
        assert!(
            result.max_delta <= 2,
            "level {level}: max {}",
            result.max_delta
        );
        assert!(
            result.mean_delta <= 1.0,
            "level {level}: mean {}",
            result.mean_delta
        );
    }
}
