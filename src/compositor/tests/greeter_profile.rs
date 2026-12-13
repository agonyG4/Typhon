use super::*;
#[test]
fn greeter_private_registry_is_exact_and_cannot_gain_gpu_globals() {
    let name = unique_socket_name();
    let mut server = OwnCompositorServer::bind_native_greeter(&name).unwrap();
    assert!(server.listener_fd().is_none());
    assert!(!runtime_socket_path(&name).exists());
    assert!(!server.window_capture_is_allowed());
    server.enable_gpu_buffer_protocols_with_capabilities(
        crate::compositor::gpu_protocol_capabilities::GpuProtocolCapabilities::test_contract(true),
    );
    assert!(!server.gpu_buffer_protocols_enabled());
    let (a, b) = UnixStream::pair().unwrap();
    server.attach_greeter_client(a, std::process::id()).unwrap();
    let (c, _d) = UnixStream::pair().unwrap();
    assert!(server.attach_greeter_client(c, std::process::id()).is_err());
    let (running, thread) = spawn_test_server(server);
    let connection = Connection::from_socket(b).unwrap();
    let (globals, _queue) = registry_queue_init::<RegistryTestState>(&connection).unwrap();
    let mut actual = globals
        .contents()
        .clone_list()
        .into_iter()
        .map(|g| g.interface)
        .collect::<Vec<_>>();
    actual.sort();
    let mut expected = vec![
        "wl_compositor",
        "wl_subcompositor",
        "wl_shm",
        "wl_seat",
        "xdg_wm_base",
        "wp_viewporter",
        "wp_fractional_scale_manager_v1",
        "wp_presentation",
        "zxdg_output_manager_v1",
        "zxdg_decoration_manager_v1",
        "wp_cursor_shape_manager_v1",
        "wp_single_pixel_buffer_manager_v1",
        "wl_output",
    ];
    expected.sort();
    let mut server = stop_test_server(running, thread);
    assert_eq!(actual, expected);
    server.revoke_greeter_client();
    assert!(server.greeter_pid().is_none());
    let (a, _b) = UnixStream::pair().unwrap();
    assert!(server.attach_greeter_client(a, std::process::id()).is_err());
}

#[test]
fn accelerated_greeter_advertises_only_qualified_gpu_protocols() {
    use crate::compositor::gpu_protocol_capabilities::{GpuProtocolCapabilities, GpuProtocolProbe};
    let mut server = OwnCompositorServer::bind_native_greeter(unique_socket_name()).unwrap();
    server.request_greeter_acceleration();
    server.enable_gpu_buffer_protocols_with_capabilities(GpuProtocolCapabilities::default());
    assert!(!server.gpu_buffer_protocols_enabled());
    server.enable_gpu_buffer_protocols_with_capabilities(GpuProtocolCapabilities::from_probe(
        GpuProtocolProbe::valid_for_tests(),
    ));
    assert!(server.gpu_buffer_protocols_enabled());
    assert!(server.listener_fd().is_none());
    assert!(!server.window_capture_is_allowed());
    let (a, b) = UnixStream::pair().unwrap();
    server.attach_greeter_client(a, std::process::id()).unwrap();
    let (running, thread) = spawn_test_server(server);
    let connection = Connection::from_socket(b).unwrap();
    let (globals, _queue) = registry_queue_init::<RegistryTestState>(&connection).unwrap();
    let mut actual = globals
        .contents()
        .clone_list()
        .into_iter()
        .map(|g| g.interface)
        .collect::<Vec<_>>();
    actual.sort();
    let mut expected = vec![
        "wl_compositor",
        "wl_subcompositor",
        "wl_shm",
        "wl_seat",
        "xdg_wm_base",
        "wp_viewporter",
        "wp_fractional_scale_manager_v1",
        "wp_presentation",
        "zxdg_output_manager_v1",
        "zxdg_decoration_manager_v1",
        "wp_cursor_shape_manager_v1",
        "wp_single_pixel_buffer_manager_v1",
        "wl_output",
        "zwp_linux_dmabuf_v1",
        "wp_linux_drm_syncobj_manager_v1",
    ];
    expected.sort();
    stop_test_server(running, thread);
    assert_eq!(actual, expected);
}
