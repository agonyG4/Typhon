use super::*;
use wayland_protocols::xdg::dialog::v1::client::{xdg_dialog_v1, xdg_wm_dialog_v1};

impl Dispatch<xdg_wm_dialog_v1::XdgWmDialogV1, ()> for RegistryTestState {
    fn event(_: &mut Self, _: &xdg_wm_dialog_v1::XdgWmDialogV1,
        _: xdg_wm_dialog_v1::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
}
impl Dispatch<xdg_dialog_v1::XdgDialogV1, ()> for RegistryTestState {
    fn event(_: &mut Self, _: &xdg_dialog_v1::XdgDialogV1,
        _: xdg_dialog_v1::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
}

#[test]
fn xdg_dialog_modal_redirects_parent_focus_and_drops_hint_on_destroy() {
    let socket_name = unique_socket_name();
    let server = OwnCompositorServer::bind_cpu_composition(&socket_name).unwrap();
    let socket_path = runtime_socket_path(&socket_name);
    let (commands, thread) = spawn_controllable_test_server(server);
    let connection = Connection::from_socket(UnixStream::connect(&socket_path).unwrap()).unwrap();
    let (globals, mut queue) = registry_queue_init::<RegistryTestState>(&connection).unwrap();
    let qh = queue.handle();
    let compositor = globals.bind(&qh, 1..=6, ()).unwrap();
    let wm_base = globals.bind(&qh, 1..=6, ()).unwrap();
    let shm = globals.bind(&qh, 1..=1, ()).unwrap();
    let manager: xdg_wm_dialog_v1::XdgWmDialogV1 = globals.bind(&qh, 1..=1, ()).unwrap();
    let mut state = RegistryTestState::default();
    let (parent_surface, _, parent) =
        create_test_buffered_toplevel(&compositor, &wm_base, &shm, &qh, 300, 200).unwrap();
    parent_surface.commit();
    queue.roundtrip(&mut state).unwrap();
    let parent_id = capture_sole_toplevel_root_surface_id(&commands).unwrap();

    let (child_surface, _, child) =
        create_test_buffered_toplevel(&compositor, &wm_base, &shm, &qh, 180, 100).unwrap();
    child.set_parent(Some(&parent));
    let dialog = manager.get_xdg_dialog(&child, &qh, ());
    dialog.set_modal();
    child_surface.commit();
    queue.roundtrip(&mut state).unwrap();
    wait_for_server_commands(&commands);
    let child_id = capture_renderable_surface_snapshot(&commands).into_iter()
        .find(|surface| surface.parent_surface_id.is_none() && surface.surface_id != parent_id)
        .unwrap().surface_id;
    focus_root_window(&commands, parent_id);
    assert_eq!(capture_focused_surface_id(&commands), Some(child_id));
    dialog.unset_modal();
    queue.roundtrip(&mut state).unwrap();
    focus_root_window(&commands, parent_id);
    assert_eq!(capture_focused_surface_id(&commands), Some(parent_id));
    dialog.set_modal();
    queue.roundtrip(&mut state).unwrap();
    focus_root_window(&commands, parent_id);
    assert_eq!(capture_focused_surface_id(&commands), Some(child_id));
    dialog.destroy();
    queue.roundtrip(&mut state).unwrap();
    focus_root_window(&commands, parent_id);
    assert_eq!(capture_focused_surface_id(&commands), Some(parent_id));

    let replacement = manager.get_xdg_dialog(&child, &qh, ());
    replacement.set_modal();
    queue.roundtrip(&mut state).unwrap();
    focus_root_window(&commands, parent_id);
    assert_eq!(capture_focused_surface_id(&commands), Some(child_id));
    replacement.destroy();
    queue.roundtrip(&mut state).unwrap();
    let server = stop_controllable_test_server(commands, thread);
    assert_eq!(server.state.compliance_metrics.protocol_errors_total, 0);
}

#[test]
fn child_toplevel_opens_centered_on_its_parent_and_returns_focus_to_it() {
    let socket_name = unique_socket_name();
    let server = OwnCompositorServer::bind_cpu_composition(&socket_name).unwrap();
    let socket_path = runtime_socket_path(&socket_name);
    let (commands, thread) = spawn_controllable_test_server(server);
    let connection = Connection::from_socket(UnixStream::connect(&socket_path).unwrap()).unwrap();
    let (globals, mut queue) = registry_queue_init::<RegistryTestState>(&connection).unwrap();
    let qh = queue.handle();
    let compositor: client_wl_compositor::WlCompositor = globals.bind(&qh, 1..=6, ()).unwrap();
    let wm_base: client_xdg_wm_base::XdgWmBase = globals.bind(&qh, 1..=6, ()).unwrap();
    let shm: client_wl_shm::WlShm = globals.bind(&qh, 1..=1, ()).unwrap();
    let seat: client_wl_seat::WlSeat = globals.bind(&qh, 1..=7, ()).unwrap();
    let _keyboard = seat.get_keyboard(&qh, ());
    let mut state = RegistryTestState::default();
    let root_ids = |commands: &Sender<ServerCommand>| {
        capture_renderable_surface_snapshot(commands)
            .into_iter()
            .filter(|surface| surface.parent_surface_id.is_none())
            .map(|surface| surface.surface_id)
            .collect::<Vec<_>>()
    };
    let rect = |commands: &Sender<ServerCommand>, id: u32| {
        let surface = capture_renderable_surface_snapshot(commands)
            .into_iter()
            .find(|surface| surface.surface_id == id)
            .unwrap();
        (surface.render_x, surface.render_y, surface.width as i32, surface.height as i32)
    };
    let new_id = |commands: &Sender<ServerCommand>, known: &[u32]| {
        root_ids(commands)
            .into_iter()
            .find(|id| !known.contains(id))
            .unwrap()
    };

    let (parent_surface, _parent_xdg, parent) =
        create_test_buffered_toplevel(&compositor, &wm_base, &shm, &qh, 400, 300).unwrap();
    parent_surface.commit();
    queue.roundtrip(&mut state).unwrap();
    wait_for_server_commands(&commands);
    let parent_id = new_id(&commands, &[]);

    // A second window, focused after the parent: closing the child must still
    // return to the parent, not to whatever was focused most recently.
    let (other_surface, _other_xdg, _other) =
        create_test_buffered_toplevel(&compositor, &wm_base, &shm, &qh, 100, 100).unwrap();
    other_surface.commit();
    queue.roundtrip(&mut state).unwrap();
    wait_for_server_commands(&commands);
    let other_id = new_id(&commands, &[parent_id]);

    let (child_surface, child_xdg, child) =
        create_test_buffered_toplevel(&compositor, &wm_base, &shm, &qh, 200, 100).unwrap();
    child.set_parent(Some(&parent));
    child_surface.commit();
    queue.roundtrip(&mut state).unwrap();
    wait_for_server_commands(&commands);
    let child_id = new_id(&commands, &[parent_id, other_id]);

    let (parent_x, parent_y, parent_width, parent_height) = rect(&commands, parent_id);
    let (child_x, child_y, child_width, child_height) = rect(&commands, child_id);
    assert_eq!(
        child_x,
        (parent_x + (parent_width - child_width) / 2).max(0)
    );
    assert_eq!(
        child_y,
        (parent_y + (parent_height - child_height) / 2).max(0)
    );

    focus_root_window(&commands, other_id);
    focus_root_window(&commands, child_id);
    assert_eq!(capture_keyboard_focus_surface_id(&commands), Some(child_id));

    // The order in which toolkits tear a window down.
    child.destroy();
    child_xdg.destroy();
    child_surface.destroy();
    queue.roundtrip(&mut state).unwrap();
    wait_for_server_commands(&commands);
    assert_eq!(capture_focused_surface_id(&commands), Some(parent_id));
    assert_eq!(
        capture_keyboard_focus_surface_id(&commands),
        Some(parent_id)
    );

    let server = stop_controllable_test_server(commands, thread);
    assert_eq!(server.state.compliance_metrics.protocol_errors_total, 0);
}

#[test]
fn child_of_a_hidden_parent_opens_centered_on_the_screen() {
    let socket_name = unique_socket_name();
    let server = OwnCompositorServer::bind_cpu_composition(&socket_name).unwrap();
    let socket_path = runtime_socket_path(&socket_name);
    let (commands, thread) = spawn_controllable_test_server(server);
    let connection = Connection::from_socket(UnixStream::connect(&socket_path).unwrap()).unwrap();
    let (globals, mut queue) = registry_queue_init::<RegistryTestState>(&connection).unwrap();
    let qh = queue.handle();
    let compositor: client_wl_compositor::WlCompositor = globals.bind(&qh, 1..=6, ()).unwrap();
    let wm_base: client_xdg_wm_base::XdgWmBase = globals.bind(&qh, 1..=6, ()).unwrap();
    let shm: client_wl_shm::WlShm = globals.bind(&qh, 1..=1, ()).unwrap();
    let mut state = RegistryTestState::default();

    let (parent_surface, _parent_xdg, parent) =
        create_test_buffered_toplevel(&compositor, &wm_base, &shm, &qh, 400, 300).unwrap();
    parent_surface.commit();
    queue.roundtrip(&mut state).unwrap();
    wait_for_server_commands(&commands);
    let parent_id = capture_sole_toplevel_root_surface_id(&commands).unwrap();

    // The user moved on to another workspace (the browser) when the parent
    // (a mod manager) raises a prompt.
    commands
        .send(ServerCommand::ActivateWorkspace { workspace: 2 })
        .unwrap();
    wait_for_server_commands(&commands);

    let (child_surface, _child_xdg, child) =
        create_test_buffered_toplevel(&compositor, &wm_base, &shm, &qh, 200, 100).unwrap();
    child.set_parent(Some(&parent));
    child_surface.commit();
    queue.roundtrip(&mut state).unwrap();
    wait_for_server_commands(&commands);

    let child = capture_renderable_surface_snapshot(&commands)
        .into_iter()
        .find(|surface| surface.parent_surface_id.is_none() && surface.surface_id != parent_id)
        .expect("the child should be on screen");
    let usable = capture_usable_output_geometry(&commands);
    let center_x = usable.x.ceil() as i32 + (usable.width.floor() as i32 - child.width as i32) / 2;
    let center_y = usable.y.ceil() as i32 + (usable.height.floor() as i32 - child.height as i32) / 2;
    assert_eq!((child.render_x, child.render_y), (center_x, center_y));

    let server = stop_controllable_test_server(commands, thread);
    assert_eq!(server.state.compliance_metrics.protocol_errors_total, 0);
}
