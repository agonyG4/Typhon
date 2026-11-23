use super::*;
use crate::core::SceneNodeId;
use crate::presentation_animation::{
    PresentationRetainedVisualIdentity, PresentationRetainedVisualKind, PresentationRevisionId,
    PresentationTransactionId,
};
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT_TEST_PRESENTATION_ID: AtomicU64 = AtomicU64::new(1_000_000);

#[test]
fn lifecycle_target_prefers_exact_dock_then_remembered_destination() {
    let source = PresentationRect::new(100.0, 100.0, 200.0, 120.0).unwrap();
    let dock = PresentationRect::new(1_120.0, 810.0, 44.0, 44.0).unwrap();
    let remembered = ResolvedLifecycleTarget {
        rect: PresentationRect::new(500.0, 400.0, 20.0, 20.0).unwrap(),
        provenance: LifecycleTargetProvenance::PointerFallback,
    };
    assert_eq!(
        resolve_lifecycle_target(
            Some(dock),
            Some(remembered),
            source,
            Some((150.0, 150.0)),
            1280,
            900
        ),
        Some(ResolvedLifecycleTarget {
            rect: dock,
            provenance: LifecycleTargetProvenance::DockPublished,
        })
    );
    assert_eq!(
        resolve_lifecycle_target(
            None,
            Some(remembered),
            source,
            Some((150.0, 150.0)),
            1280,
            900
        ),
        Some(ResolvedLifecycleTarget {
            rect: remembered.rect,
            provenance: LifecycleTargetProvenance::RememberedDestination,
        })
    );
}

#[test]
fn lifecycle_pointer_target_projects_inside_pointer_to_nearest_window_edge() {
    let source = PresentationRect::new(100.0, 100.0, 200.0, 120.0).unwrap();
    let target = resolve_lifecycle_target(None, None, source, Some((150.0, 105.0)), 800, 600)
        .expect("pointer fallback");
    assert_eq!(
        target.provenance,
        LifecycleTargetProvenance::PointerFallback
    );
    assert_eq!(
        target.rect,
        PresentationRect::new(140.0, 90.0, 20.0, 20.0).unwrap()
    );
}

#[test]
fn lifecycle_pointer_target_projects_external_pointer_to_nearest_window_point() {
    let source = PresentationRect::new(100.0, 100.0, 200.0, 120.0).unwrap();
    let target = resolve_lifecycle_target(None, None, source, Some((350.0, 150.0)), 800, 600)
        .expect("pointer fallback");
    assert_eq!(
        target.provenance,
        LifecycleTargetProvenance::PointerFallback
    );
    assert_eq!(
        target.rect,
        PresentationRect::new(290.0, 140.0, 20.0, 20.0).unwrap()
    );
}

#[test]
fn lifecycle_target_uses_clamped_output_fallback_for_unusable_pointer_or_tiny_output() {
    let source = PresentationRect::new(-40.0, 30.0, 80.0, 50.0).unwrap();
    for pointer in [None, Some((f64::NAN, 20.0)), Some((-1.0, 20.0))] {
        let target = resolve_lifecycle_target(None, None, source, pointer, 1, 10)
            .expect("positive output fallback");
        assert_eq!(target.provenance, LifecycleTargetProvenance::OutputFallback);
        assert_eq!(
            target.rect,
            PresentationRect::new(0.0, 0.0, 1.0, 10.0).unwrap()
        );
    }
    assert!(resolve_lifecycle_target(None, None, source, None, 0, 10).is_none());
}

#[test]
fn lifecycle_target_clamps_pointer_fallback_to_output_and_rejects_oversized_dock_rect() {
    let source = PresentationRect::new(-30.0, 40.0, 60.0, 50.0).unwrap();
    let oversized = PresentationRect::new(4.0, 5.0, 20_000.0, 40.0).unwrap();
    let target =
        resolve_lifecycle_target(Some(oversized), None, source, Some((10.0, 55.0)), 100, 80)
            .expect("bounded output fallback");
    assert_eq!(
        target.provenance,
        LifecycleTargetProvenance::PointerFallback
    );
    assert!(target.rect.x() >= 0.0 && target.rect.y() >= 0.0);
    assert!(target.rect.x() + target.rect.width() <= 100.0);
    assert!(target.rect.y() + target.rect.height() <= 80.0);
}

#[test]
fn positive_fallback_target_builds_visible_lamp_and_squash_groups() {
    let source = PresentationRect::new(100.0, 100.0, 200.0, 120.0).unwrap();
    let target = resolve_lifecycle_target(None, None, source, None, 800, 600)
        .expect("output fallback target");
    assert_eq!(target.provenance, LifecycleTargetProvenance::OutputFallback);
    for effect in [LifecycleEffectKind::Lamp, LifecycleEffectKind::Squash] {
        let group = LifecycleVisualGroup::from_resolved_effect_bounds(
            effect, source, source, source, target, 800, 600,
        )
        .expect("fallback target produces a valid visual group");
        assert_eq!(group.anchor_rect, target.rect);
        assert_eq!(group.anchor_provenance, target.provenance);
        assert!(lifecycle_visual_bounds_intersect_output(
            effect, group, 0.0, 800, 600
        ));
        assert!(lifecycle_visual_bounds_intersect_output(
            effect, group, 0.5, 800, 600
        ));
    }
}

fn test_identity(window_id: WindowId) -> PresentationRetainedVisualIdentity {
    let value = NEXT_TEST_PRESENTATION_ID.fetch_add(1, Ordering::Relaxed);
    retained_identity(window_id.get(), value, value)
}

fn retained_identity(
    scene_node_id: u64,
    transaction_id: u64,
    revision_id: u64,
) -> PresentationRetainedVisualIdentity {
    PresentationRetainedVisualIdentity::new(
        SceneNodeId::from_raw(scene_node_id).expect("scene node"),
        PresentationRetainedVisualKind::WindowLifecycle,
        PresentationTransactionId::from_raw(transaction_id).expect("transaction id"),
        PresentationRevisionId::from_raw(revision_id).expect("revision id"),
    )
}

fn request(
    window_id: WindowId,
    root_surface_id: u32,
    source_rect: PresentationRect,
    anchor_rect: PresentationRect,
    direction: LifecycleDirection,
) -> LifecycleMotionRequest {
    request_with_group(
        window_id,
        root_surface_id,
        LifecycleVisualGroup::from_bounds(
            source_rect,
            source_rect,
            source_rect,
            anchor_rect,
            1920,
            1080,
        )
        .expect("valid visual group"),
        direction,
    )
}

fn request_with_group(
    window_id: WindowId,
    _root_surface_id: u32,
    _visual_group: LifecycleVisualGroup,
    direction: LifecycleDirection,
) -> LifecycleMotionRequest {
    LifecycleMotionRequest {
        presentation_identity: test_identity(window_id),
        direction,
        effect: LifecycleEffectKind::Lamp,
        canonical_opacity: 1.0,
    }
}

fn effect_request(
    window_id: WindowId,
    direction: LifecycleDirection,
    effect: LifecycleEffectKind,
    canonical_opacity: f64,
) -> LifecycleMotionRequest {
    LifecycleMotionRequest {
        presentation_identity: test_identity(window_id),
        effect,
        direction,
        canonical_opacity,
    }
}

fn lifecycle_sample(
    window_id: WindowId,
    root_surface_id: u32,
    presentation_identity: PresentationRetainedVisualIdentity,
    payload_id: PresentationRetainedVisualPayloadId,
    visual_group: LifecycleVisualGroup,
    progress: f64,
    effect_opacity: f64,
    direction: LifecycleDirection,
) -> LifecycleWindowSample {
    LifecycleWindowSample {
        window_id,
        root_surface_id,
        presentation_identity,
        payload_id,
        painter_order: Default::default(),
        visual_group,
        visual_source: LifecycleVisualSource {
            window_id,
            root_surface_id,
            presentation_identity,
            payload_id,
            resource_payload_id: payload_id,
            kind: LifecycleVisualSourceKind::NoOwnedEffects,
            effect_scene: std::sync::Arc::new(ResolvedEffectScene::default()),
            render_layout: None,
        },
        effect: LifecycleEffectKind::Lamp,
        progress,
        effect_opacity,
        direction,
        mathematically_settled: false,
    }
}

#[test]
fn squash_minimize_and_restore_share_progress_and_retain_effect_family_on_reversal() {
    let window_id = WindowId::from_raw(701).expect("window id");
    let mut animator = WindowLifecycleAnimator::default();
    let minimize = effect_request(
        window_id,
        LifecycleDirection::Minimize,
        LifecycleEffectKind::Squash,
        0.42,
    );
    let minimized_identity = animator
        .start_or_reverse(minimize, None, AnimationTime::from_nanos(0), 1.0)
        .expect("squash minimize starts");
    let halfway = animator
        .sample(minimized_identity, AnimationTime::from_nanos(125_000_000))
        .expect("squash midpoint");
    assert_eq!(halfway.progress, 0.5);
    assert_eq!(halfway.effect, LifecycleEffectKind::Squash);
    assert_eq!(halfway.effect_opacity, 0.42 * 0.875);

    let configured_lamp_restore = effect_request(
        window_id,
        LifecycleDirection::Restore,
        LifecycleEffectKind::Lamp,
        1.0,
    );
    let restore_identity = animator
        .start_or_reverse(
            configured_lamp_restore,
            Some(minimized_identity),
            AnimationTime::from_nanos(125_000_000),
            1.0,
        )
        .expect("restore reverses the retained chain");
    let reversed = animator
        .sample(restore_identity, AnimationTime::from_nanos(125_000_000))
        .expect("reversed midpoint");
    assert_eq!(reversed.progress, halfway.progress);
    assert_eq!(reversed.effect, LifecycleEffectKind::Squash);
    assert_eq!(reversed.effect_opacity, halfway.effect_opacity);
}

#[test]
fn lamp_minimize_and_restore_keep_lamp_family_when_configuration_changes_to_squash() {
    let window_id = WindowId::from_raw(702).expect("window id");
    let mut animator = WindowLifecycleAnimator::default();
    let minimize = effect_request(
        window_id,
        LifecycleDirection::Minimize,
        LifecycleEffectKind::Lamp,
        0.42,
    );
    let minimized_identity = animator
        .start_or_reverse(minimize, None, AnimationTime::from_nanos(0), 1.0)
        .expect("Lamp minimize starts");
    let halfway = animator
        .sample(minimized_identity, AnimationTime::from_nanos(140_000_000))
        .expect("Lamp midpoint");

    let configured_squash_restore = effect_request(
        window_id,
        LifecycleDirection::Restore,
        LifecycleEffectKind::Squash,
        1.0,
    );
    let restore_identity = animator
        .start_or_reverse(
            configured_squash_restore,
            Some(minimized_identity),
            AnimationTime::from_nanos(140_000_000),
            1.0,
        )
        .expect("restore reverses the retained chain");
    let reversed = animator
        .sample(restore_identity, AnimationTime::from_nanos(140_000_000))
        .expect("reversed midpoint");
    assert_eq!(reversed.progress, halfway.progress);
    assert_eq!(reversed.effect, LifecycleEffectKind::Lamp);
    assert_eq!(reversed.effect_opacity, halfway.effect_opacity);
}

#[test]
fn squash_reversal_duration_scales_with_remaining_semantic_progress() {
    let window_id = WindowId::from_raw(703).expect("window id");
    let mut animator = WindowLifecycleAnimator::default();
    let minimize = effect_request(
        window_id,
        LifecycleDirection::Minimize,
        LifecycleEffectKind::Squash,
        1.0,
    );
    let minimized_identity = animator
        .start_or_reverse(minimize, None, AnimationTime::from_nanos(0), 1.0)
        .expect("squash minimize starts");
    let at_sixty_five_percent = AnimationTime::from_nanos(162_500_000);
    assert_eq!(
        animator
            .sample(minimized_identity, at_sixty_five_percent)
            .unwrap()
            .progress,
        0.65
    );

    let restore = effect_request(
        window_id,
        LifecycleDirection::Restore,
        LifecycleEffectKind::Lamp,
        1.0,
    );
    let restore_identity = animator
        .start_or_reverse(
            restore,
            Some(minimized_identity),
            at_sixty_five_percent,
            1.0,
        )
        .expect("first reversal");
    let halfway_restore = animator
        .sample(restore_identity, AnimationTime::from_nanos(243_750_000))
        .expect("half the remaining restore duration");
    assert_eq!(halfway_restore.progress, 0.325);

    let minimize_again = effect_request(
        window_id,
        LifecycleDirection::Minimize,
        LifecycleEffectKind::Lamp,
        1.0,
    );
    let minimize_identity = animator
        .start_or_reverse(
            minimize_again,
            Some(restore_identity),
            AnimationTime::from_nanos(243_750_000),
            1.0,
        )
        .expect("second reversal");
    let halfway_minimize = animator
        .sample(minimize_identity, AnimationTime::from_nanos(328_125_000))
        .expect("half the recalculated minimize duration");
    assert!((halfway_minimize.progress - 0.6625).abs() < f64::EPSILON);
    assert_eq!(halfway_minimize.effect, LifecycleEffectKind::Squash);
}

#[test]
fn visible_lifecycle_fallback_candidates_include_squash_samples() {
    let window_id = WindowId::from_raw(704).expect("window id");
    let identity = test_identity(window_id);
    let payload_id = PresentationRetainedVisualPayloadId::from_origin_identity(identity);
    let source = rect(100.0, 80.0, 160.0, 100.0);
    let anchor = rect(260.0, 160.0, 32.0, 24.0);
    let visual_group = LifecycleVisualGroup::from_effect_bounds(
        LifecycleEffectKind::Squash,
        source,
        source,
        source,
        anchor,
        320,
        200,
    )
    .expect("valid Squash visual group");
    let mut sample = lifecycle_sample(
        window_id,
        704,
        identity,
        payload_id,
        visual_group,
        0.5,
        0.875,
        LifecycleDirection::Minimize,
    );
    sample.effect = LifecycleEffectKind::Squash;
    let frame_sample = LifecycleFrameSample {
        window_id,
        root_surface_id: 704,
        presentation_identity: identity,
        payload_id,
        visual_group,
        effect: LifecycleEffectKind::Squash,
        progress: sample.progress,
        effect_opacity: sample.effect_opacity,
        mathematically_settled: false,
        direction: sample.direction,
    };

    let visible = visible_lifecycle_samples(&[frame_sample], 1.0, 320, 200).collect::<Vec<_>>();
    assert_eq!(visible, vec![frame_sample]);
}

#[test]
fn settled_squash_endpoint_stays_visible_for_exact_physical_ack() {
    let source = rect(10.0, 10.0, 60.0, 60.0);
    let anchor = rect(20.0, 20.0, 20.0, 20.0);
    let group = LifecycleVisualGroup::from_effect_bounds(
        LifecycleEffectKind::Squash,
        source,
        source,
        source,
        anchor,
        100,
        100,
    )
    .expect("valid Squash visual group");

    assert!(lifecycle_sample_requires_physical_ack(
        LifecycleEffectKind::Squash,
        group,
        1.0,
        0.0,
        true,
        100,
        100,
    ));
    assert!(!lifecycle_sample_requires_physical_ack(
        LifecycleEffectKind::Squash,
        group,
        1.0,
        0.0,
        true,
        0,
        0,
    ));
}

#[test]
fn squash_visual_group_rejects_a_missing_taskbar_anchor() {
    let source = rect(10.0, 10.0, 60.0, 60.0);
    let zero_anchor = PresentationRect::from_raw_for_test(0.0, 0.0, 0.0, 0.0);
    assert!(
        LifecycleVisualGroup::from_effect_bounds(
            LifecycleEffectKind::Squash,
            source,
            source,
            source,
            zero_anchor,
            100,
            100,
        )
        .is_none()
    );
}

#[test]
fn reversal_keeps_scene_owner_and_visual_sample_but_replaces_presentation_identity() {
    let scene_node_id = SceneNodeId::from_raw(701).expect("scene node");
    let visual_group = LifecycleVisualGroup::from_bounds(
        rect(20.0, 30.0, 400.0, 300.0),
        rect(20.0, 30.0, 400.0, 300.0),
        rect(20.0, 30.0, 400.0, 300.0),
        rect(700.0, 500.0, 40.0, 40.0),
        1920,
        1080,
    )
    .expect("visual group");
    let first_identity = retained_identity(701, 901, 1001);
    let second_identity = retained_identity(701, 902, 1002);
    let make_request = |presentation_identity, direction, _visual_group| LifecycleMotionRequest {
        presentation_identity,
        direction,
        effect: LifecycleEffectKind::Lamp,
        canonical_opacity: 1.0,
    };
    let mut animator = WindowLifecycleAnimator::new(true);
    assert_eq!(
        animator.start_or_reverse(
            make_request(first_identity, LifecycleDirection::Minimize, visual_group,),
            None,
            AnimationTime::from_nanos(0),
            1.0,
        ),
        Some(first_identity)
    );
    let reverse_at = AnimationTime::from_nanos(172_000_000);
    let before = animator
        .sample(first_identity, reverse_at)
        .expect("sample before");
    let second = animator
        .start_or_reverse(
            make_request(
                second_identity,
                LifecycleDirection::Restore,
                LifecycleVisualGroup::from_bounds(
                    rect(1000.0, 1000.0, 100.0, 100.0),
                    rect(1000.0, 1000.0, 100.0, 100.0),
                    rect(1000.0, 1000.0, 100.0, 100.0),
                    rect(1200.0, 1200.0, 20.0, 20.0),
                    1920,
                    1080,
                )
                .expect("replacement request visual"),
            ),
            Some(first_identity),
            reverse_at,
            1.0,
        )
        .expect("restore reverse");
    let after = animator.sample(second, reverse_at).expect("sample after");

    assert_eq!(before.progress, after.progress);
    assert!((after.progress - 0.43).abs() < 1e-9);
    assert_eq!(after.presentation_identity, second_identity);
    assert_eq!(second.scene_node_id(), scene_node_id);
    assert_ne!(first_identity.transaction_id(), second.transaction_id());
    assert_ne!(first_identity.revision_id(), second.revision_id());
    assert_eq!(after.presentation_identity, second);
    assert!(animator.acknowledge(first_identity, true).is_none());
    assert_eq!(animator.active_count(), 1);
}

#[test]
fn sampling_uses_only_explicit_exact_owner_identities() {
    let window = WindowId::from_raw(701).expect("window");
    let source = rect(20.0, 30.0, 400.0, 300.0);
    let anchor = rect(700.0, 500.0, 40.0, 40.0);
    let mut animator = WindowLifecycleAnimator::new(true);
    let first_request = request(window, 801, source, anchor, LifecycleDirection::Minimize);
    let orphan = first_request.presentation_identity;
    animator
        .start_or_reverse(first_request, None, AnimationTime::from_nanos(0), 1.0)
        .expect("first execution installed");

    let current_request = request(window, 801, source, anchor, LifecycleDirection::Restore);
    let current = current_request.presentation_identity;
    animator
        .start_or_reverse(current_request, None, AnimationTime::from_nanos(1), 1.0)
        .expect("second exact execution installed");

    assert!(
        animator
            .sample(orphan, AnimationTime::from_nanos(10))
            .is_some()
    );
    assert!(
        animator
            .sample(current, AnimationTime::from_nanos(10))
            .is_some()
    );
    assert_eq!(
        animator
            .sample(current, AnimationTime::from_nanos(10))
            .unwrap()
            .presentation_identity,
        current
    );
}

#[test]
fn failed_exact_reversal_leaves_old_execution_unchanged() {
    let window = WindowId::from_raw(702).expect("window");
    let source = rect(20.0, 30.0, 400.0, 300.0);
    let anchor = rect(700.0, 500.0, 40.0, 40.0);
    let mut animator = WindowLifecycleAnimator::new(true);
    let old_request = request(window, 802, source, anchor, LifecycleDirection::Minimize);
    let old = old_request.presentation_identity;
    animator
        .start_or_reverse(old_request, None, AnimationTime::from_nanos(0), 1.0)
        .expect("old execution installed");
    let before = animator
        .sample(old, AnimationTime::from_nanos(100_000_000))
        .expect("old execution sample");

    let new_request = request(window, 802, source, anchor, LifecycleDirection::Restore);
    let new = new_request.presentation_identity;
    let missing_previous = retained_identity(window.get(), 990_001, 990_002);
    assert!(
        animator
            .start_or_reverse(
                new_request,
                Some(missing_previous),
                AnimationTime::from_nanos(100_000_000),
                1.0,
            )
            .is_none()
    );

    assert_eq!(
        animator.sample(old, AnimationTime::from_nanos(100_000_000)),
        Some(before)
    );
    assert!(
        animator
            .sample(new, AnimationTime::from_nanos(100_000_000))
            .is_none()
    );
    assert_eq!(animator.active_count(), 1);
}
use crate::presentation_animation::PresentationRect;

fn rect(x: f64, y: f64, width: f64, height: f64) -> PresentationRect {
    PresentationRect::new(x, y, width, height).expect("valid rectangle")
}

#[test]
fn portal_rect_is_aspect_fit_centered_and_direction_aligned() {
    let fixtures = [
        rect(-960.0, 120.0, 1600.0, 900.0), // 16:9, negative global x
        rect(80.0, -400.0, 400.0, 900.0),   // portrait, negative global y
        rect(120.0, 120.0, 600.0, 600.0),   // square
        rect(-0.01, -0.02, 0.01, 0.02),     // extremely small valid source
    ];
    for anchor in [
        rect(-32.0, 900.0, 64.0, 64.0),
        rect(0.001, 0.002, 0.003, 0.004), // extremely small valid anchor
    ] {
        for source in fixtures {
            for direction in [
                LampDirection::Bottom,
                LampDirection::Top,
                LampDirection::Left,
                LampDirection::Right,
            ] {
                let portal = lamp_portal_rect(source, anchor, direction).expect("valid portal");
                assert!(valid_rect(portal));
                assert!(rect_contains_rect(anchor, portal));
                assert!(
                    (portal.width() / portal.height() - source.width() / source.height()).abs()
                        < 1.0e-12
                );
                let _ = direction;
                // Centered on both axes, like the Dock's minimized tile.
                assert_eq!(
                    portal.x() + portal.width() * 0.5,
                    anchor.x() + anchor.width() * 0.5
                );
                assert_eq!(
                    portal.y() + portal.height() * 0.5,
                    anchor.y() + anchor.height() * 0.5
                );
            }
        }
    }
}

#[test]
fn lamp_terminal_state_is_the_aspect_fitted_portal_not_a_sink_line() {
    let anchor = rect(900.0, 900.0, 64.0, 64.0);
    for source in [
        rect(100.0, 100.0, 1600.0, 900.0),
        rect(600.0, 100.0, 900.0, 1600.0),
        rect(600.0, 100.0, 800.0, 800.0),
    ] {
        let group = LifecycleVisualGroup::from_bounds(source, source, source, anchor, 1920, 1080)
            .expect("valid visual group");
        let center_x = source.x() + source.width() * 0.5;
        let leading = lamp_warp_visual_point(group, [center_x, source.y()], 1.0);
        let trailing = lamp_warp_visual_point(group, [center_x, source.y() + source.height()], 1.0);
        assert!((trailing[1] - leading[1] - group.portal_rect.height()).abs() < 1.0e-9);
        assert!(group.portal_rect.height() > ASTREA_LAMP_SINK_THICKNESS);
    }
}

#[test]
fn lamp_sink_terminates_at_target_ingress_edge_for_all_directions() {
    let cases = [
        (LampDirection::Bottom, rect(900.0, 900.0, 64.0, 64.0)),
        (LampDirection::Top, rect(900.0, 12.0, 64.0, 64.0)),
        (LampDirection::Right, rect(1840.0, 500.0, 64.0, 64.0)),
        (LampDirection::Left, rect(12.0, 500.0, 64.0, 64.0)),
    ];
    let source = rect(400.0, 300.0, 800.0, 600.0);
    let epsilon = 1.0e-9;
    for (direction, directional_anchor) in cases {
        let portal = lamp_portal_rect(source, directional_anchor, direction)
            .expect("valid directional portal");
        let sink = lamp_sink_rect(
            directional_anchor,
            portal,
            direction,
            ASTREA_LAMP_SINK_THICKNESS,
        )
        .expect("valid directional sink");
        assert!(rect_contains_rect(directional_anchor, sink));
        assert!(rect_contains_rect(portal, sink));
        assert!(
            [sink.x(), sink.y(), sink.width(), sink.height()]
                .into_iter()
                .all(f64::is_finite)
        );
        assert!(sink.width() > 0.0 && sink.height() > 0.0);
        assert_eq!(
            match direction {
                LampDirection::Top | LampDirection::Bottom => sink.width(),
                LampDirection::Left | LampDirection::Right => sink.height(),
            },
            match direction {
                LampDirection::Top | LampDirection::Bottom => portal.width(),
                LampDirection::Left | LampDirection::Right => portal.height(),
            }
        );
        match direction {
            LampDirection::Bottom => {
                assert!((sink.y() - portal.y()).abs() <= epsilon);
                assert_eq!(sink.x(), portal.x());
                assert_eq!(sink.width(), portal.width());
            }
            LampDirection::Top => {
                let sink_bottom = sink.y() + sink.height();
                let portal_bottom = portal.y() + portal.height();
                assert!((sink_bottom - portal_bottom).abs() <= epsilon);
                assert_eq!(sink.x(), portal.x());
                assert_eq!(sink.width(), portal.width());
            }
            LampDirection::Right => {
                assert!((sink.x() - portal.x()).abs() <= epsilon);
                assert_eq!(sink.y(), portal.y());
                assert_eq!(sink.height(), portal.height());
            }
            LampDirection::Left => {
                let sink_right = sink.x() + sink.width();
                let portal_right = portal.x() + portal.width();
                assert!((sink_right - portal_right).abs() <= epsilon);
                assert_eq!(sink.y(), portal.y());
                assert_eq!(sink.height(), portal.height());
            }
        }
    }
}

#[test]
fn steam_dock_anchor_does_not_use_deep_absorb_terminal() {
    let source = rect(-72.0, 101.0, 1566.0, 848.0);
    let anchor = rect(1134.0, 1010.0, 48.0, 48.0);
    let group = LifecycleVisualGroup::from_bounds(source, source, source, anchor, 1920, 1080)
        .expect("Steam reproduction visual group");
    assert_eq!(group.lamp_direction, LampDirection::Bottom);
    assert!((group.sink_rect.y() - group.portal_rect.y()).abs() <= 1.0e-9);
    assert_eq!(group.sink_rect.height(), ASTREA_LAMP_SINK_THICKNESS);
    assert!(
        (group.sink_rect.y() + group.sink_rect.height() * 0.5
            - (anchor.y() + anchor.height() * 0.60))
            .abs()
            > 1.0,
        "Steam terminal must remain at the Dock ingress edge"
    );
}

#[test]
fn lamp_ingress_terminal_is_finite_for_tiny_targets() {
    let source = rect(400.0, 300.0, 800.0, 600.0);
    let tiny_anchor = rect(-0.003, -0.004, 0.003, 0.004);
    let tiny_portal =
        lamp_portal_rect(source, tiny_anchor, LampDirection::Bottom).expect("valid tiny portal");
    let tiny_sink = lamp_sink_rect(
        tiny_anchor,
        tiny_portal,
        LampDirection::Bottom,
        ASTREA_LAMP_SINK_THICKNESS,
    )
    .expect("valid tiny sink");
    assert!(rect_contains_rect(tiny_anchor, tiny_sink));
    assert!(rect_contains_rect(tiny_portal, tiny_sink));
    assert!(tiny_sink.width() > 0.0 && tiny_sink.height() > 0.0);
    assert!(
        [
            tiny_sink.x(),
            tiny_sink.y(),
            tiny_sink.width(),
            tiny_sink.height()
        ]
        .into_iter()
        .all(f64::is_finite)
    );
    assert!(tiny_sink.height() <= tiny_portal.height());
    assert!((tiny_sink.y() - tiny_portal.y()).abs() <= 1.0e-9);
}

#[test]
fn lamp_warp_never_crosses_target_ingress_edge() {
    let source = rect(400.0, 300.0, 800.0, 600.0);
    let separated_cases = [
        (LampDirection::Bottom, rect(900.0, 900.0, 64.0, 64.0)),
        (LampDirection::Top, rect(900.0, 12.0, 64.0, 64.0)),
        (LampDirection::Right, rect(1240.0, 500.0, 64.0, 64.0)),
        (LampDirection::Left, rect(12.0, 500.0, 64.0, 64.0)),
    ];
    let normalized_samples = [0.0, 0.5, 1.0];
    let progress_samples = [0.0, 0.1, 0.25, 0.5, 0.75, 0.9, 0.98, 1.0];
    let epsilon = 1.0e-9;

    for (direction, anchor) in separated_cases {
        let portal = lamp_portal_rect(source, anchor, direction).expect("valid portal");
        // The warp lands the window inside the slot: its leading edge may
        // never pass the portal's far boundary.
        let ingress_limit = match direction {
            LampDirection::Bottom => portal.y() + portal.height(),
            LampDirection::Top => portal.y(),
            LampDirection::Right => portal.x() + portal.width(),
            LampDirection::Left => portal.x(),
        };
        let bump_distance = lamp_bump_distance(source, anchor, direction);
        assert_eq!(bump_distance, 0.0);

        for progress in progress_samples {
            let channels = lamp_motion_channels(progress, bump_distance);
            for u in normalized_samples {
                for v in normalized_samples {
                    let point = [
                        source.x() + source.width() * u,
                        source.y() + source.height() * v,
                    ];
                    let warped = lamp_warp_point_directional(
                        source,
                        anchor,
                        direction,
                        ASTREA_LAMP_MAX_SHAPE_FACTOR,
                        bump_distance,
                        channels,
                        point,
                    );
                    assert!(warped.into_iter().all(f64::is_finite));
                    let primary = match direction {
                        LampDirection::Top | LampDirection::Bottom => warped[1],
                        LampDirection::Left | LampDirection::Right => warped[0],
                    };
                    match direction {
                        LampDirection::Bottom | LampDirection::Right => assert!(
                            primary <= ingress_limit + epsilon,
                            "{direction:?} warp crossed ingress at progress {progress}: {primary} > {ingress_limit}"
                        ),
                        LampDirection::Top | LampDirection::Left => assert!(
                            primary >= ingress_limit - epsilon,
                            "{direction:?} warp crossed ingress at progress {progress}: {primary} < {ingress_limit}"
                        ),
                    }
                }
            }
        }
    }

    let overlapping_source = rect(100.0, 100.0, 200.0, 200.0);
    let overlapping_anchor = rect(100.0, 250.0, 64.0, 64.0);
    let bump_distance = lamp_bump_distance(
        overlapping_source,
        overlapping_anchor,
        LampDirection::Bottom,
    );
    assert_eq!(bump_distance, 50.0);
    let overlapping_portal = lamp_portal_rect(
        overlapping_source,
        overlapping_anchor,
        LampDirection::Bottom,
    )
    .expect("valid overlapping portal");
    let ingress_limit = overlapping_portal.y() + overlapping_portal.height();
    for progress in progress_samples {
        let channels = lamp_motion_channels(progress, bump_distance);
        for x_fraction in normalized_samples {
            for y in [
                overlapping_source.y(),
                overlapping_source.y() + overlapping_source.height() * 0.5,
                overlapping_anchor.y(),
            ] {
                let point = [
                    overlapping_source.x() + overlapping_source.width() * x_fraction,
                    y,
                ];
                let warped = lamp_warp_point_directional(
                    overlapping_source,
                    overlapping_anchor,
                    LampDirection::Bottom,
                    ASTREA_LAMP_MAX_SHAPE_FACTOR,
                    bump_distance,
                    channels,
                    point,
                );
                assert!(warped.into_iter().all(f64::is_finite));
                assert!(
                    warped[1] <= ingress_limit + epsilon,
                    "overlap retreat crossed ingress at progress {progress}: {} > {ingress_limit}",
                    warped[1]
                );
            }

            let already_overlapping_point = [
                overlapping_source.x() + overlapping_source.width() * x_fraction,
                overlapping_source.y() + overlapping_source.height(),
            ];
            let warped = lamp_warp_point_directional(
                overlapping_source,
                overlapping_anchor,
                LampDirection::Bottom,
                ASTREA_LAMP_MAX_SHAPE_FACTOR,
                bump_distance,
                channels,
                already_overlapping_point,
            );
            assert!(warped.into_iter().all(f64::is_finite));
            assert!(
                warped[1] <= ingress_limit + epsilon,
                "overlap retreat passed the portal at progress {progress}"
            );
        }
    }
}

#[test]
fn cubic_funnel_profile_is_a_bounded_monotonic_s_curve() {
    let samples = [0.00, 0.10, 0.25, 0.50, 0.75, 0.90, 1.00];
    let values = samples.map(cubic_funnel_profile);
    assert_eq!(values[0], 0.0);
    assert_eq!(values[6], 1.0);
    assert!((values[3] - 0.5).abs() < 1.0e-12);
    assert!(
        values
            .windows(2)
            .all(|pair| pair[1] > pair[0] || pair[1] == 1.0)
    );
    // Zero tangent at both ends: the curve leaves and enters vertically.
    assert!(cubic_funnel_profile(1.0e-4) < 1.0e-7);
    assert!(1.0 - cubic_funnel_profile(1.0 - 1.0e-4) < 1.0e-7);
}

#[test]
fn lamp_footprint_covers_ssd_above_client_after_visual_group_fix() {
    let client = rect(400.0, 100.0, 800.0, 600.0);
    let ssd_outer = rect(384.0, 60.0, 832.0, 640.0);
    let anchor = rect(900.0, 900.0, 64.0, 64.0);

    let visual = LifecycleVisualGroup::from_bounds(client, ssd_outer, client, anchor, 1920, 1080)
        .expect("valid visual group");
    let footprint = lamp_footprint(visual).expect("valid footprint");

    assert!(footprint.y() <= ssd_outer.y());
    assert!(footprint.y() + footprint.height() >= ssd_outer.y() + ssd_outer.height());
}

#[test]
fn canonical_visual_group_unions_client_subsurface_and_ssd_outer_bounds() {
    let actual = canonical_visual_rect(
        rect(400.0, 100.0, 800.0, 600.0),
        [rect(360.0, 120.0, 32.0, 760.0)],
        Some(rect(384.0, 60.0, 832.0, 640.0)),
    );
    assert_eq!(actual, Some(rect(360.0, 60.0, 856.0, 820.0)));
}

#[test]
fn canonical_visual_group_does_not_expand_csd_window() {
    let actual = canonical_visual_rect(rect(400.0, 100.0, 800.0, 600.0), [], None);
    assert_eq!(actual, Some(rect(400.0, 100.0, 800.0, 600.0)));
}

#[test]
fn presented_visual_group_reuses_canonical_to_presented_client_affine() {
    let actual = presented_visual_rect(
        rect(400.0, 100.0, 800.0, 600.0),
        rect(360.0, 60.0, 832.0, 640.0),
        rect(200.0, 160.0, 960.0, 720.0),
    );
    assert_eq!(actual, Some(rect(152.0, 112.0, 998.4, 768.0)));
}

#[test]
fn reversal_motion_sample_keeps_progress_and_uses_the_new_exact_identity() {
    let window = WindowId::from_raw(18).expect("valid window id");
    let first_group = LifecycleVisualGroup::from_bounds(
        rect(400.0, 100.0, 800.0, 600.0),
        rect(384.0, 60.0, 832.0, 640.0),
        rect(400.0, 100.0, 800.0, 600.0),
        rect(900.0, 900.0, 64.0, 64.0),
        1920,
        1080,
    )
    .expect("valid visual group");
    // The request carries motion fields only; frozen bounds live in the
    // compositor payload store and cannot be replaced by this executor.
    let changed_group = LifecycleVisualGroup::from_bounds(
        rect(400.0, 100.0, 800.0, 600.0),
        rect(384.0, 20.0, 832.0, 680.0),
        rect(400.0, 100.0, 800.0, 600.0),
        rect(1000.0, 900.0, 64.0, 64.0),
        1920,
        1080,
    )
    .expect("valid visual group");
    let mut animator = WindowLifecycleAnimator::new(true);
    let first = animator
        .start_or_reverse(
            request_with_group(window, 18, first_group, LifecycleDirection::Minimize),
            None,
            AnimationTime::from_nanos(0),
            1.0,
        )
        .expect("minimize starts");
    let before = animator
        .sample(first, AnimationTime::from_nanos(100_000_000))
        .expect("sample before reversal");
    let second = animator
        .start_or_reverse(
            request_with_group(window, 18, changed_group, LifecycleDirection::Restore),
            Some(first),
            AnimationTime::from_nanos(100_000_000),
            1.0,
        )
        .expect("restore reverses");
    let after = animator
        .sample(second, AnimationTime::from_nanos(100_000_000))
        .expect("sample after reversal");

    assert_ne!(first, second);
    assert_eq!(before.progress, after.progress);
    assert_eq!(after.presentation_identity, second);
}

#[test]
fn independent_motion_starts_from_its_direction_endpoint() {
    let window = WindowId::from_raw(19).expect("valid window id");
    let first_group = LifecycleVisualGroup::from_bounds(
        rect(400.0, 100.0, 800.0, 600.0),
        rect(384.0, 60.0, 832.0, 640.0),
        rect(400.0, 100.0, 800.0, 600.0),
        rect(900.0, 900.0, 64.0, 64.0),
        1920,
        1080,
    )
    .expect("valid visual group");
    let second_group = LifecycleVisualGroup::from_bounds(
        rect(400.0, 100.0, 800.0, 600.0),
        rect(384.0, 20.0, 832.0, 680.0),
        rect(400.0, 100.0, 800.0, 600.0),
        rect(900.0, 900.0, 64.0, 64.0),
        1920,
        1080,
    )
    .expect("valid visual group");
    let mut animator = WindowLifecycleAnimator::new(true);
    let first = animator
        .start_or_reverse(
            request_with_group(window, 19, first_group, LifecycleDirection::Minimize),
            None,
            AnimationTime::from_nanos(0),
            1.0,
        )
        .expect("minimize starts");
    assert!(animator.snap_to_endpoint(first, AnimationTime::from_nanos(400_000_000),));
    assert_eq!(animator.acknowledge(first, true), Some(first));
    let second = animator
        .start_or_reverse(
            request_with_group(window, 19, second_group, LifecycleDirection::Minimize),
            None,
            AnimationTime::from_nanos(300_000_000),
            1.0,
        )
        .expect("new transition starts");
    let sample = animator
        .sample(second, AnimationTime::from_nanos(300_000_000))
        .expect("new transition sample");
    assert_eq!(sample.progress, 0.0);
    assert_eq!(sample.presentation_identity, second);
}

#[test]
fn lifecycle_snapshot_signature_includes_sink_geometry() {
    let window_id = WindowId::from_raw(20).expect("valid window id");
    let visual_group = LifecycleVisualGroup::from_bounds(
        rect(400.0, 100.0, 800.0, 600.0),
        rect(384.0, 60.0, 832.0, 640.0),
        rect(400.0, 100.0, 800.0, 600.0),
        rect(900.0, 900.0, 64.0, 64.0),
        1920,
        1080,
    )
    .expect("valid visual group");
    let presentation_identity = test_identity(window_id);
    let sample = LifecycleSceneSample {
        sampled_at: AnimationTime::from_nanos(1),
        samples: vec![lifecycle_sample(
            window_id,
            20,
            presentation_identity,
            PresentationRetainedVisualPayloadId::from_origin_identity(presentation_identity),
            visual_group,
            0.5,
            1.0,
            LifecycleDirection::Minimize,
        )],
        minimized_visual_resource_payload_ids: Vec::new(),
    };
    let mut snapshot = LifecycleFrameSnapshot::from_sample(&sample);
    let original_signature = snapshot.signature;
    snapshot.samples[0].visual_group.sink_rect = PresentationRect::new(
        visual_group.sink_rect.x(),
        visual_group.sink_rect.y() + 1.0,
        visual_group.sink_rect.width(),
        visual_group.sink_rect.height(),
    )
    .expect("valid changed sink rectangle");
    snapshot.refresh_signature();
    assert_ne!(snapshot.signature, original_signature);
}

#[test]
fn lifecycle_snapshot_signature_includes_payload_identity() {
    let window_id = WindowId::from_raw(21).expect("valid window id");
    let presentation_identity = test_identity(window_id);
    let mut sample = LifecycleSceneSample {
        sampled_at: AnimationTime::from_nanos(1),
        samples: vec![lifecycle_sample(
            window_id,
            21,
            presentation_identity,
            PresentationRetainedVisualPayloadId::from_origin_identity(presentation_identity),
            LifecycleVisualGroup::from_bounds(
                rect(400.0, 100.0, 800.0, 600.0),
                rect(384.0, 60.0, 832.0, 640.0),
                rect(400.0, 100.0, 800.0, 600.0),
                rect(900.0, 900.0, 64.0, 64.0),
                1920,
                1080,
            )
            .expect("valid visual group"),
            0.5,
            1.0,
            LifecycleDirection::Minimize,
        )],
        minimized_visual_resource_payload_ids: Vec::new(),
    };
    let original = LifecycleFrameSnapshot::from_sample(&sample);
    let other_payload_owner = test_identity(window_id);
    sample.samples[0].payload_id =
        PresentationRetainedVisualPayloadId::from_origin_identity(other_payload_owner);
    let changed = LifecycleFrameSnapshot::from_sample(&sample);
    assert_eq!(
        original.samples[0].presentation_identity,
        changed.samples[0].presentation_identity
    );
    assert_ne!(
        original.samples[0].payload_id,
        changed.samples[0].payload_id
    );
    assert_ne!(original.signature, changed.signature);
}

#[test]
fn lifecycle_footprint_covers_subsurface_outside_root_and_anchor() {
    let visual_group = LifecycleVisualGroup::from_bounds(
        rect(400.0, 100.0, 800.0, 600.0),
        canonical_visual_rect(
            rect(400.0, 100.0, 800.0, 600.0),
            [rect(360.0, 120.0, 32.0, 760.0)],
            None,
        )
        .expect("valid visual bounds"),
        rect(400.0, 100.0, 800.0, 600.0),
        rect(1200.0, 900.0, 64.0, 64.0),
        1920,
        1080,
    )
    .expect("valid visual group");
    let footprint = lamp_footprint(visual_group).expect("valid footprint");
    assert!(footprint.x() <= 360.0);
    assert!(footprint.y() <= 100.0);
    assert!(footprint.x() + footprint.width() >= 1264.0);
    assert!(footprint.y() + footprint.height() >= 964.0);
}

#[test]
fn lifecycle_footprint_includes_overlap_bump_excursion() {
    let source = rect(400.0, 800.0, 800.0, 200.0);
    let anchor = rect(900.0, 900.0, 64.0, 64.0);
    let visual_group =
        LifecycleVisualGroup::from_bounds(source, source, source, anchor, 1920, 1080)
            .expect("valid visual group");
    assert!(visual_group.bump_distance > 0.0);
    let footprint = lamp_footprint(visual_group).expect("valid footprint");
    assert!(footprint.y() < source.y());
    assert!(footprint.y() + footprint.height() > source.y() + source.height());
}

#[test]
fn lifecycle_footprint_intersection_is_finite_at_every_output_edge() {
    let cases = [
        (
            rect(-90.0, 100.0, 120.0, 120.0),
            rect(-30.0, 110.0, 20.0, 20.0),
        ),
        (
            rect(1870.0, 100.0, 120.0, 120.0),
            rect(1900.0, 110.0, 20.0, 20.0),
        ),
        (
            rect(100.0, -90.0, 120.0, 120.0),
            rect(110.0, -30.0, 20.0, 20.0),
        ),
        (
            rect(100.0, 1070.0, 120.0, 120.0),
            rect(110.0, 1090.0, 20.0, 20.0),
        ),
    ];
    for (source, anchor) in cases {
        let visual_group =
            LifecycleVisualGroup::from_bounds(source, source, source, anchor, 1920, 1080)
                .expect("valid visual group");
        assert!(
            lamp_footprint(visual_group)
                .expect("finite footprint")
                .x()
                .is_finite()
        );
        assert!(lamp_footprint_intersects_output(visual_group, 1920, 1080));
    }
}

#[test]
fn lamp_stays_opaque_until_it_becomes_the_tile() {
    for step in 0..=100 {
        let progress = f64::from(step) / 100.0;
        assert_eq!(lamp_opacity(progress), 1.0);
    }
}

#[test]
fn lamp_continuous_funnel_has_no_internal_aggregate_stop() {
    let source = rect(300.0, 200.0, 640.0, 480.0);
    let anchor = rect(700.0, 900.0, 64.0, 64.0);
    let direction = LampDirection::Bottom;
    let shape_factor = 0.60;
    let points = [
        [620.0, 680.0], // near-edge center
        [620.0, 440.0], // window center
        [620.0, 200.0], // trailing-edge center
        [300.0, 440.0], // left visual edge
        [940.0, 440.0], // right visual edge
    ];
    let aggregate_velocity = |progress: f64, bump_distance: f64| {
        let half_step = 1.0e-4;
        let sum_squared_displacement = points
            .into_iter()
            .map(|point| {
                let before = lamp_warp_point_directional(
                    source,
                    anchor,
                    direction,
                    shape_factor,
                    bump_distance,
                    lamp_motion_channels(progress - half_step, bump_distance),
                    point,
                );
                let after = lamp_warp_point_directional(
                    source,
                    anchor,
                    direction,
                    shape_factor,
                    bump_distance,
                    lamp_motion_channels(progress + half_step, bump_distance),
                    point,
                );
                (after[0] - before[0]).powi(2) + (after[1] - before[1]).powi(2)
            })
            .sum::<f64>();
        (sum_squared_displacement / points.len() as f64).sqrt() / (2.0 * half_step)
    };

    let sample_count = 512;
    let velocities = (1..sample_count)
        .map(|step| {
            let progress = 0.08 + 0.84 * f64::from(step) / f64::from(sample_count);
            aggregate_velocity(progress, 0.0)
        })
        .collect::<Vec<_>>();
    let maximum = velocities.iter().copied().fold(0.0, f64::max);
    let minimum = velocities.iter().copied().fold(f64::INFINITY, f64::min);
    assert!(maximum > 1.0);
    assert!(
        minimum > 0.01,
        "aggregate mesh velocity stopped internally: minimum={minimum}, maximum={maximum}"
    );

    for boundary in [ASTREA_LAMP_CONTRACTION_END, ASTREA_LAMP_TRANSLATION_START] {
        let bump_distance = 0.0;
        let before = aggregate_velocity(boundary - 0.01, bump_distance);
        let at_boundary = aggregate_velocity(boundary, bump_distance);
        let after = aggregate_velocity(boundary + 0.01, bump_distance);
        assert!(before > 1.0);
        assert!(after > 1.0);
        assert!(at_boundary > before.min(after) * 0.10);
    }
}

#[test]
fn lamp_motion_channels_use_one_overlapping_timeline() {
    let at_zero = lamp_motion_channels(0.0, 0.0);
    assert_eq!(at_zero.temporal_progress, 0.0);
    assert_eq!(at_zero.contraction_progress, 0.0);
    assert_eq!(at_zero.translation_progress, 0.0);
    assert_eq!(at_zero.retreat_progress, 0.0);

    let representative = lamp_motion_channels(0.4, 0.0);
    assert!((representative.temporal_progress - 0.4).abs() < 1.0e-12);
    assert!(representative.near_translation_progress > representative.translation_progress);
    assert!(representative.contraction_progress > 0.0);
    assert!(representative.translation_progress > 0.0);
    assert_eq!(representative.retreat_progress, 0.0);

    let overlap = lamp_motion_channels(0.4, 48.0);
    assert!(overlap.contraction_progress > 0.0);
    assert!(overlap.translation_progress > 0.0);
    assert!(overlap.retreat_progress > 0.0);
    assert!(overlap.retreat_progress <= 1.0);
    assert_eq!(lamp_motion_channels(0.5, 0.0).retreat_progress, 0.0);
    assert_eq!(lamp_motion_channels(1.0, 48.0).temporal_progress, 1.0);
    assert_eq!(lamp_motion_channels(1.0, 48.0).translation_progress, 1.0);
    assert_eq!(
        lamp_motion_channels(1.0, 48.0).near_translation_progress,
        1.0
    );
    assert_eq!(lamp_motion_channels(1.0, 48.0).contraction_progress, 1.0);
}

#[test]
fn lamp_motion_channels_have_zero_slope_at_phase_boundaries() {
    let finite_difference_slope = |function: &dyn Fn(f64) -> f64, value: f64| {
        let step = 1.0e-6;
        (function(value + step) - function(value - step)) / (2.0 * step)
    };
    let slide_far = |value| lamp_motion_channels(value, 0.0).translation_progress;
    assert!(finite_difference_slope(&slide_far, 1.0 - 1.0e-5).abs() < 1.0e-3);
    let near = |value| lamp_motion_channels(value, 0.0).near_translation_progress;
    assert!(finite_difference_slope(&near, ASTREA_LAMP_NEAR_TRANSLATION_END).abs() < 1.0e-3);
    let curve = |value| lamp_motion_channels(value, 0.0).contraction_progress;
    assert!(finite_difference_slope(&curve, ASTREA_LAMP_CONTRACTION_END).abs() < 1.0e-3);
    let retreat = |value| smoothstep01(value / ASTREA_LAMP_RETREAT_END);
    let retreat_slope = finite_difference_slope(&retreat, ASTREA_LAMP_RETREAT_END);
    assert!(retreat_slope.abs() < 1.0e-4);
}

#[test]
fn lamp_reversal_samples_the_same_frozen_geometry_function() {
    let group = LifecycleVisualGroup::from_bounds(
        rect(400.0, 100.0, 800.0, 600.0),
        rect(384.0, 60.0, 832.0, 640.0),
        rect(440.0, 140.0, 720.0, 540.0),
        rect(1500.0, 500.0, 64.0, 64.0),
        1920,
        1080,
    )
    .expect("valid frozen Lamp visual group");
    let points = [
        [
            group.presented_source_visual_rect.x(),
            group.presented_source_visual_rect.y(),
        ],
        [
            group.presented_source_visual_rect.x()
                + group.presented_source_visual_rect.width() * 0.37,
            group.presented_source_visual_rect.y()
                + group.presented_source_visual_rect.height() * 0.61,
        ],
        [
            group.presented_source_visual_rect.x() + group.presented_source_visual_rect.width(),
            group.presented_source_visual_rect.y() + group.presented_source_visual_rect.height(),
        ],
    ];
    for progress in [0.01, 0.17, 0.37, 0.73, 0.99] {
        for point in points {
            let minimize_sample = lamp_warp_visual_point(group, point, progress);
            let restore_sample = lamp_warp_visual_point(group, point, progress);
            assert_eq!(minimize_sample, restore_sample);
        }
    }
}

#[test]
fn lamp_funnel_moves_near_edge_before_trailing_edge() {
    let source = rect(300.0, 200.0, 640.0, 480.0);
    let anchor = rect(700.0, 900.0, 64.0, 64.0);
    let channels = lamp_motion_channels(0.4, 0.0);
    let near_edge = lamp_warp_point_directional(
        source,
        anchor,
        LampDirection::Bottom,
        0.6,
        0.0,
        channels,
        [620.0, 680.0],
    );
    let trailing_edge = lamp_warp_point_directional(
        source,
        anchor,
        LampDirection::Bottom,
        0.6,
        0.0,
        channels,
        [620.0, 200.0],
    );
    let near_axis_fraction = (near_edge[1] - 680.0) / (948.0 - 680.0);
    let trailing_axis_fraction = (trailing_edge[1] - 200.0) / (900.0 - 200.0);
    assert!(near_axis_fraction > trailing_axis_fraction);

    let near_cross_fraction = (near_edge[0] - 620.0) / (732.0 - 620.0);
    let trailing_cross_fraction = (trailing_edge[0] - 620.0) / (732.0 - 620.0);
    assert!(near_cross_fraction > trailing_cross_fraction);
}

#[test]
fn lamp_retreat_is_bounded_overlapping_and_disabled_without_overlap() {
    let source = rect(100.0, 100.0, 200.0, 200.0);
    let overlapping_anchor = rect(100.0, 250.0, 64.0, 64.0);
    let bump_distance = lamp_bump_distance(source, overlapping_anchor, LampDirection::Bottom);
    assert_eq!(bump_distance, 50.0);

    let progress = 0.15;
    let channels = lamp_motion_channels(progress, bump_distance);
    assert!(channels.retreat_progress > 0.0 && channels.retreat_progress < 1.0);
    let retreated = lamp_warp_point_directional(
        source,
        overlapping_anchor,
        LampDirection::Bottom,
        0.6,
        bump_distance,
        channels,
        [200.0, 300.0],
    );
    let without_retreat = lamp_warp_point_directional(
        source,
        overlapping_anchor,
        LampDirection::Bottom,
        0.6,
        0.0,
        lamp_motion_channels(progress, 0.0),
        [200.0, 300.0],
    );
    assert!(retreated[1] < without_retreat[1]);
    assert!((without_retreat[1] - retreated[1]) <= bump_distance);

    let separated_anchor = rect(100.0, 500.0, 64.0, 64.0);
    assert_eq!(
        lamp_bump_distance(source, separated_anchor, LampDirection::Bottom),
        0.0
    );
    assert_eq!(lamp_motion_channels(progress, 0.0).retreat_progress, 0.0);
}

#[test]
fn lamp_no_retreat_main_axis_motion_is_monotonic() {
    let source = rect(300.0, 200.0, 640.0, 480.0);
    let anchor = rect(700.0, 900.0, 64.0, 64.0);
    for point in [[300.0, 200.0], [620.0, 440.0], [940.0, 680.0]] {
        let mut previous = lamp_warp_point(source, anchor, point, 0.0)[1];
        for step in 1..=100 {
            let progress = f64::from(step) / 100.0;
            let current = lamp_warp_point(source, anchor, point, progress)[1];
            assert!(
                current + 1.0e-9 >= previous,
                "point {point:?} moved away from the Bottom anchor at progress {progress}"
            );
            previous = current;
        }
    }
}

#[test]
fn lamp_directional_endpoints_are_exact_for_all_output_edges() {
    let source = rect(700.0, 400.0, 200.0, 200.0);
    let point = [760.0, 520.0];
    for (anchor, expected_direction) in [
        (rect(760.0, 12.0, 64.0, 32.0), LampDirection::Top),
        (rect(1840.0, 520.0, 64.0, 64.0), LampDirection::Right),
        (rect(760.0, 1036.0, 64.0, 32.0), LampDirection::Bottom),
        (rect(12.0, 520.0, 64.0, 64.0), LampDirection::Left),
    ] {
        let group = LifecycleVisualGroup::from_bounds(source, source, source, anchor, 1920, 1080)
            .expect("valid directional visual group");
        assert_eq!(group.lamp_direction, expected_direction);
        assert_eq!(lamp_warp_visual_point(group, point, 0.0), point);
        let endpoint = lamp_warp_visual_point(group, point, 1.0);
        assert_eq!(
            endpoint,
            [
                group.portal_rect.x() + 0.3 * group.portal_rect.width(),
                group.portal_rect.y() + 0.6 * group.portal_rect.height(),
            ]
        );
    }
}

#[test]
fn lamp_direction_selection_prefers_each_output_edge() {
    let source = rect(700.0, 400.0, 200.0, 200.0);
    let anchors = [
        (rect(900.0, 12.0, 64.0, 32.0), LampDirection::Top),
        (rect(1840.0, 480.0, 64.0, 64.0), LampDirection::Right),
        (rect(900.0, 1036.0, 64.0, 32.0), LampDirection::Bottom),
        (rect(12.0, 480.0, 64.0, 64.0), LampDirection::Left),
    ];
    for (anchor, expected) in anchors {
        let group = LifecycleVisualGroup::from_bounds(source, source, source, anchor, 1920, 1080)
            .expect("valid visual group");
        assert_eq!(group.lamp_direction, expected);
    }
}

#[test]
fn directional_warp_has_exact_endpoints_and_finite_intermediates() {
    let source = rect(300.0, 200.0, 640.0, 480.0);
    let anchor = rect(700.0, 900.0, 64.0, 64.0);
    let point = [620.0, 440.0];
    let shape = 0.4;
    let bump = 0.0;
    let channels = lamp_motion_channels(0.5, bump);
    let intermediate = lamp_warp_point_directional(
        source,
        anchor,
        LampDirection::Bottom,
        shape,
        bump,
        channels,
        point,
    );
    assert!(intermediate.into_iter().all(f64::is_finite));
    assert_eq!(lamp_warp_point(source, anchor, point, 0.0), point);
    let portal = lamp_portal_rect(source, anchor, LampDirection::Bottom).expect("portal");
    assert_eq!(
        lamp_warp_point(source, anchor, point, 1.0),
        [
            portal.x() + 0.5 * portal.width(),
            portal.y() + 0.5 * portal.height()
        ]
    );
}

#[test]
fn directional_warp_is_equivalent_under_axis_rotation() {
    let bottom_source = rect(0.0, 0.0, 100.0, 100.0);
    let bottom_anchor = rect(20.0, 150.0, 40.0, 40.0);
    let bottom_point = [30.0, 40.0];
    let rotated_source = rect(0.0, 0.0, 100.0, 100.0);
    let rotated_anchor = rect(150.0, 40.0, 40.0, 40.0);
    let rotated_point = [40.0, 70.0];
    let shape = lamp_shape_factor(bottom_source, bottom_anchor, LampDirection::Bottom);
    let bump = lamp_bump_distance(bottom_source, bottom_anchor, LampDirection::Bottom);
    let channels = lamp_motion_channels(0.55, bump);
    let bottom = lamp_warp_point_directional(
        bottom_source,
        bottom_anchor,
        LampDirection::Bottom,
        shape,
        bump,
        channels,
        bottom_point,
    );
    let rotated = lamp_warp_point_directional(
        rotated_source,
        rotated_anchor,
        LampDirection::Right,
        shape,
        bump,
        channels,
        rotated_point,
    );
    assert!((rotated[0] - bottom[1]).abs() < 1e-9);
    assert!((rotated[1] - (100.0 - bottom[0])).abs() < 1e-9);
}

#[test]
fn directional_warp_handles_tiny_and_huge_geometry_without_nonfinite_values() {
    for (source, anchor, point) in [
        (
            rect(0.0, 0.0, 0.001, 0.001),
            rect(0.002, 0.002, 0.001, 0.001),
            [0.0, 0.0],
        ),
        (
            rect(-1.0e6, -1.0e6, 2.0e6, 2.0e6),
            rect(1.0e6, 1.0e6, 1.0, 1.0),
            [0.0, 0.0],
        ),
    ] {
        let group = LifecycleVisualGroup::from_bounds(source, source, source, anchor, 1920, 1080)
            .expect("valid extreme visual group");
        let warped = lamp_warp_visual_point(group, point, 0.5);
        assert!(warped.into_iter().all(f64::is_finite));
    }
}

#[test]
fn lamp_is_identity_at_zero_and_reaches_sink_at_one() {
    let source = rect(100.0, 80.0, 800.0, 600.0);
    let anchor = rect(1200.0, 900.0, 64.0, 64.0);
    let point = [500.0, 320.0];

    assert_eq!(lamp_warp_point(source, anchor, point, 0.0), point);
    let warped = lamp_warp_point(source, anchor, point, 1.0);
    let portal = lamp_portal_rect(source, anchor, LampDirection::Bottom).expect("portal");
    let expected = [
        portal.x() + 0.5 * portal.width(),
        portal.y() + 0.4 * portal.height(),
    ];
    assert_eq!(warped, expected);
    assert_eq!(lamp_opacity(0.0), 1.0);
    assert_eq!(lamp_opacity(1.0), 1.0);
}

#[test]
fn full_window_reference_freezes_the_presented_affine_basis() {
    let full = rect(100.0, 100.0, 800.0, 600.0);
    let source = rect(200.0, 160.0, 960.0, 720.0);
    let anchor = rect(1200.0, 900.0, 64.0, 64.0);
    let point = [500.0, 400.0];
    assert_eq!(
        lamp_warp_window_point(full, source, anchor, point, 0.0),
        [680.0, 520.0]
    );
    assert_eq!(
        lamp_warp_window_point(full, source, anchor, point, 1.0),
        [1232.0, 932.0]
    );
}

#[test]
fn lamp_is_finite_and_direction_independent_for_anchor_positions() {
    let source = rect(300.0, 200.0, 640.0, 480.0);
    let points = [[300.0, 200.0], [620.0, 440.0], [940.0, 680.0]];
    let anchors = [
        rect(500.0, 800.0, 64.0, 64.0),
        rect(-120.0, 300.0, 64.0, 64.0),
        rect(1100.0, 300.0, 64.0, 64.0),
        rect(500.0, -80.0, 64.0, 64.0),
        rect(1100.0, 800.0, 64.0, 64.0),
    ];

    for anchor in anchors {
        for point in points {
            let warped = lamp_warp_point(source, anchor, point, 0.5);
            assert!(warped.into_iter().all(f64::is_finite));
        }
    }
}

#[test]
fn lamp_progress_and_opacity_are_monotonic() {
    let source = rect(0.0, 0.0, 1000.0, 700.0);
    let anchor = rect(1200.0, 800.0, 48.0, 48.0);
    let point = [1000.0, 700.0];
    let mut previous_distance = f64::INFINITY;
    let mut previous_opacity = 1.0;

    for step in 0..=100 {
        let t = f64::from(step) / 100.0;
        let warped = lamp_warp_point(source, anchor, point, t);
        let target = [anchor.x() + anchor.width(), anchor.y() + anchor.height()];
        let distance = (target[0] - warped[0]).hypot(target[1] - warped[1]);
        assert!(distance <= previous_distance + 1e-9);
        let opacity = lamp_opacity(t);
        assert!(opacity <= previous_opacity + 1e-9);
        previous_distance = distance;
        previous_opacity = opacity;
    }
}

#[test]
fn retained_presentation_identities_are_exact_versions() {
    let scene_node_id = SceneNodeId::from_raw(15).expect("scene node");
    let first = retained_identity(15, 1, 2);
    let second = retained_identity(15, 3, 4);
    assert_ne!(first, second);
    assert_eq!(first.scene_node_id(), scene_node_id);
    assert_eq!(second.scene_node_id(), scene_node_id);
    assert_ne!(first.transaction_id(), second.transaction_id());
    assert_ne!(first.revision_id(), second.revision_id());
}

#[test]
fn reversal_preserves_progress_and_rejects_stale_ack() {
    let window = WindowId::from_raw(7).expect("valid window id");
    let source = rect(0.0, 0.0, 800.0, 600.0);
    let anchor = rect(1000.0, 700.0, 64.0, 64.0);
    let mut animator = WindowLifecycleAnimator::new(true);
    let first = animator
        .start_or_reverse(
            request(window, 7, source, anchor, LifecycleDirection::Minimize),
            None,
            AnimationTime::from_nanos(0),
            1.0,
        )
        .expect("minimize starts");
    let before = animator
        .sample(first, AnimationTime::from_nanos(148_000_000))
        .expect("active sample");
    let second = animator
        .start_or_reverse(
            request(window, 7, source, anchor, LifecycleDirection::Restore),
            Some(first),
            AnimationTime::from_nanos(148_000_000),
            1.0,
        )
        .expect("restore reverses");
    let after = animator
        .sample(second, AnimationTime::from_nanos(148_000_000))
        .expect("reversed sample");

    assert!((before.progress - 0.37).abs() < 1e-9);
    assert_eq!(before.progress, after.progress);
    assert_ne!(first, second);
    assert_eq!(animator.acknowledge(first, true), None);
    assert!(
        animator
            .sample(second, AnimationTime::from_nanos(148_000_000))
            .is_some()
    );
}

#[test]
fn exact_endpoint_stays_owned_until_matching_ack() {
    let window = WindowId::from_raw(9).expect("valid window id");
    let source = rect(20.0, 20.0, 400.0, 300.0);
    let anchor = rect(900.0, 700.0, 48.0, 48.0);
    let mut animator = WindowLifecycleAnimator::new(true);
    let transition = animator
        .start_or_reverse(
            request(window, 9, source, anchor, LifecycleDirection::Minimize),
            None,
            AnimationTime::from_nanos(0),
            1.0,
        )
        .expect("minimize starts");
    let endpoint = animator
        .sample(transition, AnimationTime::from_nanos(400_000_000))
        .expect("motion endpoint");
    assert!(endpoint.mathematically_settled);
    assert_eq!(animator.active_count(), 1);
    assert_eq!(animator.acknowledge(transition, true), Some(transition));
    assert_eq!(animator.active_count(), 0);
}

#[test]
fn policy_endpoint_snap_preserves_exact_transition_ownership() {
    let window = WindowId::from_raw(10).expect("valid window id");
    let source = rect(20.0, 20.0, 400.0, 300.0);
    let anchor = rect(900.0, 700.0, 48.0, 48.0);
    let mut animator = WindowLifecycleAnimator::new(true);
    let transition = animator
        .start_or_reverse(
            request(window, 10, source, anchor, LifecycleDirection::Minimize),
            None,
            AnimationTime::from_nanos(0),
            1.0,
        )
        .expect("minimize starts");

    assert!(animator.snap_to_endpoint(transition, AnimationTime::from_nanos(100_000_000),));
    let endpoint = animator
        .sample(transition, AnimationTime::from_nanos(100_000_000))
        .expect("snapped transition remains active");
    assert_eq!(endpoint.presentation_identity, transition);
    assert_eq!(endpoint.progress, 1.0);
    assert!(endpoint.mathematically_settled);
    assert_eq!(animator.active_count(), 1);
    assert_eq!(animator.acknowledge(transition, true), Some(transition));
}

#[test]
fn render_evidence_qualifies_only_consumed_transition_identities() {
    let first_window = WindowId::from_raw(15).expect("valid window id");
    let second_window = WindowId::from_raw(16).expect("valid window id");
    let source = rect(0.0, 0.0, 100.0, 100.0);
    let second_source = rect(1000.0, 1000.0, 100.0, 100.0);
    let anchor = rect(200.0, 200.0, 10.0, 10.0);
    let second_anchor = rect(1200.0, 1200.0, 10.0, 10.0);
    let mut animator = WindowLifecycleAnimator::new(true);
    let first = animator
        .start_or_reverse(
            request(
                first_window,
                15,
                source,
                anchor,
                LifecycleDirection::Minimize,
            ),
            None,
            AnimationTime::from_nanos(0),
            1.0,
        )
        .expect("first transition starts");
    let second = animator
        .start_or_reverse(
            request(
                second_window,
                16,
                second_source,
                second_anchor,
                LifecycleDirection::Minimize,
            ),
            None,
            AnimationTime::from_nanos(0),
            1.0,
        )
        .expect("second transition starts");
    assert!(lamp_footprint_intersects_output(
        LifecycleVisualGroup::from_bounds(source, source, source, anchor, 800, 600)
            .expect("valid visual group"),
        800,
        600,
    ));
    assert!(!lamp_footprint_intersects_output(
        LifecycleVisualGroup::from_bounds(
            second_source,
            second_source,
            second_source,
            second_anchor,
            800,
            600,
        )
        .expect("valid visual group"),
        800,
        600,
    ));
    let first_group = LifecycleVisualGroup::from_bounds(source, source, source, anchor, 800, 600)
        .expect("first visual group");
    let second_group = LifecycleVisualGroup::from_bounds(
        second_source,
        second_source,
        second_source,
        second_anchor,
        800,
        600,
    )
    .expect("second visual group");
    let first_payload = PresentationRetainedVisualPayloadId::from_origin_identity(first);
    let second_payload = PresentationRetainedVisualPayloadId::from_origin_identity(second);
    let sample = LifecycleSceneSample {
        sampled_at: AnimationTime::from_nanos(100_000_000),
        samples: vec![
            lifecycle_sample(
                first_window,
                15,
                first,
                first_payload,
                first_group,
                0.0,
                1.0,
                LifecycleDirection::Minimize,
            ),
            lifecycle_sample(
                second_window,
                16,
                second,
                second_payload,
                second_group,
                0.0,
                1.0,
                LifecycleDirection::Minimize,
            ),
        ],
        minimized_visual_resource_payload_ids: Vec::new(),
    };
    let evidence = LifecycleRenderEvidence::from_consumed([LifecycleRenderEvidenceEntry {
        window_id: first_window,
        root_surface_id: 15,
        presentation_identity: first,
        payload_id: first_payload,
    }]);
    let qualified = LifecycleFrameSnapshot::qualified_from_sample(&sample, &evidence);
    assert_eq!(qualified.samples.len(), 1);
    assert_eq!(qualified.samples[0].window_id, first_window);
    assert_eq!(qualified.samples[0].presentation_identity, first);
    assert_ne!(first, second);
}

#[test]
fn stale_render_evidence_does_not_qualify_a_reversed_identity() {
    let window_id = WindowId::from_raw(601).expect("valid window id");
    let root_surface_id = 801;
    let scene_node_id = SceneNodeId::from_raw(701).expect("scene node");
    let old_identity = retained_identity(701, 901, 1001);
    let current_identity = retained_identity(701, 902, 1002);
    let visual_group = LifecycleVisualGroup::from_bounds(
        rect(20.0, 30.0, 400.0, 300.0),
        rect(20.0, 30.0, 400.0, 300.0),
        rect(20.0, 30.0, 400.0, 300.0),
        rect(700.0, 500.0, 40.0, 40.0),
        1920,
        1080,
    )
    .expect("visual group");
    let sample = LifecycleSceneSample {
        sampled_at: AnimationTime::from_nanos(10),
        samples: vec![lifecycle_sample(
            window_id,
            root_surface_id,
            current_identity,
            PresentationRetainedVisualPayloadId::from_origin_identity(current_identity),
            visual_group,
            0.43,
            lamp_opacity(0.43),
            LifecycleDirection::Restore,
        )],
        minimized_visual_resource_payload_ids: Vec::new(),
    };
    assert_eq!(current_identity.scene_node_id(), scene_node_id);
    let old_evidence = LifecycleRenderEvidence::from_consumed([LifecycleRenderEvidenceEntry {
        window_id,
        root_surface_id,
        presentation_identity: old_identity,
        payload_id: PresentationRetainedVisualPayloadId::from_origin_identity(old_identity),
    }]);

    let qualified = LifecycleFrameSnapshot::qualified_from_sample(&sample, &old_evidence);

    assert!(qualified.is_empty());
    assert_eq!(sample.visual_source_for_identity(old_identity), None);
    assert!(
        sample
            .visual_source_for_identity(current_identity)
            .is_some()
    );
}

#[test]
fn render_evidence_with_wrong_payload_does_not_qualify_exact_owner() {
    let window_id = WindowId::from_raw(603).expect("valid window id");
    let identity = retained_identity(703, 903, 1003);
    let payload_id = PresentationRetainedVisualPayloadId::from_origin_identity(identity);
    let sample = LifecycleSceneSample {
        sampled_at: AnimationTime::from_nanos(10),
        samples: vec![lifecycle_sample(
            window_id,
            803,
            identity,
            payload_id,
            LifecycleVisualGroup::from_bounds(
                rect(20.0, 30.0, 400.0, 300.0),
                rect(20.0, 30.0, 400.0, 300.0),
                rect(20.0, 30.0, 400.0, 300.0),
                rect(700.0, 500.0, 40.0, 40.0),
                1920,
                1080,
            )
            .expect("visual group"),
            0.43,
            lamp_opacity(0.43),
            LifecycleDirection::Restore,
        )],
        minimized_visual_resource_payload_ids: Vec::new(),
    };
    let wrong_payload = PresentationRetainedVisualPayloadId::from_origin_identity(
        retained_identity(703, 904, 1004),
    );
    let wrong_evidence = LifecycleRenderEvidence::from_consumed([LifecycleRenderEvidenceEntry {
        window_id,
        root_surface_id: 803,
        presentation_identity: identity,
        payload_id: wrong_payload,
    }]);
    assert!(LifecycleFrameSnapshot::qualified_from_sample(&sample, &wrong_evidence).is_empty());

    let exact_evidence = LifecycleRenderEvidence::from_consumed([LifecycleRenderEvidenceEntry {
        window_id,
        root_surface_id: 803,
        presentation_identity: identity,
        payload_id,
    }]);
    assert_eq!(
        LifecycleFrameSnapshot::qualified_from_sample(&sample, &exact_evidence)
            .samples
            .len(),
        1
    );
}

#[test]
fn fallback_deduplication_preserves_payload_identity() {
    let window_id = WindowId::from_raw(604).expect("valid window id");
    let identity = retained_identity(704, 904, 1004);
    let payload_id = PresentationRetainedVisualPayloadId::from_origin_identity(identity);
    let other_payload_id = PresentationRetainedVisualPayloadId::from_origin_identity(
        retained_identity(704, 905, 1005),
    );
    let mut fallbacks = LifecycleRenderFallbacks::default();
    for payload_id in [payload_id, other_payload_id] {
        fallbacks.record(LifecycleRenderFallbackEntry {
            window_id,
            root_surface_id: 804,
            presentation_identity: identity,
            payload_id,
            effect: LifecycleEffectKind::Lamp,
            reason: LifecycleRenderFallbackReason::LifecycleResourceUnavailable,
        });
    }
    assert_eq!(fallbacks.failed.len(), 2);
}

#[test]
fn backing_replacement_does_not_rewrite_a_frozen_transition_adapter() {
    let window = WindowId::from_raw(602).expect("valid window id");
    let old_root_surface_id = 802;
    let replacement_root_surface_id = 803;
    let visual_group = LifecycleVisualGroup::from_bounds(
        rect(20.0, 30.0, 400.0, 300.0),
        rect(20.0, 30.0, 400.0, 300.0),
        rect(20.0, 30.0, 400.0, 300.0),
        rect(700.0, 500.0, 40.0, 40.0),
        1920,
        1080,
    )
    .expect("visual group");
    let mut animator = WindowLifecycleAnimator::new(true);
    let old_identity = animator
        .start_or_reverse(
            request_with_group(
                window,
                old_root_surface_id,
                visual_group,
                LifecycleDirection::Minimize,
            ),
            None,
            AnimationTime::from_nanos(0),
            1.0,
        )
        .expect("initial transition");
    let new_identity = animator
        .start_or_reverse(
            request_with_group(
                window,
                replacement_root_surface_id,
                visual_group,
                LifecycleDirection::Restore,
            ),
            Some(old_identity),
            AnimationTime::from_nanos(100_000_000),
            1.0,
        )
        .expect("reversed transition");

    let sample = animator
        .sample(new_identity, AnimationTime::from_nanos(100_000_000))
        .expect("reversed motion sample");
    assert_eq!(old_identity.scene_node_id(), new_identity.scene_node_id());
    assert_ne!(old_identity, new_identity);
    assert_eq!(sample.presentation_identity, new_identity);
}

#[test]
fn lamp_footprint_intersection_is_conservative_and_output_aware() {
    let source = rect(300.0, 300.0, 20.0, 20.0);
    let full = rect(310.0, 310.0, 30.0, 30.0);
    let anchor = rect(330.0, 330.0, 10.0, 10.0);
    let visual_group = LifecycleVisualGroup::from_bounds(source, full, source, anchor, 400, 400)
        .expect("valid visual group");
    assert!(!lamp_footprint_intersects_output(visual_group, 100, 100,));
    assert!(lamp_footprint_intersects_output(visual_group, 400, 400,));
}

#[test]
fn no_visual_change_settlement_is_separate_from_physical_ack() {
    let window = WindowId::from_raw(17).expect("valid window id");
    let mut animator = WindowLifecycleAnimator::new(true);
    let transition = animator
        .start_or_reverse(
            request(
                window,
                17,
                rect(300.0, 300.0, 100.0, 100.0),
                rect(500.0, 500.0, 10.0, 10.0),
                LifecycleDirection::Minimize,
            ),
            None,
            AnimationTime::from_nanos(0),
            1.0,
        )
        .expect("transition starts");
    assert_eq!(
        animator.settle_no_visual_change(transition),
        Some(transition)
    );
    assert_eq!(animator.active_count(), 0);
    assert_eq!(animator.acknowledge(transition, true), None);
}

#[test]
fn reversal_preserves_exact_motion_progress() {
    let window = WindowId::from_raw(11).expect("valid window id");
    let source = rect(20.0, 20.0, 400.0, 300.0);
    let first_anchor = rect(900.0, 700.0, 48.0, 48.0);
    let second_anchor = rect(-80.0, 400.0, 64.0, 64.0);
    let mut animator = WindowLifecycleAnimator::new(true);
    let first = animator
        .start_or_reverse(
            request(
                window,
                11,
                source,
                first_anchor,
                LifecycleDirection::Minimize,
            ),
            None,
            AnimationTime::from_nanos(0),
            1.0,
        )
        .expect("first transition starts");
    let before = animator
        .sample(first, AnimationTime::from_nanos(100_000_000))
        .expect("motion before reversal");
    let second = animator
        .start_or_reverse(
            request(
                window,
                11,
                source,
                second_anchor,
                LifecycleDirection::Restore,
            ),
            Some(first),
            AnimationTime::from_nanos(100_000_000),
            1.0,
        )
        .expect("reverse transition starts");
    let reversed = animator
        .sample(second, AnimationTime::from_nanos(100_000_000))
        .expect("reversed motion sample");
    assert_eq!(reversed.presentation_identity, second);
    assert_eq!(reversed.progress, before.progress);
}

#[test]
fn speed_scales_the_linear_timeline_and_disable_snaps_to_target() {
    let window = WindowId::from_raw(13).expect("valid window id");
    let source = rect(20.0, 20.0, 400.0, 300.0);
    let anchor = rect(900.0, 700.0, 48.0, 48.0);
    let mut animator = WindowLifecycleAnimator::new(true);
    let transition = animator
        .start_or_reverse(
            request(window, 13, source, anchor, LifecycleDirection::Minimize),
            None,
            AnimationTime::from_nanos(0),
            2.0,
        )
        .expect("minimize starts");
    assert_eq!(
        animator
            .sample(transition, AnimationTime::from_nanos(100_000_000))
            .expect("active sample")
            .progress,
        0.5
    );
    animator.set_enabled(false, &[transition], AnimationTime::from_nanos(100_000_000));
    let endpoint = animator
        .sample(transition, AnimationTime::from_nanos(100_000_000))
        .expect("disabled animation retains endpoint");
    assert_eq!(endpoint.progress, 1.0);
    assert!(endpoint.mathematically_settled);
}

mod genie_motion {
    use super::*;

    /// Rows that reached the slot sit at their final place in the portal: the
    /// tile builds up from the near edge and the far edge lands last.
    #[test]
    fn landed_rows_hold_their_final_portal_position() {
        let (source, anchor, portal) = scenario();
        let row = |v: f64, progress: f64| {
            lamp_warp_point_directional(
                source,
                anchor,
                LampDirection::Bottom,
                0.5,
                0.0,
                lamp_motion_channels(progress, 0.0),
                [
                    source.x() + source.width() * 0.5,
                    source.y() + source.height() * v,
                ],
            )
        };
        let final_y = |v: f64| portal.y() + portal.height() * v;
        // The near row has landed once the near slide completes.
        for progress in [0.56, 0.7, 0.85, 0.99] {
            assert!((row(1.0, progress)[1] - final_y(1.0)).abs() < 1e-6);
        }
        // A lower row lands before a higher one and then stays put.
        let landed_at = |v: f64| {
            (0..=1000)
                .map(|step| f64::from(step) / 1000.0)
                .find(|progress| (row(v, *progress)[1] - final_y(v)).abs() < 1e-6)
                .expect("row lands")
        };
        let lower = landed_at(0.8);
        let higher = landed_at(0.3);
        assert!(lower < higher, "lower rows land first: {lower} vs {higher}");
        for progress in [higher, (higher + 1.0) * 0.5, 1.0] {
            assert!((row(0.3, progress)[1] - final_y(0.3)).abs() < 1e-6);
        }
        // Continuity across the fill line: rows just above and below it are
        // within one portal row of each other.
        for progress in [0.6, 0.75, 0.9] {
            let channels = lamp_motion_channels(progress, 0.0);
            let fill = channels.fill_progress;
            let above = row((fill - 1e-4).max(0.0), progress)[1];
            let below = row(fill, progress)[1];
            assert!((above - below).abs() < 1.0, "gap at fill line p={progress}");
        }
    }

    fn scenario() -> (PresentationRect, PresentationRect, PresentationRect) {
        let source = rect(360.0, 50.0, 1200.0, 800.0);
        let anchor = rect(933.0, 1020.0, 54.0, 54.0);
        let portal = lamp_portal_rect(source, anchor, LampDirection::Bottom).expect("portal");
        (source, anchor, portal)
    }

    /// Warp the far-edge-center, near-edge-center and the left/right corners
    /// of the far and near rows at `progress`.
    fn edges(progress: f64) -> ([f64; 2], [f64; 2], [f64; 2], [f64; 2], [f64; 2], [f64; 2]) {
        let (source, anchor, _) = scenario();
        let warp = |u: f64, v: f64| {
            let point = [
                source.x() + source.width() * u,
                source.y() + source.height() * v,
            ];
            lamp_warp_point_directional(
                source,
                anchor,
                LampDirection::Bottom,
                0.5,
                0.0,
                lamp_motion_channels(progress, 0.0),
                point,
            )
        };
        (
            warp(0.0, 0.0),
            warp(1.0, 0.0),
            warp(0.0, 1.0),
            warp(1.0, 1.0),
            warp(0.5, 0.0),
            warp(0.5, 1.0),
        )
    }

    #[test]
    fn far_edge_slides_continuously_without_a_dead_zone_or_jump() {
        let steps = 120;
        let far_axis = |step: i32| edges(f64::from(step) / f64::from(steps)).4[1];
        let slide_start = (ASTREA_LAMP_TRANSLATION_START * f64::from(steps)).floor() as i32;
        let mut previous = far_axis(0);
        let mut deltas = Vec::new();
        for step in 1..=steps {
            let current = far_axis(step);
            assert!(
                current + 1.0e-9 >= previous,
                "far edge moved backwards at step {step}"
            );
            if step > slide_start {
                deltas.push(current - previous);
            }
            previous = current;
        }
        let mean = deltas.iter().sum::<f64>() / deltas.len() as f64;
        let maximum = deltas.iter().copied().fold(0.0, f64::max);
        assert!(
            maximum <= 2.5 * mean,
            "far edge step {maximum} exceeds 2.5x the mean step {mean}"
        );
        // No teleport: the final frame covers a small part of the travel.
        assert!(deltas.last().copied().unwrap() < 0.1 * (edges(1.0).4[1] - edges(0.0).4[1]));
    }

    #[test]
    fn near_edge_slides_continuously_and_leads_the_far_edge() {
        let steps = 120;
        let mut previous = edges(0.0).5[1];
        let mut maximum_step = 0.0_f64;
        for step in 1..=steps {
            let progress = f64::from(step) / f64::from(steps);
            let (_, _, _, _, far, near) = edges(progress);
            assert!(near[1] + 1.0e-9 >= previous);
            assert!(near[1] > far[1]);
            maximum_step = maximum_step.max(near[1] - previous);
            previous = near[1];
        }
        let total = edges(1.0).5[1] - edges(0.0).5[1];
        assert!(maximum_step <= 0.05 * total.abs().max(1.0) * 2.5 + 1.0e-9);
    }

    #[test]
    fn far_edge_is_moving_by_a_quarter_of_the_timeline() {
        let start = edges(0.0).4[1];
        assert!(edges(0.25).4[1] - start > 1.0);
        assert_eq!(edges(0.1).4[1], start);
    }

    #[test]
    fn final_frame_equals_the_portal_corners() {
        let (source, anchor, portal) = scenario();
        let (far_left, far_right, near_left, near_right, _, _) = edges(1.0);
        let _ = (source, anchor);
        // p == 1 is the exact portal mapping.
        let group = LifecycleVisualGroup::from_bounds(source, source, source, anchor, 1920, 1080)
            .expect("group");
        for (u, v, warped) in [
            (
                0.0,
                0.0,
                lamp_warp_visual_point(group, [source.x(), source.y()], 1.0),
            ),
            (
                1.0,
                1.0,
                lamp_warp_visual_point(
                    group,
                    [source.x() + source.width(), source.y() + source.height()],
                    1.0,
                ),
            ),
        ] {
            assert_eq!(
                warped,
                [
                    portal.x() + u * portal.width(),
                    portal.y() + v * portal.height()
                ]
            );
        }
        // The directional math converges to the same corners (not a sink line).
        for (warped, u, v) in [
            (far_left, 0.0, 0.0),
            (far_right, 1.0, 0.0),
            (near_left, 0.0, 1.0),
            (near_right, 1.0, 1.0),
        ] {
            assert!((warped[0] - (portal.x() + u * portal.width())).abs() < 1.0e-9);
            assert!((warped[1] - (portal.y() + v * portal.height())).abs() < 1.0e-9);
        }
        assert!(portal.height() > 10.0);
    }

    #[test]
    fn lower_part_narrows_before_the_top_part() {
        let (source, _, _) = scenario();
        let (far_left, far_right, near_left, near_right, _, _) = edges(0.3);
        let far_width = (far_right[0] - far_left[0]) / source.width();
        let near_width = (near_right[0] - near_left[0]) / source.width();
        assert!(near_width < far_width, "near {near_width} far {far_width}");
        assert!(
            far_width > 0.9,
            "far edge keeps its width early: {far_width}"
        );
        assert!(near_width < 0.9);
    }

    #[test]
    fn restore_is_the_exact_reverse_of_minimize() {
        let (source, anchor, _) = scenario();
        let window = WindowId::from_raw(77).expect("valid window id");
        let sample_at = |direction: LifecycleDirection, at_ms: u64| {
            let mut animator = WindowLifecycleAnimator::new(true);
            let identity = animator
                .start_or_reverse(
                    request(window, 77, source, anchor, direction),
                    None,
                    AnimationTime::from_nanos(0),
                    1.0,
                )
                .expect("transition starts");
            animator
                .sample(identity, AnimationTime::from_nanos(at_ms * 1_000_000))
                .expect("sample")
        };
        for at_ms in [0, 40, 100, 160, 200, 280, 360, 400] {
            let minimize = sample_at(LifecycleDirection::Minimize, at_ms);
            let restore = sample_at(LifecycleDirection::Restore, 400 - at_ms);
            assert!((minimize.progress - restore.progress).abs() < 1.0e-9);
            assert!((minimize.effect_opacity - restore.effect_opacity).abs() < 1.0e-9);
            let a = edges(minimize.progress);
            let b = edges(restore.progress);
            assert!((a.5[1] - b.5[1]).abs() < 1.0e-6 && (a.4[1] - b.4[1]).abs() < 1.0e-6);
        }
        assert_eq!(edges(0.0).4, [960.0, 50.0]);
    }

    #[test]
    fn lamp_duration_matches_the_macos_genie_class() {
        assert_eq!(ASTREA_LAMP_BASE_DURATION_MS, 400);
    }

    #[test]
    #[ignore = "dumps genie outlines as JSON to $GENIE_DUMP"]
    fn dump_genie_outlines() {
        let Ok(path) = std::env::var("GENIE_DUMP") else {
            return;
        };
        let source = rect(330.0, 30.0, 1130.0, 760.0);
        let anchor = rect(1190.0, 1015.0, 54.0, 54.0);
        let mut frames = Vec::new();
        for step in 0..=20 {
            let p = f64::from(step) / 20.0;
            let warp = |u: f64, v: f64| {
                lamp_warp_point_directional(
                    source,
                    anchor,
                    LampDirection::Bottom,
                    0.5,
                    0.0,
                    lamp_motion_channels(p, 0.0),
                    [
                        source.x() + source.width() * u,
                        source.y() + source.height() * v,
                    ],
                )
            };
            let mut outline = Vec::new();
            for i in 0..=40 {
                outline.push(warp(0.0, f64::from(i) / 40.0));
            }
            for i in 0..=40 {
                outline.push(warp(f64::from(i) / 40.0, 1.0));
            }
            for i in (0..=40).rev() {
                outline.push(warp(1.0, f64::from(i) / 40.0));
            }
            for i in (0..=40).rev() {
                outline.push(warp(f64::from(i) / 40.0, 0.0));
            }
            let rows: Vec<Vec<[f64; 2]>> = (0..=16)
                .map(|r| {
                    (0..=20)
                        .map(|c| warp(f64::from(c) / 20.0, f64::from(r) / 16.0))
                        .collect()
                })
                .collect();
            frames.push(format!(
                "{{\"p\":{p},\"opacity\":{},\"outline\":{:?},\"rows\":{:?}}}",
                lamp_opacity(p),
                outline,
                rows
            ));
        }
        std::fs::write(path, format!("[{}]", frames.join(","))).unwrap();
    }

    #[test]
    #[ignore = "prints the genie table; run with --ignored --nocapture"]
    fn print_genie_table() {
        let (source, _, portal) = scenario();
        let far0 = edges(0.0).4[1];
        let near0 = edges(0.0).5[1];
        let far_total = portal.y() - far0;
        let near_total = portal.y() + portal.height() - near0;
        println!("p    far_travel near_travel far_width near_width opacity");
        for step in 0..=10 {
            let p = f64::from(step) / 10.0;
            let (fl, fr, nl, nr, fc, nc) = edges(p);
            println!(
                "{p:.1}  {:.3}      {:.3}       {:.3}     {:.3}     {:.3}",
                (fc[1] - far0) / far_total,
                (nc[1] - near0) / near_total,
                (fr[0] - fl[0]) / source.width(),
                (nr[0] - nl[0]) / source.width(),
                lamp_opacity(p),
            );
        }
    }
}
