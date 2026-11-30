use super::*;

#[test]
fn lower_window_decoration_cannot_cover_higher_window_client_content() {
    let lower = solid_test_surface(701, 0, 0, 4, 4, 0xffff_0000);
    let higher = solid_test_surface(702, 0, 0, 4, 4, 0xff00_00ff);
    let lower_id = WindowId::from_raw(1).expect("lower window id");
    let mut renderer = DesktopSceneRenderer::default();
    renderer.set_decoration_instances(&[solid_test_decoration(
        lower_id,
        lower.surface_id,
        4,
        2,
        [0xff, 0x00, 0xff, 0xff],
    )]);
    let mut frame = vec![0; 8 * 8];

    renderer.compose_request(DesktopComposeRequest {
        frame: &mut frame,
        frame_width: 8,
        frame_height: 8,
        output_scale: 1.0,
        surfaces: &[lower, higher],
        external_overlay_surface_ids: Vec::new(),
        special_workspace_dim: SpecialWorkspaceDim::default(),
        content_generation: 1,
        visual_state: DesktopVisualState::wallpaper_only(),
        client_cursor: None,
    });

    assert_eq!(
        frame[0], 0xff00_00ff,
        "the higher client must win where it overlaps the lower titlebar"
    );
}

#[test]
fn desktop_scene_renderer_reuses_composed_scene_when_only_cursor_moves() {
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
    let mut renderer = DesktopSceneRenderer::default();
    let mut frame = vec![0; 96 * 96];

    renderer.compose_with_generation(
        &mut frame,
        96,
        96,
        std::slice::from_ref(&surface),
        1,
        DesktopVisualState::with_cursor(4, 4),
    );
    let first_generation = renderer.scene_generation();

    renderer.compose_with_generation(
        &mut frame,
        96,
        96,
        &[surface],
        1,
        DesktopVisualState::with_cursor(20, 20),
    );

    assert_eq!(renderer.scene_generation(), first_generation);
}

#[test]
fn cursor_image_change_invalidates_reusable_frame_and_draws_new_image() {
    let old_image =
        Arc::new(CompositorCursorImage::from_argb8888(vec![0xff00_0000], 1, 1, 0, 0).unwrap());
    let new_image =
        Arc::new(CompositorCursorImage::from_argb8888(vec![0xffff_0000], 1, 1, 0, 0).unwrap());
    let mut renderer = DesktopSceneRenderer::with_cursor_image(old_image);
    let mut frame = vec![0; 8 * 8];

    renderer.compose_request(DesktopComposeRequest {
        frame: &mut frame,
        frame_width: 8,
        frame_height: 8,
        output_scale: 1.0,
        surfaces: &[],
        external_overlay_surface_ids: Vec::new(),
        special_workspace_dim: SpecialWorkspaceDim::default(),
        content_generation: 1,
        visual_state: DesktopVisualState::wallpaper_only(),
        client_cursor: None,
    });
    assert!(renderer.reusable_frame_key.is_none());

    renderer.compose_reusing_frame(DesktopComposeRequest {
        frame: &mut frame,
        frame_width: 8,
        frame_height: 8,
        output_scale: 1.0,
        surfaces: &[],
        external_overlay_surface_ids: Vec::new(),
        special_workspace_dim: SpecialWorkspaceDim::default(),
        content_generation: 1,
        visual_state: DesktopVisualState::wallpaper_only(),
        client_cursor: None,
    });
    assert!(renderer.reusable_frame_key.is_some());

    renderer.set_cursor_image(new_image);
    assert!(renderer.reusable_frame_key.is_none());
    renderer.compose(&mut frame, 8, 8, &[], DesktopVisualState::with_cursor(3, 2));
    assert_eq!(frame[2 * 8 + 3], 0xffff_0000);
}

#[test]
fn task_05_8_interactive_render_uses_full_uv_and_real_surface_size() {
    let surface = RenderableSurface {
        alpha_multiplier: u32::MAX,
        surface_id: 7,
        x: 0,
        y: 0,
        width: 800,
        height: 600,
        placement: SurfacePlacement::root(),
        render_backend: SurfaceRenderBackend::NativeWayland,
        render_placement: None,
        visual_clip: Some(SurfaceVisualAperture::logical_only(SurfaceTargetRect::new(
            0, 0, 1000, 700,
        ))),
        render_target_size: None,
        content_uv_extent: None,
        generation: 1,
        commit_sequence: SurfaceCommitSequence::initial(),
        buffer: shm_buffer(800, 600, vec![0xffff_0000; 800 * 600]),
        viewport_source: None,
        viewport_destination: None,
        buffer_scale: 1,
        buffer_transform: wl_output::Transform::Normal,
        damage: crate::compositor::RenderableSurfaceDamage::full(),
    };

    let plan = surface_render_plan(&surface, SurfaceTargetRect::new(0, 0, 800, 600));

    assert_eq!(plan.content_target.width(), 800);
    assert_eq!(plan.content_target.height(), 600);
    assert_eq!(plan.content_uv, SurfaceUvQuad::FULL);
    assert_eq!(plan.clip, Some(SurfaceTargetRect::new(0, 0, 1000, 700)));
}

#[test]
fn desktop_scene_renderer_partial_damage_redraws_overlapping_surfaces() {
    let mut renderer = DesktopSceneRenderer::default();
    let mut frame = vec![0; 96 * 96];
    let bottom = RenderableSurface {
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
    let top = RenderableSurface {
        alpha_multiplier: u32::MAX,
        surface_id: 8,
        x: 0,
        y: 0,
        width: 2,
        height: 2,
        placement: SurfacePlacement::subsurface(7, 1, 1),
        render_backend: SurfaceRenderBackend::NativeWayland,
        render_placement: None,
        visual_clip: None,
        render_target_size: None,
        content_uv_extent: None,
        generation: 1,
        commit_sequence: SurfaceCommitSequence::initial(),
        buffer: shm_buffer(2, 2, vec![0xff00_ff00; 2 * 2]),
        viewport_source: None,
        viewport_destination: None,
        buffer_scale: 1,
        buffer_transform: wl_output::Transform::Normal,
        damage: crate::compositor::RenderableSurfaceDamage::full(),
    };

    renderer.compose_with_generation(
        &mut frame,
        96,
        96,
        &[bottom, top.clone()],
        1,
        DesktopVisualState::wallpaper_only(),
    );

    let mut updated_pixels = vec![0xffff_0000; 4 * 4];
    updated_pixels[5] = 0xff00_00ff;
    let updated_bottom = RenderableSurface {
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
        generation: 2,
        commit_sequence: SurfaceCommitSequence::initial(),
        buffer: shm_buffer(4, 4, updated_pixels),
        viewport_source: None,
        viewport_destination: None,
        buffer_scale: 1,
        buffer_transform: wl_output::Transform::Normal,
        damage: crate::compositor::RenderableSurfaceDamage::Partial(vec![
            crate::compositor::SurfaceDamageRect {
                x: 1,
                y: 1,
                width: 1,
                height: 1,
            },
        ]),
    };

    renderer.compose_with_generation(
        &mut frame,
        96,
        96,
        &[updated_bottom, top],
        2,
        DesktopVisualState::wallpaper_only(),
    );

    assert_eq!(frame[73 * 96 + 73], 0xff00_ff00);
}

#[test]
fn desktop_scene_renderer_falls_back_to_full_when_surface_layout_changes() {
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

    renderer.compose_with_generation(
        &mut frame,
        96,
        96,
        &[initial_surface],
        1,
        DesktopVisualState::wallpaper_only(),
    );

    let moved_surface = RenderableSurface {
        alpha_multiplier: u32::MAX,
        surface_id: 7,
        x: 2,
        y: 0,
        width: 4,
        height: 4,
        placement: SurfacePlacement::root(),
        render_backend: SurfaceRenderBackend::NativeWayland,
        render_placement: None,
        visual_clip: None,
        render_target_size: None,
        content_uv_extent: None,
        generation: 2,
        commit_sequence: SurfaceCommitSequence::initial(),
        buffer: shm_buffer(4, 4, vec![0xff00_00ff; 4 * 4]),
        viewport_source: None,
        viewport_destination: None,
        buffer_scale: 1,
        buffer_transform: wl_output::Transform::Normal,
        damage: crate::compositor::RenderableSurfaceDamage::Partial(vec![
            crate::compositor::SurfaceDamageRect {
                x: 0,
                y: 0,
                width: 1,
                height: 1,
            },
        ]),
    };

    renderer.compose_with_generation(
        &mut frame,
        96,
        96,
        &[moved_surface],
        2,
        DesktopVisualState::wallpaper_only(),
    );

    assert_eq!(frame[72 * 96 + 72], OUTPUT_BACKGROUND);
    assert_eq!(frame[72 * 96 + 74], 0xff00_00ff);
}

#[test]
fn compose_output_draws_neutral_background_when_empty() {
    let mut frame = vec![0; 12 * 8];

    compose_output(&mut frame, 12, 8, &[], DesktopVisualState::wallpaper_only());

    assert!(frame.iter().all(|pixel| *pixel == OUTPUT_BACKGROUND));
}
