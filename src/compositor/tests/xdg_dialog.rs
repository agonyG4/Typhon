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
