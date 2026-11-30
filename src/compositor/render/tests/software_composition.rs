use super::*;

#[test]
fn compose_output_draws_cursor_over_scene() {
    let mut frame = vec![0; 48 * 48];

    compose_output(
        &mut frame,
        48,
        48,
        &[],
        DesktopVisualState::with_cursor(12, 10),
    );

    assert_eq!(frame[10 * 48 + 12], CURSOR_OUTLINE);
    assert_eq!(frame[14 * 48 + 14], CURSOR_FILL);
}

#[test]
fn software_cursor_draws_at_hotspot_adjusted_position() {
    let image = Arc::new(CompositorCursorImage {
        pixels_argb8888: vec![0xff00_0000, 0xffff_0000, 0xff00_ff00, 0],
        width: 2,
        height: 2,
        hotspot_x: 1,
        hotspot_y: 1,
        requested_size: 2,
        theme: "test".to_string(),
        source: None,
        animation: Arc::from([]),
    });
    let mut renderer = DesktopSceneRenderer::with_cursor_image(image);
    let mut frame = vec![0; 8 * 8];

    renderer.compose(&mut frame, 8, 8, &[], DesktopVisualState::with_cursor(4, 4));

    assert_eq!(frame[3 * 8 + 3], 0xff00_0000);
    assert_eq!(frame[3 * 8 + 4], 0xffff_0000);
    assert_eq!(frame[4 * 8 + 3], 0xff00_ff00);
    assert_ne!(frame[4 * 8 + 4], 0xff00_0000);
}

#[test]
fn software_damage_uses_hotspot_adjusted_bounds() {
    let image = CompositorCursorImage::from_argb8888(vec![0xffff_ffff; 4 * 3], 4, 3, 2, 1).unwrap();

    assert_eq!(
        cursor_damage_rect(10, 10, 1280, 800, &image),
        Some(SurfaceDamageRect {
            x: 8,
            y: 9,
            width: 4,
            height: 3,
        })
    );
}

#[test]
fn compose_output_draws_surface_pixels() {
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
        generation: 0,
        commit_sequence: SurfaceCommitSequence::initial(),
        buffer: shm_buffer(
            2,
            2,
            vec![0xffff_0000, 0xff00_ff00, 0xff00_00ff, 0xffff_ffff],
        ),
        viewport_source: None,
        viewport_destination: None,
        buffer_scale: 1,
        buffer_transform: wl_output::Transform::Normal,
        damage: crate::compositor::RenderableSurfaceDamage::full(),
    };
    let mut frame = vec![0; 96 * 96];

    compose_output(
        &mut frame,
        96,
        96,
        &[surface],
        DesktopVisualState::wallpaper_only(),
    );

    let origin = (72 * 96 + 72) as usize;
    assert_eq!(frame[origin], 0xffff_0000);
    assert_eq!(frame[origin + 1], 0xff00_ff00);
    assert_eq!(frame[origin + 96], 0xff00_00ff);
    assert_eq!(frame[origin + 97], 0xffff_ffff);
}

#[test]
fn compose_output_applies_asymmetric_buffer_transforms() {
    let transforms = [
        (
            wl_output::Transform::Normal,
            [
                0xff00_00aa,
                0xff00_00bb,
                0xff00_00cc,
                0xff00_00dd,
                0xff00_00ee,
                0xff00_00ff,
            ],
            (3, 2),
        ),
        (
            wl_output::Transform::_90,
            [
                0xff00_00dd,
                0xff00_00aa,
                0xff00_00ee,
                0xff00_00bb,
                0xff00_00ff,
                0xff00_00cc,
            ],
            (2, 3),
        ),
        (
            wl_output::Transform::_180,
            [
                0xff00_00ff,
                0xff00_00ee,
                0xff00_00dd,
                0xff00_00cc,
                0xff00_00bb,
                0xff00_00aa,
            ],
            (3, 2),
        ),
        (
            wl_output::Transform::_270,
            [
                0xff00_00cc,
                0xff00_00ff,
                0xff00_00bb,
                0xff00_00ee,
                0xff00_00aa,
                0xff00_00dd,
            ],
            (2, 3),
        ),
        (
            wl_output::Transform::Flipped,
            [
                0xff00_00cc,
                0xff00_00bb,
                0xff00_00aa,
                0xff00_00ff,
                0xff00_00ee,
                0xff00_00dd,
            ],
            (3, 2),
        ),
        (
            wl_output::Transform::Flipped90,
            [
                0xff00_00aa,
                0xff00_00dd,
                0xff00_00bb,
                0xff00_00ee,
                0xff00_00cc,
                0xff00_00ff,
            ],
            (2, 3),
        ),
        (
            wl_output::Transform::Flipped180,
            [
                0xff00_00dd,
                0xff00_00ee,
                0xff00_00ff,
                0xff00_00aa,
                0xff00_00bb,
                0xff00_00cc,
            ],
            (3, 2),
        ),
        (
            wl_output::Transform::Flipped270,
            [
                0xff00_00ff,
                0xff00_00cc,
                0xff00_00ee,
                0xff00_00bb,
                0xff00_00dd,
                0xff00_00aa,
            ],
            (2, 3),
        ),
    ];

    for (transform, expected, (width, height)) in transforms {
        let surface = RenderableSurface {
            alpha_multiplier: u32::MAX,
            surface_id: 7,
            x: 0,
            y: 0,
            width,
            height,
            placement: SurfacePlacement::root(),
            render_backend: SurfaceRenderBackend::NativeWayland,
            render_placement: None,
            visual_clip: None,
            render_target_size: None,
            content_uv_extent: None,
            generation: 0,
            commit_sequence: SurfaceCommitSequence::initial(),
            buffer: shm_buffer(
                3,
                2,
                vec![
                    0xff00_00aa,
                    0xff00_00bb,
                    0xff00_00cc,
                    0xff00_00dd,
                    0xff00_00ee,
                    0xff00_00ff,
                ],
            ),
            viewport_source: None,
            viewport_destination: None,
            buffer_scale: 1,
            buffer_transform: transform,
            damage: crate::compositor::RenderableSurfaceDamage::full(),
        };
        let mut frame = vec![0; 96 * 96];

        compose_output(
            &mut frame,
            96,
            96,
            std::slice::from_ref(&surface),
            DesktopVisualState::wallpaper_only(),
        );

        let origin = (72 * 96 + 72) as usize;
        let mut actual = Vec::new();
        for y in 0..height {
            for x in 0..width {
                actual.push(frame[(72 + y) as usize * 96 + (72 + x) as usize]);
            }
        }
        assert_eq!(actual, expected, "transform {transform:?}");
        assert_eq!(frame[origin], expected[0]);
    }
}

#[test]
fn compose_output_interprets_viewport_source_after_transform() {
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
        generation: 0,
        commit_sequence: SurfaceCommitSequence::initial(),
        buffer: shm_buffer(
            2,
            4,
            vec![
                0xff00_00aa,
                0xff00_00bb,
                0xff00_00cc,
                0xff00_00dd,
                0xff00_00ee,
                0xff00_00ff,
                0xff00_0011,
                0xff00_0022,
            ],
        ),
        viewport_source: ViewportSourceRect::new(2.0, 0.0, 2.0, 2.0),
        viewport_destination: None,
        buffer_scale: 1,
        buffer_transform: wl_output::Transform::_90,
        damage: crate::compositor::RenderableSurfaceDamage::full(),
    };
    let mut frame = vec![0; 96 * 96];

    compose_output(
        &mut frame,
        96,
        96,
        std::slice::from_ref(&surface),
        DesktopVisualState::wallpaper_only(),
    );

    let origin = (72 * 96 + 72) as usize;
    assert_eq!(frame[origin], 0xff00_00cc);
    assert_eq!(frame[origin + 1], 0xff00_00aa);
    assert_eq!(frame[origin + 96], 0xff00_00dd);
    assert_eq!(frame[origin + 97], 0xff00_00bb);
}

#[test]
fn scaled_client_surfaces_are_drawn_in_physical_output_space() {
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
        generation: 0,
        commit_sequence: SurfaceCommitSequence::initial(),
        buffer: shm_buffer(
            2,
            2,
            vec![0xffff_0000, 0xff00_ff00, 0xff00_00ff, 0xffff_ffff],
        ),
        viewport_source: None,
        viewport_destination: None,
        buffer_scale: 1,
        buffer_transform: wl_output::Transform::Normal,
        damage: crate::compositor::RenderableSurfaceDamage::full(),
    };
    let background = 0xff00_0000;
    let mut frame = vec![background; 160 * 160];

    draw_client_surfaces_scaled(&mut frame, 160, 160, &[surface], 1.5);

    let scaled_origin = (108 * 160 + 108) as usize;
    assert_eq!(frame[scaled_origin], 0xffff_0000);
    assert_eq!(frame[(72 * 160 + 72) as usize], background);
}

#[test]
fn compose_output_keeps_server_frame_hidden() {
    let surface = RenderableSurface {
        alpha_multiplier: u32::MAX,
        surface_id: 7,
        x: 0,
        y: 0,
        width: 12,
        height: 8,
        placement: SurfacePlacement::root(),
        render_backend: SurfaceRenderBackend::NativeWayland,
        render_placement: None,
        visual_clip: None,
        render_target_size: None,
        content_uv_extent: None,
        generation: 0,
        commit_sequence: SurfaceCommitSequence::initial(),
        buffer: shm_buffer(12, 8, vec![0xffff_ffff; 12 * 8]),
        viewport_source: None,
        viewport_destination: None,
        buffer_scale: 1,
        buffer_transform: wl_output::Transform::Normal,
        damage: crate::compositor::RenderableSurfaceDamage::full(),
    };
    let mut frame = vec![0; 120 * 120];

    compose_output(
        &mut frame,
        120,
        120,
        &[surface],
        DesktopVisualState::wallpaper_only(),
    );

    let titlebar_pixel = ((72 - 12) * 120 + 76) as usize;
    assert_eq!(frame[titlebar_pixel], OUTPUT_BACKGROUND);
}

#[test]
fn alpha_modifier_scales_premultiplied_color_and_alpha_on_cpu() {
    let mut surface = absolute_test_surface(7, 0, 0);
    surface.buffer = shm_buffer(1, 1, vec![0xffff_0000]);
    surface.alpha_multiplier = u32::MAX / 2;
    let mut frame = vec![0xff00_00ff];
    blit_surface_to_rect_clipped(
        &mut frame,
        1,
        1,
        &surface,
        SurfaceTargetRect::new(0, 0, 1, 1),
        None,
    );
    assert_eq!(frame[0], 0xff80_007f);
    surface.alpha_multiplier = 0;
    frame[0] = 0xff00_00ff;
    blit_surface_to_rect_clipped(
        &mut frame,
        1,
        1,
        &surface,
        SurfaceTargetRect::new(0, 0, 1, 1),
        None,
    );
    assert_eq!(frame[0], 0xff00_00ff);
}

#[test]
fn compose_output_preserves_scene_under_transparent_surface_pixels() {
    let transparent_surface = RenderableSurface {
        alpha_multiplier: u32::MAX,
        surface_id: 7,
        x: 0,
        y: 0,
        width: 1,
        height: 1,
        placement: SurfacePlacement::root(),
        render_backend: SurfaceRenderBackend::NativeWayland,
        render_placement: None,
        visual_clip: None,
        render_target_size: None,
        content_uv_extent: None,
        generation: 0,
        commit_sequence: SurfaceCommitSequence::initial(),
        buffer: shm_buffer(1, 1, vec![0x0000_0000]),
        viewport_source: None,
        viewport_destination: None,
        buffer_scale: 1,
        buffer_transform: wl_output::Transform::Normal,
        damage: crate::compositor::RenderableSurfaceDamage::full(),
    };
    let mut with_surface = vec![0; 96 * 96];

    compose_output(
        &mut with_surface,
        96,
        96,
        &[transparent_surface],
        DesktopVisualState::wallpaper_only(),
    );

    let origin = (72 * 96 + 72) as usize;
    assert_eq!(with_surface[origin], OUTPUT_BACKGROUND);
}

#[test]
fn compose_output_blends_premultiplied_alpha_surface_pixels() {
    let half_red_premultiplied = RenderableSurface {
        alpha_multiplier: u32::MAX,
        surface_id: 7,
        x: 0,
        y: 0,
        width: 1,
        height: 1,
        placement: SurfacePlacement::root(),
        render_backend: SurfaceRenderBackend::NativeWayland,
        render_placement: None,
        visual_clip: None,
        render_target_size: None,
        content_uv_extent: None,
        generation: 0,
        commit_sequence: SurfaceCommitSequence::initial(),
        buffer: shm_buffer(1, 1, vec![0x8080_0000]),
        viewport_source: None,
        viewport_destination: None,
        buffer_scale: 1,
        buffer_transform: wl_output::Transform::Normal,
        damage: crate::compositor::RenderableSurfaceDamage::full(),
    };
    let blue_background = 0xff00_00ff;
    let mut frame = vec![blue_background; 96 * 96];

    draw_client_surfaces(
        &mut frame,
        96,
        96,
        std::slice::from_ref(&half_red_premultiplied),
    );

    let origin = (72 * 96 + 72) as usize;
    assert_eq!(frame[origin], 0xff80_007f);
}

#[test]
fn decoration_raster_blend_preserves_premultiplied_alpha_composition() {
    let destination = 0xff20_4060;
    let source = [0x80, 0x00, 0x00, 0x80];

    assert_eq!(blend_premultiplied_rgba(destination, &source), 0xff8f_1f2f);
}

#[test]
fn desktop_scene_renderer_draws_client_cursor_last_without_motion_trails() {
    let cursor_surface = RenderableSurface {
        alpha_multiplier: u32::MAX,
        surface_id: 99,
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
        buffer: shm_buffer(2, 2, vec![0xff00_ff00; 4]),
        viewport_source: None,
        viewport_destination: None,
        buffer_scale: 1,
        buffer_transform: wl_output::Transform::Normal,
        damage: crate::compositor::RenderableSurfaceDamage::full(),
    };
    let mut renderer = DesktopSceneRenderer::default();
    let mut frame = vec![0; 16 * 16];

    renderer.compose_reusing_frame(DesktopComposeRequest {
        frame: &mut frame,
        frame_width: 16,
        frame_height: 16,
        output_scale: 1.0,
        surfaces: &[],
        external_overlay_surface_ids: Vec::new(),
        special_workspace_dim: SpecialWorkspaceDim::default(),
        content_generation: 1,
        visual_state: DesktopVisualState::with_cursor(0, 0),
        client_cursor: Some(crate::compositor::ClientCursorRenderState {
            surface: &cursor_surface,
            scene_node_id: SceneNodeId::from_raw(1).expect("test cursor scene node"),
            logical_x: 2,
            logical_y: 3,
            hotspot_x: 0,
            hotspot_y: 0,
        }),
    });
    assert_ne!(frame[0], CURSOR_OUTLINE);
    assert_eq!(frame[3 * 16 + 2], 0xff00_ff00);

    renderer.compose_reusing_frame(DesktopComposeRequest {
        frame: &mut frame,
        frame_width: 16,
        frame_height: 16,
        output_scale: 1.0,
        surfaces: &[],
        external_overlay_surface_ids: Vec::new(),
        special_workspace_dim: SpecialWorkspaceDim::default(),
        content_generation: 1,
        visual_state: DesktopVisualState::wallpaper_only(),
        client_cursor: Some(crate::compositor::ClientCursorRenderState {
            surface: &cursor_surface,
            scene_node_id: SceneNodeId::from_raw(1).expect("test cursor scene node"),
            logical_x: 8,
            logical_y: 9,
            hotspot_x: 0,
            hotspot_y: 0,
        }),
    });

    assert_ne!(frame[3 * 16 + 2], 0xff00_ff00);
    assert_eq!(frame[9 * 16 + 8], 0xff00_ff00);
    assert_eq!(renderer.last_rebuild_kind(), DesktopSceneRebuildKind::None);

    renderer.compose_reusing_frame(DesktopComposeRequest {
        frame: &mut frame,
        frame_width: 16,
        frame_height: 16,
        output_scale: 1.0,
        surfaces: &[],
        external_overlay_surface_ids: Vec::new(),
        special_workspace_dim: SpecialWorkspaceDim::default(),
        content_generation: 1,
        visual_state: DesktopVisualState::wallpaper_only(),
        client_cursor: None,
    });
    assert_ne!(frame[9 * 16 + 8], 0xff00_ff00);
}

#[test]
fn opaque_source_rows_are_detected_for_fast_blits() {
    assert!(source_row_is_opaque(&[0xffff_0000, 0xff00_ff00]));
    assert!(!source_row_is_opaque(&[0xffff_0000, 0x80ff_0000]));
}

#[test]
fn surface_local_point_subtracts_visual_surface_origin() {
    let surface = RenderableSurface {
        alpha_multiplier: u32::MAX,
        surface_id: 7,
        x: 4,
        y: 6,
        width: 100,
        height: 80,
        placement: SurfacePlacement::root(),
        render_backend: SurfaceRenderBackend::NativeWayland,
        render_placement: None,
        visual_clip: None,
        render_target_size: None,
        content_uv_extent: None,
        generation: 0,
        commit_sequence: SurfaceCommitSequence::initial(),
        buffer: shm_buffer(100, 80, vec![0; 100 * 80]),
        viewport_source: None,
        viewport_destination: None,
        buffer_scale: 1,
        buffer_transform: wl_output::Transform::Normal,
        damage: crate::compositor::RenderableSurfaceDamage::full(),
    };

    assert_eq!(
        surface_local_point_at_origin(
            &surface,
            surface_origin(0, &surface),
            72.0 + 4.0 + 32.0,
            72.0 + 6.0 + 10.0
        ),
        Some((32.0, 10.0))
    );
}
