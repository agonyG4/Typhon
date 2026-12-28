use super::*;
use crate::astrea_outside_press::client::{
    astrea_outside_press_manager_v1 as client_manager,
    astrea_outside_press_watch_v1 as client_watch,
};

impl Dispatch<client_manager::AstreaOutsidePressManagerV1, ()> for RegistryTestState {
    fn event(
        _state: &mut Self,
        _proxy: &client_manager::AstreaOutsidePressManagerV1,
        _event: client_manager::Event,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<client_watch::AstreaOutsidePressWatchV1, ()> for RegistryTestState {
    fn event(
        state: &mut Self,
        _proxy: &client_watch::AstreaOutsidePressWatchV1,
        event: client_watch::Event,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        match event {
            client_watch::Event::Ready => state.outside_press_ready = true,
            client_watch::Event::Pressed => state.outside_press_count += 1,
        }
    }
}

#[test]
fn outside_press_is_reported_once_and_still_reaches_the_window_below() {
    let socket_name = unique_socket_name();
    let socket_path = runtime_socket_path(&socket_name);
    let capability_path =
        crate::compositor::astrea_shell_capability::test_capability_path(&socket_name);
    let server = OwnCompositorServer::bind_cpu_composition(socket_name).unwrap();
    let capability = std::fs::read_to_string(&capability_path).unwrap();
    let (commands, server_thread) = spawn_controllable_test_server(server);

    create_client_toplevel_with_sized_shm_buffer(&socket_path, 300, 200).unwrap();
    let below = capture_renderable_surface_snapshot(&commands)[0].surface_id;
    create_client_toplevel_with_sized_shm_buffer(&socket_path, 300, 200).unwrap();
    let above = capture_focused_surface_id(&commands).unwrap();
    assert_ne!(below, above);

    let stream = UnixStream::connect(&socket_path).unwrap();
    let connection = Connection::from_socket(stream).unwrap();
    let (globals, mut queue) = registry_queue_init::<RegistryTestState>(&connection).unwrap();
    let qh = queue.handle();
    let compositor: client_wl_compositor::WlCompositor = globals.bind(&qh, 1..=6, ()).unwrap();
    let shm: client_wl_shm::WlShm = globals.bind(&qh, 1..=1, ()).unwrap();
    let layer_shell: client_zwlr_layer_shell_v1::ZwlrLayerShellV1 =
        globals.bind(&qh, 4..=4, ()).unwrap();
    let auth: client_astrea_shell_auth_manager_v1::AstreaShellAuthManagerV1 =
        globals.bind(&qh, 1..=1, ()).unwrap();
    auth.authenticate(capability.trim().to_string());
    let manager: client_manager::AstreaOutsidePressManagerV1 =
        globals.bind(&qh, 1..=1, ()).unwrap();
    let watch = manager.get_watch(&qh, ());

    // A popup in the top-left corner, clear of both windows, holding the keyboard.
    let (surface, layer_surface) = create_layer_surface(
        &compositor,
        &layer_shell,
        &qh,
        client_zwlr_layer_shell_v1::Layer::Overlay,
        "popup",
    );
    layer_surface.set_anchor(
        client_zwlr_layer_surface_v1::Anchor::Top | client_zwlr_layer_surface_v1::Anchor::Left,
    );
    layer_surface.set_size(20, 20);
    layer_surface
        .set_keyboard_interactivity(client_zwlr_layer_surface_v1::KeyboardInteractivity::Exclusive);
    surface.commit();
    connection.flush().unwrap();
    let mut state = RegistryTestState::default();
    queue.roundtrip(&mut state).unwrap();
    assert!(state.outside_press_ready);
    commit_test_buffered_surface(&surface, &shm, &qh, 20, 20).unwrap();
    watch.add_surface(&surface);
    connection.flush().unwrap();
    queue.roundtrip(&mut state).unwrap();

    let click = |x: i32, y: i32| {
        commands
            .send(ServerCommand::PointerMotion {
                x: f64::from(x),
                y: f64::from(y),
            })
            .unwrap();
        for pressed in [true, false] {
            commands
                .send(ServerCommand::PointerButton {
                    button: 0x110,
                    pressed,
                })
                .unwrap();
        }
        wait_for_server_commands(&commands);
    };

    click(5, 5);
    queue.roundtrip(&mut state).unwrap();
    assert_eq!(state.outside_press_count, 0);

    // Inside the lower window only: just above and left of the upper one.
    click(
        render::FIRST_SURFACE_OFFSET.0 + 10,
        render::FIRST_SURFACE_OFFSET.1 + 10,
    );
    queue.roundtrip(&mut state).unwrap();
    assert_eq!(state.outside_press_count, 1);

    // Closing the popup leaves the keyboard on the window that was clicked.
    watch.clear();
    surface.attach(None, 0, 0);
    surface.commit();
    connection.flush().unwrap();
    queue.roundtrip(&mut state).unwrap();
    assert_eq!(capture_focused_surface_id(&commands), Some(below));

    commands.send(ServerCommand::Stop).unwrap();
    let _server = server_thread.join().unwrap();
}
