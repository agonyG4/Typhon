use super::*;

#[test]
fn window_visual_stack_order_keeps_each_decoration_with_its_window() {
    let surfaces = vec![
        solid_test_surface(701, 0, 0, 2, 2, 0xff00_0000),
        solid_test_surface(702, 2, 0, 2, 2, 0xff00_ff00),
        solid_test_surface(703, 4, 0, 2, 2, 0xff00_00ff),
    ];
    let decorations = vec![
        solid_test_decoration(
            WindowId::from_raw(1).expect("window id"),
            701,
            2,
            1,
            [0xff, 0x00, 0x00, 0xff],
        ),
        solid_test_decoration(
            WindowId::from_raw(3).expect("window id"),
            703,
            2,
            1,
            [0x00, 0x00, 0xff, 0xff],
        ),
    ];

    let groups = window_visual_stack_order(&surfaces, &decorations);

    assert_eq!(
        groups
            .iter()
            .map(WindowVisualGroup::root_surface_id)
            .collect::<Vec<_>>(),
        vec![701, 702, 703]
    );
    assert_eq!(groups[0].surface_indices(), &[0]);
    assert_eq!(groups[0].decoration_index(), Some(0));
    assert_eq!(groups[1].decoration_index(), None);
    assert_eq!(groups[2].decoration_index(), Some(1));
}

#[test]
fn window_visual_stack_order_discards_orphan_decorations_and_counts_them() {
    let surfaces = vec![solid_test_surface(701, 0, 0, 4, 4, 0xffff_0000)];
    let decorations = vec![solid_test_decoration(
        WindowId::from_raw(99).expect("orphan window id"),
        999,
        4,
        4,
        [0x00, 0xff, 0x00, 0xff],
    )];

    let groups = window_visual_stack_order(&surfaces, &decorations);

    assert_eq!(
        groups
            .iter()
            .map(WindowVisualGroup::root_surface_id)
            .collect::<Vec<_>>(),
        vec![701]
    );
    assert_eq!(
        WindowVisualGroup::orphan_decoration_count(&surfaces, &decorations),
        1
    );

    let mut renderer = DesktopSceneRenderer::default();
    renderer.set_decoration_instances(&decorations);
    let mut frame = vec![0; 8 * 8];
    renderer.compose_request(DesktopComposeRequest {
        frame: &mut frame,
        frame_width: 8,
        frame_height: 8,
        output_scale: 1.0,
        surfaces: &surfaces,
        external_overlay_surface_ids: Vec::new(),
        special_workspace_dim: SpecialWorkspaceDim::default(),
        content_generation: 1,
        visual_state: DesktopVisualState::wallpaper_only(),
        client_cursor: None,
    });

    assert_eq!(frame[0], 0xffff_0000);
    assert_eq!(renderer.last_orphan_decoration_count(), 1);
}

#[test]
fn visual_topology_cache_ignores_geometry_but_rechecks_parents_and_popups() {
    let root = solid_test_surface(701, 0, 0, 4, 4, 0xffff_0000);
    let mut child = solid_test_surface(702, 0, 0, 2, 2, 0xff00_00ff);
    child.placement = SurfacePlacement::subsurface(701, 0, 0);
    let mut surfaces = vec![root, child];
    let first = shared_visual_stack_groups(&surfaces, &[]);
    surfaces[1].x += 10;
    assert!(Arc::ptr_eq(
        &first,
        &shared_visual_stack_groups(&surfaces, &[])
    ));
    let popup = shared_visual_stack_groups(&surfaces, &[702]);
    assert_eq!(popup.len(), 2);
    assert!(!Arc::ptr_eq(&first, &popup));
    surfaces.swap(0, 1);
    let reordered = shared_visual_stack_groups(&surfaces, &[]);
    assert_eq!(*reordered, build_visual_stack_groups(&surfaces, &[]));
    assert!(!Arc::ptr_eq(&first, &reordered));
    surfaces[0].placement = surfaces[1].placement;
    let detached = shared_visual_stack_groups(&surfaces, &[]);
    assert_eq!(*detached, build_visual_stack_groups(&surfaces, &[]));
    assert_eq!(detached.len(), 2);
}

#[test]
fn popup_surfaces_paint_above_ssd_but_ordinary_subsurfaces_stay_with_the_window() {
    let root = solid_test_surface(701, 0, 0, 4, 4, 0xffff_0000);
    let mut ordinary_subsurface = solid_test_surface(702, 0, 0, 2, 2, 0xff00_00ff);
    ordinary_subsurface.placement = SurfacePlacement::subsurface(701, 0, 0);
    let mut popup = ordinary_subsurface.clone();
    popup.surface_id = 703;

    let decorations = vec![solid_test_decoration(
        WindowId::from_raw(99).expect("window id"),
        701,
        4,
        4,
        [0x00, 0xff, 0x00, 0xff],
    )];

    let ordinary_groups =
        window_visual_stack_order(&[root.clone(), ordinary_subsurface.clone()], &decorations);
    assert_eq!(ordinary_groups.len(), 1);
    assert_eq!(ordinary_groups[0].surface_indices(), &[0, 1]);
    assert_eq!(ordinary_groups[0].decoration_index(), Some(0));
    let ordinary_visual_groups = visual_stack_groups(&[root.clone(), ordinary_subsurface], &[]);
    assert_eq!(ordinary_visual_groups.len(), 1);
    assert_eq!(ordinary_visual_groups[0].root_surface_id(), 701);
    assert_eq!(ordinary_visual_groups[0].root_surface_index(), 0);
    assert_eq!(ordinary_visual_groups[0].surface_indices(), &[0, 1]);
    assert!(!ordinary_visual_groups[0].is_popup());

    let popup_surfaces = vec![root, popup];
    let popup_groups = window_visual_stack_order_with_popups(&popup_surfaces, &decorations, &[703]);
    assert_eq!(
        popup_groups
            .iter()
            .map(WindowVisualGroup::root_surface_id)
            .collect::<Vec<_>>(),
        vec![701, 703]
    );
    assert_eq!(popup_groups[0].surface_indices(), &[0]);
    assert_eq!(popup_groups[0].decoration_index(), Some(0));
    assert_eq!(popup_groups[1].surface_indices(), &[1]);
    assert_eq!(popup_groups[1].decoration_index(), None);
    let popup_visual_groups = visual_stack_groups(&popup_surfaces, &[703]);
    assert_eq!(popup_visual_groups.len(), 2);
    assert_eq!(popup_visual_groups[0].root_surface_id(), 701);
    assert_eq!(popup_visual_groups[0].root_surface_index(), 0);
    assert_eq!(popup_visual_groups[1].root_surface_id(), 703);
    assert_eq!(popup_visual_groups[1].root_surface_index(), 1);
    assert!(popup_visual_groups[1].is_popup());

    let mut renderer = DesktopSceneRenderer::default();
    renderer.set_decoration_instances(&decorations);
    renderer.set_popup_surface_ids(&[703]);
    let mut frame = vec![0; 4 * 4];
    renderer.compose_request(DesktopComposeRequest {
        frame: &mut frame,
        frame_width: 4,
        frame_height: 4,
        output_scale: 1.0,
        surfaces: &popup_surfaces,
        external_overlay_surface_ids: Vec::new(),
        special_workspace_dim: SpecialWorkspaceDim::default(),
        content_generation: 1,
        visual_state: DesktopVisualState::wallpaper_only(),
        client_cursor: None,
    });
    assert_eq!(frame[0], 0xff00_00ff);
}

#[test]
fn popup_visual_groups_inherit_toplevel_presentation_opacity_once() {
    let root = solid_test_surface(701, 0, 0, 1, 1, 0xffff_6432);
    let mut subsurface = solid_test_surface(702, 0, 0, 1, 1, 0xffff_6432);
    subsurface.placement = SurfacePlacement::subsurface(701, 1, 0);
    let mut popup = solid_test_surface(703, 0, 0, 1, 1, 0xffff_6432);
    popup.placement = SurfacePlacement::subsurface(701, 2, 0);
    let mut popup_subsurface = solid_test_surface(704, 0, 0, 1, 1, 0xffff_6432);
    popup_subsurface.placement = SurfacePlacement::subsurface(703, 1, 0);
    let surfaces = vec![root, subsurface, popup, popup_subsurface];
    let opacity = PresentationGroupOpacity::with_scene_node(
        SceneNodeId::from_raw(1).expect("presentation scene node"),
        701,
        PresentationOpacity::new(0.5).expect("half opacity"),
        None,
    );
    let mut renderer = DesktopSceneRenderer::default();
    renderer.set_popup_surface_ids(&[703]);
    renderer
        .set_presentation_projection(&[opacity], [(701, 701), (702, 701), (703, 701), (704, 701)]);
    let mut frame = vec![0; 4];
    renderer.compose_request(DesktopComposeRequest {
        frame: &mut frame,
        frame_width: 4,
        frame_height: 1,
        output_scale: 1.0,
        surfaces: &surfaces,
        external_overlay_surface_ids: Vec::new(),
        special_workspace_dim: SpecialWorkspaceDim::default(),
        content_generation: 1,
        visual_state: DesktopVisualState::wallpaper_only(),
        client_cursor: None,
    });

    let expected = blend_premultiplied_argb_over_opaque(
        scale_premultiplied_argb(0xffff_6432, 0.5),
        OUTPUT_BACKGROUND,
    );
    assert_eq!(frame[0], expected, "root uses owner opacity");
    assert_eq!(frame[1], expected, "ordinary subsurface uses owner opacity");
    assert_eq!(frame[2], expected, "popup uses owner opacity exactly once");
    assert_eq!(
        frame[3], expected,
        "popup subsurface uses owner opacity exactly once"
    );
}

#[test]
fn presentation_clip_masks_client_popup_and_server_decoration_by_owner() {
    let mut root = solid_test_surface(711, 0, 0, 4, 1, 0xffff_0000);
    root.visual_clip = Some(SurfaceVisualAperture::logical_only(SurfaceTargetRect::new(
        0, 0, 2, 1,
    )));
    let mut popup = solid_test_surface(712, 0, 0, 4, 1, 0xff00_00ff);
    popup.visual_clip = Some(SurfaceVisualAperture::logical_only(SurfaceTargetRect::new(
        0, 0, 2, 1,
    )));
    popup.placement = SurfacePlacement::subsurface(711, 0, 0);
    let surfaces = vec![root, popup];
    let decorations = vec![solid_test_decoration(
        WindowId::from_raw(1).expect("window id"),
        711,
        2,
        1,
        [0x00, 0xff, 0x00, 0xff],
    )];
    let clip = PresentationClipRect::new(1.0, 0.0, 2.0, 1.0).expect("presentation clip");
    let group_clip = PresentationGroupClip::with_scene_node(
        SceneNodeId::from_raw(7).expect("presentation scene node"),
        711,
        crate::presentation_animation::PresentationClip::Rect(clip),
        Some(clip),
        None,
    );
    let mut renderer = DesktopSceneRenderer::default();
    renderer.set_popup_surface_ids(&[712]);
    renderer.set_decoration_instances(&decorations);
    renderer.set_presentation_projection_with_clips(&[], &[group_clip], [(711, 711), (712, 711)]);
    let mut frame = vec![0; 4];
    renderer.compose_request(DesktopComposeRequest {
        frame: &mut frame,
        frame_width: 4,
        frame_height: 1,
        output_scale: 1.0,
        surfaces: &surfaces,
        external_overlay_surface_ids: Vec::new(),
        special_workspace_dim: SpecialWorkspaceDim::default(),
        content_generation: 1,
        visual_state: DesktopVisualState::wallpaper_only(),
        client_cursor: None,
    });

    assert_eq!(frame[0], OUTPUT_BACKGROUND);
    assert_ne!(frame[1], OUTPUT_BACKGROUND);
    assert_eq!(frame[2], OUTPUT_BACKGROUND);
    assert_eq!(frame[3], OUTPUT_BACKGROUND);
}

#[test]
fn zero_area_presentation_clip_emits_no_client_or_decoration_pixels() {
    let surface = solid_test_surface(713, 0, 0, 4, 1, 0xffff_0000);
    let decorations = vec![solid_test_decoration(
        WindowId::from_raw(2).expect("window id"),
        713,
        4,
        1,
        [0x00, 0xff, 0x00, 0xff],
    )];
    let clip = PresentationClipRect::new(2.0, 0.0, 0.0, 1.0).expect("zero clip");
    let group_clip = PresentationGroupClip::with_scene_node(
        SceneNodeId::from_raw(8).expect("presentation scene node"),
        713,
        crate::presentation_animation::PresentationClip::Rect(clip),
        Some(clip),
        None,
    );
    let mut renderer = DesktopSceneRenderer::default();
    renderer.set_decoration_instances(&decorations);
    renderer.set_presentation_projection_with_clips(&[], &[group_clip], [(713, 713)]);
    let mut frame = vec![0; 4];
    renderer.compose_request(DesktopComposeRequest {
        frame: &mut frame,
        frame_width: 4,
        frame_height: 1,
        output_scale: 1.0,
        surfaces: &[surface],
        external_overlay_surface_ids: Vec::new(),
        special_workspace_dim: SpecialWorkspaceDim::default(),
        content_generation: 1,
        visual_state: DesktopVisualState::wallpaper_only(),
        client_cursor: None,
    });
    assert_eq!(frame, vec![OUTPUT_BACKGROUND; 4]);
}

#[test]
fn server_side_decoration_matches_client_presentation_opacity() {
    let surface = solid_test_surface(705, 0, 0, 1, 1, 0xffff_6432);
    let mut decoration = solid_test_decoration(
        WindowId::from_raw(7).expect("window id"),
        705,
        1,
        1,
        [0xff, 0x64, 0x32, 0xff],
    );
    decoration.origin_x = 1;
    let opacity = PresentationGroupOpacity::with_scene_node(
        SceneNodeId::from_raw(1).expect("presentation scene node"),
        705,
        PresentationOpacity::new(0.5).expect("half opacity"),
        None,
    );
    let mut renderer = DesktopSceneRenderer::default();
    renderer.set_decoration_instances(&[decoration]);
    renderer.set_presentation_projection(&[opacity], [(705, 705)]);
    let mut frame = vec![0; 2];
    renderer.compose_request(DesktopComposeRequest {
        frame: &mut frame,
        frame_width: 2,
        frame_height: 1,
        output_scale: 1.0,
        surfaces: &[surface],
        external_overlay_surface_ids: Vec::new(),
        special_workspace_dim: SpecialWorkspaceDim::default(),
        content_generation: 1,
        visual_state: DesktopVisualState::wallpaper_only(),
        client_cursor: None,
    });

    let expected_client = blend_premultiplied_argb_over_opaque(
        scale_premultiplied_argb(0xffff_6432, 0.5),
        OUTPUT_BACKGROUND,
    );
    let expected_ssd = rgba_to_pixel(scale_premultiplied_rgba([0xff, 0x64, 0x32, 0xff], 0.5));
    assert_eq!(frame[0], expected_client, "client uses owner opacity");
    assert_eq!(frame[1], expected_ssd, "SSD uses owner opacity");
    assert_eq!(
        frame[1] >> 24,
        scale_premultiplied_argb(0xffff_6432, 0.5) >> 24,
        "client and SSD contributions carry the same opacity"
    );
}

#[test]
fn special_workspace_dim_is_inactive_by_default_and_quantizes_to_alpha_byte() {
    assert!(!SpecialWorkspaceDim::default().is_active());
    assert_eq!(
        SpecialWorkspaceDim::new(0.0, Some(3)),
        SpecialWorkspaceDim::default()
    );
    assert_eq!(
        SpecialWorkspaceDim::new(0.2, None).premultiplied_rgba(),
        [0, 0, 0, 51]
    );
    assert_eq!(SpecialWorkspaceDim::default().fold_signature(7), 7);
    assert_ne!(SpecialWorkspaceDim::new(0.2, None).fold_signature(7), 7);
}

#[test]
fn special_workspace_dim_darkens_surfaces_at_or_above_its_anchor_on_cpu() {
    let surfaces = vec![
        solid_test_surface(721, 0, 0, 1, 1, 0xffff_0000),
        solid_test_surface(722, 1, 0, 1, 1, 0xff00_00ff),
    ];
    let mut renderer = DesktopSceneRenderer::default();
    let mut frame = vec![0; 2];
    let compose = |renderer: &mut DesktopSceneRenderer,
                   frame: &mut [u32],
                   dim: SpecialWorkspaceDim,
                   content_generation: u64| {
        renderer.compose_request(DesktopComposeRequest {
            frame,
            frame_width: 2,
            frame_height: 1,
            output_scale: 1.0,
            surfaces: &surfaces,
            external_overlay_surface_ids: Vec::new(),
            special_workspace_dim: dim,
            content_generation,
            visual_state: DesktopVisualState::wallpaper_only(),
            client_cursor: None,
        });
    };

    compose(
        &mut renderer,
        &mut frame,
        SpecialWorkspaceDim::new(0.2, Some(722)),
        1,
    );
    // The dim is drawn before the anchor group, so it darkens the content
    // below the special workspace and leaves the anchor and above intact.
    assert_eq!(
        frame[0], 0xffcc_0000,
        "surface below the anchor is darkened"
    );
    assert_eq!(frame[1], 0xff00_00ff, "anchor surface stays undimmed");

    compose(&mut renderer, &mut frame, SpecialWorkspaceDim::default(), 2);
    assert_eq!(frame[0], 0xffff_0000, "dim off restores the lower pixel");

    let mut unanchored = DesktopSceneRenderer::default();
    let mut frame = vec![0; 2];
    compose(
        &mut unanchored,
        &mut frame,
        SpecialWorkspaceDim::new(0.2, None),
        1,
    );
    assert_eq!(frame[0], 0xffcc_0000, "unanchored dim follows every group");
    assert_eq!(
        frame[1], 0xff00_00cc,
        "unanchored dim darkens the top group too"
    );
}

#[test]
fn desktop_scene_renderer_uses_neutral_background_on_full_rebuild() {
    let mut renderer = DesktopSceneRenderer::default();
    let mut frame = vec![0; 16 * 12];

    renderer.compose(
        &mut frame,
        16,
        12,
        &[],
        DesktopVisualState::wallpaper_only(),
    );
    assert!(frame.iter().all(|pixel| *pixel == OUTPUT_BACKGROUND));

    let mut resized = vec![0; 20 * 12];
    renderer.compose(
        &mut resized,
        20,
        12,
        &[],
        DesktopVisualState::wallpaper_only(),
    );
    assert!(resized.iter().all(|pixel| *pixel == OUTPUT_BACKGROUND));
}
