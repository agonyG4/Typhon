use super::*;

#[test]
fn xwayland_visual_backing_damage_covers_grow_preview_bounds() {
    let previous = RenderableSurface {
        alpha_multiplier: u32::MAX,
        surface_id: 17,
        x: 0,
        y: 0,
        width: 800,
        height: 600,
        placement: SurfacePlacement::absolute_root_at(100, 100),
        render_backend: SurfaceRenderBackend::Xwayland,
        render_placement: Some(SurfacePlacement::absolute_root_at(100, 100)),
        visual_clip: Some(SurfaceVisualAperture::logical_only(SurfaceTargetRect::new(
            100, 100, 800, 600,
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
    let mut current = previous.clone();
    current.visual_clip = Some(SurfaceVisualAperture::logical_only(SurfaceTargetRect::new(
        100, 100, 1100, 760,
    )));
    current.generation = 2;

    let previous_snapshots = scene_surface_snapshots(std::slice::from_ref(&previous), 1.0);
    let current_elements = render_scene_elements_for_surfaces(std::slice::from_ref(&current), 1.0);
    let current_snapshots = scene_surface_snapshots(std::slice::from_ref(&current), 1.0);
    let damage = partial_scene_damage_rects(
        &previous_snapshots,
        &current_elements,
        &current_snapshots,
        1600,
        1000,
    )
    .expect("same surface can produce partial damage");

    assert!(
        damage.contains(&OutputRect {
            x: 100,
            y: 100,
            width: 1100,
            height: 760,
        }),
        "grow preview must damage the complete new black backing box: {damage:?}"
    );
}

#[test]
fn task_3_root_aperture_uses_the_same_regions_for_cpu_and_gles_plans() {
    let aperture = SurfaceVisualAperture::for_root_window_preview(
        (84, 70),
        BufferSize::new(332, 242).expect("root buffer"),
        (16, 10, 16, 32),
        SurfaceTargetRect::new(100, 80, 300, 200),
    );
    let surface = RenderableSurface {
        alpha_multiplier: u32::MAX,
        surface_id: 17,
        x: 0,
        y: 0,
        width: 332,
        height: 242,
        placement: SurfacePlacement::absolute_root_at(84, 70),
        render_backend: SurfaceRenderBackend::NativeWayland,
        render_placement: Some(SurfacePlacement::absolute_root_at(84, 70)),
        visual_clip: Some(aperture),
        render_target_size: None,
        content_uv_extent: None,
        generation: 1,
        commit_sequence: SurfaceCommitSequence::initial(),
        buffer: shm_buffer(332, 242, vec![0xffff_0000; 332 * 242]),
        viewport_source: None,
        viewport_destination: None,
        buffer_scale: 1,
        buffer_transform: wl_output::Transform::Normal,
        damage: crate::compositor::RenderableSurfaceDamage::full(),
    };

    let assignment = surface_render_space_assignments(std::slice::from_ref(&surface), 1.0)
        .into_iter()
        .next()
        .expect("root render assignment");
    let gles_plans = surface_render_plans_with_aperture(
        &surface,
        assignment.target,
        assignment.visual_clip.as_ref(),
    );
    let cpu_element = render_scene_elements_for_surfaces(std::slice::from_ref(&surface), 1.0)
        .into_iter()
        .next()
        .expect("CPU scene element");
    let cpu_plans = cpu_element.content_regions().to_vec();

    assert_eq!(cpu_plans, gles_plans);
    assert_eq!(
        cpu_element.backing_target(),
        xwayland_visual_backing_target(&surface, surface.visual_clip.as_ref())
    );
    let mut xwayland_surface = surface.clone();
    xwayland_surface.render_backend = SurfaceRenderBackend::Xwayland;
    let xwayland_element =
        render_scene_elements_for_surfaces(std::slice::from_ref(&xwayland_surface), 1.0)
            .into_iter()
            .next()
            .expect("XWayland CPU scene element");
    assert_eq!(
        xwayland_element.backing_target(),
        xwayland_visual_backing_target(&xwayland_surface, xwayland_surface.visual_clip.as_ref(),)
    );
    assert!(xwayland_element.backing_target().is_some());
    assert!(
        cpu_plans
            .iter()
            .any(|plan| { plan.clip == Some(SurfaceTargetRect::new(84, 70, 332, 10)) })
    );
    assert!(cpu_plans.iter().all(|plan| {
        plan.clip
            .is_some_and(|clip| !clip.intersects(SurfaceTargetRect::new(100, 80, 300, 200)))
            || plan.content_target == SurfaceTargetRect::new(100, 80, 300, 200)
    }));
}

#[test]
fn task_3_aperture_damage_covers_old_and_new_root_bounds() {
    let previous_aperture = SurfaceVisualAperture::for_root_window_preview(
        (100, 100),
        BufferSize::new(332, 242).expect("root buffer"),
        (16, 10, 16, 32),
        SurfaceTargetRect::new(116, 110, 300, 200),
    );
    let current_aperture = SurfaceVisualAperture::for_root_window_preview(
        (500, 400),
        BufferSize::new(332, 242).expect("root buffer"),
        (16, 10, 16, 32),
        SurfaceTargetRect::new(516, 410, 300, 200),
    );
    let previous = RenderableSurface {
        alpha_multiplier: u32::MAX,
        surface_id: 17,
        x: 0,
        y: 0,
        width: 332,
        height: 242,
        placement: SurfacePlacement::absolute_root_at(100, 100),
        render_backend: SurfaceRenderBackend::Xwayland,
        render_placement: Some(SurfacePlacement::absolute_root_at(100, 100)),
        visual_clip: Some(previous_aperture),
        render_target_size: None,
        content_uv_extent: None,
        generation: 1,
        commit_sequence: SurfaceCommitSequence::initial(),
        buffer: shm_buffer(332, 242, vec![0xffff_0000; 332 * 242]),
        buffer_scale: 1,
        buffer_transform: wl_output::Transform::Normal,
        viewport_source: None,
        viewport_destination: None,
        damage: RenderableSurfaceDamage::Full,
    };
    let current = RenderableSurface {
        placement: SurfacePlacement::absolute_root_at(500, 400),
        render_backend: SurfaceRenderBackend::Xwayland,
        render_placement: Some(SurfacePlacement::absolute_root_at(500, 400)),
        visual_clip: Some(current_aperture),
        generation: 2,
        ..previous.clone()
    };
    let previous_element = render_scene_elements_for_surfaces(std::slice::from_ref(&previous), 1.0)
        .pop()
        .expect("previous scene element");
    let current_element = render_scene_elements_for_surfaces(std::slice::from_ref(&current), 1.0)
        .pop()
        .expect("current scene element");
    let previous_bounds = previous_element.backing_target().expect("previous bounds");
    let current_bounds = current_element.backing_target().expect("current bounds");
    let damage = partial_scene_damage_rects(
        &scene_surface_snapshots(std::slice::from_ref(&previous), 1.0),
        std::slice::from_ref(&current_element),
        &scene_surface_snapshots(std::slice::from_ref(&current), 1.0),
        1000,
        800,
    )
    .expect("same root produces partial damage");

    assert!(damage.contains(&previous_bounds.output_rect()));
    assert!(damage.contains(&current_bounds.output_rect()));
}

#[test]
fn desktop_scene_renderer_resize_growth_repairs_rescaled_bounds() {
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

    renderer.compose_reusing_frame(DesktopComposeRequest {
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
    });

    let resized_surface = RenderableSurface {
        width: 8,
        height: 6,
        generation: 2,
        render_placement: None,
        visual_clip: None,
        render_target_size: None,
        ..initial_surface
    };
    renderer.compose_reusing_frame(DesktopComposeRequest {
        frame: &mut frame,
        frame_width: 96,
        frame_height: 96,
        output_scale: 1.0,
        surfaces: std::slice::from_ref(&resized_surface),
        external_overlay_surface_ids: Vec::new(),
        special_workspace_dim: SpecialWorkspaceDim::default(),
        content_generation: 2,
        visual_state: DesktopVisualState::wallpaper_only(),
        client_cursor: None,
    });

    assert_eq!(
        renderer.last_rebuild_kind(),
        DesktopSceneRebuildKind::Partial
    );
    assert_eq!(
        renderer.last_frame_copy_kind(),
        DesktopFrameCopyKind::Partial
    );
    assert_eq!(renderer.last_rebuild_damage_rects.len(), 1);
    assert_eq!(
        renderer.last_rebuild_damage_rects,
        vec![OutputRect {
            x: FIRST_SURFACE_OFFSET.0,
            y: FIRST_SURFACE_OFFSET.1,
            width: 8,
            height: 6,
        }]
    );
}

#[test]
fn desktop_scene_renderer_repaints_only_partial_surface_damage() {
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

    let mut updated_pixels = vec![0xff00_00ff; 4 * 4];
    updated_pixels[5] = 0xff00_ff00;
    let updated_surface = RenderableSurface {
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
        &[updated_surface],
        2,
        DesktopVisualState::wallpaper_only(),
    );

    assert_eq!(frame[73 * 96 + 73], 0xff00_ff00);
    assert_eq!(frame[72 * 96 + 72], 0xffff_0000);
    assert_eq!(frame[72 * 96 + 73], 0xffff_0000);
    let stats = renderer.last_damage_debug_stats();
    assert_eq!(stats.kind, DesktopSceneRebuildKind::Partial);
    assert_eq!(stats.rect_count, 1);
    assert!(stats.damaged_area < stats.frame_area);
}

#[test]
fn desktop_partial_rebuild_projects_damage_before_visual_clip() {
    let mut renderer = DesktopSceneRenderer::default();
    let mut frame = vec![0; 220 * 220];
    let initial_surface = RenderableSurface {
        visual_clip: Some(SurfaceVisualAperture::logical_only(SurfaceTargetRect::new(
            50, 0, 50, 100,
        ))),
        ..solid_test_surface(7, 0, 0, 100, 100, 0xffff_0000)
    };
    renderer.compose_with_generation(
        &mut frame,
        220,
        220,
        std::slice::from_ref(&initial_surface),
        1,
        DesktopVisualState::wallpaper_only(),
    );

    let updated_surface = RenderableSurface {
        generation: 2,
        damage: RenderableSurfaceDamage::Partial(vec![SurfaceDamageRect {
            x: 75,
            y: 10,
            width: 10,
            height: 10,
        }]),
        buffer: shm_buffer(100, 100, vec![0xff00_ff00; 100 * 100]),
        ..initial_surface
    };
    renderer.compose_with_generation(
        &mut frame,
        220,
        220,
        std::slice::from_ref(&updated_surface),
        2,
        DesktopVisualState::wallpaper_only(),
    );

    assert_eq!(
        renderer.last_rebuild_kind(),
        DesktopSceneRebuildKind::Partial
    );
    assert_eq!(
        renderer.last_rebuild_damage_rects,
        vec![OutputRect {
            x: 75,
            y: 10,
            width: 10,
            height: 10,
        }]
    );
    assert_eq!(frame[15 * 220 + 80], 0xff00_ff00);
    assert_eq!(frame[15 * 220 + 90], 0xffff_0000);
}

#[test]
fn desktop_scene_renderer_reusing_frame_copies_only_partial_damage() {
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

    renderer.compose_reusing_frame(DesktopComposeRequest {
        frame: &mut frame,
        frame_width: 96,
        frame_height: 96,
        output_scale: 1.0,
        surfaces: &[initial_surface],
        external_overlay_surface_ids: Vec::new(),
        special_workspace_dim: SpecialWorkspaceDim::default(),
        content_generation: 1,
        visual_state: DesktopVisualState::wallpaper_only(),
        client_cursor: None,
    });
    assert_eq!(renderer.last_frame_copy_kind(), DesktopFrameCopyKind::Full);

    let mut updated_pixels = vec![0xffff_0000; 4 * 4];
    updated_pixels[5] = 0xff00_ff00;
    let updated_surface = RenderableSurface {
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

    renderer.compose_reusing_frame(DesktopComposeRequest {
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
    });

    assert_eq!(
        renderer.last_rebuild_kind(),
        DesktopSceneRebuildKind::Partial
    );
    assert_eq!(
        renderer.last_frame_copy_kind(),
        DesktopFrameCopyKind::Partial
    );
    assert_eq!(frame[73 * 96 + 73], 0xff00_ff00);
    assert_eq!(frame[72 * 96 + 72], 0xffff_0000);
}

#[test]
fn desktop_scene_renderer_repairs_exposed_region_from_lower_background_surface() {
    let mut renderer = DesktopSceneRenderer::default();
    let mut frame = vec![0; 16 * 16];
    let lower = solid_test_surface(701, 0, 0, 8, 8, 0xff00_ff00);
    let upper = solid_test_surface(702, 0, 0, 4, 4, 0xffff_0000);

    renderer.compose_reusing_frame(DesktopComposeRequest {
        frame: &mut frame,
        frame_width: 16,
        frame_height: 16,
        output_scale: 1.0,
        surfaces: &[lower.clone(), upper],
        external_overlay_surface_ids: Vec::new(),
        special_workspace_dim: SpecialWorkspaceDim::default(),
        content_generation: 1,
        visual_state: DesktopVisualState::wallpaper_only(),
        client_cursor: None,
    });
    assert_eq!(frame[0], 0xffff_0000);

    renderer.compose_reusing_frame(DesktopComposeRequest {
        frame: &mut frame,
        frame_width: 16,
        frame_height: 16,
        output_scale: 1.0,
        surfaces: std::slice::from_ref(&lower),
        external_overlay_surface_ids: Vec::new(),
        special_workspace_dim: SpecialWorkspaceDim::default(),
        content_generation: 2,
        visual_state: DesktopVisualState::wallpaper_only(),
        client_cursor: None,
    });

    assert_eq!(frame[0], 0xff00_ff00);
    assert_eq!(frame[3 * 16 + 3], 0xff00_ff00);
    assert_eq!(frame[7 * 16 + 7], 0xff00_ff00);
}
