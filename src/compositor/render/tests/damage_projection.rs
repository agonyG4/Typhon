use super::*;

#[test]
fn render_scene_elements_for_surfaces_preserve_damage_and_buffer_source() {
    let surface = RenderableSurface {
        alpha_multiplier: u32::MAX,
        surface_id: 7,
        x: 0,
        y: 0,
        width: 4,
        height: 2,
        placement: SurfacePlacement::root(),
        render_backend: SurfaceRenderBackend::NativeWayland,
        render_placement: None,
        visual_clip: None,
        render_target_size: Some(BufferSize::new(6, 3).unwrap()),
        content_uv_extent: None,
        generation: 3,
        commit_sequence: SurfaceCommitSequence::initial(),
        buffer: shm_buffer(8, 4, vec![0xffff_0000; 8 * 4]),
        viewport_source: None,
        viewport_destination: None,
        buffer_scale: 1,
        buffer_transform: wl_output::Transform::Normal,
        damage: crate::compositor::RenderableSurfaceDamage::Partial(vec![
            crate::compositor::SurfaceDamageRect {
                x: 2,
                y: 1,
                width: 2,
                height: 1,
            },
        ]),
    };

    let elements = render_scene_elements_for_surfaces(std::slice::from_ref(&surface), 1.0);

    assert_eq!(
        elements,
        vec![RenderSceneElement::from_surface(
            &surface,
            SurfaceTargetRect {
                x: FIRST_SURFACE_OFFSET.0,
                y: FIRST_SURFACE_OFFSET.1,
                width: 6,
                height: 3,
            },
        )]
    );
    assert_eq!(elements[0].content_uv(), SurfaceUvQuad::FULL);
    assert_eq!(elements[0].buffer_size(), BufferSize::new(8, 4).unwrap());
}

#[test]
fn partial_damage_projects_through_buffer_transform() {
    let surface = RenderableSurface {
        alpha_multiplier: u32::MAX,
        surface_id: 7,
        x: 0,
        y: 0,
        width: 2,
        height: 3,
        placement: SurfacePlacement::root(),
        render_backend: SurfaceRenderBackend::NativeWayland,
        render_placement: None,
        visual_clip: None,
        render_target_size: None,
        content_uv_extent: None,
        generation: 1,
        commit_sequence: SurfaceCommitSequence::initial(),
        buffer: shm_buffer(3, 2, vec![0xff00_00aa; 6]),
        viewport_source: None,
        viewport_destination: None,
        buffer_scale: 1,
        buffer_transform: wl_output::Transform::_90,
        damage: crate::compositor::RenderableSurfaceDamage::Partial(vec![SurfaceDamageRect {
            x: 0,
            y: 0,
            width: 1,
            height: 1,
        }]),
    };
    let element = render_scene_elements_for_surfaces(std::slice::from_ref(&surface), 1.0)
        .into_iter()
        .next()
        .unwrap();

    let damage = output_damage_rects_for_element(
        &element,
        SurfaceDamageRect {
            x: 0,
            y: 0,
            width: 1,
            height: 1,
        },
    )
    .into_iter()
    .next()
    .unwrap();

    assert_eq!(
        damage,
        OutputRect {
            x: 73,
            y: 72,
            width: 1,
            height: 1
        }
    );
}

#[test]
fn partial_damage_outside_viewport_source_has_no_output_projection() {
    let surface = RenderableSurface {
        alpha_multiplier: u32::MAX,
        surface_id: 7,
        x: 0,
        y: 0,
        width: 2,
        height: 2,
        placement: SurfacePlacement::root(),
        render_backend: SurfaceRenderBackend::NativeWayland,
        render_placement: None,
        visual_clip: None,
        render_target_size: None,
        content_uv_extent: None,
        generation: 1,
        commit_sequence: SurfaceCommitSequence::initial(),
        buffer: shm_buffer(4, 2, vec![0xff00_00aa; 8]),
        viewport_source: Some(ViewportSourceRect {
            x: 1.0,
            y: 0.0,
            width: 2.0,
            height: 2.0,
        }),
        viewport_destination: Some(BufferSize::new(2, 2).unwrap()),
        buffer_scale: 1,
        buffer_transform: wl_output::Transform::Normal,
        damage: crate::compositor::RenderableSurfaceDamage::Partial(vec![]),
    };
    let element = render_scene_elements_for_surfaces(std::slice::from_ref(&surface), 1.0)
        .into_iter()
        .next()
        .unwrap();

    assert_eq!(
        output_damage_rects_for_element(
            &element,
            SurfaceDamageRect {
                x: 0,
                y: 0,
                width: 1,
                height: 2,
            },
        ),
        Vec::<OutputRect>::new()
    );
    assert_eq!(
        output_damage_rects_for_element(
            &element,
            SurfaceDamageRect {
                x: 1,
                y: 0,
                width: 1,
                height: 2,
            },
        ),
        vec![OutputRect {
            x: FIRST_SURFACE_OFFSET.0,
            y: FIRST_SURFACE_OFFSET.1,
            width: 1,
            height: 2,
        }]
    );
}

#[test]
fn partial_damage_is_projected_from_full_target_before_visual_clip() {
    let surface = solid_test_surface(7, 0, 0, 100, 100, 0xff00_00aa);
    let element = RenderSceneElement::from_surface_with_clip(
        &surface,
        SurfaceTargetRect::new(0, 0, 100, 100),
        Some(SurfaceTargetRect::new(50, 0, 50, 100)),
    );

    assert_eq!(
        output_damage_rects_for_element(
            &element,
            SurfaceDamageRect {
                x: 75,
                y: 10,
                width: 10,
                height: 10,
            },
        ),
        vec![OutputRect {
            x: 75,
            y: 10,
            width: 10,
            height: 10,
        }]
    );
}

#[test]
fn partial_damage_outside_visual_clip_has_no_output_projection() {
    let surface = solid_test_surface(7, 0, 0, 100, 100, 0xff00_00aa);
    let element = RenderSceneElement::from_surface_with_clip(
        &surface,
        SurfaceTargetRect::new(0, 0, 100, 100),
        Some(SurfaceTargetRect::new(50, 0, 50, 100)),
    );

    assert_eq!(
        output_damage_rects_for_element(
            &element,
            SurfaceDamageRect {
                x: 25,
                y: 10,
                width: 10,
                height: 10,
            },
        ),
        Vec::<OutputRect>::new()
    );
}

#[test]
fn partial_damage_asymmetric_clip_preserves_each_full_target_edge() {
    let surface = solid_test_surface(7, 0, 0, 100, 100, 0xff00_00aa);
    let element = RenderSceneElement::from_surface_with_clip(
        &surface,
        SurfaceTargetRect::new(0, 0, 100, 100),
        Some(SurfaceTargetRect::new(23, 7, 38, 86)),
    );

    assert_eq!(
        element.output_damage_targets_for_buffer_rect(SurfaceDamageRect {
            x: 23,
            y: 7,
            width: 6,
            height: 6,
        }),
        vec![SurfaceTargetRect::new(23, 7, 6, 6)]
    );
    assert_eq!(
        element.output_damage_targets_for_buffer_rect(SurfaceDamageRect {
            x: 55,
            y: 81,
            width: 6,
            height: 6,
        }),
        vec![SurfaceTargetRect::new(55, 81, 6, 6)]
    );
}

#[test]
fn partial_damage_intersects_each_disjoint_aperture_region() {
    let surface = solid_test_surface(7, 0, 0, 100, 100, 0xff00_00aa);
    let aperture = SurfaceVisualAperture {
        logical_target: SurfaceTargetRect::new(0, 0, 100, 100),
        committed_content_target: Some(SurfaceTargetRect::new(10, 10, 20, 80)),
        committed_extent_regions: vec![SurfaceTargetRect::new(70, 10, 20, 80)],
        edge_fill: None,
    };
    let element = RenderSceneElement::from_surface_with_aperture(
        &surface,
        SurfaceTargetRect::new(0, 0, 100, 100),
        Some(aperture),
    );

    assert_eq!(
        element.output_damage_targets_for_buffer_rect(SurfaceDamageRect {
            x: 15,
            y: 20,
            width: 5,
            height: 10,
        }),
        vec![SurfaceTargetRect::new(15, 20, 5, 10)]
    );
    assert_eq!(
        element.output_damage_targets_for_buffer_rect(SurfaceDamageRect {
            x: 75,
            y: 20,
            width: 5,
            height: 10,
        }),
        vec![SurfaceTargetRect::new(75, 20, 5, 10)]
    );
}

#[test]
fn partial_damage_spanning_aperture_regions_preserves_the_hole() {
    let surface = solid_test_surface(7, 0, 0, 100, 100, 0xff00_00aa);
    let aperture = SurfaceVisualAperture {
        logical_target: SurfaceTargetRect::new(0, 0, 100, 100),
        committed_content_target: Some(SurfaceTargetRect::new(10, 10, 20, 80)),
        committed_extent_regions: vec![SurfaceTargetRect::new(70, 10, 20, 80)],
        edge_fill: None,
    };
    let element = RenderSceneElement::from_surface_with_aperture(
        &surface,
        SurfaceTargetRect::new(0, 0, 100, 100),
        Some(aperture),
    );

    assert_eq!(
        element.output_damage_targets_for_buffer_rect(SurfaceDamageRect {
            x: 15,
            y: 20,
            width: 65,
            height: 10,
        }),
        vec![
            SurfaceTargetRect::new(15, 20, 15, 10),
            SurfaceTargetRect::new(70, 20, 10, 10),
        ]
    );
    assert!(
        element
            .output_damage_targets_for_buffer_rect(SurfaceDamageRect {
                x: 40,
                y: 20,
                width: 20,
                height: 10,
            })
            .is_empty()
    );
}

#[test]
fn partial_damage_with_viewport_and_clip_uses_full_target_coordinates() {
    let mut surface = solid_test_surface(7, 0, 0, 100, 100, 0xff00_00aa);
    surface.viewport_source = Some(ViewportSourceRect::new(20.0, 0.0, 60.0, 100.0).unwrap());
    surface.viewport_destination = Some(BufferSize::new(100, 100).unwrap());
    let element = RenderSceneElement::from_surface_with_clip(
        &surface,
        SurfaceTargetRect::new(0, 0, 100, 100),
        Some(SurfaceTargetRect::new(50, 0, 50, 100)),
    );

    assert_eq!(
        element.output_damage_targets_for_buffer_rect(SurfaceDamageRect {
            x: 60,
            y: 20,
            width: 10,
            height: 10,
        }),
        vec![SurfaceTargetRect::new(66, 20, 18, 10)]
    );
}

#[test]
fn partial_damage_with_transform_and_clip_uses_full_target_coordinates() {
    let mut surface = solid_test_surface(7, 0, 0, 100, 60, 0xff00_00aa);
    surface.buffer = shm_buffer(60, 100, vec![0xff00_00aa; 60 * 100]);
    surface.buffer_transform = wl_output::Transform::_90;
    let element = RenderSceneElement::from_surface_with_clip(
        &surface,
        SurfaceTargetRect::new(0, 0, 100, 60),
        Some(SurfaceTargetRect::new(50, 0, 50, 60)),
    );

    assert_eq!(
        element.output_damage_targets_for_buffer_rect(SurfaceDamageRect {
            x: 0,
            y: 20,
            width: 10,
            height: 10,
        }),
        vec![SurfaceTargetRect::new(70, 0, 10, 10)]
    );
}

#[test]
fn partial_damage_with_transform_viewport_and_clip_uses_shared_mapping() {
    let mut surface = solid_test_surface(7, 0, 0, 100, 60, 0xff00_00aa);
    surface.buffer = shm_buffer(60, 100, vec![0xff00_00aa; 60 * 100]);
    surface.buffer_transform = wl_output::Transform::_90;
    surface.viewport_source = Some(ViewportSourceRect::new(20.0, 0.0, 60.0, 60.0).unwrap());
    surface.viewport_destination = Some(BufferSize::new(100, 60).unwrap());
    let element = RenderSceneElement::from_surface_with_clip(
        &surface,
        SurfaceTargetRect::new(0, 0, 100, 60),
        Some(SurfaceTargetRect::new(50, 0, 50, 60)),
    );

    assert_eq!(
        element.output_damage_targets_for_buffer_rect(SurfaceDamageRect {
            x: 0,
            y: 20,
            width: 10,
            height: 10,
        }),
        vec![SurfaceTargetRect::new(83, 0, 17, 10)]
    );
}

#[test]
fn damage_debug_stats_report_full_frame_area() {
    let stats = DamageDebugStats::full(1920, 1080);

    assert_eq!(stats.kind, DesktopSceneRebuildKind::Full);
    assert_eq!(stats.rect_count, 1);
    assert_eq!(stats.damaged_area, 1920 * 1080);
    assert_eq!(stats.frame_area, 1920 * 1080);
    assert_eq!(stats.coverage_percent(), 100);
}

#[test]
fn damage_debug_stats_report_partial_coverage() {
    let stats = DamageDebugStats::partial(
        100,
        100,
        [
            Some(SurfaceDamageRect {
                x: 0,
                y: 0,
                width: 20,
                height: 10,
            }),
            Some(SurfaceDamageRect {
                x: 80,
                y: 80,
                width: 10,
                height: 10,
            }),
            None,
            None,
        ],
    );

    assert_eq!(stats.kind, DesktopSceneRebuildKind::Partial);
    assert_eq!(stats.rect_count, 2);
    assert_eq!(stats.damaged_area, 300);
    assert_eq!(stats.coverage_percent(), 3);
}

#[test]
fn desktop_scene_renderer_buffer_age_reset_forces_full_rebuild() {
    let mut renderer = DesktopSceneRenderer::default();
    let mut frame = vec![0; 96 * 96];
    let initial_surface = RenderableSurface {
        alpha_multiplier: u32::MAX,
        surface_id: 7,
        x: 0,
        y: 0,
        width: 4,
        height: 4,
        placement: SurfacePlacement::root(),
        render_backend: SurfaceRenderBackend::NativeWayland,
        render_placement: None,
        visual_clip: None,
        render_target_size: None,
        content_uv_extent: None,
        generation: 1,
        commit_sequence: SurfaceCommitSequence::initial(),
        buffer: shm_buffer(4, 4, vec![0xffff_0000; 4 * 4]),
        viewport_source: None,
        viewport_destination: None,
        buffer_scale: 1,
        buffer_transform: wl_output::Transform::Normal,
        damage: crate::compositor::RenderableSurfaceDamage::full(),
    };

    renderer.compose_request_with_buffer_age(
        DesktopComposeRequest {
            frame: &mut frame,
            frame_width: 96,
            frame_height: 96,
            output_scale: 1.0,
            surfaces: std::slice::from_ref(&initial_surface),
            external_overlay_surface_ids: Vec::new(),
            special_workspace_dim: SpecialWorkspaceDim::default(),
            content_generation: 1,
            visual_state: DesktopVisualState::wallpaper_only(),
            client_cursor: None,
        },
        BufferAge::Reset,
    );

    let updated_surface = RenderableSurface {
        generation: 2,
        damage: crate::compositor::RenderableSurfaceDamage::Partial(vec![
            crate::compositor::SurfaceDamageRect {
                x: 1,
                y: 1,
                width: 1,
                height: 1,
            },
        ]),
        ..initial_surface
    };
    renderer.compose_request_with_buffer_age(
        DesktopComposeRequest {
            frame: &mut frame,
            frame_width: 96,
            frame_height: 96,
            output_scale: 1.0,
            surfaces: &[updated_surface],
            external_overlay_surface_ids: Vec::new(),
            special_workspace_dim: SpecialWorkspaceDim::default(),
            content_generation: 2,
            visual_state: DesktopVisualState::wallpaper_only(),
            client_cursor: None,
        },
        BufferAge::Reset,
    );

    assert_eq!(renderer.last_rebuild_kind(), DesktopSceneRebuildKind::Full);
    assert_eq!(renderer.last_frame_copy_kind(), DesktopFrameCopyKind::Full);
}
