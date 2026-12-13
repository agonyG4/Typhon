use super::*;

fn clear_pbuffer(harness: &GlesEffectTestHarness) {
    unsafe {
        harness.gl.disable(glow::SCISSOR_TEST);
        harness.gl.clear_color(0.0, 0.0, 0.0, 0.0);
        harness.gl.clear(glow::COLOR_BUFFER_BIT);
    }
}

#[test]
fn real_gles_scene_clip_and_same_owner_capture_bypass() {
    let mut harness = GlesEffectTestHarness::new(4, 1);
    let pixel = rgba_to_pixel([255, 0, 0, 255]);
    let texture = create_effect_test_texture(&harness.gl, 1, 1, &[255, 0, 0, 255]);
    harness
        .renderer
        .resources
        .test_install_decoration_texture(EglDrawLayer::SolidRgba(pixel), texture);

    let group = oblivion_one::compositor::VisualGroupId::new(1).expect("visual group");
    harness.renderer.scene_state.vertices.clear();
    harness.renderer.scene_state.commands.clear();
    push_draw_command(
        &mut harness.renderer.scene_state.vertices,
        &mut harness.renderer.scene_state.commands,
        EglDrawLayer::SolidRgba(pixel),
        EglRect::new(0.0, 0.0, 4.0, 1.0),
        4,
        1,
        OutputFramebufferOrigin::BottomLeft,
    );
    harness.renderer.scene_state.commands[0].visual_group = Some(group);
    harness.renderer.scene_state.commands[0].presentation_clip =
        Some(EglRect::new(1.0, 0.0, 2.0, 1.0));
    harness
        .renderer
        .scene_state
        .presentation_visual_group_owners
        .insert(group, 7);
    harness.renderer.scene_state.presentation_opacities = vec![1.0];

    clear_pbuffer(&harness);
    harness
        .renderer
        .draw_command_batch_with_visibility_and_range(true, None, false, None, false)
        .expect("clipped scene draw succeeds");
    let clipped = read_effect_test_pixels(&harness.gl, 4, 1);
    assert_effect_test_pixel(&clipped, 4, 0, 0, [0, 0, 0, 0]);
    assert_effect_test_pixel(&clipped, 4, 1, 0, [255, 0, 0, 255]);
    assert_effect_test_pixel(&clipped, 4, 2, 0, [255, 0, 0, 255]);
    assert_effect_test_pixel(&clipped, 4, 3, 0, [0, 0, 0, 0]);

    clear_pbuffer(&harness);
    harness
        .renderer
        .scene_state
        .capture_unclipped_presentation_owner = Some(7);
    harness
        .renderer
        .draw_command_batch_with_visibility_and_range(true, None, false, None, false)
        .expect("same-owner unclipped capture draw succeeds");
    harness
        .renderer
        .scene_state
        .capture_unclipped_presentation_owner = None;
    let captured = read_effect_test_pixels(&harness.gl, 4, 1);
    for x in 0..4 {
        assert_effect_test_pixel(&captured, 4, x, 0, [255, 0, 0, 255]);
    }

    clear_pbuffer(&harness);
    harness
        .renderer
        .scene_state
        .capture_unclipped_presentation_owner = Some(8);
    harness
        .renderer
        .draw_command_batch_with_visibility_and_range(true, None, false, None, false)
        .expect("other-owner capture draw succeeds");
    harness
        .renderer
        .scene_state
        .capture_unclipped_presentation_owner = None;
    let other_owner = read_effect_test_pixels(&harness.gl, 4, 1);
    assert_effect_test_pixel(&other_owner, 4, 0, 0, [0, 0, 0, 0]);
    assert_effect_test_pixel(&other_owner, 4, 1, 0, [255, 0, 0, 255]);
    assert_effect_test_pixel(&other_owner, 4, 2, 0, [255, 0, 0, 255]);
    assert_effect_test_pixel(&other_owner, 4, 3, 0, [0, 0, 0, 0]);

    unsafe { harness.gl.delete_texture(texture) };
}

#[test]
fn real_gles_clip_intersects_frame_damage_scissor() {
    let mut harness = GlesEffectTestHarness::new(4, 1);
    let pixel = rgba_to_pixel([0, 255, 0, 255]);
    let texture = create_effect_test_texture(&harness.gl, 1, 1, &[0, 255, 0, 255]);
    harness
        .renderer
        .resources
        .test_install_decoration_texture(EglDrawLayer::SolidRgba(pixel), texture);
    let group = oblivion_one::compositor::VisualGroupId::new(1).expect("visual group");
    harness.renderer.scene_state.vertices.clear();
    harness.renderer.scene_state.commands.clear();
    push_draw_command(
        &mut harness.renderer.scene_state.vertices,
        &mut harness.renderer.scene_state.commands,
        EglDrawLayer::SolidRgba(pixel),
        EglRect::new(0.0, 0.0, 4.0, 1.0),
        4,
        1,
        OutputFramebufferOrigin::BottomLeft,
    );
    harness.renderer.scene_state.commands[0].visual_group = Some(group);
    harness.renderer.scene_state.commands[0].presentation_clip =
        Some(EglRect::new(1.0, 0.0, 2.0, 1.0));
    harness.renderer.scene_state.presentation_opacities = vec![1.0];

    clear_pbuffer(&harness);
    harness
        .renderer
        .draw_command_batch_with_visibility_and_range(
            true,
            Some(OutputRect::new(2, 0, 2, 1)),
            false,
            None,
            false,
        )
        .expect("damage and Clip scissor draw succeeds");
    let pixels = read_effect_test_pixels(&harness.gl, 4, 1);
    assert_effect_test_pixel(&pixels, 4, 0, 0, [0, 0, 0, 0]);
    assert_effect_test_pixel(&pixels, 4, 1, 0, [0, 0, 0, 0]);
    assert_effect_test_pixel(&pixels, 4, 2, 0, [0, 255, 0, 255]);
    assert_effect_test_pixel(&pixels, 4, 3, 0, [0, 0, 0, 0]);

    unsafe { harness.gl.delete_texture(texture) };
}

#[test]
fn real_gles_scene_batch_reuses_texture_state_and_preserves_opacity() {
    let mut harness = GlesEffectTestHarness::new(4, 1);
    harness.install_texture_backed_output();
    let pixel = rgba_to_pixel([128, 0, 0, 128]);
    let texture = create_effect_test_texture(&harness.gl, 1, 1, &[128, 0, 0, 128]);
    let layer = EglDrawLayer::SolidRgba(pixel);
    harness.renderer.resources.test_install_decoration_texture(layer, texture);
    let scene = &mut harness.renderer.scene_state;
    scene.vertices.clear();
    scene.commands.clear();
    for x in 0..4 {
        push_draw_command(&mut scene.vertices, &mut scene.commands, layer,
            EglRect::new(x as f32, 0.0, 1.0, 1.0), 4, 1, OutputFramebufferOrigin::BottomLeft);
        let command = scene.commands.last_mut().unwrap();
        command.visual_group = oblivion_one::compositor::VisualGroupId::new(1);
        if x == 1 || x == 2 {
            command.opaque_regions.push(command.bounds);
        }
        command.sampling = if x < 2 { SurfaceSampling::ExactNearest } else { SurfaceSampling::ScaledLinear };
    }
    scene.presentation_opacities = vec![1.0, 1.0, 0.5, 0.5];
    scene.scene_region_plan.build(&scene.commands, &[OutputRect::new(0, 0, 4, 1)]);
    clear_pbuffer(&harness);
    harness.renderer.effect_execution_context().draw_scene_region_plan().unwrap();
    let candidate = read_effect_test_pixels(&harness.gl, 4, 1);
    assert_eq!(harness.renderer.scene_state.frame_stats.base_region_texture_binds, 1);
    assert_eq!(harness.renderer.scene_state.frame_stats.base_region_draw_calls, 4);
    // Independent one-command batches must always re-establish state.
    clear_pbuffer(&harness);
    for x in 0..4 {
        harness.renderer.draw_command_batch_with_visibility_and_range(true, None, false, Some((x, x + 1)), false).unwrap();
    }
    let reference = read_effect_test_pixels(&harness.gl, 4, 1);
    assert_eq!(candidate, reference);
    assert_effect_test_pixel(&candidate, 4, 0, 0, [128, 0, 0, 128]);
    assert_effect_test_pixel(&candidate, 4, 1, 0, [128, 0, 0, 255]);
    // Half of a swizzled alpha of 255 can quantize to either adjacent byte.
    assert_eq!(&candidate[8..11], &[64, 0, 0]);
    assert!((127..=128).contains(&candidate[11]));
    assert_effect_test_pixel(&candidate, 4, 3, 0, [64, 0, 0, 64]);
    unsafe { assert_eq!(harness.gl.get_error(), glow::NO_ERROR); harness.gl.delete_texture(texture); }
}

#[test]
fn real_gles_contiguous_scene_batch_preserves_overlapping_alpha_and_reduces_draw_calls() {
    let mut harness = GlesEffectTestHarness::new(4, 1);
    harness.install_texture_backed_output();
    let layer = EglDrawLayer::SolidRgba(rgba_to_pixel([128, 0, 0, 128]));
    let texture = create_effect_test_texture(&harness.gl, 1, 1, &[128, 0, 0, 128]);
    harness.renderer.resources.test_install_decoration_texture(layer, texture);
    let scene = &mut harness.renderer.scene_state;
    for x in [0.0, 1.0] {
        push_draw_command(&mut scene.vertices, &mut scene.commands, layer,
            EglRect::new(x, 0.0, 3.0, 1.0), 4, 1, OutputFramebufferOrigin::BottomLeft);
    }
    scene.presentation_opacities = vec![1.0; 2];
    scene.scene_region_plan.build(&scene.commands, &[OutputRect::new(0, 0, 4, 1)]);
    clear_pbuffer(&harness);
    harness.renderer.effect_execution_context().draw_scene_region_plan().unwrap();
    let candidate = read_effect_test_pixels(&harness.gl, 4, 1);
    assert_eq!(harness.renderer.scene_state.frame_stats.base_region_draw_calls, 1);
    clear_pbuffer(&harness);
    for i in 0..2 {
        harness.renderer.draw_command_batch_with_visibility_and_range(true, None, false, Some((i, i + 1)), false).unwrap();
    }
    let reference = read_effect_test_pixels(&harness.gl, 4, 1);
    assert_eq!(candidate, reference);
    assert_eq!(&candidate[0..4], &[128, 0, 0, 128]);
    assert!(candidate[4] > candidate[0]);
    clear_pbuffer(&harness);
    let before = harness.renderer.scene_state.frame_stats.draw_calls;
    harness.renderer.draw_command_batch_with_visibility_and_range(true, None, false, None, false).unwrap();
    assert_eq!(harness.renderer.scene_state.frame_stats.draw_calls - before, 1);
    assert_eq!(read_effect_test_pixels(&harness.gl, 4, 1), reference);
    unsafe { assert_eq!(harness.gl.get_error(), glow::NO_ERROR); harness.gl.delete_texture(texture); }
}

#[test]
fn real_gles_instanced_damage_matches_independent_scissors() {
    let mut harness = GlesEffectTestHarness::new(8, 2);
    harness.install_texture_backed_output();
    let rgba: Vec<u8> = (0..16).flat_map(|i| [i * 7, 32, 48, 128]).collect();
    let texture = create_effect_test_texture(&harness.gl, 8, 2, &rgba);
    let layer = EglDrawLayer::Surface(99);
    harness.renderer.resources.test_install_surface_texture(99, texture);
    let scene = &mut harness.renderer.scene_state;
    push_draw_command(&mut scene.vertices, &mut scene.commands, layer,
        EglRect::new(0.0, 0.0, 8.0, 2.0), 8, 2, OutputFramebufferOrigin::BottomLeft);
    scene.commands.last_mut().unwrap().sampling = SurfaceSampling::ExactNearest;
    scene.presentation_opacities = vec![1.0];
    let repairs = [OutputRect::new(0, 0, 1, 2), OutputRect::new(3, 0, 2, 1), OutputRect::new(7, 1, 1, 1)];
    scene.scene_region_plan.build(&scene.commands, &repairs);
    let instanced = scene.instanced_region_program.is_some();
    if std::env::var_os("TYPHON_INSTANCED_DAMAGE").is_some_and(|value| value == "1") {
        assert!(instanced, "GLES3 instancing shader must compile");
    }
    clear_pbuffer(&harness);
    harness.renderer.effect_execution_context().draw_scene_region_plan().unwrap();
    let candidate = read_effect_test_pixels(&harness.gl, 8, 2);
    assert_eq!(harness.renderer.scene_state.frame_stats.base_region_draw_calls, if instanced {1} else {3});
    clear_pbuffer(&harness);
    for rect in repairs {
        harness.renderer.draw_command_batch_with_visibility_and_range(true, Some(rect), false, None, false).unwrap();
    }
    harness.renderer.scene_state.set_scene_scissor(&harness.gl, None);
    assert_eq!(candidate, read_effect_test_pixels(&harness.gl, 8, 2));
    unsafe { assert_eq!(harness.gl.get_error(), glow::NO_ERROR); harness.gl.delete_texture(texture); }
}

#[test]
fn real_gles_region_scene_draw_matches_legacy_inside_disjoint_repairs() {
    let mut harness = GlesEffectTestHarness::new(4, 1);
    harness.install_texture_backed_output();
    let red_pixel = rgba_to_pixel([255, 0, 0, 255]);
    let green_pixel = rgba_to_pixel([0, 128, 0, 128]);
    let red_texture = create_effect_test_texture(&harness.gl, 1, 1, &[255, 0, 0, 255]);
    let green_texture = create_effect_test_texture(&harness.gl, 1, 1, &[0, 128, 0, 128]);
    harness
        .renderer
        .resources
        .test_install_decoration_texture(EglDrawLayer::SolidRgba(red_pixel), red_texture);
    harness
        .renderer
        .resources
        .test_install_decoration_texture(EglDrawLayer::SolidRgba(green_pixel), green_texture);
    let scene = &mut harness.renderer.scene_state;
    scene.vertices.clear();
    scene.commands.clear();
    push_draw_command(
        &mut scene.vertices,
        &mut scene.commands,
        EglDrawLayer::SolidRgba(red_pixel),
        EglRect::new(0.0, 0.0, 4.0, 1.0),
        4,
        1,
        OutputFramebufferOrigin::BottomLeft,
    );
    push_draw_command(
        &mut scene.vertices,
        &mut scene.commands,
        EglDrawLayer::SolidRgba(green_pixel),
        EglRect::new(0.0, 0.0, 4.0, 1.0),
        4,
        1,
        OutputFramebufferOrigin::BottomLeft,
    );
    scene.presentation_opacities = vec![1.0; 2];
    let repairs = [OutputRect::new(1, 0, 1, 1), OutputRect::new(2, 0, 1, 1)];
    scene.scene_region_plan.build(&scene.commands, &repairs);
    assert_eq!(scene.scene_region_plan.fallback, None);

    unsafe {
        harness.gl.clear_color(0.0, 0.0, 1.0, 1.0);
        harness.gl.clear(glow::COLOR_BUFFER_BIT);
        harness.gl.enable(glow::SCISSOR_TEST);
        for repair in repairs {
            scene.set_scene_scissor(&harness.gl, Some(repair));
            harness.gl.clear_color(0.0, 0.0, 0.0, 1.0);
            harness.gl.clear(glow::COLOR_BUFFER_BIT);
        }
        harness.gl.disable(glow::SCISSOR_TEST);
    }
    harness
        .renderer
        .effect_execution_context()
        .draw_scene_region_plan()
        .expect("region-native scene draws");
    let candidate = read_effect_test_pixels(&harness.gl, 4, 1);
    assert_eq!(
        harness
            .renderer
            .scene_state
            .frame_stats
            .base_region_texture_binds,
        2
    );
    assert_eq!(
        harness
            .renderer
            .scene_state
            .frame_stats
            .base_region_draw_calls,
        4
    );

    unsafe {
        harness.renderer.establish_ordinary_scene_state();
        harness.gl.clear_color(0.0, 0.0, 0.0, 1.0);
        harness.gl.clear(glow::COLOR_BUFFER_BIT);
    }
    harness
        .renderer
        .draw_command_batch(true, None)
        .expect("legacy full-current reference draws");
    let reference = read_effect_test_pixels(&harness.gl, 4, 1);
    for x in 1..=2 {
        let offset = x as usize * 4;
        assert_eq!(
            &candidate[offset..offset + 4],
            &reference[offset..offset + 4],
            "candidate output differs from the legacy full-current reference at x={x}"
        );
    }
    assert_effect_test_pixel(&candidate, 4, 0, 0, [0, 0, 255, 255]);
    assert_effect_test_pixel(&candidate, 4, 3, 0, [0, 0, 255, 255]);

    unsafe {
        harness.gl.delete_texture(red_texture);
        harness.gl.delete_texture(green_texture);
    }
}

#[test]
fn real_gles_effect_scene_replay_is_command_first_without_ordinary_occlusion() {
    let diagnostics_env = crate::egl_renderer::effects::ProfilerEnvGuard::new();
    diagnostics_env.set(Some("1"), Some("1"));
    let mut harness = GlesEffectTestHarness::new(4, 1);
    assert!(
        harness
            .renderer
            .effect_runtime
            .effect_gpu_profiler
            .stall_diagnostics_enabled(),
        "real GLES context supports the configured effect timestamp profiler"
    );
    harness.install_texture_backed_output();
    let red_pixel = rgba_to_pixel([255, 0, 0, 255]);
    let green_pixel = rgba_to_pixel([0, 128, 0, 128]);
    let red_texture = create_effect_test_texture(&harness.gl, 1, 1, &[255, 0, 0, 255]);
    let green_texture = create_effect_test_texture(&harness.gl, 1, 1, &[0, 128, 0, 128]);
    harness
        .renderer
        .resources
        .test_install_decoration_texture(EglDrawLayer::SolidRgba(red_pixel), red_texture);
    harness
        .renderer
        .resources
        .test_install_decoration_texture(EglDrawLayer::SolidRgba(green_pixel), green_texture);
    let scene = &mut harness.renderer.scene_state;
    scene.vertices.clear();
    scene.commands.clear();
    push_draw_command(
        &mut scene.vertices,
        &mut scene.commands,
        EglDrawLayer::SolidRgba(red_pixel),
        EglRect::new(0.0, 0.0, 4.0, 1.0),
        4,
        1,
        OutputFramebufferOrigin::BottomLeft,
    );
    push_draw_command(
        &mut scene.vertices,
        &mut scene.commands,
        EglDrawLayer::SolidRgba(green_pixel),
        EglRect::new(0.0, 0.0, 4.0, 1.0),
        4,
        1,
        OutputFramebufferOrigin::BottomLeft,
    );
    scene.presentation_opacities = vec![1.0; 2];
    let repairs = [OutputRect::new(1, 0, 1, 1), OutputRect::new(2, 0, 1, 1)];
    let target = EffectFramebufferTarget::new(scene.active_output_framebuffer);
    unsafe {
        harness.renderer.establish_ordinary_scene_state();
        harness.gl.clear_color(0.0, 0.0, 1.0, 1.0);
        harness.gl.clear(glow::COLOR_BUFFER_BIT);
    }
    harness
        .renderer
        .effect_execution_context()
        .draw_effect_scene_range(&repairs, 0, 2, OutputFramebufferOrigin::BottomLeft, target)
        .expect("effect scene replay draws command-first");
    let baseline_pixels = read_effect_test_pixels(&harness.gl, 4, 1);

    unsafe {
        harness.renderer.establish_ordinary_scene_state();
        harness.gl.clear_color(0.0, 0.0, 1.0, 1.0);
        harness.gl.clear(glow::COLOR_BUFFER_BIT);
    }
    harness.renderer.scene_state.frame_stats = Default::default();
    let scope = harness
        .renderer
        .effect_runtime
        .effect_gpu_profiler
        .begin_graph(&harness.gl, Some(1))
        .expect("real GLES effect graph timing scope");
    let command_work = crate::egl_renderer::effects::SceneReplayWork {
        command_start: 0,
        command_end: 2,
        command_count: 2,
        scene_commands_total: 2,
        active_work_rects: 2,
        active_work_pixels: 2,
        command_region_pairs: 4,
        scene_scan_pairs: 4,
        pending_checkpoint_requirements: 1,
    };
    let parent = harness
        .renderer
        .effect_runtime
        .effect_gpu_profiler
        .begin_checkpoint_scene_replay(
            &harness.gl,
            scope,
            17,
            1,
            RenderPassKind::SceneCapture,
            1,
            command_work,
        )
        .expect("checkpoint replay parent span");
    let mut command_timing = harness
        .renderer
        .effect_runtime
        .effect_gpu_profiler
        .reserve_checkpoint_replay_command_attribution(
            scope,
            parent,
            17,
            1,
            RenderPassKind::SceneCapture,
            1,
            command_work.command_count,
        )
        .expect("complete command budget reservation");
    harness
        .renderer
        .effect_execution_context()
        .draw_effect_scene_range_with_command_attribution(
            &repairs,
            0,
            2,
            OutputFramebufferOrigin::BottomLeft,
            target,
            &mut command_timing,
        )
        .expect("instrumented effect scene replay draws command-first");
    assert_eq!(command_timing.opened_command_count_for_test(), 2);
    assert!(
        harness
            .renderer
            .effect_runtime
            .effect_gpu_profiler
            .end_checkpoint_scene_replay(&harness.gl, parent)
    );
    assert!(
        harness
            .renderer
            .effect_runtime
            .effect_gpu_profiler
            .end_graph(&harness.gl, Some(scope))
    );

    let pixels = read_effect_test_pixels(&harness.gl, 4, 1);
    assert_eq!(
        pixels, baseline_pixels,
        "diagnostic timing preserves pixels"
    );
    for x in 1..=2 {
        assert_effect_test_pixel(&pixels, 4, x, 0, [127, 128, 0, 255]);
    }
    assert_effect_test_pixel(&pixels, 4, 0, 0, [0, 0, 255, 255]);
    assert_effect_test_pixel(&pixels, 4, 3, 0, [0, 0, 255, 255]);
    assert_eq!(
        harness
            .renderer
            .scene_state
            .frame_stats
            .effect_scene_replay_commands_visited,
        4
    );
    assert_eq!(
        harness
            .renderer
            .scene_state
            .frame_stats
            .effect_scene_replay_command_region_tests,
        4
    );
    assert_eq!(
        harness
            .renderer
            .scene_state
            .frame_stats
            .effect_scene_replay_texture_binds,
        2
    );
    assert_eq!(
        harness
            .renderer
            .scene_state
            .frame_stats
            .effect_scene_replay_draw_calls,
        4
    );

    unsafe {
        harness.gl.delete_texture(red_texture);
        harness.gl.delete_texture(green_texture);
    }
}

#[test]
fn popup_visual_group_inherits_window_group_clip_from_its_presentation_owner() {
    let mut harness = GlesEffectTestHarness::new(16, 16);
    let root = test_shm_surface(RenderableSurfaceDamage::full());
    let mut popup = root.clone();
    popup.surface_id = 8;
    popup.placement = oblivion_one::compositor::SurfacePlacement::subsurface(7, 0, 0);
    let surfaces = vec![root, popup];
    let signatures = egl_scene_surface_signatures(&surfaces);
    let owner_root = 701;
    let scene_node_id = oblivion_one::core::SceneNodeId::from_raw(1).expect("scene node");
    let rect = oblivion_one::presentation_animation::PresentationClipRect::new(2.0, 3.0, 6.0, 7.0)
        .expect("WindowGroup clip");
    let clip = oblivion_one::presentation_animation::PresentationGroupClip::with_scene_node(
        scene_node_id,
        owner_root,
        oblivion_one::presentation_animation::PresentationClip::Rect(rect),
        Some(rect),
        None,
    );

    harness.renderer.scene_state.rebuild_scene_commands(
        16,
        16,
        &surfaces,
        &[],
        &[8],
        1,
        1.0,
        1,
        &signatures,
        &[],
        0,
        &[],
        &[clip],
        &HashMap::from([(7, owner_root), (8, owner_root)]),
        oblivion_one::compositor::SpecialWorkspaceDim::default(),
        None,
        OutputFramebufferOrigin::BottomLeft,
    );

    let root_command = harness
        .renderer
        .scene_state
        .commands
        .iter()
        .find(|command| command.layer == EglDrawLayer::Surface(7))
        .expect("toplevel command");
    let popup_command = harness
        .renderer
        .scene_state
        .commands
        .iter()
        .find(|command| command.layer == EglDrawLayer::Surface(8))
        .expect("popup command");
    let expected = EglRect::new(2.0, 3.0, 6.0, 7.0);
    assert_ne!(root_command.visual_group, popup_command.visual_group);
    assert_eq!(root_command.presentation_clip, Some(expected));
    assert_eq!(popup_command.presentation_clip, Some(expected));
}

#[test]
fn real_gles_blur_effects_keep_kernel_source_and_clip_final_contribution() {
    let mut harness = GlesEffectTestHarness::new(64, 64);
    let rect = EffectRect::new(16, 16, 16, 16).expect("blur target rect");
    let visual_group = oblivion_one::compositor::VisualGroupId::new(9).expect("visual group");
    let owner_root = 42;
    let clip = EglRect::new(24.0, 16.0, 8.0, 16.0);
    let clip_pixel = rgba_to_pixel([32, 64, 96, 255]);
    // A sharp backdrop edge outside the presentation clip exercises the blur
    // kernel; a uniform backdrop cannot distinguish blur from passthrough.
    let backdrop: Vec<u8> = (0..64).flat_map(|_| (0..64).flat_map(|x|
        if x < 24 { [224, 16, 32, 255] } else { [32, 64, 96, 255] }
    )).collect();
    let background = create_effect_test_texture(&harness.gl, 64, 64, &backdrop);
    harness
        .renderer
        .resources
        .test_install_decoration_texture(EglDrawLayer::SolidRgba(clip_pixel), background);
    // BeforeSurface blur must remain visible through the target.
    let surface_pixels = [96, 0, 0, 128].repeat(16 * 16);
    let surface = create_effect_test_texture(&harness.gl, 16, 16, &surface_pixels);
    harness
        .renderer
        .resources
        .test_install_surface_texture(owner_root, surface);
    install_visual_group_scene_commands(&mut harness.renderer, rect, visual_group);
    let target_command = harness
        .renderer
        .scene_state
        .commands
        .iter_mut()
        .find(|command| command.layer == EglDrawLayer::Surface(owner_root))
        .expect("target command");
    target_command.presentation_clip = Some(clip);
    harness
        .renderer
        .scene_state
        .presentation_visual_group_clips
        .insert(visual_group, clip);
    harness
        .renderer
        .scene_state
        .presentation_visual_group_owners
        .insert(visual_group, owner_root);
    assert_eq!(
        harness
            .renderer
            .presentation_clip_for_visual_group(Some(visual_group)),
        Some(clip)
    );
    assert_eq!(
        harness.renderer.presentation_clip_for_visual_group(None),
        None
    );

    clear_pbuffer(&harness);
    harness.renderer.establish_ordinary_scene_state();
    harness.renderer.draw_command_batch(true, None).unwrap();
    let reference = read_effect_test_pixels(&harness.gl, 64, 64);
    assert_effect_test_pixel(&reference, 64, 20, 43, [224, 16, 32, 255]);
    let output_bounds = EffectRect::new(0, 0, 64, 64).expect("output bounds");
    let full_damage = EffectRegion::from_rect(output_bounds);
    let repaint_plan = RepaintPlan {
        render_damage: OutputDamage::Full,
        repair_damage: OutputDamage::Full,
        buffer_age: None,
        mode: RepaintMode::Full,
        fallback_reason: None,
        ..RepaintPlan::default()
    };
    for anchor in [
        oblivion_one::compositor::EffectAnchor::BeforeSurface(owner_root),
        oblivion_one::compositor::EffectAnchor::AfterSurface(owner_root),
        oblivion_one::compositor::EffectAnchor::ReplaceSurface(owner_root),
    ] {
        let (mut scene, registry) = moving_blur_scene(rect);
        let instance = scene
            .instances
            .first_mut()
            .expect("background blur instance");
        instance.anchor = anchor;
        instance.visual_group = Some(visual_group);
        instance.anchor_scope = oblivion_one::compositor::EffectAnchorScope::VisualGroup;
        instance.scene_order = oblivion_one::compositor::EffectSceneOrder::for_anchor(anchor);
        let plan = oblivion_one::effects::compile_frame_execution_plan(
            &scene,
            &full_damage,
            output_bounds,
            &registry,
        )
        .expect("blur graph compiles");
        let oblivion_one::effects::FrameExecutionPlan::EffectGraph(graph) = plan else {
            panic!("background blur compiles to an effect graph");
        };
        let captured = graph
            .textures
            .iter()
            .find(|texture| texture.source == GraphTextureSource::CapturedScene)
            .expect("blur captures its source");
        assert!(
            captured.domain.x < 24,
            "Clip must not truncate blur kernel input for {anchor:?}"
        );

        let demand = plan_effect_execution_demand(&graph, &full_damage, true);
        let selection = effects::select_effect_execution(&graph, &demand);
        clear_pbuffer(&harness);
        effects::execute_effect_graph(
            &mut harness.renderer,
            &graph,
            OutputFramebufferOrigin::BottomLeft,
            &repaint_plan,
            &demand,
            &selection,
        )
        .expect("clipped blur graph executes in real GLES");
        let pixels = read_effect_test_pixels(&harness.gl, 64, 64);
        // read_pixels is bottom-left; presentation geometry is top-left.
        let mut changed_inside = 0;
        for y in 0..64 {
            for x in 0..64 {
                let offset = ((63 - y) * 64 + x) * 4;
                let changed = pixels[offset..offset + 4] != reference[offset..offset + 4];
                if (24..32).contains(&x) && (16..32).contains(&y) {
                    changed_inside += usize::from(changed);
                } else {
                    assert!(!changed, "effect escaped presentation clip at ({x}, {y}) for {anchor:?}");
                }
            }
        }
        assert!(changed_inside > 0, "effect is indistinguishable from passthrough for {anchor:?}");
    }

    unsafe {
        harness.gl.delete_texture(background);
        harness.gl.delete_texture(surface);
    }
}
