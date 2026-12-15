use super::*;

#[test]
fn real_gles_region_and_legacy_draws_configure_sampling_per_texture() {
    let mut harness = GlesEffectTestHarness::new(2, 1);
    let first_key = rgba_to_pixel([255, 0, 0, 255]);
    let second_key = rgba_to_pixel([0, 255, 0, 255]);
    let pixels = [255, 0, 0, 255, 0, 255, 0, 255];
    let first_texture = create_effect_test_texture(&harness.gl, 2, 1, &pixels);
    let second_texture = create_effect_test_texture(&harness.gl, 2, 1, &pixels);
    set_effect_test_texture_filter(&harness.gl, first_texture, glow::LINEAR);
    harness
        .renderer
        .resources
        .test_install_decoration_texture(EglDrawLayer::SolidRgba(first_key), first_texture);
    harness
        .renderer
        .resources
        .test_install_decoration_texture(EglDrawLayer::SolidRgba(second_key), second_texture);

    let scene = &mut harness.renderer.scene_state;
    scene.vertices.clear();
    scene.commands.clear();
    push_draw_command(
        &mut scene.vertices,
        &mut scene.commands,
        EglDrawLayer::SolidRgba(first_key),
        EglRect::new(0.0, 0.0, 1.0, 1.0),
        2,
        1,
        OutputFramebufferOrigin::BottomLeft,
    );
    push_draw_command(
        &mut scene.vertices,
        &mut scene.commands,
        EglDrawLayer::SolidRgba(second_key),
        EglRect::new(1.0, 0.0, 1.0, 1.0),
        2,
        1,
        OutputFramebufferOrigin::BottomLeft,
    );
    scene.presentation_opacities = vec![1.0; 2];
    scene
        .scene_region_plan
        .build(&scene.commands, &[OutputRect::new(0, 0, 2, 1)]);

    unsafe {
        harness.gl.disable(glow::SCISSOR_TEST);
        harness.gl.clear_color(0.0, 0.0, 0.0, 0.0);
        harness.gl.clear(glow::COLOR_BUFFER_BIT);
    }
    harness
        .renderer
        .effect_execution_context()
        .draw_scene_region_plan()
        .expect("region-native scene draws");
    let candidate = read_effect_test_pixels(&harness.gl, 2, 1);

    set_effect_test_texture_filter(&harness.gl, second_texture, glow::NEAREST);
    unsafe {
        harness.gl.disable(glow::SCISSOR_TEST);
        harness.gl.clear_color(0.0, 0.0, 0.0, 0.0);
        harness.gl.clear(glow::COLOR_BUFFER_BIT);
    }
    harness
        .renderer
        .draw_command_batch(true, None)
        .expect("legacy full-current scene draws");
    let reference = read_effect_test_pixels(&harness.gl, 2, 1);

    assert_eq!(candidate, reference);
    for x in 0..2 {
        assert_effect_test_pixel(&candidate, 2, x, 0, [127, 127, 0, 255]);
    }
    unsafe {
        harness.gl.delete_texture(first_texture);
        harness.gl.delete_texture(second_texture);
    }
}

#[test]
fn lamp_renderer_locates_continuous_motion_uniforms() {
    let harness = GlesEffectTestHarness::new(320, 200);
    assert_eq!(
        harness.renderer.lifecycle.lamp_uniforms_present_for_test(),
        [true; 7],
        "the lifecycle owner initializes all Lamp uniforms"
    );
}

#[test]
fn structured_partial_repaint_updates_every_repair_scissor_only() {
    let mut harness = GlesEffectTestHarness::new(8, 6);
    harness.install_texture_backed_output();
    let rects = [
        OutputRect::new(0, 0, 1, 1),
        OutputRect::new(3, 0, 1, 1),
        OutputRect::new(6, 0, 1, 1),
        OutputRect::new(0, 2, 1, 1),
        OutputRect::new(3, 2, 1, 1),
        OutputRect::new(6, 2, 1, 1),
        OutputRect::new(0, 4, 1, 1),
        OutputRect::new(3, 4, 1, 1),
        OutputRect::new(6, 4, 1, 1),
    ];
    let repair_damage = OutputDamage::rects(8, 6, rects);
    assert_eq!(repair_damage.rect_count(), 9);
    unsafe {
        harness.gl.disable(glow::SCISSOR_TEST);
        harness.gl.clear_color(1.0, 0.0, 0.0, 1.0);
        harness.gl.clear(glow::COLOR_BUFFER_BIT);
    }
    let plan = RepaintPlan {
        render_damage: repair_damage.clone(),
        repair_damage,
        buffer_age: Some(1),
        mode: RepaintMode::Partial,
        fallback_reason: None,
        complexity_policy: PartialRepaintComplexityPolicy::StructuredExperimental,
        complexity_action: PartialRepaintComplexityAction::StructuredManyRectangles,
    };

    let executed_rects = harness
        .renderer
        .begin_effect_repaint(&plan, OutputFramebufferOrigin::BottomLeft)
        .expect("structured partial repaint clears each repair rect");
    let pixels = read_effect_test_pixels(&harness.gl, 8, 6);

    assert_eq!(executed_rects.len(), 9);
    for gl_y in 0..6 {
        let logical_y = 5 - gl_y;
        for x in 0..8 {
            let repaired = rects.iter().any(|rect| {
                x >= rect.x as u32
                    && x < rect.x as u32 + rect.width
                    && logical_y >= rect.y as u32
                    && logical_y < rect.y as u32 + rect.height
            });
            assert_effect_test_pixel(
                &pixels,
                8,
                x,
                gl_y,
                if repaired {
                    [0, 0, 0, 255]
                } else {
                    [255, 0, 0, 255]
                },
            );
        }
    }
}

mod checkpoint_causal_snapshot_tests {
    use super::*;

    fn surface_signature(surface_id: u32, generation: u64) -> EglSceneSurfaceSignature {
        EglSceneSurfaceSignature {
            surface_id,
            commit_sequence: generation,
            buffer_id: u64::from(surface_id) * 100 + generation,
            buffer_width: 64,
            buffer_height: 64,
            buffer_scale: 1,
            buffer_transform: wayland_server::protocol::wl_output::Transform::Normal,
            x: 0,
            y: 0,
            width: 64,
            height: 64,
            render_x: 0,
            render_y: 0,
            clip_x: 0,
            clip_y: 0,
            clip_width: 64,
            clip_height: 64,
            opaque_region_hash: 0,
            geometry_extension_hash: 0,
            generation,
        }
    }

    fn scene_commands() -> (Vec<EglDrawCommand>, Vec<EglTexturedVertex>) {
        let mut commands = Vec::new();
        let mut vertices = Vec::new();
        for index in 0..3_u32 {
            let vertex_start = vertices.len() as u32;
            vertices.extend([
                EglTexturedVertex {
                    position: [index as f32, 0.0],
                    uv: [0.0, 0.0],
                },
                EglTexturedVertex {
                    position: [index as f32 + 1.0, 0.0],
                    uv: [1.0, 0.0],
                },
                EglTexturedVertex {
                    position: [index as f32 + 1.0, 1.0],
                    uv: [1.0, 1.0],
                },
                EglTexturedVertex {
                    position: [index as f32, 1.0],
                    uv: [0.0, 1.0],
                },
            ]);
            commands.push(EglDrawCommand {
                surface_alpha: 1.0,
                layer: EglDrawLayer::Surface(index + 1),
                visual_group: Some(VisualGroupId::new(index + 1).unwrap()),
                bounds: EglRect::new(index as f32, 0.0, 1.0, 1.0),
                opaque_regions: Vec::new(),
                presentation_clip: None,
                corner_mask: None,
                shadow_mask: None,
                vertex_start,
                vertex_count: 4,
                sampling: SurfaceSampling::ExactNearest,
            });
        }
        (commands, vertices)
    }

    #[test]
    fn refreshed_checkpoint_snapshot_preserves_evidence_and_reuses_buffers() {
        let (mut commands, mut vertices) = scene_commands();
        let surfaces = (0..3)
            .map(|i| {
                let mut s = test_shm_surface(RenderableSurfaceDamage::full());
                s.surface_id = i + 1;
                s
            })
            .collect::<Vec<_>>();
        let mut signatures = egl_scene_surface_signatures(&surfaces);
        let mut owners = HashMap::new();
        owners.insert(VisualGroupId::new(1).unwrap(), 42);
        let mut scratch = rustc_hash::FxHashMap::default();
        let bounds = commands[0].bounds;
        commands[0].opaque_regions.push(bounds);
        let mut current = EglCheckpointSceneCausalSnapshot::new(
            (1920, 1080),
            &commands,
            &vertices,
            &signatures,
            &[1.0; 3],
            &owners,
        );
        let original = current.clone();
        let vertex_storage = current.commands[0].vertices.as_ptr();
        let opaque_storage = current.commands[0].opaque_regions.as_ptr();
        for frame in 0..128 {
            signatures[0].generation += 1;
            vertices[0].position[0] = frame as f32;
            let opacity = [0.75, 1.0, 0.5];
            current.refresh(
                (1920, 1080),
                &commands,
                &vertices,
                &signatures,
                &opacity,
                &owners,
                &mut scratch,
            );
            let expected = EglCheckpointSceneCausalSnapshot::new(
                (1920, 1080),
                &commands,
                &vertices,
                &signatures,
                &opacity,
                &owners,
            );
            assert_eq!(current, expected);
            assert_eq!(current.commands[0].vertices.as_ptr(), vertex_storage);
            assert_eq!(current.commands[0].opaque_regions.as_ptr(), opaque_storage);
            assert!(scratch.is_empty());
        }
        assert_ne!(current, original);
        commands.truncate(1);
        commands[0].vertex_start = u32::MAX;
        commands[0].opaque_regions.clear();
        owners.clear();
        signatures.clear();
        current.refresh(
            (1280, 720),
            &commands,
            &vertices,
            &signatures,
            &[],
            &owners,
            &mut scratch,
        );
        assert_eq!(current.commands.len(), 1);
        assert!(current.commands[0].vertices.is_empty());
        assert!(current.commands[0].opaque_regions.is_empty());
        assert!(current.commands[0].pixel_source.is_none());
        assert!(current.presentation_visual_group_owners.is_empty());
        assert_eq!(original.commands.len(), 3);
        assert!(!original.commands[0].vertices.is_empty());
    }

    #[test]
    fn checkpoint_arena_recovers_inactive_commands_and_copies_baseline() {
        let (commands, vertices) = scene_commands();
        let owners = HashMap::new();
        let signatures = (1..=3)
            .map(|id| surface_signature(id, 1))
            .collect::<Vec<_>>();
        let mut arena = crate::egl_renderer::checkpoint::CheckpointCommandArena::default();
        let mut lookup = rustc_hash::FxHashMap::default();
        let mut current = EglCheckpointSceneCausalSnapshot::new(
            (1920, 1080),
            &commands,
            &vertices,
            &signatures,
            &[1.0; 3],
            &owners,
        );
        let mut baseline = current.clone();
        let ptr = current.commands[2].vertices.as_ptr();
        current.refresh_with_arena(
            (1920, 1080),
            &commands[..1],
            &vertices,
            &signatures,
            &[1.0; 3],
            &owners,
            &mut lookup,
            &mut arena,
        );
        assert_eq!(current.commands.len(), 1);
        assert_eq!(baseline.commands.len(), 3);
        current.refresh_with_arena(
            (1920, 1080),
            &commands,
            &vertices,
            &signatures,
            &[1.0; 3],
            &owners,
            &mut lookup,
            &mut arena,
        );
        assert_eq!(current.commands[2].vertices.as_ptr(), ptr);
        assert_eq!(arena.reused, 2);
        let baseline_ptr = baseline.commands[0].vertices.as_ptr();
        let mut updated = signatures.clone();
        updated[0].generation += 1;
        current.refresh_with_arena(
            (1920, 1080),
            &commands,
            &vertices,
            &updated,
            &[0.5; 3],
            &owners,
            &mut lookup,
            &mut arena,
        );
        assert_ne!(baseline, current);
        baseline.copy_from_arena(&current, &mut arena);
        assert_eq!(baseline, current);
        assert_eq!(baseline.commands[0].vertices.as_ptr(), baseline_ptr);
        current.recycle_tail(0, &mut arena);
        assert!(!baseline.commands.is_empty());
        arena.begin(std::time::Instant::now() + std::time::Duration::from_secs(16));
        assert_eq!(arena.reserved_bytes(), 0);
    }

    fn snapshot(
        commands: &[EglDrawCommand],
        vertices: &[EglTexturedVertex],
        signatures: &[EglSceneSurfaceSignature],
        opacities: &HashMap<VisualGroupId, f32>,
    ) -> EglCheckpointSceneCausalSnapshot {
        snapshot_with_owners(commands, vertices, signatures, opacities, &HashMap::new())
    }

    fn snapshot_with_owners(
        commands: &[EglDrawCommand],
        vertices: &[EglTexturedVertex],
        signatures: &[EglSceneSurfaceSignature],
        opacities: &HashMap<VisualGroupId, f32>,
        owners: &HashMap<VisualGroupId, u32>,
    ) -> EglCheckpointSceneCausalSnapshot {
        let presentation_opacities = commands
            .iter()
            .map(|command| {
                command
                    .visual_group
                    .and_then(|group| opacities.get(&group).copied())
                    .unwrap_or(1.0)
            })
            .collect::<Vec<_>>();
        EglCheckpointSceneCausalSnapshot::new(
            (16, 16),
            commands,
            vertices,
            signatures,
            &presentation_opacities,
            owners,
        )
    }

    #[test]
    fn later_source_change_preserves_the_exact_earlier_command_prefix() {
        let (commands, vertices) = scene_commands();
        let previous_signatures = (1..=3)
            .map(|id| surface_signature(id, 1))
            .collect::<Vec<_>>();
        let current_signatures = vec![
            surface_signature(1, 1),
            surface_signature(2, 1),
            surface_signature(3, 2),
        ];
        let previous = snapshot(&commands, &vertices, &previous_signatures, &HashMap::new());
        let current = snapshot(&commands, &vertices, &current_signatures, &HashMap::new());

        assert_eq!(previous.unchanged_command_prefix_len(&current), 2);
    }

    #[test]
    fn same_geometry_with_new_surface_pixels_is_not_equal() {
        let (commands, vertices) = scene_commands();
        let previous_signatures = (1..=3)
            .map(|id| surface_signature(id, 1))
            .collect::<Vec<_>>();
        let changed_signatures = vec![
            surface_signature(1, 1),
            surface_signature(2, 2),
            surface_signature(3, 1),
        ];
        let previous = snapshot(&commands, &vertices, &previous_signatures, &HashMap::new());
        let current = snapshot(&commands, &vertices, &changed_signatures, &HashMap::new());

        assert_eq!(previous.unchanged_command_prefix_len(&current), 1);
    }

    #[test]
    fn geometry_sampling_opacity_clip_and_uv_changes_break_prefix_equality() {
        let (commands, vertices) = scene_commands();
        let signatures = (1..=3)
            .map(|id| surface_signature(id, 1))
            .collect::<Vec<_>>();
        let previous = snapshot(&commands, &vertices, &signatures, &HashMap::new());

        let mut changed_commands = commands.clone();
        changed_commands[1].bounds = EglRect::new(3.0, 0.0, 1.0, 1.0);
        assert_eq!(
            previous.unchanged_command_prefix_len(&snapshot(
                &changed_commands,
                &vertices,
                &signatures,
                &HashMap::new(),
            )),
            1
        );

        changed_commands.clone_from(&commands);
        changed_commands[1].presentation_clip = Some(EglRect::new(2.0, 0.0, 0.5, 1.0));
        changed_commands[1].opaque_regions = vec![EglRect::new(2.0, 0.0, 0.25, 1.0)];
        changed_commands[1].sampling = SurfaceSampling::ScaledLinear;
        assert_eq!(
            previous.unchanged_command_prefix_len(&snapshot(
                &changed_commands,
                &vertices,
                &signatures,
                &HashMap::new(),
            )),
            1
        );

        let mut changed_vertices = vertices.clone();
        changed_vertices[4].uv[0] = 0.25;
        assert_eq!(
            previous.unchanged_command_prefix_len(&snapshot(
                &commands,
                &changed_vertices,
                &signatures,
                &HashMap::new(),
            )),
            1
        );

        let mut changed_opacity = HashMap::new();
        changed_opacity.insert(VisualGroupId::new(2).unwrap(), 0.5);
        assert_eq!(
            previous.unchanged_command_prefix_len(&snapshot(
                &commands,
                &vertices,
                &signatures,
                &changed_opacity,
            )),
            1
        );
    }

    #[test]
    fn presentation_owner_changes_break_command_prefix_equality() {
        let (commands, vertices) = scene_commands();
        let signatures = (1..=3)
            .map(|id| surface_signature(id, 1))
            .collect::<Vec<_>>();
        let changed_group = VisualGroupId::new(2).unwrap();
        let previous_owners = HashMap::from([(changed_group, 50)]);
        let current_owners = HashMap::from([(changed_group, 51)]);
        let previous = snapshot_with_owners(
            &commands,
            &vertices,
            &signatures,
            &HashMap::new(),
            &previous_owners,
        );
        let current = snapshot_with_owners(
            &commands,
            &vertices,
            &signatures,
            &HashMap::new(),
            &current_owners,
        );

        assert_eq!(previous.unchanged_command_prefix_len(&current), 1);
    }

    #[test]
    fn unsupported_command_source_stops_the_common_prefix() {
        let (commands, vertices) = scene_commands();
        let signatures = (1..=3)
            .map(|id| surface_signature(id, 1))
            .collect::<Vec<_>>();
        let previous = snapshot(&commands, &vertices, &signatures, &HashMap::new());
        let mut current_commands = commands;
        current_commands[1].layer = EglDrawLayer::Cursor;
        let current = snapshot(&current_commands, &vertices, &signatures, &HashMap::new());

        assert_eq!(previous.unchanged_command_prefix_len(&current), 1);
    }
}

#[test]
fn surface_quad_cache_matches_uncached_geometry_across_rebuilds() {
    use crate::egl_renderer::scene::{SurfaceQuadCache, push_egl_surface_commands};
    use oblivion_one::compositor::{SurfaceRenderSpaceAssignment, SurfaceTargetRect};
    let mut surfaces = (0..16)
        .map(|i| {
            let mut s = test_shm_surface(RenderableSurfaceDamage::full());
            s.surface_id = i + 100;
            if i % 2 == 0 {
                s.opaque_region = SurfaceOpaqueRegion::Full;
            }
            s
        })
        .collect::<Vec<_>>();
    let mut cache = SurfaceQuadCache::default();
    let mut vertices = Vec::new();
    let mut commands = Vec::new();
    let mut reference_vertices = Vec::new();
    let mut reference_commands = Vec::new();
    for frame in 0..128 {
        let origin = if frame < 64 {
            OutputFramebufferOrigin::BottomLeft
        } else {
            OutputFramebufferOrigin::TopLeftScanout
        };
        let width = if frame < 96 { 1920 } else { 1280 };
        let height = 1080;
        let mut hits = 0;
        vertices.clear();
        commands.clear();
        reference_vertices.clear();
        reference_commands.clear();
        cache.begin(surfaces.len(), true);
        if frame == 32 {
            surfaces[1].opaque_region = SurfaceOpaqueRegion::Full;
        }
        if frame == 40 {
            surfaces[2].buffer_transform = wayland_server::protocol::wl_output::Transform::_90;
        }
        if frame == 48 {
            surfaces[3].viewport_destination = BufferSize::new(4, 4);
        }
        if frame == 56 {
            surfaces[3].viewport_destination = None;
        }
        for i in 0..surfaces.len() {
            let s = &surfaces[(i + frame) % surfaces.len()];
            let shift = if s.surface_id == 100 { frame as i32 } else { 0 };
            let assignment = SurfaceRenderSpaceAssignment {
                target: SurfaceTargetRect::new(
                    (s.surface_id - 100) as i32 * 75 + shift,
                    30,
                    70,
                    80,
                ),
                visual_clip: None,
            };
            let group = VisualGroupId::new(i as u32 + 1);
            hits += usize::from(cache.push(
                &mut vertices,
                &mut commands,
                width,
                height,
                s,
                assignment.clone(),
                origin,
                group,
            ));
            push_egl_surface_commands(
                &mut reference_vertices,
                &mut reference_commands,
                width,
                height,
                s,
                assignment,
                origin,
                group,
            );
        }
        cache.finish();
        assert_eq!(commands, reference_commands);
        assert_eq!(vertices.len(), reference_vertices.len());
        for (a, b) in vertices.iter().zip(&reference_vertices) {
            assert_eq!(a.position.map(f32::to_bits), b.position.map(f32::to_bits));
            assert_eq!(a.uv.map(f32::to_bits), b.uv.map(f32::to_bits));
        }
        if matches!(frame, 0 | 64 | 96) {
            assert_eq!(hits, 0);
        } else {
            assert!(hits >= 13);
        }
    }
}

#[test]
fn surface_quad_cache_suspends_churn_and_recovers() {
    use crate::egl_renderer::scene::SurfaceQuadCache;
    use oblivion_one::compositor::{SurfaceRenderSpaceAssignment, SurfaceTargetRect};
    let surfaces = (0..8)
        .map(|i| {
            let mut s = test_shm_surface(RenderableSurfaceDamage::full());
            s.surface_id = i + 100;
            s
        })
        .collect::<Vec<_>>();
    let mut cache = SurfaceQuadCache::default();
    let mut vertices = Vec::new();
    let mut commands = Vec::new();
    let mut recovered = false;
    for frame in 0..64 {
        cache.begin(surfaces.len(), true);
        vertices.clear();
        commands.clear();
        let mut hits = 0;
        for (i, s) in surfaces.iter().enumerate() {
            let assignment = SurfaceRenderSpaceAssignment {
                target: SurfaceTargetRect::new(i as i32 * 20 + frame.min(24), 0, 20, 20),
                visual_clip: None,
            };
            hits += usize::from(cache.push(
                &mut vertices,
                &mut commands,
                1920,
                1080,
                s,
                assignment,
                OutputFramebufferOrigin::BottomLeft,
                None,
            ));
        }
        cache.finish();
        if frame < 25 {
            assert_eq!(hits, 0);
        } else if hits == 8 {
            recovered = true;
        }
        assert_eq!(vertices.len(), 48);
        assert_eq!(commands.len(), 8);
    }
    assert!(recovered);
}

#[test]
fn scene_identity_invalidates_viewport_target_hierarchy_and_aperture() {
    use oblivion_one::compositor::{SurfaceTargetRect, SurfaceVisualAperture, ViewportSourceRect};
    let base = test_shm_surface(RenderableSurfaceDamage::full());
    let initial = egl_scene_surface_signatures(std::slice::from_ref(&base))[0];
    let key = EglSceneCacheKey::new(
        1920,
        1080,
        1,
        1,
        &[initial],
        OutputFramebufferOrigin::BottomLeft,
    );
    let mut variants = Vec::new();
    let mut changed = base.clone();
    changed.viewport_source = Some(ViewportSourceRect {
        x: 0.5,
        y: 0.0,
        width: 1.0,
        height: 2.0,
    });
    changed.viewport_destination = BufferSize::new(2, 2);
    variants.push(changed);
    let mut changed = base.clone();
    changed.render_target_size = BufferSize::new(40, 60);
    variants.push(changed);
    let mut changed = base.clone();
    changed.placement = SurfacePlacement::absolute_root_at(0, 0);
    variants.push(changed);
    let mut changed = base.clone();
    changed.placement = SurfacePlacement::subsurface(42, 0, 0);
    variants.push(changed);
    let mut changed = base.clone();
    changed.render_backend = SurfaceRenderBackend::Xwayland;
    variants.push(changed);
    let mut changed = base.clone();
    changed.render_placement = Some(SurfacePlacement::subsurface(42, 0, 0));
    variants.push(changed);
    let logical = SurfaceTargetRect::new(0, 0, 2, 2);
    let mut a = base.clone();
    a.visual_clip = Some(SurfaceVisualAperture::logical_only(logical));
    let mut b = a.clone();
    b.visual_clip = Some(SurfaceVisualAperture::for_root_window_preview(
        (0, 0),
        BufferSize::new(2, 2).unwrap(),
        (1, 0, 0, 0),
        logical,
    ));
    let a = egl_scene_surface_signatures(&[a])[0];
    let b = egl_scene_surface_signatures(&[b])[0];
    assert_ne!(a.geometry_extension_hash, b.geometry_extension_hash);
    for surface in variants {
        let signature = egl_scene_surface_signatures(&[surface])[0];
        assert!(!initial.same_placement_as(&signature));
        assert!(!key.is_current(
            1920,
            1080,
            1,
            1,
            &[signature],
            OutputFramebufferOrigin::BottomLeft
        ));
    }
    let mut content = base;
    content.generation += 1;
    let signature = egl_scene_surface_signatures(&[content])[0];
    assert!(initial.same_placement_as(&signature));
    assert!(key.is_current(
        1920,
        1080,
        2,
        1,
        &[signature],
        OutputFramebufferOrigin::BottomLeft
    ));
}

#[test]
fn surface_quad_cache_viewport_and_opacity_are_independent() {
    use crate::egl_renderer::scene::{SurfaceQuadCache, push_egl_surface_commands};
    use oblivion_one::compositor::{
        SurfaceRenderSpaceAssignment, SurfaceTargetRect, ViewportSourceRect,
    };
    let mut surface = test_shm_surface(RenderableSurfaceDamage::full());
    surface.viewport_source = Some(ViewportSourceRect {
        x: 0.5,
        y: 0.0,
        width: 1.0,
        height: 2.0,
    });
    surface.viewport_destination = BufferSize::new(2, 2);
    let assignment = SurfaceRenderSpaceAssignment {
        target: SurfaceTargetRect::new(10, 10, 200, 200),
        visual_clip: None,
    };
    let mut cache = SurfaceQuadCache::default();
    let mut v = Vec::new();
    let mut c = Vec::new();
    for frame in 0..8 {
        if frame == 2 {
            surface.opaque_region = SurfaceOpaqueRegion::Full;
        }
        if frame == 3 {
            surface.opaque_region = SurfaceOpaqueRegion::Partial(Vec::new());
        }
        if frame == 4 {
            surface.viewport_source.as_mut().unwrap().x = 0.25;
        }
        cache.begin(8, true);
        v.clear();
        c.clear();
        let hit = cache.push(
            &mut v,
            &mut c,
            1920,
            1080,
            &surface,
            assignment.clone(),
            OutputFramebufferOrigin::BottomLeft,
            None,
        );
        // Keep the synthetic scene's eligibility count realistic by drawing
        // seven additional stable surfaces.
        for id in 100..107 {
            let mut other = surface.clone();
            other.surface_id = id;
            other.viewport_source = None;
            cache.push(
                &mut v,
                &mut c,
                1920,
                1080,
                &other,
                assignment.clone(),
                OutputFramebufferOrigin::BottomLeft,
                None,
            );
        }
        let mut first_v = Vec::new();
        let mut first_c = Vec::new();
        push_egl_surface_commands(
            &mut first_v,
            &mut first_c,
            1920,
            1080,
            &surface,
            assignment.clone(),
            OutputFramebufferOrigin::BottomLeft,
            None,
        );
        assert_eq!(c[0], first_c[0]);
        for (a, b) in v[..6].iter().zip(&first_v) {
            assert_eq!(a.position.map(f32::to_bits), b.position.map(f32::to_bits));
            assert_eq!(a.uv.map(f32::to_bits), b.uv.map(f32::to_bits));
        }
        assert_eq!(hit, !matches!(frame, 0 | 4));
        cache.finish();
        let (hits, misses, bypasses, suspended) = cache.counters();
        assert_eq!(hits + misses, 8);
        assert_eq!(bypasses + suspended, 0);
    }
    cache.begin(1, true);
    v.clear();
    c.clear();
    assert!(!cache.push(
        &mut v,
        &mut c,
        1920,
        1080,
        &surface,
        assignment,
        OutputFramebufferOrigin::BottomLeft,
        None
    ));
    cache.finish();
    assert_eq!(cache.counters(), (0, 0, 1, 0));
}

#[test]
fn ordinary_egl_presentation_opacity_resolves_owner_values() {
    let scene_node_id =
        oblivion_one::core::SceneNodeId::from_raw(1).expect("presentation scene node");
    for value in [1.0, 0.5, 0.0] {
        let entry = PresentationGroupOpacity::with_scene_node(
            scene_node_id,
            701,
            PresentationOpacity::new(value).expect("presentation opacity"),
            None,
        );
        assert_eq!(
            SceneRenderState::presentation_opacity_for_root(&[entry], 701),
            value as f32
        );
        assert_eq!(
            SceneRenderState::presentation_opacity_for_root(&[entry], 999),
            1.0
        );
    }
}

#[test]
fn special_workspace_dim_sits_between_regular_groups_and_its_anchor_group() {
    let mut harness = GlesEffectTestHarness::new(64, 64);
    let mut regular = test_shm_surface(RenderableSurfaceDamage::full());
    regular.surface_id = 7;
    let mut special = regular.clone();
    special.surface_id = 8;
    let surfaces = vec![regular, special];
    let signatures = egl_scene_surface_signatures(&surfaces);

    harness.renderer.scene_state.rebuild_scene_commands(
        64,
        64,
        &surfaces,
        &[],
        &[],
        1,
        1.0,
        1,
        &signatures,
        &[],
        0,
        &[],
        &[],
        &HashMap::new(),
        oblivion_one::compositor::SpecialWorkspaceDim::new(0.2, Some(8)),
        None,
        OutputFramebufferOrigin::BottomLeft,
    );

    let scene = &harness.renderer.scene_state;
    let anchor_index = scene
        .commands
        .iter()
        .position(|command| command.layer == EglDrawLayer::Surface(8))
        .expect("special window command");
    let dim_index = anchor_index - 1;
    assert!(matches!(
        scene.commands[dim_index].layer,
        EglDrawLayer::SolidRgba(_)
    ));
    assert_eq!(scene.commands[dim_index].visual_group, None);
    let regular_group = scene
        .commands
        .iter()
        .find(|command| command.layer == EglDrawLayer::Surface(7))
        .and_then(|command| command.visual_group);
    assert!(regular_group.is_some());
    assert_ne!(regular_group, scene.commands[anchor_index].visual_group);

    // A visual-group-scoped AfterSurface blur over the regular group captures
    // exactly the commands before the dim and is composited at that boundary,
    // so it lands between the regular content and the dim.
    let last_regular = scene
        .capture_visual_groups
        .iter()
        .rposition(|group| *group == regular_group)
        .expect("regular group commands");
    assert_eq!(last_regular + 1, dim_index);
}

#[test]
fn translucent_egl_presentation_command_is_not_an_opaque_occluder() {
    let mut harness = GlesEffectTestHarness::new(320, 200);
    let mut surface = test_shm_surface(RenderableSurfaceDamage::full());
    surface.opaque_region = SurfaceOpaqueRegion::Full;
    let surfaces = vec![surface];
    let signatures = egl_scene_surface_signatures(&surfaces);
    let owner_root = 701;
    let scene_node_id =
        oblivion_one::core::SceneNodeId::from_raw(1).expect("presentation scene node");
    let opacity = PresentationGroupOpacity::with_scene_node(
        scene_node_id,
        owner_root,
        PresentationOpacity::new(0.5).expect("presentation opacity"),
        None,
    );

    harness.renderer.scene_state.rebuild_scene_commands(
        320,
        200,
        &surfaces,
        &[],
        &[],
        1,
        1.0,
        1,
        &signatures,
        &[],
        0,
        &[opacity],
        &[],
        &HashMap::from([(7, owner_root)]),
        oblivion_one::compositor::SpecialWorkspaceDim::default(),
        None,
        OutputFramebufferOrigin::BottomLeft,
    );

    let translucent_command = harness
        .renderer
        .scene_state
        .commands
        .last()
        .expect("surface command is emitted");
    // One opacity per command: the output background, then the surface.
    assert_eq!(
        harness.renderer.scene_state.presentation_opacities,
        vec![1.0, 0.5]
    );
    assert!(translucent_command.opaque_regions.is_empty());

    let opaque = PresentationGroupOpacity::with_scene_node(
        scene_node_id,
        owner_root,
        PresentationOpacity::new(1.0).expect("presentation opacity"),
        None,
    );
    harness.renderer.scene_state.rebuild_scene_commands(
        320,
        200,
        &surfaces,
        &[],
        &[],
        2,
        1.0,
        1,
        &signatures,
        &[],
        0,
        &[opaque],
        &[],
        &HashMap::from([(7, owner_root)]),
        oblivion_one::compositor::SpecialWorkspaceDim::default(),
        None,
        OutputFramebufferOrigin::BottomLeft,
    );

    let opaque_command = harness
        .renderer
        .scene_state
        .commands
        .last()
        .expect("surface command is emitted");
    // One opacity per command: the output background, then the surface.
    assert_eq!(
        harness.renderer.scene_state.presentation_opacities,
        vec![1.0, 1.0]
    );
    assert!(!opaque_command.opaque_regions.is_empty());

    let zero = PresentationGroupOpacity::with_scene_node(
        scene_node_id,
        owner_root,
        PresentationOpacity::new(0.0).expect("presentation opacity"),
        None,
    );
    harness.renderer.scene_state.rebuild_scene_commands(
        320,
        200,
        &surfaces,
        &[],
        &[],
        3,
        1.0,
        1,
        &signatures,
        &[],
        0,
        &[zero],
        &[],
        &HashMap::from([(7, owner_root)]),
        oblivion_one::compositor::SpecialWorkspaceDim::default(),
        None,
        OutputFramebufferOrigin::BottomLeft,
    );

    let zero_command = harness
        .renderer
        .scene_state
        .commands
        .last()
        .expect("surface command is emitted");
    // One opacity per command: the output background, then the surface.
    assert_eq!(
        harness.renderer.scene_state.presentation_opacities,
        vec![1.0, 0.0]
    );
    assert!(zero_command.opaque_regions.is_empty());
}

#[test]
fn presentation_opacities_stay_aligned_with_commands_across_groups() {
    // A fading window followed by an opaque one: the faded group's last
    // command (a title, in the special workspace close) must not read the
    // next group's opacity.
    let mut harness = GlesEffectTestHarness::new(320, 200);
    let faded = test_shm_surface(RenderableSurfaceDamage::full());
    let mut opaque = test_shm_surface(RenderableSurfaceDamage::full());
    opaque.surface_id = 8;
    let surfaces = vec![faded, opaque];
    let signatures = egl_scene_surface_signatures(&surfaces);
    let faded_opacity = PresentationGroupOpacity::with_scene_node(
        oblivion_one::core::SceneNodeId::from_raw(1).expect("presentation scene node"),
        7,
        PresentationOpacity::new(0.25).expect("presentation opacity"),
        None,
    );

    harness.renderer.scene_state.rebuild_scene_commands(
        320,
        200,
        &surfaces,
        &[],
        &[],
        1,
        1.0,
        1,
        &signatures,
        &[],
        0,
        &[faded_opacity],
        &[],
        &HashMap::from([(7, 7), (8, 8)]),
        oblivion_one::compositor::SpecialWorkspaceDim::default(),
        None,
        OutputFramebufferOrigin::BottomLeft,
    );

    let scene = &harness.renderer.scene_state;
    assert_eq!(scene.presentation_opacities.len(), scene.commands.len());
    let opacity_of = |surface_id| {
        let index = scene
            .commands
            .iter()
            .position(|command| command.layer == EglDrawLayer::Surface(surface_id))
            .expect("surface command is emitted");
        scene.presentation_opacities[index]
    };
    assert_eq!(opacity_of(7), 0.25);
    assert_eq!(opacity_of(8), 1.0);
}

#[test]
fn capture_renderer_state_restores_active_output_texture() {
    let mut harness = GlesEffectTestHarness::new(8, 8);
    let framebuffer = unsafe {
        harness
            .gl
            .create_framebuffer()
            .expect("state test framebuffer creates")
    };
    let texture = unsafe {
        harness
            .gl
            .create_texture()
            .expect("state test texture creates")
    };
    harness.renderer.scene_state.active_output_framebuffer = Some(framebuffer);
    harness.renderer.scene_state.active_output_texture = Some(texture);

    let snapshot = CaptureRendererState::take(&harness.renderer);
    harness.renderer.scene_state.active_output_framebuffer = None;
    harness.renderer.scene_state.active_output_texture = None;
    snapshot.restore(&mut harness.renderer);

    assert_eq!(
        harness.renderer.scene_state.active_output_framebuffer,
        Some(framebuffer)
    );
    assert_eq!(
        harness.renderer.scene_state.active_output_texture,
        Some(texture)
    );

    unsafe {
        harness.gl.delete_framebuffer(framebuffer);
        harness.gl.delete_texture(texture);
    }
}
#[test]
fn output_background_uses_dedicated_solid_scene_layer() {
    let mut vertices = Vec::new();
    let mut commands = Vec::new();
    push_output_background_command(
        &mut vertices,
        &mut commands,
        1280,
        800,
        OutputFramebufferOrigin::BottomLeft,
    );

    assert_eq!(
        commands.first().map(|command| command.layer),
        Some(EglDrawLayer::Solid(
            compositor::ServerFrameColor::OutputBackground
        ))
    );
}

#[test]
fn output_damage_tracker_separates_scene_rebuild_from_authoritative_damage() {
    let mut tracker = EglOutputDamageTracker::default();
    tracker.damage_for_frame(
        1280,
        800,
        true,
        None,
        DesktopVisualState::wallpaper_only(),
        None,
    );
    tracker.commit_presented(EglOutputDamageTracker::candidate_state(
        1280,
        800,
        DesktopVisualState::wallpaper_only(),
        None,
        &oblivion_one::cursor_theme::CompositorCursorImage::builtin_fallback(),
    ));
    let precise = OutputDamage::rects(1280, 800, [OutputRect::new(10, 20, 30, 40)]);

    assert_eq!(
        tracker.damage_for_frame(
            1280,
            800,
            true,
            Some(precise.clone()),
            DesktopVisualState::wallpaper_only(),
            None,
        ),
        precise
    );
}

#[test]
fn scene_damage_authority_preserves_explicit_empty_damage() {
    assert_eq!(
        resolve_scene_damage_authority(true, true, OutputDamage::Empty),
        (OutputDamage::Empty, false)
    );
}

#[test]
fn scene_damage_authority_falls_back_when_damage_is_missing() {
    assert_eq!(
        resolve_scene_damage_authority(true, false, OutputDamage::Empty),
        (OutputDamage::Full, true)
    );
}

#[test]
fn output_damage_tracker_limits_cursor_motion_to_old_and_new_bounds() {
    let mut tracker = EglOutputDamageTracker::default();
    tracker.damage_for_frame(
        1280,
        800,
        true,
        None,
        DesktopVisualState::with_cursor(10, 10),
        None,
    );
    tracker.commit_presented(EglOutputDamageTracker::candidate_state(
        1280,
        800,
        DesktopVisualState::with_cursor(10, 10),
        None,
        &oblivion_one::cursor_theme::CompositorCursorImage::builtin_fallback(),
    ));
    let damage = tracker.damage_for_frame(
        1280,
        800,
        false,
        Some(OutputDamage::Empty),
        DesktopVisualState::with_cursor(20, 22),
        None,
    );

    assert_eq!(damage.rect_count(), 2);
    let cursor_image = oblivion_one::cursor_theme::CompositorCursorImage::builtin_fallback();
    assert_eq!(
        damage.pixels(1280, 800),
        Some(u64::from(cursor_image.width) * u64::from(cursor_image.height) * 2)
    );
}

#[test]
fn egl_damage_uses_hotspot_adjusted_bounds() {
    let image = std::sync::Arc::new(
        oblivion_one::cursor_theme::CompositorCursorImage::from_argb8888(
            vec![0xff00_0000; 4 * 3],
            4,
            3,
            2,
            1,
        )
        .unwrap(),
    );
    let mut tracker = EglOutputDamageTracker::with_cursor_image(image.clone());
    tracker.damage_for_frame(
        1280,
        800,
        true,
        None,
        DesktopVisualState::with_cursor(10, 10),
        None,
    );
    tracker.commit_presented(EglOutputDamageTracker::candidate_state(
        1280,
        800,
        DesktopVisualState::with_cursor(10, 10),
        None,
        &image,
    ));

    assert_eq!(
        tracker.damage_for_frame(
            1280,
            800,
            false,
            Some(OutputDamage::Empty),
            DesktopVisualState::with_cursor(20, 22),
            None,
        ),
        OutputDamage::Rects(vec![
            OutputRect::new(8, 9, 4, 3),
            OutputRect::new(18, 21, 4, 3),
        ])
    );
}

#[test]
fn output_damage_tracker_damages_old_and_new_bounds_when_cursor_image_changes() {
    let old_image = std::sync::Arc::new(
        oblivion_one::cursor_theme::CompositorCursorImage::from_argb8888(
            vec![0xff00_0000],
            1,
            1,
            0,
            0,
        )
        .unwrap(),
    );
    let new_image = std::sync::Arc::new(
        oblivion_one::cursor_theme::CompositorCursorImage::from_argb8888(
            vec![0xffff_0000; 3 * 2],
            3,
            2,
            0,
            0,
        )
        .unwrap(),
    );
    let mut tracker = EglOutputDamageTracker::with_cursor_image(old_image.clone());
    tracker.damage_for_frame(
        1280,
        800,
        true,
        None,
        DesktopVisualState::with_cursor(10, 10),
        None,
    );
    tracker.commit_presented(EglOutputDamageTracker::candidate_state(
        1280,
        800,
        DesktopVisualState::with_cursor(10, 10),
        None,
        &old_image,
    ));

    tracker.set_cursor_image(new_image);
    let damage = tracker.damage_for_frame(
        1280,
        800,
        false,
        Some(OutputDamage::Empty),
        DesktopVisualState::with_cursor(10, 10),
        None,
    );
    assert_eq!(damage.rect_count(), 1);
    assert_eq!(damage.pixels(1280, 800), Some(6));
}

#[test]
fn output_damage_tracker_does_not_damage_hidden_cursor_after_settling() {
    let image = oblivion_one::cursor_theme::CompositorCursorImage::builtin_fallback();
    let mut tracker = EglOutputDamageTracker::default();
    tracker.damage_for_frame(
        1280,
        800,
        true,
        None,
        DesktopVisualState::with_cursor(10, 10),
        None,
    );
    tracker.commit_presented(EglOutputDamageTracker::candidate_state(
        1280,
        800,
        DesktopVisualState::with_cursor(10, 10),
        None,
        &image,
    ));

    let hide_damage = tracker.damage_for_frame(
        1280,
        800,
        false,
        Some(OutputDamage::Empty),
        DesktopVisualState::wallpaper_only(),
        None,
    );
    assert_eq!(
        hide_damage.pixels(1280, 800),
        Some(u64::from(image.width) * u64::from(image.height))
    );
    tracker.commit_presented(EglOutputDamageTracker::candidate_state(
        1280,
        800,
        DesktopVisualState::wallpaper_only(),
        None,
        &image,
    ));
    assert_eq!(
        tracker.damage_for_frame(
            1280,
            800,
            false,
            Some(OutputDamage::Empty),
            DesktopVisualState::wallpaper_only(),
            None,
        ),
        OutputDamage::Empty
    );
}

#[test]
fn output_damage_tracker_repeats_candidate_damage_until_presented() {
    let mut tracker = EglOutputDamageTracker::default();
    tracker.damage_for_frame(
        1280,
        800,
        true,
        None,
        DesktopVisualState::with_cursor(10, 10),
        None,
    );
    tracker.commit_presented(EglOutputDamageTracker::candidate_state(
        1280,
        800,
        DesktopVisualState::with_cursor(10, 10),
        None,
        &oblivion_one::cursor_theme::CompositorCursorImage::builtin_fallback(),
    ));

    let first = tracker.damage_for_frame(
        1280,
        800,
        false,
        Some(OutputDamage::Empty),
        DesktopVisualState::with_cursor(20, 22),
        None,
    );
    let retry = tracker.damage_for_frame(
        1280,
        800,
        false,
        Some(OutputDamage::Empty),
        DesktopVisualState::with_cursor(20, 22),
        None,
    );

    assert_eq!(retry, first);
    assert_ne!(retry, OutputDamage::Empty);
}

#[test]
fn scene_cache_key_invalidates_when_surface_geometry_changes() {
    let initial_signature = EglSceneSurfaceSignature {
        surface_id: 7,
        commit_sequence: 1,
        buffer_id: 11,
        buffer_width: 800,
        buffer_height: 600,
        buffer_scale: 1,
        buffer_transform: wayland_server::protocol::wl_output::Transform::Normal,
        x: 10,
        y: 20,
        width: 800,
        height: 600,
        render_x: 0,
        render_y: 0,
        clip_x: 0,
        clip_y: 0,
        clip_width: 0,
        clip_height: 0,
        opaque_region_hash: 0,
        geometry_extension_hash: 0,
        generation: 1,
    };
    let resized_signature = EglSceneSurfaceSignature {
        width: 420,
        height: 320,
        ..initial_signature
    };
    let key = EglSceneCacheKey::new(
        1280,
        800,
        9,
        120,
        &[initial_signature],
        OutputFramebufferOrigin::BottomLeft,
    );

    assert!(key.is_current(
        1280,
        800,
        9,
        120,
        &[initial_signature],
        OutputFramebufferOrigin::BottomLeft,
    ));
    assert!(!key.is_current(
        1280,
        800,
        9,
        120,
        &[resized_signature],
        OutputFramebufferOrigin::BottomLeft,
    ));
}

#[test]
fn scene_cache_key_invalidates_when_visual_assignment_changes() {
    let initial_signature = EglSceneSurfaceSignature {
        surface_id: 7,
        commit_sequence: 1,
        buffer_id: 11,
        buffer_width: 800,
        buffer_height: 600,
        buffer_scale: 1,
        buffer_transform: wayland_server::protocol::wl_output::Transform::Normal,
        x: 10,
        y: 20,
        width: 800,
        height: 600,
        render_x: 0,
        render_y: 0,
        clip_x: 0,
        clip_y: 0,
        clip_width: 0,
        clip_height: 0,
        opaque_region_hash: 0,
        geometry_extension_hash: 0,
        generation: 1,
    };
    let cropped_signature = EglSceneSurfaceSignature {
        render_x: 5,
        render_y: 7,
        clip_x: 0,
        clip_y: 0,
        clip_width: 0,
        clip_height: 0,
        ..initial_signature
    };
    let key = EglSceneCacheKey::new(
        1280,
        800,
        9,
        120,
        &[initial_signature],
        OutputFramebufferOrigin::BottomLeft,
    );

    assert!(!key.is_current(
        1280,
        800,
        9,
        120,
        &[cropped_signature],
        OutputFramebufferOrigin::BottomLeft,
    ));
}

#[test]
fn scene_cache_key_invalidates_when_decoration_scene_changes() {
    let window_id = oblivion_one::compositor::WindowId::from_raw(21).expect("window id");
    let initial = DecorationSceneSnapshot::from_bounds(window_id, 7, 100, 80, 302, 227, 1);
    let changed = DecorationSceneSnapshot::from_bounds(window_id, 7, 100, 80, 302, 227, 2);
    let key = EglSceneCacheKey::new_with_decoration_snapshots(
        1280,
        800,
        9,
        120,
        &[],
        std::slice::from_ref(&initial),
        OutputFramebufferOrigin::BottomLeft,
    );

    assert!(key.is_current_with_decoration_snapshots(
        1280,
        800,
        9,
        120,
        &[],
        std::slice::from_ref(&initial),
        OutputFramebufferOrigin::BottomLeft,
    ));
    assert!(!key.is_current_with_decoration_snapshots(
        1280,
        800,
        9,
        120,
        &[],
        std::slice::from_ref(&changed),
        OutputFramebufferOrigin::BottomLeft,
    ));
}

#[test]
fn scene_cache_key_reuses_geometry_when_visible_buffer_identity_changes() {
    let initial = EglSceneSurfaceSignature {
        surface_id: 7,
        commit_sequence: 1,
        buffer_id: 11,
        buffer_width: 800,
        buffer_height: 600,
        buffer_scale: 1,
        buffer_transform: wayland_server::protocol::wl_output::Transform::Normal,
        x: 10,
        y: 20,
        width: 800,
        height: 600,
        render_x: 0,
        render_y: 0,
        clip_x: 0,
        clip_y: 0,
        clip_width: 0,
        clip_height: 0,
        opaque_region_hash: 0,
        geometry_extension_hash: 0,
        generation: 1,
    };
    let replacement = EglSceneSurfaceSignature {
        buffer_id: 12,
        ..initial
    };
    let key = EglSceneCacheKey::new(
        1280,
        800,
        9,
        120,
        &[initial],
        OutputFramebufferOrigin::BottomLeft,
    );

    assert!(key.is_current(
        1280,
        800,
        9,
        120,
        &[replacement],
        OutputFramebufferOrigin::BottomLeft,
    ));
}

#[test]
fn scene_cache_key_reuses_geometry_when_content_generation_changes() {
    let signature = EglSceneSurfaceSignature {
        surface_id: 7,
        commit_sequence: 1,
        buffer_id: 11,
        buffer_width: 800,
        buffer_height: 600,
        buffer_scale: 1,
        buffer_transform: wayland_server::protocol::wl_output::Transform::Normal,
        x: 10,
        y: 20,
        width: 800,
        height: 600,
        render_x: 0,
        render_y: 0,
        clip_x: 0,
        clip_y: 0,
        clip_width: 0,
        clip_height: 0,
        opaque_region_hash: 0,
        geometry_extension_hash: 0,
        generation: 1,
    };
    let key = EglSceneCacheKey::new(
        1280,
        800,
        9,
        120,
        &[signature],
        OutputFramebufferOrigin::BottomLeft,
    );

    assert!(key.is_current(
        1280,
        800,
        10,
        120,
        &[EglSceneSurfaceSignature {
            commit_sequence: 2,
            buffer_id: 12,
            generation: 2,
            ..signature
        }],
        OutputFramebufferOrigin::BottomLeft,
    ));
}

#[test]
fn scene_cache_hash_preserves_its_exact_surface_field_set() {
    let signature = EglSceneSurfaceSignature {
        surface_id: 7,
        commit_sequence: 1,
        buffer_id: 11,
        buffer_width: 800,
        buffer_height: 600,
        buffer_scale: 1,
        buffer_transform: wayland_server::protocol::wl_output::Transform::Normal,
        x: 10,
        y: 20,
        width: 800,
        height: 600,
        render_x: 0,
        render_y: 0,
        clip_x: 0,
        clip_y: 0,
        clip_width: 0,
        clip_height: 0,
        opaque_region_hash: 0,
        geometry_extension_hash: 0,
        generation: 1,
    };
    let key = EglSceneCacheKey::new(
        1280,
        800,
        9,
        120,
        &[signature],
        OutputFramebufferOrigin::BottomLeft,
    );
    let changed_but_unhashed = EglSceneSurfaceSignature {
        commit_sequence: 2,
        buffer_id: 12,
        generation: 2,
        ..signature
    };
    assert!(key.is_current(
        1280,
        800,
        9,
        120,
        &[changed_but_unhashed],
        OutputFramebufferOrigin::BottomLeft,
    ));

    let hashed_changes = [
        EglSceneSurfaceSignature {
            geometry_extension_hash: 1,
            ..signature
        },
        EglSceneSurfaceSignature {
            opaque_region_hash: 1,
            ..signature
        },
        EglSceneSurfaceSignature {
            surface_id: 8,
            ..signature
        },
        EglSceneSurfaceSignature {
            buffer_width: 801,
            ..signature
        },
        EglSceneSurfaceSignature {
            buffer_height: 601,
            ..signature
        },
        EglSceneSurfaceSignature {
            buffer_scale: 2,
            ..signature
        },
        EglSceneSurfaceSignature {
            buffer_transform: wayland_server::protocol::wl_output::Transform::Flipped,
            ..signature
        },
        EglSceneSurfaceSignature { x: 11, ..signature },
        EglSceneSurfaceSignature { y: 21, ..signature },
        EglSceneSurfaceSignature {
            width: 801,
            ..signature
        },
        EglSceneSurfaceSignature {
            height: 601,
            ..signature
        },
        EglSceneSurfaceSignature {
            render_x: 1,
            ..signature
        },
        EglSceneSurfaceSignature {
            render_y: 1,
            ..signature
        },
        EglSceneSurfaceSignature {
            clip_x: 1,
            ..signature
        },
        EglSceneSurfaceSignature {
            clip_y: 1,
            ..signature
        },
        EglSceneSurfaceSignature {
            clip_width: 1,
            ..signature
        },
        EglSceneSurfaceSignature {
            clip_height: 1,
            ..signature
        },
    ];
    for changed in hashed_changes {
        assert!(!key.is_current(
            1280,
            800,
            9,
            120,
            &[changed],
            OutputFramebufferOrigin::BottomLeft,
        ));
    }
}

#[test]
fn scene_cache_key_invalidates_when_framebuffer_origin_changes() {
    let signature = EglSceneSurfaceSignature {
        surface_id: 7,
        commit_sequence: 1,
        buffer_id: 11,
        buffer_width: 800,
        buffer_height: 600,
        buffer_scale: 1,
        buffer_transform: wayland_server::protocol::wl_output::Transform::Normal,
        x: 10,
        y: 20,
        width: 800,
        height: 600,
        render_x: 0,
        render_y: 0,
        clip_x: 0,
        clip_y: 0,
        clip_width: 0,
        clip_height: 0,
        opaque_region_hash: 0,
        geometry_extension_hash: 0,
        generation: 1,
    };
    let key = EglSceneCacheKey::new(
        1280,
        800,
        9,
        120,
        &[signature],
        OutputFramebufferOrigin::BottomLeft,
    );

    assert!(!key.is_current(
        1280,
        800,
        9,
        120,
        &[signature],
        OutputFramebufferOrigin::TopLeftScanout,
    ));
}

#[test]
fn scene_cache_key_invalidates_when_presentation_geometry_changes() {
    let key = EglSceneCacheKey::new_with_presentation(
        1280,
        800,
        9,
        120,
        &[],
        11,
        OutputFramebufferOrigin::BottomLeft,
    );

    assert!(key.is_current_with_decorations(
        1280,
        800,
        9,
        120,
        &[],
        &[],
        &[],
        11,
        OutputFramebufferOrigin::BottomLeft,
    ));
    assert!(!key.is_current_with_decorations(
        1280,
        800,
        9,
        120,
        &[],
        &[],
        &[],
        12,
        OutputFramebufferOrigin::BottomLeft,
    ));
}

#[test]
fn scene_cache_key_invalidates_when_dock_overlay_partition_changes() {
    let surface = EglSceneSurfaceSignature {
        surface_id: 703,
        commit_sequence: 1,
        buffer_id: 11,
        buffer_width: 64,
        buffer_height: 64,
        buffer_scale: 1,
        buffer_transform: wayland_server::protocol::wl_output::Transform::Normal,
        x: 608,
        y: 368,
        width: 64,
        height: 64,
        render_x: 608,
        render_y: 368,
        clip_x: 0,
        clip_y: 0,
        clip_width: 0,
        clip_height: 0,
        opaque_region_hash: 0,
        geometry_extension_hash: 0,
        generation: 1,
    };
    let surfaces = std::slice::from_ref(&surface);
    let base = EglSceneCacheKey::new_with_decorations_and_external_overlay_ids(
        1280,
        800,
        9,
        120,
        surfaces,
        11,
        &[],
        &[],
        &[],
        OutputFramebufferOrigin::BottomLeft,
    );
    let promoted = EglSceneCacheKey::new_with_decorations_and_external_overlay_ids(
        1280,
        800,
        9,
        120,
        surfaces,
        11,
        &[703],
        &[],
        &[],
        OutputFramebufferOrigin::BottomLeft,
    );
    let restored = EglSceneCacheKey::new_with_decorations_and_external_overlay_ids(
        1280,
        800,
        9,
        120,
        surfaces,
        11,
        &[],
        &[],
        &[],
        OutputFramebufferOrigin::BottomLeft,
    );

    assert!(!base.is_current_with_decorations_and_external_overlay_ids(
        1280,
        800,
        9,
        120,
        surfaces,
        &[703],
        &[],
        &[],
        11,
        OutputFramebufferOrigin::BottomLeft,
    ));
    assert!(
        promoted.is_current_with_decorations_and_external_overlay_ids(
            1280,
            800,
            9,
            120,
            surfaces,
            &[703],
            &[],
            &[],
            11,
            OutputFramebufferOrigin::BottomLeft,
        )
    );
    assert!(
        !promoted.is_current_with_decorations_and_external_overlay_ids(
            1280,
            800,
            9,
            120,
            surfaces,
            &[],
            &[],
            &[],
            11,
            OutputFramebufferOrigin::BottomLeft,
        )
    );
    assert!(
        restored.is_current_with_decorations_and_external_overlay_ids(
            1280,
            800,
            9,
            120,
            surfaces,
            &[],
            &[],
            &[],
            11,
            OutputFramebufferOrigin::BottomLeft,
        )
    );
}

#[test]
fn special_workspace_dim_command_precedes_anchor_group_in_egl_scene() {
    let mut harness = GlesEffectTestHarness::new(320, 200);
    let surfaces = vec![test_shm_surface(RenderableSurfaceDamage::full())];
    let surface_id = surfaces[0].surface_id;
    let signatures = egl_scene_surface_signatures(&surfaces);
    let dim_layer = EglDrawLayer::SolidRgba(0x3300_0000);

    harness.renderer.scene_state.rebuild_scene_commands(
        320,
        200,
        &surfaces,
        &[],
        &[],
        1,
        1.0,
        1,
        &signatures,
        &[],
        0,
        &[],
        &[],
        &HashMap::new(),
        oblivion_one::compositor::SpecialWorkspaceDim::new(0.2, Some(surface_id)),
        None,
        OutputFramebufferOrigin::BottomLeft,
    );
    let scene = &harness.renderer.scene_state;
    let layers = scene.commands.iter().map(|c| c.layer).collect::<Vec<_>>();
    assert_eq!(layers.len(), 3, "background, dim, surface");
    // Every command, the background and the dim included, has its own opacity.
    assert_eq!(scene.presentation_opacities.len(), layers.len());
    assert_eq!(layers[1], dim_layer, "dim sits directly before the anchor");
    assert_eq!(
        scene.commands[1].bounds,
        EglRect::new(0.0, 0.0, 320.0, 200.0)
    );

    harness.renderer.scene_state.rebuild_scene_commands(
        320,
        200,
        &surfaces,
        &[],
        &[],
        2,
        1.0,
        1,
        &signatures,
        &[],
        0,
        &[],
        &[],
        &HashMap::new(),
        oblivion_one::compositor::SpecialWorkspaceDim::new(0.2, None),
        None,
        OutputFramebufferOrigin::BottomLeft,
    );
    let scene = &harness.renderer.scene_state;
    assert_eq!(scene.commands.len(), 3);
    assert_eq!(
        scene.commands[2].layer, dim_layer,
        "unanchored dim follows every group"
    );
}

#[test]
fn wallpaper_echo_draws_a_second_copy_one_cell_away() {
    let mut harness = GlesEffectTestHarness::new(320, 200);
    let surfaces = vec![test_shm_surface(RenderableSurfaceDamage::full())];
    let signatures = egl_scene_surface_signatures(&surfaces);
    let echo = oblivion_one::compositor::WallpaperEcho {
        owner_roots: vec![7],
        offset_x: 320.0,
    };

    harness.renderer.scene_state.rebuild_scene_commands(
        320,
        200,
        &surfaces,
        &[],
        &[],
        1,
        1.0,
        1,
        &signatures,
        &[],
        0,
        &[],
        &[],
        &HashMap::new(),
        oblivion_one::compositor::SpecialWorkspaceDim::default(),
        Some(&echo),
        OutputFramebufferOrigin::BottomLeft,
    );

    let scene = &harness.renderer.scene_state;
    // Output background, the wallpaper, and its echo.
    assert_eq!(scene.commands.len(), 3);
    assert_eq!(scene.presentation_opacities.len(), scene.commands.len());
    let (wallpaper, copy) = (&scene.commands[1], &scene.commands[2]);
    assert_eq!(copy.bounds.x() - wallpaper.bounds.x(), 320.0);
    assert_eq!(copy.bounds.y(), wallpaper.bounds.y());
    assert_eq!(copy.visual_group, wallpaper.visual_group);
}

#[test]
fn window_preview_renders_selected_pixels_without_the_occluding_window() {
    assert_window_preview_alpha(u32::MAX, [255, 0, 0, 255]);
}

#[test]
fn alpha_modifier_window_preview_preserves_premultiplied_pixels() {
    assert_window_preview_alpha(u32::MAX / 2, [128, 0, 0, 128]);
    assert_window_preview_alpha(0, [0, 0, 0, 0]);
}

fn assert_window_preview_alpha(alpha_multiplier: u32, expected: [u8; 4]) {
    let mut harness = GlesEffectTestHarness::new(32, 32);
    let mut buffer_ids = BufferIdAllocator::default();
    let mut selected = lifecycle_test_surface(9201, 100, 80, 18, 12, 0xffff_0000, &mut buffer_ids);
    selected.alpha_multiplier = alpha_multiplier;
    let occluder = lifecycle_test_surface(9202, 100, 80, 18, 12, 0xff00_00ff, &mut buffer_ids);
    let window_id = oblivion_one::compositor::WindowId::from_raw(9201).unwrap();
    let socket_name = format!(
        "typhon-window-preview-pixels-{}-{alpha_multiplier}",
        std::process::id()
    );
    let mut server =
        oblivion_one::compositor::OwnCompositorServer::bind_cpu_composition(&socket_name).unwrap();
    server.install_native_frame_test_scene(vec![selected, occluder], &[(9201, window_id)], None);
    let source = server.window_preview_source(window_id, 9, 6).unwrap();
    assert_eq!((source.width, source.height), (9, 6));
    let scene = crate::native_output::ResolvedNativeFrameScene::for_window_preview(&server, source);
    let input = crate::native_output::NativeInputState::new(32, 32);
    let mut frame_renderer = crate::native_output::NativeFrameRenderer::default();
    let request = frame_renderer.egl_scene_draw_request(
        32,
        32,
        &scene,
        &server,
        &input,
        crate::native_output::NativeCursorRenderMode::Hardware,
        Some(OutputDamage::Full),
    );
    let pixels = harness
        .renderer
        .capture_scene(
            &harness.egl,
            harness.display,
            request,
            OutputFramebufferOrigin::BottomLeft,
            false,
        )
        .unwrap();
    assert_eq!(pixels.len(), 9 * 6 * 4);
    for y in 0..6 {
        for x in 0..9 {
            let start = (y * 9 + x) * 4;
            let pixel = &pixels[start..start + 4];
            if alpha_multiplier == 0 || alpha_multiplier == u32::MAX {
                assert_eq!(pixel, &expected);
            } else {
                // GLES normalized-target conversion can round a half-level
                // differently between drivers. Preserve exact premultiplication
                // and channel isolation, allowing only one quantization level.
                assert_eq!(pixel[0], pixel[3]);
                assert_eq!(&pixel[1..3], &[0, 0]);
                assert!(pixel[3].abs_diff(expected[3]) <= 1, "{pixel:?}");
            }
        }
    }

    // Exercise the GPU destination path with a regular framebuffer, then
    // read only in the test to compare the result against SHM capture.
    let texture = create_effect_test_texture(&harness.gl, 9, 6, &[0; 9 * 6 * 4]);
    let target = unsafe { harness.gl.create_framebuffer().unwrap() };
    unsafe {
        harness.gl.bind_framebuffer(glow::FRAMEBUFFER, Some(target));
        harness.gl.framebuffer_texture_2d(
            glow::FRAMEBUFFER,
            glow::COLOR_ATTACHMENT0,
            glow::TEXTURE_2D,
            Some(texture),
            0,
        );
        assert_eq!(
            harness.gl.check_framebuffer_status(glow::FRAMEBUFFER),
            glow::FRAMEBUFFER_COMPLETE
        );
        harness.gl.bind_framebuffer(glow::FRAMEBUFFER, None);
    }
    let request = frame_renderer.egl_scene_draw_request(
        32,
        32,
        &scene,
        &server,
        &input,
        crate::native_output::NativeCursorRenderMode::Hardware,
        Some(OutputDamage::Full),
    );
    harness
        .renderer
        .capture_window_to_framebuffer(&harness.egl, harness.display, request, target)
        .unwrap();
    unsafe {
        harness.gl.bind_framebuffer(glow::FRAMEBUFFER, Some(target));
    }
    let gpu_pixels = read_effect_test_pixels(&harness.gl, 9, 6);
    assert_eq!(gpu_pixels, pixels);
    unsafe {
        harness.gl.bind_framebuffer(glow::FRAMEBUFFER, None);
        harness.gl.delete_framebuffer(target);
        harness.gl.delete_texture(texture);
    }
}

#[test]
fn real_gles_corner_mask_clears_corners_and_keeps_the_interior() {
    use crate::egl_renderer::geometry::corner_mask_for_rect;
    let mut harness = GlesEffectTestHarness::new(16, 16);
    let key = rgba_to_pixel([255, 0, 0, 255]);
    let pixels = [255, 0, 0, 255].repeat(16 * 16);
    let texture = create_effect_test_texture(&harness.gl, 16, 16, &pixels);
    harness
        .renderer
        .resources
        .test_install_decoration_texture(EglDrawLayer::SolidRgba(key), texture);

    for (radius, corner_alpha) in [(6.0_f32, 0u8), (0.0, 255)] {
        let scene = &mut harness.renderer.scene_state;
        scene.vertices.clear();
        scene.commands.clear();
        let frame = EglRect::new(0.0, 0.0, 16.0, 16.0);
        push_draw_command(
            &mut scene.vertices,
            &mut scene.commands,
            EglDrawLayer::SolidRgba(key),
            frame,
            16,
            16,
            OutputFramebufferOrigin::BottomLeft,
        );
        scene.commands[0].corner_mask =
            corner_mask_for_rect(frame, radius, 16, 16, OutputFramebufferOrigin::BottomLeft);
        scene.presentation_opacities = vec![1.0];
        scene.scene_geometry_dirty = true;
        unsafe {
            harness.gl.disable(glow::SCISSOR_TEST);
            harness.gl.clear_color(0.0, 0.0, 0.0, 0.0);
            harness.gl.clear(glow::COLOR_BUFFER_BIT);
        }
        harness
            .renderer
            .draw_command_batch(true, None)
            .expect("masked scene draws");
        let pixels = read_effect_test_pixels(&harness.gl, 16, 16);
        for (x, y) in [(0, 0), (15, 0), (0, 15), (15, 15)] {
            assert_eq!(pixels[((y * 16 + x) * 4 + 3) as usize], corner_alpha);
        }
        assert_effect_test_pixel(&pixels, 16, 8, 8, [255, 0, 0, 255]);
        assert_effect_test_pixel(&pixels, 16, 8, 0, [255, 0, 0, 255]);
    }
    unsafe { harness.gl.delete_texture(texture) };
}

#[test]
fn real_gles_window_shadow_falls_off_outside_and_is_cut_inside_the_window() {
    use crate::egl_renderer::geometry::shadow_for_frame;
    let mut harness = GlesEffectTestHarness::new(32, 32);
    let key = rgba_to_pixel([0, 0, 0, 255]);
    let pixels = [0, 0, 0, 255].repeat(32 * 32);
    let texture = create_effect_test_texture(&harness.gl, 32, 32, &pixels);
    harness
        .renderer
        .resources
        .test_install_decoration_texture(EglDrawLayer::SolidRgba(key), texture);

    // Window rows 8..24 are symmetric about the output centre, so the check
    // does not depend on the framebuffer row order.
    let window = EglRect::new(10.0, 8.0, 12.0, 16.0);
    let (quad, shadow) = shadow_for_frame(
        window,
        2.0,
        0.0,
        6.0,
        1.0,
        32,
        32,
        OutputFramebufferOrigin::BottomLeft,
    )
    .expect("shadow for the test window");
    let scene = &mut harness.renderer.scene_state;
    scene.vertices.clear();
    scene.commands.clear();
    push_draw_command(
        &mut scene.vertices,
        &mut scene.commands,
        EglDrawLayer::SolidRgba(key),
        quad,
        32,
        32,
        OutputFramebufferOrigin::BottomLeft,
    );
    scene.commands[0].shadow_mask = Some(shadow);
    scene.presentation_opacities = vec![1.0];
    scene.scene_geometry_dirty = true;
    unsafe {
        harness.gl.disable(glow::SCISSOR_TEST);
        harness.gl.clear_color(0.0, 0.0, 0.0, 0.0);
        harness.gl.clear(glow::COLOR_BUFFER_BIT);
    }
    harness
        .renderer
        .draw_command_batch(true, None)
        .expect("shadowed scene draws");
    let pixels = read_effect_test_pixels(&harness.gl, 32, 32);
    let alpha = |x: u32, y: u32| pixels[((y * 32 + x) * 4 + 3) as usize];
    // Just outside the left and right edges the falloff is still strong.
    assert!((200..=250).contains(&alpha(9, 16)), "left {}", alpha(9, 16));
    assert!(
        (200..=250).contains(&alpha(22, 16)),
        "right {}",
        alpha(22, 16)
    );
    // The window body is cut out of the shadow, and the far field is empty.
    assert_eq!(alpha(15, 16), 0);
    assert_eq!(alpha(11, 16), 0);
    assert_eq!(alpha(1, 16), 0);
    assert_eq!(alpha(0, 0), 0);
    unsafe { harness.gl.delete_texture(texture) };
}

#[test]
fn real_gles_screenshot_scene_draw_keeps_windows_next_to_their_shadow() {
    // A screenshot sets `capture_in_progress` but draws the scene with the
    // ordinary scene program; the per-command uniforms must still target that
    // program, or the shadow and window uniforms land on the wrong slots.
    use crate::egl_renderer::geometry::{corner_mask_for_rect, shadow_for_frame};
    let mut harness = GlesEffectTestHarness::new(32, 32);
    let shadow_key = rgba_to_pixel([0, 0, 0, 128]);
    let window_key = rgba_to_pixel([255, 0, 0, 255]);
    let shadow_texture = create_effect_test_texture(&harness.gl, 1, 1, &[0, 0, 0, 128]);
    let window_texture = create_effect_test_texture(&harness.gl, 1, 1, &[255, 0, 0, 255]);
    harness
        .renderer
        .resources
        .test_install_decoration_texture(EglDrawLayer::SolidRgba(shadow_key), shadow_texture);
    harness
        .renderer
        .resources
        .test_install_decoration_texture(EglDrawLayer::SolidRgba(window_key), window_texture);

    let window = EglRect::new(8.0, 8.0, 16.0, 16.0);
    let (quad, shadow) = shadow_for_frame(
        window,
        3.0,
        0.0,
        6.0,
        1.0,
        32,
        32,
        OutputFramebufferOrigin::BottomLeft,
    )
    .expect("shadow for the test window");
    let scene = &mut harness.renderer.scene_state;
    scene.vertices.clear();
    scene.commands.clear();
    for (layer, rect) in [
        (EglDrawLayer::SolidRgba(shadow_key), quad),
        (EglDrawLayer::SolidRgba(window_key), window),
    ] {
        push_draw_command(
            &mut scene.vertices,
            &mut scene.commands,
            layer,
            rect,
            32,
            32,
            OutputFramebufferOrigin::BottomLeft,
        );
    }
    scene.commands[0].shadow_mask = Some(shadow);
    scene.commands[1].corner_mask =
        corner_mask_for_rect(window, 3.0, 32, 32, OutputFramebufferOrigin::BottomLeft);
    scene.presentation_opacities = vec![1.0, 1.0];
    scene.scene_geometry_dirty = true;
    harness.renderer.effect_runtime.capture_in_progress = true;
    unsafe {
        harness.gl.disable(glow::SCISSOR_TEST);
        harness.gl.clear_color(0.0, 0.0, 0.0, 0.0);
        harness.gl.clear(glow::COLOR_BUFFER_BIT);
    }
    harness
        .renderer
        .draw_command_batch(true, None)
        .expect("screenshot scene draws");
    harness.renderer.effect_runtime.capture_in_progress = false;
    let pixels = read_effect_test_pixels(&harness.gl, 32, 32);
    // The window body is drawn in full, its rounded corner is cut, and the
    // shadow is faded instead of a flat rectangle.
    assert_effect_test_pixel(&pixels, 32, 16, 16, [255, 0, 0, 255]);
    let alpha = |x: u32, y: u32| pixels[((y * 32 + x) * 4 + 3) as usize];
    assert!(alpha(8, 8) < 255, "corner {}", alpha(8, 8));
    assert!(alpha(7, 16) > 0, "shadow next to the window");
    assert_eq!(alpha(0, 16), 0, "shadow beyond its range");
    unsafe {
        harness.gl.delete_texture(shadow_texture);
        harness.gl.delete_texture(window_texture);
    }
}

#[test]
fn real_gles_vertex_stream_retains_geometry_and_rotates_without_corruption() {
    let mut harness = GlesEffectTestHarness::new(16, 16);
    let key = rgba_to_pixel([255, 0, 0, 255]);
    let texture = create_effect_test_texture(&harness.gl, 1, 1, &[255, 0, 0, 255]);
    harness
        .renderer
        .resources
        .test_install_decoration_texture(EglDrawLayer::SolidRgba(key), texture);
    unsafe {
        harness.gl.disable(glow::SCISSOR_TEST);
        harness.gl.clear_color(0.0, 0.0, 0.0, 0.0);
        harness.gl.clear(glow::COLOR_BUFFER_BIT);
    }

    let mut first_slot = None;
    let mut second_slot = None;
    // Multiple uploads within one GPU command stream: prior draws must retain
    // their own vertices even as the ring wraps or falls back to mutable storage.
    for x in 0..16 {
        let scene = &mut harness.renderer.scene_state;
        scene.vertices.clear();
        scene.commands.clear();
        push_draw_command(
            &mut scene.vertices,
            &mut scene.commands,
            EglDrawLayer::SolidRgba(key),
            EglRect::new(x as f32, 0.0, 1.0, 16.0),
            16,
            16,
            OutputFramebufferOrigin::BottomLeft,
        );
        scene.presentation_opacities = vec![1.0];
        scene.scene_geometry_dirty = true;
        harness
            .renderer
            .draw_command_batch(true, None)
            .expect("scene draws");
        let slot = harness
            .renderer
            .scene_state
            .scene_vertex_stream
            .test_active_slot();
        if x == 0 {
            first_slot = slot;
        }
        if x == 1 {
            second_slot = slot;
        }
    }
    if first_slot.is_some() {
        assert!(second_slot.is_some());
        assert_ne!(first_slot, second_slot);
    }
    let pixels = read_effect_test_pixels(&harness.gl, 16, 16);
    for x in 0..16 {
        assert_effect_test_pixel(&pixels, 16, x, 8, [255, 0, 0, 255]);
    }

    // Clean geometry must remain bound to its original slot on subsequent draws.
    let slot = harness
        .renderer
        .scene_state
        .scene_vertex_stream
        .test_active_slot();
    unsafe {
        harness.gl.clear(glow::COLOR_BUFFER_BIT);
    }
    harness
        .renderer
        .draw_command_batch(true, None)
        .expect("retained scene draws");
    assert_eq!(
        slot,
        harness
            .renderer
            .scene_state
            .scene_vertex_stream
            .test_active_slot()
    );
    let pixels = read_effect_test_pixels(&harness.gl, 16, 16);
    assert_effect_test_pixel(&pixels, 16, 15, 8, [255, 0, 0, 255]);
    assert_effect_test_pixel(&pixels, 16, 0, 8, [0, 0, 0, 0]);
    assert_eq!(unsafe { harness.gl.get_error() }, glow::NO_ERROR);
    unsafe {
        harness.gl.delete_texture(texture);
    }
}

#[cfg(feature = "wallpaper-runtime")]
#[test]
fn native_wallpaper_texture_is_composed_as_output_background() {
    let mut harness = GlesEffectTestHarness::new(4, 4);
    let texture = create_effect_test_texture(&harness.gl, 1, 1, &[41, 92, 143, 255]);
    harness
        .renderer
        .resources
        .set_wallpaper_texture(Some(texture));
    let scene = &mut harness.renderer.scene_state;
    scene.vertices.clear();
    scene.commands.clear();
    push_output_background_command(
        &mut scene.vertices,
        &mut scene.commands,
        4,
        4,
        OutputFramebufferOrigin::BottomLeft,
    );
    scene.presentation_opacities = vec![1.0];
    scene
        .scene_region_plan
        .build(&scene.commands, &[OutputRect::new(0, 0, 4, 4)]);
    unsafe {
        harness.gl.disable(glow::SCISSOR_TEST);
        harness.gl.clear_color(0.0, 0.0, 0.0, 1.0);
        harness.gl.clear(glow::COLOR_BUFFER_BIT);
    }
    harness
        .renderer
        .effect_execution_context()
        .draw_scene_region_plan()
        .expect("wallpaper background draws");
    let pixels = read_effect_test_pixels(&harness.gl, 4, 4);
    assert_effect_test_pixel(&pixels, 4, 1, 1, [41, 92, 143, 255]);
    use crate::egl_renderer::wallpaper_color::{Active, Adjustment};
    harness.renderer.scene_state.wallpaper_color = Some(Active {
        layer: EglDrawLayer::Solid(compositor::ServerFrameColor::OutputBackground),
        value: Adjustment {
            saturation: 0,
            ..Default::default()
        },
    });
    harness
        .renderer
        .effect_execution_context()
        .draw_scene_region_plan()
        .expect("color-adjusted wallpaper draws");
    let pixels = read_effect_test_pixels(&harness.gl, 4, 4);
    assert_effect_test_pixel(&pixels, 4, 1, 1, [85, 85, 85, 255]);
    harness.renderer.scene_state.wallpaper_color = None;
    harness
        .renderer
        .effect_execution_context()
        .draw_scene_region_plan()
        .expect("neutral wallpaper draws");
    let pixels = read_effect_test_pixels(&harness.gl, 4, 4);
    assert_effect_test_pixel(&pixels, 4, 1, 1, [41, 92, 143, 255]);

    let lock_texture = create_effect_test_texture(&harness.gl, 1, 1, &[255, 0, 0, 255]);
    let resources = &mut harness.renderer.resources;
    resources.test_set_static_texture(lock_texture, None, true);
    resources.set_lock_wallpaper(true, false);
    harness.renderer.scene_state.wallpaper_color = Some(Active {
        layer: resources.wallpaper_color_layer(Some(41)).unwrap(),
        value: Adjustment {
            saturation: 0,
            ..Default::default()
        },
    });
    harness
        .renderer
        .effect_execution_context()
        .draw_scene_region_plan()
        .expect("color-adjusted lock wallpaper draws");
    let pixels = read_effect_test_pixels(&harness.gl, 4, 4);
    assert_effect_test_pixel(&pixels, 4, 1, 1, [54, 54, 54, 255]);

    harness.renderer.resources.set_lock_wallpaper(true, true);
    harness
        .renderer
        .effect_execution_context()
        .draw_scene_region_plan()
        .expect("color-adjusted animated lock wallpaper draws");
    let pixels = read_effect_test_pixels(&harness.gl, 4, 4);
    assert_effect_test_pixel(&pixels, 4, 1, 1, [85, 85, 85, 255]);

    harness.renderer.resources.set_wallpaper_texture(None);
    unsafe {
        harness.gl.delete_texture(texture);
    }
}

#[cfg(feature = "wallpaper-runtime")]
#[test]
#[ignore = "requires a live Waywallen daemon and an EGL context with native fence support"]
fn native_wallpaper_live_dma_buf_composition() {
    use std::time::{Duration, Instant};
    let mut harness = GlesEffectTestHarness::new(320, 180);
    eprintln!(
        "wallpaper qualification GL: {:?}",
        harness.renderer.renderer_info()
    );
    harness.renderer.wallpaper.enable_for_test();
    let deadline = Instant::now() + Duration::from_secs(15);
    let mut frames = 0;
    while Instant::now() < deadline && frames < 20 {
        if harness
            .renderer
            .wallpaper
            .pump(&harness.egl, harness.display, &harness.gl, (320, 180))
        {
            if let Some(texture) = harness.renderer.wallpaper.texture() {
                harness
                    .renderer
                    .resources
                    .set_wallpaper_texture(Some(texture));
                let scene = &mut harness.renderer.scene_state;
                scene.vertices.clear();
                scene.commands.clear();
                push_output_background_command(
                    &mut scene.vertices,
                    &mut scene.commands,
                    320,
                    180,
                    OutputFramebufferOrigin::BottomLeft,
                );
                scene.presentation_opacities = vec![1.0];
                scene
                    .scene_region_plan
                    .build(&scene.commands, &[OutputRect::new(0, 0, 320, 180)]);
                unsafe {
                    harness.gl.disable(glow::SCISSOR_TEST);
                    harness.gl.clear_color(0.0, 0.0, 0.0, 1.0);
                    harness.gl.clear(glow::COLOR_BUFFER_BIT);
                }
                harness
                    .renderer
                    .effect_execution_context()
                    .draw_scene_region_plan()
                    .expect("wallpaper draws");
                frames += 1;
            }
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(frames, 20, "expected 20 composed frames");
    let pixels = read_effect_test_pixels(&harness.gl, 320, 180);
    assert!(
        pixels
            .chunks_exact(4)
            .any(|p| p[0] != 0 || p[1] != 0 || p[2] != 0),
        "wallpaper produced non-black pixels"
    );
    eprintln!("wallpaper live composition: {frames} frames");
}

#[cfg(feature = "vulkan-yuv-qualification")]
#[test]
#[ignore = "real NVIDIA DMA-BUF external texture qualification"]
fn external_yuv_mixed_rgb_scene_region_and_legacy_preserve_pixels() {
    use oblivion_one::render_backend::{
        buffer::CommittedSurfaceBuffer,
        vulkan_yuv::{VulkanYuvBackend, qualification},
        yuv::{Chroma420Location, Yuv420Conversion, Yuv420Format},
    };
    use std::os::unix::fs::MetadataExt;
    let mut h = GlesEffectTestHarness::new(128, 64);
    h.install_texture_backed_output();
    let node = std::fs::metadata("/dev/dri/renderD128").unwrap().rdev();
    let producer =
        VulkanYuvBackend::new(libc::major(node).into(), libc::minor(node).into()).unwrap();
    let source = qualification::exported_source_sized(
        &producer,
        Yuv420Format::Nv12,
        0,
        oblivion_one::render_backend::buffer::BufferSize::new(64, 64).unwrap(),
        [126, 128, 128],
    )
    .unwrap();
    let mut ids = BufferIdAllocator::default();
    let mut yuv = lifecycle_test_surface_fixture(9910, 0, 0, 64, 64, 0xff000000, &mut ids);
    yuv.buffer = CommittedSurfaceBuffer::dmabuf_handle(ids.allocate().unwrap(), source);
    let conversion = Yuv420Conversion {
        chroma_location: Chroma420Location::Type1,
        ..Yuv420Conversion::default_for(Yuv420Format::Nv12)
    };
    yuv.buffer.set_yuv_conversion(Some(conversion));
    let rgb = rgba_to_pixel([0, 0, 255, 255]);
    let red = rgba_to_pixel([255, 0, 0, 255]);
    let blue_tex = create_effect_test_texture(&h.gl, 1, 1, &[0, 0, 255, 255]);
    let red_tex = create_effect_test_texture(&h.gl, 1, 1, &[255, 0, 0, 255]);
    h.renderer
        .resources
        .test_install_decoration_texture(EglDrawLayer::SolidRgba(rgb), blue_tex);
    h.renderer
        .resources
        .test_install_decoration_texture(EglDrawLayer::SolidRgba(red), red_tex);
    let scene = &mut h.renderer.scene_state;
    scene.vertices.clear();
    scene.commands.clear();
    for (layer, x, width) in [
        (EglDrawLayer::SolidRgba(red), 0.0, 32.0),
        (EglDrawLayer::Surface(9910), 32.0, 64.0),
        (EglDrawLayer::SolidRgba(rgb), 96.0, 32.0),
    ] {
        push_draw_command(
            &mut scene.vertices,
            &mut scene.commands,
            layer,
            EglRect::new(x, 0.0, width, 64.0),
            128,
            64,
            OutputFramebufferOrigin::BottomLeft,
        );
    }
    scene.presentation_opacities = vec![1.0; 3];
    scene
        .scene_region_plan
        .build(&scene.commands, &[OutputRect::new(0, 0, 128, 64)]);
    scene.scene_geometry_dirty = true;
    let mut reference = None;
    for region in [false, true] {
        assert!(
            h.renderer
                .resources
                .test_prepare_external_yuv(&h.gl, &h.egl, h.display, &yuv)
                .unwrap(),
            "qualified external texture must be selected"
        );
        h.renderer.establish_ordinary_scene_state();
        unsafe {
            h.gl.disable(glow::SCISSOR_TEST);
            h.gl.clear_color(0.0, 0.0, 0.0, 0.0);
            h.gl.clear(glow::COLOR_BUFFER_BIT);
        }
        if region {
            h.renderer
                .effect_execution_context()
                .draw_scene_region_plan()
                .unwrap();
        } else {
            h.renderer.draw_command_batch(true, None).unwrap();
        }
        h.renderer
            .resources
            .finish_external_yuv_frame(&h.gl, &h.egl, h.display);
        assert!(
            h.renderer
                .resources
                .texture_view()
                .external_yuv_for_surface(9910)
                .is_none()
        );
        let pixels = read_effect_test_pixels(&h.gl, 128, 64);
        assert_effect_test_pixel(&pixels, 128, 10, 32, [255, 0, 0, 255]);
        assert_effect_test_pixel(&pixels, 128, 110, 32, [0, 0, 255, 255]);
        let middle = &pixels[(32 * 128 + 64) * 4..][..4];
        assert!(
            middle[..3].iter().all(|p| p.abs_diff(128) <= 2) && middle[3] == 255,
            "{middle:?}"
        );
        assert_eq!(unsafe { h.gl.get_error() }, glow::NO_ERROR);
        if let Some(reference) = reference.as_ref() {
            assert_eq!(reference, &pixels);
        } else {
            reference = Some(pixels);
        }
    }

    // Compare a cropped capture replay (the input to backdrop blur) with an
    // ordinary RGB reference, including presentation opacity and intrinsic alpha.
    let gray = rgba_to_pixel([128, 128, 128, 255]);
    let gray_tex = create_effect_test_texture(&h.gl, 1, 1, &[128, 128, 128, 255]);
    h.renderer
        .resources
        .test_install_decoration_texture(EglDrawLayer::SolidRgba(gray), gray_tex);
    let domain = oblivion_one::effects::EffectRect::new(16, 8, 96, 48).unwrap();
    let mut capture_reference = None;
    for direct in [false, true] {
        h.renderer.scene_state.commands[1].layer = if direct {
            EglDrawLayer::Surface(9910)
        } else {
            EglDrawLayer::SolidRgba(gray)
        };
        h.renderer.scene_state.commands[1].surface_alpha = 0.75;
        h.renderer.scene_state.presentation_opacities[1] = 0.5;
        if direct {
            assert!(
                h.renderer
                    .resources
                    .test_prepare_external_yuv(&h.gl, &h.egl, h.display, &yuv)
                    .unwrap()
            );
        }
        h.renderer.establish_ordinary_scene_state();
        let program = h.renderer.effect_runtime.capture_program;
        unsafe {
            h.gl.viewport(0, 0, 96, 48);
            h.gl.disable(glow::SCISSOR_TEST);
            h.gl.clear_color(0.0, 0.0, 0.0, 0.0);
            h.gl.clear(glow::COLOR_BUFFER_BIT);
            h.gl.use_program(Some(program));
            h.gl.uniform_2_f32(
                h.gl.get_uniform_location(program, "u_capture_output_size")
                    .as_ref(),
                128.0,
                64.0,
            );
            h.gl.uniform_4_f32(
                h.gl.get_uniform_location(program, "u_capture_domain")
                    .as_ref(),
                16.0,
                8.0,
                96.0,
                48.0,
            );
            h.gl.uniform_1_i32(
                h.gl.get_uniform_location(program, "u_capture_origin_bottom_left")
                    .as_ref(),
                1,
            );
        }
        h.renderer
            .effect_execution_context()
            .draw_capture_commands_for_regions(
                &[0, 1, 2],
                &[OutputRect::new(16, 8, 96, 48)],
                domain,
                (96, 48),
                OutputFramebufferOrigin::BottomLeft,
                false,
            )
            .unwrap();
        assert_eq!(
            unsafe { h.gl.get_parameter_i32(glow::CURRENT_PROGRAM) } as u32,
            program.0.get()
        );
        h.renderer
            .resources
            .finish_external_yuv_frame(&h.gl, &h.egl, h.display);
        assert_eq!(unsafe { h.gl.get_error() }, glow::NO_ERROR);
        let pixels = read_effect_test_pixels(&h.gl, 96, 48);
        assert_effect_test_pixel(&pixels, 96, 5, 20, [255, 0, 0, 255]);
        assert_effect_test_pixel(&pixels, 96, 90, 20, [0, 0, 255, 255]);
        let middle = &pixels[(20 * 96 + 48) * 4..][..4];
        assert!(
            middle
                .iter()
                .zip([48u8, 48, 48, 96])
                .all(|(a, b)| a.abs_diff(b) <= 2),
            "{middle:?}"
        );
        if let Some(reference) = capture_reference.as_ref() {
            assert!(
                pixels
                    .iter()
                    .zip(reference)
                    .all(|(a, b): (&u8, &u8)| a.abs_diff(*b) <= 2),
                "cropped capture differs from RGB reference"
            );
        } else {
            capture_reference = Some(pixels);
        }
    }

    let first = yuv.clone();
    let source2 = qualification::exported_source_sized(
        &producer,
        Yuv420Format::Nv12,
        0,
        oblivion_one::render_backend::buffer::BufferSize::new(64, 64).unwrap(),
        [81, 128, 128],
    )
    .unwrap();
    yuv.buffer = CommittedSurfaceBuffer::dmabuf_handle(ids.allocate().unwrap(), source2);
    yuv.buffer.set_yuv_conversion(Some(conversion));
    let mut first_texture = None;
    let mut second_texture = None;
    for source in [&first, &yuv, &first, &yuv] {
        assert!(
            h.renderer
                .resources
                .test_prepare_external_yuv(&h.gl, &h.egl, h.display, source)
                .unwrap()
        );
        let tex = h
            .renderer
            .resources
            .texture_view()
            .external_yuv_for_surface(9910)
            .unwrap()
            .texture;
        let slot = if source.buffer_id() == first.buffer_id() {
            &mut first_texture
        } else {
            &mut second_texture
        };
        if let Some(previous) = slot {
            assert_eq!(
                *previous, tex,
                "rotating DMA-BUF should reuse cached import"
            );
        } else {
            *slot = Some(tex);
        }
        h.renderer
            .resources
            .finish_external_yuv_frame(&h.gl, &h.egl, h.display);
    }
    assert_ne!(first_texture, second_texture);
    yuv.buffer.set_yuv_conversion(Some(Yuv420Conversion {
        range: oblivion_one::render_backend::egl_gles::EglYuvRange::Full,
        ..conversion
    }));
    assert!(
        !h.renderer
            .resources
            .test_prepare_external_yuv(&h.gl, &h.egl, h.display, &yuv)
            .unwrap()
    );
}

#[cfg(feature = "vulkan-yuv")]
#[test]
#[ignore = "real EGL renderer resource realization"]
fn rgb_consumer_never_evaluates_external_yuv_effect_policy() {
    use crate::egl_renderer::{
        geometry::SurfaceConsumerPlan,
        resources::{ResourceTelemetry, surface::SurfaceResourceInputs},
    };
    let mut h = GlesEffectTestHarness::new(16, 16);
    let mut ids = BufferIdAllocator::default();
    let rgb = lifecycle_test_surface_fixture(9911, 0, 0, 16, 16, 0xff000000, &mut ids);
    let mut consumers = SurfaceConsumerPlan::default();
    consumers.add_surface(rgb.surface_id);
    consumers.finish();
    let mut stats = Default::default();
    h.renderer
        .resources
        .realize_surface_resources_for_consumers(
            &h.gl,
            &h.egl,
            h.display,
            SurfaceResourceInputs {
                canonical: std::slice::from_ref(&rgb),
                lifecycle: &[],
                client_cursor: None,
            },
            &consumers,
            || panic!("RGB must not inspect YUV effect graph"),
            &[],
            &mut ResourceTelemetry::new(&mut stats),
        )
        .unwrap();
    assert!(
        h.renderer
            .resources
            .texture_view()
            .texture_for_surface(rgb.surface_id)
            .is_some()
    );
}
