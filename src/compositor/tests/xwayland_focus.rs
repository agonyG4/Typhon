use super::*;
use crate::compositor::WindowId;
use crate::compositor::state::{WindowActivationOutcome, WindowFocusOutcome, WindowFocusReason};
use std::num::NonZeroU64;

fn admit_focus_pair(fixture: &mut super::StationaryPointerXwaylandFixture) -> (WindowId, WindowId) {
    let generation = XwaylandGeneration::new(NonZeroU64::new(1).expect("generation"));
    let mut first = fake_snapshot();
    first.surface_id = fixture.parent_surface_id;
    first.geometry.x = 40;
    first.geometry.y = 40;
    let first_handle = first.handle;

    let mut second = fake_snapshot();
    second.handle = X11WindowHandle::new(generation, 101);
    second.surface_id = fixture.popup_surface_id;
    second.geometry.x = 240;
    second.geometry.y = 40;
    let second_handle = second.handle;

    fixture
        .server
        .apply_xwayland_window_event(XwmEvent::WindowReady(first));
    fixture
        .server
        .apply_xwayland_window_event(XwmEvent::WindowReady(second));

    let first_id = fixture
        .server
        .state
        .window_id_for_x11_handle(first_handle)
        .expect("first managed window");
    let second_id = fixture
        .server
        .state
        .window_id_for_x11_handle(second_handle)
        .expect("second managed window");
    (first_id, second_id)
}

#[test]
fn xwayland_attachment_replacement_does_not_churn_window_focus_serial() {
    let mut fixture = stationary_pointer_xwayland_fixture();
    let mut snapshot = fake_snapshot();
    snapshot.surface_id = fixture.parent_surface_id;
    snapshot.geometry.x = 37;
    snapshot.geometry.y = 42;
    let handle = snapshot.handle;
    fixture
        .server
        .apply_xwayland_window_event(XwmEvent::WindowReady(snapshot));
    let window_id = fixture
        .server
        .state
        .window_id_for_x11_handle(handle)
        .expect("admitted X11 window");
    let focus_generation_before = fixture.server.state.focus_generation;
    let focus_serial_before = fixture
        .server
        .state
        .window(window_id)
        .expect("admitted X11 window")
        .last_focus_serial;

    fixture
        .server
        .apply_xwayland_association_event(XwmAssociationEvent::Associated {
            generation: handle.generation(),
            window: handle,
            surface_id: fixture.popup_surface_id,
        });

    assert_eq!(fixture.server.state.focused_window_id, Some(window_id));
    assert_eq!(
        fixture.server.state.focus_generation,
        focus_generation_before
    );
    assert_eq!(
        fixture
            .server
            .state
            .window(window_id)
            .expect("admitted X11 window")
            .last_focus_serial,
        focus_serial_before
    );
}

#[test]
fn desktop_focus_outcomes_distinguish_change_no_change_and_unavailable() {
    let mut fixture = stationary_pointer_xwayland_fixture();
    let mut snapshot = fake_snapshot();
    snapshot.surface_id = fixture.parent_surface_id;
    let handle = snapshot.handle;
    fixture
        .server
        .apply_xwayland_window_event(XwmEvent::WindowReady(snapshot));
    let window_id = fixture
        .server
        .state
        .window_id_for_x11_handle(handle)
        .expect("admitted X11 window");

    fixture.server.state.focused_surface = None;
    fixture.server.state.focused_window_id = None;

    assert_eq!(
        fixture
            .server
            .state
            .focus_desktop_window(window_id, WindowFocusReason::PointerEnter),
        WindowFocusOutcome::Changed
    );
    assert_eq!(
        fixture
            .server
            .state
            .focus_desktop_window(window_id, WindowFocusReason::PointerEnter),
        WindowFocusOutcome::NoChange
    );
    assert_eq!(
        fixture.server.state.focus_desktop_window(
            WindowId::new(NonZeroU64::new(999_999).expect("nonzero window id")),
            WindowFocusReason::PointerEnter,
        ),
        WindowFocusOutcome::Unavailable
    );
    assert_eq!(
        fixture
            .server
            .state
            .activate_desktop_window(window_id, WindowFocusReason::PointerPress),
        WindowActivationOutcome::NoChange
    );
}

#[test]
fn m7_a_hundred_click_focus_raise_cycles_deliver_to_the_captured_window() {
    let mut fixture = stationary_pointer_xwayland_fixture();
    let (first_id, second_id) = admit_focus_pair(&mut fixture);
    let _ = fixture.server.take_xwayland_backend_commands(0);

    for cycle in 0..100 {
        let _ = fixture.server.state.raise_window_id(second_id);
        assert_eq!(
            fixture.server.state.window_stacking.last().copied(),
            Some(second_id),
            "cycle {cycle}"
        );
        let before_press = fixture.server.state.window_stacking.clone();
        let _ = fixture.server.take_xwayland_backend_commands(0);

        assert!(matches!(
            fixture
                .server
                .state
                .focus_desktop_window(second_id, WindowFocusReason::PointerEnter),
            WindowFocusOutcome::Changed | WindowFocusOutcome::NoChange
        ));
        assert_eq!(
            fixture
                .server
                .state
                .focus_desktop_window(first_id, WindowFocusReason::PointerEnter),
            WindowFocusOutcome::Changed
        );
        assert_eq!(fixture.server.state.window_stacking, before_press);
        assert_eq!(
            fixture
                .server
                .state
                .activate_desktop_window(first_id, WindowFocusReason::PointerPress),
            WindowActivationOutcome::Changed
        );

        assert_eq!(
            fixture.server.state.window_stacking.last().copied(),
            Some(first_id),
            "click activation must raise the captured window once, cycle {cycle}"
        );
        let restacks = fixture
            .server
            .take_xwayland_backend_commands(0)
            .into_iter()
            .filter(|command| matches!(command, XwmCommand::RestackExact { .. }))
            .count();
        assert_eq!(restacks, 1, "cycle {cycle}");
    }
}

#[test]
fn m7_a_hundred_hover_no_raise_cycles_preserve_focus_serial_policy() {
    let mut fixture = stationary_pointer_xwayland_fixture();
    let (first_id, second_id) = admit_focus_pair(&mut fixture);
    let _ = fixture.server.take_xwayland_backend_commands(0);
    let initial_stacking = fixture.server.state.window_stacking.clone();

    assert_eq!(
        fixture
            .server
            .state
            .focus_desktop_window(first_id, WindowFocusReason::PointerEnter),
        WindowFocusOutcome::Changed
    );
    for cycle in 0..100 {
        let first_focus_generation = fixture.server.state.focus_generation;
        assert_eq!(
            fixture
                .server
                .state
                .focus_desktop_window(first_id, WindowFocusReason::PointerEnter),
            WindowFocusOutcome::NoChange
        );
        assert_eq!(fixture.server.state.focused_window_id, Some(first_id));
        assert_eq!(
            fixture.server.state.focus_generation,
            first_focus_generation
        );
        assert_eq!(fixture.server.state.window_stacking, initial_stacking);

        assert_eq!(
            fixture
                .server
                .state
                .focus_desktop_window(second_id, WindowFocusReason::PointerEnter),
            WindowFocusOutcome::Changed
        );
        let second_focus_generation = fixture.server.state.focus_generation;
        assert_eq!(
            second_focus_generation,
            first_focus_generation + 1,
            "cycle {cycle}"
        );
        assert_eq!(fixture.server.state.focused_window_id, Some(second_id));
        assert_eq!(fixture.server.state.window_stacking, initial_stacking);

        assert_eq!(
            fixture
                .server
                .state
                .focus_desktop_window(second_id, WindowFocusReason::PointerEnter),
            WindowFocusOutcome::NoChange
        );
        assert_eq!(
            fixture.server.state.focus_generation,
            second_focus_generation
        );
        assert_eq!(fixture.server.state.window_stacking, initial_stacking);

        assert_eq!(
            fixture
                .server
                .state
                .focus_desktop_window(first_id, WindowFocusReason::PointerEnter),
            WindowFocusOutcome::Changed
        );
        assert_eq!(
            fixture.server.state.focus_generation,
            second_focus_generation + 1
        );
        assert_eq!(fixture.server.state.window_stacking, initial_stacking);
        let _ = fixture.server.take_xwayland_backend_commands(0);
    }
}

#[test]
fn m7_a_hundred_mixed_hover_and_click_cycles_keep_policy_outcomes_distinct() {
    let mut fixture = stationary_pointer_xwayland_fixture();
    let (first_id, second_id) = admit_focus_pair(&mut fixture);
    let _ = fixture.server.take_xwayland_backend_commands(0);

    for cycle in 0..100 {
        if cycle % 2 == 0 {
            let _ = fixture.server.state.raise_window_id(second_id);
            assert_eq!(
                fixture.server.state.window_stacking.last().copied(),
                Some(second_id)
            );
            let _ = fixture.server.take_xwayland_backend_commands(0);
            assert_eq!(
                fixture
                    .server
                    .state
                    .focus_desktop_window(first_id, WindowFocusReason::PointerEnter),
                WindowFocusOutcome::Changed
            );
            let before_click = fixture.server.state.window_stacking.clone();
            assert_eq!(
                fixture
                    .server
                    .state
                    .activate_desktop_window(first_id, WindowFocusReason::PointerPress),
                WindowActivationOutcome::Changed
            );
            assert_eq!(
                fixture.server.state.window_stacking.last().copied(),
                Some(first_id)
            );
            assert_ne!(fixture.server.state.window_stacking, before_click);
            let _ = fixture.server.take_xwayland_backend_commands(0);
        } else {
            let before_hover = fixture.server.state.window_stacking.clone();
            assert_eq!(
                fixture
                    .server
                    .state
                    .focus_desktop_window(second_id, WindowFocusReason::PointerEnter),
                WindowFocusOutcome::Changed
            );
            assert_eq!(
                fixture
                    .server
                    .state
                    .focus_desktop_window(second_id, WindowFocusReason::PointerEnter),
                WindowFocusOutcome::NoChange
            );
            assert_eq!(fixture.server.state.window_stacking, before_hover);
            let _ = fixture.server.take_xwayland_backend_commands(0);
        }
    }
}

#[test]
fn click_activation_raises_a_window_inside_the_visible_special_workspace() {
    let mut fixture = stationary_pointer_xwayland_fixture();
    let (first_id, second_id) = admit_focus_pair(&mut fixture);
    let special = crate::wm::SpecialWorkspaceId::DEFAULT;
    for window_id in [first_id, second_id] {
        fixture.server.state.focused_window_id = Some(window_id);
        assert!(
            fixture
                .server
                .state
                .move_focused_window_to_or_from_special_workspace(special)
        );
    }
    fixture.server.state.toggle_special_workspace(special);
    let _ = fixture.server.state.raise_window_id(second_id);
    assert_eq!(
        fixture.server.state.window_stacking.last().copied(),
        Some(second_id)
    );

    assert_eq!(
        fixture
            .server
            .state
            .activate_desktop_window(first_id, WindowFocusReason::PointerPress),
        WindowActivationOutcome::Changed
    );
    assert_eq!(
        fixture.server.state.window_stacking.last().copied(),
        Some(first_id),
        "clicking a special window must raise it like a regular one"
    );
    assert_eq!(fixture.server.state.focused_window_id, Some(first_id));
}

#[test]
fn activating_a_window_of_a_hidden_special_workspace_shows_that_special() {
    let mut fixture = stationary_pointer_xwayland_fixture();
    let (first_id, _) = admit_focus_pair(&mut fixture);
    let special = crate::wm::SpecialWorkspaceId::new(2).expect("special id");
    fixture.server.state.focused_window_id = Some(first_id);
    assert!(
        fixture
            .server
            .state
            .move_focused_window_to_or_from_special_workspace(special)
    );
    assert_eq!(
        fixture
            .server
            .state
            .workspace_manager
            .visible_special_workspace(),
        None
    );

    assert_eq!(
        fixture
            .server
            .state
            .activate_desktop_window(first_id, WindowFocusReason::ShellActivation),
        WindowActivationOutcome::Changed
    );
    assert_eq!(
        fixture
            .server
            .state
            .workspace_manager
            .visible_special_workspace(),
        Some(special)
    );
    assert!(
        fixture
            .server
            .state
            .window_is_visible_in_active_scene(first_id)
    );
    assert_eq!(fixture.server.state.focused_window_id, Some(first_id));
}

#[test]
fn pointer_hit_does_not_move_focus_off_a_window_in_a_mode_transition() {
    // A pointer resting over a window that animates into fullscreen can hit
    // the window behind for a frame, because the client's input region still
    // has the old size. Moving focus there sends the animating client a
    // deactivating configure mid-transition; Brave answers it with a frame
    // of its old-size page over gray.
    let mut fixture = stationary_pointer_xwayland_fixture();
    let (first_id, second_id) = admit_focus_pair(&mut fixture);
    let first_handle = fake_snapshot().handle;
    let first_surface_id = fixture.parent_surface_id;
    let second_surface_id = fixture.popup_surface_id;
    let state = &mut fixture.server.state;
    let behind_hit = crate::compositor::PointerSceneHit::Decoration {
        window_id: second_id,
        root_surface_id: second_surface_id,
        hit: crate::compositor::decoration::types::DecorationHit::Titlebar,
    };

    // Control: outside a transition the same hit moves focus.
    assert_eq!(
        state.focus_desktop_window(first_id, WindowFocusReason::PointerEnter),
        WindowFocusOutcome::Changed
    );
    assert_eq!(
        state.focus_desktop_window_at_pointer_scene_hit(&behind_hit),
        WindowFocusOutcome::Changed
    );
    assert_eq!(
        state.focus_desktop_window(first_id, WindowFocusReason::PointerEnter),
        WindowFocusOutcome::Changed
    );

    state.presentation_animator.set_enabled(true);
    let presented_rect = state
        .current_presentation_rect_for_root(first_surface_id)
        .expect("normal presentation rect");
    state.publish_presented_window_geometry(
        1,
        crate::compositor::PresentedWindowGeometry::new(first_surface_id, presented_rect),
    );
    let mut fullscreen = crate::xwayland::xwm::X11PublishedState::default();
    fullscreen.fullscreen = true;
    assert!(state.apply_x11_published_state(first_handle, fullscreen));
    assert!(state.mode_transition_raise_active(first_surface_id));

    assert_eq!(
        state.focus_desktop_window_at_pointer_scene_hit(&behind_hit),
        WindowFocusOutcome::Unavailable
    );
    assert_eq!(state.focused_window_id, Some(first_id));

    // A resting pointer on the animating window is held there too.
    state.pointer_surface = state.surface_resource_by_id(first_surface_id);
    assert!(state.pointer_surface.is_some());
    assert!(state.pointer_held_by_mode_transition(&behind_hit));
    assert!(
        state.pointer_held_by_mode_transition(&crate::compositor::PointerSceneHit::None)
    );
    let own_hit = crate::compositor::PointerSceneHit::Decoration {
        window_id: first_id,
        root_surface_id: first_surface_id,
        hit: crate::compositor::decoration::types::DecorationHit::Titlebar,
    };
    assert!(!state.pointer_held_by_mode_transition(&own_hit));
}

#[test]
fn visible_special_workspace_blocks_pointer_hits_on_the_regular_workspace_behind() {
    let mut fixture = stationary_pointer_xwayland_fixture();
    let (_, second_id) = admit_focus_pair(&mut fixture);
    let regular_root = fixture.parent_surface_id;
    let special_root = fixture.popup_surface_id;
    let special = crate::wm::SpecialWorkspaceId::DEFAULT;
    fixture.server.state.focused_window_id = Some(second_id);
    assert!(
        fixture
            .server
            .state
            .move_focused_window_to_or_from_special_workspace(special)
    );
    let allowed = |state: &crate::compositor::CompositorState, root: u32| {
        let plan = state.fullscreen_composition_plan();
        state.fullscreen_plan_allows_interaction_root(&plan, root)
    };
    assert!(allowed(&fixture.server.state, regular_root));

    fixture.server.state.toggle_special_workspace(special);
    assert!(
        !allowed(&fixture.server.state, regular_root),
        "the regular window behind a shown special workspace takes input"
    );
    assert!(allowed(&fixture.server.state, special_root));

    fixture.server.state.toggle_special_workspace(special);
    assert!(allowed(&fixture.server.state, regular_root));
}
