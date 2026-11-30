use super::*;
use crate::compositor::window_state::{
    NormalRestoreGeometryObservation, NormalRestoreGeometrySource,
};
use crate::wm::layout::TiledResizeHandle;
use crate::wm::{LayoutMembership, WindowManagementState, WorkspaceId, WorkspaceLocation};
use std::num::NonZeroU64;
use std::os::unix::net::UnixStream;
use std::sync::Arc;

#[test]
fn fullscreen_window_interaction_eligibility_rejects_move_and_all_resize_edges() {
    assert!(!window_interaction_allowed_for_mode(
        ToplevelMode::Fullscreen,
        WindowInteractionKind::Move,
    ));
    for edges in [
        ResizeEdges::new(true, false, false, false),
        ResizeEdges::new(false, false, false, true),
        ResizeEdges::new(false, true, false, false),
        ResizeEdges::new(false, false, true, false),
        ResizeEdges::new(true, false, true, false),
        ResizeEdges::new(true, false, false, true),
        ResizeEdges::new(false, true, true, false),
        ResizeEdges::BOTTOM_RIGHT,
    ] {
        assert!(!window_interaction_allowed_for_mode(
            ToplevelMode::Fullscreen,
            WindowInteractionKind::Resize(edges),
        ));
    }
    assert!(window_interaction_allowed_for_mode(
        ToplevelMode::Normal,
        WindowInteractionKind::Move,
    ));
}

#[test]
fn maximized_window_interaction_eligibility_rejects_resize() {
    assert!(window_interaction_allowed_for_mode(
        ToplevelMode::Maximized,
        WindowInteractionKind::Move,
    ));
    assert!(!window_interaction_allowed_for_mode(
        ToplevelMode::Maximized,
        WindowInteractionKind::Resize(ResizeEdges::BOTTOM_RIGHT),
    ));
}

#[test]
fn deferred_unknown_restore_waits_for_ack_boundary_and_anchors_to_latest_pointer() {
    for (xdg_x, xdg_y) in [(0, 0), (10, 10)] {
        let root_surface_id = 250 + xdg_x as u32;
        let mut state = CompositorState::new(None);
        let window_id = state.allocate_window_id().expect("window id");
        state
            .insert_desktop_window(DesktopWindow::new_xdg(window_id, root_surface_id))
            .expect("XDG toplevel window");
        let physical = WindowGeometry::new(SurfacePlacement::absolute_root_at(0, 45), 1_920, 955);
        let root_geometry = XdgWindowGeometry::new(xdg_x, xdg_y, 1_920, 955);
        state.set_test_effective_xdg_window_geometry(root_surface_id, root_geometry);
        let mut root_surface = test_renderable_surface(root_surface_id, 1_920, 955);
        root_surface.placement = physical.placement;
        state.append_renderable_surface(root_surface);
        state.store_surface_placement(root_surface_id, physical.placement);
        state.install_toplevel_visual_geometry(root_surface_id, physical);
        state.install_xdg_mode_transition_response_fence(root_surface_id, physical, 77);
        state
            .window_mut(window_id)
            .expect("window")
            .state
            .set_mode(ToplevelMode::Normal);
        state
            .window_mut(window_id)
            .expect("window")
            .state
            .capture_restore_geometry(WindowGeometry::new(
                SurfacePlacement::absolute_root_at(72, 72),
                0,
                0,
            ));

        let interaction_id = WindowInteractionId::new(13);
        state.window_interaction = Some(WindowInteraction {
            id: interaction_id,
            window_id,
            root_surface_id,
            kind: WindowInteractionKind::Move,
            source: WindowInteractionSource::NativeBinding,
            trigger_button: Some(0x110),
            trigger_serial: None,
            pointer_motion_surface_id: None,
            start_pointer_x: 960.0,
            start_pointer_y: 145.0,
            start_placement: physical.placement,
            start_width: physical.width,
            start_height: physical.height,
            drag_committed: false,
            first_move_geometry_logged: false,
            resize_interaction_id: None,
            tiled_resize: false,
            decoration_owned: false,
        });
        state.pending_normal_restores.insert(
            root_surface_id,
            PendingNormalRestore {
                root_surface_id,
                window_id,
                configure_serial: 77,
                restore_placement: SurfacePlacement::absolute_root_at(72, 72),
                policy: PendingNormalRestorePolicy::InteractivePointer {
                    horizontal_ratio: 0.5,
                    vertical_offset: 100.0,
                    latest_pointer_x: 1_100.0,
                    latest_pointer_y: 330.0,
                    interaction_id: Some(interaction_id),
                },
                response_commit_sequence: None,
            },
        );
        let response_geometry = XdgWindowGeometry::new(xdg_x, xdg_y, 2_010, 1_170);

        assert!(!state.qualify_pending_normal_restore_response(
            root_surface_id,
            SurfaceCommitSequence(5),
        ));
        state
            .toplevel_visual_geometries
            .get_mut(&root_surface_id)
            .expect("visual geometry")
            .xdg_mode_transition_fence
            .as_mut()
            .expect("response fence")
            .ack_commit_sequence_floor = Some(SurfaceCommitSequence(5));
        assert!(!state.qualify_pending_normal_restore_response(
            root_surface_id,
            SurfaceCommitSequence(5),
        ));
        assert!(state.qualify_pending_normal_restore_response(
            root_surface_id,
            SurfaceCommitSequence(6),
        ));
        assert_eq!(
            state.pending_normal_restores[&root_surface_id].response_commit_sequence,
            Some(SurfaceCommitSequence(6))
        );

        state.set_test_effective_xdg_window_geometry(root_surface_id, response_geometry);
        assert!(state.try_finalize_pending_normal_restore_from_committed_state(root_surface_id));
        state.update_toplevel_visual_render_assignment_after_root_commit(
            root_surface_id,
            SurfaceCommitSequence(6),
        );

        let expected_frame =
            WindowGeometry::new(SurfacePlacement::absolute_root_at(95, 230), 2_010, 1_170);
        assert_eq!(
            state.surface_placement(root_surface_id),
            expected_frame.placement
        );
        assert_eq!(
            state.current_root_window_geometry(root_surface_id),
            Some(expected_frame)
        );
        let expected_root_render = super::window_resize::derive_root_render_placement(
            expected_frame.placement,
            Some(response_geometry),
        );
        assert_eq!(
            state
                .renderable_surfaces
                .iter()
                .find(|surface| surface.surface_id == root_surface_id)
                .and_then(|surface| surface.render_placement),
            Some(expected_root_render)
        );
        assert_eq!(
            expected_root_render.local_x + xdg_x,
            expected_frame.placement.local_x
        );
        assert_eq!(
            expected_root_render.local_y + xdg_y,
            expected_frame.placement.local_y
        );
        let interaction = state.window_interaction.expect("active interaction");
        assert_eq!(interaction.start_placement, expected_frame.placement);
        assert_eq!(
            (interaction.start_pointer_x, interaction.start_pointer_y),
            (1_100.0, 330.0)
        );
        assert_eq!(
            (interaction.start_width, interaction.start_height),
            (2_010, 1_170)
        );
        assert!(state.pending_normal_restores.is_empty());
        assert_eq!(
            state
                .toplevel_window_state(root_surface_id)
                .and_then(WindowState::normal_restore_target),
            None
        );
        let _ = state.update_window_interaction_by_id_for_input(interaction_id, 1_110.0, 330.0);
        assert!(state.flush_pending_floating_interaction_geometry());
        assert_eq!(
            state.surface_placement(root_surface_id),
            SurfacePlacement::absolute_root_at(105, 230),
            "first post-response pointer delta must be applied once"
        );
    }
}

#[test]
fn unknown_restore_uses_persistent_explicit_geometry_without_repeated_request() {
    let root_surface_id = 268;
    let mut state = CompositorState::new(None);
    let window_id = state.allocate_window_id().expect("window id");
    state
        .insert_desktop_window(DesktopWindow::new_xdg(window_id, root_surface_id))
        .expect("XDG toplevel window");

    let physical = WindowGeometry::new(SurfacePlacement::absolute_root_at(0, 45), 1_920, 955);
    let explicit_geometry = XdgWindowGeometry::new(10, 10, 520, 410);
    let mut root_surface = test_renderable_surface(root_surface_id, 1_920, 955);
    root_surface.placement = physical.placement;
    state.append_renderable_surface(root_surface);
    state.store_surface_placement(root_surface_id, physical.placement);
    state.install_toplevel_visual_geometry(root_surface_id, physical);
    state.set_test_effective_xdg_window_geometry(root_surface_id, explicit_geometry);
    state.install_xdg_mode_transition_response_fence(root_surface_id, physical, 89);
    state
        .toplevel_visual_geometries
        .get_mut(&root_surface_id)
        .expect("visual geometry")
        .xdg_mode_transition_fence
        .as_mut()
        .expect("response fence")
        .ack_commit_sequence_floor = Some(SurfaceCommitSequence(5));
    state.pending_normal_restores.insert(
        root_surface_id,
        PendingNormalRestore {
            root_surface_id,
            window_id,
            configure_serial: 89,
            restore_placement: SurfacePlacement::absolute_root_at(72, 72),
            policy: PendingNormalRestorePolicy::StoredPlacement,
            response_commit_sequence: None,
        },
    );

    // Commit B carries no new set_window_geometry request. The explicit
    // geometry committed earlier remains the restore-size authority.
    assert!(
        state.qualify_pending_normal_restore_response(root_surface_id, SurfaceCommitSequence(6),)
    );
    assert!(state.try_finalize_pending_normal_restore_from_committed_state(root_surface_id));
    assert_eq!(
        state.current_root_window_geometry(root_surface_id),
        Some(WindowGeometry::new(
            SurfacePlacement::absolute_root_at(72, 72),
            520,
            410,
        ))
    );
    assert_eq!(
        state.committed_explicit_effective_xdg_geometry(root_surface_id),
        Some(explicit_geometry)
    );
    assert!(state.pending_normal_restores.is_empty());
}

#[test]
fn qualified_bufferless_restore_waits_for_later_committed_implicit_geometry() {
    let root_surface_id = 269;
    let mut state = CompositorState::new(None);
    let window_id = state.allocate_window_id().expect("window id");
    state
        .insert_desktop_window(DesktopWindow::new_xdg(window_id, root_surface_id))
        .expect("XDG toplevel window");
    let physical = WindowGeometry::new(SurfacePlacement::absolute_root_at(0, 45), 1_920, 955);
    let mut root_surface = test_renderable_surface(root_surface_id, 1, 1);
    root_surface.placement = physical.placement;
    root_surface.width = 0;
    root_surface.height = 0;
    state.append_renderable_surface(root_surface);
    state.store_surface_placement(root_surface_id, physical.placement);
    state.install_toplevel_visual_geometry(root_surface_id, physical);
    state.install_xdg_mode_transition_response_fence(root_surface_id, physical, 90);
    state
        .toplevel_visual_geometries
        .get_mut(&root_surface_id)
        .expect("visual geometry")
        .xdg_mode_transition_fence
        .as_mut()
        .expect("response fence")
        .ack_commit_sequence_floor = Some(SurfaceCommitSequence(5));
    state.pending_normal_restores.insert(
        root_surface_id,
        PendingNormalRestore {
            root_surface_id,
            window_id,
            configure_serial: 90,
            restore_placement: SurfacePlacement::absolute_root_at(72, 72),
            policy: PendingNormalRestorePolicy::StoredPlacement,
            response_commit_sequence: None,
        },
    );

    assert!(
        state.qualify_pending_normal_restore_response(root_surface_id, SurfaceCommitSequence(6),)
    );
    assert!(!state.try_finalize_pending_normal_restore_from_committed_state(root_surface_id));
    assert_eq!(
        state.pending_normal_restores[&root_surface_id].response_commit_sequence,
        Some(SurfaceCommitSequence(6))
    );

    let root_surface = state
        .renderable_surfaces
        .iter_mut()
        .find(|surface| surface.surface_id == root_surface_id)
        .expect("root renderable surface");
    root_surface.width = 800;
    root_surface.height = 600;
    assert!(state.try_finalize_pending_normal_restore_from_committed_state(root_surface_id));
    assert_eq!(
        state.current_visual_root_window_geometry(root_surface_id),
        Some(WindowGeometry::new(
            SurfacePlacement::absolute_root_at(72, 72),
            800,
            600,
        ))
    );
    assert_eq!(
        state.committed_explicit_effective_xdg_geometry(root_surface_id),
        None
    );
    assert!(state.pending_normal_restores.is_empty());
}

#[test]
fn unknown_restore_finalizes_only_after_the_surface_tree_publication_boundary() {
    let root_surface_id = 271;
    let child_surface_id = 272;
    let mut state = CompositorState::new(None);
    super::window_open_animation_tests::set_window_open_preset(
        &mut state,
        crate::animation_control::AnimationPreset::Astrea,
    );
    let window_id = state.allocate_window_id().expect("window id");
    state
        .insert_desktop_window(DesktopWindow::new_xdg(window_id, root_surface_id))
        .expect("XDG toplevel window");

    let physical = WindowGeometry::new(SurfacePlacement::absolute_root_at(0, 45), 1_920, 955);
    let mut root_surface = test_renderable_surface(root_surface_id, 400, 300);
    root_surface.placement = physical.placement;
    state.append_renderable_surface(root_surface);
    state.append_renderable_surface(test_renderable_surface(child_surface_id, 200, 150));
    state.store_surface_placement(
        child_surface_id,
        SurfacePlacement::subsurface(root_surface_id, 500, 0),
    );
    state.surface_role_lifecycles.insert(
        child_surface_id,
        super::roles::SurfaceRoleLifecycle {
            permanent: Some(super::roles::PermanentSurfaceRole::Subsurface),
            live_instance: Some(super::roles::LiveRoleInstance::Subsurface {
                parent_id: root_surface_id,
            }),
            xdg_association: false,
        },
    );
    state.store_surface_placement(root_surface_id, physical.placement);
    state.install_toplevel_visual_geometry(root_surface_id, physical);
    state
        .surface_presentation_generations
        .insert(root_surface_id, 1);
    state
        .surface_presentation_generations
        .insert(child_surface_id, 1);
    state.rebuild_active_scene_view();
    state.presentation_animator.set_enabled(true);
    let scene_node_id = state
        .scene_node_id_for_window_group(window_id)
        .expect("window group node");
    assert!(state.maybe_begin_window_open_animation(root_surface_id));
    let open_transaction = state
        .presentation_animator
        .track_transaction(scene_node_id)
        .expect("WindowOpen geometry transaction");
    let initial_open_target = state
        .presentation_rect_for_geometry(root_surface_id, physical)
        .expect("initial WindowOpen target");
    state.install_xdg_mode_transition_response_fence(root_surface_id, physical, 91);
    assert!(
        state
            .presentation_animator
            .has_geometry_track(scene_node_id),
        "installing the configure response fence for unchanged geometry must preserve WindowOpen"
    );
    assert_eq!(
        state.presentation_animator.track_transaction(scene_node_id),
        Some(open_transaction)
    );
    assert_eq!(
        state
            .presentation_animator
            .opacity_track_transaction(scene_node_id),
        Some(open_transaction)
    );
    state
        .toplevel_visual_geometries
        .get_mut(&root_surface_id)
        .expect("visual geometry")
        .xdg_mode_transition_fence
        .as_mut()
        .expect("response fence")
        .ack_commit_sequence_floor = Some(SurfaceCommitSequence(5));
    state.pending_normal_restores.insert(
        root_surface_id,
        PendingNormalRestore {
            root_surface_id,
            window_id,
            configure_serial: 91,
            restore_placement: SurfacePlacement::absolute_root_at(72, 72),
            policy: PendingNormalRestorePolicy::StoredPlacement,
            response_commit_sequence: None,
        },
    );

    let render_generation_before_tree = state.render_generation;
    state.begin_surface_tree_publication();
    assert!(
        state.qualify_pending_normal_restore_response(root_surface_id, SurfaceCommitSequence(6),)
    );
    assert!(!state.try_finalize_pending_normal_restore_from_committed_state(root_surface_id));
    assert!(state.pending_normal_restores.contains_key(&root_surface_id));
    assert_eq!(
        state.current_visual_root_window_geometry(root_surface_id),
        Some(physical)
    );

    let root_surface = state
        .renderable_surfaces
        .iter_mut()
        .find(|surface| surface.surface_id == root_surface_id)
        .expect("root renderable surface");
    root_surface.width = 500;
    root_surface.height = 400;
    state.store_surface_placement(
        child_surface_id,
        SurfacePlacement::subsurface(root_surface_id, 350, -20),
    );
    let child_surface = state
        .renderable_surfaces
        .iter_mut()
        .find(|surface| surface.surface_id == child_surface_id)
        .expect("child renderable surface");
    child_surface.width = 250;
    child_surface.height = 150;

    state.finish_surface_tree_publication();

    assert_eq!(
        state.render_generation, render_generation_before_tree,
        "restore finalization must not create a second tree generation"
    );
    assert_eq!(
        state.normal_restore_geometry_observation(root_surface_id),
        Some(NormalRestoreGeometryObservation {
            geometry: XdgWindowGeometry::new(0, -20, 600, 420),
            source: NormalRestoreGeometrySource::ImplicitSurfaceTree,
        })
    );
    assert_eq!(
        state.current_visual_root_window_geometry(root_surface_id),
        Some(WindowGeometry::new(
            SurfacePlacement::absolute_root_at(72, 72),
            600,
            420,
        ))
    );
    let final_geometry = WindowGeometry::new(SurfacePlacement::absolute_root_at(72, 72), 600, 420);
    let final_target = state
        .presentation_rect_for_geometry(root_surface_id, final_geometry)
        .expect("final WindowOpen target");
    assert_ne!(final_target, initial_open_target);
    assert!(
        state
            .presentation_animator
            .has_geometry_track(scene_node_id)
    );
    assert!(state.presentation_animator.has_opacity_track(scene_node_id));
    let final_open_transaction = state
        .presentation_animator
        .track_transaction(scene_node_id)
        .expect("retargeted WindowOpen geometry transaction");
    assert_ne!(final_open_transaction, open_transaction);
    assert_eq!(
        state
            .presentation_animator
            .opacity_track_transaction(scene_node_id),
        Some(final_open_transaction)
    );
    assert_eq!(
        state
            .presentation_animator
            .sample_for_scene_node(scene_node_id, AnimationTime::from_nanos(u64::MAX))
            .expect("retargeted WindowOpen sample")
            .rect,
        final_target
    );
    assert_eq!(
        state
            .renderable_surfaces
            .iter()
            .find(|surface| surface.surface_id == root_surface_id)
            .and_then(|surface| surface.render_placement),
        Some(SurfacePlacement::absolute_root_at(72, 92))
    );
    assert!(state.pending_normal_restores.is_empty());
}

#[test]
fn cancelled_unknown_restore_cannot_apply_a_late_client_commit() {
    let root_surface_id = 270;
    let mut state = CompositorState::new(None);
    let window_id = state.allocate_window_id().expect("window id");
    state
        .insert_desktop_window(DesktopWindow::new_xdg(window_id, root_surface_id))
        .expect("XDG toplevel window");
    let physical = WindowGeometry::new(SurfacePlacement::absolute_root_at(0, 45), 1_920, 955);
    let mut root_surface = test_renderable_surface(root_surface_id, 1_920, 955);
    root_surface.placement = physical.placement;
    state.append_renderable_surface(root_surface);
    state.store_surface_placement(root_surface_id, physical.placement);
    state.install_toplevel_visual_geometry(root_surface_id, physical);
    state.install_xdg_mode_transition_response_fence(root_surface_id, physical, 80);
    state.pending_normal_restores.insert(
        root_surface_id,
        PendingNormalRestore {
            root_surface_id,
            window_id,
            configure_serial: 80,
            restore_placement: SurfacePlacement::absolute_root_at(72, 72),
            policy: PendingNormalRestorePolicy::StoredPlacement,
            response_commit_sequence: None,
        },
    );
    state
        .toplevel_visual_geometries
        .get_mut(&root_surface_id)
        .expect("visual geometry")
        .xdg_mode_transition_fence
        .as_mut()
        .expect("response fence")
        .ack_commit_sequence_floor = Some(SurfaceCommitSequence(5));

    assert!(state.cancel_pending_normal_restore(root_surface_id, "test_unmap"));
    let response = XdgWindowGeometry::new(0, 0, 800, 600);
    state.set_test_effective_xdg_window_geometry(root_surface_id, response);
    assert!(
        !state.qualify_pending_normal_restore_response(root_surface_id, SurfaceCommitSequence(6),)
    );
    assert_eq!(state.surface_placement(root_surface_id), physical.placement);
    assert!(state.pending_normal_restores.is_empty());
}

#[test]
fn released_unknown_restore_finishes_at_last_pointer_anchor_without_resuming_move() {
    let root_surface_id = 275;
    let mut state = CompositorState::new(None);
    let window_id = state.allocate_window_id().expect("window id");
    state
        .insert_desktop_window(DesktopWindow::new_xdg(window_id, root_surface_id))
        .expect("XDG toplevel window");
    let physical = WindowGeometry::new(SurfacePlacement::absolute_root_at(0, 45), 1_920, 955);
    let mut root_surface = test_renderable_surface(root_surface_id, 1_920, 955);
    root_surface.placement = physical.placement;
    state.append_renderable_surface(root_surface);
    state.store_surface_placement(root_surface_id, physical.placement);
    state.install_toplevel_visual_geometry(root_surface_id, physical);
    state.install_xdg_mode_transition_response_fence(root_surface_id, physical, 81);
    state
        .window_mut(window_id)
        .expect("window")
        .state
        .set_mode(ToplevelMode::Normal);
    let interaction_id = WindowInteractionId::new(14);
    state.window_interaction = Some(WindowInteraction {
        id: interaction_id,
        window_id,
        root_surface_id,
        kind: WindowInteractionKind::Move,
        source: WindowInteractionSource::NativeBinding,
        trigger_button: Some(0x110),
        trigger_serial: None,
        pointer_motion_surface_id: None,
        start_pointer_x: 960.0,
        start_pointer_y: 145.0,
        start_placement: physical.placement,
        start_width: physical.width,
        start_height: physical.height,
        drag_committed: false,
        first_move_geometry_logged: false,
        resize_interaction_id: None,
        tiled_resize: false,
        decoration_owned: false,
    });
    state.interaction_cursor_override = Some(InteractionCursorOverride {
        shape: InteractionCursorShape::Move,
    });
    state.pending_normal_restores.insert(
        root_surface_id,
        PendingNormalRestore {
            root_surface_id,
            window_id,
            configure_serial: 81,
            restore_placement: SurfacePlacement::absolute_root_at(72, 72),
            policy: PendingNormalRestorePolicy::InteractivePointer {
                horizontal_ratio: 0.5,
                vertical_offset: 100.0,
                latest_pointer_x: 960.0,
                latest_pointer_y: 145.0,
                interaction_id: Some(interaction_id),
            },
            response_commit_sequence: None,
        },
    );
    state
        .toplevel_visual_geometries
        .get_mut(&root_surface_id)
        .expect("visual geometry")
        .xdg_mode_transition_fence
        .as_mut()
        .expect("response fence")
        .ack_commit_sequence_floor = Some(SurfaceCommitSequence(5));

    assert_eq!(
        state.update_window_interaction_by_id_for_input(interaction_id, 1_000.0, 250.0),
        InteractionUpdateOutcome::NoChange
    );
    assert!(state.end_window_interaction_by_id_with_reason(
        interaction_id,
        WindowInteractionEndReason::TriggerButtonRelease,
    ));
    assert!(state.window_interaction.is_none());
    assert!(!state.interaction_cursor_override_active());
    let pending = state.pending_normal_restores[&root_surface_id];
    if let PendingNormalRestorePolicy::InteractivePointer {
        latest_pointer_x,
        latest_pointer_y,
        ..
    } = pending.policy
    {
        assert_eq!((latest_pointer_x, latest_pointer_y), (1_000.0, 250.0));
    } else {
        panic!("pointer release must retain the interactive restore policy");
    }

    let response = XdgWindowGeometry::new(0, 0, 1_000, 700);
    state.set_test_effective_xdg_window_geometry(root_surface_id, response);
    assert!(
        state.qualify_pending_normal_restore_response(root_surface_id, SurfaceCommitSequence(6),)
    );
    assert!(state.try_finalize_pending_normal_restore_from_committed_state(root_surface_id));
    assert_eq!(
        state.current_root_window_geometry(root_surface_id),
        Some(WindowGeometry::new(
            SurfacePlacement::absolute_root_at(500, 150),
            1_000,
            700,
        ))
    );
    assert!(state.window_interaction.is_none());
    assert!(state.pending_normal_restores.is_empty());
}

#[test]
fn non_interactive_unknown_restore_uses_stored_placement_and_client_size() {
    let root_surface_id = 280;
    let mut state = CompositorState::new(None);
    let window_id = state.allocate_window_id().expect("window id");
    state
        .insert_desktop_window(DesktopWindow::new_xdg(window_id, root_surface_id))
        .expect("XDG toplevel window");
    let physical = WindowGeometry::new(SurfacePlacement::absolute_root_at(0, 45), 1_920, 955);
    let mut root_surface = test_renderable_surface(root_surface_id, 1_920, 955);
    root_surface.placement = physical.placement;
    state.append_renderable_surface(root_surface);
    state.store_surface_placement(root_surface_id, physical.placement);
    state.install_toplevel_visual_geometry(root_surface_id, physical);
    state.install_xdg_mode_transition_response_fence(root_surface_id, physical, 88);
    if let Some(surface) = state
        .renderable_surfaces
        .iter_mut()
        .find(|surface| surface.surface_id == root_surface_id)
    {
        surface.width = 0;
        surface.height = 0;
    }
    state
        .window_mut(window_id)
        .expect("window")
        .state
        .set_mode(ToplevelMode::Normal);
    state
        .window_mut(window_id)
        .expect("window")
        .state
        .capture_restore_geometry(WindowGeometry::new(
            SurfacePlacement::absolute_root_at(72, 72),
            0,
            0,
        ));
    state.pending_normal_restores.insert(
        root_surface_id,
        PendingNormalRestore {
            root_surface_id,
            window_id,
            configure_serial: 88,
            restore_placement: SurfacePlacement::absolute_root_at(72, 72),
            policy: PendingNormalRestorePolicy::StoredPlacement,
            response_commit_sequence: None,
        },
    );
    state
        .toplevel_visual_geometries
        .get_mut(&root_surface_id)
        .expect("visual geometry")
        .xdg_mode_transition_fence
        .as_mut()
        .expect("response fence")
        .ack_commit_sequence_floor = Some(SurfaceCommitSequence(5));
    let response = XdgWindowGeometry::new(0, 0, 1_010, 700);

    assert!(
        state.qualify_pending_normal_restore_response(root_surface_id, SurfaceCommitSequence(6),)
    );
    assert!(!state.try_finalize_pending_normal_restore_from_committed_state(root_surface_id));
    assert_eq!(state.surface_placement(root_surface_id), physical.placement);
    state.set_test_effective_xdg_window_geometry(root_surface_id, response);
    assert!(state.try_finalize_pending_normal_restore_from_committed_state(root_surface_id));

    assert_eq!(
        state.current_root_window_geometry(root_surface_id),
        Some(WindowGeometry::new(
            SurfacePlacement::absolute_root_at(72, 72),
            1_010,
            700,
        ))
    );
    assert!(state.window_interaction.is_none());
    assert!(state.pending_normal_restores.is_empty());
}

#[test]
fn presented_origin_rebase_cancels_animation_without_baking_presented_size() {
    let surface_id = 42;
    let mut state = CompositorState::new(None);
    state.append_renderable_surface(test_renderable_surface(surface_id, 1_000, 700));
    let canonical = WindowGeometry::new(SurfacePlacement::absolute_root_at(640, 320), 1_000, 700);
    state.install_toplevel_visual_geometry(surface_id, canonical);
    let canonical_rect = state
        .presentation_rect_for_geometry(surface_id, canonical)
        .expect("canonical presentation rect");
    let presented_rect =
        PresentationRect::new(500.0, 200.0, 820.0, 574.0).expect("presented presentation rect");
    state.start_test_presentation_transition(
        surface_id,
        canonical_rect,
        presented_rect,
        AnimationTime::from_nanos(0),
    );
    state.publish_presented_window_geometry(
        1,
        PresentedWindowGeometry::new(surface_id, presented_rect),
    );

    let rebased = state
        .rebase_interaction_to_presented_origin(
            surface_id,
            SurfacePlacement::absolute_root_at(500, 200),
            RenderGenerationCause::WindowMove,
        )
        .expect("canonical geometry should be available");

    assert_eq!(rebased.width, canonical.width);
    assert_eq!(rebased.height, canonical.height);
    assert_eq!(
        state.current_visual_root_window_geometry(surface_id),
        Some(WindowGeometry::new(
            SurfacePlacement::absolute_root_at(500, 200),
            canonical.width,
            canonical.height,
        ))
    );
    assert_eq!(state.presentation_animator.active_count(), 0);
}

#[test]
fn xdg_animation_handoff_does_not_pin_client_led_resize_dimensions() {
    let root = 42;
    let mut state = CompositorState::new(None);
    state.resize_visual_override = Some(true);
    let window_id = state.allocate_window_id().expect("window id");
    state
        .insert_desktop_window(DesktopWindow::new_xdg(window_id, root))
        .unwrap();
    state.set_test_effective_xdg_window_geometry(root, XdgWindowGeometry::new(0, 0, 1_000, 700));
    state.append_renderable_surface(test_renderable_surface(root, 1_000, 700));
    let origin = SurfacePlacement::absolute_root_at(150, 100);
    state
        .rebase_interaction_to_presented_origin(root, origin, RenderGenerationCause::WindowResize)
        .unwrap();
    // A client-led left-edge resize commits a new size and anchored placement.
    let committed_origin = SurfacePlacement::absolute_root_at(312, 100);
    state.store_surface_placement(root, committed_origin);
    state.set_test_effective_xdg_window_geometry(root, XdgWindowGeometry::new(0, 0, 838, 600));
    state.update_toplevel_visual_render_assignment(root);
    assert_eq!(
        state.current_root_window_geometry(root),
        Some(WindowGeometry::new(committed_origin, 838, 600)),
    );
    assert_eq!(
        state.current_visual_root_window_geometry(root),
        state.current_root_window_geometry(root),
    );
    assert!(
        state.toplevel_visual_geometries[&root]
            .active_resize
            .is_none()
    );
}

#[test]
fn interactive_move_takeover_keeps_xdg_frame_and_root_buffer_origins_separate() {
    fn scene_origin(state: &CompositorState, surface_id: u32) -> (i32, i32) {
        let index = state
            .active_scene_surfaces()
            .iter()
            .position(|surface| surface.surface_id == surface_id)
            .expect("surface belongs to ActiveScene");
        state.active_scene_surface_origins()[index]
    }

    for (xdg_x, xdg_y) in [(10, 10), (0, 0)] {
        let mut state = CompositorState::new(None);
        state.ensure_native_output_id().expect("output identity");
        let display = wayland_server::Display::<CompositorState>::new().expect("test display");
        let (server_end, _peer) = UnixStream::pair().expect("test client socket");
        let mut display_handle = display.handle();
        let client = display_handle
            .insert_client(server_end, Arc::new(()))
            .expect("test client");
        let root =
            state.test_create_unmapped_surface_resource_at_version(&client, &display_handle, 1);
        let child =
            state.test_create_unmapped_surface_resource_at_version(&client, &display_handle, 1);
        let root_surface_id = compositor_surface_id(&root);
        let child_surface_id = compositor_surface_id(&child);
        let window_id = state.allocate_window_id().expect("window id");
        state
            .insert_desktop_window(DesktopWindow::new_xdg(window_id, root_surface_id))
            .expect("XDG toplevel window");

        let xdg_geometry = XdgWindowGeometry::new(xdg_x, xdg_y, 300, 200);
        state.set_test_effective_xdg_window_geometry(root_surface_id, xdg_geometry);
        state.append_renderable_surface(test_renderable_surface(
            root_surface_id,
            300 + xdg_x as u32,
            200 + xdg_y as u32,
        ));
        state.append_renderable_surface(test_renderable_surface(child_surface_id, 300, 200));
        let canonical_frame = SurfacePlacement::absolute_root_at(200, 200);
        assert!(state.set_surface_placement(root_surface_id, canonical_frame));
        assert!(state.set_surface_placement(
            child_surface_id,
            SurfacePlacement::subsurface(root_surface_id, xdg_x, xdg_y),
        ));
        state.update_toplevel_visual_render_assignment(root_surface_id);
        state.rebuild_active_scene_view();

        let xdg_geometry_before = state
            .committed_explicit_effective_xdg_geometry(root_surface_id)
            .expect("effective explicit geometry");
        let canonical_geometry = state
            .current_root_window_geometry(root_surface_id)
            .expect("canonical window-frame geometry");
        assert_eq!(canonical_geometry.placement, canonical_frame);
        assert_eq!(
            scene_origin(&state, root_surface_id),
            (200 - xdg_x, 200 - xdg_y),
            "canonical root output origin is frame minus committed XDG origin"
        );
        assert_eq!(scene_origin(&state, child_surface_id), (200, 200));

        let canonical_rect = state
            .presentation_rect_for_geometry(root_surface_id, canonical_geometry)
            .expect("canonical presentation frame");
        state.start_test_presentation_transition(
            root_surface_id,
            PresentationRect::new(100.0, 100.0, 300.0, 200.0).expect("transition start"),
            canonical_rect,
            AnimationTime::from_nanos(0),
        );
        let presentation_sample =
            state.presentation_scene_sample_at(AnimationTime::from_nanos(500_000));
        let targets = state.native_frame_presentation_targets(state.active_scene_surfaces());
        let physically_presented_rect = presentation_sample
            .transform_for_root(root_surface_id)
            .expect("active physical presentation transform")
            .presented_rect;
        assert_eq!(
            (physically_presented_rect.x(), physically_presented_rect.y()),
            (150.0, 150.0)
        );
        let presented_windows =
            state.presented_window_geometries_for_targets(&presentation_sample, &targets);
        let presentation_frame = PresentationFrameSnapshot::from_sample_with_presented_windows(
            &presentation_sample,
            presented_windows,
        );
        state.publish_presented_presentation(7, &presentation_frame);
        assert_eq!(state.presented_presentation_frame_id(), 7);

        let interaction_began =
            state.begin_window_interaction_for_root(BeginWindowInteraction::for_test(
                Some(window_id),
                root_surface_id,
                160.0,
                160.0,
                WindowInteractionKind::Move,
                WindowInteractionSource::XdgToplevelMove,
                Some(child_surface_id),
            ));
        assert!(interaction_began, "XDG move should take over the window");
        let interaction = state.window_interaction.expect("active move interaction");
        assert_eq!(
            interaction.start_placement,
            SurfacePlacement::absolute_root_at(150, 150)
        );
        assert_eq!(
            state.current_root_window_geometry(root_surface_id),
            Some(WindowGeometry::new(
                SurfacePlacement::absolute_root_at(150, 150),
                300,
                200,
            )),
            "takeover materializes the physically presented window frame exactly once"
        );
        assert_eq!(
            state.renderable_surfaces[0].render_placement,
            Some(SurfacePlacement::absolute_root_at(150 - xdg_x, 150 - xdg_y))
        );
        assert_eq!(
            scene_origin(&state, root_surface_id),
            (150 - xdg_x, 150 - xdg_y)
        );
        assert_eq!(scene_origin(&state, child_surface_id), (150, 150));
        assert_eq!(
            state
                .committed_explicit_effective_xdg_geometry(root_surface_id)
                .unwrap(),
            xdg_geometry_before
        );
        assert_eq!(state.presentation_animator.active_count(), 0);

        assert!(state.update_window_interaction_by_id(interaction.id, 160.0, 160.0));
        let _ = state.flush_pending_floating_interaction_geometry();
        assert_eq!(
            state.current_root_window_geometry(root_surface_id),
            Some(WindowGeometry::new(
                SurfacePlacement::absolute_root_at(150, 150),
                300,
                200,
            )),
            "zero-delta update and flush preserve the handed-off frame"
        );
        assert_eq!(
            scene_origin(&state, root_surface_id),
            (150 - xdg_x, 150 - xdg_y)
        );
        assert_eq!(scene_origin(&state, child_surface_id), (150, 150));

        for (dx, dy) in [(17, 9), (32, 20), (40, 25)] {
            assert!(state.update_window_interaction_by_id(
                interaction.id,
                160.0 + f64::from(dx),
                160.0 + f64::from(dy),
            ));
            assert!(state.flush_pending_floating_interaction_geometry());
            let frame = state
                .current_root_window_geometry(root_surface_id)
                .expect("moved window frame");
            assert_eq!(
                frame.placement,
                SurfacePlacement::absolute_root_at(150 + dx, 150 + dy)
            );
            assert_eq!(
                state.renderable_surfaces[0].render_placement,
                Some(SurfacePlacement::absolute_root_at(
                    150 + dx - xdg_x,
                    150 + dy - xdg_y,
                ))
            );
            assert_eq!(scene_origin(&state, child_surface_id), (150 + dx, 150 + dy));
            assert_eq!(
                state
                    .committed_explicit_effective_xdg_geometry(root_surface_id)
                    .unwrap(),
                xdg_geometry_before
            );
        }

        assert!(state.end_window_interaction_by_id_with_reason(
            interaction.id,
            WindowInteractionEndReason::ExplicitEnd,
        ));
    }
}

#[test]
fn x11_maximized_interaction_restore_preserves_presented_ledger() {
    let surface_id = 43;
    let snapshot = test_x11_snapshot(surface_id);
    let mut state = CompositorState::new(None);
    let window_id = state.allocate_window_id().expect("window id");
    state
        .insert_desktop_window(DesktopWindow::new_x11(window_id, snapshot))
        .expect("X11 desktop window");
    state.append_renderable_surface(test_renderable_surface(surface_id, 300, 200));
    let restore = WindowGeometry::new(SurfacePlacement::absolute_root_at(70, 80), 300, 200);
    state.install_x11_visual_geometry(surface_id, restore);
    state
        .window_mut(window_id)
        .expect("X11 window")
        .state
        .capture_restore_geometry(restore);
    state
        .window_mut(window_id)
        .expect("X11 window")
        .state
        .set_mode(ToplevelMode::Maximized);
    let canonical_rect =
        PresentationRect::new(0.0, 0.0, 1_280.0, 800.0).expect("canonical presentation rect");
    let presented_rect =
        PresentationRect::new(20.0, 30.0, 1_000.0, 650.0).expect("presented presentation rect");
    state.start_test_presentation_transition(
        surface_id,
        canonical_rect,
        presented_rect,
        AnimationTime::from_nanos(0),
    );
    state.publish_presented_window_geometry(
        7,
        PresentedWindowGeometry::new(surface_id, presented_rect),
    );

    let target = WindowGeometry::new(SurfacePlacement::absolute_root_at(100, 110), 300, 200);
    assert!(state.restore_root_window_for_interaction(surface_id, target));
    assert_eq!(state.presentation_animator.active_count(), 0);
    assert_eq!(state.presented_presentation_frame_id(), 7);
    assert_eq!(
        state.presented_window_geometry(surface_id),
        Some(PresentedWindowGeometry::new(surface_id, presented_rect))
    );
}

#[test]
fn maximized_tiled_restore_failure_keeps_mode_and_layout_ownership() {
    let surface_id = 44;
    let snapshot = test_x11_snapshot(surface_id);
    let mut state = CompositorState::new(None);
    let window_id = state.allocate_window_id().expect("window id");
    let location = WorkspaceLocation::Regular(WorkspaceId::new(1).expect("workspace"));
    state
        .insert_desktop_window(DesktopWindow::new_x11(window_id, snapshot))
        .expect("X11 desktop window");
    state.append_renderable_surface(test_renderable_surface(surface_id, 300, 200));
    state.window_mut(window_id).expect("window").management =
        Some(WindowManagementState::new(location).with_layout(LayoutMembership::Tiled));
    let restore = WindowGeometry::new(SurfacePlacement::absolute_root_at(70, 80), 300, 200);
    state
        .window_mut(window_id)
        .expect("X11 window")
        .floating_geometry = Some(restore);
    state.install_x11_visual_geometry(surface_id, restore);
    state
        .window_mut(window_id)
        .expect("X11 window")
        .state
        .capture_restore_geometry(restore);
    state
        .window_mut(window_id)
        .expect("X11 window")
        .state
        .set_mode(ToplevelMode::Maximized);
    state.publish_presented_window_geometry(
        8,
        PresentedWindowGeometry::new(
            surface_id,
            PresentationRect::new(0.0, 0.0, 1_280.0, 800.0).expect("presented presentation rect"),
        ),
    );

    assert!(!state.restore_maximized_window_for_interaction(window_id, surface_id, 512.0, 120.0,));
    assert_eq!(
        state.window(window_id).expect("window").state.mode(),
        ToplevelMode::Maximized
    );
    assert_eq!(
        state
            .window(window_id)
            .expect("window")
            .management
            .expect("management")
            .layout(),
        LayoutMembership::Tiled
    );
    assert!(state.tiled_layout.tree(location).is_none());
}

#[test]
fn x11_maximized_tiled_restore_detaches_the_only_leaf_from_dwindle() {
    let surface_id = 45;
    let snapshot = test_x11_snapshot(surface_id);
    let mut state = CompositorState::new(None);
    let window_id = state.allocate_window_id().expect("window id");
    let location = WorkspaceLocation::Regular(WorkspaceId::new(1).expect("workspace"));
    state
        .insert_desktop_window(DesktopWindow::new_x11(window_id, snapshot))
        .expect("X11 desktop window");
    state.append_renderable_surface(test_renderable_surface(surface_id, 300, 200));
    state.window_mut(window_id).expect("window").management =
        Some(WindowManagementState::new(location).with_layout(LayoutMembership::Tiled));
    state
        .tiled_layout
        .insert(
            location,
            window_id,
            crate::wm::layout::InsertHint::default(),
        )
        .expect("tiled insert");
    let floating = WindowGeometry::new(SurfacePlacement::absolute_root_at(220, 140), 700, 450);
    let tiled = WindowGeometry::new(SurfacePlacement::absolute_root_at(0, 0), 960, 1_080);
    state
        .window_mut(window_id)
        .expect("window")
        .floating_geometry = Some(floating);
    state.install_x11_visual_geometry(surface_id, tiled);
    state
        .window_mut(window_id)
        .expect("X11 window")
        .state
        .capture_restore_geometry(tiled);
    state
        .window_mut(window_id)
        .expect("X11 window")
        .state
        .set_mode(ToplevelMode::Maximized);
    state.publish_presented_window_geometry(
        9,
        PresentedWindowGeometry::new(
            surface_id,
            PresentationRect::new(0.0, 0.0, 1_280.0, 800.0).expect("presented presentation rect"),
        ),
    );

    assert!(state.restore_maximized_window_for_interaction(window_id, surface_id, 512.0, 120.0,));
    assert!(state.tiled_layout.tree(location).is_none());
    assert_eq!(
        state
            .window(window_id)
            .expect("window")
            .management
            .expect("management")
            .layout(),
        LayoutMembership::Floating
    );
    assert_eq!(
        state.window(window_id).expect("window").state.mode(),
        ToplevelMode::Normal
    );
    assert_eq!(
        state.current_visual_root_window_geometry(surface_id),
        Some(WindowGeometry::new(
            SurfacePlacement::absolute_root_at(232, 0),
            700,
            450,
        ))
    );
}

#[test]
fn tiled_resize_rebases_the_split_handle_without_replacing_canonical_geometry() {
    let (mut state, window_id, _location, _handle) = tiled_resize_fixture();
    let surface_id = 700;
    state.append_renderable_surface(test_renderable_surface(surface_id, 800, 600));
    let canonical = WindowGeometry::new(SurfacePlacement::absolute_root_at(40, 50), 800, 600);
    state.set_surface_placement(surface_id, canonical.placement);
    state.install_toplevel_visual_geometry(surface_id, canonical);
    let presented_rect =
        PresentationRect::new(120.0, 90.0, 680.0, 520.0).expect("presented tiled window rect");
    state.publish_presented_window_geometry(
        1,
        PresentedWindowGeometry::new(surface_id, presented_rect),
    );

    let mut preparation = state
        .prepare_tiled_resize(window_id, ResizeEdges::new(false, false, false, true))
        .expect("tiled resize handle");
    state.rebase_tiled_resize_preparation(surface_id, window_id, &mut preparation);

    assert_eq!(state.surface_placement(surface_id), canonical.placement);
    assert_eq!(
        state.current_visual_root_window_geometry(surface_id),
        Some(canonical)
    );
}

#[test]
fn initial_map_focus_does_not_override_client_owned_pointer_activity() {
    let mut state = CompositorState::new(None);
    assert!(state.map_focus_allowed());

    state.window_interaction = Some(test_window_interaction(
        1,
        WindowInteractionKind::Move,
        None,
    ));
    assert!(!state.map_focus_allowed());
}

#[test]
fn closing_special_ends_departing_resize_through_terminal_lifecycle() {
    let mut state = CompositorState::new(None);
    let special = state.allocate_window_id().expect("special window id");
    state
        .insert_desktop_window(DesktopWindow::new_xdg(special, 100))
        .expect("special window");
    state
        .window_mut(special)
        .expect("special window")
        .management = Some(WindowManagementState::new(WorkspaceLocation::Special(
        crate::wm::SpecialWorkspaceId::DEFAULT,
    )));
    state.toplevel_visual_geometries.insert(
        100,
        ToplevelVisualGeometry {
            placement: SurfacePlacement::root_at(20, 30),
            width: 640,
            height: 480,
            active_resize: Some(ResizeInteractionId::new(1)),
            mode_transition: false,
            xdg_mode_transition_fence: None,
        },
    );
    let mut interaction = test_window_interaction(
        1,
        WindowInteractionKind::Resize(ResizeEdges::BOTTOM_RIGHT),
        None,
    );
    interaction.root_surface_id = 100;
    interaction.drag_committed = true;
    state.window_interaction = Some(interaction);

    state.toggle_special_workspace(crate::wm::SpecialWorkspaceId::DEFAULT);
    assert!(state.window_interaction_active());

    state.toggle_special_workspace(crate::wm::SpecialWorkspaceId::DEFAULT);

    assert!(!state.window_interaction_active());
    assert_eq!(
        state
            .backend_commands
            .iter()
            .filter(|command| {
                matches!(
                    command,
                    crate::compositor::window_backend::WindowBackendCommand::FinalizeResize {
                        window, ..
                    } if *window == special
                )
            })
            .count(),
        1
    );
    assert_eq!(
        state
            .window_interaction_release_metrics()
            .window_interaction_post_terminal_pointer_refreshes,
        1
    );
}

#[test]
fn closing_special_does_not_cancel_unrelated_regular_interaction() {
    let mut state = CompositorState::new(None);
    let regular = state.allocate_window_id().expect("regular window id");
    let special = state.allocate_window_id().expect("special window id");
    state
        .insert_desktop_window(DesktopWindow::new_xdg(regular, 101))
        .expect("regular window");
    state
        .insert_desktop_window(DesktopWindow::new_xdg(special, 102))
        .expect("special window");
    state
        .window_mut(special)
        .expect("special window")
        .management = Some(WindowManagementState::new(WorkspaceLocation::Special(
        crate::wm::SpecialWorkspaceId::DEFAULT,
    )));
    let mut interaction = test_window_interaction(2, WindowInteractionKind::Move, None);
    interaction.window_id = regular;
    interaction.root_surface_id = 101;
    state.window_interaction = Some(interaction);

    state.toggle_special_workspace(crate::wm::SpecialWorkspaceId::DEFAULT);
    state.toggle_special_workspace(crate::wm::SpecialWorkspaceId::DEFAULT);

    assert_eq!(
        state
            .window_interaction
            .map(|interaction| interaction.window_id),
        Some(regular)
    );
}

#[test]
fn closing_special_move_defers_terminal_pointer_refresh_until_final_scene() {
    let mut state = CompositorState::new(None);
    let special = state.allocate_window_id().expect("special window id");
    state
        .insert_desktop_window(DesktopWindow::new_xdg(special, 103))
        .expect("special window");
    state
        .window_mut(special)
        .expect("special window")
        .management = Some(WindowManagementState::new(WorkspaceLocation::Special(
        crate::wm::SpecialWorkspaceId::DEFAULT,
    )));
    let mut interaction = test_window_interaction(3, WindowInteractionKind::Move, None);
    interaction.window_id = special;
    interaction.root_surface_id = 103;
    state.window_interaction = Some(interaction);

    state.toggle_special_workspace(crate::wm::SpecialWorkspaceId::DEFAULT);
    let before_close = state
        .window_interaction_release_metrics()
        .window_interaction_post_terminal_pointer_refreshes;
    state.toggle_special_workspace(crate::wm::SpecialWorkspaceId::DEFAULT);

    assert_eq!(
        state
            .window_interaction_release_metrics()
            .window_interaction_post_terminal_pointer_refreshes,
        before_close + 1
    );
    assert!(!state.window_interaction_active());
}

fn test_window_interaction(
    id: u64,
    kind: WindowInteractionKind,
    trigger_button: Option<u32>,
) -> WindowInteraction {
    test_window_interaction_with_target(
        id,
        kind,
        WindowInteractionSource::NativeBinding,
        trigger_button,
        None,
    )
}

fn test_window_interaction_with_target(
    id: u64,
    kind: WindowInteractionKind,
    source: WindowInteractionSource,
    trigger_button: Option<u32>,
    pointer_motion_surface_id: Option<u32>,
) -> WindowInteraction {
    WindowInteraction {
        id: WindowInteractionId::new(id),
        window_id: WindowId::new(NonZeroU64::new(1).expect("nonzero")),
        root_surface_id: 42,
        kind,
        source,
        trigger_button,
        trigger_serial: None,
        pointer_motion_surface_id,
        start_pointer_x: 100.0,
        start_pointer_y: 100.0,
        start_placement: SurfacePlacement::root_at(10, 20),
        start_width: 300,
        start_height: 200,
        drag_committed: false,
        first_move_geometry_logged: false,
        resize_interaction_id: matches!(kind, WindowInteractionKind::Resize(_))
            .then_some(ResizeInteractionId::new(id)),
        tiled_resize: false,
        decoration_owned: false,
    }
}

fn test_begin_window_interaction(
    root_surface_id: u32,
    pointer_motion_surface_id: Option<u32>,
    kind: WindowInteractionKind,
    source: WindowInteractionSource,
) -> BeginWindowInteraction {
    BeginWindowInteraction {
        window_id: None,
        root_surface_id,
        x: 100.0,
        y: 100.0,
        kind,
        source,
        trigger_button: None,
        trigger_serial: None,
        pointer_motion_surface_id,
        decoration_owned: false,
    }
}

fn test_renderable_surface(surface_id: u32, width: u32, height: u32) -> RenderableSurface {
    let identity = BufferIdAllocator::default()
        .allocate()
        .expect("test buffer identity");
    RenderableSurface {
        alpha_multiplier: u32::MAX,
        surface_id,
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
        generation: 1,
        commit_sequence: SurfaceCommitSequence::initial(),
        buffer: crate::render_backend::buffer::CommittedSurfaceBuffer::shm_snapshot(
            identity,
            BufferSize::new(width, height).expect("test size"),
            vec![0; width as usize * height as usize],
        ),
        viewport_source: None,
        viewport_destination: None,
        buffer_scale: 1,
        buffer_transform: wl_output::Transform::Normal,
        damage: RenderableSurfaceDamage::Full,
    }
}

fn test_x11_snapshot(surface_id: u32) -> crate::xwayland::xwm::X11WindowSnapshot {
    let generation =
        crate::xwayland::XwaylandGeneration::new(NonZeroU64::new(1).expect("nonzero generation"));
    crate::xwayland::xwm::X11WindowSnapshot {
        handle: crate::xwayland::X11WindowHandle::new(generation, 0x100),
        surface_id,
        kind: DesktopWindowKind::Managed,
        window_types: crate::xwayland::xwm::X11WindowTypes::default(),
        decoration_hints: Default::default(),
        override_redirect: false,
        geometry: crate::xwayland::xwm::X11Geometry {
            x: 10,
            y: 20,
            width: 300,
            height: 200,
        },
        metadata: WindowMetadata::default(),
        constraints: WindowConstraints::default(),
        state: crate::xwayland::xwm::X11PublishedState::default(),
        transient_for: None,
        supports_delete: true,
        supports_take_focus: true,
        accepts_input: Some(true),
        window_role: None,
        startup_id: None,
        user_time: None,
        urgency: false,
        supports_sync_request: false,
        sync_counter: None,
    }
}

fn tiled_resize_fixture() -> (
    CompositorState,
    WindowId,
    WorkspaceLocation,
    TiledResizeHandle,
) {
    let mut state = CompositorState::new(None);
    let first = state.allocate_window_id().expect("first window id");
    let second = state.allocate_window_id().expect("second window id");
    state
        .insert_desktop_window(DesktopWindow::new_xdg(first, 700))
        .expect("first window");
    state
        .insert_desktop_window(DesktopWindow::new_xdg(second, 701))
        .expect("second window");
    let location = WorkspaceLocation::Regular(WorkspaceId::new(1).expect("workspace"));
    for window_id in [first, second] {
        state.window_mut(window_id).expect("window").management =
            Some(WindowManagementState::new(location).with_layout(LayoutMembership::Tiled));
        state
            .tiled_layout
            .insert(
                location,
                window_id,
                crate::wm::layout::InsertHint::default(),
            )
            .expect("tiled insert");
    }
    let solution = state
        .tiled_layout
        .calculate(
            location,
            state.layout_root_rect(),
            &[
                crate::wm::layout::LayoutWindowSnapshot::new(first),
                crate::wm::layout::LayoutWindowSnapshot::new(second),
            ],
        )
        .expect("initial tiled solution");
    let handle = TiledResizeHandle::from_solution(
        state.tiled_layout.tree(location).expect("tiled tree"),
        &solution,
        first,
        crate::wm::layout::ResizeEdges::new(false, false, false, true),
    )
    .expect("first leaf has an adjustable right split");
    (state, first, location, handle)
}

#[test]
fn tiled_resize_coalesces_pointer_updates_and_flushes_latest_value_once() {
    let (mut state, window_id, location, handle) = tiled_resize_fixture();
    let interaction = test_window_interaction(
        41,
        WindowInteractionKind::Resize(ResizeEdges::new(false, false, false, true)),
        Some(0x111),
    );
    state.window_interaction = Some(WindowInteraction {
        window_id,
        root_surface_id: 700,
        tiled_resize: true,
        ..interaction
    });
    let solution = state
        .tiled_layout
        .calculate(
            location,
            state.layout_root_rect(),
            &[
                crate::wm::layout::LayoutWindowSnapshot::new(window_id),
                crate::wm::layout::LayoutWindowSnapshot::new(
                    state
                        .tiled_layout
                        .tree(location)
                        .expect("tree")
                        .windows()
                        .into_iter()
                        .find(|id| *id != window_id)
                        .expect("sibling"),
                ),
            ],
        )
        .expect("solution");
    let resize_interaction_id = ResizeInteractionId::new(41);
    let preparation = TiledResizePreparation {
        location,
        edges: ResizeEdges::new(false, false, false, true),
        handle,
        solution,
    };
    state.install_tiled_resize_session(
        WindowInteractionId::new(41),
        resize_interaction_id,
        window_id,
        &preparation,
    );

    assert_eq!(
        state.update_window_interaction_by_id_for_input(WindowInteractionId::new(41), 180.0, 100.0),
        InteractionUpdateOutcome::QueuedNewVisualWork
    );
    for pointer_x in 181..=1178 {
        assert!(state.update_window_interaction_by_id(
            WindowInteractionId::new(41),
            f64::from(pointer_x),
            100.0,
        ));
    }
    assert_eq!(
        state.update_window_interaction_by_id_for_input(WindowInteractionId::new(41), 260.0, 100.0),
        InteractionUpdateOutcome::ReplacedPending
    );
    assert_eq!(state.resize_flow_metrics.tiled_resize_raw_updates, 1_000);
    assert_eq!(state.resize_flow_metrics.tiled_resize_pending_replaced, 999);
    assert_eq!(state.resize_flow_metrics.tiled_resize_frame_flushes, 0);
    assert!(state.pending_tiled_resize.is_some());
    assert!(!state.has_pending_frame_prepare_work());
    assert!(state.has_pending_interactive_visual_work());

    assert!(state.flush_pending_tiled_resize());
    assert_eq!(state.resize_flow_metrics.tiled_resize_frame_flushes, 1);
    assert!(state.pending_tiled_resize.is_none());
    assert!(state.tiled_resize_session.is_some());
}

#[test]
fn tiled_resize_skips_resolving_an_unchanged_clamp_until_constraints_change() {
    let (mut state, window_id, location, handle) = tiled_resize_fixture();
    let axis = handle.horizontal().expect("horizontal split");
    let extent = axis.parent_rect().width();
    let edges = ResizeEdges::new(false, false, false, true);
    let interaction = WindowInteraction {
        window_id,
        root_surface_id: 700,
        tiled_resize: true,
        ..test_window_interaction(43, WindowInteractionKind::Resize(edges), Some(0x111))
    };
    state.window_interaction = Some(interaction);
    state
        .window_mut(window_id)
        .expect("window")
        .constraints
        .min_width = Some(extent / 3);
    let preparation = state
        .prepare_tiled_resize(window_id, edges)
        .expect("prepare resize");
    state.install_tiled_resize_session(
        interaction.id,
        ResizeInteractionId::new(43),
        window_id,
        &preparation,
    );

    let pointer_for_width = |width| {
        interaction.start_pointer_x + f64::from(axis.parent_rect().x()) + f64::from(width)
            - f64::from(axis.start_boundary())
    };
    assert!(state.update_pending_tiled_resize(interaction, pointer_for_width(extent / 8), 100.0));
    assert!(state.flush_pending_tiled_resize());
    assert!(state.resize_flow_metrics.tiled_resize_frame_node_visits > 0);

    let pointer_x = pointer_for_width(extent / 6);
    assert!(state.update_pending_tiled_resize(interaction, pointer_x, 100.0));
    assert!(!state.flush_pending_tiled_resize());
    assert_eq!(state.resize_flow_metrics.tiled_resize_frame_node_visits, 0);

    state
        .window_mut(window_id)
        .expect("window")
        .constraints
        .min_width = Some(extent / 4);
    assert!(state.update_pending_tiled_resize(interaction, pointer_x, 100.0));
    assert!(state.flush_pending_tiled_resize());
    assert!(state.resize_flow_metrics.tiled_resize_frame_node_visits > 0);
    let solution = state
        .tiled_layout
        .calculate(
            location,
            state.layout_root_rect_for(location),
            &state.layout_snapshots(location),
        )
        .expect("resized layout");
    assert_eq!(
        solution
            .target_for_window(window_id)
            .expect("tile")
            .tile()
            .width(),
        extent / 4
    );
}

#[test]
fn tiled_resize_cancellation_discards_pending_pointer_value() {
    let (mut state, window_id, location, handle) = tiled_resize_fixture();
    let interaction_id = WindowInteractionId::new(42);
    let interaction = WindowInteraction {
        window_id,
        root_surface_id: 700,
        tiled_resize: true,
        id: interaction_id,
        kind: WindowInteractionKind::Resize(ResizeEdges::new(false, false, false, true)),
        resize_interaction_id: Some(ResizeInteractionId::new(42)),
        ..test_window_interaction(
            42,
            WindowInteractionKind::Resize(ResizeEdges::new(false, false, false, true)),
            Some(0x111),
        )
    };
    state.window_interaction = Some(interaction);
    let solution = state
        .tiled_layout
        .calculate(
            location,
            state.layout_root_rect(),
            &state
                .tiled_layout
                .tree(location)
                .expect("tree")
                .windows()
                .map(crate::wm::layout::LayoutWindowSnapshot::new)
                .collect::<Vec<_>>(),
        )
        .expect("solution");
    let preparation = TiledResizePreparation {
        location,
        edges: ResizeEdges::new(false, false, false, true),
        handle,
        solution,
    };
    state.install_tiled_resize_session(
        interaction_id,
        ResizeInteractionId::new(42),
        window_id,
        &preparation,
    );
    assert!(state.update_window_interaction_by_id(interaction_id, 260.0, 100.0));
    state.end_window_interaction_by_id_with_reason(
        interaction_id,
        WindowInteractionEndReason::ExplicitCancel,
    );
    assert!(state.pending_tiled_resize.is_none());
    assert!(state.tiled_resize_session.is_none());
    assert_eq!(state.resize_flow_metrics.tiled_resize_frame_flushes, 0);
}

#[test]
fn tiled_resize_interruption_cancels_presentation_without_baking_visual_size() {
    let (mut state, window_id, location, handle) = tiled_resize_fixture();
    let root_surface_id = 700;
    state.append_renderable_surface(test_renderable_surface(root_surface_id, 640, 480));
    state.set_surface_placement(root_surface_id, SurfacePlacement::absolute_root_at(40, 50));
    let canonical = WindowGeometry::new(SurfacePlacement::absolute_root_at(40, 50), 640, 480);
    state.toplevel_visual_geometries.insert(
        root_surface_id,
        ToplevelVisualGeometry {
            placement: canonical.placement,
            width: canonical.width,
            height: canonical.height,
            active_resize: None,
            mode_transition: false,
            xdg_mode_transition_fence: None,
        },
    );
    state
        .presentation_animator
        .start(
            root_surface_id,
            PresentationRect::new(40.0, 50.0, 640.0, 480.0).expect("canonical rect"),
            PresentationRect::new(90.0, 80.0, 410.0, 300.0).expect("presented rect"),
            AnimationTime::from_nanos(0),
            AnimationCurve::easing(
                std::time::Duration::from_millis(200),
                EasingCurve::EaseOutCubic,
            ),
        )
        .expect("layout presentation should start");
    state.publish_presented_window_geometry(
        1,
        PresentedWindowGeometry::new(
            root_surface_id,
            PresentationRect::new(90.0, 80.0, 410.0, 300.0).expect("presented geometry"),
        ),
    );
    let topology_generation = state
        .tiled_layout
        .tree(location)
        .expect("tiled tree")
        .topology_generation();
    let mut preparation = TiledResizePreparation {
        location,
        edges: ResizeEdges::new(false, false, false, true),
        handle,
        solution: state
            .tiled_layout
            .calculate(
                location,
                state.layout_root_rect(),
                &state
                    .tiled_layout
                    .tree(location)
                    .expect("tiled tree")
                    .windows()
                    .map(crate::wm::layout::LayoutWindowSnapshot::new)
                    .collect::<Vec<_>>(),
            )
            .expect("tiled solution"),
    };

    state.rebase_tiled_resize_preparation(root_surface_id, window_id, &mut preparation);
    let rebased = state
        .rebase_interaction_to_presented_origin(
            root_surface_id,
            SurfacePlacement::absolute_root_at(90, 80),
            RenderGenerationCause::WindowResize,
        )
        .expect("canonical geometry for interaction rebase");

    assert_eq!((rebased.width, rebased.height), (640, 480));
    assert_eq!(
        state.toplevel_visual_geometries[&root_surface_id].placement,
        SurfacePlacement::absolute_root_at(90, 80)
    );
    assert!(
        state
            .presentation_scene_node_id_for_root(root_surface_id)
            .and_then(|scene_node_id| {
                state
                    .presentation_animator
                    .sample_for_scene_node(scene_node_id, AnimationTime::from_nanos(1))
            })
            .is_none()
    );
    assert_eq!(
        state
            .tiled_layout
            .tree(location)
            .expect("tiled tree")
            .topology_generation(),
        topology_generation
    );
    assert_ne!(preparation.handle, handle);
}

#[test]
fn floating_resize_coalesces_geometry_until_frame_flush() {
    let surface_id = 42;
    let snapshot = test_x11_snapshot(surface_id);
    let mut state = CompositorState::new(None);
    let window_id = state.allocate_window_id().expect("window id");
    state
        .insert_desktop_window(DesktopWindow::new_x11(window_id, snapshot))
        .expect("X11 desktop window");
    state.append_renderable_surface(test_renderable_surface(surface_id, 300, 200));
    assert!(
        state.set_x11_frame_geometry_and_surface_placement_with_cause(
            window_id,
            WindowGeometry::new(SurfacePlacement::absolute_root_at(10, 20), 300, 200),
            X11GeometryAuthoritySource::CompositorPolicy,
            RenderGenerationCause::SurfacePlacement,
        )
    );
    let mut interaction = test_window_interaction(
        43,
        WindowInteractionKind::Resize(ResizeEdges::BOTTOM_RIGHT),
        None,
    );
    interaction.window_id = window_id;
    interaction.start_placement = SurfacePlacement::absolute_root_at(10, 20);
    state.window_interaction = Some(interaction);

    assert_eq!(
        state.update_window_interaction_by_id_for_input(interaction.id, 120.0, 120.0),
        InteractionUpdateOutcome::QueuedNewVisualWork
    );
    for pointer_x in 130..=1127 {
        assert!(
            state.update_window_interaction_by_id(interaction.id, f64::from(pointer_x), 150.0,)
        );
    }
    assert_eq!(
        state.update_window_interaction_by_id_for_input(interaction.id, 140.0, 150.0),
        InteractionUpdateOutcome::ReplacedPending
    );
    assert_eq!(state.resize_flow_metrics.raw_pointer_resize_updates, 1_000);
    assert_eq!(
        state.resize_flow_metrics.pending_resize_updates_replaced,
        999
    );
    assert_eq!(state.resize_flow_metrics.resize_updates_applied, 0);
    assert_eq!(
        state.current_visual_root_window_geometry(surface_id),
        Some(WindowGeometry::new(
            SurfacePlacement::absolute_root_at(10, 20),
            300,
            200,
        ))
    );
    assert!(state.backend_commands.is_empty());
    assert!(!state.has_pending_frame_prepare_work());
    assert!(state.has_pending_interactive_visual_work());
    assert!(state.flush_pending_floating_interaction_geometry());
    assert_eq!(state.resize_flow_metrics.resize_updates_applied, 1);
    assert_eq!(
        state.current_visual_root_window_geometry(surface_id),
        Some(WindowGeometry::new(
            SurfacePlacement::absolute_root_at(10, 20),
            340,
            250,
        ))
    );

    assert_eq!(
        state.update_window_interaction_by_id_for_input(interaction.id, 150.0, 160.0),
        InteractionUpdateOutcome::QueuedNewVisualWork
    );
    assert_eq!(state.resize_flow_metrics.resize_updates_applied, 1);
    assert!(state.end_window_interaction_by_id_with_reason(
        interaction.id,
        WindowInteractionEndReason::ExplicitEnd,
    ));
    assert_eq!(state.resize_flow_metrics.resize_updates_applied, 2);
    assert_eq!(
        state.resize_flow_metrics.floating_geometry_terminal_flushes,
        1
    );
    assert_eq!(
        state.current_visual_root_window_geometry(surface_id),
        Some(WindowGeometry::new(
            SurfacePlacement::absolute_root_at(10, 20),
            350,
            260,
        ))
    );
}

#[test]
fn failed_begin_does_not_capture_native_input() {
    let mut state = CompositorState::default();

    assert!(!state.begin_window_resize_at_with_trigger(100.0, 100.0, 0x111));

    assert!(!state.window_interaction_active());
}

#[test]
fn floating_resize_cancellation_discards_pending_geometry() {
    let mut state = CompositorState {
        window_interaction: Some(test_window_interaction(
            44,
            WindowInteractionKind::Resize(ResizeEdges::BOTTOM_RIGHT),
            None,
        )),
        ..Default::default()
    };
    let interaction_id = WindowInteractionId::new(44);

    assert!(state.update_window_interaction_by_id(interaction_id, 160.0, 170.0));
    assert!(state.pending_floating_resize.is_some());
    assert!(state.end_window_interaction_by_id_with_reason(
        interaction_id,
        WindowInteractionEndReason::ExplicitCancel,
    ));

    assert!(state.pending_floating_resize.is_none());
    assert_eq!(state.resize_flow_metrics.resize_updates_applied, 0);
    assert_eq!(state.resize_flow_metrics.floating_geometry_stale_drops, 0);
}

#[test]
fn root_native_interaction_construction_records_root_motion_target() {
    let interaction = test_window_interaction_with_target(
        1,
        WindowInteractionKind::Move,
        WindowInteractionSource::NativeBinding,
        None,
        Some(42),
    );

    assert_eq!(interaction.pointer_motion_surface_id, Some(42));
}

#[test]
fn interaction_debug_snapshot_is_read_only_and_authoritative() {
    let interaction = test_window_interaction_with_target(
        7,
        WindowInteractionKind::Resize(ResizeEdges::BOTTOM_RIGHT),
        WindowInteractionSource::NativeBinding,
        Some(0x111),
        Some(84),
    );
    let snapshot = interaction.debug_snapshot();

    assert_eq!(snapshot.interaction_id, 7);
    assert_eq!(snapshot.resize_interaction_id, Some(7));
    assert_eq!(snapshot.root_surface_id, 42);
    assert_eq!(snapshot.pointer_motion_surface_id, Some(84));
    assert_eq!(snapshot.trigger_button, Some(0x111));
    assert_eq!(snapshot.start_pointer_x, 100.0);
    assert_eq!(snapshot.start_pointer_y, 100.0);
}

#[test]
fn subsurface_native_interaction_construction_records_exact_motion_target() {
    let interaction = test_window_interaction_with_target(
        1,
        WindowInteractionKind::Resize(ResizeEdges::BOTTOM_RIGHT),
        WindowInteractionSource::NativeBinding,
        Some(0x111),
        Some(84),
    );

    assert_eq!(interaction.root_surface_id, 42);
    assert_eq!(interaction.pointer_motion_surface_id, Some(84));
}

#[test]
fn xdg_move_and_resize_construction_records_exact_press_target() {
    let move_interaction = test_window_interaction_with_target(
        1,
        WindowInteractionKind::Move,
        WindowInteractionSource::XdgToplevelMove,
        Some(0x111),
        Some(84),
    );
    let resize_interaction = test_window_interaction_with_target(
        2,
        WindowInteractionKind::Resize(ResizeEdges::BOTTOM_RIGHT),
        WindowInteractionSource::XdgToplevelResize,
        Some(0x112),
        Some(85),
    );

    assert_eq!(move_interaction.pointer_motion_surface_id, Some(84));
    assert_eq!(resize_interaction.pointer_motion_surface_id, Some(85));
}

#[test]
fn server_decoration_construction_has_no_motion_target() {
    let begin = test_begin_window_interaction(
        42,
        None,
        WindowInteractionKind::Resize(ResizeEdges::BOTTOM_RIGHT),
        WindowInteractionSource::NativeBinding,
    );

    assert_eq!(begin.pointer_motion_surface_id, None);
}

#[test]
fn window_interaction_without_target_dispatches_nothing() {
    let mut state = CompositorState {
        window_interaction: Some(test_window_interaction(
            1,
            WindowInteractionKind::Move,
            None,
        )),
        ..Default::default()
    };

    assert_eq!(
        state.send_window_interaction_pointer_motion(42_000, 120.0, 130.0),
        0
    );
    assert_eq!(state.last_pointer_motion_usec, None);
}

#[test]
fn failed_begin_with_invalid_motion_target_does_not_capture_interaction() {
    let mut state = CompositorState::default();

    assert!(
        !state.begin_window_interaction_for_root(test_begin_window_interaction(
            42,
            Some(84),
            WindowInteractionKind::Move,
            WindowInteractionSource::NativeBinding,
        ))
    );

    assert!(!state.window_interaction_active());
}

#[test]
fn tiled_normal_window_rejects_move_and_resize_interactions() {
    let mut state = CompositorState::new(None);
    let window_id = state.allocate_window_id().expect("window id");
    state
        .insert_desktop_window(DesktopWindow::new_xdg(window_id, 42))
        .expect("desktop window");
    state
        .window_mut(window_id)
        .expect("desktop window")
        .management = Some(
        WindowManagementState::new(WorkspaceLocation::Regular(
            WorkspaceId::new(1).expect("workspace"),
        ))
        .with_layout(LayoutMembership::Tiled),
    );
    state.append_renderable_surface(test_renderable_surface(42, 300, 200));

    for kind in [
        WindowInteractionKind::Move,
        WindowInteractionKind::Resize(ResizeEdges::BOTTOM_RIGHT),
    ] {
        assert!(
            !state.begin_window_interaction_for_root(BeginWindowInteraction::for_test(
                Some(window_id),
                42,
                100.0,
                100.0,
                kind,
                WindowInteractionSource::NativeBinding,
                None,
            ))
        );
        assert!(!state.window_interaction_active());
    }
}

#[test]
fn minimizing_and_restoring_a_tiled_window_reflows_the_surviving_leaf_atomically() {
    let mut state = CompositorState::new(None);
    let first = state.allocate_window_id().expect("first window id");
    let second = state.allocate_window_id().expect("second window id");
    state
        .insert_desktop_window(DesktopWindow::new_xdg(first, 52))
        .expect("first window");
    state
        .insert_desktop_window(DesktopWindow::new_xdg(second, 53))
        .expect("second window");
    for surface in [
        test_renderable_surface(52, 300, 200),
        test_renderable_surface(53, 300, 200),
    ] {
        state.append_renderable_surface(surface);
    }

    state.focused_window_id = Some(first);
    assert!(state.toggle_focused_window_layout());
    state.focused_window_id = Some(second);
    assert!(state.toggle_focused_window_layout());
    let location = state
        .window(first)
        .expect("first window")
        .management
        .expect("management")
        .location();

    let before_minimize = state.render_generation;
    assert!(state.minimize_desktop_window(first));
    assert_eq!(state.render_generation, before_minimize + 1);
    assert_eq!(
        state.render_generation_cause,
        RenderGenerationCause::LayoutReflow
    );
    let survivor = state
        .tiled_layout
        .calculate(
            location,
            state.layout_root_rect(),
            &[
                crate::wm::layout::LayoutWindowSnapshot::new(first).with_minimized(true),
                crate::wm::layout::LayoutWindowSnapshot::new(second),
            ],
        )
        .expect("layout plan")
        .target_for_window(second)
        .expect("surviving target");
    assert_eq!(
        state.current_visual_root_window_geometry(53),
        Some(WindowGeometry::new(
            SurfacePlacement::absolute_root_at(survivor.tile().x(), survivor.tile().y()),
            survivor.tile().width(),
            survivor.tile().height(),
        ))
    );

    let before_restore = state.render_generation;
    assert!(state.restore_minimized_desktop_window(first));
    assert_eq!(state.render_generation, before_restore + 1);
    assert_eq!(
        state.render_generation_cause,
        RenderGenerationCause::LayoutReflow
    );
    assert!(
        state
            .tiled_layout
            .tree(location)
            .is_some_and(|tree| tree.contains_window(first))
    );
}

#[test]
fn failed_begin_with_missing_resource_does_not_mutate_resize_flow() {
    let mut state = CompositorState::default();
    state.append_renderable_surface(test_renderable_surface(42, 300, 200));
    let mut flow = ResizeConfigureFlow::default();
    flow.mark_sent(
        PendingResizeConfigure {
            surface_id: 42,
            width: 320,
            height: 220,
            placement: SurfacePlacement::root(),
            edges: ResizeEdges::BOTTOM_RIGHT,
            resizing: true,
            interaction_id: ResizeInteractionId::new(1),
        },
        10,
        1,
    );
    state.resize_configure_flows.insert(42, flow);

    assert!(!state.begin_window_resize_at_with_trigger(
        f64::from(render::FIRST_SURFACE_OFFSET.0) + 299.0,
        f64::from(render::FIRST_SURFACE_OFFSET.1) + 199.0,
        0x111,
    ));

    let flow = state.resize_configure_flows.get(&42).expect("resize flow");
    assert_eq!(flow.retained_configure_count(), 1);
    assert_eq!(state.resize_flow_metrics.resize_interactions_started, 0);
    assert!(!state.window_interaction_active());
}

#[test]
fn active_resize_rejects_begin_move() {
    let mut state = CompositorState {
        window_interaction: Some(test_window_interaction(
            1,
            WindowInteractionKind::Resize(ResizeEdges::BOTTOM_RIGHT),
            Some(0x111),
        )),
        ..Default::default()
    };

    assert!(!state.begin_window_interaction_at(
        100.0,
        100.0,
        WindowInteractionKind::Move,
        WindowInteractionSource::NativeBinding,
        Some(0x110),
        None,
    ));

    assert!(matches!(
        state.window_interaction.map(|interaction| interaction.kind),
        Some(WindowInteractionKind::Resize(_))
    ));
}

#[test]
fn second_begin_rejection_logs_active_interaction_snapshot() {
    let active = test_window_interaction(
        7,
        WindowInteractionKind::Resize(ResizeEdges::BOTTOM_RIGHT),
        Some(0x111),
    );
    let begin = test_begin_window_interaction(
        42,
        None,
        WindowInteractionKind::Move,
        WindowInteractionSource::NativeBinding,
    );
    let line = format_begin_rejection(
        "interaction_already_active",
        begin,
        Some(active.debug_snapshot()),
    );

    assert!(line.contains("event=begin reason=interaction_already_active"));
    assert!(line.contains("active_interaction_id=7"));
    assert!(line.contains("active_root=42"));
    assert!(line.contains("active_kind=Resize"));
    assert!(line.contains("active_trigger_button=273"));
    assert!(line.contains("active_drag_committed=false"));
}

#[test]
fn active_move_rejects_begin_resize() {
    let mut state = CompositorState {
        window_interaction: Some(test_window_interaction(
            1,
            WindowInteractionKind::Move,
            Some(0x110),
        )),
        ..Default::default()
    };

    assert!(!state.begin_window_interaction_at(
        100.0,
        100.0,
        WindowInteractionKind::Resize(ResizeEdges::BOTTOM_RIGHT),
        WindowInteractionSource::NativeBinding,
        Some(0x111),
        None,
    ));

    assert_eq!(
        state.window_interaction.map(|interaction| interaction.kind),
        Some(WindowInteractionKind::Move)
    );
}

#[test]
fn stale_interaction_update_is_ignored() {
    let mut state = CompositorState {
        window_interaction: Some(test_window_interaction(
            2,
            WindowInteractionKind::Resize(ResizeEdges::BOTTOM_RIGHT),
            Some(0x111),
        )),
        ..Default::default()
    };

    assert!(!state.update_window_interaction_by_id(WindowInteractionId::new(1), 150.0, 150.0));

    assert_eq!(
        state.active_window_interaction_id(),
        Some(WindowInteractionId::new(2))
    );
}

#[test]
fn stale_interaction_end_is_ignored() {
    let mut state = CompositorState {
        window_interaction: Some(test_window_interaction(
            2,
            WindowInteractionKind::Move,
            Some(0x110),
        )),
        ..Default::default()
    };

    assert!(!state.end_window_interaction_by_id_with_reason(
        WindowInteractionId::new(1),
        WindowInteractionEndReason::ExplicitEnd,
    ));

    assert_eq!(
        state.active_window_interaction_id(),
        Some(WindowInteractionId::new(2))
    );
}

#[test]
fn non_trigger_button_release_does_not_end_resize() {
    let mut state = CompositorState {
        window_interaction: Some(test_window_interaction(
            1,
            WindowInteractionKind::Resize(ResizeEdges::BOTTOM_RIGHT),
            Some(0x111),
        )),
        ..Default::default()
    };

    assert!(!state.end_window_interaction_for_button(0x110).ended());

    assert!(state.window_interaction_active());
}

#[test]
fn client_owned_trigger_release_reports_client_delivery() {
    let mut state = CompositorState {
        window_interaction: Some(test_window_interaction_with_target(
            1,
            WindowInteractionKind::Move,
            WindowInteractionSource::X11NetWmMoveResize,
            Some(0x110),
            Some(42),
        )),
        ..Default::default()
    };

    assert!(matches!(
        state.end_window_interaction_for_button(0x110),
        WindowInteractionButtonRelease::Ended {
            delivery: TriggerReleaseDelivery::ClientOwned,
            ..
        }
    ));
}

#[test]
fn compositor_owned_trigger_release_reports_consumed_delivery() {
    let mut state = CompositorState {
        window_interaction: Some(test_window_interaction_with_target(
            1,
            WindowInteractionKind::Move,
            WindowInteractionSource::NativeBinding,
            Some(0x110),
            Some(42),
        )),
        ..Default::default()
    };

    assert!(matches!(
        state.end_window_interaction_for_button(0x110),
        WindowInteractionButtonRelease::Ended {
            delivery: TriggerReleaseDelivery::CompositorOwned,
            ..
        }
    ));
}

#[test]
fn normal_trigger_release_ends_interaction_once() {
    let mut state = CompositorState {
        window_interaction: Some(test_window_interaction(
            1,
            WindowInteractionKind::Move,
            Some(0x110),
        )),
        ..Default::default()
    };

    assert!(state.end_window_interaction_for_button(0x110).ended());
    assert!(!state.end_window_interaction_for_button(0x110).ended());
    assert!(!state.window_interaction_active());
    assert_eq!(
        state
            .window_interaction_release_metrics()
            .window_interaction_trigger_releases,
        1
    );
    assert_eq!(state.window_interaction_release_debug_records().len(), 1);
}

#[test]
fn interaction_end_does_not_wait_for_resize_ack() {
    let mut flow = ResizeConfigureFlow::default();
    flow.mark_sent(
        PendingResizeConfigure {
            surface_id: 42,
            width: 640,
            height: 480,
            placement: SurfacePlacement::root_at(20, 30),
            edges: ResizeEdges::BOTTOM_RIGHT,
            resizing: true,
            interaction_id: ResizeInteractionId::new(1),
        },
        10,
        1,
    );
    let mut state = CompositorState {
        window_interaction: Some(test_window_interaction(
            1,
            WindowInteractionKind::Resize(ResizeEdges::BOTTOM_RIGHT),
            Some(0x111),
        )),
        resize_configure_flows: [(42, flow)].into_iter().collect(),
        ..Default::default()
    };

    assert!(state.end_window_interaction_for_button(0x111).ended());
    assert!(!state.window_interaction_active());
    assert_eq!(
        state.resize_configure_flows[&42].in_flight_configure_count(),
        1
    );
}

#[test]
fn interaction_end_does_not_wait_for_resize_commit() {
    let mut flow = ResizeConfigureFlow::default();
    flow.mark_sent(
        PendingResizeConfigure {
            surface_id: 42,
            width: 640,
            height: 480,
            placement: SurfacePlacement::root_at(20, 30),
            edges: ResizeEdges::BOTTOM_RIGHT,
            resizing: true,
            interaction_id: ResizeInteractionId::new(1),
        },
        10,
        1,
    );
    assert_eq!(flow.ack(10), ResizeAckDecision::Matched);
    assert!(flow.capture(1).is_some());
    let mut state = CompositorState {
        window_interaction: Some(test_window_interaction(
            1,
            WindowInteractionKind::Resize(ResizeEdges::BOTTOM_RIGHT),
            Some(0x111),
        )),
        resize_configure_flows: [(42, flow)].into_iter().collect(),
        ..Default::default()
    };

    assert!(state.end_window_interaction_for_button(0x111).ended());
    assert!(!state.window_interaction_active());
    assert_eq!(state.resize_configure_flows[&42].captured_count(), 1);
}

#[test]
fn x11_resize_release_finalizes_preview_without_xdg_commit() {
    let surface_id = 42;
    let interaction_id = ResizeInteractionId::new(1);
    let final_placement = SurfacePlacement::root_at(30, 40);
    let snapshot = test_x11_snapshot(surface_id);
    let mut state = CompositorState::new(None);
    let window_id = state.allocate_window_id().expect("window id");
    state
        .insert_desktop_window(DesktopWindow::new_x11(window_id, snapshot))
        .expect("X11 desktop window");
    state.append_renderable_surface(test_renderable_surface(surface_id, 300, 200));
    state.set_surface_placement(surface_id, SurfacePlacement::root_at(10, 20));
    state.toplevel_visual_geometries.insert(
        surface_id,
        ToplevelVisualGeometry {
            placement: final_placement,
            width: 360,
            height: 240,
            active_resize: Some(interaction_id),
            mode_transition: false,
            xdg_mode_transition_fence: None,
        },
    );
    state.active_toplevel_resizes.insert(
        surface_id,
        ActiveToplevelResize {
            interaction_id,
            flow_sequence: 1,
            edges: ResizeEdges::BOTTOM_RIGHT,
            activated_at: Instant::now(),
            superseded_by_move: false,
        },
    );
    state.update_toplevel_visual_render_assignment(surface_id);
    let mut interaction = test_window_interaction(
        1,
        WindowInteractionKind::Resize(ResizeEdges::BOTTOM_RIGHT),
        Some(0x111),
    );
    interaction.window_id = window_id;
    interaction.drag_committed = true;
    state.window_interaction = Some(interaction);
    assert!(state.renderable_surfaces[0].visual_clip.is_some());

    assert!(state.end_window_interaction_for_button(0x111).ended());

    assert!(state.active_toplevel_resizes.contains_key(&surface_id));
    assert_eq!(
        state.toplevel_visual_geometries[&surface_id].active_resize,
        Some(interaction_id)
    );
    assert!(state.renderable_surfaces[0].visual_clip.is_some());
    assert_eq!(
        state.surface_placement(surface_id),
        final_placement,
        "release seals compositor placement before the XWayland content response"
    );
    let backend_commands = state.take_backend_commands();
    assert!(matches!(
        backend_commands.as_slice(),
        [crate::compositor::window_backend::WindowBackendCommand::FinalizeResize { .. }]
    ));

    let handle = match state.window(window_id).expect("window").backend {
        WindowBackend::X11(handle) => handle,
        WindowBackend::Xdg(_) => panic!("expected X11 backend"),
    };
    // Pointer ownership has ended, but resize-specific visual clipping remains
    // until the pending XWayland content transaction presents matching pixels.
    assert!(state.x11_resize_active(handle));
    assert!(state.renderable_surfaces[0].visual_clip.is_some());
    assert!(state.finalize_x11_resize(handle));
    assert!(!state.finalize_x11_resize(handle));
    assert!(!state.active_toplevel_resizes.contains_key(&surface_id));
    assert_eq!(
        state.toplevel_visual_geometries[&surface_id].active_resize,
        None
    );
    assert_eq!(
        state.renderable_surfaces[0]
            .visual_clip
            .as_ref()
            .map(|clip| clip.logical_target()),
        Some(crate::compositor::SurfaceTargetRect::new(30, 40, 360, 240))
    );
    assert_eq!(state.surface_placement(surface_id), final_placement);
}

#[test]
fn active_x11_resize_keeps_stale_surface_at_committed_size() {
    let surface_id = 42;
    let interaction_id = ResizeInteractionId::new(1);
    let snapshot = test_x11_snapshot(surface_id);
    let handle = snapshot.handle;
    let mut state = CompositorState::new(None);
    let window_id = state.allocate_window_id().expect("window id");
    state
        .insert_desktop_window(DesktopWindow::new_x11(window_id, snapshot))
        .expect("X11 desktop window");
    state.append_renderable_surface(test_renderable_surface(surface_id, 300, 200));
    state.active_toplevel_resizes.insert(
        surface_id,
        ActiveToplevelResize {
            interaction_id,
            flow_sequence: 1,
            edges: ResizeEdges::BOTTOM_RIGHT,
            activated_at: Instant::now(),
            superseded_by_move: false,
        },
    );

    assert!(state.set_x11_geometry(
        handle,
        crate::xwayland::xwm::X11Geometry {
            x: 10,
            y: 20,
            width: 600,
            height: 400,
        },
    ));

    assert_eq!(state.renderable_surfaces[0].render_target_size, None);
    assert_eq!(
        state.x11_client_render_target_size(
            surface_id,
            BufferSize::new(300, 200).expect("committed size"),
        ),
        None,
        "Hyprland keeps stale Xwayland content at its committed size during an interactive resize",
    );
}

#[test]
fn finished_x11_resize_keeps_stale_surface_at_one_to_one() {
    let surface_id = 42;
    let interaction_id = ResizeInteractionId::new(1);
    let snapshot = test_x11_snapshot(surface_id);
    let handle = snapshot.handle;
    let mut state = CompositorState::new(None);
    let window_id = state.allocate_window_id().expect("window id");
    state
        .insert_desktop_window(DesktopWindow::new_x11(window_id, snapshot))
        .expect("X11 desktop window");
    state.append_renderable_surface(test_renderable_surface(surface_id, 300, 200));
    state.active_toplevel_resizes.insert(
        surface_id,
        ActiveToplevelResize {
            interaction_id,
            flow_sequence: 1,
            edges: ResizeEdges::BOTTOM_RIGHT,
            activated_at: Instant::now(),
            superseded_by_move: false,
        },
    );
    assert!(state.set_x11_geometry(
        handle,
        crate::xwayland::xwm::X11Geometry {
            x: 10,
            y: 20,
            width: 600,
            height: 400,
        },
    ));
    assert_eq!(state.renderable_surfaces[0].render_target_size, None);

    assert!(state.finalize_x11_resize(handle));

    assert_eq!(
        state.renderable_surfaces[0].render_target_size, None,
        "final interactive resize must not stretch stale XWayland content",
    );
}

#[test]
fn absolute_x11_move_preserves_root_placement_mode() {
    let surface_id = 42;
    let snapshot = test_x11_snapshot(surface_id);
    let mut state = CompositorState::new(None);
    let window_id = state.allocate_window_id().expect("window id");
    state
        .insert_desktop_window(DesktopWindow::new_x11(window_id, snapshot))
        .expect("X11 desktop window");
    state.append_renderable_surface(test_renderable_surface(surface_id, 300, 200));
    state.set_surface_placement(surface_id, SurfacePlacement::absolute_root_at(10, 20));
    let mut interaction = test_window_interaction(1, WindowInteractionKind::Move, None);
    interaction.window_id = window_id;
    interaction.start_placement = SurfacePlacement::absolute_root_at(10, 20);
    state.window_interaction = Some(interaction);

    assert!(state.update_window_interaction_by_id(interaction.id, 125.0, 135.0));
    assert!(state.flush_pending_floating_interaction_geometry());

    let expected = SurfacePlacement::absolute_root_at(35, 55);
    assert_eq!(state.surface_placement(surface_id), expected);
    assert!(matches!(
        state.take_backend_commands().as_slice(),
        [crate::compositor::window_backend::WindowBackendCommand::Configure {
            geometry,
            resizing: false,
            ..
        }] if geometry.placement == expected
    ));
}

#[path = "window_interaction_xwayland_tests.rs"]
mod xwayland_materialized_placement_tests;

#[test]
fn absolute_xdg_move_updates_scene_without_queued_backend_position_command() {
    let surface_id = 42;
    let mut state = CompositorState::new(None);
    let window_id = state.allocate_window_id().expect("window id");
    state
        .insert_desktop_window(DesktopWindow::new_xdg(window_id, surface_id))
        .expect("XDG desktop window");
    state.append_renderable_surface(test_renderable_surface(surface_id, 300, 200));
    state.set_surface_placement(surface_id, SurfacePlacement::absolute_root_at(10, 20));
    let mut interaction = test_window_interaction(1, WindowInteractionKind::Move, None);
    interaction.window_id = window_id;
    interaction.start_placement = SurfacePlacement::absolute_root_at(10, 20);
    state.window_interaction = Some(interaction);

    assert!(state.update_window_interaction_by_id(interaction.id, 125.0, 135.0));
    assert!(state.flush_pending_floating_interaction_geometry());

    assert_eq!(
        state.surface_placement(surface_id),
        SurfacePlacement::absolute_root_at(35, 55)
    );
    assert!(state.backend_commands.is_empty());
}

#[test]
fn interactive_move_keeps_latest_pointer_target_until_terminal_flush() {
    let surface_id = 42;
    let mut state = CompositorState::new(None);
    let window_id = state.allocate_window_id().expect("window id");
    state
        .insert_desktop_window(DesktopWindow::new_xdg(window_id, surface_id))
        .expect("XDG desktop window");
    state.append_renderable_surface(test_renderable_surface(surface_id, 300, 200));
    state.set_surface_placement(surface_id, SurfacePlacement::absolute_root_at(10, 20));
    let mut interaction = test_window_interaction(1, WindowInteractionKind::Move, None);
    interaction.window_id = window_id;
    interaction.start_placement = SurfacePlacement::absolute_root_at(10, 20);
    state.window_interaction = Some(interaction);

    assert!(state.update_window_interaction_by_id(interaction.id, 125.0, 135.0));
    assert!(state.update_window_interaction_by_id(interaction.id, 180.0, 190.0));
    assert_eq!(
        state.surface_placement(surface_id),
        SurfacePlacement::absolute_root_at(10, 20)
    );
    assert!(state.pending_window_interaction_pointer.is_some());
    assert_eq!(state.resize_flow_metrics.pending_move_updates_replaced, 1);

    assert!(state.end_window_interaction_by_id_with_reason(
        interaction.id,
        WindowInteractionEndReason::ExplicitEnd,
    ));
    assert_eq!(
        state.surface_placement(surface_id),
        SurfacePlacement::absolute_root_at(90, 110)
    );
    assert_eq!(state.resize_flow_metrics.raw_pointer_move_updates, 2);
    assert_eq!(state.resize_flow_metrics.move_updates_applied, 1);
}

#[test]
fn absolute_x11_resize_preserves_root_placement_mode() {
    let surface_id = 42;
    let snapshot = test_x11_snapshot(surface_id);
    let mut state = CompositorState::new(None);
    let window_id = state.allocate_window_id().expect("window id");
    state
        .insert_desktop_window(DesktopWindow::new_x11(window_id, snapshot))
        .expect("X11 desktop window");
    state.append_renderable_surface(test_renderable_surface(surface_id, 300, 200));
    state.set_surface_placement(surface_id, SurfacePlacement::absolute_root_at(10, 20));
    let mut interaction = test_window_interaction(
        1,
        WindowInteractionKind::Resize(ResizeEdges::new(true, false, true, false)),
        None,
    );
    interaction.window_id = window_id;
    interaction.start_placement = SurfacePlacement::absolute_root_at(10, 20);
    state.window_interaction = Some(interaction);

    assert!(state.update_window_interaction_by_id(interaction.id, 120.0, 130.0));
    assert!(state.flush_pending_floating_interaction_geometry());

    let expected = SurfacePlacement::absolute_root_at(30, 50);
    assert_eq!(
        state.toplevel_visual_geometries[&surface_id].placement,
        expected
    );
    assert!(matches!(
        state.take_backend_commands().as_slice(),
        [crate::compositor::window_backend::WindowBackendCommand::Configure {
            geometry,
            resizing: true,
            ..
        }] if geometry.placement == expected
    ));
}

#[test]
fn interactive_resize_updates_visual_geometry_before_frame_prepare() {
    let surface_id = 42;
    let snapshot = test_x11_snapshot(surface_id);
    let mut state = CompositorState::new(None);
    let window_id = state.allocate_window_id().expect("window id");
    state
        .insert_desktop_window(DesktopWindow::new_x11(window_id, snapshot))
        .expect("X11 desktop window");
    state.append_renderable_surface(test_renderable_surface(surface_id, 300, 200));
    let mut interaction = test_window_interaction(
        1,
        WindowInteractionKind::Resize(ResizeEdges::new(true, false, true, false)),
        None,
    );
    interaction.window_id = window_id;
    interaction.start_placement = SurfacePlacement::absolute_root_at(10, 20);
    state.window_interaction = Some(interaction);

    assert!(state.update_window_interaction_by_id(interaction.id, 120.0, 130.0));
    assert!(state.flush_pending_floating_interaction_geometry());

    assert_eq!(
        state.current_visual_root_window_geometry(surface_id),
        Some(WindowGeometry::new(
            SurfacePlacement::absolute_root_at(30, 50),
            280,
            170,
        )),
        "processed pointer geometry must be visible before frame preparation",
    );
}

#[test]
fn left_and_top_resize_preserve_fixed_opposite_edges() {
    let surface_id = 42;
    let snapshot = test_x11_snapshot(surface_id);
    let mut state = CompositorState::new(None);
    let window_id = state.allocate_window_id().expect("window id");
    state
        .insert_desktop_window(DesktopWindow::new_x11(window_id, snapshot))
        .expect("X11 desktop window");
    state.window_mut(window_id).expect("window").constraints = WindowConstraints {
        min_width: Some(500),
        min_height: Some(400),
        ..WindowConstraints::default()
    };

    let geometry = state.clamp_resize_geometry(
        surface_id,
        WindowGeometry::new(SurfacePlacement::root_at(100, 100), 300, 200),
        ResizeEdges::new(true, false, true, false),
    );
    assert_eq!(geometry.width, 500);
    assert_eq!(geometry.height, 400);
    assert_eq!(geometry.placement, SurfacePlacement::root_at(-100, -100));
}

#[test]
fn new_move_can_begin_after_resize_release_with_outstanding_protocol_work() {
    let mut flow = ResizeConfigureFlow::default();
    flow.mark_sent(
        PendingResizeConfigure {
            surface_id: 42,
            width: 640,
            height: 480,
            placement: SurfacePlacement::root_at(20, 30),
            edges: ResizeEdges::BOTTOM_RIGHT,
            resizing: true,
            interaction_id: ResizeInteractionId::new(1),
        },
        10,
        1,
    );
    let mut state = CompositorState {
        window_interaction: Some(test_window_interaction(
            1,
            WindowInteractionKind::Resize(ResizeEdges::BOTTOM_RIGHT),
            Some(0x111),
        )),
        resize_configure_flows: [(42, flow)].into_iter().collect(),
        ..Default::default()
    };

    assert!(state.end_window_interaction_for_button(0x111).ended());
    assert!(state.resize_configure_flows[&42].has_in_flight());
    assert!(!state.window_interaction_active());
}

#[test]
fn xdg_resize_trigger_release_reports_client_delivery() {
    let mut state = CompositorState {
        window_interaction: Some(test_window_interaction_with_target(
            1,
            WindowInteractionKind::Resize(ResizeEdges::BOTTOM_RIGHT),
            WindowInteractionSource::XdgToplevelResize,
            Some(0x110),
            Some(42),
        )),
        ..Default::default()
    };

    assert!(matches!(
        state.end_window_interaction_for_button(0x110),
        WindowInteractionButtonRelease::Ended {
            delivery: TriggerReleaseDelivery::ClientOwned,
            context: WindowInteractionReleaseContext {
                source: WindowInteractionSource::XdgToplevelResize,
                ..
            },
        }
    ));

    assert!(!state.window_interaction_active());
}

fn run_m7_resize_crossing_stress(source: WindowInteractionSource) {
    let mut state = CompositorState::new(None);
    let snapshot = test_x11_snapshot(42);
    let window_id = state.allocate_window_id().expect("window id");
    state
        .insert_desktop_window(DesktopWindow::new_x11(window_id, snapshot))
        .expect("X11 desktop window");
    state.append_renderable_surface(test_renderable_surface(42, 300, 200));
    for cycle in 0..100 {
        let mut interaction = test_window_interaction_with_target(
            cycle + 1,
            WindowInteractionKind::Resize(ResizeEdges::new(true, false, true, false)),
            source,
            Some(0x110),
            Some(84),
        );
        interaction.window_id = window_id;
        state.window_interaction = Some(interaction);

        let x = if cycle % 2 == 0 { 280.0 } else { 20.0 };
        let y = if cycle % 2 == 0 { 240.0 } else { 30.0 };
        assert!(state.update_window_interaction(x, y), "cycle {cycle}");
        let interaction = state
            .window_interaction
            .expect("resize interaction remains captured");
        assert_eq!(interaction.root_surface_id, 42, "cycle {cycle}");
        assert_eq!(
            interaction.pointer_motion_surface_id,
            Some(84),
            "cycle {cycle}"
        );
        assert!(state.cancel_window_interaction(WindowInteractionEndReason::ExplicitEnd));
        assert!(!state.window_interaction_active(), "cycle {cycle}");
    }
    assert_eq!(
        state
            .window_interaction_release_metrics()
            .window_interaction_post_terminal_pointer_refreshes,
        100
    );
}

#[test]
fn m7_a_hundred_xdg_resize_crossing_cycles_keep_motion_owner() {
    run_m7_resize_crossing_stress(WindowInteractionSource::XdgToplevelResize);
}

#[test]
fn m7_a_hundred_managed_x11_resize_crossing_cycles_keep_motion_owner() {
    run_m7_resize_crossing_stress(WindowInteractionSource::X11NetWmMoveResize);
}

#[test]
fn m7_a_hundred_pointer_refreshes_during_resize_keep_interaction_authority() {
    let mut state = CompositorState {
        window_interaction: Some(test_window_interaction_with_target(
            1,
            WindowInteractionKind::Resize(ResizeEdges::new(true, false, true, false)),
            WindowInteractionSource::XdgToplevelResize,
            Some(0x110),
            Some(84),
        )),
        ..Default::default()
    };

    for cycle in 0..100 {
        state.clear_pointer_focus();
        assert!(state.window_interaction_active(), "cycle {cycle}");
        assert_eq!(
            state.active_window_interaction_id(),
            Some(WindowInteractionId::new(1))
        );
    }

    assert!(state.cancel_window_interaction(WindowInteractionEndReason::ExplicitEnd));
    assert!(!state.window_interaction_active());
    assert_eq!(
        state
            .window_interaction_release_metrics()
            .window_interaction_post_terminal_pointer_refreshes,
        1
    );
}

#[test]
fn xdg_move_trigger_release_reports_client_delivery() {
    let mut state = CompositorState {
        window_interaction: Some(test_window_interaction_with_target(
            1,
            WindowInteractionKind::Move,
            WindowInteractionSource::XdgToplevelMove,
            Some(0x110),
            Some(42),
        )),
        ..Default::default()
    };

    assert!(matches!(
        state.end_window_interaction_for_button(0x110),
        WindowInteractionButtonRelease::Ended {
            delivery: TriggerReleaseDelivery::ClientOwned,
            context: WindowInteractionReleaseContext {
                source: WindowInteractionSource::XdgToplevelMove,
                ..
            },
        }
    ));
    assert!(!state.window_interaction_active());
}

#[test]
fn consumed_trigger_release_is_detected_by_reconciliation() {
    let mut state = CompositorState {
        window_interaction: Some(test_window_interaction_with_target(
            1,
            WindowInteractionKind::Resize(ResizeEdges::BOTTOM_RIGHT),
            WindowInteractionSource::XdgToplevelResize,
            Some(0x111),
            Some(42),
        )),
        ..Default::default()
    };

    assert!(state.reconcile_window_interaction_trigger(false));
    assert!(!state.window_interaction_active());
    assert_eq!(
        state
            .window_interaction_release_metrics()
            .window_interaction_post_terminal_pointer_refreshes,
        1
    );
}

#[test]
fn trigger_reconciliation_keeps_valid_held_interaction() {
    let mut state = CompositorState {
        window_interaction: Some(test_window_interaction(
            1,
            WindowInteractionKind::Resize(ResizeEdges::BOTTOM_RIGHT),
            Some(0x111),
        )),
        ..Default::default()
    };

    assert!(!state.reconcile_window_interaction_trigger(true));
    assert!(state.window_interaction_active());
}

#[test]
fn session_suspend_cancels_active_window_interaction() {
    let mut state = CompositorState {
        window_interaction: Some(test_window_interaction(
            1,
            WindowInteractionKind::Resize(ResizeEdges::BOTTOM_RIGHT),
            Some(0x111),
        )),
        interaction_cursor_override: Some(InteractionCursorOverride {
            shape: InteractionCursorShape::ResizeDiagonalNwSe,
        }),
        ..Default::default()
    };

    assert!(state.clear_window_interaction_state(WindowInteractionEndReason::SessionSuspended));
    assert!(!state.window_interaction_active());
    assert!(state.interaction_cursor_override.is_none());
}

#[test]
fn surface_destroy_cancels_active_window_interaction() {
    let mut state = CompositorState {
        window_interaction: Some(test_window_interaction_with_target(
            1,
            WindowInteractionKind::Move,
            WindowInteractionSource::NativeBinding,
            Some(0x110),
            Some(42),
        )),
        interaction_cursor_override: Some(InteractionCursorOverride {
            shape: InteractionCursorShape::Move,
        }),
        ..Default::default()
    };

    state.clear_resize_state_for_surfaces(&[42]);

    assert!(!state.window_interaction_active());
    assert!(state.interaction_cursor_override.is_none());
    assert_eq!(
        state
            .window_interaction_release_metrics()
            .window_interaction_post_terminal_pointer_refreshes,
        1
    );
}

#[test]
fn terminal_cleanup_refreshes_pointer_focus_exactly_once() {
    let mut state = CompositorState {
        window_interaction: Some(test_window_interaction(
            1,
            WindowInteractionKind::Move,
            Some(0x110),
        )),
        interaction_cursor_override: Some(InteractionCursorOverride {
            shape: InteractionCursorShape::Move,
        }),
        ..Default::default()
    };

    assert!(state.end_window_interaction_for_button(0x110).ended());
    assert!(!state.end_window_interaction_for_button(0x110).ended());
    assert_eq!(
        state
            .window_interaction_release_metrics()
            .window_interaction_post_terminal_pointer_refreshes,
        1
    );
}

#[test]
fn interaction_cursor_shape_maps_every_window_resize_edge() {
    assert_eq!(
        InteractionCursorShape::for_window_interaction(WindowInteractionKind::Move),
        InteractionCursorShape::Move
    );
    assert_eq!(
        InteractionCursorShape::for_window_interaction(WindowInteractionKind::Resize(
            ResizeEdges::new(false, false, true, false),
        )),
        InteractionCursorShape::ResizeHorizontal
    );
    assert_eq!(
        InteractionCursorShape::for_window_interaction(WindowInteractionKind::Resize(
            ResizeEdges::new(false, false, false, true),
        )),
        InteractionCursorShape::ResizeHorizontal
    );
    assert_eq!(
        InteractionCursorShape::for_window_interaction(WindowInteractionKind::Resize(
            ResizeEdges::new(true, false, false, false),
        )),
        InteractionCursorShape::ResizeVertical
    );
    assert_eq!(
        InteractionCursorShape::for_window_interaction(WindowInteractionKind::Resize(
            ResizeEdges::new(false, true, false, false),
        )),
        InteractionCursorShape::ResizeVertical
    );
    assert_eq!(
        InteractionCursorShape::for_window_interaction(WindowInteractionKind::Resize(
            ResizeEdges::new(true, false, true, false),
        )),
        InteractionCursorShape::ResizeDiagonalNwSe
    );
    assert_eq!(
        InteractionCursorShape::for_window_interaction(WindowInteractionKind::Resize(
            ResizeEdges::BOTTOM_RIGHT,
        )),
        InteractionCursorShape::ResizeDiagonalNwSe
    );
    assert_eq!(
        InteractionCursorShape::for_window_interaction(WindowInteractionKind::Resize(
            ResizeEdges::new(true, false, false, true),
        )),
        InteractionCursorShape::ResizeDiagonalNeSw
    );
    assert_eq!(
        InteractionCursorShape::for_window_interaction(WindowInteractionKind::Resize(
            ResizeEdges::new(false, true, true, false),
        )),
        InteractionCursorShape::ResizeDiagonalNeSw
    );
}

#[test]
fn compositor_cursor_shape_boundary_maps_override_and_pointer() {
    let cases = [
        (None, crate::cursor_theme::CompositorCursorShape::Pointer),
        (
            Some(InteractionCursorShape::Move),
            crate::cursor_theme::CompositorCursorShape::Move,
        ),
        (
            Some(InteractionCursorShape::ResizeHorizontal),
            crate::cursor_theme::CompositorCursorShape::ResizeHorizontal,
        ),
        (
            Some(InteractionCursorShape::ResizeVertical),
            crate::cursor_theme::CompositorCursorShape::ResizeVertical,
        ),
        (
            Some(InteractionCursorShape::ResizeDiagonalNwSe),
            crate::cursor_theme::CompositorCursorShape::ResizeDiagonalNwSe,
        ),
        (
            Some(InteractionCursorShape::ResizeDiagonalNeSw),
            crate::cursor_theme::CompositorCursorShape::ResizeDiagonalNeSw,
        ),
    ];
    for (shape, expected) in cases {
        let state = CompositorState {
            interaction_cursor_override: shape.map(|shape| InteractionCursorOverride { shape }),
            ..Default::default()
        };
        assert_eq!(state.compositor_cursor_shape(), expected);
    }
}

#[test]
fn failed_interaction_begin_does_not_activate_cursor_override() {
    let mut state = CompositorState::default();

    assert!(!state.begin_window_resize_at_with_trigger(100.0, 100.0, 0x111));

    assert!(state.interaction_cursor_override.is_none());
}

#[test]
fn ending_window_interaction_clears_cursor_override_and_only_advances_cursor_generation() {
    let mut state = CompositorState {
        window_interaction: Some(test_window_interaction_with_target(
            1,
            WindowInteractionKind::Move,
            WindowInteractionSource::NativeBinding,
            Some(0x110),
            Some(42),
        )),
        interaction_cursor_override: Some(InteractionCursorOverride {
            shape: InteractionCursorShape::Move,
        }),
        ..Default::default()
    };
    let before_render_generation = state.render_generation;
    let before_scene_generation = state.scene_render_generation;

    assert!(state.end_window_interaction_for_button(0x110).ended());

    assert!(state.interaction_cursor_override.is_none());
    assert!(state.render_generation > before_render_generation);
    assert_eq!(state.scene_render_generation, before_scene_generation);
    assert_eq!(
        state.render_generation_cause,
        RenderGenerationCause::CursorState
    );
}

#[test]
fn interaction_cursor_motion_advances_cursor_generation_only() {
    let mut state = CompositorState {
        window_interaction: Some(test_window_interaction(
            1,
            WindowInteractionKind::Move,
            Some(0x110),
        )),
        interaction_cursor_override: Some(InteractionCursorOverride {
            shape: InteractionCursorShape::Move,
        }),
        ..Default::default()
    };
    let before_render_generation = state.render_generation;
    let before_cursor_generation = state.cursor_generation;
    let before_scene_generation = state.scene_render_generation;

    assert!(state.update_pointer_position_without_client_dispatch(150.0, 125.0));

    assert_eq!(state.render_generation, before_render_generation);
    assert!(state.cursor_generation > before_cursor_generation);
    assert_eq!(state.scene_render_generation, before_scene_generation);
}

#[test]
fn interaction_pointer_motion_updates_local_state_without_generic_hover_hit_testing() {
    let mut state = CompositorState {
        window_interaction: Some(test_window_interaction(
            1,
            WindowInteractionKind::Move,
            Some(0x110),
        )),
        interaction_cursor_override: Some(InteractionCursorOverride {
            shape: InteractionCursorShape::Move,
        }),
        pointer_hit_instrumentation_enabled: true,
        ..Default::default()
    };

    assert!(state.update_interaction_pointer_position_without_client_dispatch(150.0, 125.0));
    assert_eq!(state.pointer_hit_metrics.pointer_scene_hit_calls, 0);
    assert_eq!(
        state.pointer_hit_metrics.interaction_pointer_local_updates,
        1
    );
    assert_eq!(
        state
            .pointer_hit_metrics
            .interaction_generic_hover_hit_tests_avoided,
        1
    );
}

#[test]
fn fullscreen_transition_clears_interaction_cursor_override() {
    let mut state = CompositorState {
        window_interaction: Some(test_window_interaction_with_target(
            1,
            WindowInteractionKind::Resize(ResizeEdges::BOTTOM_RIGHT),
            WindowInteractionSource::NativeBinding,
            Some(0x110),
            Some(42),
        )),
        interaction_cursor_override: Some(InteractionCursorOverride {
            shape: InteractionCursorShape::ResizeDiagonalNwSe,
        }),
        ..Default::default()
    };

    state.clear_resize_state_for_surfaces(&[42]);

    assert!(!state.window_interaction_active());
    assert!(state.interaction_cursor_override.is_none());
}

#[test]
fn maximize_transition_clears_interaction_cursor_override() {
    let mut state = CompositorState {
        window_interaction: Some(test_window_interaction_with_target(
            1,
            WindowInteractionKind::Resize(ResizeEdges::BOTTOM_RIGHT),
            WindowInteractionSource::NativeBinding,
            Some(0x110),
            Some(42),
        )),
        interaction_cursor_override: Some(InteractionCursorOverride {
            shape: InteractionCursorShape::ResizeDiagonalNwSe,
        }),
        ..Default::default()
    };

    state.clear_resize_state_for_surfaces(&[42]);

    assert!(!state.window_interaction_active());
    assert!(state.interaction_cursor_override.is_none());
}

#[test]
fn client_disconnect_cleanup_path_clears_interaction_cursor_override() {
    let mut state = CompositorState {
        window_interaction: Some(test_window_interaction_with_target(
            1,
            WindowInteractionKind::Move,
            WindowInteractionSource::NativeBinding,
            Some(0x110),
            Some(42),
        )),
        interaction_cursor_override: Some(InteractionCursorOverride {
            shape: InteractionCursorShape::Move,
        }),
        ..Default::default()
    };

    state.clear_resize_state_for_surfaces(&[42]);

    assert!(!state.window_interaction_active());
    assert!(state.interaction_cursor_override.is_none());
}

#[test]
fn explicit_interaction_cancel_clears_interaction_cursor_override() {
    let mut state = CompositorState {
        window_interaction: Some(test_window_interaction(
            1,
            WindowInteractionKind::Move,
            Some(0x110),
        )),
        interaction_cursor_override: Some(InteractionCursorOverride {
            shape: InteractionCursorShape::Move,
        }),
        ..Default::default()
    };

    assert!(state.clear_window_interaction_state(WindowInteractionEndReason::ExplicitCancel));
    assert!(!state.window_interaction_active());
    assert!(state.interaction_cursor_override.is_none());
}

#[test]
fn pointer_focus_clear_preserves_active_interaction_cursor_and_resize_preview() {
    let mut state = CompositorState {
        window_interaction: Some(test_window_interaction(
            1,
            WindowInteractionKind::Resize(ResizeEdges::BOTTOM_RIGHT),
            Some(0x110),
        )),
        interaction_cursor_override: Some(InteractionCursorOverride {
            shape: InteractionCursorShape::ResizeDiagonalNwSe,
        }),
        ..Default::default()
    };

    state.clear_pointer_focus();

    assert!(state.window_interaction_active());
    assert!(state.interaction_cursor_override.is_some());
    assert_eq!(
        state.active_window_interaction_id(),
        Some(WindowInteractionId::new(1))
    );
}
