use super::super::*;
use super::support::locked_relative::{runtime_socket_path, unique_socket_name};
use super::support::server_runtime::{
    ServerCommand, spawn_controllable_test_server, stop_controllable_test_server,
};
use super::support::window_ops::create_buffered_toplevel_then_window_commands;
use std::os::unix::net::UnixStream;
use wayland_client::globals::GlobalListContents;
use wayland_client::protocol::wl_registry;
use wayland_client::{Connection, Dispatch, QueueHandle, globals::registry_queue_init};
use wayland_protocols_wlr::foreign_toplevel::v1::client::{
    zwlr_foreign_toplevel_handle_v1 as client_handle_v1,
    zwlr_foreign_toplevel_manager_v1 as client_manager_v1,
};

#[derive(Debug, Default)]
struct ForeignToplevelClientState {
    toplevels: usize,
    handles: Vec<client_handle_v1::ZwlrForeignToplevelHandleV1>,
    titles: Vec<String>,
    app_ids: Vec<String>,
    states: Vec<Vec<u8>>,
    dones: usize,
    parents: Vec<Option<client_handle_v1::ZwlrForeignToplevelHandleV1>>,
}

impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for ForeignToplevelClientState {
    fn event(
        _state: &mut Self,
        _proxy: &wl_registry::WlRegistry,
        _event: wl_registry::Event,
        _data: &GlobalListContents,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<client_manager_v1::ZwlrForeignToplevelManagerV1, ()> for ForeignToplevelClientState {
    fn event(
        state: &mut Self,
        _proxy: &client_manager_v1::ZwlrForeignToplevelManagerV1,
        event: client_manager_v1::Event,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        if let client_manager_v1::Event::Toplevel { toplevel } = event {
            state.toplevels += 1;
            state.handles.push(toplevel);
        }
    }

    wayland_client::event_created_child!(
        ForeignToplevelClientState,
        client_manager_v1::ZwlrForeignToplevelManagerV1,
        [0 => (client_handle_v1::ZwlrForeignToplevelHandleV1, ())]
    );
}

impl Dispatch<client_handle_v1::ZwlrForeignToplevelHandleV1, ()> for ForeignToplevelClientState {
    fn event(
        state: &mut Self,
        _proxy: &client_handle_v1::ZwlrForeignToplevelHandleV1,
        event: client_handle_v1::Event,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        match event {
            client_handle_v1::Event::Title { title } => state.titles.push(title),
            client_handle_v1::Event::AppId { app_id } => state.app_ids.push(app_id),
            client_handle_v1::Event::State { state: wire } => state.states.push(wire),
            client_handle_v1::Event::Done => state.dones += 1,
            client_handle_v1::Event::Parent { parent } => state.parents.push(parent),
            _ => {}
        }
    }
}

#[test]
fn mapped_xdg_window_is_published_to_wlr_foreign_toplevel_clients() {
    let socket_name = unique_socket_name();
    let server = OwnCompositorServer::bind_cpu_composition(&socket_name).unwrap();
    let (commands, server_thread) = spawn_controllable_test_server(server);
    let socket_path = runtime_socket_path(&socket_name);
    let connection = Connection::from_socket(UnixStream::connect(&socket_path).unwrap()).unwrap();
    let (globals, mut queue) =
        registry_queue_init::<ForeignToplevelClientState>(&connection).unwrap();
    let qh = queue.handle();
    let _manager: client_manager_v1::ZwlrForeignToplevelManagerV1 =
        globals.bind(&qh, 3..=3, ()).unwrap();
    let mut state = ForeignToplevelClientState::default();
    queue.roundtrip(&mut state).unwrap();
    assert_eq!(state.toplevels, 0);

    let _window_client_state = create_buffered_toplevel_then_window_commands(
        &socket_path,
        &commands,
        &[] as &[ServerCommand],
    )
    .unwrap();
    queue.roundtrip(&mut state).unwrap();

    assert_eq!(state.toplevels, 1);
    assert_eq!(state.titles.len(), 1);
    assert_eq!(state.app_ids.len(), 1);
    assert!(!state.states.is_empty());
    assert!(state.dones >= 1);

    // A foreign controller can enter and leave fullscreen without toggling
    // when it repeats the same request.
    let handle = state.handles[0].clone();
    let fullscreen = (client_handle_v1::State::Fullscreen as u32).to_ne_bytes();
    let has_fullscreen = |state: &ForeignToplevelClientState| {
        state.states.last().unwrap().chunks_exact(4).any(|wire| wire == fullscreen)
    };
    handle.set_fullscreen(None);
    queue.roundtrip(&mut state).unwrap();
    queue.roundtrip(&mut state).unwrap();
    assert!(has_fullscreen(&state));
    handle.set_fullscreen(None);
    queue.roundtrip(&mut state).unwrap();
    assert!(has_fullscreen(&state));
    handle.unset_fullscreen();
    queue.roundtrip(&mut state).unwrap();
    queue.roundtrip(&mut state).unwrap();
    assert!(!has_fullscreen(&state));

    let _ = stop_controllable_test_server(commands, server_thread);
}

#[test]
fn wlr_foreign_toplevel_announces_and_clears_parent_relation() {
    use super::{RegistryTestState, create_test_buffered_toplevel, wait_for_server_commands};
    let socket_name = unique_socket_name();
    let server = OwnCompositorServer::bind_cpu_composition(&socket_name).unwrap();
    let socket_path = runtime_socket_path(&socket_name);
    let (commands, thread) = spawn_controllable_test_server(server);
    let observer = Connection::from_socket(UnixStream::connect(&socket_path).unwrap()).unwrap();
    let (globals, mut queue) = registry_queue_init::<ForeignToplevelClientState>(&observer).unwrap();
    let _manager: client_manager_v1::ZwlrForeignToplevelManagerV1 =
        globals.bind(&queue.handle(), 3..=3, ()).unwrap();
    let mut log = ForeignToplevelClientState::default();
    queue.roundtrip(&mut log).unwrap();

    let connection = Connection::from_socket(UnixStream::connect(&socket_path).unwrap()).unwrap();
    let (globals, mut client_queue) = registry_queue_init::<RegistryTestState>(&connection).unwrap();
    let qh = client_queue.handle();
    let compositor = globals.bind(&qh, 1..=6, ()).unwrap();
    let wm_base = globals.bind(&qh, 1..=6, ()).unwrap();
    let shm = globals.bind(&qh, 1..=1, ()).unwrap();
    let (parent_surface, _, parent) =
        create_test_buffered_toplevel(&compositor, &wm_base, &shm, &qh, 300, 200).unwrap();
    parent_surface.commit();
    let mut state = RegistryTestState::default();
    client_queue.roundtrip(&mut state).unwrap();
    wait_for_server_commands(&commands);
    queue.roundtrip(&mut log).unwrap();
    assert_eq!(log.handles.len(), 1);

    let (child_surface, _, child) =
        create_test_buffered_toplevel(&compositor, &wm_base, &shm, &qh, 180, 100).unwrap();
    child.set_parent(Some(&parent));
    child_surface.commit();
    client_queue.roundtrip(&mut state).unwrap();
    wait_for_server_commands(&commands);
    queue.roundtrip(&mut log).unwrap();
    assert_eq!(log.handles.len(), 2);
    assert_eq!(log.parents.last(), Some(&Some(log.handles[0].clone())));
    child.set_parent(None);
    client_queue.roundtrip(&mut state).unwrap();
    wait_for_server_commands(&commands);
    queue.roundtrip(&mut log).unwrap();
    assert_eq!(log.parents.last(), Some(&None));
    let _ = stop_controllable_test_server(commands, thread);
}
