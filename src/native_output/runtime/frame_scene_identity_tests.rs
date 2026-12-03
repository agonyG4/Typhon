use super::frame::ResolvedNativeFrameScene;
use super::frame_scene_identity::{
    filter_surface_scene_nodes, filter_surface_scene_nodes_with_owners,
};
use super::scene_history::{NativeFrameSceneSnapshot, NativeSceneHistory};
use super::*;
use oblivion_one::compositor::{
    AnimationTime, DecorationSceneSnapshot, PresentationFrameSnapshot, RenderableSurfaceDamage,
    SceneNodeId, SurfaceCommitSequence, SurfaceOpaqueRegion, SurfacePlacement,
    SurfaceRenderBackend,
};
use oblivion_one::core::OutputId;
use oblivion_one::presentation_animation::{
    PresentationGroupOpacity, PresentationOpacity, PresentationOpacityTransitionEvidence,
    PresentationRevisionId, PresentationSampleTimeSource, PresentationSceneSample,
    PresentationTransactionId,
};
use oblivion_one::render_backend::buffer::{BufferIdAllocator, BufferSize, CommittedSurfaceBuffer};
use oblivion_one::window_lifecycle_animation::LifecycleFrameSnapshot;
use std::num::NonZeroU64;
use wayland_server::protocol::wl_output;

fn node(raw: u64) -> SceneNodeId {
    SceneNodeId::from_raw(raw).expect("test scene node id")
}

fn surface(surface_id: u32, width: u32, height: u32) -> RenderableSurface {
    let buffer_id = BufferIdAllocator::default()
        .allocate()
        .expect("test buffer identity");
    RenderableSurface {
        alpha_multiplier: u32::MAX,
        surface_id,
        x: 0,
        y: 0,
        width,
        height,
        placement: SurfacePlacement::root_at(0, 0),
        render_backend: SurfaceRenderBackend::NativeWayland,
        render_placement: None,
        visual_clip: None,
        render_target_size: None,
        content_uv_extent: None,
        generation: 1,
        commit_sequence: SurfaceCommitSequence::initial(),
        buffer: CommittedSurfaceBuffer::shm_snapshot(
            buffer_id,
            BufferSize::new(width, height).expect("test surface size"),
            vec![0; width as usize * height as usize],
        ),
        viewport_source: None,
        viewport_destination: None,
        buffer_scale: 1,
        buffer_transform: wl_output::Transform::Normal,
        opaque_region: SurfaceOpaqueRegion::None,
        damage: RenderableSurfaceDamage::Full,
    }
}

fn frame_snapshot(
    frame_id: u64,
    surface_id: u32,
    scene_node_id: SceneNodeId,
) -> NativeFrameSceneSnapshot {
    let surface = surface(surface_id, 32, 32);
    let output_id = OutputId::from_raw(1).expect("test output id");
    NativeFrameSceneSnapshot {
        output_id,
        frame_id,
        render_generation: frame_id,
        scene: NativeSceneSnapshot::from_surfaces_with_scene_nodes(
            std::slice::from_ref(&surface),
            std::slice::from_ref(&scene_node_id),
            Vec::new(),
            &[],
        ),
        cursor_damage: NativeCursorDamageBounds::default(),
        presentation: PresentationFrameSnapshot::empty_for_output(output_id),
        lifecycle: LifecycleFrameSnapshot::default(),
        canonical_scene_evidence: None,
        window_exit_evidence: Vec::new(),
    }
}

fn frame_snapshot_with_opacity(
    frame_id: u64,
    root_surface_id: u32,
    scene_node_id: SceneNodeId,
    opacity: PresentationOpacity,
    transaction_id: PresentationTransactionId,
    revision_id: PresentationRevisionId,
) -> NativeFrameSceneSnapshot {
    let mut snapshot = frame_snapshot(frame_id, root_surface_id, scene_node_id);
    let mut sample = PresentationSceneSample::empty_for_output(
        snapshot.output_id,
        AnimationTime::from_nanos(frame_id),
        PresentationSampleTimeSource::ZeroFallback,
    );
    sample
        .opacities
        .push(PresentationGroupOpacity::with_scene_node(
            scene_node_id,
            root_surface_id,
            opacity,
            Some(PresentationOpacityTransitionEvidence {
                transaction_id,
                revision_id,
                mathematically_settled: false,
            }),
        ));
    snapshot.presentation = PresentationFrameSnapshot::from_sample(&sample);
    snapshot
}

#[test]
fn filtering_active_surfaces_keeps_scene_node_identity_paired() {
    let surfaces = vec![surface(901, 10, 10), surface(902, 20, 20)];
    let (surfaces, nodes) = filter_surface_scene_nodes(
        std::borrow::Cow::Owned(surfaces),
        std::borrow::Cow::Owned(vec![node(7), node(8)]),
        |surface| surface.surface_id == 902,
    );

    assert_eq!(
        surfaces
            .iter()
            .map(|surface| surface.surface_id)
            .collect::<Vec<_>>(),
        [902]
    );
    assert_eq!(nodes.as_ref(), &[node(8)]);
}

#[test]
fn surface_identity_projections_reject_misaligned_slices_in_all_profiles() {
    let two_surfaces = || vec![surface(905, 10, 10), surface(906, 20, 20)];
    let scene_nodes = vec![node(17), node(18)];
    let owner_roots = vec![905, 906];

    let surfaces_without_owners = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        filter_surface_scene_nodes(
            std::borrow::Cow::Owned(two_surfaces()),
            std::borrow::Cow::Owned(vec![node(17)]),
            |_| true,
        )
    }));
    assert!(surfaces_without_owners.is_err());

    let missing_scene_node = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        filter_surface_scene_nodes_with_owners(
            std::borrow::Cow::Owned(two_surfaces()),
            std::borrow::Cow::Owned(vec![node(17)]),
            std::borrow::Cow::Owned(owner_roots.clone()),
            |_| true,
        )
    }));
    assert!(missing_scene_node.is_err());

    let missing_owner = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        filter_surface_scene_nodes_with_owners(
            std::borrow::Cow::Owned(two_surfaces()),
            std::borrow::Cow::Owned(scene_nodes),
            std::borrow::Cow::Owned(vec![905]),
            |_| true,
        )
    }));
    assert!(missing_owner.is_err());
}

#[test]
fn resolved_frame_freezes_the_active_scene_node_projection() {
    let socket_name = format!("typhon-frame-scene-identity-{}", std::process::id());
    let mut server = OwnCompositorServer::bind_cpu_composition(&socket_name)
        .expect("bind compositor for frame identity regression");
    server.install_native_frame_test_scene(
        vec![surface(903, 32, 32)],
        &[(903, WindowId::from_raw(17).expect("test window id"))],
        None,
    );
    let expected = server.active_scene_surface_scene_nodes_in_order().to_vec();
    let resolved = ResolvedNativeFrameScene::from_server_at(&server, AnimationTime::from_nanos(0));

    assert_eq!(
        resolved.surfaces.len(),
        resolved.surface_scene_node_ids.len()
    );
    assert_eq!(
        resolved.surface_scene_node_ids.as_ref(),
        expected.as_slice()
    );
    assert_eq!(
        resolved
            .snapshot
            .surfaces
            .iter()
            .map(|surface| surface.scene_node_id)
            .collect::<Vec<_>>(),
        expected
    );

    let owned = resolved.into_owned();
    assert_eq!(owned.surface_scene_node_ids.as_ref(), expected.as_slice());
}

#[test]
fn direct_scanout_snapshot_retains_resolved_scene_node_identity() {
    let socket_name = format!("typhon-direct-scene-identity-{}", std::process::id());
    let mut server = OwnCompositorServer::bind_cpu_composition(&socket_name)
        .expect("bind compositor for direct-scanout identity regression");
    server.install_native_frame_test_scene(
        vec![surface(911, 32, 32)],
        &[(911, WindowId::from_raw(19).expect("test window id"))],
        None,
    );
    let resolved = ResolvedNativeFrameScene::from_server_at(&server, AnimationTime::from_nanos(0));
    let direct_snapshot = resolved.snapshot_owned();

    assert_eq!(direct_snapshot.surfaces.len(), 1);
    assert_eq!(
        direct_snapshot.surfaces[0].scene_node_id,
        resolved.surface_scene_node_ids[0]
    );
}

#[test]
fn scene_node_identity_is_evidence_not_pixel_signature() {
    let rendered = surface(904, 32, 32);
    let first = NativeSceneSnapshot::from_surfaces_with_scene_nodes(
        std::slice::from_ref(&rendered),
        &[node(11)],
        Vec::new(),
        &[],
    );
    let second = NativeSceneSnapshot::from_surfaces_with_scene_nodes(
        std::slice::from_ref(&rendered),
        &[node(12)],
        Vec::new(),
        &[],
    );

    assert_eq!(first.identity_signature(), second.identity_signature());
    assert_ne!(
        first.surfaces[0].scene_node_id,
        second.surfaces[0].scene_node_id
    );
}

#[test]
fn scene_node_identity_does_not_create_visual_damage() {
    let rendered = surface(907, 32, 32);
    let first = NativeSceneSnapshot::from_surfaces_with_scene_nodes(
        std::slice::from_ref(&rendered),
        &[node(41)],
        Vec::new(),
        &[],
    );
    let second = NativeSceneSnapshot::from_surfaces_with_scene_nodes(
        std::slice::from_ref(&rendered),
        &[node(42)],
        Vec::new(),
        &[],
    );
    let cursor = NativeClientCursorDamageState {
        surface_id: 908,
        scene_node_id: node(43),
        generation: 1,
        hotspot_x: 0,
        hotspot_y: 0,
        rect: None,
    };
    let mut cursor_with_other_node = cursor;
    cursor_with_other_node.scene_node_id = node(44);

    let damage = native_output_damage_for_scene_snapshots(
        64,
        64,
        &first,
        &second,
        NativeCursorDamageBounds {
            previous_client: Some(cursor),
            client: Some(cursor_with_other_node),
            ..NativeCursorDamageBounds::default()
        },
    );
    assert_eq!(damage.summary().kind, NativeDamageKind::Empty);
}

#[test]
fn only_physical_promotion_replaces_presented_scene_node_evidence() {
    let first_node = node(21);
    let second_node = node(22);
    let mut history = NativeSceneHistory::new(frame_snapshot(1, 901, first_node));

    assert_eq!(
        history.presented_scene_node_for_surface(901),
        Some(first_node),
    );
    history.replace_ready(frame_snapshot(2, 901, second_node));
    assert_eq!(
        history.presented_scene_node_for_surface(901),
        Some(first_node),
    );
    assert!(history.queue_submission(77));
    assert_eq!(
        history.submitted_scene_node_for_surface(77, 901),
        Some(second_node),
    );
    assert_eq!(
        history.presented_scene_node_for_surface(901),
        Some(first_node),
    );
    assert!(history.promote_pageflip(77));
    assert_eq!(
        history.presented_scene_node_for_surface(901),
        Some(second_node),
    );
}

#[test]
fn submitted_opacity_history_preserves_old_backing_evidence() {
    let scene_node_id = node(61);
    let transaction_id = PresentationTransactionId::new(
        NonZeroU64::new(17).expect("nonzero presentation transaction"),
    );
    let revision_id =
        PresentationRevisionId::new(NonZeroU64::new(29).expect("nonzero presentation revision"));
    let frame_a = frame_snapshot_with_opacity(
        1,
        1001,
        scene_node_id,
        PresentationOpacity::new(0.25).expect("frame A opacity"),
        transaction_id,
        revision_id,
    );
    let frame_b = frame_snapshot_with_opacity(
        2,
        1002,
        scene_node_id,
        PresentationOpacity::new(0.75).expect("frame B opacity"),
        transaction_id,
        revision_id,
    );
    let expected_a = frame_a.presentation.clone();
    let expected_b = frame_b.presentation.clone();
    let mut history = NativeSceneHistory::new(frame_snapshot(0, 1000, scene_node_id));

    assert!(history.replace_ready(frame_a));
    assert!(history.queue_submission(41));
    assert!(history.replace_ready(frame_b));
    assert!(history.queue_submission(42));

    assert!(history.promote_pageflip(41));
    let presented_a = history
        .presented_presentation_if_any()
        .expect("frame A presentation");
    assert_eq!(presented_a, &expected_a);
    let opacity_a = presented_a
        .opacities
        .iter()
        .find(|opacity| opacity.scene_node_id == scene_node_id)
        .expect("frame A opacity evidence");
    assert_eq!(opacity_a.root_surface_id, 1001);
    assert_eq!(opacity_a.opacity, PresentationOpacity::new(0.25).unwrap());
    let transition_a = opacity_a.transition.expect("frame A transition evidence");
    assert_eq!(transition_a.transaction_id, transaction_id);
    assert_eq!(transition_a.revision_id, revision_id);

    assert!(history.promote_pageflip(42));
    let presented_b = history
        .presented_presentation_if_any()
        .expect("frame B presentation");
    assert_eq!(presented_b, &expected_b);
    let opacity_b = presented_b
        .opacities
        .iter()
        .find(|opacity| opacity.scene_node_id == scene_node_id)
        .expect("frame B opacity evidence");
    assert_eq!(opacity_b.root_surface_id, 1002);
    assert_eq!(opacity_b.opacity, PresentationOpacity::new(0.75).unwrap());
    let transition_b = opacity_b.transition.expect("frame B transition evidence");
    assert_eq!(transition_b.transaction_id, transaction_id);
    assert_eq!(transition_b.revision_id, revision_id);
}

#[test]
fn discarded_or_wrong_pageflip_evidence_never_becomes_presented() {
    let first_node = node(51);
    let second_node = node(52);
    let mut history = NativeSceneHistory::new(frame_snapshot(1, 909, first_node));

    history.replace_ready(frame_snapshot(2, 909, second_node));
    history.discard_ready();
    assert_eq!(
        history.presented_scene_node_for_surface(909),
        Some(first_node)
    );

    history.replace_ready(frame_snapshot(2, 909, second_node));
    assert!(history.queue_submission(88));
    assert!(!history.promote_pageflip(89));
    assert_eq!(
        history.presented_scene_node_for_surface(909),
        Some(first_node)
    );
    assert!(history.discard_submission(88));
    assert_eq!(
        history.presented_scene_node_for_surface(909),
        Some(first_node)
    );
}

#[test]
fn physical_helpers_expose_decoration_and_cursor_scene_nodes() {
    let window_id = WindowId::from_raw(23).expect("test window id");
    let decoration_node = node(31);
    let cursor_node = node(32);
    let surface = surface(905, 32, 32);
    let decoration = DecorationSceneSnapshot::from_bounds_with_scene_node(
        decoration_node,
        window_id,
        surface.surface_id,
        0,
        0,
        32,
        32,
        1,
    );
    let cursor = NativeClientCursorDamageState {
        surface_id: 906,
        scene_node_id: cursor_node,
        generation: 1,
        hotspot_x: 0,
        hotspot_y: 0,
        rect: None,
    };
    let output_id = OutputId::from_raw(1).expect("test output id");
    let snapshot = NativeFrameSceneSnapshot {
        output_id,
        frame_id: 1,
        render_generation: 1,
        scene: NativeSceneSnapshot::from_surfaces_with_scene_nodes(
            std::slice::from_ref(&surface),
            &[node(33)],
            vec![decoration],
            &[],
        ),
        cursor_damage: NativeCursorDamageBounds {
            client: Some(cursor),
            ..NativeCursorDamageBounds::default()
        },
        presentation: PresentationFrameSnapshot::empty_for_output(output_id),
        lifecycle: LifecycleFrameSnapshot::default(),
        canonical_scene_evidence: None,
        window_exit_evidence: Vec::new(),
    };
    let history = NativeSceneHistory::new(snapshot);

    assert_eq!(
        history.presented_decoration_scene_node(window_id),
        Some(decoration_node)
    );
    assert_eq!(
        history.presented_client_cursor_scene_node(),
        Some(cursor_node)
    );
}

#[test]
fn background_occlusion_memo_reuses_cover_for_content_changes_and_invalidates_opacity() {
    let mut surfaces = vec![surface(1, 100, 100), surface(2, 60, 60)];
    surfaces[0].placement = SurfacePlacement::absolute_root_at(0, 0);
    surfaces[1].placement = SurfacePlacement::absolute_root_at(20, 20);
    surfaces[1].opaque_region = SurfaceOpaqueRegion::Full;
    let freeze = |surfaces: &[RenderableSurface], translucent: &[u32]| {
        let mut scene = NativeSceneSnapshot::from_surfaces_with_scene_nodes_and_presentation_owners(
            surfaces,
            &[node(1), node(2)],
            &[1, 2],
            Vec::new(),
            &[],
        );
        scene.freeze_background_occlusion(surfaces, &[], translucent, &[], 100, 100);
        scene
    };
    let old = freeze(&surfaces, &[]);
    assert_eq!(
        old.background_occlusion.as_ref(),
        &[NativeDamageRect {
            x: 20,
            y: 20,
            width: 60,
            height: 60
        }]
    );
    surfaces[0].generation += 1;
    let changed = freeze(&surfaces, &[]);
    assert!(std::sync::Arc::ptr_eq(
        &old.background_occlusion,
        &changed.background_occlusion
    ));
    let translucent = freeze(&surfaces, &[2]);
    assert!(translucent.background_occlusion.is_empty());
    surfaces[1].opaque_region = SurfaceOpaqueRegion::None;
    let transparent = freeze(&surfaces, &[]);
    assert!(transparent.background_occlusion.is_empty());
}

#[test]
fn stacked_window_occlusion_is_ordered_and_independent_of_wallpaper() {
    let mut surfaces = vec![surface(1, 40, 40), surface(2, 60, 60), surface(3, 80, 80)];
    for s in &mut surfaces {
        s.placement = SurfacePlacement::absolute_root_at(10, 10);
        s.opaque_region = SurfaceOpaqueRegion::Full;
    }
    let freeze = |surfaces: &[RenderableSurface], translucent: &[u32]| {
        let mut scene = NativeSceneSnapshot::from_surfaces_with_scene_nodes_and_presentation_owners(
            surfaces,
            &[node(1), node(2), node(3)],
            &[1, 2, 3],
            Vec::new(),
            &[],
        );
        scene.freeze_background_occlusion(surfaces, &[], translucent, &[], 100, 100);
        scene
    };
    let old = freeze(&surfaces, &[]);
    assert!(old.background_occlusion.is_empty());
    assert_eq!(old.surface_occlusion.len(), 2);
    assert_eq!(old.occluded_surface_ids.as_ref(), &[1, 2]);
    assert_eq!(old.surface_occlusion[0].0, 1);
    assert_eq!(old.surface_occlusion[1].0, 2);
    assert_eq!(
        old.surface_occlusion[1].1.as_ref(),
        &[NativeDamageRect {
            x: 10,
            y: 10,
            width: 60,
            height: 60,
        }]
    );
    surfaces[1].generation += 1;
    let changed = freeze(&surfaces, &[]);
    assert!(std::sync::Arc::ptr_eq(
        &old.surface_occlusion,
        &changed.surface_occlusion
    ));
    assert!(std::sync::Arc::ptr_eq(
        &old.occluded_surface_ids,
        &changed.occluded_surface_ids
    ));
    let translucent = freeze(&surfaces, &[3]);
    assert!(!translucent.occluded_surface_ids.contains(&2));
    assert!(translucent.surface_occlusion.iter().all(|(id, _)| *id != 2));
}

#[test]
fn full_output_bottom_application_is_in_general_occlusion_certificate() {
    let mut surfaces = vec![surface(1, 100, 100), surface(2, 100, 100)];
    for surface in &mut surfaces {
        surface.placement = SurfacePlacement::absolute_root_at(0, 0);
        surface.opaque_region = SurfaceOpaqueRegion::Full;
    }
    let mut scene = NativeSceneSnapshot::from_surfaces_with_scene_nodes_and_presentation_owners(
        &surfaces,
        &[node(1), node(2)],
        &[1, 2],
        Vec::new(),
        &[],
    );
    scene.freeze_background_occlusion(&surfaces, &[], &[], &[], 100, 100);
    assert_eq!(scene.occluded_surface_ids.as_ref(), &[1]);
    let mut same_owner =
        NativeSceneSnapshot::from_surfaces_with_scene_nodes_and_presentation_owners(
            &surfaces,
            &[node(1), node(2)],
            &[1, 1],
            Vec::new(),
            &[],
        );
    same_owner.freeze_background_occlusion(&surfaces, &[], &[], &[], 100, 100);
    assert!(same_owner.occluded_surface_ids.is_empty());
}

#[test]
fn scheduling_occlusion_respects_exact_backdrop_order_without_changing_damage() {
    use oblivion_one::compositor::EffectAnchorScope;
    use oblivion_one::effects::{EffectFootprint, EffectInstanceId, EffectRect, EffectRegion};
    let mut surfaces = vec![
        surface(1, 20, 20),
        surface(2, 20, 20),
        surface(3, 80, 80),
        surface(4, 20, 20),
    ];
    for surface in &mut surfaces {
        surface.placement = SurfacePlacement::absolute_root_at(10, 10);
    }
    surfaces[2].opaque_region = SurfaceOpaqueRegion::Full;
    let id = EffectInstanceId::new(1).unwrap();
    let freeze = |anchor, exact: bool| {
        let mut scene = NativeSceneSnapshot::from_surfaces_with_scene_nodes_and_presentation_owners(
            &surfaces,
            &[node(1), node(2), node(3), node(4)],
            &[1, 2, 3, 4],
            Vec::new(),
            &[],
        );
        scene.physical_effect_damage.instances.push(
            crate::native_output::output::NativeEffectDamageInstanceSnapshot {
                instance_id: id,
                backdrop_anchor: Some((anchor, EffectAnchorScope::Surface)),
                region: EffectRegion::from_rect(EffectRect::new(10, 10, 20, 20).unwrap()),
                aggregate_footprint: EffectFootprint::symmetric(2),
            },
        );
        let exact_ids = [id];
        scene.freeze_background_occlusion(
            &surfaces,
            &[],
            &[],
            if exact { &exact_ids[..] } else { &[] },
            100,
            100,
        );
        scene
    };
    // The target (2) is not sampled by an effect below it or by a later
    // exact effect that samples the opaque cover (3).
    let below = freeze(1, true);
    assert!(below.occluded_surface_ids.contains(&2));
    assert!(below.surface_occlusion.iter().all(|(id, _)| *id != 2));
    let above = freeze(4, true);
    assert!(above.occluded_surface_ids.contains(&2));
    // Before the cover, the effect can still sample the target.
    assert!(!freeze(3, true).occluded_surface_ids.contains(&2));
    // Shared/unknown prefix: preserve the previous conservative result.
    assert!(!freeze(4, false).occluded_surface_ids.contains(&2));
}
