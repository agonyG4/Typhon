//! wp_single_pixel_buffer_manager_v1.

use super::*;
use wayland_protocols::wp::single_pixel_buffer::v1::client::wp_single_pixel_buffer_manager_v1 as client_spb;

impl Dispatch<client_spb::WpSinglePixelBufferManagerV1, ()> for RegistryTestState {
    fn event(
        _: &mut Self,
        _: &client_spb::WpSinglePixelBufferManagerV1,
        _: client_spb::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

#[test]
fn single_pixel_buffer_maps_a_toplevel_at_its_viewport_size() {
    let socket_name = unique_socket_name();
    let server = OwnCompositorServer::bind(&socket_name).unwrap();
    let socket_path = runtime_socket_path(&socket_name);
    let (commands, server_thread) = spawn_controllable_test_server(server);

    let connection = Connection::from_socket(UnixStream::connect(&socket_path).unwrap()).unwrap();
    let (globals, mut queue) = registry_queue_init::<RegistryTestState>(&connection).unwrap();
    let qh = queue.handle();
    let compositor: client_wl_compositor::WlCompositor = globals.bind(&qh, 1..=6, ()).unwrap();
    let wm_base: client_xdg_wm_base::XdgWmBase = globals.bind(&qh, 1..=6, ()).unwrap();
    let viewporter: client_wp_viewporter::WpViewporter = globals.bind(&qh, 1..=1, ()).unwrap();
    let manager: client_spb::WpSinglePixelBufferManagerV1 = globals.bind(&qh, 1..=1, ()).unwrap();
    let mut state = RegistryTestState::default();

    let surface = compositor.create_surface(&qh, ());
    let xdg_surface = wm_base.get_xdg_surface(&surface, &qh, ());
    let toplevel = xdg_surface.get_toplevel(&qh, ());
    let viewport = viewporter.get_viewport(&surface, &qh, ());
    surface.commit();
    connection.flush().unwrap();
    queue.roundtrip(&mut state).unwrap();

    // Opaque dark grey, scaled to 64×48.
    let grey = u32::MAX / 5;
    let buffer = manager.create_u32_rgba_buffer(grey, grey, grey, u32::MAX, &qh, ());
    viewport.set_destination(64, 48);
    surface.attach(Some(&buffer), 0, 0);
    surface.damage_buffer(0, 0, 1, 1);
    surface.commit();
    connection.flush().unwrap();
    wait_for_server_commands(&commands);
    queue.roundtrip(&mut state).unwrap();

    let mapped = capture_renderable_surface_snapshot(&commands)
        .into_iter()
        .find(|surface| (surface.width, surface.height) == (64, 48));
    assert!(
        mapped.is_some(),
        "single-pixel toplevel is renderable at 64x48"
    );

    drop((buffer, viewport, toplevel, xdg_surface, surface, manager));
    let server = stop_controllable_test_server(commands, server_thread);
    assert_eq!(server.state.compliance_metrics.protocol_errors_total, 0);
}
