//! Behaviour added by the wl_compositor v7 and zwlr_layer_shell_v1 v5
//! advertisement upgrades.

use super::*;

fn expect_roundtrip_protocol_error(connection: &Connection, interface: &str, code: u32) -> u32 {
    assert!(
        connection.roundtrip().is_err(),
        "the invalid request must terminate the connection"
    );
    let error = connection
        .protocol_error()
        .expect("the connection should retain the server protocol error");
    assert_eq!(error.object_interface, interface);
    assert_eq!(error.code, code);
    error.object_id
}

fn connect_v7_client(
    socket_path: &PathBuf,
) -> (
    Connection,
    EventQueue<RegistryTestState>,
    QueueHandle<RegistryTestState>,
    client_wl_compositor::WlCompositor,
    client_wl_shm::WlShm,
) {
    let connection = Connection::from_socket(UnixStream::connect(socket_path).unwrap()).unwrap();
    let (globals, queue) = registry_queue_init::<RegistryTestState>(&connection).unwrap();
    let qh = queue.handle();
    let compositor: client_wl_compositor::WlCompositor = globals.bind(&qh, 7..=7, ()).unwrap();
    let shm: client_wl_shm::WlShm = globals.bind(&qh, 3..=3, ()).unwrap();
    (connection, queue, qh, compositor, shm)
}

fn roundtrips(
    connection: &Connection,
    queue: &mut EventQueue<RegistryTestState>,
    state: &mut RegistryTestState,
    count: usize,
) {
    for _ in 0..count {
        connection.flush().unwrap();
        queue.roundtrip(state).unwrap();
    }
}

#[test]
fn get_release_completes_when_the_committed_buffer_is_released() {
    let socket_name = unique_socket_name();
    let server = OwnCompositorServer::bind_cpu_composition(&socket_name).unwrap();
    let socket_path = runtime_socket_path(&socket_name);
    let (commands, server_thread) = spawn_controllable_test_server(server);

    let (connection, mut queue, qh, compositor, shm) = connect_v7_client(&socket_path);
    let mut state = RegistryTestState::default();
    let surface = compositor.create_surface(&qh, ());

    let first = TestShmBuffer::new(&shm, &qh, 8, 8).unwrap();
    first.attach(&surface, 8, 8);
    let first_release = surface.get_release(&qh, ());
    surface.commit();
    roundtrips(&connection, &mut queue, &mut state, 3);
    assert!(
        !state
            .frame_done_callbacks
            .contains(&first_release.id().protocol_id()),
        "the release callback must wait while its buffer is the current content"
    );

    let second = TestShmBuffer::new(&shm, &qh, 8, 8).unwrap();
    second.attach(&surface, 8, 8);
    let second_release = surface.get_release(&qh, ());
    surface.commit();
    roundtrips(&connection, &mut queue, &mut state, 3);

    assert!(
        state
            .frame_done_callbacks
            .contains(&first_release.id().protocol_id()),
        "replacing the buffer must complete the first content update's release callback"
    );
    assert!(
        !state
            .frame_done_callbacks
            .contains(&second_release.id().protocol_id()),
        "the current content's release callback must stay pending"
    );

    drop((first, second));
    let server = stop_controllable_test_server(commands, server_thread);
    assert_eq!(server.state.compliance_metrics.protocol_errors_total, 0);
}

#[test]
fn get_release_reattaching_the_current_buffer_waits_for_its_next_release() {
    let socket_name = unique_socket_name();
    let server = OwnCompositorServer::bind_cpu_composition(&socket_name).unwrap();
    let socket_path = runtime_socket_path(&socket_name);
    let (commands, server_thread) = spawn_controllable_test_server(server);

    let (connection, mut queue, qh, compositor, shm) = connect_v7_client(&socket_path);
    let mut state = RegistryTestState::default();
    let surface = compositor.create_surface(&qh, ());

    let buffer = TestShmBuffer::new(&shm, &qh, 8, 8).unwrap();
    buffer.attach(&surface, 8, 8);
    surface.commit();
    roundtrips(&connection, &mut queue, &mut state, 2);

    buffer.attach(&surface, 8, 8);
    let reused_release = surface.get_release(&qh, ());
    surface.commit();
    roundtrips(&connection, &mut queue, &mut state, 3);
    assert!(
        !state
            .frame_done_callbacks
            .contains(&reused_release.id().protocol_id()),
        "a buffer that is still the current content must not complete its release callback"
    );

    let replacement = TestShmBuffer::new(&shm, &qh, 8, 8).unwrap();
    replacement.attach(&surface, 8, 8);
    surface.commit();
    roundtrips(&connection, &mut queue, &mut state, 3);
    assert!(
        state
            .frame_done_callbacks
            .contains(&reused_release.id().protocol_id()),
        "replacing the reused buffer must complete its release callback"
    );

    drop((buffer, replacement));
    let server = stop_controllable_test_server(commands, server_thread);
    assert_eq!(server.state.compliance_metrics.protocol_errors_total, 0);
}

#[test]
fn get_release_without_an_attached_buffer_is_a_no_buffer_error() {
    let socket_name = unique_socket_name();
    let server = OwnCompositorServer::bind_cpu_composition(&socket_name).unwrap();
    let socket_path = runtime_socket_path(&socket_name);
    let (commands, server_thread) = spawn_controllable_test_server(server);

    let (connection, _queue, qh, compositor, _shm) = connect_v7_client(&socket_path);
    let surface = compositor.create_surface(&qh, ());
    let surface_id = surface.id().protocol_id();
    let _release = surface.get_release(&qh, ());
    surface.commit();
    connection.flush().unwrap();

    let object_id = expect_roundtrip_protocol_error(
        &connection,
        "wl_surface",
        client_wl_surface::Error::NoBuffer as u32,
    );
    assert_eq!(object_id, surface_id);

    let server = stop_controllable_test_server(commands, server_thread);
    assert_eq!(server.state.compliance_metrics.protocol_errors_total, 1);
}

#[test]
fn layer_exclusive_edge_outside_the_anchors_is_rejected_at_commit() {
    let socket_name = unique_socket_name();
    let server = OwnCompositorServer::bind_cpu_composition(&socket_name).unwrap();
    let socket_path = runtime_socket_path(&socket_name);
    let (commands, server_thread) = spawn_controllable_test_server(server);

    let connection = Connection::from_socket(UnixStream::connect(&socket_path).unwrap()).unwrap();
    let (globals, _queue) = registry_queue_init::<RegistryTestState>(&connection).unwrap();
    let qh = _queue.handle();
    let compositor: client_wl_compositor::WlCompositor = globals.bind(&qh, 1..=7, ()).unwrap();
    let layer_shell: client_zwlr_layer_shell_v1::ZwlrLayerShellV1 =
        globals.bind(&qh, 5..=5, ()).unwrap();
    let surface = compositor.create_surface(&qh, ());
    let layer_surface = layer_shell.get_layer_surface(
        &surface,
        None,
        client_zwlr_layer_shell_v1::Layer::Top,
        "edge-test".to_string(),
        &qh,
        (),
    );
    layer_surface.set_size(0, 30);
    layer_surface.set_anchor(
        client_zwlr_layer_surface_v1::Anchor::Top
            | client_zwlr_layer_surface_v1::Anchor::Left
            | client_zwlr_layer_surface_v1::Anchor::Right,
    );
    layer_surface.set_exclusive_zone(30);
    layer_surface.set_exclusive_edge(client_zwlr_layer_surface_v1::Anchor::Bottom);
    surface.commit();
    connection.flush().unwrap();

    expect_roundtrip_protocol_error(
        &connection,
        "zwlr_layer_surface_v1",
        client_zwlr_layer_surface_v1::Error::InvalidExclusiveEdge as u32,
    );
    let _ = stop_controllable_test_server(commands, server_thread);
}

#[test]
fn layer_exclusive_edge_with_two_edges_is_rejected() {
    let socket_name = unique_socket_name();
    let server = OwnCompositorServer::bind_cpu_composition(&socket_name).unwrap();
    let socket_path = runtime_socket_path(&socket_name);
    let (commands, server_thread) = spawn_controllable_test_server(server);

    let connection = Connection::from_socket(UnixStream::connect(&socket_path).unwrap()).unwrap();
    let (globals, _queue) = registry_queue_init::<RegistryTestState>(&connection).unwrap();
    let qh = _queue.handle();
    let compositor: client_wl_compositor::WlCompositor = globals.bind(&qh, 1..=7, ()).unwrap();
    let layer_shell: client_zwlr_layer_shell_v1::ZwlrLayerShellV1 =
        globals.bind(&qh, 5..=5, ()).unwrap();
    let surface = compositor.create_surface(&qh, ());
    let layer_surface = layer_shell.get_layer_surface(
        &surface,
        None,
        client_zwlr_layer_shell_v1::Layer::Top,
        "edge-test".to_string(),
        &qh,
        (),
    );
    layer_surface.set_exclusive_edge(
        client_zwlr_layer_surface_v1::Anchor::Top | client_zwlr_layer_surface_v1::Anchor::Left,
    );
    connection.flush().unwrap();

    expect_roundtrip_protocol_error(
        &connection,
        "zwlr_layer_surface_v1",
        client_zwlr_layer_surface_v1::Error::InvalidExclusiveEdge as u32,
    );
    let _ = stop_controllable_test_server(commands, server_thread);
}
