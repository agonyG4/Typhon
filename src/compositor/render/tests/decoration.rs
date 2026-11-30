use super::*;

#[test]
fn workspace_translation_composes_after_decoration_presentation_geometry() {
    let decoration = test_decoration_instance(100, 100);
    let ordinary_transform = PresentationGroupTransform::new(
        1,
        crate::presentation_animation::TransitionId::new(
            std::num::NonZeroU64::new(3).expect("non-zero transition id"),
        ),
        PresentationRect::new(100.0, 100.0, 20.0, 20.0).expect("canonical group"),
        PresentationRect::new(200.0, 200.0, 40.0, 40.0).expect("presented group"),
        false,
    );
    let ordinarily_presented = decoration
        .with_presentation_transform(ordinary_transform)
        .expect("ordinary decoration presentation");
    let before_bounds = ordinarily_presented.scene_snapshot().bounds();

    let translated = ordinarily_presented.translated_by_logical_offset(-480.0, 0.0);

    assert_eq!(translated.origin().0, ordinarily_presented.origin().0 - 480);
    assert_eq!(
        translated.scene_snapshot().bounds(),
        (
            before_bounds.0 - 480,
            before_bounds.1,
            before_bounds.2,
            before_bounds.3,
        )
    );
}

#[test]
fn overview_decoration_projection_scales_titlebar_with_thumbnail() {
    let instance = test_decoration_instance(100, 100);
    let transform = PresentationGroupTransform::new(
        1,
        crate::presentation_animation::TransitionId::new(std::num::NonZeroU64::new(3).unwrap()),
        PresentationRect::new(100.0, 126.0, 20.0, 20.0).unwrap(),
        PresentationRect::new(200.0, 226.0, 10.0, 10.0).unwrap(),
        false,
    );
    let projected = instance
        .with_overview_presentation_transform(transform)
        .unwrap();
    let DecorationRenderPrimitive::SolidRect { rect, .. } = projected.primitives()[0] else {
        panic!("expected titlebar");
    };
    assert_eq!(
        rect.height, 13,
        "the 26px titlebar must shrink with the half-size client"
    );
    assert_eq!(projected.origin(), (200, 213));
    for (before, after) in instance
        .primitives()
        .iter()
        .zip(projected.primitives())
        .skip(1)
    {
        let (
            DecorationRenderPrimitive::SolidRect { rect: before, .. },
            DecorationRenderPrimitive::SolidRect { rect: after, .. },
        ) = (before, after)
        else {
            panic!("expected buttons");
        };
        assert!(after.width <= before.width.div_ceil(2) + 1);
        assert!(after.height <= before.height.div_ceil(2) + 1);
    }
}

#[test]
fn decoration_projection_follows_the_group_box_at_real_thickness() {
    let instance = test_decoration_instance(100, 100);
    let transform = PresentationGroupTransform::new(
        1,
        crate::presentation_animation::TransitionId::new(
            std::num::NonZeroU64::new(3).expect("non-zero transition id"),
        ),
        PresentationRect::new(100.0, 126.0, 20.0, 20.0).expect("canonical client box"),
        PresentationRect::new(200.0, 226.0, 40.0, 40.0).expect("presented client box"),
        false,
    );
    let projected = instance
        .with_presentation_transform(transform)
        .expect("decoration projection");
    assert_eq!(projected.origin(), (200, 200));
    // The window box doubles from 20x20 to 40x40. Borders and the
    // titlebar keep their thickness, so the outer box grows by 20.
    assert_eq!(
        projected.plan.layout.outer.width,
        instance.plan.layout.outer.width + 20
    );
    assert_eq!(
        projected.plan.layout.outer.height,
        instance.plan.layout.outer.height + 20
    );
    assert_eq!(projected.plan.layout.outer.x, instance.plan.layout.outer.x);
    assert_eq!(projected.plan.layout.outer.y, instance.plan.layout.outer.y);
}

#[test]
fn decorated_window_visual_group_keeps_client_subsurface_titlebar_and_buttons_attached() {
    let instance = test_decoration_instance(100, 100);
    let transform = PresentationGroupTransform::new(
        1,
        crate::presentation_animation::TransitionId::new(
            std::num::NonZeroU64::new(4).expect("non-zero transition id"),
        ),
        PresentationRect::new(100.0, 126.0, 20.0, 20.0).expect("canonical client box"),
        PresentationRect::new(160.0, 156.0, 30.0, 30.0).expect("presented client box"),
        false,
    );
    let projected = instance
        .with_presentation_transform(transform)
        .expect("decoration projection");

    let client = PresentationRect::new(100.0, 126.0, 20.0, 20.0).expect("client rect");
    let subsurface = PresentationRect::new(104.0, 130.0, 6.0, 6.0).expect("subsurface rect");
    assert_eq!(
        transform.map_rect(client),
        Some(PresentationRect::new(160.0, 156.0, 30.0, 30.0).expect("mapped client"))
    );
    assert_eq!(
        transform.map_rect(subsurface),
        Some(PresentationRect::new(166.0, 162.0, 9.0, 9.0).expect("mapped subsurface"))
    );

    let canonical_outer = PresentationRect::new(
        100.0 + f64::from(instance.plan.layout.outer.x),
        100.0 + f64::from(instance.plan.layout.outer.y),
        f64::from(instance.plan.layout.outer.width),
        f64::from(instance.plan.layout.outer.height),
    )
    .expect("canonical decoration bounds");
    let presented_outer = PresentationRect::new(
        f64::from(projected.origin_x + projected.plan.layout.outer.x),
        f64::from(projected.origin_y + projected.plan.layout.outer.y),
        f64::from(projected.plan.layout.outer.width),
        f64::from(projected.plan.layout.outer.height),
    )
    .expect("presented decoration bounds");
    // The decoration wraps the presented window box with the same
    // border and titlebar thickness it has around the canonical box.
    assert_eq!(presented_outer.x() - 160.0, canonical_outer.x() - 100.0);
    assert_eq!(presented_outer.y() - 156.0, canonical_outer.y() - 126.0);
    assert_eq!(
        presented_outer.width() - 30.0,
        canonical_outer.width() - 20.0
    );
    assert_eq!(
        presented_outer.height() - 30.0,
        canonical_outer.height() - 20.0
    );
    let titlebar_rect = |instance: &DecorationRenderInstance| match instance.plan.primitives[0] {
        DecorationRenderPrimitive::SolidRect { rect, .. } => rect,
        _ => panic!("the first test primitive is the titlebar"),
    };
    let titlebar = titlebar_rect(&instance);
    let projected_titlebar = titlebar_rect(&projected);
    assert_eq!(projected_titlebar.height, titlebar.height);
    assert_eq!(
        projected.origin_y + projected_titlebar.y + projected_titlebar.height as i32 - 156,
        instance.origin_y + titlebar.y + titlebar.height as i32 - 126,
        "the titlebar stays attached to the client box"
    );
    assert_eq!(
        projected.plan.primitives.len(),
        instance.plan.primitives.len(),
        "titlebar and every button must remain in the same transformed plan"
    );
}

#[test]
fn decoration_move_reuses_cpu_frame_with_bounded_old_and_new_copy_damage() {
    let mut renderer = DesktopSceneRenderer::default();
    let mut frame = vec![0; 96 * 96];
    let root = absolute_test_surface(1, 80, 80);
    let old = test_decoration_instance(20, 20);
    renderer.set_decoration_instances(std::slice::from_ref(&old));
    renderer.compose_reusing_frame(DesktopComposeRequest {
        frame: &mut frame,
        frame_width: 96,
        frame_height: 96,
        output_scale: 1.0,
        surfaces: std::slice::from_ref(&root),
        external_overlay_surface_ids: Vec::new(),
        special_workspace_dim: SpecialWorkspaceDim::default(),
        content_generation: 1,
        visual_state: DesktopVisualState::wallpaper_only(),
        client_cursor: None,
    });
    let titlebar_pixel = 0xff33_3333;
    assert_eq!(frame[21 * 96 + 21], titlebar_pixel);

    let new = test_decoration_instance(50, 20);
    renderer.set_decoration_instances(std::slice::from_ref(&new));
    renderer.compose_reusing_frame(DesktopComposeRequest {
        frame: &mut frame,
        frame_width: 96,
        frame_height: 96,
        output_scale: 1.0,
        surfaces: std::slice::from_ref(&root),
        external_overlay_surface_ids: Vec::new(),
        special_workspace_dim: SpecialWorkspaceDim::default(),
        content_generation: 1,
        visual_state: DesktopVisualState::wallpaper_only(),
        client_cursor: None,
    });

    assert_eq!(
        renderer.last_rebuild_kind(),
        DesktopSceneRebuildKind::Partial,
        "decoration movement is part of the complete scene damage"
    );
    assert_eq!(
        renderer.last_frame_copy_kind(),
        DesktopFrameCopyKind::Partial
    );
    assert_ne!(frame[21 * 96 + 21], titlebar_pixel);
    assert_eq!(frame[21 * 96 + 51], titlebar_pixel);
}

#[test]
fn buffer_age_zero_normalizes_to_reset() {
    assert_eq!(BufferAge::Age(0).normalized(), BufferAge::Reset);
    assert_eq!(
        BufferAge::Age(99).normalized(),
        BufferAge::Age(MAX_BUFFER_AGE)
    );
}
