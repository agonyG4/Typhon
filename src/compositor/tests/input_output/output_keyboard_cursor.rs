use super::*;
use xkbcommon::xkb;

static KEYBOARD_LAYOUT_ENV_LOCK: Mutex<()> = Mutex::new(());

#[test]
fn runtime_layout_publication_sends_only_changed_modifiers() {
    let _guard = KEYBOARD_LAYOUT_ENV_LOCK.lock().unwrap();
    let previous_layout = std::env::var_os("OBLIVION_ONE_XKB_LAYOUT");
    let previous_variant = std::env::var_os("OBLIVION_ONE_XKB_VARIANT");
    let previous_options = std::env::var_os("OBLIVION_ONE_XKB_OPTIONS");
    // SAFETY: this test serializes its process-wide environment changes.
    unsafe {
        std::env::set_var("OBLIVION_ONE_XKB_LAYOUT", "br,us");
        std::env::set_var("OBLIVION_ONE_XKB_VARIANT", "abnt2,");
        std::env::set_var("OBLIVION_ONE_XKB_OPTIONS", "");
    }

    let socket_name = unique_socket_name();
    let server = OwnCompositorServer::bind(&socket_name).unwrap();
    let socket_path = runtime_socket_path(&socket_name);
    let (commands, server_thread) = spawn_controllable_test_server(server);
    let stream = UnixStream::connect(&socket_path).unwrap();
    let connection = Connection::from_socket(stream).unwrap();
    let (globals, mut queue) = registry_queue_init::<RegistryTestState>(&connection).unwrap();
    let qh = queue.handle();
    let compositor: client_wl_compositor::WlCompositor = globals.bind(&qh, 1..=6, ()).unwrap();
    let wm_base: client_xdg_wm_base::XdgWmBase = globals.bind(&qh, 1..=6, ()).unwrap();
    let shm: client_wl_shm::WlShm = globals.bind(&qh, 1..=1, ()).unwrap();
    let seat: client_wl_seat::WlSeat = globals.bind(&qh, 1..=7, ()).unwrap();
    let _keyboard = seat.get_keyboard(&qh, ());
    let surface = compositor.create_surface(&qh, ());
    let xdg_surface = wm_base.get_xdg_surface(&surface, &qh, ());
    let _toplevel = xdg_surface.get_toplevel(&qh, ());
    surface.commit();
    connection.flush().unwrap();
    let mut state = RegistryTestState::default();
    queue.roundtrip(&mut state).unwrap();
    commit_test_buffered_surface(&surface, &shm, &qh, 32, 32).unwrap();
    connection.flush().unwrap();
    wait_for_server_commands(&commands);
    queue.roundtrip(&mut state).unwrap();
    wait_for_server_commands(&commands);
    queue.roundtrip(&mut state).unwrap();

    let initial_modifiers = state
        .keyboard_event_log
        .iter()
        .filter(|event| **event == "keyboard_modifiers")
        .count();

    let (reply, result) = mpsc::channel();
    commands
        .send(ServerCommand::SetKeyboardLayout { index: 1, reply })
        .unwrap();
    wait_for_server_commands(&commands);
    assert!(result.recv().unwrap());
    queue.roundtrip(&mut state).unwrap();

    let modifier_count = state
        .keyboard_event_log
        .iter()
        .filter(|event| **event == "keyboard_modifiers")
        .count();
    assert_eq!(modifier_count, initial_modifiers + 1);
    assert_eq!(state.keyboard_groups, vec![0, 1]);
    assert_eq!(state.keyboard_keys, Vec::<u32>::new());
    assert_eq!(
        state
            .keyboard_event_log
            .iter()
            .filter(|event| **event == "keyboard_keymap")
            .count(),
        1
    );

    let (reply, result) = mpsc::channel();
    commands
        .send(ServerCommand::SetKeyboardLayout { index: 1, reply })
        .unwrap();
    wait_for_server_commands(&commands);
    assert!(result.recv().unwrap());
    queue.roundtrip(&mut state).unwrap();
    assert_eq!(
        state
            .keyboard_event_log
            .iter()
            .filter(|event| **event == "keyboard_modifiers")
            .count(),
        modifier_count
    );
    assert_eq!(initial_modifiers, 1);

    commands.send(ServerCommand::Stop).unwrap();
    server_thread.join().unwrap();

    // SAFETY: restore the values while the same environment lock is held.
    unsafe {
        match previous_layout {
            Some(value) => std::env::set_var("OBLIVION_ONE_XKB_LAYOUT", value),
            None => std::env::remove_var("OBLIVION_ONE_XKB_LAYOUT"),
        }
        match previous_variant {
            Some(value) => std::env::set_var("OBLIVION_ONE_XKB_VARIANT", value),
            None => std::env::remove_var("OBLIVION_ONE_XKB_VARIANT"),
        }
        match previous_options {
            Some(value) => std::env::set_var("OBLIVION_ONE_XKB_OPTIONS", value),
            None => std::env::remove_var("OBLIVION_ONE_XKB_OPTIONS"),
        }
    }
}

#[test]
fn runtime_layout_navigation_publishes_wrapped_groups_without_key_events() {
    let _guard = KEYBOARD_LAYOUT_ENV_LOCK.lock().unwrap();
    let previous_layout = std::env::var_os("OBLIVION_ONE_XKB_LAYOUT");
    let previous_variant = std::env::var_os("OBLIVION_ONE_XKB_VARIANT");
    let previous_options = std::env::var_os("OBLIVION_ONE_XKB_OPTIONS");
    // SAFETY: this test serializes its process-wide environment changes.
    unsafe {
        std::env::set_var("OBLIVION_ONE_XKB_LAYOUT", "br,us");
        std::env::set_var("OBLIVION_ONE_XKB_VARIANT", "abnt2,");
        std::env::set_var("OBLIVION_ONE_XKB_OPTIONS", "");
    }

    let socket_name = unique_socket_name();
    let server = OwnCompositorServer::bind(&socket_name).unwrap();
    let socket_path = runtime_socket_path(&socket_name);
    let (commands, server_thread) = spawn_controllable_test_server(server);
    let stream = UnixStream::connect(&socket_path).unwrap();
    let connection = Connection::from_socket(stream).unwrap();
    let (globals, mut queue) = registry_queue_init::<RegistryTestState>(&connection).unwrap();
    let qh = queue.handle();
    let compositor: client_wl_compositor::WlCompositor = globals.bind(&qh, 1..=6, ()).unwrap();
    let wm_base: client_xdg_wm_base::XdgWmBase = globals.bind(&qh, 1..=6, ()).unwrap();
    let shm: client_wl_shm::WlShm = globals.bind(&qh, 1..=1, ()).unwrap();
    let seat: client_wl_seat::WlSeat = globals.bind(&qh, 1..=7, ()).unwrap();
    let _keyboard = seat.get_keyboard(&qh, ());
    let surface = compositor.create_surface(&qh, ());
    let xdg_surface = wm_base.get_xdg_surface(&surface, &qh, ());
    let _toplevel = xdg_surface.get_toplevel(&qh, ());
    surface.commit();
    connection.flush().unwrap();
    let mut state = RegistryTestState::default();
    queue.roundtrip(&mut state).unwrap();
    commit_test_buffered_surface(&surface, &shm, &qh, 32, 32).unwrap();
    connection.flush().unwrap();
    wait_for_server_commands(&commands);
    queue.roundtrip(&mut state).unwrap();
    wait_for_server_commands(&commands);
    queue.roundtrip(&mut state).unwrap();

    enum Direction {
        Next,
        Previous,
    }
    let mut navigate = |direction: Direction| {
        let (reply, result) = mpsc::channel();
        let command = match direction {
            Direction::Next => ServerCommand::NextKeyboardLayout { reply },
            Direction::Previous => ServerCommand::PreviousKeyboardLayout { reply },
        };
        commands.send(command).unwrap();
        wait_for_server_commands(&commands);
        assert!(result.recv().unwrap());
        queue.roundtrip(&mut state).unwrap();
    };
    navigate(Direction::Next);
    navigate(Direction::Next);
    navigate(Direction::Previous);

    assert_eq!(state.keyboard_groups, vec![0, 1, 0, 1]);
    assert_eq!(state.keyboard_keys, Vec::<u32>::new());
    assert_eq!(
        state
            .keyboard_event_log
            .iter()
            .filter(|event| **event == "keyboard_modifiers")
            .count(),
        4
    );
    assert_eq!(
        state
            .keyboard_event_log
            .iter()
            .filter(|event| **event == "keyboard_keymap")
            .count(),
        1
    );

    commands.send(ServerCommand::Stop).unwrap();
    server_thread.join().unwrap();

    // SAFETY: restore the values while the same environment lock is held.
    unsafe {
        match previous_layout {
            Some(value) => std::env::set_var("OBLIVION_ONE_XKB_LAYOUT", value),
            None => std::env::remove_var("OBLIVION_ONE_XKB_LAYOUT"),
        }
        match previous_variant {
            Some(value) => std::env::set_var("OBLIVION_ONE_XKB_VARIANT", value),
            None => std::env::remove_var("OBLIVION_ONE_XKB_VARIANT"),
        }
        match previous_options {
            Some(value) => std::env::set_var("OBLIVION_ONE_XKB_OPTIONS", value),
            None => std::env::remove_var("OBLIVION_ONE_XKB_OPTIONS"),
        }
    }
}

#[test]
fn runtime_layout_without_focus_is_published_on_next_keyboard_enter() {
    let _guard = KEYBOARD_LAYOUT_ENV_LOCK.lock().unwrap();
    let previous_layout = std::env::var_os("OBLIVION_ONE_XKB_LAYOUT");
    let previous_variant = std::env::var_os("OBLIVION_ONE_XKB_VARIANT");
    let previous_options = std::env::var_os("OBLIVION_ONE_XKB_OPTIONS");
    // SAFETY: this test serializes its process-wide environment changes.
    unsafe {
        std::env::set_var("OBLIVION_ONE_XKB_LAYOUT", "br,us");
        std::env::set_var("OBLIVION_ONE_XKB_VARIANT", "abnt2,");
        std::env::set_var("OBLIVION_ONE_XKB_OPTIONS", "");
    }

    let socket_name = unique_socket_name();
    let server = OwnCompositorServer::bind(&socket_name).unwrap();
    let socket_path = runtime_socket_path(&socket_name);
    let (commands, server_thread) = spawn_controllable_test_server(server);
    let (reply, result) = mpsc::channel();
    commands
        .send(ServerCommand::SetKeyboardLayout { index: 1, reply })
        .unwrap();
    wait_for_server_commands(&commands);
    assert!(result.recv().unwrap());

    let state = create_focused_toplevel_without_keypress(&socket_path, &commands).unwrap();
    let _server = stop_controllable_test_server(commands, server_thread);
    assert_eq!(state.keyboard_groups, vec![1]);
    assert_eq!(
        state
            .keyboard_event_log
            .iter()
            .filter(|event| **event == "keyboard_modifiers")
            .count(),
        1
    );
    assert_eq!(
        state
            .keyboard_event_log
            .iter()
            .filter(|event| **event == "keyboard_keymap")
            .count(),
        1
    );
    assert!(state.keyboard_keys.is_empty());

    // SAFETY: restore the values while the same environment lock is held.
    unsafe {
        match previous_layout {
            Some(value) => std::env::set_var("OBLIVION_ONE_XKB_LAYOUT", value),
            None => std::env::remove_var("OBLIVION_ONE_XKB_LAYOUT"),
        }
        match previous_variant {
            Some(value) => std::env::set_var("OBLIVION_ONE_XKB_VARIANT", value),
            None => std::env::remove_var("OBLIVION_ONE_XKB_VARIANT"),
        }
        match previous_options {
            Some(value) => std::env::set_var("OBLIVION_ONE_XKB_OPTIONS", value),
            None => std::env::remove_var("OBLIVION_ONE_XKB_OPTIONS"),
        }
    }
}

#[test]
fn idle_inhibit_capability_registers_protocol_and_tracks_inhibitor() {
    let socket_name = unique_socket_name();
    let capabilities = InputProtocolCapabilities {
        idle_inhibit: true,
        ..InputProtocolCapabilities::desktop_baseline()
    };
    let server =
        OwnCompositorServer::bind_with_input_capabilities(&socket_name, capabilities).unwrap();
    let socket_path = runtime_socket_path(&socket_name);
    let (commands, server_thread) = spawn_controllable_test_server(server);

    let inhibited =
        create_idle_inhibitor_for_surface_and_capture_state(&socket_path, &commands).unwrap();
    commands.send(ServerCommand::Stop).unwrap();
    server_thread.join().unwrap();

    assert!(inhibited);
}

#[test]
fn idle_inhibitor_tracks_unmap_remap_and_destroy_lifecycle() {
    let socket_name = unique_socket_name();
    let capabilities = InputProtocolCapabilities {
        idle_inhibit: true,
        ..InputProtocolCapabilities::desktop_baseline()
    };
    let server =
        OwnCompositorServer::bind_with_input_capabilities(&socket_name, capabilities).unwrap();
    let socket_path = runtime_socket_path(&socket_name);
    let (commands, server_thread) = spawn_controllable_test_server(server);

    let lifecycle = exercise_idle_inhibitor_surface_lifecycle(&socket_path, &commands).unwrap();
    let _server = stop_controllable_test_server(commands, server_thread);

    assert_eq!(lifecycle, (true, false, true, false));
}

#[test]
fn keyboard_shortcuts_inhibit_focused_mapped_surface_emits_active_once() {
    let socket_name = unique_socket_name();
    let capabilities = InputProtocolCapabilities {
        keyboard_shortcuts_inhibit: true,
        ..InputProtocolCapabilities::desktop_baseline()
    };
    let server =
        OwnCompositorServer::bind_with_input_capabilities(&socket_name, capabilities).unwrap();
    let socket_path = runtime_socket_path(&socket_name);
    let (commands, server_thread) = spawn_controllable_test_server(server);

    let stream = UnixStream::connect(&socket_path).unwrap();
    let connection = Connection::from_socket(stream).unwrap();
    let (globals, mut queue) = registry_queue_init::<RegistryTestState>(&connection).unwrap();
    let qh = queue.handle();
    let compositor: client_wl_compositor::WlCompositor = globals.bind(&qh, 1..=6, ()).unwrap();
    let wm_base: client_xdg_wm_base::XdgWmBase = globals.bind(&qh, 1..=6, ()).unwrap();
    let seat: client_wl_seat::WlSeat = globals.bind(&qh, 1..=7, ()).unwrap();
    let _keyboard = seat.get_keyboard(&qh, ());
    let shm: client_wl_shm::WlShm = globals.bind(&qh, 1..=1, ()).unwrap();
    let manager: client_zwp_keyboard_shortcuts_inhibit_manager_v1::ZwpKeyboardShortcutsInhibitManagerV1 =
        globals.bind(&qh, 1..=1, ()).unwrap();
    let surface = compositor.create_surface(&qh, ());
    let xdg_surface = wm_base.get_xdg_surface(&surface, &qh, ());
    let _toplevel = xdg_surface.get_toplevel(&qh, ());
    surface.commit();
    connection.flush().unwrap();

    let mut state = RegistryTestState::default();
    queue.roundtrip(&mut state).unwrap();
    commit_test_buffered_surface(&surface, &shm, &qh, 32, 32).unwrap();
    connection.flush().unwrap();
    wait_for_server_commands(&commands);
    queue.roundtrip(&mut state).unwrap();

    let _inhibitor = manager.inhibit_shortcuts(&surface, &seat, &qh, ());
    connection.flush().unwrap();
    queue.roundtrip(&mut state).unwrap();

    assert_eq!(state.shortcut_inhibitor_active_count, 1);
    assert_eq!(state.shortcut_inhibitor_inactive_count, 0);
    let surface_id = capture_focused_surface_id(&commands).expect("keyboard focus surface");
    commands
        .send(ServerCommand::SetShortcutInhibitorPolicy {
            surface_id,
            enabled: false,
        })
        .unwrap();
    wait_for_server_commands(&commands);
    queue.roundtrip(&mut state).unwrap();
    assert_eq!(state.shortcut_inhibitor_inactive_count, 1);
    commands
        .send(ServerCommand::SetShortcutInhibitorPolicy {
            surface_id,
            enabled: true,
        })
        .unwrap();
    wait_for_server_commands(&commands);
    queue.roundtrip(&mut state).unwrap();
    assert_eq!(state.shortcut_inhibitor_active_count, 2);
    commands.send(ServerCommand::Stop).unwrap();
    server_thread.join().unwrap();
}

#[test]
fn keyboard_shortcuts_inhibit_unmapped_surface_waits_for_focus_and_mapping() {
    let socket_name = unique_socket_name();
    let capabilities = InputProtocolCapabilities {
        keyboard_shortcuts_inhibit: true,
        ..InputProtocolCapabilities::desktop_baseline()
    };
    let server =
        OwnCompositorServer::bind_with_input_capabilities(&socket_name, capabilities).unwrap();
    let socket_path = runtime_socket_path(&socket_name);
    let (commands, server_thread) = spawn_controllable_test_server(server);

    let stream = UnixStream::connect(&socket_path).unwrap();
    let connection = Connection::from_socket(stream).unwrap();
    let (globals, mut queue) = registry_queue_init::<RegistryTestState>(&connection).unwrap();
    let qh = queue.handle();
    let compositor: client_wl_compositor::WlCompositor = globals.bind(&qh, 1..=6, ()).unwrap();
    let wm_base: client_xdg_wm_base::XdgWmBase = globals.bind(&qh, 1..=6, ()).unwrap();
    let seat: client_wl_seat::WlSeat = globals.bind(&qh, 1..=7, ()).unwrap();
    let _keyboard = seat.get_keyboard(&qh, ());
    let shm: client_wl_shm::WlShm = globals.bind(&qh, 1..=1, ()).unwrap();
    let manager: client_zwp_keyboard_shortcuts_inhibit_manager_v1::ZwpKeyboardShortcutsInhibitManagerV1 =
        globals.bind(&qh, 1..=1, ()).unwrap();
    let surface = compositor.create_surface(&qh, ());
    let xdg_surface = wm_base.get_xdg_surface(&surface, &qh, ());
    let _toplevel = xdg_surface.get_toplevel(&qh, ());
    surface.commit();
    connection.flush().unwrap();

    let mut state = RegistryTestState::default();
    queue.roundtrip(&mut state).unwrap();
    let _inhibitor = manager.inhibit_shortcuts(&surface, &seat, &qh, ());
    connection.flush().unwrap();
    queue.roundtrip(&mut state).unwrap();
    assert_eq!(state.shortcut_inhibitor_active_count, 0);
    assert_eq!(state.shortcut_inhibitor_inactive_count, 0);

    commit_test_buffered_surface(&surface, &shm, &qh, 32, 32).unwrap();
    connection.flush().unwrap();
    wait_for_server_commands(&commands);
    queue.roundtrip(&mut state).unwrap();

    assert_eq!(state.shortcut_inhibitor_active_count, 1);
    assert_eq!(state.shortcut_inhibitor_inactive_count, 0);
    commands.send(ServerCommand::Stop).unwrap();
    server_thread.join().unwrap();
}

#[test]
fn wayland_client_surface_commit_sends_output_enter() {
    let socket_name = unique_socket_name();
    let server = OwnCompositorServer::bind(&socket_name).unwrap();
    let socket_path = runtime_socket_path(&socket_name);
    let (running, server_thread) = spawn_test_server(server);

    let state = create_client_surface_and_wait_for_enter(&socket_path);
    stop_test_server(running, server_thread);

    let state = state.unwrap();
    assert!(state.surface_enter_count >= 1);
}

#[test]
fn output_membership_reconciles_leave_and_remap_enter() {
    let socket_name = unique_socket_name();
    let server = OwnCompositorServer::bind(&socket_name).unwrap();
    let socket_path = runtime_socket_path(&socket_name);
    let (running, server_thread) = spawn_test_server(server);
    let state = create_mapped_surface_then_unmap_and_remap(&socket_path);
    let _server = stop_test_server(running, server_thread);
    let state = state.unwrap();
    assert_eq!(state.surface_leave_count, 1);
    assert_eq!(state.surface_enter_count, 2);
}

#[test]
fn output_membership_reconciles_move_outside_without_duplicate_enter() {
    let socket_name = unique_socket_name();
    let server = OwnCompositorServer::bind(&socket_name).unwrap();
    let socket_path = runtime_socket_path(&socket_name);
    let (commands, server_thread) = spawn_controllable_test_server(server);
    let state = create_mapped_surface_then_move_outside_output(&socket_path, &commands);
    let _server = stop_controllable_test_server(commands, server_thread);
    let state = state.unwrap();
    assert_eq!(state.surface_enter_count, 1);
    assert_eq!(state.surface_leave_count, 1);
}

#[test]
fn output_membership_reconciles_retained_mapping_boundary_and_reentry() {
    let socket_name = unique_socket_name();
    let server = OwnCompositorServer::bind(&socket_name).unwrap();
    let socket_path = runtime_socket_path(&socket_name);
    let (commands, server_thread) = spawn_controllable_test_server(server);
    let state = create_surface_then_cross_output_with_retained_mapping(&socket_path, &commands);
    let _server = stop_controllable_test_server(commands, server_thread);
    let state = state.unwrap();

    assert_eq!(state.surface_enter_count, 2);
    assert_eq!(state.surface_leave_count, 1);
}

#[test]
fn output_membership_reconciles_retained_layer_parent_mapping_tree_boundary_and_reentry() {
    let socket_name = unique_socket_name();
    let server = OwnCompositorServer::bind(&socket_name).unwrap();
    let socket_path = runtime_socket_path(&socket_name);
    let (commands, server_thread) = spawn_controllable_test_server(server);
    let state =
        create_layer_parent_then_cross_output_with_retained_mapping(&socket_path, &commands);
    let _server = stop_controllable_test_server(commands, server_thread);
    let state = state.unwrap();
    let parent_surface_id = state.parent_surface_id.unwrap();
    let child_surface_id = state.child_surface_id.unwrap();

    assert_eq!(state.surface_enter_count, 4);
    assert_eq!(state.surface_leave_count, 2);
    assert_eq!(
        state
            .surface_enter_surface_ids
            .iter()
            .filter(|surface_id| **surface_id == parent_surface_id)
            .count(),
        2
    );
    assert_eq!(
        state
            .surface_enter_surface_ids
            .iter()
            .filter(|surface_id| **surface_id == child_surface_id)
            .count(),
        2
    );
    assert_eq!(
        state
            .surface_leave_surface_ids
            .iter()
            .filter(|surface_id| **surface_id == parent_surface_id)
            .count(),
        1
    );
    assert_eq!(
        state
            .surface_leave_surface_ids
            .iter()
            .filter(|surface_id| **surface_id == child_surface_id)
            .count(),
        1
    );
}

#[test]
fn wayland_surface_offset_request_updates_rendered_surface_offset() {
    let socket_name = unique_socket_name();
    let server = OwnCompositorServer::bind(&socket_name).unwrap();
    let socket_path = runtime_socket_path(&socket_name);
    let (running, server_thread) = spawn_test_server(server);

    create_client_surface_with_buffer_offset(&socket_path).unwrap();
    let server = stop_test_server(running, server_thread);

    let surface = server
        .renderable_surfaces()
        .iter()
        .find(|surface| surface.width == 40 && surface.height == 30)
        .expect("surface should be rendered");
    assert_eq!((surface.x, surface.y), (5, 7));
}

#[test]
fn wayland_client_receives_output_and_seat_capabilities() {
    let socket_name = unique_socket_name();
    let server = OwnCompositorServer::bind(&socket_name).unwrap();
    let socket_path = runtime_socket_path(&socket_name);
    let (running, server_thread) = spawn_test_server(server);

    let state = bind_output_and_seat(&socket_path);
    stop_test_server(running, server_thread);

    let state = state.unwrap();
    assert!(state.output_done);
    assert!(state.seat_has_pointer);
    assert!(state.seat_has_keyboard);
}

#[test]
fn wayland_client_receives_pointer_only_seat_when_keyboard_init_failed() {
    let socket_name = unique_socket_name();
    let mut server = OwnCompositorServer::bind(&socket_name).unwrap();
    server.fail_keyboard_state_for_test();
    let socket_path = runtime_socket_path(&socket_name);
    let (running, server_thread) = spawn_test_server(server);

    let state = bind_output_and_seat(&socket_path);
    stop_test_server(running, server_thread);

    let state = state.unwrap();
    assert!(state.seat_has_pointer);
    assert!(!state.seat_has_keyboard);
}

#[test]
fn wl_output_v1_bind_receives_only_v1_events() {
    let socket_name = unique_socket_name();
    let server = OwnCompositorServer::bind(&socket_name).unwrap();
    let socket_path = runtime_socket_path(&socket_name);
    let (running, server_thread) = spawn_test_server(server);

    let state = bind_output_at_version(&socket_path, 1);
    stop_test_server(running, server_thread);

    let state = state.unwrap();
    assert_eq!(state.output_mode_count, 1);
    assert!(!state.output_done);
    assert_eq!(state.output_scale_count, 0);
    assert!(!state.output_name);
    assert!(!state.output_description);
}

#[test]
fn wl_seat_v1_bind_does_not_receive_name() {
    let socket_name = unique_socket_name();
    let server = OwnCompositorServer::bind(&socket_name).unwrap();
    let socket_path = runtime_socket_path(&socket_name);
    let (running, server_thread) = spawn_test_server(server);

    let state = bind_seat_at_version(&socket_path, 1);
    stop_test_server(running, server_thread);

    let state = state.unwrap();
    assert!(state.seat_has_pointer);
    assert!(state.seat_has_keyboard);
    assert!(!state.seat_name);
}

#[test]
fn wayland_client_receives_updated_output_mode_after_resize() {
    let socket_name = unique_socket_name();
    let server = OwnCompositorServer::bind(&socket_name).unwrap();
    let socket_path = runtime_socket_path(&socket_name);
    let (commands, server_thread) = spawn_controllable_test_server(server);

    let state = bind_output_then_set_output_size(&socket_path, &commands, 1600, 900);
    let _server = stop_controllable_test_server(commands, server_thread);

    let state = state.unwrap();
    assert!(state.output_done);
    assert!(state.output_mode_count >= 2);
    assert_eq!(state.output_width, 1600);
    assert_eq!(state.output_height, 900);
}

#[test]
fn wayland_client_receives_selected_output_refresh() {
    let socket_name = unique_socket_name();
    let server = OwnCompositorServer::bind(&socket_name).unwrap();
    let socket_path = runtime_socket_path(&socket_name);
    let (commands, server_thread) = spawn_controllable_test_server(server);

    let state = bind_output_then_set_output_refresh(&socket_path, &commands, 165);
    let _server = stop_controllable_test_server(commands, server_thread);

    let state = state.unwrap();
    assert!(state.output_mode_count >= 2);
    assert_eq!(state.output_refresh_millihertz, 165_000);
}

#[test]
fn output_resize_preserves_selected_refresh() {
    let socket_name = unique_socket_name();
    let server = OwnCompositorServer::bind(&socket_name).unwrap();
    let socket_path = runtime_socket_path(&socket_name);
    let (commands, server_thread) = spawn_controllable_test_server(server);

    let state =
        bind_output_then_set_output_refresh_and_size(&socket_path, &commands, 165, 1600, 900);
    let _server = stop_controllable_test_server(commands, server_thread);

    let state = state.unwrap();
    assert!(state.output_mode_count >= 3);
    assert_eq!(state.output_width, 1600);
    assert_eq!(state.output_height, 900);
    assert_eq!(state.output_refresh_millihertz, 165_000);
}

#[test]
fn wayland_client_receives_fractional_scale_updates_after_output_scale_change() {
    let socket_name = unique_socket_name();
    let server = OwnCompositorServer::bind(&socket_name).unwrap();
    let socket_path = runtime_socket_path(&socket_name);
    let (commands, server_thread) = spawn_controllable_test_server(server);

    let state = create_fractional_scale_surface_then_set_output_scale(&socket_path, &commands, 1.5);
    let _server = stop_controllable_test_server(commands, server_thread);

    let state = state.unwrap();
    assert_eq!(state.fractional_preferred_scales, vec![120, 180]);
}

#[test]
fn preferred_buffer_events_are_version_gated_and_deduplicated() {
    let socket_name = unique_socket_name();
    let server = OwnCompositorServer::bind(&socket_name).unwrap();
    let socket_path = runtime_socket_path(&socket_name);
    let (commands, server_thread) = spawn_controllable_test_server(server);

    let state = create_mapped_surface_then_set_output_preferences(
        &socket_path,
        &commands,
        5,
        1.5,
        Some(1),
        false,
    )
    .unwrap();
    let _server = stop_controllable_test_server(commands, server_thread);

    assert!(state.preferred_buffer_scales.is_empty());
    assert!(state.preferred_buffer_transforms.is_empty());
}

#[test]
fn preferred_buffer_events_emit_changed_values_and_default_returns_once() {
    let socket_name = unique_socket_name();
    let server = OwnCompositorServer::bind(&socket_name).unwrap();
    let socket_path = runtime_socket_path(&socket_name);
    let (commands, server_thread) = spawn_controllable_test_server(server);

    let state = create_mapped_surface_then_set_output_preferences(
        &socket_path,
        &commands,
        6,
        1.5,
        Some(1),
        true,
    )
    .unwrap();
    let _server = stop_controllable_test_server(commands, server_thread);

    assert_eq!(state.preferred_buffer_scales, vec![2, 1]);
    assert_eq!(
        state.preferred_buffer_transforms,
        vec![
            client_wl_output::Transform::_90,
            client_wl_output::Transform::Normal
        ]
    );
}

#[test]
fn duplicate_fractional_scale_surface_does_not_disconnect_client() {
    let socket_name = unique_socket_name();
    let server = OwnCompositorServer::bind(&socket_name).unwrap();
    let socket_path = runtime_socket_path(&socket_name);
    let (running, server_thread) = spawn_test_server(server);

    let state = create_duplicate_fractional_scale_surface(&socket_path);
    stop_test_server(running, server_thread);

    let state = state.unwrap();
    assert_eq!(state.fractional_preferred_scales, vec![120, 120]);
}

#[test]
fn wayland_client_receives_keyboard_keymap_when_requested() {
    let socket_name = unique_socket_name();
    let server = OwnCompositorServer::bind(&socket_name).unwrap();
    let socket_path = runtime_socket_path(&socket_name);
    let (running, server_thread) = spawn_test_server(server);

    let state = request_keyboard_from_seat(&socket_path);
    stop_test_server(running, server_thread);

    let state = state.unwrap();
    assert!(state.keyboard_keymap);
    assert!(state.keyboard_repeat_info);
    assert_eq!(state.keyboard_repeat_rates, vec![25]);
    assert_eq!(state.keyboard_repeat_delays, vec![600]);
}

#[test]
fn wl_keyboard_v1_bind_does_not_receive_repeat_info() {
    let socket_name = unique_socket_name();
    let server = OwnCompositorServer::bind(&socket_name).unwrap();
    let socket_path = runtime_socket_path(&socket_name);
    let (running, server_thread) = spawn_test_server(server);

    let state = request_keyboard_from_seat_at_version(&socket_path, 1);
    stop_test_server(running, server_thread);

    let state = state.unwrap();
    assert!(state.keyboard_keymap);
    assert!(!state.keyboard_repeat_info);
}

#[test]
fn wayland_client_receives_keyboard_key_from_native_input_bridge() {
    let socket_name = unique_socket_name();
    let server = OwnCompositorServer::bind(&socket_name).unwrap();
    let socket_path = runtime_socket_path(&socket_name);
    let (commands, server_thread) = spawn_controllable_test_server(server);

    let state = create_focused_toplevel_and_receive_key(&socket_path, &commands);
    let _server = stop_controllable_test_server(commands, server_thread);

    let state = state.unwrap();
    assert!(state.keyboard_keymap);
    assert!(state.keyboard_key);
}

#[test]
fn mapped_toplevel_receives_keyboard_focus_before_first_key() {
    let socket_name = unique_socket_name();
    let server = OwnCompositorServer::bind(&socket_name).unwrap();
    let socket_path = runtime_socket_path(&socket_name);
    let (commands, server_thread) = spawn_controllable_test_server(server);

    let state = create_focused_toplevel_without_keypress(&socket_path, &commands);
    let _server = stop_controllable_test_server(commands, server_thread);

    let state = state.unwrap();
    assert_eq!(state.keyboard_enter_count, 1);
    assert!(!state.keyboard_key);
    assert_eq!(state.keyboard_mods_latched, vec![0]);
    assert_eq!(state.keyboard_mods_locked, vec![0]);
    assert_eq!(state.keyboard_groups, vec![0]);
    assert_eq!(
        state
            .keyboard_event_log
            .iter()
            .filter(|event| **event == "keyboard_modifiers")
            .count(),
        1
    );
}

#[test]
fn tab_after_initial_focus_is_only_a_key_event() {
    let socket_name = unique_socket_name();
    let server = OwnCompositorServer::bind(&socket_name).unwrap();
    let socket_path = runtime_socket_path(&socket_name);
    let (commands, server_thread) = spawn_controllable_test_server(server);

    let state = create_focused_toplevel_then_press_tab(&socket_path, &commands);
    let _server = stop_controllable_test_server(commands, server_thread);

    let state = state.unwrap();
    assert_eq!(state.keyboard_enter_count, 1);
    assert_eq!(state.keyboard_keys, vec![15]);
}

#[test]
fn wayland_client_receives_control_modifier_before_modified_key() {
    let socket_name = unique_socket_name();
    let server = OwnCompositorServer::bind(&socket_name).unwrap();
    let socket_path = runtime_socket_path(&socket_name);
    let (commands, server_thread) = spawn_controllable_test_server(server);

    let state = create_focused_toplevel_and_receive_ctrl_modified_key(&socket_path, &commands);
    let _server = stop_controllable_test_server(commands, server_thread);

    let state = state.unwrap();
    assert_eq!(state.keyboard_keys, vec![29, 30]);
    let keymap_text = std::ffi::CStr::from_bytes_with_nul(&state.keyboard_keymap_bytes)
        .unwrap()
        .to_str()
        .unwrap();
    let context = xkb::Context::new(xkb::CONTEXT_NO_FLAGS);
    let keymap = xkb::Keymap::new_from_string(
        &context,
        keymap_text.to_string(),
        xkb::KEYMAP_FORMAT_TEXT_V1,
        xkb::KEYMAP_COMPILE_NO_FLAGS,
    )
    .unwrap();
    let control_index = keymap.mod_get_index(xkb::MOD_NAME_CTRL);
    assert_ne!(control_index, xkb::MOD_INVALID);
    let control_mask = 1u32.checked_shl(control_index).unwrap();
    assert!(
        state
            .keyboard_mods_depressed
            .iter()
            .any(|mask| mask & control_mask != 0)
    );
    let key_index = state
        .keyboard_event_log
        .iter()
        .position(|event| *event == "keyboard_key")
        .unwrap();
    let modifiers_index = state
        .keyboard_event_log
        .iter()
        .enumerate()
        .skip(key_index + 1)
        .find(|(_, event)| **event == "keyboard_modifiers")
        .map(|(index, _)| index)
        .unwrap();
    assert!(key_index < modifiers_index);
}

#[test]
fn repeated_keyboard_input_on_same_surface_does_not_resend_enter() {
    let socket_name = unique_socket_name();
    let server = OwnCompositorServer::bind(&socket_name).unwrap();
    let socket_path = runtime_socket_path(&socket_name);
    let (commands, server_thread) = spawn_controllable_test_server(server);

    let state = create_focused_toplevel_and_receive_two_keys(&socket_path, &commands);
    let _server = stop_controllable_test_server(commands, server_thread);

    let state = state.unwrap();
    assert_eq!(state.keyboard_enter_count, 1);
    assert_eq!(state.keyboard_leave_count, 0);
}

#[test]
fn keyboard_input_ignores_resources_from_other_wayland_clients() {
    let socket_name = unique_socket_name();
    let server = OwnCompositorServer::bind(&socket_name).unwrap();
    let socket_path = runtime_socket_path(&socket_name);
    let (commands, server_thread) = spawn_controllable_test_server(server);

    let state =
        create_decoy_keyboard_then_focused_toplevel_and_receive_key(&socket_path, &commands);
    let _server = stop_controllable_test_server(commands, server_thread);

    let state = state.unwrap();
    assert!(state.keyboard_keymap);
    assert!(state.keyboard_key);
}

#[test]
fn wayland_client_receives_pointer_motion_from_native_input_bridge() {
    let socket_name = unique_socket_name();
    let server = OwnCompositorServer::bind(&socket_name).unwrap();
    let socket_path = runtime_socket_path(&socket_name);
    let (commands, server_thread) = spawn_controllable_test_server(server);

    let state = create_focused_toplevel_and_receive_pointer_motion(&socket_path, &commands);
    let _server = stop_controllable_test_server(commands, server_thread);

    let state = state.unwrap();
    assert!(state.pointer_enter);
    assert!(state.pointer_motion);
}

#[test]
fn stable_certified_pointer_motion_keeps_motion_dispatch_without_focus_reconciliation() {
    let socket_name = unique_socket_name();
    let server = OwnCompositorServer::bind(&socket_name).unwrap();
    let socket_path = runtime_socket_path(&socket_name);
    let (commands, server_thread) = spawn_controllable_test_server(server);

    let stream = UnixStream::connect(&socket_path).unwrap();
    let connection = Connection::from_socket(stream).unwrap();
    let (globals, mut queue) = registry_queue_init::<RegistryTestState>(&connection).unwrap();
    let qh = queue.handle();
    let compositor: client_wl_compositor::WlCompositor = globals.bind(&qh, 1..=6, ()).unwrap();
    let wm_base: client_xdg_wm_base::XdgWmBase = globals.bind(&qh, 1..=6, ()).unwrap();
    let shm: client_wl_shm::WlShm = globals.bind(&qh, 1..=1, ()).unwrap();
    let seat: client_wl_seat::WlSeat = globals.bind(&qh, 1..=7, ()).unwrap();
    let _pointer = seat.get_pointer(&qh, ());
    let surface = compositor.create_surface(&qh, ());
    let xdg_surface = wm_base.get_xdg_surface(&surface, &qh, ());
    let _toplevel = xdg_surface.get_toplevel(&qh, ());
    surface.commit();
    connection.flush().unwrap();

    let mut state = RegistryTestState::default();
    queue.roundtrip(&mut state).unwrap();
    commit_test_buffered_surface(&surface, &shm, &qh, 32, 32).unwrap();
    connection.flush().unwrap();
    wait_for_server_commands(&commands);
    queue.roundtrip(&mut state).unwrap();
    set_pointer_hit_instrumentation_enabled(&commands, true);

    let offset = render::FIRST_SURFACE_OFFSET;
    commands
        .send(ServerCommand::PointerMotion {
            x: f64::from(offset.0) + 20.0,
            y: f64::from(offset.1) + 14.0,
        })
        .unwrap();
    wait_for_server_commands(&commands);
    queue.roundtrip(&mut state).unwrap();
    assert_eq!(state.pointer_enter_count, 1);
    assert_eq!(state.pointer_motion_count, 1);

    let before = capture_pointer_input_metrics(&commands);
    for batch_start in (0..2_000).step_by(32) {
        for step in batch_start..(batch_start + 32).min(2_000) {
            commands
                .send(ServerCommand::PointerMotion {
                    x: f64::from(offset.0) + 3.0 + f64::from(step) * 0.001,
                    y: f64::from(offset.1) + 15.0 + f64::from(step % 17) * 0.01,
                })
                .unwrap();
        }
        wait_for_server_commands(&commands);
        queue.roundtrip(&mut state).unwrap();
    }
    let after = capture_pointer_input_metrics(&commands);
    let motion_count = state.pointer_motion_count;
    let enter_count = state.pointer_enter_count;
    let leave_count = state.pointer_leave_count;
    let _server = stop_controllable_test_server(commands, server_thread);

    assert_eq!(
        after.pointer_hit_certificate_hits - before.pointer_hit_certificate_hits,
        2_000
    );
    assert_eq!(after.full_scene_hit_scans, before.full_scene_hit_scans);
    assert_eq!(
        after.owner_locality_fast_hits,
        before.owner_locality_fast_hits
    );
    assert_eq!(
        after.visual_stack_groups_cache_rebuilds,
        before.visual_stack_groups_cache_rebuilds
    );
    assert_eq!(
        after.pointer_focus_transitions,
        before.pointer_focus_transitions
    );
    assert_eq!(
        after.pointer_enter_reconciliations - before.pointer_enter_reconciliations,
        0
    );
    assert_eq!(
        after.pointer_enter_same_surface_skips - before.pointer_enter_same_surface_skips,
        2_000
    );
    assert_eq!(
        after.pointer_enter_resource_iterations,
        before.pointer_enter_resource_iterations
    );
    assert_eq!(
        after.pointer_enter_temporary_vectors,
        before.pointer_enter_temporary_vectors
    );
    assert_eq!(
        after.desktop_focus_pipeline_invocations, before.desktop_focus_pipeline_invocations,
        "stable motion should bypass the full desktop focus policy"
    );
    assert_eq!(
        after.desktop_focus_same_window_noops,
        before.desktop_focus_same_window_noops
    );
    assert_eq!(
        after.desktop_focus_fast_noops - before.desktop_focus_fast_noops,
        2_000
    );
    assert_eq!(
        after.pointer_constraint_reconciliations,
        before.pointer_constraint_reconciliations
    );
    assert_eq!(
        motion_count, 2_001,
        "every pointer sample must dispatch Motion"
    );
    assert_eq!(
        enter_count, 1,
        "stable motion must not send extra Enter events"
    );
    assert_eq!(leave_count, 0, "stable motion must not send Leave events");
}

#[test]
fn pointer_registered_during_stable_focus_gets_enter_without_another_motion() {
    let socket_name = unique_socket_name();
    let server = OwnCompositorServer::bind(&socket_name).unwrap();
    let socket_path = runtime_socket_path(&socket_name);
    let (commands, server_thread) = spawn_controllable_test_server(server);

    let state = create_focused_toplevel_registers_pointer_without_motion(&socket_path, &commands);
    let _server = stop_controllable_test_server(commands, server_thread);

    let state = state.unwrap();
    assert_eq!(state.pointer_enter_count, 2);
    assert_eq!(state.pointer_leave_count, 0);
    assert_eq!(state.pointer_motion_count, 3);
    let mut entered_resources = state
        .pointer_enter_serials
        .iter()
        .map(|(resource_id, _)| *resource_id)
        .collect::<Vec<_>>();
    entered_resources.sort_unstable();
    entered_resources.dedup();
    assert_eq!(entered_resources.len(), 2);
    let mut motion_resources = state.pointer_motion_resource_ids.clone();
    motion_resources.sort_unstable();
    motion_resources.dedup();
    assert_eq!(motion_resources.len(), 2);
    assert!(
        state
            .pointer_event_log
            .ends_with(&["motion", "frame", "motion", "frame"])
    );
}

#[test]
fn wayland_client_receives_pointer_axis_from_native_input_bridge() {
    let socket_name = unique_socket_name();
    let server = OwnCompositorServer::bind(&socket_name).unwrap();
    let socket_path = runtime_socket_path(&socket_name);
    let (commands, server_thread) = spawn_controllable_test_server(server);

    let state = create_focused_toplevel_and_receive_pointer_axis(&socket_path, &commands);
    let _server = stop_controllable_test_server(commands, server_thread);

    let state = state.unwrap();
    assert!(state.pointer_enter);
    assert_eq!(state.pointer_vertical_axis, Some(15.0));
    assert_eq!(state.pointer_axis_sources, vec![0]);
    assert_eq!(state.pointer_axis_discrete, vec![(0, 1)]);
    assert_eq!(state.pointer_axis_times, vec![123_456]);
    assert_eq!(state.pointer_enter_frame_count, 1);
    assert_eq!(state.pointer_frame_count, 3);
}

#[test]
fn wl_pointer_v4_receives_only_legacy_axis_events() {
    let socket_name = unique_socket_name();
    let server = OwnCompositorServer::bind(&socket_name).unwrap();
    let socket_path = runtime_socket_path(&socket_name);
    let (commands, server_thread) = spawn_controllable_test_server(server);

    let state = create_focused_toplevel_and_receive_pointer_axis_at_version(
        &socket_path,
        &commands,
        4,
        Some(30),
    );
    let _server = stop_controllable_test_server(commands, server_thread);

    let state = state.unwrap();
    assert_eq!(state.pointer_vertical_axis, Some(15.0));
    assert!(state.pointer_axis_sources.is_empty());
    assert!(state.pointer_axis_discrete.is_empty());
    assert_eq!(state.pointer_frame_count, 0);
}

#[test]
fn wl_pointer_v8_receives_v120_without_duplicate_legacy_discrete_event() {
    let socket_name = unique_socket_name();
    let server = OwnCompositorServer::bind(&socket_name).unwrap();
    let socket_path = runtime_socket_path(&socket_name);
    let (commands, server_thread) = spawn_controllable_test_server(server);

    let state = create_focused_toplevel_and_receive_pointer_axis_at_version(
        &socket_path,
        &commands,
        8,
        Some(30),
    );
    let _server = stop_controllable_test_server(commands, server_thread);

    let state = state.unwrap();
    assert_eq!(state.pointer_axis_value120, vec![(0, 30)]);
    assert!(state.pointer_axis_discrete.is_empty());
}

#[test]
fn wl_pointer_v8_does_not_receive_zero_v120() {
    let socket_name = unique_socket_name();
    let server = OwnCompositorServer::bind(&socket_name).unwrap();
    let socket_path = runtime_socket_path(&socket_name);
    let (commands, server_thread) = spawn_controllable_test_server(server);

    let state = create_focused_toplevel_and_receive_pointer_axis_at_version(
        &socket_path,
        &commands,
        8,
        Some(0),
    );
    let _server = stop_controllable_test_server(commands, server_thread);

    let state = state.unwrap();
    assert!(state.pointer_axis_value120.is_empty());
}

#[test]
fn pointer_click_on_same_surface_does_not_resend_enter_before_leave() {
    let socket_name = unique_socket_name();
    let server = OwnCompositorServer::bind(&socket_name).unwrap();
    let socket_path = runtime_socket_path(&socket_name);
    let (commands, server_thread) = spawn_controllable_test_server(server);

    let state =
        create_toplevel_then_click_and_move_pointer_on_same_surface(&socket_path, &commands);
    let _server = stop_controllable_test_server(commands, server_thread);

    let state = state.unwrap();
    assert_eq!(state.pointer_enter_count, 1);
    assert_eq!(state.pointer_leave_count, 0);
}

#[test]
fn pointer_cursor_surface_commit_is_not_rendered_as_client_content() {
    let socket_name = unique_socket_name();
    let server = OwnCompositorServer::bind(&socket_name).unwrap();
    let socket_path = runtime_socket_path(&socket_name);
    let (commands, server_thread) = spawn_controllable_test_server(server);

    let result = create_toplevel_then_set_and_commit_cursor_surface(
        &socket_path,
        &commands,
        false,
        false,
        None,
    )
    .unwrap();
    let _server = stop_controllable_test_server(commands, server_thread);

    assert_eq!(result.renderable_count, 1);
}

#[test]
fn valid_cursor_surface_commit_exposes_hotspot_adjusted_overlay_snapshot() {
    let socket_name = unique_socket_name();
    let server = OwnCompositorServer::bind(&socket_name).unwrap();
    let socket_path = runtime_socket_path(&socket_name);
    let (commands, server_thread) = spawn_controllable_test_server(server);

    let result = create_toplevel_then_set_and_commit_cursor_surface(
        &socket_path,
        &commands,
        false,
        false,
        None,
    );
    let _server = stop_controllable_test_server(commands, server_thread);

    let result = result.unwrap();
    assert_eq!(result.cursor_before_commit, None);
    let cursor = result
        .cursor
        .expect("valid committed cursor should have an overlay snapshot");
    assert_eq!(cursor.logical_x, render::FIRST_SURFACE_OFFSET.0 + 19);
    assert_eq!(cursor.logical_y, render::FIRST_SURFACE_OFFSET.1 + 13);
    assert_eq!((cursor.width, cursor.height), (24, 24));
}

#[test]
fn precommitted_cursor_surface_is_adopted_on_set_cursor_without_recommit() {
    let socket_name = unique_socket_name();
    let server = OwnCompositorServer::bind(&socket_name).unwrap();
    let socket_path = runtime_socket_path(&socket_name);
    let (commands, server_thread) = spawn_controllable_test_server(server);

    let result = create_precommitted_cursor_surface_without_recommit(&socket_path, &commands);
    let _server = stop_controllable_test_server(commands, server_thread);
    let result = result.unwrap();

    let before = result
        .pre_role_current_buffer
        .expect("roleless commit should retain its current buffer");
    let after = result
        .current_buffer_after_set_cursor
        .expect("cursor role should retain the current buffer");
    let cursor = result
        .cursor
        .expect("precommitted cursor content should be visible without another commit");

    assert!(before.current_surface_buffer);
    assert_eq!(before.current_buffer_id, Some(cursor.buffer_id));
    assert_eq!(before.current_commit_sequence, Some(cursor.commit_sequence));
    assert!(after.current_surface_buffer);
    assert_eq!(after.current_buffer_id, before.current_buffer_id);
    assert_eq!(
        after.current_commit_sequence,
        before.current_commit_sequence
    );
    assert_eq!(after.active_dmabuf, before.active_dmabuf);
    assert_eq!(
        after.pending_dmabuf_releases,
        before.pending_dmabuf_releases
    );
    assert_eq!(result.cause, RenderGenerationCause::CursorState);
    assert_eq!(
        result.generation_after_set_cursor,
        result
            .generation_before_set_cursor
            .map(|generation| generation + 1)
    );
    assert_eq!(cursor.first_pixel, Some(0xff20_3040));
    assert_eq!(cursor.logical_x, render::FIRST_SURFACE_OFFSET.0 + 19);
    assert_eq!(cursor.logical_y, render::FIRST_SURFACE_OFFSET.1 + 13);
    assert_eq!((cursor.width, cursor.height), (12, 12));
    assert_eq!(cursor.buffer_scale, 2);
    assert_eq!(
        cursor.buffer_transform,
        wayland_server::protocol::wl_output::Transform::Normal
    );
    assert!(cursor.journal_contains_commit_sequence);
    assert_eq!(result.renderable_count, 1);
}

#[test]
fn null_buffer_commit_after_precommitted_cursor_adoption_removes_cursor_content() {
    let socket_name = unique_socket_name();
    let server = OwnCompositorServer::bind(&socket_name).unwrap();
    let socket_path = runtime_socket_path(&socket_name);
    let (commands, server_thread) = spawn_controllable_test_server(server);

    let result = create_precommitted_cursor_surface_then_null_commit(&socket_path, &commands);
    let _server = stop_controllable_test_server(commands, server_thread);
    let result = result.unwrap();
    let adopted = result
        .cursor
        .expect("precommitted content should be visible before the null commit");
    assert_eq!(
        result.cursor_after_null_buffer_cleared,
        Some(true),
        "an explicit null-buffer cursor commit should clear adopted content"
    );
    assert_eq!(
        result
            .pre_role_current_buffer
            .expect("roleless cursor commit should retain its attachment")
            .current_buffer_id,
        Some(adopted.buffer_id)
    );
}

#[test]
fn precommitted_dmabuf_cursor_keeps_one_release_obligation_on_set_cursor() {
    let socket_name = unique_socket_name();
    let server = OwnCompositorServer::bind(&socket_name).unwrap();
    let socket_path = runtime_socket_path(&socket_name);
    let (commands, server_thread) = spawn_controllable_test_server(server);

    let result =
        create_precommitted_dmabuf_cursor_surface_without_recommit(&socket_path, &commands);
    let _server = stop_controllable_test_server(commands, server_thread);
    let result = result.unwrap();
    let before = result
        .pre_role_current_buffer
        .expect("roleless DMA-BUF commit should retain its current buffer");
    let after = result
        .current_buffer_after_set_cursor
        .expect("cursor-role adoption should retain its current buffer");
    let cursor = result
        .cursor
        .expect("precommitted DMA-BUF cursor should be renderable without recommit");

    assert!(before.current_surface_buffer);
    assert!(before.active_dmabuf);
    assert_eq!(before.pending_dmabuf_releases, 0);
    assert_eq!(before.current_buffer_id, Some(cursor.buffer_id));
    assert_eq!(before.current_commit_sequence, Some(cursor.commit_sequence));
    assert!(after.current_surface_buffer);
    assert!(after.active_dmabuf);
    assert_eq!(
        after.pending_dmabuf_releases,
        before.pending_dmabuf_releases
    );
    assert_eq!(after.current_buffer_id, before.current_buffer_id);
    assert_eq!(
        after.current_commit_sequence,
        before.current_commit_sequence
    );
    assert!(cursor.journal_contains_commit_sequence);
    assert_eq!((cursor.width, cursor.height), (2, 2));
    assert_eq!(result.renderable_count, 1);
}

#[test]
fn software_client_cursor_feedback_is_presented_for_the_exact_cursor_commit() {
    let socket_name = unique_socket_name();
    let server = OwnCompositorServer::bind(&socket_name).unwrap();
    let socket_path = runtime_socket_path(&socket_name);
    let (commands, server_thread) = spawn_controllable_test_server(server);

    let stream = UnixStream::connect(&socket_path).unwrap();
    let connection = Connection::from_socket(stream).unwrap();
    let (globals, mut queue) = registry_queue_init::<RegistryTestState>(&connection).unwrap();
    let qh = queue.handle();
    let compositor: client_wl_compositor::WlCompositor = globals.bind(&qh, 1..=6, ()).unwrap();
    let wm_base: client_xdg_wm_base::XdgWmBase = globals.bind(&qh, 1..=6, ()).unwrap();
    let presentation: client_wp_presentation::WpPresentation =
        globals.bind(&qh, 1..=2, ()).unwrap();
    let seat: client_wl_seat::WlSeat = globals.bind(&qh, 1..=7, ()).unwrap();
    let shm: client_wl_shm::WlShm = globals.bind(&qh, 1..=1, ()).unwrap();
    let pointer = seat.get_pointer(&qh, ());
    let (surface, _xdg_surface, _toplevel) =
        create_test_buffered_toplevel(&compositor, &wm_base, &shm, &qh, 160, 120).unwrap();
    surface.commit();
    connection.flush().unwrap();

    let mut state = RegistryTestState::default();
    queue.roundtrip(&mut state).unwrap();
    commands
        .send(ServerCommand::PointerMotion {
            x: f64::from(render::FIRST_SURFACE_OFFSET.0) + 20.0,
            y: f64::from(render::FIRST_SURFACE_OFFSET.1) + 14.0,
        })
        .unwrap();
    wait_for_server_commands(&commands);
    queue.roundtrip(&mut state).unwrap();

    let serial = state
        .pointer_enter_serial
        .expect("expected pointer enter serial before set_cursor");
    let cursor_surface = compositor.create_surface(&qh, ());
    let feedback = presentation.feedback(&cursor_surface, &qh, ());
    pointer.set_cursor(serial, Some(&cursor_surface), 1, 1);
    commit_test_buffered_surface(&cursor_surface, &shm, &qh, 24, 24).unwrap();
    connection.flush().unwrap();
    wait_for_server_commands(&commands);
    queue.roundtrip(&mut state).unwrap();

    let (batch_reply, batch_receiver) = std::sync::mpsc::channel();
    commands
        .send(ServerCommand::CaptureNativeFrameBatch {
            frame_id: 701,
            reply: batch_reply,
        })
        .unwrap();
    let batch_id = batch_receiver
        .recv_timeout(std::time::Duration::from_secs(1))
        .unwrap();
    commands
        .send(ServerCommand::CompleteFrameBatchNow {
            frame_id: 701,
            batch_id,
        })
        .unwrap();
    wait_for_server_commands(&commands);
    queue.roundtrip(&mut state).unwrap();

    // Hiding the client cursor does not supersede its current Content Update,
    // but it must remove that update from both scheduling eligibility and the
    // concrete sample set.
    let _hidden_feedback = presentation.feedback(&cursor_surface, &qh, ());
    commit_test_buffered_surface(&cursor_surface, &shm, &qh, 24, 24).unwrap();
    connection.flush().unwrap();
    wait_for_server_commands(&commands);
    pointer.set_cursor(serial, None, 0, 0);
    connection.flush().unwrap();
    wait_for_server_commands(&commands);
    queue.roundtrip(&mut state).unwrap();
    assert!(!capture_frame_eligible_presentation_feedback_work(
        &commands
    ));

    let (hidden_batch_reply, hidden_batch_receiver) = std::sync::mpsc::channel();
    commands
        .send(ServerCommand::CaptureNativeFrameBatch {
            frame_id: 702,
            reply: hidden_batch_reply,
        })
        .unwrap();
    let hidden_batch_id = hidden_batch_receiver
        .recv_timeout(std::time::Duration::from_secs(1))
        .unwrap();
    commands
        .send(ServerCommand::CompleteFrameBatchNow {
            frame_id: 702,
            batch_id: hidden_batch_id,
        })
        .unwrap();
    wait_for_server_commands(&commands);
    queue.roundtrip(&mut state).unwrap();

    let _server = stop_controllable_test_server(commands, server_thread);

    assert_eq!(state.presentation_presented_count, 1);
    assert_eq!(state.presentation_discarded_count, 0);
    assert_eq!(
        state.presentation_feedback_event_log,
        vec![(feedback.id().protocol_id(), "presented")]
    );
}

#[test]
fn presentation_only_feedback_teardown_is_safe_before_late_pageflip_completion() {
    let socket_name = unique_socket_name();
    let server = OwnCompositorServer::bind(&socket_name).unwrap();
    let socket_path = runtime_socket_path(&socket_name);
    let (commands, server_thread) = spawn_controllable_test_server(server);

    let stream = UnixStream::connect(&socket_path).unwrap();
    let connection = Connection::from_socket(stream).unwrap();
    let (globals, mut queue) = registry_queue_init::<RegistryTestState>(&connection).unwrap();
    let qh = queue.handle();
    let compositor: client_wl_compositor::WlCompositor = globals.bind(&qh, 1..=6, ()).unwrap();
    let wm_base: client_xdg_wm_base::XdgWmBase = globals.bind(&qh, 1..=6, ()).unwrap();
    let presentation: client_wp_presentation::WpPresentation =
        globals.bind(&qh, 1..=2, ()).unwrap();
    let seat: client_wl_seat::WlSeat = globals.bind(&qh, 1..=7, ()).unwrap();
    let shm: client_wl_shm::WlShm = globals.bind(&qh, 1..=1, ()).unwrap();
    let pointer = seat.get_pointer(&qh, ());
    let (surface, _xdg_surface, _toplevel) =
        create_test_buffered_toplevel(&compositor, &wm_base, &shm, &qh, 160, 120).unwrap();
    surface.commit();
    connection.flush().unwrap();

    let mut state = RegistryTestState::default();
    queue.roundtrip(&mut state).unwrap();
    commands
        .send(ServerCommand::PointerMotion {
            x: f64::from(render::FIRST_SURFACE_OFFSET.0) + 20.0,
            y: f64::from(render::FIRST_SURFACE_OFFSET.1) + 14.0,
        })
        .unwrap();
    wait_for_server_commands(&commands);
    queue.roundtrip(&mut state).unwrap();

    let cursor_surface = compositor.create_surface(&qh, ());
    let feedback = presentation.feedback(&cursor_surface, &qh, ());
    pointer.set_cursor(
        state
            .pointer_enter_serial
            .expect("expected pointer enter serial before set_cursor"),
        Some(&cursor_surface),
        1,
        1,
    );
    commit_test_buffered_surface(&cursor_surface, &shm, &qh, 24, 24).unwrap();
    connection.flush().unwrap();
    wait_for_server_commands(&commands);
    queue.roundtrip(&mut state).unwrap();

    let cursor = capture_client_cursor_snapshot(&commands).expect("client cursor is active");
    let (batch_reply, batch_receiver) = std::sync::mpsc::channel();
    commands
        .send(ServerCommand::CapturePresentationFeedbackBatch {
            surface_id: cursor.surface_id,
            commit_sequence: SurfaceCommitSequence(cursor.commit_sequence),
            reply: batch_reply,
        })
        .unwrap();
    let batch_id = batch_receiver
        .recv_timeout(std::time::Duration::from_secs(1))
        .unwrap()
        .expect("cursor feedback should be captured by the presentation-only owner");
    wait_for_server_commands(&commands);
    assert!(!capture_frame_eligible_presentation_feedback_work(
        &commands
    ));

    commands
        .send(ServerCommand::DiscardAllPresentationFeedbacks)
        .unwrap();
    commands
        .send(ServerCommand::CompletePresentationFeedbackBatch {
            batch_id,
            presentation: FramePresentation::synchronized(PresentationClock::Monotonic, 7, 11, 19)
                .unwrap(),
        })
        .unwrap();
    wait_for_server_commands(&commands);
    queue.roundtrip(&mut state).unwrap();
    assert!(!capture_frame_eligible_presentation_feedback_work(
        &commands
    ));

    let _server = stop_controllable_test_server(commands, server_thread);

    assert_eq!(state.presentation_presented_count, 0);
    assert_eq!(state.presentation_discarded_count, 1);
    assert_eq!(
        state.presentation_feedback_event_log,
        vec![(feedback.id().protocol_id(), "discarded")]
    );
}

#[test]
fn same_buffer_cursor_damage_commit_preserves_owned_content_identity() {
    let socket_name = unique_socket_name();
    let server = OwnCompositorServer::bind(&socket_name).unwrap();
    let socket_path = runtime_socket_path(&socket_name);
    let (commands, server_thread) = spawn_controllable_test_server(server);

    let result = exercise_same_buffer_cursor_damage_commit(&socket_path, &commands);
    let _server = stop_controllable_test_server(commands, server_thread);

    let (initial, updated) = result.unwrap();
    assert_eq!(initial.surface_id, updated.surface_id);
    assert_eq!(initial.buffer_id, updated.buffer_id);
    assert_eq!(initial.commit_sequence + 1, updated.commit_sequence);
    assert_eq!(initial.first_pixel, updated.first_pixel);
    assert!(updated.journal_contains_commit_sequence);
}

#[test]
fn same_buffer_cursor_mapping_commit_updates_transform_without_damage() {
    let socket_name = unique_socket_name();
    let server = OwnCompositorServer::bind(&socket_name).unwrap();
    let socket_path = runtime_socket_path(&socket_name);
    let (commands, server_thread) = spawn_controllable_test_server(server);

    let result = exercise_cursor_mapping_only_commit(&socket_path, &commands);
    let _server = stop_controllable_test_server(commands, server_thread);

    let (initial, updated) = result.unwrap();
    assert_eq!(initial.buffer_id, updated.buffer_id);
    assert_eq!(initial.first_pixel, updated.first_pixel);
    assert_eq!(
        updated.buffer_transform,
        wayland_server::protocol::wl_output::Transform::_180
    );
    assert!(updated.commit_sequence > initial.commit_sequence);
    assert_eq!(
        (initial.width, initial.height),
        (updated.width, updated.height)
    );
}

#[test]
fn cursor_surface_null_attachment_removes_overlay_without_mapping_client_content() {
    let socket_name = unique_socket_name();
    let server = OwnCompositorServer::bind(&socket_name).unwrap();
    let socket_path = runtime_socket_path(&socket_name);
    let (commands, server_thread) = spawn_controllable_test_server(server);

    let result = create_toplevel_then_set_and_commit_cursor_surface(
        &socket_path,
        &commands,
        true,
        false,
        None,
    );
    let _server = stop_controllable_test_server(commands, server_thread);

    let result = result.unwrap();
    assert_eq!(result.renderable_count, 1);
    assert_eq!(result.cursor, None);
}

#[test]
fn visible_cursor_surface_frame_callback_waits_for_frame_completion() {
    let socket_name = unique_socket_name();
    let server = OwnCompositorServer::bind(&socket_name).unwrap();
    let socket_path = runtime_socket_path(&socket_name);
    let (commands, server_thread) = spawn_controllable_test_server(server);

    let result = create_toplevel_then_set_and_commit_cursor_surface(
        &socket_path,
        &commands,
        false,
        true,
        None,
    );
    let _server = stop_controllable_test_server(commands, server_thread);

    assert_eq!(result.unwrap().callback_state, Some((true, false)));
}

#[test]
fn locked_client_cursor_surface_keeps_frame_callback_eligible() {
    let socket_name = unique_socket_name();
    let capabilities = InputProtocolCapabilities {
        pointer_constraints: true,
        ..InputProtocolCapabilities::desktop_baseline()
    };
    let server =
        OwnCompositorServer::bind_with_input_capabilities(&socket_name, capabilities).unwrap();
    let socket_path = runtime_socket_path(&socket_name);
    let (commands, server_thread) = spawn_controllable_test_server(server);

    let stream = UnixStream::connect(&socket_path).unwrap();
    let connection = Connection::from_socket(stream).unwrap();
    let (globals, mut queue) = registry_queue_init::<RegistryTestState>(&connection).unwrap();
    let qh = queue.handle();
    let compositor: client_wl_compositor::WlCompositor = globals.bind(&qh, 1..=6, ()).unwrap();
    let wm_base: client_xdg_wm_base::XdgWmBase = globals.bind(&qh, 1..=6, ()).unwrap();
    let seat: client_wl_seat::WlSeat = globals.bind(&qh, 1..=7, ()).unwrap();
    let shm: client_wl_shm::WlShm = globals.bind(&qh, 1..=1, ()).unwrap();
    let pointer = seat.get_pointer(&qh, ());
    let constraints: client_zwp_pointer_constraints_v1::ZwpPointerConstraintsV1 =
        globals.bind(&qh, 1..=1, ()).unwrap();
    let (surface, _xdg_surface, _toplevel) =
        create_test_buffered_toplevel(&compositor, &wm_base, &shm, &qh, 160, 120).unwrap();
    surface.commit();
    connection.flush().unwrap();

    let mut state = RegistryTestState::default();
    queue.roundtrip(&mut state).unwrap();
    commands
        .send(ServerCommand::PointerMotion {
            x: f64::from(render::FIRST_SURFACE_OFFSET.0) + 20.0,
            y: f64::from(render::FIRST_SURFACE_OFFSET.1) + 14.0,
        })
        .unwrap();
    wait_for_server_commands(&commands);
    queue.roundtrip(&mut state).unwrap();
    let serial = state.pointer_enter_serial.expect("pointer focus serial");

    let _lock = constraints.lock_pointer(
        &surface,
        &pointer,
        None,
        client_zwp_pointer_constraints_v1::Lifetime::Persistent,
        &qh,
        (),
    );
    surface.commit();
    connection.flush().unwrap();
    wait_for_server_commands(&commands);
    queue.roundtrip(&mut state).unwrap();
    activate_backend_locked_pointer(&commands, &mut state, &mut queue).unwrap();

    let cursor_surface = compositor.create_surface(&qh, ());
    pointer.set_cursor(serial, Some(&cursor_surface), 1, 1);
    cursor_surface.frame(&qh, ());
    commit_test_buffered_surface(&cursor_surface, &shm, &qh, 24, 24).unwrap();
    connection.flush().unwrap();
    wait_for_server_commands(&commands);
    queue.roundtrip(&mut state).unwrap();
    let callback_pending_before_frame = capture_pending_frame_callbacks(&commands);
    let cursor = capture_client_cursor_snapshot(&commands);

    commands.send(ServerCommand::FinishFrame).unwrap();
    wait_for_server_commands(&commands);
    queue.roundtrip(&mut state).unwrap();
    let callback_pending_after_frame = capture_pending_frame_callbacks(&commands);
    let _server = stop_controllable_test_server(commands, server_thread);

    assert!(
        cursor.is_some(),
        "cursor surface remains active while locked"
    );
    assert!(callback_pending_before_frame);
    assert!(!callback_pending_after_frame);
}

#[test]
fn active_client_cursor_motion_advances_overlay_generation_without_mapping_surface() {
    let socket_name = unique_socket_name();
    let server = OwnCompositorServer::bind(&socket_name).unwrap();
    let socket_path = runtime_socket_path(&socket_name);
    let (commands, server_thread) = spawn_controllable_test_server(server);
    let x = f64::from(render::FIRST_SURFACE_OFFSET.0) + 40.0;
    let y = f64::from(render::FIRST_SURFACE_OFFSET.1) + 30.0;

    let result = create_toplevel_then_set_and_commit_cursor_surface(
        &socket_path,
        &commands,
        false,
        false,
        Some((x, y)),
    );
    let _server = stop_controllable_test_server(commands, server_thread);

    let result = result.unwrap();
    assert_eq!(result.renderable_count, 1);
    assert_eq!(result.cause, RenderGenerationCause::CursorCommit);
    assert_eq!(result.cursor.unwrap().logical_x, x.round() as i32 - 1);
}

#[test]
fn client_cursor_hotspot_hide_reselect_and_destroy_transitions_are_isolated() {
    let socket_name = unique_socket_name();
    let server = OwnCompositorServer::bind(&socket_name).unwrap();
    let socket_path = runtime_socket_path(&socket_name);
    let (commands, server_thread) = spawn_controllable_test_server(server);

    let snapshots = exercise_client_cursor_state_transitions(&socket_path, &commands).unwrap();
    let _server = stop_controllable_test_server(commands, server_thread);

    let initial = snapshots.initial.unwrap();
    let hotspot_changed = snapshots.hotspot_changed.unwrap();
    assert_eq!(hotspot_changed.surface_id, initial.surface_id);
    assert_eq!(hotspot_changed.buffer_id, initial.buffer_id);
    assert_eq!(hotspot_changed.commit_sequence, initial.commit_sequence);
    assert_eq!(hotspot_changed.first_pixel, initial.first_pixel);
    assert_eq!(hotspot_changed.logical_x, initial.logical_x - 4);
    assert_eq!(hotspot_changed.logical_y, initial.logical_y - 6);
    assert_eq!(initial.first_pixel, Some(0xff20_3040));
    assert!(initial.journal_contains_commit_sequence);
    assert_eq!(snapshots.hidden, None);
    let reselected = snapshots.reselected.unwrap();
    assert_eq!(reselected.surface_id, initial.surface_id);
    assert_eq!(reselected.buffer_id, initial.buffer_id);
    let replaced = snapshots.replaced.unwrap();
    assert_eq!(replaced.surface_id, initial.surface_id);
    assert_ne!(replaced.buffer_id, initial.buffer_id);
    assert_ne!(replaced.commit_sequence, initial.commit_sequence);
    assert!(replaced.commit_sequence > initial.commit_sequence);
    assert_eq!(replaced.first_pixel, Some(0xffab_cdef));
    assert!(replaced.journal_contains_commit_sequence);
    assert_eq!(snapshots.destroyed, None);
}

#[test]
fn compositor_only_pointer_motion_updates_client_cursor_position_and_generation() {
    let socket_name = unique_socket_name();
    let server = OwnCompositorServer::bind(&socket_name).unwrap();
    let socket_path = runtime_socket_path(&socket_name);
    let (commands, server_thread) = spawn_controllable_test_server(server);
    let x = f64::from(render::FIRST_SURFACE_OFFSET.0) + 55.0;
    let y = f64::from(render::FIRST_SURFACE_OFFSET.1) + 41.0;

    let snapshot =
        create_client_cursor_then_update_position_without_dispatch(&socket_path, &commands, x, y)
            .unwrap();
    let _server = stop_controllable_test_server(commands, server_thread);

    let cursor = snapshot.cursor.unwrap();
    assert_eq!(cursor.logical_x, x.round() as i32 - 3);
    assert_eq!(cursor.logical_y, y.round() as i32 - 4);
    assert!(snapshot.visual_changed);
    assert_eq!(
        snapshot.render_generation_after,
        snapshot.render_generation_before
    );
    assert_eq!(snapshot.cause, RenderGenerationCause::CursorCommit);
    assert_eq!(
        snapshot.scene_generation_after,
        snapshot.scene_generation_before
    );
}

#[test]
fn compositor_only_pointer_motion_preserves_client_dispatch_state() {
    let socket_name = unique_socket_name();
    let server = OwnCompositorServer::bind(&socket_name).unwrap();
    let socket_path = runtime_socket_path(&socket_name);
    let (commands, server_thread) = spawn_controllable_test_server(server);

    let snapshot = create_client_cursor_then_update_position_without_dispatch(
        &socket_path,
        &commands,
        f64::from(render::FIRST_SURFACE_OFFSET.0) + 60.0,
        f64::from(render::FIRST_SURFACE_OFFSET.1) + 44.0,
    )
    .unwrap();
    let _server = stop_controllable_test_server(commands, server_thread);

    assert_eq!(
        snapshot.pointer_event_log_after,
        snapshot.pointer_event_log_before
    );
    assert_eq!(
        snapshot.relative_motion_count_after,
        snapshot.relative_motion_count_before
    );
    assert_eq!(
        snapshot.pointer_focus_surface_after,
        snapshot.pointer_focus_surface_before
    );
}

#[test]
fn compositor_only_interaction_motion_prevents_post_grab_cursor_teleport() {
    let socket_name = unique_socket_name();
    let server = OwnCompositorServer::bind_with_input_capabilities(
        &socket_name,
        InputProtocolCapabilities {
            relative_pointer: true,
            ..InputProtocolCapabilities::desktop_baseline()
        },
    )
    .unwrap();
    let socket_path = runtime_socket_path(&socket_name);
    let (commands, server_thread) = spawn_controllable_test_server(server);
    let x = f64::from(render::FIRST_SURFACE_OFFSET.0) + 60.0;
    let y = f64::from(render::FIRST_SURFACE_OFFSET.1) + 44.0;

    let snapshots =
        create_client_cursor_then_synchronize_compositor_only_motion_and_send_normal_sample(
            &socket_path,
            &commands,
            x,
            y,
        )
        .unwrap();
    let _server = stop_controllable_test_server(commands, server_thread);

    let compositor_only_cursor = snapshots.compositor_only.cursor;
    let normal_motion_cursor = snapshots.normal_motion.cursor;
    assert!(compositor_only_cursor.is_none());
    assert!(normal_motion_cursor.is_none());
    assert!(snapshots.compositor_only.visual_changed);
    assert_eq!(
        snapshots.compositor_only.render_generation,
        snapshots.initial.render_generation
    );
    assert_eq!(
        snapshots.compositor_only.scene_generation,
        snapshots.initial.scene_generation
    );
    assert_eq!(
        snapshots.compositor_only.cause,
        RenderGenerationCause::CursorState
    );
    assert_eq!(
        snapshots.compositor_only.pointer_event_log,
        snapshots.initial.pointer_event_log
    );
    assert_eq!(
        snapshots.compositor_only.pointer_motion_count,
        snapshots.initial.pointer_motion_count
    );
    assert_eq!(
        snapshots.compositor_only.relative_motion_count,
        snapshots.initial.relative_motion_count
    );
    assert_eq!(
        snapshots.compositor_only.pointer_focus_surface,
        snapshots.initial.pointer_focus_surface
    );
    assert!(snapshots.interaction_update_applied);
    assert!(snapshots.resize_visual_active);
    assert_eq!(normal_motion_cursor, snapshots.interaction.cursor);
    assert_eq!(
        snapshots.normal_motion.render_generation,
        snapshots.interaction.render_generation
    );
}

#[test]
fn compositor_only_pointer_motion_without_client_cursor_does_not_advance_generation() {
    let socket_name = unique_socket_name();
    let mut server = OwnCompositorServer::bind_cpu_composition(&socket_name).unwrap();
    let render_generation = server.render_generation();
    let scene_generation = server.scene_render_generation();

    let visual_changed = server.update_pointer_position_without_client_dispatch(100.0, 120.0);

    assert!(!visual_changed);
    assert_eq!(server.render_generation(), render_generation);
    assert_eq!(server.scene_render_generation(), scene_generation);
    assert_eq!(
        (server.state.last_pointer_x, server.state.last_pointer_y),
        (100.0, 120.0)
    );
}

#[test]
fn hidden_client_cursor_is_overridden_during_resize() {
    let socket_name = unique_socket_name();
    let server = OwnCompositorServer::bind_with_input_capabilities(
        &socket_name,
        InputProtocolCapabilities {
            relative_pointer: true,
            ..InputProtocolCapabilities::desktop_baseline()
        },
    )
    .unwrap();
    let socket_path = runtime_socket_path(&socket_name);
    let (commands, server_thread) = spawn_controllable_test_server(server);

    let snapshots =
        create_client_cursor_then_window_interaction(&socket_path, &commands, true, true, true).unwrap();
    let _server = stop_controllable_test_server(commands, server_thread);

    assert_eq!(snapshots.before_cursor, None);
    assert_eq!(snapshots.during_cursor, None);
    assert_eq!(snapshots.after_cursor, None);
    assert!(!snapshots.before_state.override_active);
    assert!(snapshots.during_state.override_active);
    assert!(snapshots.during_state.visible);
    assert!(!snapshots.after_state.override_active);
    assert!(!snapshots.after_state.visible);
    assert_eq!(
        (
            snapshots.during_state.pointer_x,
            snapshots.during_state.pointer_y
        ),
        (
            f64::from(render::FIRST_SURFACE_OFFSET.0) + 300.0,
            f64::from(render::FIRST_SURFACE_OFFSET.1) + 250.0
        )
    );
    assert!(
        snapshots
            .resize_geometry_during
            .is_some_and(|geometry| geometry.active_resize && geometry.width > 160)
    );
    assert_eq!(
        snapshots.pointer_motion_count_during,
        snapshots.pointer_motion_count_before
    );
    assert_eq!(
        snapshots.pointer_motion_count_after,
        snapshots.pointer_motion_count_before
    );
    assert_eq!(
        snapshots.relative_motion_count_during,
        snapshots.relative_motion_count_before
    );
    assert_eq!(
        snapshots.relative_motion_count_after,
        snapshots.relative_motion_count_before
    );
}

#[test]
fn hidden_client_cursor_is_overridden_during_move() {
    let socket_name = unique_socket_name();
    let server = OwnCompositorServer::bind_with_input_capabilities(
        &socket_name,
        InputProtocolCapabilities {
            relative_pointer: true,
            ..InputProtocolCapabilities::desktop_baseline()
        },
    )
    .unwrap();
    let socket_path = runtime_socket_path(&socket_name);
    let (commands, server_thread) = spawn_controllable_test_server(server);

    let snapshots =
        create_client_cursor_then_window_interaction(&socket_path, &commands, true, false, false).unwrap();
    let _server = stop_controllable_test_server(commands, server_thread);

    assert_eq!(snapshots.before_cursor, None);
    assert_eq!(snapshots.during_cursor, None);
    assert_eq!(snapshots.after_cursor, None);
    assert!(snapshots.during_state.override_active);
    assert!(snapshots.during_state.visible);
    assert!(!snapshots.after_state.override_active);
    assert!(!snapshots.after_state.visible);
    assert_eq!(snapshots.moved_root_origin_during, Some((132, 118)));
    assert_eq!(
        snapshots.pointer_motion_count_during,
        snapshots.pointer_motion_count_before
    );
    assert_eq!(
        snapshots.relative_motion_count_during,
        snapshots.relative_motion_count_before
    );
}

#[test]
fn custom_client_cursor_is_restored_after_resize() {
    let socket_name = unique_socket_name();
    let server = OwnCompositorServer::bind_with_input_capabilities(
        &socket_name,
        InputProtocolCapabilities {
            relative_pointer: true,
            ..InputProtocolCapabilities::desktop_baseline()
        },
    )
    .unwrap();
    let socket_path = runtime_socket_path(&socket_name);
    let (commands, server_thread) = spawn_controllable_test_server(server);

    let snapshots =
        create_client_cursor_then_window_interaction(&socket_path, &commands, false, true, true).unwrap();
    let _server = stop_controllable_test_server(commands, server_thread);

    let before = snapshots
        .before_cursor
        .expect("custom cursor should be active before resize");
    assert_eq!(snapshots.during_cursor, None);
    let after = snapshots
        .after_cursor
        .expect("custom cursor should be restored after resize");
    assert_eq!(after.surface_id, before.surface_id);
    assert_eq!((after.width, after.height), (before.width, before.height));
    assert_eq!((after.logical_x, after.logical_y), (369, 318));
    assert_eq!((before.logical_x, before.logical_y), (89, 82));
    assert!(snapshots.during_state.override_active);
    assert!(snapshots.during_state.visible);
    assert!(!snapshots.after_state.override_active);
    assert!(!snapshots.after_state.visible);
}

#[test]
fn hidden_client_cursor_state_is_restored_after_resize() {
    let socket_name = unique_socket_name();
    let server = OwnCompositorServer::bind_with_input_capabilities(
        &socket_name,
        InputProtocolCapabilities {
            relative_pointer: true,
            ..InputProtocolCapabilities::desktop_baseline()
        },
    )
    .unwrap();
    let socket_path = runtime_socket_path(&socket_name);
    let (commands, server_thread) = spawn_controllable_test_server(server);

    let snapshots =
        create_client_cursor_then_window_interaction(&socket_path, &commands, true, true, true).unwrap();
    let _server = stop_controllable_test_server(commands, server_thread);

    assert_eq!(snapshots.before_cursor, None);
    assert_eq!(snapshots.during_cursor, None);
    assert_eq!(snapshots.after_cursor, None);
    assert!(!snapshots.after_state.override_active);
    assert!(!snapshots.after_state.visible);
}

#[test]
fn resize_release_over_uncommitted_preview_does_not_restore_client_cursor() {
    for hidden in [false, true] {
        let socket_name = unique_socket_name();
        let server = OwnCompositorServer::bind_with_input_capabilities(
            &socket_name,
            InputProtocolCapabilities {
                relative_pointer: true,
                ..InputProtocolCapabilities::desktop_baseline()
            },
        ).unwrap();
        let socket_path = runtime_socket_path(&socket_name);
        let (commands, server_thread) = spawn_controllable_test_server(server);
        let snapshots = create_client_cursor_then_window_interaction(
            &socket_path, &commands, hidden, true, false,
        ).unwrap();
        let _server = stop_controllable_test_server(commands, server_thread);
        assert_eq!(snapshots.before_cursor.is_some(), !hidden);
        assert!(snapshots.during_state.override_active);
        assert!(!snapshots.after_state.override_active);
        assert!(snapshots.after_state.visible, "uncommitted area must not retain a client hide claim");
        assert!(snapshots.after_cursor.is_none());
    }
}

#[test]
fn wl_pointer_v1_motion_does_not_receive_frame() {
    let socket_name = unique_socket_name();
    let server = OwnCompositorServer::bind(&socket_name).unwrap();
    let socket_path = runtime_socket_path(&socket_name);
    let (commands, server_thread) = spawn_controllable_test_server(server);

    let state = create_focused_toplevel_and_receive_pointer_motion_at_seat_version(
        &socket_path,
        &commands,
        1,
    );
    let _server = stop_controllable_test_server(commands, server_thread);

    let state = state.unwrap();
    assert!(state.pointer_enter);
    assert!(state.pointer_motion);
    assert_eq!(state.pointer_frame_count, 0);
}

#[test]
fn wayland_pointer_motion_uses_surface_local_coordinates() {
    let socket_name = unique_socket_name();
    let server = OwnCompositorServer::bind(&socket_name).unwrap();
    let socket_path = runtime_socket_path(&socket_name);
    let (commands, server_thread) = spawn_controllable_test_server(server);

    let state =
        create_buffered_toplevel_and_receive_surface_local_pointer_motion(&socket_path, &commands);
    let _server = stop_controllable_test_server(commands, server_thread);

    let state = state.unwrap();
    assert_eq!(state.pointer_surface_x, Some(20.0));
    assert_eq!(state.pointer_surface_y, Some(14.0));
}

#[test]
fn pointer_click_skips_subsurface_with_empty_input_region() {
    let socket_name = unique_socket_name();
    let server = OwnCompositorServer::bind(&socket_name).unwrap();
    let socket_path = runtime_socket_path(&socket_name);
    let (commands, server_thread) = spawn_controllable_test_server(server);

    let state =
        create_toplevel_with_empty_input_subsurface_and_click_overlap(&socket_path, &commands);
    let _server = stop_controllable_test_server(commands, server_thread);

    let state = state.unwrap();
    assert_eq!(state.pointer_button_surface_id, state.parent_surface_id);
}

#[test]
fn pointer_click_hits_subsurface_when_input_region_contains_point() {
    let socket_name = unique_socket_name();
    let server = OwnCompositorServer::bind(&socket_name).unwrap();
    let socket_path = runtime_socket_path(&socket_name);
    let (commands, server_thread) = spawn_controllable_test_server(server);

    let state = create_toplevel_with_custom_input_subsurface_and_click_overlap(
        &socket_path,
        &commands,
        Some((0, 0, 160, 120)),
    );
    let _server = stop_controllable_test_server(commands, server_thread);

    let state = state.unwrap();
    assert_eq!(state.pointer_button_surface_id, state.child_surface_id);
}

#[test]
fn pointer_release_uses_press_surface_when_surface_appears_under_cursor() {
    let socket_name = unique_socket_name();
    let server = OwnCompositorServer::bind(&socket_name).unwrap();
    let socket_path = runtime_socket_path(&socket_name);
    let (commands, server_thread) = spawn_controllable_test_server(server);

    let state = create_toplevel_then_map_subsurface_before_button_release(&socket_path, &commands);
    let _server = stop_controllable_test_server(commands, server_thread);

    let state = state.unwrap();
    assert_eq!(
        state.pointer_button_surface_ids,
        vec![
            state.parent_surface_id.unwrap(),
            state.parent_surface_id.unwrap()
        ]
    );
}

#[test]
fn subsurface_place_above_changes_pointer_target_after_parent_commit() {
    let socket_name = unique_socket_name();
    let server = OwnCompositorServer::bind(&socket_name).unwrap();
    let socket_path = runtime_socket_path(&socket_name);
    let (commands, server_thread) = spawn_controllable_test_server(server);

    let state = create_overlapping_subsurfaces_then_place_above_after_parent_commit(
        &socket_path,
        &commands,
    );
    let _server = stop_controllable_test_server(commands, server_thread);

    let state = state.unwrap();
    assert_eq!(state.pointer_button_surface_id, state.child_surface_id);
    assert!(state.second_child_surface_id.is_some());
    assert!(state.pointer_leave_count >= 1);
    assert!(state.pointer_enter_count >= 2);
    let first_enter = state
        .pointer_event_log
        .iter()
        .position(|event| *event == "enter")
        .expect("initial surface receives Enter");
    let leave = state
        .pointer_event_log
        .iter()
        .position(|event| *event == "leave")
        .expect("surface crossing sends Leave");
    let crossing_enter = state
        .pointer_event_log
        .iter()
        .enumerate()
        .skip(leave + 1)
        .find_map(|(index, event)| (*event == "enter").then_some(index))
        .expect("crossing surface receives Enter after Leave");
    assert!(first_enter < leave && leave < crossing_enter);
}

#[test]
fn subsurface_place_below_parent_excludes_child_from_top_hit() {
    let socket_name = unique_socket_name();
    let server = OwnCompositorServer::bind(&socket_name).unwrap();
    let socket_path = runtime_socket_path(&socket_name);
    let (commands, server_thread) = spawn_controllable_test_server(server);

    let state = create_subsurface_below_parent_and_click_overlap(&socket_path, &commands);
    let _server = stop_controllable_test_server(commands, server_thread);

    let state = state.unwrap();
    assert_eq!(state.pointer_button_surface_id, state.parent_surface_id);
}

#[test]
fn pointer_enter_v5_is_followed_by_frame() {
    let socket_name = unique_socket_name();
    let server = OwnCompositorServer::bind(&socket_name).unwrap();
    let socket_path = runtime_socket_path(&socket_name);
    let (commands, server_thread) = spawn_controllable_test_server(server);

    let state = create_pointer_enter_with_v5_pointer(&socket_path, &commands);
    let _server = stop_controllable_test_server(commands, server_thread);

    let state = state.unwrap();
    assert_eq!(state.pointer_enter_count, 1);
    assert_eq!(state.pointer_enter_frame_count, 1);
    assert_eq!(state.pointer_enter_without_frame_count, 0);
}

#[test]
fn xkb_v1_keymap_is_nul_terminated() {
    let socket_name = unique_socket_name();
    let server = OwnCompositorServer::bind(&socket_name).unwrap();
    let socket_path = runtime_socket_path(&socket_name);
    let (commands, server_thread) = spawn_controllable_test_server(server);

    let state = create_focused_toplevel_and_receive_key(&socket_path, &commands);
    let _server = stop_controllable_test_server(commands, server_thread);

    let state = state.unwrap();
    assert!(state.keyboard_keymap);
    assert_eq!(
        state.keyboard_keymap_bytes.len(),
        state.keyboard_keymap_size as usize
    );
    assert_eq!(state.keyboard_keymap_bytes.last(), Some(&0));
    assert!(
        String::from_utf8_lossy(
            &state.keyboard_keymap_bytes[..state.keyboard_keymap_bytes.len() - 1]
        )
        .contains("xkb_keymap")
    );
    let keymap_text = std::ffi::CStr::from_bytes_with_nul(&state.keyboard_keymap_bytes)
        .unwrap()
        .to_str()
        .unwrap();
    let context = xkb::Context::new(xkb::CONTEXT_NO_FLAGS);
    assert!(
        xkb::Keymap::new_from_string(
            &context,
            keymap_text.to_string(),
            xkb::KEYMAP_FORMAT_TEXT_V1,
            xkb::KEYMAP_COMPILE_NO_FLAGS,
        )
        .is_some()
    );
}
