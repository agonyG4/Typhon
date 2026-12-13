use super::*;
use crate::compositor::DecorationRenderInstance;
use crate::compositor::PresentationRetainedVisualPayloadId;
use crate::compositor::decoration::types::DecorationPreference;
use crate::presentation_animation::{
    PresentationRetainedVisualIdentity, PresentationRetainedVisualKind,
    PresentationTransactionMemberKind,
};
use crate::render_backend::buffer::{BufferIdAllocator, BufferSize, CommittedSurfaceBuffer};
use crate::window_lifecycle_animation::{
    LifecycleDirection, LifecycleEffectKind, LifecycleFrameSample, LifecycleFrameSnapshot,
    LifecycleMotionRequest, LifecycleRenderEvidence, LifecycleRenderEvidenceEntry,
    LifecycleRenderFallbackEntry, LifecycleRenderFallbackReason, LifecycleSceneSample,
    LifecycleVisualGroup, LifecycleVisualSource, LifecycleVisualSourceKind, LifecycleWindowSample,
    ResolvedLifecycleTarget,
};

fn lifecycle_window_sample(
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

fn lifecycle_decoration(
    window_id: WindowId,
    root_surface_id: u32,
    visual_signature: u8,
) -> DecorationRenderInstance {
    DecorationRenderInstance::test_solid(
        window_id,
        root_surface_id,
        0,
        0,
        832,
        640,
        [visual_signature, 0, 0, 255],
    )
}

fn visual_group(visual_rect: PresentationRect) -> LifecycleVisualGroup {
    LifecycleVisualGroup::from_bounds(
        rect(400.0, 100.0, 800.0, 600.0),
        visual_rect,
        rect(200.0, 160.0, 960.0, 720.0),
        rect(1500.0, 500.0, 64.0, 64.0),
        1920,
        1080,
    )
    .expect("valid test visual group")
}

fn ssd_test_surface(surface_id: u32) -> RenderableSurface {
    let buffer_id = BufferIdAllocator::default()
        .allocate()
        .expect("test buffer identity");
    RenderableSurface {
        alpha_multiplier: u32::MAX,
        surface_id,
        x: 0,
        y: 0,
        width: 300,
        height: 200,
        placement: SurfacePlacement::root(),
        render_backend: SurfaceRenderBackend::NativeWayland,
        render_placement: None,
        visual_clip: None,
        render_target_size: None,
        content_uv_extent: None,
        generation: 1,
        commit_sequence: SurfaceCommitSequence::initial(),
        buffer: CommittedSurfaceBuffer::shm_snapshot(
            buffer_id,
            BufferSize::new(300, 200).expect("test buffer size"),
            vec![0xff12_3456; 300 * 200],
        ),
        viewport_source: None,
        viewport_destination: None,
        buffer_scale: 1,
        buffer_transform: wayland_server::protocol::wl_output::Transform::Normal,
        damage: RenderableSurfaceDamage::Full,
    }
}

fn ssd_test_state(surface_id: u32) -> (CompositorState, WindowId) {
    let mut state = CompositorState::new(None);
    let window_id = state.allocate_window_id().expect("test window id");
    state
        .insert_desktop_window(DesktopWindow::new_xdg(window_id, surface_id))
        .expect("test XDG window");
    let mut decoration_state = WindowDecorationState::new();
    decoration_state.set_preference(DecorationPreference::ServerSide);
    decoration_state.apply_configured_mode(DecorationMode::ServerSide);
    state
        .xdg_decoration_states
        .insert(surface_id, decoration_state);
    state.append_renderable_surface(ssd_test_surface(surface_id));
    state.surface_presentation_generations.insert(surface_id, 1);
    state.rebuild_active_scene_view();
    (state, window_id)
}

fn append_ssd_test_window(state: &mut CompositorState, surface_id: u32) -> WindowId {
    let window_id = state.allocate_window_id().expect("test window id");
    state
        .insert_desktop_window(DesktopWindow::new_xdg(window_id, surface_id))
        .expect("test XDG window");
    state.append_renderable_surface(ssd_test_surface(surface_id));
    state.surface_presentation_generations.insert(surface_id, 1);
    state.rebuild_active_scene_view();
    window_id
}

fn start_test_lifecycle(
    state: &mut CompositorState,
    window_id: WindowId,
    root_surface_id: u32,
    effect: LifecycleEffectKind,
) {
    let group = visual_group(rect(384.0, 60.0, 832.0, 640.0));
    let mut request = lifecycle_request_with_group(
        &mut state.presentation_animator,
        &mut state.retained_lifecycle_payloads,
        window_id,
        root_surface_id,
        group,
        LifecycleDirection::Minimize,
    );
    request.effect = effect;
    state
        .window_lifecycle_animator
        .start_or_reverse(request, None, AnimationTime::from_nanos(0), 1.0)
        .expect("test lifecycle animation starts");
}

fn lifecycle_decoration_signature(
    state: &CompositorState,
    root_surface_id: u32,
    surfaces: &[RenderableSurface],
    at: AnimationTime,
) -> Option<u64> {
    let sample = state.lifecycle_scene_sample_at(at);
    state
        .lifecycle_decoration_render_instances(&sample, surfaces)
        .into_iter()
        .find(|decoration| decoration.root_surface_id() == root_surface_id)
        .map(|decoration| decoration.scene_snapshot().visual_signature())
}

fn settle_lifecycle_transition(state: &mut CompositorState, window_id: WindowId) {
    let now = AnimationTime::monotonic_now().expect("monotonic test time");
    let scene_node_id =
        crate::core::SceneNodeId::from_raw(window_id.get()).expect("test SceneNodeId");
    let identity = active_lifecycle_identity(state, scene_node_id);
    let active = state
        .window_lifecycle_animator
        .sample(identity, now)
        .expect("active lifecycle transition");
    let payload = state
        .retained_lifecycle_payloads
        .get_exact(identity)
        .expect("active retained lifecycle payload");
    assert!(
        state
            .window_lifecycle_animator
            .snap_to_endpoint(active.presentation_identity, now,)
    );
    let sample = state.lifecycle_scene_sample_at(now);
    let evidence = LifecycleRenderEvidence::from_consumed([LifecycleRenderEvidenceEntry {
        window_id,
        root_surface_id: payload.root_surface_id,
        presentation_identity: active.presentation_identity,
        payload_id: payload.payload_id,
    }]);
    let snapshot = LifecycleFrameSnapshot::qualified_from_sample(&sample, &evidence);
    state.publish_presented_lifecycle(1, &snapshot);
}

fn active_lifecycle_identity(
    state: &CompositorState,
    scene_node_id: crate::core::SceneNodeId,
) -> PresentationRetainedVisualIdentity {
    state
        .presentation_animator
        .active_retained_visual(
            scene_node_id,
            PresentationRetainedVisualKind::WindowLifecycle,
        )
        .expect("active Presentation lifecycle owner")
}

fn painter_ordered_windows(sample: &LifecycleSceneSample) -> Vec<WindowId> {
    let mut windows = sample
        .samples
        .iter()
        .map(|sample| (sample.painter_order, sample.window_id))
        .collect::<Vec<_>>();
    windows.sort_by_key(|(painter_order, _)| *painter_order);
    windows
        .into_iter()
        .map(|(_, window_id)| window_id)
        .collect()
}

#[test]
fn lifecycle_scene_sample_orders_lamp_windows_by_compositor_stack() {
    let (mut state, lower_identity_window) = ssd_test_state(590);
    let higher_identity_window = append_ssd_test_window(&mut state, 591);
    start_test_lifecycle(
        &mut state,
        lower_identity_window,
        590,
        LifecycleEffectKind::Lamp,
    );
    start_test_lifecycle(
        &mut state,
        higher_identity_window,
        591,
        LifecycleEffectKind::Lamp,
    );
    state.window_stacking = vec![higher_identity_window, lower_identity_window];

    let sample = state.lifecycle_scene_sample_at(AnimationTime::from_nanos(0));

    assert_eq!(
        painter_ordered_windows(&sample),
        vec![higher_identity_window, lower_identity_window],
        "Lamp lifecycle windows use compositor stack order instead of retained identity order"
    );
}

#[test]
fn lifecycle_scene_sample_orders_squash_windows_by_compositor_stack() {
    let (mut state, lower_identity_window) = ssd_test_state(592);
    let higher_identity_window = append_ssd_test_window(&mut state, 593);
    start_test_lifecycle(
        &mut state,
        lower_identity_window,
        592,
        LifecycleEffectKind::Squash,
    );
    start_test_lifecycle(
        &mut state,
        higher_identity_window,
        593,
        LifecycleEffectKind::Squash,
    );
    state.window_stacking = vec![higher_identity_window, lower_identity_window];

    let sample = state.lifecycle_scene_sample_at(AnimationTime::from_nanos(0));

    assert_eq!(
        painter_ordered_windows(&sample),
        vec![higher_identity_window, lower_identity_window],
        "Squash lifecycle windows use compositor stack order instead of retained identity order"
    );
}

#[test]
fn lifecycle_scene_sample_reorders_active_payloads_without_replacing_them() {
    let (mut state, first_window) = ssd_test_state(594);
    let second_window = append_ssd_test_window(&mut state, 595);
    start_test_lifecycle(&mut state, first_window, 594, LifecycleEffectKind::Lamp);
    start_test_lifecycle(&mut state, second_window, 595, LifecycleEffectKind::Squash);

    let before = state.lifecycle_scene_sample_at(AnimationTime::from_nanos(0));
    assert_eq!(
        painter_ordered_windows(&before),
        vec![first_window, second_window],
        "initial painter metadata follows the current stack"
    );
    let retained_before = before
        .samples
        .iter()
        .map(|sample| {
            (
                sample.window_id,
                sample.presentation_identity,
                sample.payload_id,
                sample.painter_order,
                std::sync::Arc::clone(
                    state
                        .retained_lifecycle_payloads
                        .get_exact(sample.presentation_identity)
                        .expect("active lifecycle payload"),
                ),
            )
        })
        .collect::<Vec<_>>();
    state.window_stacking = vec![second_window, first_window];

    let after = state.lifecycle_scene_sample_at(AnimationTime::from_nanos(1));

    assert_eq!(
        painter_ordered_windows(&after),
        vec![second_window, first_window],
        "the next sample reflects the current stack while both animations remain active"
    );
    for (window_id, identity, payload_id, painter_order, payload) in retained_before {
        let reordered = after
            .samples
            .iter()
            .find(|sample| sample.window_id == window_id)
            .expect("active lifecycle sample remains present");
        assert_eq!(reordered.presentation_identity, identity);
        assert_eq!(reordered.payload_id, payload_id);
        assert_ne!(reordered.painter_order, painter_order);
        assert!(std::sync::Arc::ptr_eq(
            &payload,
            state
                .retained_lifecycle_payloads
                .get_exact(identity)
                .expect("same active payload remains retained")
        ));
    }
}

#[test]
fn lifecycle_scene_sample_uses_scene_band_and_layer_rank_before_stack_position() {
    let (mut state, overlay_window) = ssd_test_state(596);
    let tiled_window = append_ssd_test_window(&mut state, 597);
    let regular_workspace = crate::wm::WorkspaceId::new(1).expect("test workspace id");
    {
        let overlay = state
            .desktop_windows
            .get_mut(&overlay_window)
            .expect("overlay window");
        overlay.stack_layer = DesktopStackLayer::Popup;
        overlay.management = Some(crate::wm::WindowManagementState::new(
            crate::wm::WorkspaceLocation::Regular(regular_workspace),
        ));
        let tiled = state
            .desktop_windows
            .get_mut(&tiled_window)
            .expect("tiled window");
        tiled.stack_layer = DesktopStackLayer::Normal;
        tiled.management = Some(
            crate::wm::WindowManagementState::new(crate::wm::WorkspaceLocation::Regular(
                regular_workspace,
            ))
            .with_layout(crate::wm::LayoutMembership::Tiled),
        );
    }
    start_test_lifecycle(&mut state, overlay_window, 596, LifecycleEffectKind::Lamp);
    start_test_lifecycle(&mut state, tiled_window, 597, LifecycleEffectKind::Lamp);
    state.window_stacking = vec![overlay_window, tiled_window];

    let sample = state.lifecycle_scene_sample_at(AnimationTime::from_nanos(0));
    let mut expected_windows = sample
        .samples
        .iter()
        .map(|sample| {
            let stable_order = sample.window_id.get() as usize;
            let (scene_band, layer_rank, stack_position, stable_order) =
                state.renderable_root_stack_key(sample.root_surface_id, stable_order);
            assert_eq!(
                sample.painter_order,
                crate::window_lifecycle_animation::LifecyclePainterOrder {
                    scene_band,
                    layer_rank,
                    stack_position,
                    stable_order: stable_order as u64,
                },
                "lifecycle metadata is derived from the canonical scene key"
            );
            (sample.painter_order, sample.window_id)
        })
        .collect::<Vec<_>>();
    expected_windows.sort_by_key(|(key, _)| *key);

    assert_eq!(
        painter_ordered_windows(&sample),
        expected_windows
            .into_iter()
            .map(|(_, window_id)| window_id)
            .collect::<Vec<_>>(),
        "lifecycle ordering uses the same full scene/layer/stack key as canonical surfaces"
    );
    let popup = sample
        .samples
        .iter()
        .find(|sample| sample.window_id == overlay_window)
        .expect("popup sample");
    let tiled = sample
        .samples
        .iter()
        .find(|sample| sample.window_id == tiled_window)
        .expect("tiled sample");
    assert_ne!(
        popup.painter_order.scene_band,
        tiled.painter_order.scene_band
    );
    assert_ne!(
        popup.painter_order.layer_rank,
        tiled.painter_order.layer_rank
    );
    assert_eq!(
        painter_ordered_windows(&sample),
        vec![tiled_window, overlay_window],
        "the lower scene band and layer rank precede stack position"
    );
}

#[test]
fn restore_suppression_is_derived_from_the_authoritative_sample() {
    let (mut state, window_id) = ssd_test_state(390);
    let root_surface_id = 390;
    let group = visual_group(rect(384.0, 60.0, 832.0, 640.0));
    let request = lifecycle_request_with_group(
        &mut state.presentation_animator,
        &mut state.retained_lifecycle_payloads,
        window_id,
        root_surface_id,
        group,
        LifecycleDirection::Restore,
    );
    state
        .window_lifecycle_animator
        .start_or_reverse(request, None, AnimationTime::from_nanos(0), 1.0)
        .expect("restore motion installs without compositor sidecar bookkeeping");

    let sample = state.lifecycle_scene_sample_at(AnimationTime::from_nanos(0));
    assert!(sample.restore_suppresses_root(root_surface_id));
}

#[test]
fn restore_suppression_tracks_both_reversal_directions() {
    let (mut state, window_id) = ssd_test_state(391);
    state.lifecycle_animation_renderer_available = Some(true);
    let root_surface_id = 391;
    let group = visual_group(rect(384.0, 60.0, 832.0, 640.0));
    let topology_generation = state.interaction_topology_generation;
    let pointer_generation_before_restore = state.pointer_hit_generation;

    state.begin_lifecycle_restore(
        window_id,
        root_surface_id,
        Some(group),
        ResolvedEffectScene::default(),
        Vec::new(),
    );
    assert_eq!(
        state.pointer_hit_generation,
        pointer_generation_before_restore + 1
    );
    assert_eq!(state.interaction_topology_generation, topology_generation);
    let restore_to_minimize =
        state.lifecycle_scene_sample_at(AnimationTime::monotonic_now().expect("sample time"));
    assert!(restore_to_minimize.restore_suppresses_root(root_surface_id));
    let pointer_generation_before_minimize = state.pointer_hit_generation;
    state.begin_lifecycle_minimize(
        window_id,
        root_surface_id,
        Some(rect(384.0, 60.0, 832.0, 640.0)),
        Some(rect(384.0, 60.0, 832.0, 640.0)),
        Some(group),
        ResolvedEffectScene::default(),
        Vec::new(),
    );
    assert_eq!(
        state.pointer_hit_generation,
        pointer_generation_before_minimize + 1
    );
    assert_eq!(state.interaction_topology_generation, topology_generation);
    let minimize = state
        .lifecycle_scene_sample_at(AnimationTime::monotonic_now().expect("reversed sample time"));
    assert!(!minimize.restore_suppresses_root(root_surface_id));
    assert_eq!(minimize.samples[0].direction, LifecycleDirection::Minimize);

    let pointer_generation_before_second_restore = state.pointer_hit_generation;
    state.begin_lifecycle_restore(
        window_id,
        root_surface_id,
        Some(group),
        ResolvedEffectScene::default(),
        Vec::new(),
    );
    assert_eq!(
        state.pointer_hit_generation,
        pointer_generation_before_second_restore + 1
    );
    assert_eq!(state.interaction_topology_generation, topology_generation);
    let restore =
        state.lifecycle_scene_sample_at(AnimationTime::monotonic_now().expect("restored sample"));
    assert!(restore.restore_suppresses_root(root_surface_id));
    assert_eq!(restore.samples[0].direction, LifecycleDirection::Restore);
}

#[test]
fn cancelling_restore_after_renderer_loss_invalidates_pointer_hits_only() {
    let (mut state, window_id) = ssd_test_state(3_920);
    state.lifecycle_animation_renderer_available = Some(true);
    let root_surface_id = 3_920;
    let group = visual_group(rect(384.0, 60.0, 832.0, 640.0));

    state.begin_lifecycle_restore(
        window_id,
        root_surface_id,
        Some(group),
        ResolvedEffectScene::default(),
        Vec::new(),
    );
    assert!(state.lifecycle_root_restore_suppressed(root_surface_id));
    let pointer_generation = state.pointer_hit_generation;
    let topology_generation = state.interaction_topology_generation;

    state.set_lifecycle_animation_renderer_available(false);

    assert!(!state.lifecycle_root_restore_suppressed(root_surface_id));
    assert_eq!(state.pointer_hit_generation, pointer_generation + 1);
    assert_eq!(state.interaction_topology_generation, topology_generation);
}

#[test]
fn squash_reversal_transfers_the_exact_retained_payload_without_recapture() {
    let window_id = WindowId::from_raw(392).expect("window id");
    let mut state = CompositorState {
        output_size: OutputSize::new(100, 100),
        lifecycle_squash_renderer_available: Some(true),
        ..Default::default()
    };
    let source = rect(10.0, 10.0, 60.0, 60.0);
    let anchor = rect(20.0, 20.0, 20.0, 20.0);
    let mut minimize = lifecycle_request(
        &mut state.presentation_animator,
        &mut state.retained_lifecycle_payloads,
        window_id,
        392,
        source,
        anchor,
        LifecycleDirection::Minimize,
    );
    minimize.effect = LifecycleEffectKind::Squash;
    minimize.canonical_opacity = 0.42;
    let first_identity = minimize.presentation_identity;
    state
        .window_lifecycle_animator
        .start_or_reverse(minimize, None, AnimationTime::from_nanos(0), 1.0)
        .expect("Squash minimize starts");
    let retained_payload = std::sync::Arc::clone(
        state
            .retained_lifecycle_payloads
            .get_exact(first_identity)
            .expect("first retained payload"),
    );
    let first_sample = state
        .window_lifecycle_animator
        .sample(first_identity, AnimationTime::from_nanos(63_000_000))
        .expect("mid-flight Squash sample");

    // Model a changed restore setting: the request is Lamp, but the in-flight
    // chain retains Squash until this retained payload settles.
    let mut restore = lifecycle_request(
        &mut state.presentation_animator,
        &mut state.retained_lifecycle_payloads,
        window_id,
        392,
        source,
        anchor,
        LifecycleDirection::Restore,
    );
    restore.effect = LifecycleEffectKind::Lamp;
    restore.canonical_opacity = 1.0;
    let restore_identity = restore.presentation_identity;
    state
        .window_lifecycle_animator
        .start_or_reverse(
            restore,
            Some(first_identity),
            AnimationTime::from_nanos(63_000_000),
            1.0,
        )
        .expect("restore reverses the exact chain");

    let reversed = state
        .window_lifecycle_animator
        .sample(restore_identity, AnimationTime::from_nanos(63_000_000))
        .expect("reversed chain sample");
    let transferred_payload = state
        .retained_lifecycle_payloads
        .get_exact(restore_identity)
        .expect("payload transferred to new exact identity");
    assert_eq!(reversed.progress, first_sample.progress);
    assert_eq!(reversed.effect, LifecycleEffectKind::Squash);
    assert_eq!(reversed.effect_opacity, first_sample.effect_opacity);
    assert!(std::sync::Arc::ptr_eq(
        &retained_payload,
        transferred_payload
    ));
    assert!(
        state
            .retained_lifecycle_payloads
            .get_exact(first_identity)
            .is_none()
    );
}

fn lifecycle_request(
    presentation_engine: &mut crate::presentation_animation::PresentationEngine,
    payload_store: &mut super::super::lifecycle_retained::RetainedLifecyclePayloadStore,
    window_id: WindowId,
    root_surface_id: u32,
    source_rect: PresentationRect,
    anchor_rect: PresentationRect,
    direction: LifecycleDirection,
) -> LifecycleMotionRequest {
    let visual_group = LifecycleVisualGroup::from_bounds(
        source_rect,
        source_rect,
        source_rect,
        anchor_rect,
        1920,
        1080,
    )
    .expect("valid test visual group");
    lifecycle_request_with_group(
        presentation_engine,
        payload_store,
        window_id,
        root_surface_id,
        visual_group,
        direction,
    )
}

fn lifecycle_request_with_group(
    presentation_engine: &mut crate::presentation_animation::PresentationEngine,
    payload_store: &mut super::super::lifecycle_retained::RetainedLifecyclePayloadStore,
    window_id: WindowId,
    _root_surface_id: u32,
    _visual_group: LifecycleVisualGroup,
    direction: LifecycleDirection,
) -> LifecycleMotionRequest {
    let scene_node_id =
        crate::core::SceneNodeId::from_raw(window_id.get()).expect("test SceneNodeId");
    let previous_identity = presentation_engine.active_retained_visual(
        scene_node_id,
        PresentationRetainedVisualKind::WindowLifecycle,
    );
    let presentation_identity = presentation_engine
        .begin_retained_visual(
            scene_node_id,
            crate::presentation_animation::PresentationRetainedVisualKind::WindowLifecycle,
            AnimationTime::from_nanos(0),
        )
        .expect("test retained identity");
    let activated_previous = presentation_engine
        .activate_retained_visual_exact(presentation_identity)
        .expect("activate test lifecycle owner");
    assert_eq!(activated_previous, previous_identity);
    if let Some(previous_identity) = previous_identity {
        let payload = std::sync::Arc::clone(
            payload_store
                .get_exact(previous_identity)
                .expect("reversal keeps its exact retained payload"),
        );
        assert!(payload_store.transfer_exact(previous_identity, presentation_identity, &payload));
    } else {
        let payload = super::super::lifecycle_retained::RetainedLifecyclePayload::capture(
            presentation_identity,
            window_id,
            _root_surface_id,
            _visual_group,
            ResolvedEffectScene::default(),
            None,
            super::super::lifecycle_retained::RetainedLifecycleRenderSource::new(
                super::super::RetainedSurfacePresentationSnapshot::test_root(_root_surface_id),
                std::sync::Arc::new(
                    crate::compositor::FrozenLifecycleRenderLayout::empty_for_test(),
                ),
            ),
        )
        .expect("valid test lifecycle payload");
        assert!(
            payload_store
                .publish_exact(
                    presentation_identity,
                    super::super::lifecycle_retained::RetainedLifecycleEntry {
                        payload,
                        pre_capture: None,
                    },
                )
                .is_ok()
        );
    }
    LifecycleMotionRequest {
        presentation_identity,
        direction,
        effect: crate::window_lifecycle_animation::LifecycleEffectKind::Lamp,
        canonical_opacity: 1.0,
    }
}

#[test]
fn squash_midflight_reversal_keeps_the_same_payload_and_progress() {
    let window_id = WindowId::from_raw(393).expect("window id");
    let mut state = CompositorState {
        output_size: OutputSize::new(100, 100),
        lifecycle_squash_renderer_available: Some(true),
        ..Default::default()
    };
    let source = rect(10.0, 10.0, 60.0, 60.0);
    let anchor = rect(20.0, 20.0, 20.0, 20.0);
    let mut minimize = lifecycle_request(
        &mut state.presentation_animator,
        &mut state.retained_lifecycle_payloads,
        window_id,
        393,
        source,
        anchor,
        LifecycleDirection::Minimize,
    );
    minimize.effect = LifecycleEffectKind::Squash;
    minimize.canonical_opacity = 0.42;
    let first_identity = minimize.presentation_identity;
    state
        .window_lifecycle_animator
        .start_or_reverse(minimize, None, AnimationTime::from_nanos(0), 1.0)
        .expect("Squash minimize starts");
    let retained = std::sync::Arc::clone(
        state
            .retained_lifecycle_payloads
            .get_exact(first_identity)
            .expect("retained payload for first identity"),
    );
    let before = state
        .window_lifecycle_animator
        .sample(first_identity, AnimationTime::from_nanos(157_500_000))
        .expect("raw progress 0.63 sample");

    let mut restore = lifecycle_request(
        &mut state.presentation_animator,
        &mut state.retained_lifecycle_payloads,
        window_id,
        393,
        source,
        anchor,
        LifecycleDirection::Restore,
    );
    restore.effect = LifecycleEffectKind::Lamp;
    restore.canonical_opacity = 1.0;
    let restore_identity = restore.presentation_identity;
    state
        .window_lifecycle_animator
        .start_or_reverse(
            restore,
            Some(first_identity),
            AnimationTime::from_nanos(157_500_000),
            1.0,
        )
        .expect("active Squash chain reverses as Squash");
    let after = state
        .window_lifecycle_animator
        .sample(restore_identity, AnimationTime::from_nanos(157_500_000))
        .expect("reversed raw progress 0.63 sample");
    let transferred = state
        .retained_lifecycle_payloads
        .get_exact(restore_identity)
        .expect("same retained payload under new exact identity");

    assert_eq!(before.progress, 0.63);
    assert_eq!(after.progress, before.progress);
    assert_eq!(after.effect, LifecycleEffectKind::Squash);
    assert_eq!(after.effect_opacity, before.effect_opacity);
    assert_eq!(transferred.payload_id, retained.payload_id);
    assert!(std::sync::Arc::ptr_eq(&retained, transferred));
    assert!(
        state
            .retained_lifecycle_payloads
            .get_exact(first_identity)
            .is_none()
    );
}

#[test]
fn xwayland_backing_replacement_preserves_frozen_lifecycle_identity_and_root() {
    let mut state = CompositorState::new(None);
    state.lifecycle_animation_renderer_available = Some(true);
    let generation = crate::xwayland::XwaylandGeneration::new(
        std::num::NonZeroU64::new(38).expect("generation"),
    );
    let root_a = 381;
    let root_b = 382;
    let snapshot = super::super::desktop_window_tests::x11_snapshot(generation, 3_801, root_a);
    let handle = snapshot.handle;
    let window_id = super::super::desktop_window_tests::insert_x11(&mut state, snapshot);
    state.append_renderable_surface(ssd_test_surface(root_a));
    state.surface_presentation_generations.insert(root_a, 1);
    state.rebuild_active_scene_view();
    let scene_node_id = state
        .scene_node_id_for_window_group(window_id)
        .expect("WindowGroup scene node");
    let source = rect(100.0, 80.0, 800.0, 600.0);
    let anchor = rect(1200.0, 900.0, 64.0, 64.0);
    let visual_group =
        LifecycleVisualGroup::from_bounds(source, source, source, anchor, 1920, 1080)
            .expect("lifecycle visual group");

    state.begin_lifecycle_minimize(
        window_id,
        root_a,
        Some(source),
        Some(source),
        Some(visual_group),
        ResolvedEffectScene::new(38, Vec::new()),
        Vec::new(),
    );
    let identity = active_lifecycle_identity(&state, scene_node_id);
    let frozen_payload = std::sync::Arc::clone(
        state
            .retained_lifecycle_payloads
            .get_exact(identity)
            .expect("fresh retained payload"),
    );
    let frozen_source_id = state
        .retained_lifecycle_payloads
        .get_entry_exact(identity)
        .and_then(|entry| entry.pre_capture.as_ref())
        .and_then(|lease| lease.surfaces.first())
        .expect("fresh lifecycle owns its pre-capture source")
        .buffer_id();
    assert_eq!(identity.scene_node_id(), scene_node_id);
    assert_eq!(
        identity.kind(),
        PresentationRetainedVisualKind::WindowLifecycle
    );
    assert_eq!(
        state
            .presentation_animator
            .transaction_record(identity.transaction_id())
            .expect("retained lifecycle transaction")
            .members()[0]
            .kind(),
        PresentationTransactionMemberKind::RetainedVisual(
            PresentationRetainedVisualKind::WindowLifecycle
        )
    );

    let frozen = LifecycleFrameSnapshot::from_sample(
        &state.lifecycle_scene_sample_at(AnimationTime::monotonic_now().expect("monotonic time")),
    );
    let remembered_target = ResolvedLifecycleTarget {
        rect: rect(24.0, 30.0, 20.0, 20.0),
        provenance: crate::window_lifecycle_animation::LifecycleTargetProvenance::PointerFallback,
    };
    state
        .window_mut(window_id)
        .expect("XWayland window")
        .state
        .set_minimized_lifecycle_target(Some(remembered_target));
    assert_eq!(state.attach_x11_surface(handle, root_b), Ok(Some(root_a)));
    assert_eq!(
        state
            .window(window_id)
            .expect("replacement XWayland window")
            .state
            .minimized_lifecycle_target(),
        None,
        "surface reincarnation clears only the settled semantic destination"
    );
    state.append_renderable_surface(ssd_test_surface(root_b));
    state.surface_presentation_generations.insert(root_b, 2);
    assert_eq!(
        state.scene_node_id_for_window_group(window_id),
        Some(scene_node_id)
    );
    assert_eq!(
        state
            .window(window_id)
            .expect("replacement XWayland window")
            .root_surface_id,
        root_b
    );
    let replacement_group = LifecycleVisualGroup::from_bounds(
        rect(800.0, 500.0, 400.0, 300.0),
        rect(790.0, 480.0, 420.0, 330.0),
        rect(800.0, 500.0, 400.0, 300.0),
        rect(40.0, 40.0, 32.0, 32.0),
        1920,
        1080,
    )
    .expect("replacement live visual group");
    state.begin_lifecycle_restore(
        window_id,
        root_b,
        Some(replacement_group),
        ResolvedEffectScene::new(39, Vec::new()),
        Vec::new(),
    );
    let reversed_identity = active_lifecycle_identity(&state, scene_node_id);
    let reversed_payload = state
        .retained_lifecycle_payloads
        .get_exact(reversed_identity)
        .expect("reversal retains the frozen payload");
    assert_ne!(reversed_identity, identity);
    assert_eq!(reversed_payload.payload_id, frozen_payload.payload_id);
    assert!(std::sync::Arc::ptr_eq(reversed_payload, &frozen_payload));
    assert_eq!(
        state
            .retained_lifecycle_payloads
            .get_entry_exact(reversed_identity)
            .and_then(|entry| entry.pre_capture.as_ref())
            .and_then(|lease| lease.surfaces.first())
            .expect("reversal transfers the pre-capture source")
            .buffer_id(),
        frozen_source_id
    );
    assert_eq!(reversed_payload.root_surface_id, root_a);
    assert_eq!(
        reversed_payload.surface_presentation.root_key.surface_id,
        root_a
    );
    assert_eq!(reversed_payload.surface_presentation.root_key.generation, 1);
    assert_eq!(reversed_payload.window_id, window_id);
    assert!(std::sync::Arc::ptr_eq(
        &reversed_payload.effect_scene,
        &frozen_payload.effect_scene
    ));
    let projected = state.lifecycle_renderable_surfaces(
        &state.lifecycle_scene_sample_at(AnimationTime::monotonic_now().expect("sample")),
    );
    assert_eq!(
        projected
            .iter()
            .map(|surface| surface.surface_id)
            .collect::<Vec<_>>(),
        vec![root_a]
    );
    let active = state
        .window_lifecycle_animator
        .sample(
            reversed_identity,
            AnimationTime::monotonic_now().expect("monotonic time"),
        )
        .expect("frozen lifecycle transition remains active");
    assert_eq!(active.presentation_identity, reversed_identity);
    assert_eq!(
        state
            .retained_lifecycle_payloads
            .get_exact(reversed_identity)
            .expect("frozen lifecycle payload")
            .root_surface_id,
        root_a
    );
    assert_eq!(frozen.samples[0].presentation_identity, identity);
    assert_eq!(frozen.samples[0].root_surface_id, root_a);
    let current_sample = state.lifecycle_scene_sample_at(AnimationTime::monotonic_now().unwrap());
    let qualified = LifecycleFrameSnapshot::qualified_from_sample(
        &current_sample,
        &LifecycleRenderEvidence::from_consumed([LifecycleRenderEvidenceEntry {
            window_id,
            root_surface_id: root_a,
            presentation_identity: reversed_identity,
            payload_id: state
                .retained_lifecycle_payloads
                .get_exact(reversed_identity)
                .expect("frozen payload")
                .payload_id,
        }]),
    );
    assert_eq!(qualified.samples.len(), 1);
    assert_eq!(qualified.samples[0].root_surface_id, root_a);
    assert_eq!(
        qualified.samples[0].presentation_identity,
        reversed_identity
    );

    assert!(state.lifecycle_root_restore_suppressed(root_a));
    state.lifecycle_cancel_window(window_id);
    assert!(!state.lifecycle_root_restore_suppressed(root_a));
    assert!(
        state
            .presentation_animator
            .transaction_record(reversed_identity.transaction_id())
            .is_none()
    );
}

fn commit_geometry_track(state: &mut CompositorState, scene_node_id: crate::core::SceneNodeId) {
    let now = AnimationTime::monotonic_now().expect("monotonic time");
    state
        .presentation_animator
        .commit(
            crate::presentation_animation::PresentationTransactionRequest::geometry(
                now,
                vec![
                    crate::presentation_animation::PresentationGeometryMutation::new(
                        scene_node_id,
                        rect(0.0, 0.0, 80.0, 60.0),
                        rect(10.0, 0.0, 80.0, 60.0),
                        crate::presentation_animation::AnimationCurve::easing(
                            std::time::Duration::from_millis(200),
                            crate::presentation_animation::EasingCurve::Linear,
                        ),
                    ),
                ],
            ),
        )
        .expect("active Geometry transaction");
}

fn exhaust_identity_allocator(
    state: &mut CompositorState,
    scene_node_id: crate::core::SceneNodeId,
    transaction_ids: bool,
) {
    state.presentation_animator.set_next_ids_for_test(
        if transaction_ids {
            std::num::NonZeroU64::MAX
        } else {
            std::num::NonZeroU64::new(700).expect("nonzero test ID")
        },
        if transaction_ids {
            std::num::NonZeroU64::new(700).expect("nonzero test ID")
        } else {
            std::num::NonZeroU64::MAX
        },
    );
    let marker = state
        .presentation_animator
        .begin_retained_visual(
            scene_node_id,
            crate::presentation_animation::PresentationRetainedVisualKind::WindowLifecycle,
            AnimationTime::from_nanos(1),
        )
        .expect("allocate final identity in selected namespace");
    assert!(
        state
            .presentation_animator
            .retire_retained_visual_exact(marker)
    );
}

fn historical_identity(window_id: WindowId, raw: u64) -> PresentationRetainedVisualIdentity {
    PresentationRetainedVisualIdentity::new(
        crate::core::SceneNodeId::from_raw(window_id.get()).expect("test SceneNodeId"),
        crate::presentation_animation::PresentationRetainedVisualKind::WindowLifecycle,
        crate::presentation_animation::PresentationTransactionId::from_raw(raw)
            .expect("test transaction ID"),
        crate::presentation_animation::PresentationRevisionId::from_raw(raw)
            .expect("test revision ID"),
    )
}

fn rect(x: f64, y: f64, width: f64, height: f64) -> PresentationRect {
    PresentationRect::new(x, y, width, height).expect("valid test rectangle")
}

#[test]
fn unconsumed_endpoint_pageflip_does_not_retire_lifecycle_transition() {
    let window_id = WindowId::from_raw(301).expect("valid window ID");
    let mut state = CompositorState {
        lifecycle_animation_renderer_available: Some(true),
        ..Default::default()
    };
    let source = rect(20.0, 20.0, 200.0, 150.0);
    let anchor = rect(500.0, 500.0, 40.0, 40.0);
    let transition_id = state
        .window_lifecycle_animator
        .start_or_reverse(
            lifecycle_request(
                &mut state.presentation_animator,
                &mut state.retained_lifecycle_payloads,
                window_id,
                301,
                source,
                anchor,
                LifecycleDirection::Minimize,
            ),
            None,
            AnimationTime::from_nanos(0),
            1.0,
        )
        .expect("Lamp transition starts");
    assert!(
        state
            .retained_lifecycle_payloads
            .get_exact(transition_id)
            .is_some()
    );
    assert!(
        state
            .window_lifecycle_animator
            .sample(transition_id, AnimationTime::from_nanos(0))
            .is_some()
    );
    let endpoint = state.lifecycle_scene_sample_at(AnimationTime::from_nanos(400_000_000));
    assert_eq!(state.presentation_animator.transaction_count(), 1);
    assert_eq!(
        state.presentation_animator.active_retained_visual(
            transition_id.scene_node_id(),
            PresentationRetainedVisualKind::WindowLifecycle
        ),
        Some(transition_id)
    );

    state.publish_presented_lifecycle(1, &LifecycleFrameSnapshot::default());
    assert_eq!(state.window_lifecycle_animator.active_count(), 1);

    let evidence = LifecycleRenderEvidence::from_consumed([LifecycleRenderEvidenceEntry {
        window_id,
        root_surface_id: 301,
        presentation_identity: transition_id,
        payload_id: state
            .retained_lifecycle_payloads
            .get_exact(transition_id)
            .expect("retained payload")
            .payload_id,
    }]);
    let qualified = LifecycleFrameSnapshot::qualified_from_sample(&endpoint, &evidence);
    state.publish_presented_lifecycle(2, &qualified);
    assert_eq!(state.window_lifecycle_animator.active_count(), 0);
    assert!(
        state
            .retained_lifecycle_payloads
            .get_exact(transition_id)
            .is_none()
    );
    assert_eq!(state.presentation_animator.transaction_count(), 0);
    assert_eq!(
        state.presentation_animator.active_retained_visual(
            transition_id.scene_node_id(),
            PresentationRetainedVisualKind::WindowLifecycle
        ),
        None
    );
}

#[test]
fn off_output_transition_settles_without_pageflip_and_does_not_block_scheduler() {
    let window_id = WindowId::from_raw(302).expect("valid window ID");
    let mut state = CompositorState {
        output_size: OutputSize::new(100, 100),
        lifecycle_animation_renderer_available: Some(true),
        ..Default::default()
    };
    let transition_id = state
        .window_lifecycle_animator
        .start_or_reverse(
            lifecycle_request(
                &mut state.presentation_animator,
                &mut state.retained_lifecycle_payloads,
                window_id,
                302,
                rect(300.0, 300.0, 100.0, 100.0),
                rect(500.0, 500.0, 20.0, 20.0),
                LifecycleDirection::Restore,
            ),
            None,
            AnimationTime::from_nanos(0),
            1.0,
        )
        .expect("Lamp transition starts");
    assert!(!state.lifecycle_animation_has_pending_visible());
    assert!(
        state
            .lifecycle_scene_sample_at(AnimationTime::from_nanos(0))
            .restore_suppresses_root(302)
    );
    let pointer_generation_before_settlement = state.pointer_hit_generation;
    let topology_generation_before_settlement = state.interaction_topology_generation;
    assert!(state.settle_lifecycle_no_visual_change());
    assert_eq!(
        state.pointer_hit_generation,
        pointer_generation_before_settlement + 1
    );
    assert_eq!(
        state.interaction_topology_generation,
        topology_generation_before_settlement
    );
    assert_eq!(state.window_lifecycle_animator.active_count(), 0);
    assert_eq!(state.presentation_animator.transaction_count(), 0);
    assert_eq!(
        state.presentation_animator.active_retained_visual(
            transition_id.scene_node_id(),
            PresentationRetainedVisualKind::WindowLifecycle
        ),
        None
    );
    assert_eq!(state.presented_lifecycle_frame_id(), 0);
    assert!(!state.lifecycle_root_restore_suppressed(302));
    assert!(!state.lifecycle_animation_has_pending_visible());
    assert!(
        state
            .window_lifecycle_animator
            .acknowledge(transition_id, true)
            .is_none()
    );
}

#[test]
fn restore_render_fallback_invalidates_hit_suppression_without_topology_change() {
    let (mut state, window_id) = ssd_test_state(412);
    state.lifecycle_animation_renderer_available = Some(true);
    let root_surface_id = 412;
    state.begin_lifecycle_restore(
        window_id,
        root_surface_id,
        Some(visual_group(rect(384.0, 60.0, 832.0, 640.0))),
        ResolvedEffectScene::default(),
        Vec::new(),
    );
    let scene_node_id = state
        .scene_node_id_for_window_group(window_id)
        .expect("window group SceneNode");
    let identity = active_lifecycle_identity(&state, scene_node_id);
    let pointer_generation_before = state.pointer_hit_generation;
    let topology_generation_before = state.interaction_topology_generation;

    assert!(
        state.apply_lifecycle_render_fallback(LifecycleRenderFallbackEntry {
            window_id,
            root_surface_id,
            presentation_identity: identity,
            payload_id: PresentationRetainedVisualPayloadId::from_origin_identity(identity),
            effect: LifecycleEffectKind::Lamp,
            reason: LifecycleRenderFallbackReason::LampProgramUnavailable,
        })
    );

    assert!(!state.lifecycle_root_restore_suppressed(root_surface_id));
    assert_eq!(state.pointer_hit_generation, pointer_generation_before + 1);
    assert_eq!(
        state.interaction_topology_generation,
        topology_generation_before
    );
}

#[test]
fn unactivated_lifecycle_reservation_and_orphan_executor_do_not_drive_compositor_work() {
    let window_id = WindowId::from_raw(312).expect("window id");
    let scene_node_id = crate::core::SceneNodeId::from_raw(912).expect("SceneNodeId");
    let mut state = CompositorState {
        output_size: OutputSize::new(100, 100),
        lifecycle_animation_renderer_available: Some(true),
        ..Default::default()
    };
    let identity = state
        .presentation_animator
        .begin_retained_visual(
            scene_node_id,
            PresentationRetainedVisualKind::WindowLifecycle,
            AnimationTime::from_nanos(0),
        )
        .expect("ledger reservation");
    let group = visual_group(rect(10.0, 10.0, 60.0, 60.0));
    let payload = super::super::lifecycle_retained::RetainedLifecyclePayload::capture(
        identity,
        window_id,
        312,
        group,
        ResolvedEffectScene::default(),
        None,
        super::super::lifecycle_retained::RetainedLifecycleRenderSource::new(
            super::super::RetainedSurfacePresentationSnapshot::test_root(312),
            std::sync::Arc::new(crate::compositor::FrozenLifecycleRenderLayout::empty_for_test()),
        ),
    )
    .expect("test payload");
    assert!(
        state
            .retained_lifecycle_payloads
            .publish_exact(
                identity,
                super::super::lifecycle_retained::RetainedLifecycleEntry {
                    payload,
                    pre_capture: None,
                },
            )
            .is_ok()
    );
    let started_at = AnimationTime::monotonic_now().expect("monotonic clock");
    let sample_time = AnimationTime::from_nanos(started_at.as_nanos() + 100_000_000);
    assert!(
        state
            .presentation_animator
            .transaction_record(identity.transaction_id())
            .is_some()
    );
    state
        .window_lifecycle_animator
        .start_or_reverse(
            LifecycleMotionRequest {
                presentation_identity: identity,
                direction: LifecycleDirection::Minimize,
                effect: crate::window_lifecycle_animation::LifecycleEffectKind::Lamp,
                canonical_opacity: 1.0,
            },
            None,
            started_at,
            1.0,
        )
        .expect("orphan executor entry");

    assert_eq!(
        state.presentation_animator.active_retained_visual(
            scene_node_id,
            PresentationRetainedVisualKind::WindowLifecycle
        ),
        None
    );
    assert!(
        state
            .lifecycle_scene_sample_at(sample_time)
            .samples
            .is_empty()
    );
    assert!(
        state
            .lifecycle_scene_sample_at(sample_time)
            .samples
            .is_empty()
    );
    assert!(!state.lifecycle_animation_has_pending_visible());
    assert!(
        !state
            .direct_scanout_scene_blockers()
            .reasons()
            .contains(&DirectScanoutSceneRejection::LifecycleAnimation)
    );
    assert!(!state.has_unowned_frame_work());
    assert!(!state.settle_lifecycle_no_visual_change());

    assert_eq!(
        state
            .presentation_animator
            .activate_retained_visual_exact(identity)
            .expect("activate exact reservation"),
        None
    );
    let active_sample = state.lifecycle_scene_sample_at(sample_time);
    assert_eq!(active_sample.samples.len(), 1);
    assert_eq!(active_sample.samples[0].presentation_identity, identity);
    assert!(state.lifecycle_animation_has_pending_visible());
    assert!(
        state
            .direct_scanout_scene_blockers()
            .reasons()
            .contains(&DirectScanoutSceneRejection::LifecycleAnimation)
    );
    assert!(state.has_unowned_frame_work());

    assert!(
        state
            .presentation_animator
            .retire_active_retained_visual_exact(identity)
    );
    assert!(
        state
            .lifecycle_scene_sample_at(sample_time)
            .samples
            .is_empty()
    );
    assert!(!state.lifecycle_animation_has_pending_visible());
    assert!(
        !state
            .direct_scanout_scene_blockers()
            .reasons()
            .contains(&DirectScanoutSceneRejection::LifecycleAnimation)
    );
    assert!(!state.has_unowned_frame_work());

    state.set_lifecycle_animation_enabled(false);
    assert_eq!(
        state
            .window_lifecycle_animator
            .sample(identity, sample_time)
            .expect("orphan remains cached but inactive")
            .progress,
        100_000_000.0 / 400_000_000.0
    );
    assert!(state.window_lifecycle_animator.cancel(identity).is_some());
}

#[test]
fn animation_policy_reconciliation_does_not_snap_an_orphan_executor() {
    let directory = std::env::temp_dir().join(format!(
        "typhon-lifecycle-owner-policy-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("system clock")
            .as_nanos()
    ));
    std::fs::create_dir(&directory).expect("create animation configuration directory");
    let scene_node_id = crate::core::SceneNodeId::from_raw(913).expect("SceneNodeId");
    let now = AnimationTime::monotonic_now().expect("monotonic time");
    let mut state = CompositorState {
        lifecycle_animation_renderer_available: Some(true),
        ..Default::default()
    };
    state.animation_control = crate::animation_control::AnimationControlState::from_store(
        crate::animation_control::AnimationConfigurationStore::new(directory.clone())
            .expect("create animation configuration store"),
    );
    let identity = state
        .presentation_animator
        .begin_retained_visual(
            scene_node_id,
            PresentationRetainedVisualKind::WindowLifecycle,
            now,
        )
        .expect("retained reservation");
    state
        .window_lifecycle_animator
        .start_or_reverse(
            LifecycleMotionRequest {
                presentation_identity: identity,
                direction: LifecycleDirection::Minimize,
                effect: crate::window_lifecycle_animation::LifecycleEffectKind::Lamp,
                canonical_opacity: 1.0,
            },
            None,
            now,
            1.0,
        )
        .expect("orphan executor entry");

    let mut candidate = state.animation_control.configuration().clone();
    candidate
        .overrides
        .insert(AnimationSlot::WindowMinimize, AnimationEffect::None);
    state
        .set_animation_configuration(candidate)
        .expect("runtime policy mutation persists");

    let sample = state
        .window_lifecycle_animator
        .sample(
            identity,
            AnimationTime::from_nanos(now.as_nanos().saturating_add(1)),
        )
        .expect("orphan remains cached");
    assert!(!sample.mathematically_settled);
    assert!(sample.progress < 1.0);
    assert_eq!(
        state.presentation_animator.active_retained_visual(
            scene_node_id,
            PresentationRetainedVisualKind::WindowLifecycle
        ),
        None
    );
    let _ = std::fs::remove_dir_all(directory);
}

#[test]
fn exact_invisible_lamp_endpoint_can_settle_without_visual_change() {
    let window_id = WindowId::from_raw(309).expect("valid window ID");
    let mut state = CompositorState {
        output_size: OutputSize::new(100, 100),
        lifecycle_animation_renderer_available: Some(true),
        ..Default::default()
    };
    let transition_id = state
        .window_lifecycle_animator
        .start_or_reverse(
            lifecycle_request(
                &mut state.presentation_animator,
                &mut state.retained_lifecycle_payloads,
                window_id,
                309,
                rect(10.0, 10.0, 60.0, 60.0),
                rect(20.0, 20.0, 20.0, 20.0),
                LifecycleDirection::Minimize,
            ),
            None,
            AnimationTime::from_nanos(0),
            1.0,
        )
        .expect("Lamp transition starts");
    assert!(state.window_lifecycle_animator.snap_to_endpoint(
        transition_id,
        AnimationTime::monotonic_now().expect("monotonic time"),
    ));

    assert!(!state.lifecycle_animation_has_pending_visible());
    assert!(state.settle_lifecycle_no_visual_change());
    assert_eq!(state.window_lifecycle_animator.active_count(), 0);
    assert_eq!(state.presentation_animator.transaction_count(), 0);
    assert!(
        state
            .retained_lifecycle_payloads
            .get_exact(transition_id)
            .is_none()
    );
    assert_eq!(state.presented_lifecycle_frame_id(), 0);
}

#[test]
fn settled_squash_endpoint_keeps_retained_ownership_until_exact_physical_ack() {
    let window_id = WindowId::from_raw(313).expect("window id");
    let mut state = CompositorState {
        output_size: OutputSize::new(100, 100),
        lifecycle_squash_renderer_available: Some(true),
        ..Default::default()
    };
    let source = rect(10.0, 10.0, 60.0, 60.0);
    let anchor = rect(20.0, 20.0, 20.0, 20.0);
    let mut request = lifecycle_request(
        &mut state.presentation_animator,
        &mut state.retained_lifecycle_payloads,
        window_id,
        313,
        source,
        anchor,
        LifecycleDirection::Minimize,
    );
    request.effect = LifecycleEffectKind::Squash;
    request.canonical_opacity = 0.42;
    let identity = request.presentation_identity;
    state
        .window_lifecycle_animator
        .start_or_reverse(request, None, AnimationTime::from_nanos(0), 1.0)
        .expect("Squash minimize starts");
    let payload_id = state
        .retained_lifecycle_payloads
        .get_exact(identity)
        .expect("retained Squash payload")
        .payload_id;
    let endpoint = state.lifecycle_scene_sample_at(AnimationTime::from_nanos(250_000_000));
    assert_eq!(endpoint.samples[0].progress, 1.0);
    assert_eq!(endpoint.samples[0].effect_opacity, 0.0);
    assert!(endpoint.samples[0].mathematically_settled);

    assert!(!state.settle_lifecycle_no_visual_change());
    assert_eq!(state.window_lifecycle_animator.active_count(), 1);
    assert!(
        state
            .retained_lifecycle_payloads
            .get_exact(identity)
            .is_some()
    );
    assert_eq!(
        state.direct_scanout_scene_candidate().unwrap_err(),
        DirectScanoutSceneRejection::LifecycleAnimation
    );

    state.publish_presented_lifecycle(1, &LifecycleFrameSnapshot::default());
    assert_eq!(state.window_lifecycle_animator.active_count(), 1);
    let evidence = LifecycleRenderEvidence::from_consumed([LifecycleRenderEvidenceEntry {
        window_id,
        root_surface_id: 313,
        presentation_identity: identity,
        payload_id,
    }]);
    let qualified = LifecycleFrameSnapshot::qualified_from_sample(&endpoint, &evidence);
    state.publish_presented_lifecycle(2, &qualified);
    assert_eq!(state.window_lifecycle_animator.active_count(), 0);
    assert!(
        state
            .retained_lifecycle_payloads
            .get_exact(identity)
            .is_none()
    );
    assert!(!state.lifecycle_animation_has_pending_visible());
}

#[test]
fn squash_restore_suppresses_canonical_root_and_blocks_direct_scanout() {
    let window_id = WindowId::from_raw(314).expect("window id");
    let mut state = CompositorState {
        output_size: OutputSize::new(100, 100),
        lifecycle_squash_renderer_available: Some(true),
        ..Default::default()
    };
    let mut request = lifecycle_request(
        &mut state.presentation_animator,
        &mut state.retained_lifecycle_payloads,
        window_id,
        314,
        rect(10.0, 10.0, 60.0, 60.0),
        rect(20.0, 20.0, 20.0, 20.0),
        LifecycleDirection::Restore,
    );
    request.effect = LifecycleEffectKind::Squash;
    request.canonical_opacity = 0.42;
    let identity = request.presentation_identity;
    state
        .window_lifecycle_animator
        .start_or_reverse(request, None, AnimationTime::from_nanos(0), 1.0)
        .expect("Squash restore starts");

    let restore = state.lifecycle_scene_sample_at(AnimationTime::from_nanos(125_000_000));
    assert!(restore.restore_suppresses_root(314));
    assert_eq!(restore.samples[0].effect, LifecycleEffectKind::Squash);
    assert!((restore.samples[0].effect_opacity - (0.42 * 0.875)).abs() < 1e-12);
    assert!(state.lifecycle_root_restore_suppressed(314));
    assert_eq!(
        state.direct_scanout_scene_candidate().unwrap_err(),
        DirectScanoutSceneRejection::LifecycleAnimation
    );

    let endpoint = state.lifecycle_scene_sample_at(AnimationTime::from_nanos(250_000_000));
    let payload_id = state
        .retained_lifecycle_payloads
        .get_exact(identity)
        .expect("retained restore payload")
        .payload_id;
    let evidence = LifecycleRenderEvidence::from_consumed([LifecycleRenderEvidenceEntry {
        window_id,
        root_surface_id: 314,
        presentation_identity: identity,
        payload_id,
    }]);
    state.publish_presented_lifecycle(
        1,
        &LifecycleFrameSnapshot::qualified_from_sample(&endpoint, &evidence),
    );
    assert_eq!(state.window_lifecycle_animator.active_count(), 0);
    assert!(!state.lifecycle_root_restore_suppressed(314));
}

#[test]
fn squash_without_a_taskbar_anchor_uses_safe_lifecycle_fallback() {
    let (mut state, window_id) = ssd_test_state(315);
    assert!(state.set_output_size(100, 100));
    state.lifecycle_squash_renderer_available = Some(true);
    let directory = std::env::temp_dir().join(format!(
        "typhon-squash-anchor-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("system clock")
            .as_nanos()
    ));
    std::fs::create_dir(&directory).expect("create animation configuration directory");
    state.animation_control = crate::animation_control::AnimationControlState::from_store(
        crate::animation_control::AnimationConfigurationStore::new(directory.clone())
            .expect("create animation configuration store"),
    );
    let mut candidate = state.animation_control.configuration().clone();
    candidate.overrides.insert(
        AnimationSlot::WindowMinimize,
        AnimationEffect::MinimizeSquash,
    );
    candidate.overrides.insert(
        AnimationSlot::WindowRestore,
        AnimationEffect::MinimizeSquash,
    );
    state
        .set_animation_configuration(candidate)
        .expect("persist Squash selection");

    let root_surface_id = 315;
    let source = rect(10.0, 10.0, 60.0, 60.0);
    state.begin_lifecycle_minimize(
        window_id,
        root_surface_id,
        Some(source),
        Some(source),
        None,
        ResolvedEffectScene::default(),
        Vec::new(),
    );
    assert_eq!(state.window_lifecycle_animator.active_count(), 1);
    assert_eq!(state.presentation_animator.transaction_count(), 1);

    let scene_node_id = state
        .scene_node_id_for_window_group(window_id)
        .expect("lifecycle scene node");
    let original_group = state
        .lifecycle_visual_group_for_scene_node(scene_node_id)
        .expect("retained lifecycle visual group");
    assert_eq!(
        original_group.anchor_provenance,
        crate::window_lifecycle_animation::LifecycleTargetProvenance::OutputFallback
    );
    assert_eq!(original_group.anchor_rect.width(), 20.0);
    assert_eq!(original_group.anchor_rect.height(), 20.0);
    state.begin_lifecycle_restore(
        window_id,
        root_surface_id,
        None,
        ResolvedEffectScene::default(),
        Vec::new(),
    );
    assert_eq!(state.window_lifecycle_animator.active_count(), 1);
    assert_eq!(state.presentation_animator.transaction_count(), 1);
    assert_eq!(
        state.lifecycle_visual_group_for_scene_node(scene_node_id),
        Some(original_group),
        "reversal keeps the exact resolved visual group"
    );
    assert!(state.lifecycle_root_restore_suppressed(root_surface_id));
    let _ = std::fs::remove_dir_all(directory);
}

#[test]
fn stale_pointer_uses_the_deterministic_output_fallback_source() {
    const POINTER_FRESHNESS_USEC: u64 = 30_000_000;
    let mut state = CompositorState::new(None);
    let now_usec = crate::native::event_loop::monotonic_now_ns().expect("monotonic clock") / 1_000;
    state.last_pointer_x = 30.0;
    state.last_pointer_y = 40.0;
    state.last_pointer_motion_usec = Some(now_usec.saturating_sub(POINTER_FRESHNESS_USEC + 1));
    assert_eq!(state.recent_lifecycle_pointer(), None);

    state.last_pointer_motion_usec = Some(now_usec);
    assert_eq!(state.recent_lifecycle_pointer(), Some((30.0, 40.0)));
}

#[test]
fn output_resize_discards_a_minimized_window_lifecycle_target() {
    let (mut state, window_id) = ssd_test_state(315);
    let target = ResolvedLifecycleTarget {
        rect: rect(24.0, 30.0, 20.0, 20.0),
        provenance: crate::window_lifecycle_animation::LifecycleTargetProvenance::OutputFallback,
    };
    state
        .window_mut(window_id)
        .expect("desktop window")
        .state
        .set_minimized_lifecycle_target(Some(target));

    assert!(state.set_output_size(640, 480));
    assert_eq!(
        state
            .window(window_id)
            .expect("desktop window remains registered")
            .state
            .minimized_lifecycle_target(),
        None,
    );
}

#[test]
fn missing_source_geometry_has_a_typed_admission_rejection() {
    let mut state = CompositorState::new(None);
    let window_id = state.allocate_window_id().expect("test window id");
    state
        .insert_desktop_window(DesktopWindow::new_xdg(window_id, 316))
        .expect("test XDG window");
    let scene_node_id = state
        .scene_node_id_for_window_group(window_id)
        .expect("lifecycle scene node");

    let failure = state
        .install_lifecycle_motion(
            scene_node_id,
            window_id,
            316,
            None,
            None,
            None,
            LifecycleDirection::Minimize,
            LifecycleEffectKind::Squash,
            ResolvedEffectScene::default(),
            None,
            AnimationTime::from_nanos(0),
            1.0,
        )
        .expect_err("missing source geometry rejects visual admission");
    assert_eq!(
        failure.reason,
        LifecycleAdmissionReason::MissingSourceGeometry
    );
}

#[test]
fn settled_minimize_restores_to_its_remembered_target_after_pointer_moves() {
    let (mut state, window_id) = ssd_test_state(317);
    assert!(state.set_output_size(640, 480));
    state.lifecycle_squash_renderer_available = Some(true);
    let directory = std::env::temp_dir().join(format!(
        "typhon-remembered-lifecycle-target-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("system clock")
            .as_nanos()
    ));
    std::fs::create_dir(&directory).expect("create animation configuration directory");
    state.animation_control = crate::animation_control::AnimationControlState::from_store(
        crate::animation_control::AnimationConfigurationStore::new(directory.clone())
            .expect("create animation configuration store"),
    );
    let mut candidate = state.animation_control.configuration().clone();
    candidate.overrides.insert(
        AnimationSlot::WindowMinimize,
        AnimationEffect::MinimizeSquash,
    );
    candidate.overrides.insert(
        AnimationSlot::WindowRestore,
        AnimationEffect::MinimizeSquash,
    );
    state
        .set_animation_configuration(candidate)
        .expect("persist Squash selection");

    assert!(state.minimize_desktop_window(window_id));
    let minimized_target = state
        .window(window_id)
        .and_then(|window| window.state.minimized_lifecycle_target())
        .expect("successful minimize stores semantic destination");
    let scene_node_id = state
        .scene_node_id_for_window_group(window_id)
        .expect("lifecycle scene node");
    let minimize_identity = active_lifecycle_identity(&state, scene_node_id);
    settle_lifecycle_transition(&mut state, window_id);
    assert_eq!(state.window_lifecycle_animator.active_count(), 0);
    assert!(
        state
            .retained_lifecycle_payloads
            .get_exact(minimize_identity)
            .is_none()
    );

    let now_usec = crate::native::event_loop::monotonic_now_ns().expect("monotonic clock") / 1_000;
    state.last_pointer_x = 10.0;
    state.last_pointer_y = 10.0;
    state.last_pointer_motion_usec = Some(now_usec);
    assert!(state.restore_minimized_desktop_window(window_id));

    let restore_identity = active_lifecycle_identity(&state, scene_node_id);
    let restore_group = state
        .lifecycle_visual_group_for_scene_node(scene_node_id)
        .expect("fresh restore visual group");
    assert_eq!(restore_group.anchor_rect, minimized_target.rect);
    assert_eq!(
        restore_group.anchor_provenance,
        crate::window_lifecycle_animation::LifecycleTargetProvenance::RememberedDestination
    );
    assert!(
        state
            .retained_lifecycle_payloads
            .get_exact(restore_identity)
            .is_some()
    );
    assert_eq!(
        state
            .window(window_id)
            .and_then(|window| window.state.minimized_lifecycle_target()),
        None,
        "logical restore retires minimized-only target metadata"
    );
    let _ = std::fs::remove_dir_all(directory);
}

#[test]
fn settled_minimize_promotes_snapshot_and_restore_reuses_resolved_source() {
    let (mut state, window_id) = ssd_test_state(340);
    state.lifecycle_squash_renderer_available = Some(true);
    let directory = std::env::temp_dir().join(format!(
        "typhon-minimized-visual-snapshot-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("system clock")
            .as_nanos()
    ));
    std::fs::create_dir(&directory).expect("create animation configuration directory");
    state.animation_control = crate::animation_control::AnimationControlState::from_store(
        crate::animation_control::AnimationConfigurationStore::new(directory.clone())
            .expect("create animation configuration store"),
    );
    let mut candidate = state.animation_control.configuration().clone();
    candidate.overrides.insert(
        AnimationSlot::WindowMinimize,
        AnimationEffect::MinimizeSquash,
    );
    candidate.overrides.insert(
        AnimationSlot::WindowRestore,
        AnimationEffect::MinimizeSquash,
    );
    state
        .set_animation_configuration(candidate)
        .expect("persist lifecycle effects");
    assert!(state.minimize_desktop_window(window_id));
    let scene_node_id = state
        .scene_node_id_for_window_group(window_id)
        .expect("window lifecycle scene node");
    let minimize_identity = active_lifecycle_identity(&state, scene_node_id);
    let minimize_payload = state
        .retained_lifecycle_payloads
        .get_exact(minimize_identity)
        .expect("minimize payload remains authoritative until presentation");
    let resource_payload_id = minimize_payload.resource_payload_id;
    let expected_source_client_rect = minimize_payload.visual_group.presented_source_client_rect;
    let expected_source_visual_rect = minimize_payload.visual_group.presented_source_visual_rect;
    assert!(
        state
            .window(window_id)
            .is_some_and(|window| window.state.minimized_visual_snapshot().is_none())
    );

    let settled_at = AnimationTime::monotonic_now().expect("settled minimize time");
    assert!(
        state
            .window_lifecycle_animator
            .snap_to_endpoint(minimize_identity, settled_at)
    );
    let settled_sample = state.lifecycle_scene_sample_at(settled_at);
    let unconsumed_endpoint = LifecycleFrameSnapshot::qualified_from_sample(
        &settled_sample,
        &LifecycleRenderEvidence::default(),
    );
    state.publish_presented_lifecycle(1, &unconsumed_endpoint);
    assert!(
        state
            .window(window_id)
            .is_some_and(|window| window.state.minimized_visual_snapshot().is_none())
    );
    assert_eq!(state.window_lifecycle_animator.active_count(), 1);

    let settled = settled_sample
        .samples
        .first()
        .expect("minimize endpoint sample");
    let evidence = LifecycleRenderEvidence::from_consumed([LifecycleRenderEvidenceEntry {
        window_id: settled.window_id,
        root_surface_id: settled.root_surface_id,
        presentation_identity: settled.presentation_identity,
        payload_id: settled.payload_id,
    }]);
    let physically_presented =
        LifecycleFrameSnapshot::qualified_from_sample(&settled_sample, &evidence);
    state.publish_presented_lifecycle(2, &physically_presented);

    let snapshot = state
        .window(window_id)
        .and_then(|window| window.state.minimized_visual_snapshot())
        .expect("physically presented settled minimize promotes its visual");
    assert_eq!(snapshot.resource_payload_id, resource_payload_id);
    assert_eq!(snapshot.source_client_rect, expected_source_client_rect);
    assert_eq!(snapshot.source_visual_rect, expected_source_visual_rect);
    let preview = state
        .window_preview_source(window_id, 512, 320)
        .expect("settled minimized preview");
    assert!(
        preview.surfaces.is_empty(),
        "a settled minimized preview must use its owned visual, not released client buffers"
    );
    // A window an agent drives has been woken and repaints: show it live.
    state.agent_awake_window = Some(window_id);
    let driven = state
        .window_preview_source(window_id, 512, 320)
        .expect("driven minimized preview");
    assert!(driven.retained_resource.is_none() && !driven.surfaces.is_empty());
    state.agent_awake_window = None;
    assert!(
        state
            .retained_lifecycle_payloads
            .get_exact(minimize_identity)
            .is_none()
    );

    assert!(state.restore_minimized_desktop_window(window_id));
    let restore_identity = active_lifecycle_identity(&state, scene_node_id);
    let restore_sample = state
        .lifecycle_scene_sample_at(AnimationTime::monotonic_now().expect("restore sample time"));
    let restore = restore_sample
        .samples
        .iter()
        .find(|sample| sample.window_id == window_id)
        .expect("fresh restore lifecycle starts");
    assert_ne!(restore.payload_id, resource_payload_id);
    assert_eq!(
        restore.visual_source.resource_payload_id,
        resource_payload_id
    );
    assert_eq!(
        restore.visual_group.presented_source_client_rect,
        expected_source_client_rect
    );
    assert_eq!(
        restore.visual_group.presented_source_visual_rect,
        expected_source_visual_rect
    );
    let entry = state
        .retained_lifecycle_payloads
        .get_entry_exact(restore_identity)
        .expect("restore payload is retained");
    assert!(entry.pre_capture.is_none());
    assert!(entry.payload.surface_presentation.nodes.is_empty());
    let _ = std::fs::remove_dir_all(directory);
}

#[test]
fn old_visible_physical_lamp_prevents_no_visual_settlement() {
    let window_id = WindowId::from_raw(303).expect("valid window ID");
    let mut state = CompositorState {
        output_size: OutputSize::new(100, 100),
        lifecycle_animation_renderer_available: Some(true),
        ..Default::default()
    };
    state
        .window_lifecycle_animator
        .start_or_reverse(
            lifecycle_request(
                &mut state.presentation_animator,
                &mut state.retained_lifecycle_payloads,
                window_id,
                303,
                rect(300.0, 300.0, 100.0, 100.0),
                rect(500.0, 500.0, 20.0, 20.0),
                LifecycleDirection::Minimize,
            ),
            None,
            AnimationTime::from_nanos(0),
            1.0,
        )
        .expect("Lamp transition starts");
    assert_eq!(state.presentation_animator.transaction_count(), 1);
    let old = LifecycleSceneSample {
        sampled_at: AnimationTime::from_nanos(0),
        samples: vec![lifecycle_window_sample(
            window_id,
            303,
            historical_identity(window_id, 99),
            PresentationRetainedVisualPayloadId::from_origin_identity(historical_identity(
                window_id, 99,
            )),
            LifecycleVisualGroup::from_bounds(
                rect(0.0, 0.0, 80.0, 80.0),
                rect(0.0, 0.0, 80.0, 80.0),
                rect(0.0, 0.0, 80.0, 80.0),
                rect(20.0, 20.0, 20.0, 20.0),
                100,
                100,
            )
            .expect("valid visual group"),
            0.5,
            1.0,
            LifecycleDirection::Minimize,
        )],
        minimized_visual_resource_payload_ids: Vec::new(),
    };
    state
        .presented_lifecycle_physical
        .seed_snapshot_for_test(LifecycleFrameSnapshot::from_sample(&old));
    assert!(!state.settle_lifecycle_no_visual_change());
    assert!(!state.settle_lifecycle_no_visual_change());
    assert_eq!(state.window_lifecycle_animator.active_count(), 1);
    assert!(state.lifecycle_animation_has_pending_visible());
    assert_eq!(
        state.direct_scanout_scene_candidate().unwrap_err(),
        DirectScanoutSceneRejection::LifecycleAnimation
    );

    state.publish_presented_lifecycle_with_replacements(
        1,
        &LifecycleFrameSnapshot::default(),
        &[],
        true,
    );
    assert!(!state.lifecycle_animation_has_pending_visible());
    assert!(state.settle_lifecycle_no_visual_change());
    assert_eq!(state.window_lifecycle_animator.active_count(), 0);
}

#[test]
fn lifecycle_render_fallback_preserves_confirmed_physical_lamp_until_replacement() {
    let window_id = WindowId::from_raw(308).expect("valid window ID");
    let root_surface_id = 308;
    let mut state = CompositorState {
        output_size: OutputSize::new(100, 100),
        lifecycle_animation_renderer_available: Some(true),
        ..Default::default()
    };
    let transition_id = state
        .window_lifecycle_animator
        .start_or_reverse(
            lifecycle_request(
                &mut state.presentation_animator,
                &mut state.retained_lifecycle_payloads,
                window_id,
                root_surface_id,
                rect(0.0, 0.0, 80.0, 80.0),
                rect(20.0, 20.0, 20.0, 20.0),
                LifecycleDirection::Minimize,
            ),
            None,
            AnimationTime::from_nanos(0),
            1.0,
        )
        .expect("Lamp transition starts");
    let physical = LifecycleSceneSample {
        sampled_at: AnimationTime::from_nanos(100_000_000),
        samples: vec![lifecycle_window_sample(
            window_id,
            root_surface_id,
            transition_id,
            PresentationRetainedVisualPayloadId::from_origin_identity(transition_id),
            LifecycleVisualGroup::from_bounds(
                rect(0.0, 0.0, 80.0, 80.0),
                rect(0.0, 0.0, 80.0, 80.0),
                rect(0.0, 0.0, 80.0, 80.0),
                rect(20.0, 20.0, 20.0, 20.0),
                100,
                100,
            )
            .expect("valid visual group"),
            0.5,
            1.0,
            LifecycleDirection::Minimize,
        )],
        minimized_visual_resource_payload_ids: Vec::new(),
    };
    state.publish_presented_lifecycle(1, &LifecycleFrameSnapshot::from_sample(&physical));
    let confirmed = state
        .presented_lifecycle_physical
        .snapshot_for_test()
        .clone();

    assert!(
        state.apply_lifecycle_render_fallback(LifecycleRenderFallbackEntry {
            window_id,
            root_surface_id,
            presentation_identity: transition_id,
            payload_id: PresentationRetainedVisualPayloadId::from_origin_identity(transition_id),
            effect: LifecycleEffectKind::Lamp,
            reason: LifecycleRenderFallbackReason::LampProgramUnavailable,
        })
    );
    assert_eq!(state.window_lifecycle_animator.active_count(), 0);
    assert!(
        state
            .retained_lifecycle_payloads
            .get_exact(transition_id)
            .is_none()
    );
    assert_eq!(
        state.presentation_animator.active_retained_visual(
            transition_id.scene_node_id(),
            PresentationRetainedVisualKind::WindowLifecycle
        ),
        None
    );
    assert!(
        state
            .presentation_animator
            .transaction_record(transition_id.transaction_id())
            .is_none()
    );
    assert_eq!(state.presentation_animator.transaction_count(), 0);
    assert_eq!(
        state.presented_lifecycle_physical.snapshot_for_test(),
        &confirmed
    );
    assert_eq!(state.presented_lifecycle_physical.frame_id(), 1);
    assert!(state.lifecycle_animation_has_pending_visible());
    assert!(state.has_unowned_frame_work());

    state.publish_presented_lifecycle_with_replacements(
        2,
        &LifecycleFrameSnapshot::default(),
        &[root_surface_id],
        true,
    );
    assert!(
        state
            .presented_lifecycle_physical
            .snapshot_for_test()
            .samples
            .is_empty()
    );
    assert_eq!(state.presented_lifecycle_physical.frame_id(), 2);
    assert!(!state.lifecycle_animation_has_pending_visible());
}

#[test]
fn lifecycle_teardown_removes_only_that_windows_physical_evidence() {
    let first_window = WindowId::from_raw(310).expect("first window id");
    let second_window = WindowId::from_raw(311).expect("second window id");
    let first_identity = historical_identity(first_window, 310);
    let second_identity = historical_identity(second_window, 311);
    let mut snapshot = LifecycleFrameSnapshot {
        sampled_at: Some(AnimationTime::from_nanos(10)),
        samples: vec![
            LifecycleFrameSample {
                window_id: first_window,
                root_surface_id: 310,
                presentation_identity: first_identity,
                payload_id: PresentationRetainedVisualPayloadId::from_origin_identity(
                    first_identity,
                ),
                visual_group: visual_group(rect(0.0, 0.0, 80.0, 80.0)),
                effect: LifecycleEffectKind::Lamp,
                progress: 0.5,
                effect_opacity: 1.0,
                direction: LifecycleDirection::Minimize,
                mathematically_settled: false,
            },
            LifecycleFrameSample {
                window_id: second_window,
                root_surface_id: 311,
                presentation_identity: second_identity,
                payload_id: PresentationRetainedVisualPayloadId::from_origin_identity(
                    second_identity,
                ),
                visual_group: visual_group(rect(0.0, 0.0, 80.0, 80.0)),
                effect: LifecycleEffectKind::Lamp,
                progress: 0.5,
                effect_opacity: 1.0,
                direction: LifecycleDirection::Minimize,
                mathematically_settled: false,
            },
        ],
        signature: 0,
    };
    snapshot.refresh_signature();
    let mut state = CompositorState {
        output_size: OutputSize::new(100, 100),
        ..Default::default()
    };
    state.publish_presented_lifecycle(44, &snapshot);
    let signature_before = state
        .presented_lifecycle_physical
        .snapshot_for_test()
        .signature;

    state.lifecycle_teardown_window(first_window);

    let physical = state.presented_lifecycle_physical.snapshot_for_test();
    assert_eq!(state.presented_lifecycle_physical.frame_id(), 44);
    assert_ne!(physical.signature, signature_before);
    assert_eq!(physical.samples.len(), 1);
    assert_eq!(physical.samples[0].window_id, second_window);
}

#[test]
fn canonical_presentation_replaces_old_physical_lamp_after_logical_cancel() {
    let window_id = WindowId::from_raw(304).expect("valid window ID");
    let mut state = CompositorState {
        output_size: OutputSize::new(100, 100),
        lifecycle_animation_renderer_available: Some(true),
        ..Default::default()
    };
    let old = LifecycleSceneSample {
        sampled_at: AnimationTime::from_nanos(0),
        samples: vec![lifecycle_window_sample(
            window_id,
            304,
            historical_identity(window_id, 100),
            PresentationRetainedVisualPayloadId::from_origin_identity(historical_identity(
                window_id, 100,
            )),
            LifecycleVisualGroup::from_bounds(
                rect(0.0, 0.0, 80.0, 80.0),
                rect(0.0, 0.0, 80.0, 80.0),
                rect(0.0, 0.0, 80.0, 80.0),
                rect(20.0, 20.0, 20.0, 20.0),
                100,
                100,
            )
            .expect("valid visual group"),
            0.5,
            1.0,
            LifecycleDirection::Minimize,
        )],
        minimized_visual_resource_payload_ids: Vec::new(),
    };
    state
        .presented_lifecycle_physical
        .seed_snapshot_for_test(LifecycleFrameSnapshot::from_sample(&old));
    state.publish_presented_lifecycle_with_replacements(2, &Default::default(), &[304], true);
    assert!(
        state
            .presented_lifecycle_physical
            .snapshot_for_test()
            .samples
            .is_empty()
    );
}

#[test]
fn rendered_replacement_clears_absent_physical_lamp_without_acknowledging_active_transition() {
    let window_id = WindowId::from_raw(305).expect("valid window ID");
    let mut state = CompositorState {
        output_size: OutputSize::new(100, 100),
        lifecycle_animation_renderer_available: Some(true),
        ..Default::default()
    };
    state
        .window_lifecycle_animator
        .start_or_reverse(
            lifecycle_request(
                &mut state.presentation_animator,
                &mut state.retained_lifecycle_payloads,
                window_id,
                305,
                rect(0.0, 0.0, 80.0, 80.0),
                rect(20.0, 20.0, 20.0, 20.0),
                LifecycleDirection::Minimize,
            ),
            None,
            AnimationTime::from_nanos(0),
            1.0,
        )
        .expect("Lamp transition starts");
    let physical = state.lifecycle_scene_sample_at(AnimationTime::from_nanos(100_000_000));
    state
        .presented_lifecycle_physical
        .seed_snapshot_for_test(LifecycleFrameSnapshot::from_sample(&physical));
    state.publish_presented_lifecycle_with_replacements(2, &Default::default(), &[], true);
    assert!(
        state
            .presented_lifecycle_physical
            .snapshot_for_test()
            .samples
            .is_empty()
    );
    assert_eq!(state.window_lifecycle_animator.active_count(), 1);
    assert_eq!(
        state
            .lifecycle_scene_sample_at(AnimationTime::from_nanos(100_000_000))
            .samples
            .len(),
        1
    );
}

#[test]
fn runtime_slot_change_snaps_minimize_and_restore_but_retains_physical_ownership() {
    let directory = std::env::temp_dir().join(format!(
        "typhon-lifecycle-policy-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("system clock")
            .as_nanos()
    ));
    std::fs::create_dir(&directory).expect("create animation configuration directory");
    let mut state = CompositorState {
        lifecycle_animation_renderer_available: Some(true),
        ..Default::default()
    };
    state.animation_control = crate::animation_control::AnimationControlState::from_store(
        crate::animation_control::AnimationConfigurationStore::new(directory.clone())
            .expect("create animation configuration store"),
    );
    let window_id = WindowId::from_raw(306).expect("valid window ID");
    let minimize_id = state
        .window_lifecycle_animator
        .start_or_reverse(
            lifecycle_request(
                &mut state.presentation_animator,
                &mut state.retained_lifecycle_payloads,
                window_id,
                306,
                rect(0.0, 0.0, 80.0, 80.0),
                rect(200.0, 200.0, 20.0, 20.0),
                LifecycleDirection::Minimize,
            ),
            None,
            AnimationTime::from_nanos(0),
            1.0,
        )
        .expect("minimize starts");
    let mut candidate = state.animation_control.configuration().clone();
    candidate
        .overrides
        .insert(AnimationSlot::WindowMinimize, AnimationEffect::None);
    state
        .set_animation_configuration(candidate)
        .expect("runtime policy mutation persists");
    let minimize = state
        .window_lifecycle_animator
        .sample(minimize_id, AnimationTime::from_nanos(0))
        .expect("snapped minimize remains owned");
    assert_eq!(minimize.presentation_identity, minimize_id);
    assert_eq!(minimize.progress, 1.0);
    assert!(minimize.mathematically_settled);
    let minimize_sample = state.lifecycle_scene_sample_at(AnimationTime::from_nanos(0));
    let minimize_frame = LifecycleFrameSnapshot::qualified_from_sample(
        &minimize_sample,
        &LifecycleRenderEvidence::from_consumed([LifecycleRenderEvidenceEntry {
            window_id,
            root_surface_id: 306,
            presentation_identity: minimize_id,
            payload_id: PresentationRetainedVisualPayloadId::from_origin_identity(minimize_id),
        }]),
    );
    state.publish_presented_lifecycle(1, &minimize_frame);
    assert_eq!(state.window_lifecycle_animator.active_count(), 0);

    let restore_id = state
        .window_lifecycle_animator
        .start_or_reverse(
            lifecycle_request(
                &mut state.presentation_animator,
                &mut state.retained_lifecycle_payloads,
                window_id,
                306,
                rect(0.0, 0.0, 80.0, 80.0),
                rect(200.0, 200.0, 20.0, 20.0),
                LifecycleDirection::Restore,
            ),
            None,
            AnimationTime::from_nanos(0),
            1.0,
        )
        .expect("restore starts");
    let mut candidate = state.animation_control.configuration().clone();
    candidate
        .overrides
        .insert(AnimationSlot::WindowRestore, AnimationEffect::None);
    state
        .set_animation_configuration(candidate)
        .expect("restore policy mutation persists");
    let restore = state
        .window_lifecycle_animator
        .sample(restore_id, AnimationTime::from_nanos(0))
        .expect("snapped restore remains owned");
    assert_eq!(restore.presentation_identity, restore_id);
    assert_eq!(restore.progress, 0.0);
    let restore_sample = state.lifecycle_scene_sample_at(AnimationTime::from_nanos(0));
    assert!(restore_sample.restore_suppresses_root(306));
    let restore_frame = LifecycleFrameSnapshot::qualified_from_sample(
        &restore_sample,
        &LifecycleRenderEvidence::from_consumed([LifecycleRenderEvidenceEntry {
            window_id,
            root_surface_id: 306,
            presentation_identity: restore_id,
            payload_id: PresentationRetainedVisualPayloadId::from_origin_identity(restore_id),
        }]),
    );
    state.publish_presented_lifecycle(2, &restore_frame);
    assert_eq!(state.window_lifecycle_animator.active_count(), 0);
    assert!(!state.lifecycle_root_restore_suppressed(306));
    let _ = std::fs::remove_dir_all(directory);
}

#[test]
fn stale_lifecycle_render_fallback_cannot_cancel_a_reversal() {
    let window_id = WindowId::from_raw(307).expect("valid window ID");
    let mut state = CompositorState {
        lifecycle_animation_renderer_available: Some(true),
        ..Default::default()
    };
    let mut request = |direction| {
        lifecycle_request(
            &mut state.presentation_animator,
            &mut state.retained_lifecycle_payloads,
            window_id,
            307,
            rect(0.0, 0.0, 80.0, 80.0),
            rect(200.0, 200.0, 20.0, 20.0),
            direction,
        )
    };
    let old_id = state
        .window_lifecycle_animator
        .start_or_reverse(
            request(LifecycleDirection::Minimize),
            None,
            AnimationTime::from_nanos(0),
            1.0,
        )
        .expect("minimize starts");
    let new_id = state
        .window_lifecycle_animator
        .start_or_reverse(
            request(LifecycleDirection::Restore),
            Some(old_id),
            AnimationTime::from_nanos(100_000_000),
            1.0,
        )
        .expect("restore reverses");
    assert_ne!(old_id, new_id);
    let retained_payload = state
        .retained_lifecycle_payloads
        .get_exact(new_id)
        .expect("reversal maps the old payload to the new owner")
        .payload_id;
    assert_eq!(
        retained_payload,
        PresentationRetainedVisualPayloadId::from_origin_identity(old_id)
    );
    assert!(
        state
            .presentation_animator
            .retire_retained_visual_exact(old_id)
    );
    assert!(
        state
            .presentation_animator
            .transaction_record(new_id.transaction_id())
            .is_some()
    );

    assert!(
        !state.apply_lifecycle_render_fallback(LifecycleRenderFallbackEntry {
            window_id,
            root_surface_id: 307,
            presentation_identity: old_id,
            payload_id: PresentationRetainedVisualPayloadId::from_origin_identity(old_id),
            effect: LifecycleEffectKind::Lamp,
            reason: LifecycleRenderFallbackReason::LampProgramUnavailable,
        })
    );
    assert!(
        state
            .presentation_animator
            .transaction_record(new_id.transaction_id())
            .is_some()
    );
    assert_eq!(
        state
            .window_lifecycle_animator
            .sample(new_id, AnimationTime::from_nanos(100_000_000))
            .expect("new transition survives")
            .presentation_identity,
        new_id
    );
    assert!(
        state
            .retained_lifecycle_payloads
            .get_exact(new_id)
            .is_some_and(|payload| payload.payload_id == retained_payload)
    );
    assert!(
        !state.apply_lifecycle_render_fallback(LifecycleRenderFallbackEntry {
            window_id,
            root_surface_id: 307,
            presentation_identity: new_id,
            payload_id: PresentationRetainedVisualPayloadId::from_origin_identity(new_id),
            effect: LifecycleEffectKind::Lamp,
            reason: LifecycleRenderFallbackReason::LifecycleResourceUnavailable,
        })
    );
    assert_eq!(
        state.presentation_animator.active_retained_visual(
            new_id.scene_node_id(),
            PresentationRetainedVisualKind::WindowLifecycle
        ),
        Some(new_id)
    );
    assert!(
        state
            .window_lifecycle_animator
            .sample(new_id, AnimationTime::from_nanos(100_000_000))
            .is_some()
    );
}

#[test]
fn failed_minimize_install_rolls_back_identity_without_taking_over_previous_state() {
    let (mut state, window_id) = ssd_test_state(405);
    state.lifecycle_animation_renderer_available = Some(true);
    let root_surface_id = 405;
    let group = visual_group(rect(384.0, 60.0, 832.0, 640.0));
    let retained_decoration = lifecycle_decoration(window_id, root_surface_id, 0x61);
    let replacement_decoration = lifecycle_decoration(window_id, root_surface_id, 0x62);

    state.begin_lifecycle_restore(
        window_id,
        root_surface_id,
        Some(group),
        ResolvedEffectScene::default(),
        vec![retained_decoration.clone()],
    );
    let scene_node_id = state
        .scene_node_id_for_window_group(window_id)
        .expect("window group SceneNode");
    let old_identity = active_lifecycle_identity(&state, scene_node_id);
    let old_payload = std::sync::Arc::clone(
        state
            .retained_lifecycle_payloads
            .get_exact(old_identity)
            .expect("previous payload"),
    );
    let now = AnimationTime::monotonic_now().expect("test monotonic time");
    state
        .presentation_animator
        .commit(
            crate::presentation_animation::PresentationTransactionRequest::geometry(
                now,
                vec![
                    crate::presentation_animation::PresentationGeometryMutation::new(
                        scene_node_id,
                        rect(0.0, 0.0, 80.0, 60.0),
                        rect(10.0, 0.0, 80.0, 60.0),
                        crate::presentation_animation::AnimationCurve::easing(
                            std::time::Duration::from_millis(200),
                            crate::presentation_animation::EasingCurve::Linear,
                        ),
                    ),
                ],
            ),
        )
        .expect("active Geometry transaction");
    let restore_sample = state.lifecycle_scene_sample_at(now);
    assert!(restore_sample.restore_suppresses_root(root_surface_id));
    assert_eq!(
        old_payload
            .frozen_decoration
            .as_ref()
            .expect("retained frozen SSD")
            .scene_snapshot()
            .visual_signature(),
        retained_decoration.scene_snapshot().visual_signature()
    );
    state.window_lifecycle_animator.fail_next_start_for_test();

    state.begin_lifecycle_minimize(
        window_id,
        root_surface_id,
        Some(rect(400.0, 100.0, 800.0, 600.0)),
        Some(rect(400.0, 100.0, 800.0, 600.0)),
        Some(group),
        ResolvedEffectScene::default(),
        vec![replacement_decoration],
    );

    assert_eq!(state.window_lifecycle_animator.active_count(), 1);
    assert_eq!(
        state.presentation_animator.active_retained_visual(
            scene_node_id,
            PresentationRetainedVisualKind::WindowLifecycle
        ),
        Some(old_identity)
    );
    assert!(
        state
            .presentation_animator
            .has_geometry_track(scene_node_id)
    );
    assert_eq!(state.presentation_animator.transaction_count(), 2);
    assert!(std::sync::Arc::ptr_eq(
        state
            .retained_lifecycle_payloads
            .get_exact(old_identity)
            .expect("failed reversal leaves old payload mapped"),
        &old_payload
    ));
    assert!(
        state
            .presentation_animator
            .transaction_record(old_identity.transaction_id())
            .is_some()
    );
    assert_eq!(
        state
            .retained_lifecycle_payloads
            .get_exact(old_identity)
            .expect("failed reversal preserves exact payload")
            .frozen_decoration
            .as_ref()
            .expect("failed reversal preserves frozen SSD")
            .scene_snapshot()
            .visual_signature(),
        retained_decoration.scene_snapshot().visual_signature()
    );
    assert!(
        state
            .lifecycle_scene_sample_at(now)
            .restore_suppresses_root(root_surface_id)
    );
}

#[test]
fn successful_minimize_lamp_cancels_window_scale_geometry_track() {
    let root_surface_id = 409;
    let (mut state, window_id) = ssd_test_state(root_surface_id);
    super::window_open_animation_tests::set_window_open_preset(
        &mut state,
        crate::animation_control::AnimationPreset::Astrea,
    );
    state.presentation_animator.set_enabled(true);
    state.lifecycle_animation_renderer_available = Some(true);
    assert!(state.maybe_begin_window_open_animation(root_surface_id));
    let scene_node_id = state
        .scene_node_id_for_window_group(window_id)
        .expect("window group node");
    assert!(
        state
            .presentation_animator
            .has_geometry_track(scene_node_id)
    );
    assert!(state.presentation_animator.has_opacity_track(scene_node_id));

    state.begin_lifecycle_minimize(
        window_id,
        root_surface_id,
        Some(rect(384.0, 60.0, 832.0, 640.0)),
        Some(rect(384.0, 60.0, 832.0, 640.0)),
        Some(visual_group(rect(384.0, 60.0, 832.0, 640.0))),
        ResolvedEffectScene::default(),
        Vec::new(),
    );

    assert!(!state.presentation_animator.has_track(scene_node_id));
    let identity = active_lifecycle_identity(&state, scene_node_id);
    assert!(
        state
            .window_lifecycle_animator
            .sample(
                identity,
                AnimationTime::monotonic_now().expect("sample time")
            )
            .is_some()
    );
    assert!(
        state
            .retained_lifecycle_payloads
            .get_exact(identity)
            .is_some()
    );
}

fn activate_workspace_slide_with_minimize_effect(
    state: &mut CompositorState,
    window_id: WindowId,
    effect: crate::animation_control::AnimationEffect,
) {
    let target_workspace = crate::wm::WorkspaceId::new(2).expect("target workspace");
    assert!(state.move_window_family_to_workspace(window_id, target_workspace));
    let mut configuration = crate::animation_control::AnimationConfiguration {
        enabled: true,
        ..crate::animation_control::AnimationConfiguration::default()
    };
    configuration.overrides.insert(
        crate::animation_control::AnimationSlot::WorkspaceSwitch,
        crate::animation_control::AnimationEffect::WorkspaceSlide,
    );
    configuration.overrides.insert(
        crate::animation_control::AnimationSlot::WindowMinimize,
        effect,
    );
    state.lifecycle_animation_renderer_available = Some(true);
    state.lifecycle_squash_renderer_available = Some(true);
    state
        .set_animation_configuration(configuration)
        .expect("enable workspace slide and lifecycle effect");
    state.activate_workspace(target_workspace);
}

#[test]
fn workspace_switch_while_moving_a_window_still_slides() {
    let (mut state, window_id) = ssd_test_state(417);
    let root_surface_id = state
        .window(window_id)
        .expect("test window")
        .root_surface_id;
    let mut configuration = crate::animation_control::AnimationConfiguration {
        enabled: true,
        ..crate::animation_control::AnimationConfiguration::default()
    };
    configuration.overrides.insert(
        crate::animation_control::AnimationSlot::WorkspaceSwitch,
        crate::animation_control::AnimationEffect::WorkspaceSlide,
    );
    state
        .set_animation_configuration(configuration)
        .expect("enable workspace slide");
    state.window_interaction = Some(WindowInteraction {
        id: WindowInteractionId::new(901),
        window_id,
        root_surface_id,
        kind: WindowInteractionKind::Move,
        source: WindowInteractionSource::NativeBinding,
        trigger_button: Some(0x110),
        trigger_serial: None,
        pointer_motion_surface_id: None,
        start_pointer_x: 0.0,
        start_pointer_y: 0.0,
        start_placement: SurfacePlacement::absolute_root_at(0, 0),
        start_width: 800,
        start_height: 600,
        drag_committed: true,
        first_move_geometry_logged: false,
        resize_interaction_id: None,
        tiled_resize: false,
        decoration_owned: true,
    });

    state.activate_workspace(crate::wm::WorkspaceId::new(2).expect("target workspace"));

    assert!(state.workspace_presentation.transition().is_some());
    assert!(state.window_interaction.is_none());
}

#[test]
fn minimizing_with_lamp_during_workspace_slide_skips_retained_lifecycle_capture() {
    let (mut state, window_id) = ssd_test_state(416);
    activate_workspace_slide_with_minimize_effect(
        &mut state,
        window_id,
        crate::animation_control::AnimationEffect::MinimizeLamp,
    );
    let root_surface_id = state
        .window(window_id)
        .expect("test window")
        .root_surface_id;
    let scene_node_id = state
        .scene_node_id_for_window_group(window_id)
        .expect("window group node");
    assert!(state.workspace_presentation.transition().is_some());

    assert!(state.minimize_desktop_window(window_id));

    assert!(
        state
            .window(window_id)
            .expect("minimized window")
            .state
            .is_minimized()
    );
    assert!(state.workspace_presentation.transition().is_some());
    assert_eq!(
        state.presentation_animator.active_retained_visual(
            scene_node_id,
            PresentationRetainedVisualKind::WindowLifecycle,
        ),
        None
    );
    assert_eq!(state.window_lifecycle_animator.active_count(), 0);
    assert!(
        state
            .retained_lifecycle_payloads
            .windows_with_precapture()
            .is_empty()
    );
    assert!(
        state
            .renderable_surfaces
            .iter()
            .all(|surface| surface.surface_id != root_surface_id)
    );
}

#[test]
fn minimizing_with_squash_during_workspace_slide_skips_retained_lifecycle_capture() {
    let (mut state, window_id) = ssd_test_state(417);
    activate_workspace_slide_with_minimize_effect(
        &mut state,
        window_id,
        crate::animation_control::AnimationEffect::MinimizeSquash,
    );
    let scene_node_id = state
        .scene_node_id_for_window_group(window_id)
        .expect("window group node");
    assert!(state.workspace_presentation.transition().is_some());

    assert!(state.minimize_desktop_window(window_id));

    assert!(
        state
            .window(window_id)
            .expect("minimized window")
            .state
            .is_minimized()
    );
    assert!(state.workspace_presentation.transition().is_some());
    assert_eq!(
        state.presentation_animator.active_retained_visual(
            scene_node_id,
            PresentationRetainedVisualKind::WindowLifecycle,
        ),
        None
    );
    assert_eq!(state.window_lifecycle_animator.active_count(), 0);
    assert!(
        state
            .retained_lifecycle_payloads
            .windows_with_precapture()
            .is_empty()
    );
}

#[test]
fn restoring_during_workspace_slide_skips_retained_restore_and_keeps_live_translation() {
    let (mut state, window_id) = ssd_test_state(418);
    let target_workspace = crate::wm::WorkspaceId::new(2).expect("target workspace");
    assert!(state.move_window_family_to_workspace(window_id, target_workspace));

    state
        .set_animation_configuration(crate::animation_control::AnimationConfiguration {
            enabled: false,
            ..crate::animation_control::AnimationConfiguration::default()
        })
        .expect("disable lifecycle effects before minimizing fixture");
    assert!(state.minimize_desktop_window(window_id));
    assert!(
        state
            .window(window_id)
            .expect("minimized window")
            .state
            .is_minimized()
    );

    let mut configuration = crate::animation_control::AnimationConfiguration {
        enabled: true,
        ..crate::animation_control::AnimationConfiguration::default()
    };
    configuration.overrides.insert(
        crate::animation_control::AnimationSlot::WorkspaceSwitch,
        crate::animation_control::AnimationEffect::WorkspaceSlide,
    );
    configuration.overrides.insert(
        crate::animation_control::AnimationSlot::WindowRestore,
        crate::animation_control::AnimationEffect::MinimizeLamp,
    );
    state.lifecycle_animation_renderer_available = Some(true);
    state
        .set_animation_configuration(configuration)
        .expect("enable workspace slide and restore effect");
    state.activate_workspace(target_workspace);
    let scene_node_id = state
        .scene_node_id_for_window_group(window_id)
        .expect("window group node");
    assert!(state.workspace_presentation.transition().is_some());

    assert!(state.restore_minimized_desktop_window(window_id));

    assert!(
        !state
            .window(window_id)
            .expect("restored window")
            .state
            .is_minimized()
    );
    assert!(
        state
            .renderable_surfaces
            .iter()
            .any(|surface| surface.surface_id == 418)
    );
    assert!(state.workspace_presentation.transition().is_some());
    assert_eq!(
        state.presentation_animator.active_retained_visual(
            scene_node_id,
            PresentationRetainedVisualKind::WindowLifecycle,
        ),
        None
    );
    assert_eq!(state.window_lifecycle_animator.active_count(), 0);
    assert!(
        state
            .retained_lifecycle_payloads
            .windows_with_precapture()
            .is_empty()
    );

    let sampled_at = AnimationTime::from_nanos(
        AnimationTime::monotonic_now()
            .expect("sample time")
            .as_nanos()
            .saturating_add(100_000_000),
    );
    let scene = state
        .workspace_frame_presentation_scene_at(sampled_at)
        .expect("active workspace slide scene");
    assert!(
        scene
            .surfaces
            .iter()
            .any(|surface| surface.surface_id == 418)
    );
    let target_participant = scene
        .workspace_sample
        .as_ref()
        .expect("regular slide sample")
        .participants
        .iter()
        .find(|participant| participant.workspace == target_workspace)
        .expect("target workspace participant");
    assert_ne!(target_participant.translation_x, 0.0);
}

#[test]
fn failed_minimize_lamp_install_leaves_window_scale_geometry_active() {
    let root_surface_id = 410;
    let (mut state, window_id) = ssd_test_state(root_surface_id);
    super::window_open_animation_tests::set_window_open_preset(
        &mut state,
        crate::animation_control::AnimationPreset::Astrea,
    );
    state.presentation_animator.set_enabled(true);
    state.lifecycle_animation_renderer_available = Some(true);
    assert!(state.maybe_begin_window_open_animation(root_surface_id));
    let scene_node_id = state
        .scene_node_id_for_window_group(window_id)
        .expect("window group node");
    let geometry_transaction = state
        .presentation_animator
        .track_transaction(scene_node_id)
        .expect("Open Geometry transaction");
    assert_eq!(
        state
            .presentation_animator
            .opacity_track_transaction(scene_node_id),
        Some(geometry_transaction)
    );
    state.window_lifecycle_animator.fail_next_start_for_test();

    state.begin_lifecycle_minimize(
        window_id,
        root_surface_id,
        Some(rect(384.0, 60.0, 832.0, 640.0)),
        Some(rect(384.0, 60.0, 832.0, 640.0)),
        Some(visual_group(rect(384.0, 60.0, 832.0, 640.0))),
        ResolvedEffectScene::default(),
        Vec::new(),
    );

    assert_eq!(
        state.presentation_animator.track_transaction(scene_node_id),
        Some(geometry_transaction)
    );
    assert!(
        state
            .presentation_animator
            .has_geometry_track(scene_node_id)
    );
    assert!(state.presentation_animator.has_opacity_track(scene_node_id));
    assert_eq!(state.presentation_animator.transaction_count(), 1);
    assert_eq!(state.window_lifecycle_animator.active_count(), 0);
    assert_eq!(
        state.presentation_animator.active_retained_visual(
            scene_node_id,
            PresentationRetainedVisualKind::WindowLifecycle
        ),
        None
    );
}

#[test]
fn exhausted_identity_namespace_does_not_cancel_geometry_or_add_lifecycle_state() {
    for transaction_ids in [true, false] {
        let surface_id = if transaction_ids { 406 } else { 407 };
        let (mut state, window_id) = ssd_test_state(surface_id);
        state.lifecycle_animation_renderer_available = Some(true);
        let scene_node_id = state
            .scene_node_id_for_window_group(window_id)
            .expect("window group SceneNode");
        commit_geometry_track(&mut state, scene_node_id);
        exhaust_identity_allocator(&mut state, scene_node_id, transaction_ids);
        assert_eq!(state.presentation_animator.transaction_count(), 1);

        let group = visual_group(rect(384.0, 60.0, 832.0, 640.0));
        state.begin_lifecycle_minimize(
            window_id,
            surface_id,
            Some(rect(400.0, 100.0, 800.0, 600.0)),
            Some(rect(400.0, 100.0, 800.0, 600.0)),
            Some(group),
            ResolvedEffectScene::default(),
            vec![lifecycle_decoration(window_id, surface_id, 0x71)],
        );

        assert_eq!(state.window_lifecycle_animator.active_count(), 0);
        assert_eq!(state.presentation_animator.transaction_count(), 1);
        assert!(
            state
                .presentation_animator
                .has_geometry_track(scene_node_id)
        );
        assert!(
            state
                .lifecycle_scene_sample_at(AnimationTime::monotonic_now().unwrap())
                .samples
                .is_empty()
        );
    }
}

#[test]
fn missing_window_group_scene_node_does_not_create_lifecycle_identity_or_side_effects() {
    let window_id = WindowId::from_raw(408).expect("window id");
    let root_surface_id = 408;
    let mut state = CompositorState {
        lifecycle_animation_renderer_available: Some(true),
        ..Default::default()
    };
    let group = visual_group(rect(384.0, 60.0, 832.0, 640.0));

    state.begin_lifecycle_minimize(
        window_id,
        root_surface_id,
        Some(rect(400.0, 100.0, 800.0, 600.0)),
        Some(rect(400.0, 100.0, 800.0, 600.0)),
        Some(group),
        ResolvedEffectScene::default(),
        vec![lifecycle_decoration(window_id, root_surface_id, 0x72)],
    );
    state.begin_lifecycle_restore(
        window_id,
        root_surface_id,
        Some(group),
        ResolvedEffectScene::default(),
        vec![lifecycle_decoration(window_id, root_surface_id, 0x73)],
    );

    assert_eq!(state.window_lifecycle_animator.active_count(), 0);
    assert_eq!(state.presentation_animator.transaction_count(), 0);
    assert!(
        state
            .lifecycle_scene_sample_at(AnimationTime::monotonic_now().unwrap())
            .samples
            .is_empty()
    );
}

#[test]
fn cancel_teardown_and_renderer_unavailable_retire_exact_members() {
    let (mut cancelled, cancelled_window) = ssd_test_state(409);
    cancelled.lifecycle_animation_renderer_available = Some(true);
    let root_surface_id = 409;
    cancelled.begin_lifecycle_restore(
        cancelled_window,
        root_surface_id,
        Some(visual_group(rect(384.0, 60.0, 832.0, 640.0))),
        ResolvedEffectScene::default(),
        Vec::new(),
    );
    let cancelled_node = cancelled
        .scene_node_id_for_window_group(cancelled_window)
        .expect("window group SceneNode");
    let cancelled_identity = active_lifecycle_identity(&cancelled, cancelled_node);
    cancelled.lifecycle_cancel_window(cancelled_window);
    assert_eq!(cancelled.window_lifecycle_animator.active_count(), 0);
    assert!(!cancelled.lifecycle_root_restore_suppressed(root_surface_id));
    assert_eq!(
        cancelled.presentation_animator.active_retained_visual(
            cancelled_identity.scene_node_id(),
            PresentationRetainedVisualKind::WindowLifecycle
        ),
        None
    );
    assert!(
        cancelled
            .presentation_animator
            .transaction_record(cancelled_identity.transaction_id())
            .is_none()
    );
    assert!(
        cancelled
            .retained_lifecycle_payloads
            .get_exact(cancelled_identity)
            .is_none()
    );

    let (mut torn_down, teardown_window) = ssd_test_state(410);
    torn_down.lifecycle_animation_renderer_available = Some(true);
    torn_down.begin_lifecycle_restore(
        teardown_window,
        410,
        Some(visual_group(rect(384.0, 60.0, 832.0, 640.0))),
        ResolvedEffectScene::default(),
        Vec::new(),
    );
    let teardown_node = torn_down
        .scene_node_id_for_window_group(teardown_window)
        .expect("window group SceneNode");
    let teardown_identity = active_lifecycle_identity(&torn_down, teardown_node);
    assert!(torn_down.remove_desktop_window(teardown_window).is_some());
    assert_eq!(torn_down.window_lifecycle_animator.active_count(), 0);
    assert_eq!(
        torn_down.presentation_animator.active_retained_visual(
            teardown_identity.scene_node_id(),
            PresentationRetainedVisualKind::WindowLifecycle
        ),
        None
    );
    assert!(
        torn_down
            .presentation_animator
            .transaction_record(teardown_identity.transaction_id())
            .is_none()
    );
    assert!(
        torn_down
            .retained_lifecycle_payloads
            .get_exact(teardown_identity)
            .is_none()
    );

    let (mut unavailable, unavailable_window) = ssd_test_state(411);
    unavailable.lifecycle_animation_renderer_available = Some(true);
    unavailable.begin_lifecycle_restore(
        unavailable_window,
        411,
        Some(visual_group(rect(384.0, 60.0, 832.0, 640.0))),
        ResolvedEffectScene::default(),
        Vec::new(),
    );
    let unavailable_node = unavailable
        .scene_node_id_for_window_group(unavailable_window)
        .expect("window group SceneNode");
    let unavailable_identity = active_lifecycle_identity(&unavailable, unavailable_node);
    let second_scene_node = crate::core::SceneNodeId::from_raw(9_411).expect("second SceneNode");
    let second_started_at = AnimationTime::monotonic_now().expect("monotonic test time");
    let second_identity = unavailable
        .presentation_animator
        .begin_retained_visual(
            second_scene_node,
            PresentationRetainedVisualKind::WindowLifecycle,
            second_started_at,
        )
        .expect("second lifecycle reservation");
    unavailable
        .presentation_animator
        .activate_retained_visual_exact(second_identity)
        .expect("activate second lifecycle owner");
    unavailable
        .window_lifecycle_animator
        .start_or_reverse(
            LifecycleMotionRequest {
                presentation_identity: second_identity,
                direction: LifecycleDirection::Minimize,
                effect: crate::window_lifecycle_animation::LifecycleEffectKind::Lamp,
                canonical_opacity: 1.0,
            },
            None,
            second_started_at,
            1.0,
        )
        .expect("second lifecycle executor");
    let physical_at = AnimationTime::monotonic_now().expect("physical sample time");
    let physical =
        LifecycleFrameSnapshot::from_sample(&unavailable.lifecycle_scene_sample_at(physical_at));
    unavailable.publish_presented_lifecycle(23, &physical);
    let confirmed_physical = unavailable
        .presented_lifecycle_physical
        .snapshot_for_test()
        .clone();
    assert_eq!(
        unavailable
            .presentation_animator
            .active_retained_visuals(PresentationRetainedVisualKind::WindowLifecycle)
            .len(),
        2
    );
    unavailable.set_lifecycle_animation_renderer_available(false);
    assert_eq!(unavailable.window_lifecycle_animator.active_count(), 0);
    assert!(
        unavailable
            .presentation_animator
            .active_retained_visuals(PresentationRetainedVisualKind::WindowLifecycle)
            .is_empty()
    );
    assert_eq!(
        unavailable.presentation_animator.active_retained_visual(
            unavailable_identity.scene_node_id(),
            PresentationRetainedVisualKind::WindowLifecycle
        ),
        None
    );
    assert!(
        unavailable
            .presentation_animator
            .transaction_record(unavailable_identity.transaction_id())
            .is_none()
    );
    assert!(
        unavailable
            .retained_lifecycle_payloads
            .get_exact(unavailable_identity)
            .is_none()
    );
    assert!(
        unavailable
            .presentation_animator
            .transaction_record(second_identity.transaction_id())
            .is_none()
    );
    assert!(
        unavailable
            .retained_lifecycle_payloads
            .get_exact(second_identity)
            .is_none()
    );
    assert_eq!(
        unavailable.presented_lifecycle_physical.snapshot_for_test(),
        &confirmed_physical
    );
    assert_eq!(unavailable.presented_lifecycle_physical.frame_id(), 23);
    assert!(unavailable.lifecycle_animation_has_pending_visible());
}

#[path = "lifecycle_precapture_tests.rs"]
mod precapture_tests;

#[path = "lifecycle_payload_tests.rs"]
mod payload_tests;

#[test]
fn restoring_a_minimized_window_brings_it_to_the_active_workspace() {
    {
        let (mut state, window_id) = ssd_test_state(431);
        assert!(state.minimize_desktop_window(window_id));
        let workspace_two = crate::wm::WorkspaceId::new(2).unwrap();
        assert!(matches!(
            state.activate_workspace(workspace_two),
            crate::wm::WorkspaceSwitchOutcome::Changed { .. }
        ));

        assert!(state.restore_minimized_desktop_window(window_id));

        assert_eq!(state.active_workspace(), workspace_two);
        assert_eq!(
            state
                .window(window_id)
                .and_then(|window| window.management)
                .map(|management| management.location()),
            Some(crate::wm::WorkspaceLocation::Regular(workspace_two))
        );
        assert!(state.window_is_visible_in_active_scene(window_id));
        assert!(
            !state
                .window(window_id)
                .expect("restored window")
                .state
                .is_minimized()
        );
    }
}

#[test]
fn restore_at_places_the_visible_frame_at_the_drop_point_without_lifecycle() {
    let (mut state, window_id) = ssd_test_state(433);
    assert!(state.set_output_size(1600, 900));
    state
        .set_animation_configuration(crate::animation_control::AnimationConfiguration {
            enabled: false,
            ..crate::animation_control::AnimationConfiguration::default()
        })
        .expect("disable lifecycle effects before minimizing fixture");
    assert!(state.minimize_desktop_window(window_id));
    let mut configuration = crate::animation_control::AnimationConfiguration {
        enabled: true,
        ..crate::animation_control::AnimationConfiguration::default()
    };
    configuration.overrides.insert(
        crate::animation_control::AnimationSlot::WindowRestore,
        crate::animation_control::AnimationEffect::MinimizeLamp,
    );
    state.lifecycle_animation_renderer_available = Some(true);
    state
        .set_animation_configuration(configuration)
        .expect("enable the restore effect");
    let scene_node_id = state
        .scene_node_id_for_window_group(window_id)
        .expect("window group node");

    assert_eq!(
        state.restore_minimized_desktop_window_at_outcome(window_id, 240, 180),
        WindowActionOutcome::Changed
    );

    assert!(
        !state
            .window(window_id)
            .expect("restored window")
            .state
            .is_minimized()
    );
    assert_eq!(
        state.presentation_animator.active_retained_visual(
            scene_node_id,
            PresentationRetainedVisualKind::WindowLifecycle,
        ),
        None,
        "a window dropped from the Dock appears in place, without the lamp"
    );
    let geometry = state
        .current_visual_root_window_geometry(433)
        .or_else(|| state.current_root_window_geometry(433))
        .expect("restored geometry");
    let visual = state
        .presentation_rect_for_geometry(433, geometry)
        .expect("restored visual rect");
    assert_eq!((visual.x().round(), visual.y().round()), (240.0, 180.0));
    assert_eq!(
        state.restore_minimized_desktop_window_at_outcome(window_id, 0, 0),
        WindowActionOutcome::NoChange
    );
}

#[test]
fn restore_at_places_the_decorated_frame_captured_by_the_minimize_snapshot() {
    let (mut state, window_id) = ssd_test_state(435);
    assert!(state.set_output_size(1600, 900));
    let mut configuration = crate::animation_control::AnimationConfiguration {
        enabled: true,
        ..crate::animation_control::AnimationConfiguration::default()
    };
    configuration.overrides.insert(
        crate::animation_control::AnimationSlot::WindowMinimize,
        crate::animation_control::AnimationEffect::MinimizeLamp,
    );
    state.lifecycle_animation_renderer_available = Some(true);
    state
        .set_animation_configuration(configuration)
        .expect("enable the minimize effect");
    let client_before = {
        let geometry = state
            .current_visual_root_window_geometry(435)
            .or_else(|| state.current_root_window_geometry(435))
            .expect("mapped geometry");
        state
            .presentation_rect_for_geometry(435, geometry)
            .expect("mapped visual rect")
    };
    assert!(state.minimize_desktop_window(window_id));
    settle_lifecycle_transition(&mut state, window_id);
    let frame = state
        .window(window_id)
        .and_then(|window| window.state.minimized_visual_snapshot())
        .map(|snapshot| snapshot.source_visual_rect)
        .expect("settled minimize keeps the decorated frame snapshot");
    let preview = state.window_preview_source(window_id, 4096, 4096).unwrap();
    assert_eq!(
        (
            f64::from(preview.window_width),
            f64::from(preview.window_height)
        ),
        (frame.width(), frame.height())
    );
    let titlebar = client_before.y() - frame.y();
    assert!(titlebar > 0.0, "the SSD frame extends above the client");

    assert_eq!(
        state.restore_minimized_desktop_window_at_outcome(window_id, 240, 180),
        WindowActionOutcome::Changed
    );

    let geometry = state
        .current_visual_root_window_geometry(435)
        .or_else(|| state.current_root_window_geometry(435))
        .expect("restored geometry");
    let client = state
        .presentation_rect_for_geometry(435, geometry)
        .expect("restored visual rect");
    assert_eq!(
        (client.x().round(), client.y().round()),
        (240.0 + client_before.x() - frame.x(), 180.0 + titlebar)
    );
}
