use super::*;

#[test]
fn surface_local_point_maps_render_target_to_committed_logical_extent() {
    let mut surface = RenderableSurface {
        alpha_multiplier: u32::MAX,
        surface_id: 70,
        x: 0,
        y: 0,
        width: 1920,
        height: 1080,
        placement: SurfacePlacement::absolute_root_at(200, 100),
        render_backend: SurfaceRenderBackend::NativeWayland,
        render_placement: Some(SurfacePlacement::absolute_root_at(200, 100)),
        visual_clip: None,
        render_target_size: Some(BufferSize::new(800, 600).unwrap()),
        content_uv_extent: None,
        generation: 0,
        commit_sequence: SurfaceCommitSequence::initial(),
        buffer: shm_buffer(1920, 1080, vec![0; 1920 * 1080]),
        viewport_source: None,
        viewport_destination: None,
        buffer_scale: 1,
        buffer_transform: wl_output::Transform::Normal,
        damage: crate::compositor::RenderableSurfaceDamage::full(),
    };
    surface.width = 1920;

    assert_eq!(
        surface_local_point_at_origin(&surface, (200, 100), 600.0, 400.0),
        Some((960.0, 540.0)),
        "the rendered target center maps to the committed surface-local center"
    );
    assert_eq!(
        surface_local_point_at_origin(&surface, (200, 100), 1000.0, 400.0),
        None,
        "points outside the rendered target do not hit the client surface"
    );
}

#[test]
fn surface_local_point_uses_viewport_destination_logical_extent() {
    let surface = RenderableSurface {
        alpha_multiplier: u32::MAX,
        surface_id: 71,
        x: 0,
        y: 0,
        width: 80,
        height: 40,
        placement: SurfacePlacement::absolute_root_at(20, 30),
        render_backend: SurfaceRenderBackend::NativeWayland,
        render_placement: Some(SurfacePlacement::absolute_root_at(20, 30)),
        visual_clip: None,
        render_target_size: Some(BufferSize::new(160, 80).unwrap()),
        content_uv_extent: None,
        generation: 0,
        commit_sequence: SurfaceCommitSequence::initial(),
        buffer: shm_buffer(200, 100, vec![0; 200 * 100]),
        viewport_source: Some(crate::compositor::ViewportSourceRect {
            x: 10.0,
            y: 5.0,
            width: 40.0,
            height: 20.0,
        }),
        viewport_destination: Some(BufferSize::new(80, 40).unwrap()),
        buffer_scale: 2,
        buffer_transform: wl_output::Transform::Normal,
        damage: crate::compositor::RenderableSurfaceDamage::full(),
    };

    assert_eq!(
        surface_local_point_at_origin(&surface, (20, 30), 100.0, 70.0),
        Some((40.0, 20.0)),
        "viewport and buffer-scale mapping preserves surface-local coordinates"
    );
}

#[test]
fn surface_local_point_rejects_visual_clip_and_maps_visible_content() {
    let surface = RenderableSurface {
        alpha_multiplier: u32::MAX,
        surface_id: 72,
        x: 0,
        y: 0,
        width: 1920,
        height: 1080,
        placement: SurfacePlacement::absolute_root_at(200, 100),
        render_backend: SurfaceRenderBackend::NativeWayland,
        render_placement: Some(SurfacePlacement::absolute_root_at(200, 100)),
        visual_clip: Some(SurfaceVisualAperture::logical_only(SurfaceTargetRect::new(
            100, 50, 400, 300,
        ))),
        render_target_size: Some(BufferSize::new(800, 600).unwrap()),
        content_uv_extent: None,
        generation: 0,
        commit_sequence: SurfaceCommitSequence::initial(),
        buffer: shm_buffer(1920, 1080, vec![0; 1920 * 1080]),
        viewport_source: None,
        viewport_destination: None,
        buffer_scale: 1,
        buffer_transform: wl_output::Transform::Normal,
        damage: crate::compositor::RenderableSurfaceDamage::full(),
    };
    let assignment = surface_render_space_assignments(std::slice::from_ref(&surface), 1.0)
        .into_iter()
        .next()
        .expect("surface assignment");

    assert_eq!(
        surface_local_point_for_assignment(&surface, &assignment, 250.0, 150.0),
        Some((120.0, 90.0)),
        "visible clipped pixels preserve their position within the full logical surface"
    );
    assert_eq!(
        surface_local_point_for_assignment(&surface, &assignment, 550.0, 400.0),
        None,
        "content hidden by the visual aperture must not receive input"
    );
}

#[test]
fn surface_input_mapping_composes_with_presented_window_inverse_transform() {
    let surface = RenderableSurface {
        alpha_multiplier: u32::MAX,
        surface_id: 73,
        x: 0,
        y: 0,
        width: 1920,
        height: 1080,
        placement: SurfacePlacement::absolute_root_at(200, 100),
        render_backend: SurfaceRenderBackend::NativeWayland,
        render_placement: Some(SurfacePlacement::absolute_root_at(200, 100)),
        visual_clip: None,
        render_target_size: Some(BufferSize::new(800, 600).unwrap()),
        content_uv_extent: None,
        generation: 0,
        commit_sequence: SurfaceCommitSequence::initial(),
        buffer: shm_buffer(1920, 1080, vec![0; 1920 * 1080]),
        viewport_source: None,
        viewport_destination: None,
        buffer_scale: 1,
        buffer_transform: wl_output::Transform::Normal,
        damage: crate::compositor::RenderableSurfaceDamage::full(),
    };
    let assignment = surface_render_space_assignments(std::slice::from_ref(&surface), 1.0)
        .into_iter()
        .next()
        .expect("surface render assignment");
    let presented_transform = PresentationGeometryTransform::new(
        PresentationRect::new(200.0, 100.0, 800.0, 600.0).unwrap(),
        PresentationRect::new(400.0, 200.0, 400.0, 300.0).unwrap(),
    );
    let canonical_point = presented_transform
        .inverse_map_point_unbounded((500.0, 250.0))
        .expect("inverse presented-window point");

    assert_eq!(canonical_point, (400.0, 200.0));
    assert_eq!(
        surface_local_point_for_assignment(
            &surface,
            &assignment,
            canonical_point.0,
            canonical_point.1,
        ),
        Some((480.0, 180.0)),
        "presentation inversion and render-target inversion compose into surface-local coordinates"
    );
}

#[test]
fn subsurface_origin_uses_parent_origin_without_surface_cascade() {
    let parent = RenderableSurface {
        alpha_multiplier: u32::MAX,
        surface_id: 1,
        x: 0,
        y: 0,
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
    let child = RenderableSurface {
        alpha_multiplier: u32::MAX,
        surface_id: 2,
        x: 0,
        y: 0,
        width: 20,
        height: 10,
        placement: SurfacePlacement::subsurface(1, 10, 12),
        render_backend: SurfaceRenderBackend::NativeWayland,
        render_placement: None,
        visual_clip: None,
        render_target_size: None,
        content_uv_extent: None,
        generation: 0,
        commit_sequence: SurfaceCommitSequence::initial(),
        buffer: shm_buffer(20, 10, vec![0; 20 * 10]),
        viewport_source: None,
        viewport_destination: None,
        buffer_scale: 1,
        buffer_transform: wl_output::Transform::Normal,
        damage: crate::compositor::RenderableSurfaceDamage::full(),
    };

    let origins = surface_origins(&[parent, child]);

    assert_eq!(origins, vec![(72, 72), (82, 84)]);
}

#[test]
fn surface_origins_fast_path_keeps_root_cascade_and_placements() {
    let first = RenderableSurface {
        alpha_multiplier: u32::MAX,
        surface_id: 1,
        x: 3,
        y: 4,
        width: 100,
        height: 80,
        placement: SurfacePlacement::root_at(5, 6),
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
    let second = RenderableSurface {
        alpha_multiplier: u32::MAX,
        surface_id: 2,
        x: 7,
        y: 8,
        width: 20,
        height: 10,
        placement: SurfacePlacement::root_at(9, 10),
        render_backend: SurfaceRenderBackend::NativeWayland,
        render_placement: None,
        visual_clip: None,
        render_target_size: None,
        content_uv_extent: None,
        generation: 0,
        commit_sequence: SurfaceCommitSequence::initial(),
        buffer: shm_buffer(20, 10, vec![0; 20 * 10]),
        viewport_source: None,
        viewport_destination: None,
        buffer_scale: 1,
        buffer_transform: wl_output::Transform::Normal,
        damage: crate::compositor::RenderableSurfaceDamage::full(),
    };

    let origins = surface_origins(&[first, second]);

    assert_eq!(origins, vec![(80, 82), (120, 122)]);
}
