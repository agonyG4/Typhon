use super::*;

#[test]
fn xwayland_grow_preview_renders_black_backing_without_scaling() {
    let surface = RenderableSurface {
        alpha_multiplier: u32::MAX,
        surface_id: 7,
        x: 0,
        y: 0,
        width: 800,
        height: 600,
        placement: SurfacePlacement::absolute_root_at(100, 100),
        render_backend: SurfaceRenderBackend::Xwayland,
        render_placement: Some(SurfacePlacement::absolute_root_at(100, 100)),
        visual_clip: Some(SurfaceVisualAperture::logical_only(SurfaceTargetRect::new(
            100, 100, 1100, 760,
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

    let element = render_scene_elements_for_surfaces(std::slice::from_ref(&surface), 1.0)
        .pop()
        .expect("XWayland scene element");
    assert_eq!(
        element.backing_target(),
        Some(SurfaceTargetRect::new(100, 100, 1100, 760))
    );
    assert_eq!(
        element.target(),
        SurfaceTargetRect::new(100, 100, 800, 600),
        "the stale client texture remains at its committed size"
    );

    let mut frame = vec![0; 1300 * 900];
    compose_output(
        &mut frame,
        1300,
        900,
        std::slice::from_ref(&surface),
        DesktopVisualState::wallpaper_only(),
    );
    assert_eq!(frame[(100 * 1300 + 100) as usize], 0xffff_0000);
    assert_eq!(frame[(100 * 1300 + 100 + 800) as usize], 0xff00_0000);
    assert_eq!(frame[(100 + 600) * 1300 + 100], 0xff00_0000);
}

#[test]
fn native_absolute_root_preview_does_not_get_xwayland_backing() {
    let surface = RenderableSurface {
        alpha_multiplier: u32::MAX,
        surface_id: 11,
        x: 0,
        y: 0,
        width: 800,
        height: 600,
        placement: SurfacePlacement::absolute_root_at(100, 100),
        render_backend: SurfaceRenderBackend::NativeWayland,
        render_placement: Some(SurfacePlacement::absolute_root_at(100, 100)),
        visual_clip: Some(SurfaceVisualAperture::logical_only(SurfaceTargetRect::new(
            100, 100, 1100, 760,
        ))),
        render_target_size: None,
        content_uv_extent: None,
        generation: 1,
        commit_sequence: SurfaceCommitSequence::initial(),
        buffer: shm_buffer(800, 600, vec![0x80ff_0000; 800 * 600]),
        viewport_source: None,
        viewport_destination: None,
        buffer_scale: 1,
        buffer_transform: wl_output::Transform::Normal,
        damage: crate::compositor::RenderableSurfaceDamage::full(),
    };

    let element = render_scene_elements_for_surfaces(std::slice::from_ref(&surface), 1.0)
        .pop()
        .expect("native scene element");
    assert_eq!(element.backing_target(), None);
    assert!(server_frame_rects_for_surface(&surface).is_empty());

    let mut frame = vec![0; 1300 * 900];
    let transparent_surface = RenderableSurface {
        buffer: shm_buffer(800, 600, vec![0x0000_0000; 800 * 600]),
        ..surface
    };
    compose_output(
        &mut frame,
        1300,
        900,
        std::slice::from_ref(&transparent_surface),
        DesktopVisualState::wallpaper_only(),
    );
    assert_eq!(frame[100 * 1300 + 100], OUTPUT_BACKGROUND);
}

#[test]
fn non_absolute_root_preview_does_not_get_xwayland_backing() {
    let surface = RenderableSurface {
        alpha_multiplier: u32::MAX,
        surface_id: 8,
        x: 0,
        y: 0,
        width: 800,
        height: 600,
        placement: SurfacePlacement::root_at(100, 100),
        render_backend: SurfaceRenderBackend::NativeWayland,
        render_placement: Some(SurfacePlacement::root_at(100, 100)),
        visual_clip: Some(SurfaceVisualAperture::logical_only(SurfaceTargetRect::new(
            100, 100, 1100, 760,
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

    let element = render_scene_elements_for_surfaces(std::slice::from_ref(&surface), 1.0)
        .pop()
        .expect("ordinary scene element");
    assert_eq!(element.backing_target(), None);
}

#[test]
fn ordinary_xdg_and_managed_x11_surfaces_emit_no_server_frame_primitives() {
    let xdg = RenderableSurface {
        alpha_multiplier: u32::MAX,
        surface_id: 9,
        x: 0,
        y: 0,
        width: 80,
        height: 60,
        placement: SurfacePlacement::root_at(24, 32),
        render_backend: SurfaceRenderBackend::NativeWayland,
        render_placement: None,
        visual_clip: None,
        render_target_size: None,
        content_uv_extent: None,
        generation: 1,
        commit_sequence: SurfaceCommitSequence::initial(),
        buffer: shm_buffer(80, 60, vec![0xffff_0000; 80 * 60]),
        viewport_source: None,
        viewport_destination: None,
        buffer_scale: 1,
        buffer_transform: wl_output::Transform::Normal,
        damage: crate::compositor::RenderableSurfaceDamage::full(),
    };
    let x11 = RenderableSurface {
        alpha_multiplier: u32::MAX,
        surface_id: 10,
        placement: SurfacePlacement::absolute_root_at(48, 40),
        render_backend: SurfaceRenderBackend::NativeWayland,
        render_placement: None,
        ..xdg.clone()
    };

    for surface in [&xdg, &x11] {
        assert!(server_frame_rects_for_surface(surface).is_empty());
        let element = render_scene_elements_for_surfaces(std::slice::from_ref(surface), 1.0)
            .pop()
            .expect("ordinary scene element");
        assert_eq!(element.backing_target(), None);
    }
}

#[test]
fn content_uv_extent_crops_and_edge_extends_from_the_top_left() {
    let surface = RenderableSurface {
        alpha_multiplier: u32::MAX,
        surface_id: 7,
        x: 0,
        y: 0,
        width: 100,
        height: 50,
        placement: SurfacePlacement::root(),
        render_backend: SurfaceRenderBackend::NativeWayland,
        render_placement: None,
        visual_clip: None,
        render_target_size: None,
        content_uv_extent: Some(crate::compositor::surface::ContentUvExtent {
            width: 0.5,
            height: 1.5,
            edge_extend: true,
        }),
        generation: 1,
        commit_sequence: SurfaceCommitSequence::initial(),
        buffer: shm_buffer(100, 50, vec![0xffff_0000; 100 * 50]),
        viewport_source: None,
        viewport_destination: None,
        buffer_scale: 1,
        buffer_transform: wl_output::Transform::Normal,
        damage: crate::compositor::RenderableSurfaceDamage::full(),
    };

    let plan = surface_render_plan(&surface, SurfaceTargetRect::new(0, 0, 50, 75));

    assert_eq!(
        plan.content_uv,
        SurfaceUvQuad {
            top_left: [0.0, 0.0],
            bottom_left: [0.0, 1.5],
            bottom_right: [0.5, 1.5],
            top_right: [0.5, 0.0],
        }
    );
}

#[test]
fn content_uv_extent_never_samples_past_a_viewport_source() {
    let surface = RenderableSurface {
        alpha_multiplier: u32::MAX,
        surface_id: 7,
        x: 0,
        y: 0,
        width: 100,
        height: 50,
        placement: SurfacePlacement::root(),
        render_backend: SurfaceRenderBackend::NativeWayland,
        render_placement: None,
        visual_clip: None,
        render_target_size: None,
        content_uv_extent: Some(crate::compositor::surface::ContentUvExtent {
            width: 0.5,
            height: 1.5,
            edge_extend: true,
        }),
        generation: 1,
        commit_sequence: SurfaceCommitSequence::initial(),
        buffer: shm_buffer(200, 100, vec![0xffff_0000; 200 * 100]),
        viewport_source: ViewportSourceRect::new(0.0, 0.0, 100.0, 50.0),
        viewport_destination: None,
        buffer_scale: 1,
        buffer_transform: wl_output::Transform::Normal,
        damage: crate::compositor::RenderableSurfaceDamage::full(),
    };

    let plan = surface_render_plan(&surface, SurfaceTargetRect::new(0, 0, 50, 75));

    // Cropped to half the source width, stretched over the taller target
    // instead of reading the stale buffer rows below the source.
    assert_eq!(
        plan.content_uv,
        SurfaceUvQuad {
            top_left: [0.0, 0.0],
            bottom_left: [0.0, 0.5],
            bottom_right: [0.25, 0.5],
            top_right: [0.25, 0.0],
        }
    );
}

#[test]
fn viewport_source_selects_source_uv_without_changing_target() {
    let surface = RenderableSurface {
        alpha_multiplier: u32::MAX,
        surface_id: 7,
        x: 0,
        y: 0,
        width: 100,
        height: 50,
        placement: SurfacePlacement::root(),
        render_backend: SurfaceRenderBackend::NativeWayland,
        render_placement: None,
        visual_clip: None,
        render_target_size: None,
        content_uv_extent: None,
        generation: 1,
        commit_sequence: SurfaceCommitSequence::initial(),
        buffer: shm_buffer(200, 100, vec![0xffff_0000; 200 * 100]),
        viewport_source: ViewportSourceRect::new(20.0, 10.0, 100.0, 50.0),
        viewport_destination: None,
        buffer_scale: 1,
        buffer_transform: wl_output::Transform::Normal,
        damage: crate::compositor::RenderableSurfaceDamage::full(),
    };

    let plan = surface_render_plan(&surface, SurfaceTargetRect::new(0, 0, 100, 50));

    assert_eq!(plan.content_target.width(), 100);
    assert_eq!(plan.content_target.height(), 50);
    assert_eq!(
        plan.content_uv,
        SurfaceUvQuad {
            top_left: [0.1, 0.1],
            bottom_left: [0.1, 0.6],
            bottom_right: [0.6, 0.6],
            top_right: [0.6, 0.1],
        }
    );
}

#[test]
fn transformed_render_plan_clip_interpolates_source_corners() {
    let mut surface = solid_test_surface(7, 0, 0, 2, 3, 0xffff_0000);
    surface.buffer = shm_buffer(3, 2, vec![0; 6]);
    surface.buffer_transform = wl_output::Transform::_90;
    let plan = surface_render_plan_with_clip(
        &surface,
        SurfaceTargetRect::new(0, 0, 2, 3),
        Some(SurfaceTargetRect::new(0, 0, 1, 3)),
    );

    assert_eq!(plan.content_target, SurfaceTargetRect::new(0, 0, 1, 3));
    assert_eq!(plan.content_uv.top_left, [0.0, 1.0]);
    assert_eq!(plan.content_uv.bottom_left, [1.0, 1.0]);
    assert_eq!(plan.content_uv.bottom_right, [1.0, 0.5]);
    assert_eq!(plan.content_uv.top_right, [0.0, 0.5]);
}

#[test]
fn flipped_render_plan_clip_interpolates_reversed_source_axis() {
    let mut surface = solid_test_surface(7, 0, 0, 3, 2, 0xffff_0000);
    surface.buffer_transform = wl_output::Transform::Flipped;
    let plan = surface_render_plan_with_clip(
        &surface,
        SurfaceTargetRect::new(0, 0, 3, 2),
        Some(SurfaceTargetRect::new(0, 0, 1, 2)),
    );

    assert_eq!(plan.content_target, SurfaceTargetRect::new(0, 0, 1, 2));
    assert_eq!(plan.content_uv.top_left, [1.0, 0.0]);
    assert_eq!(plan.content_uv.bottom_left, [1.0, 1.0]);
    assert_eq!(plan.content_uv.bottom_right, [2.0 / 3.0, 1.0]);
    assert_eq!(plan.content_uv.top_right, [2.0 / 3.0, 0.0]);
}

#[test]
fn viewport_transform_render_plan_clip_interpolates_cropped_source() {
    let mut surface = solid_test_surface(7, 0, 0, 2, 2, 0xffff_0000);
    surface.buffer = shm_buffer(2, 4, vec![0; 8]);
    surface.buffer_transform = wl_output::Transform::_90;
    surface.viewport_source = ViewportSourceRect::new(2.0, 0.0, 2.0, 2.0);
    let plan = surface_render_plan_with_clip(
        &surface,
        SurfaceTargetRect::new(0, 0, 2, 2),
        Some(SurfaceTargetRect::new(0, 0, 1, 2)),
    );

    assert_eq!(plan.content_target, SurfaceTargetRect::new(0, 0, 1, 2));
    assert_eq!(plan.content_uv.top_left, [0.0, 0.5]);
    assert_eq!(plan.content_uv.bottom_left, [1.0, 0.5]);
    assert_eq!(plan.content_uv.bottom_right, [1.0, 0.25]);
    assert_eq!(plan.content_uv.top_right, [0.0, 0.25]);
}

#[test]
fn task_05_8_shrink_clips_without_scaling() {
    let near_surface = RenderableSurface {
        alpha_multiplier: u32::MAX,
        surface_id: 7,
        x: 0,
        y: 0,
        width: 1000,
        height: 700,
        placement: SurfacePlacement::root(),
        render_backend: SurfaceRenderBackend::NativeWayland,
        render_placement: None,
        visual_clip: Some(SurfaceVisualAperture::logical_only(SurfaceTargetRect::new(
            0, 0, 800, 600,
        ))),
        render_target_size: None,
        content_uv_extent: None,
        generation: 1,
        commit_sequence: SurfaceCommitSequence::initial(),
        buffer: shm_buffer(1000, 700, vec![0xffff_0000; 1000 * 700]),
        viewport_source: None,
        viewport_destination: None,
        buffer_scale: 1,
        buffer_transform: wl_output::Transform::Normal,
        damage: crate::compositor::RenderableSurfaceDamage::full(),
    };
    let near = surface_render_plan(&near_surface, SurfaceTargetRect::new(0, 0, 1000, 700));
    assert_eq!(
        (near.content_target.width(), near.content_target.height()),
        (800, 600)
    );
    assert_eq!(near.content_uv.top_left, [0.0, 0.0]);
    assert_eq!(near.content_uv.top_right, [0.8, 0.0]);
    assert_eq!(near.content_uv.bottom_left, [0.0, 600.0 / 700.0]);
    assert_eq!(near.content_uv.bottom_right, [0.8, 600.0 / 700.0]);

    let far_surface = RenderableSurface {
        visual_clip: Some(SurfaceVisualAperture::logical_only(SurfaceTargetRect::new(
            200, 100, 800, 600,
        ))),
        render_target_size: None,
        ..near_surface
    };
    let far = surface_render_plan(&far_surface, SurfaceTargetRect::new(0, 0, 1000, 700));
    assert_eq!((far.content_target.x(), far.content_target.y()), (200, 100));
    assert_eq!(
        (far.content_target.width(), far.content_target.height()),
        (800, 600)
    );
    assert_eq!(far.content_uv.top_left, [0.2, 100.0 / 700.0]);
    assert_eq!(far.content_uv.top_right, [1.0, 100.0 / 700.0]);
    assert_eq!(far.content_uv.bottom_left, [0.2, 1.0]);
    assert_eq!(far.content_uv.bottom_right, [1.0, 1.0]);
}

#[test]
fn active_resize_clip_uses_default_root_render_space_origin() {
    let surface = RenderableSurface {
        alpha_multiplier: u32::MAX,
        surface_id: 7,
        x: 0,
        y: 0,
        width: 300,
        height: 200,
        placement: SurfacePlacement::root(),
        render_backend: SurfaceRenderBackend::NativeWayland,
        render_placement: None,
        visual_clip: Some(SurfaceVisualAperture::logical_only(SurfaceTargetRect::new(
            0, 0, 340, 230,
        ))),
        render_target_size: None,
        content_uv_extent: None,
        generation: 1,
        commit_sequence: SurfaceCommitSequence::initial(),
        buffer: shm_buffer(300, 200, vec![0xffff_0000; 300 * 200]),
        viewport_source: None,
        viewport_destination: None,
        buffer_scale: 1,
        buffer_transform: wl_output::Transform::Normal,
        damage: crate::compositor::RenderableSurfaceDamage::full(),
    };

    let element = render_scene_elements_for_surfaces(&[surface], 1.0)
        .pop()
        .expect("render element");

    assert_eq!(
        element.target(),
        SurfaceTargetRect::new(FIRST_SURFACE_OFFSET.0, FIRST_SURFACE_OFFSET.1, 300, 200)
    );
    assert_eq!(
        element.visible_target(),
        SurfaceTargetRect::new(FIRST_SURFACE_OFFSET.0, FIRST_SURFACE_OFFSET.1, 300, 200)
    );
}

#[test]
fn active_resize_clip_uses_cascaded_root_render_space_origin() {
    let first = RenderableSurface {
        alpha_multiplier: u32::MAX,
        surface_id: 7,
        x: 0,
        y: 0,
        width: 120,
        height: 80,
        placement: SurfacePlacement::root(),
        render_backend: SurfaceRenderBackend::NativeWayland,
        render_placement: None,
        visual_clip: None,
        render_target_size: None,
        content_uv_extent: None,
        generation: 1,
        commit_sequence: SurfaceCommitSequence::initial(),
        buffer: shm_buffer(120, 80, vec![0xffff_0000; 120 * 80]),
        viewport_source: None,
        viewport_destination: None,
        buffer_scale: 1,
        buffer_transform: wl_output::Transform::Normal,
        damage: crate::compositor::RenderableSurfaceDamage::full(),
    };
    let second = RenderableSurface {
        alpha_multiplier: u32::MAX,
        surface_id: 8,
        width: 300,
        height: 200,
        visual_clip: Some(SurfaceVisualAperture::logical_only(SurfaceTargetRect::new(
            0, 0, 340, 230,
        ))),
        render_target_size: None,
        buffer: shm_buffer(300, 200, vec![0xffff_0000; 300 * 200]),
        ..first.clone()
    };

    let elements = render_scene_elements_for_surfaces(&[first, second], 1.0);
    let second = &elements[1];
    let origin = (
        FIRST_SURFACE_OFFSET.0 + SURFACE_CASCADE_STEP,
        FIRST_SURFACE_OFFSET.1 + SURFACE_CASCADE_STEP,
    );

    assert_eq!(
        second.visible_target(),
        SurfaceTargetRect::new(origin.0, origin.1, 300, 200)
    );
}

#[test]
fn frozen_lifecycle_layout_preserves_cascaded_visible_bounds_after_isolation() {
    let first = solid_test_surface(1, 0, 0, 40, 30, 0xffff_0000);
    let second = solid_test_surface(2, 0, 0, 40, 30, 0xff00_ff00);
    let mut target = solid_test_surface(3, 0, 0, 100, 80, 0xff00_00ff);
    target.placement = SurfacePlacement::root();
    target.visual_clip = Some(SurfaceVisualAperture::logical_only(SurfaceTargetRect::new(
        0, 0, 80, 70,
    )));
    let mut child = solid_test_surface(4, 5, 7, 50, 40, 0xffff_ffff);
    child.x = 5;
    child.y = 7;
    child.placement = SurfacePlacement::subsurface(3, 60, 50);
    child.visual_clip = Some(SurfaceVisualAperture::logical_only(SurfaceTargetRect::new(
        60, 50, 30, 20,
    )));

    let scene = vec![first, second, target.clone(), child.clone()];
    let active_assignments = surface_render_space_assignments(&scene, 1.0);
    assert_eq!(
        active_assignments[3].target,
        SurfaceTargetRect::new(201, 193, 50, 40)
    );
    let active_visible = scene
        .iter()
        .zip(&active_assignments)
        .skip(2)
        .map(|(surface, assignment)| {
            RenderSceneElement::from_surface_with_aperture(
                surface,
                assignment.target,
                assignment.visual_clip.clone(),
            )
            .visible_target()
        })
        .collect::<Vec<_>>();
    assert_eq!(active_visible[0], SurfaceTargetRect::new(136, 136, 80, 70));
    assert_eq!(active_visible[1], SurfaceTargetRect::new(201, 193, 25, 13));

    let presentation_generations = HashMap::from_iter([(3, 11), (4, 12)]);
    let frozen = FrozenLifecycleRenderLayout::capture(
        &scene,
        &[target.clone(), child.clone()],
        &presentation_generations,
    )
    .expect("capture the target root and child from the full scene");
    let isolated = [target, child];
    let frozen_visible = isolated
        .iter()
        .map(|surface| {
            let assignment = frozen
                .assignment_for(surface, 1.0)
                .expect("resolve the exact retained presentation");
            RenderSceneElement::from_surface_with_aperture(
                surface,
                assignment.target,
                assignment.visual_clip,
            )
            .visible_target()
        })
        .collect::<Vec<_>>();

    assert_eq!(frozen_visible, active_visible);
    assert_eq!(frozen_visible[0], SurfaceTargetRect::new(136, 136, 80, 70));
    assert_eq!(frozen_visible[1], SurfaceTargetRect::new(201, 193, 25, 13));
}

#[test]
fn active_resize_clip_preserves_csd_window_geometry_offset() {
    let surface = RenderableSurface {
        alpha_multiplier: u32::MAX,
        surface_id: 7,
        x: 0,
        y: 0,
        width: 372,
        height: 272,
        placement: SurfacePlacement::root(),
        render_backend: SurfaceRenderBackend::NativeWayland,
        render_placement: Some(SurfacePlacement::root_at(-16, -10)),
        visual_clip: Some(SurfaceVisualAperture::logical_only(SurfaceTargetRect::new(
            0, 0, 340, 230,
        ))),
        render_target_size: None,
        content_uv_extent: None,
        generation: 1,
        commit_sequence: SurfaceCommitSequence::initial(),
        buffer: shm_buffer(372, 272, vec![0xffff_0000; 372 * 272]),
        viewport_source: None,
        viewport_destination: None,
        buffer_scale: 1,
        buffer_transform: wl_output::Transform::Normal,
        damage: crate::compositor::RenderableSurfaceDamage::full(),
    };

    let element = render_scene_elements_for_surfaces(&[surface], 1.0)
        .pop()
        .expect("render element");

    assert_eq!(
        element.target(),
        SurfaceTargetRect::new(
            FIRST_SURFACE_OFFSET.0 - 16,
            FIRST_SURFACE_OFFSET.1 - 10,
            372,
            272
        )
    );
    assert_eq!(
        element.visible_target(),
        SurfaceTargetRect::new(FIRST_SURFACE_OFFSET.0, FIRST_SURFACE_OFFSET.1, 340, 230)
    );
}

#[test]
fn active_resize_clip_uses_same_output_scale_rounding_as_target() {
    let surface = RenderableSurface {
        alpha_multiplier: u32::MAX,
        surface_id: 7,
        x: 1,
        y: 1,
        width: 301,
        height: 201,
        placement: SurfacePlacement::root_at(1, 1),
        render_backend: SurfaceRenderBackend::NativeWayland,
        render_placement: None,
        visual_clip: Some(SurfaceVisualAperture::logical_only(SurfaceTargetRect::new(
            1, 1, 301, 201,
        ))),
        render_target_size: None,
        content_uv_extent: None,
        generation: 1,
        commit_sequence: SurfaceCommitSequence::initial(),
        buffer: shm_buffer(301, 201, vec![0xffff_0000; 301 * 201]),
        viewport_source: None,
        viewport_destination: None,
        buffer_scale: 1,
        buffer_transform: wl_output::Transform::Normal,
        damage: crate::compositor::RenderableSurfaceDamage::full(),
    };

    let element = render_scene_elements_for_surfaces(&[surface], 1.25)
        .pop()
        .expect("render element");

    assert_eq!(element.visible_target(), element.target());
}

#[test]
fn active_resize_clip_keeps_all_resize_edges_in_render_space() {
    for clip in [
        SurfaceTargetRect::new(0, 0, 260, 200),
        SurfaceTargetRect::new(40, 0, 260, 200),
        SurfaceTargetRect::new(0, 30, 300, 170),
        SurfaceTargetRect::new(40, 30, 260, 170),
        SurfaceTargetRect::new(0, 0, 300, 170),
    ] {
        let surface = RenderableSurface {
            alpha_multiplier: u32::MAX,
            surface_id: 7,
            x: 0,
            y: 0,
            width: 300,
            height: 200,
            placement: SurfacePlacement::root(),
            render_backend: SurfaceRenderBackend::NativeWayland,
            render_placement: None,
            visual_clip: Some(SurfaceVisualAperture::logical_only(clip)),
            render_target_size: None,
            content_uv_extent: None,
            generation: 1,
            commit_sequence: SurfaceCommitSequence::initial(),
            buffer: shm_buffer(300, 200, vec![0xffff_0000; 300 * 200]),
            viewport_source: None,
            viewport_destination: None,
            buffer_scale: 1,
            buffer_transform: wl_output::Transform::Normal,
            damage: crate::compositor::RenderableSurfaceDamage::full(),
        };

        let element = render_scene_elements_for_surfaces(&[surface], 1.0)
            .pop()
            .expect("render element");

        assert_eq!(
            element.visible_target(),
            SurfaceTargetRect::new(
                FIRST_SURFACE_OFFSET.0 + clip.x(),
                FIRST_SURFACE_OFFSET.1 + clip.y(),
                clip.width(),
                clip.height()
            )
        );
    }
}

#[test]
fn active_resize_clip_applies_to_subsurface_in_root_render_space() {
    let root = RenderableSurface {
        alpha_multiplier: u32::MAX,
        surface_id: 7,
        x: 0,
        y: 0,
        width: 300,
        height: 200,
        placement: SurfacePlacement::root(),
        render_backend: SurfaceRenderBackend::NativeWayland,
        render_placement: None,
        visual_clip: Some(SurfaceVisualAperture::logical_only(SurfaceTargetRect::new(
            0, 0, 320, 220,
        ))),
        render_target_size: None,
        content_uv_extent: None,
        generation: 1,
        commit_sequence: SurfaceCommitSequence::initial(),
        buffer: shm_buffer(300, 200, vec![0xffff_0000; 300 * 200]),
        viewport_source: None,
        viewport_destination: None,
        buffer_scale: 1,
        buffer_transform: wl_output::Transform::Normal,
        damage: crate::compositor::RenderableSurfaceDamage::full(),
    };
    let child = RenderableSurface {
        alpha_multiplier: u32::MAX,
        surface_id: 8,
        x: 0,
        y: 0,
        width: 40,
        height: 30,
        placement: SurfacePlacement::subsurface(7, 260, 20),
        render_backend: SurfaceRenderBackend::NativeWayland,
        render_placement: None,
        visual_clip: Some(SurfaceVisualAperture::logical_only(SurfaceTargetRect::new(
            0, 0, 280, 220,
        ))),
        render_target_size: None,
        content_uv_extent: None,
        generation: 1,
        commit_sequence: SurfaceCommitSequence::initial(),
        buffer: shm_buffer(40, 30, vec![0xffff_0000; 40 * 30]),
        viewport_source: None,
        viewport_destination: None,
        buffer_scale: 1,
        buffer_transform: wl_output::Transform::Normal,
        damage: crate::compositor::RenderableSurfaceDamage::full(),
    };

    let elements = render_scene_elements_for_surfaces(&[root, child], 1.0);
    let child = &elements[1];

    assert_eq!(
        child.visible_target(),
        SurfaceTargetRect::new(
            FIRST_SURFACE_OFFSET.0 + 260,
            FIRST_SURFACE_OFFSET.1 + 20,
            20,
            30
        )
    );
}

#[test]
fn task_05_8_scene_snapshot_tracks_visual_clip_changes() {
    let previous = RenderableSurface {
        alpha_multiplier: u32::MAX,
        surface_id: 7,
        x: 0,
        y: 0,
        width: 1000,
        height: 700,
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
        buffer: shm_buffer(1000, 700, vec![0xffff_0000; 1000 * 700]),
        viewport_source: None,
        viewport_destination: None,
        buffer_scale: 1,
        buffer_transform: wl_output::Transform::Normal,
        damage: crate::compositor::RenderableSurfaceDamage::full(),
    };
    let mut current = previous.clone();
    current.visual_clip = Some(SurfaceVisualAperture::logical_only(SurfaceTargetRect::new(
        0, 0, 800, 600,
    )));
    current.generation = 2;

    let previous_snapshot = scene_surface_snapshots(std::slice::from_ref(&previous), 1.0);
    let current_elements = render_scene_elements_for_surfaces(std::slice::from_ref(&current), 1.0);
    let current_snapshot = scene_surface_snapshots(std::slice::from_ref(&current), 1.0);
    let damage = partial_scene_damage_rects(
        &previous_snapshot,
        &current_elements,
        &current_snapshot,
        1200,
        900,
    )
    .expect("same surface can produce partial damage");

    assert_eq!(
        damage,
        vec![OutputRect {
            x: FIRST_SURFACE_OFFSET.0,
            y: FIRST_SURFACE_OFFSET.1,
            width: 1000,
            height: 700,
        }]
    );
}
