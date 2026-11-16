//! xdg_toplevel_drag_manager_v1: a torn-off window follows the drag.

use super::*;
use wayland_protocols::xdg::toplevel_drag::v1::client::{
    xdg_toplevel_drag_manager_v1 as client_drag_manager, xdg_toplevel_drag_v1 as client_drag,
};

impl Dispatch<client_drag_manager::XdgToplevelDragManagerV1, ()> for RegistryTestState {
    fn event(
        _: &mut Self,
        _: &client_drag_manager::XdgToplevelDragManagerV1,
        _: client_drag_manager::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<client_drag::XdgToplevelDragV1, ()> for RegistryTestState {
    fn event(
        _: &mut Self,
        _: &client_drag::XdgToplevelDragV1,
        _: client_drag::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

fn origin_of_size(commands: &Sender<ServerCommand>, size: (u32, u32)) -> Option<(i32, i32)> {
    capture_renderable_surface_snapshot(commands)
        .into_iter()
        .find(|surface| (surface.width, surface.height) == size)
        .map(|surface| (surface.origin_x, surface.origin_y))
}

fn surface_id_of_size(commands: &Sender<ServerCommand>, size: (u32, u32)) -> u32 {
    capture_renderable_surface_snapshot(commands)
        .into_iter()
        .find(|surface| (surface.width, surface.height) == size)
        .map(|surface| surface.surface_id)
        .expect("surface of that size")
}

fn move_pointer(
    commands: &Sender<ServerCommand>,
    queue: &mut EventQueue<RegistryTestState>,
    state: &mut RegistryTestState,
    x: f64,
    y: f64,
) {
    commands
        .send(ServerCommand::PointerMotion { x, y })
        .unwrap();
    wait_for_server_commands(commands);
    queue.roundtrip(state).unwrap();
}

#[test]
fn attached_toplevel_follows_the_pointer_and_is_not_a_drop_target() {
    let socket_name = unique_socket_name();
    let server = OwnCompositorServer::bind(&socket_name).unwrap();
    let socket_path = runtime_socket_path(&socket_name);
    let (commands, server_thread) = spawn_controllable_test_server(server);

    let connection = Connection::from_socket(UnixStream::connect(&socket_path).unwrap()).unwrap();
    let (globals, mut queue) = registry_queue_init::<RegistryTestState>(&connection).unwrap();
    let qh = queue.handle();
    let compositor: client_wl_compositor::WlCompositor = globals.bind(&qh, 1..=6, ()).unwrap();
    let wm_base: client_xdg_wm_base::XdgWmBase = globals.bind(&qh, 1..=6, ()).unwrap();
    let shm: client_wl_shm::WlShm = globals.bind(&qh, 1..=1, ()).unwrap();
    let seat: client_wl_seat::WlSeat = globals.bind(&qh, 1..=7, ()).unwrap();
    let pointer = seat.get_pointer(&qh, ());
    let data_manager: client_wl_data_device_manager::WlDataDeviceManager =
        globals.bind(&qh, 1..=3, ()).unwrap();
    let drag_manager: client_drag_manager::XdgToplevelDragManagerV1 =
        globals.bind(&qh, 1..=1, ()).unwrap();
    let device = data_manager.get_data_device(&seat, &qh, ());
    let mut state = RegistryTestState::default();

    // The browser window the tab is torn from.
    let (origin, origin_xdg, _origin_toplevel) =
        create_test_buffered_toplevel(&compositor, &wm_base, &shm, &qh, 160, 120).unwrap();
    origin.commit();
    connection.flush().unwrap();
    queue.roundtrip(&mut state).unwrap();
    commit_registered_initial_xdg_test_buffer(&origin_xdg);
    connection.flush().unwrap();
    queue.roundtrip(&mut state).unwrap();
    focus_root_window(&commands, origin.id().protocol_id());
    set_focused_root_visual_geometry(
        &commands,
        SurfacePlacement::absolute_root_at(80, 60),
        160,
        120,
    );

    // The new window for the torn-off tab.
    let (torn, torn_xdg, torn_toplevel) =
        create_test_buffered_toplevel(&compositor, &wm_base, &shm, &qh, 100, 80).unwrap();
    torn.commit();
    connection.flush().unwrap();
    queue.roundtrip(&mut state).unwrap();
    commit_registered_initial_xdg_test_buffer(&torn_xdg);
    connection.flush().unwrap();
    wait_for_server_commands(&commands);
    queue.roundtrip(&mut state).unwrap();

    let source = data_manager.create_data_source(&qh, ());
    source.offer("application/x-tab".to_owned());
    source.set_actions(client_wl_data_device_manager::DndAction::Move);
    let drag = drag_manager.get_xdg_toplevel_drag(&source, &qh, ());
    drag.attach(&torn_toplevel, 10, 5);

    move_pointer(&commands, &mut queue, &mut state, 100.0, 80.0);
    commands
        .send(ServerCommand::PointerButton {
            button: 0x110,
            pressed: true,
        })
        .unwrap();
    wait_for_server_commands(&commands);
    queue.roundtrip(&mut state).unwrap();
    let serial = state.pointer_button_serial.expect("press serial");
    device.start_drag(Some(&source), &origin, None, serial);
    connection.flush().unwrap();
    wait_for_server_commands(&commands);
    queue.roundtrip(&mut state).unwrap();
    assert_eq!(origin_of_size(&commands, (100, 80)), Some((90, 75)));

    move_pointer(&commands, &mut queue, &mut state, 400.0, 300.0);
    assert_eq!(origin_of_size(&commands, (100, 80)), Some((390, 295)));
    // The dragged window takes no input, so it is never the drop target.
    let torn_id = surface_id_of_size(&commands, (100, 80));
    assert!(!capture_surface_input_acceptance(
        &commands, torn_id, 10.0, 10.0
    ));

    // The drag ends: the window stays and takes input again.
    commands
        .send(ServerCommand::CancelActiveDragForTest)
        .unwrap();
    wait_for_server_commands(&commands);
    queue.roundtrip(&mut state).unwrap();
    move_pointer(&commands, &mut queue, &mut state, 600.0, 500.0);
    assert_eq!(origin_of_size(&commands, (100, 80)), Some((390, 295)));
    assert!(capture_surface_input_acceptance(
        &commands, torn_id, 10.0, 10.0
    ));

    drag.destroy();
    connection.flush().unwrap();
    queue.roundtrip(&mut state).unwrap();
    drop((source, torn, torn_xdg, torn_toplevel, pointer, device));
    let server = stop_controllable_test_server(commands, server_thread);
    assert_eq!(server.state.compliance_metrics.protocol_errors_total, 0);
}
