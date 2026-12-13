//! wp_security_context_manager_v1: sandboxed clients and global filtering.

use super::*;
use std::os::fd::AsFd;
use std::os::unix::net::UnixListener;
use wayland_protocols::wp::security_context::v1::client::{
    wp_security_context_manager_v1 as client_manager, wp_security_context_v1 as client_context,
};

impl Dispatch<client_manager::WpSecurityContextManagerV1, ()> for RegistryTestState {
    fn event(
        _: &mut Self,
        _: &client_manager::WpSecurityContextManagerV1,
        _: client_manager::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<client_context::WpSecurityContextV1, ()> for RegistryTestState {
    fn event(
        _: &mut Self,
        _: &client_context::WpSecurityContextV1,
        _: client_context::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

fn global_names(globals: &wayland_client::globals::GlobalList) -> Vec<String> {
    globals
        .contents()
        .clone_list()
        .into_iter()
        .map(|global| global.interface)
        .collect()
}

const PRIVILEGED: &[&str] = &[
    "zwlr_layer_shell_v1",
    "zwlr_screencopy_manager_v1",
    "ext_image_copy_capture_manager_v1",
    "zwlr_foreign_toplevel_manager_v1",
    "ext_foreign_toplevel_list_v1",
    "ext_session_lock_manager_v1",
    "ext_data_control_manager_v1",
    "astrea_clipboard_persistence_v1",
    "zwp_virtual_keyboard_manager_v1",
    "zwp_input_method_manager_v2",
    "wp_security_context_manager_v1",
];

#[test]
fn sandboxed_clients_do_not_see_privileged_globals() {
    let socket_name = unique_socket_name();
    let server = OwnCompositorServer::bind(&socket_name).unwrap();
    let socket_path = runtime_socket_path(&socket_name);
    let (commands, server_thread) = spawn_controllable_test_server(server);

    // The sandbox engine (Flatpak's role) is a normal client.
    let connection = Connection::from_socket(UnixStream::connect(&socket_path).unwrap()).unwrap();
    let (globals, mut queue) = registry_queue_init::<RegistryTestState>(&connection).unwrap();
    let qh = queue.handle();
    let mut state = RegistryTestState::default();
    let names = global_names(&globals);
    for privileged in PRIVILEGED {
        assert!(
            names.iter().any(|name| name == privileged),
            "{privileged} hidden from a normal client"
        );
    }
    let manager: client_manager::WpSecurityContextManagerV1 = globals.bind(&qh, 1..=1, ()).unwrap();

    let sandbox_socket =
        std::env::temp_dir().join(format!("typhon-sandbox-{}", unique_socket_name()));
    let listener = UnixListener::bind(&sandbox_socket).unwrap();
    let (close_keep, close_fd) = UnixStream::pair().unwrap();
    let context = manager.create_listener(listener.as_fd(), close_fd.as_fd(), &qh, ());
    context.set_sandbox_engine("org.flatpak".to_owned());
    context.set_app_id("com.example.App".to_owned());
    context.set_instance_id("42".to_owned());
    context.commit();
    connection.flush().unwrap();
    queue.roundtrip(&mut state).unwrap();
    drop((listener, close_fd));

    // The sandboxed app connects through the sandbox socket.
    let sandboxed = Connection::from_socket(UnixStream::connect(&sandbox_socket).unwrap()).unwrap();
    let (sandboxed_globals, _sandboxed_queue) =
        registry_queue_init::<RegistryTestState>(&sandboxed).unwrap();
    let sandboxed_names = global_names(&sandboxed_globals);
    assert!(sandboxed_names.iter().any(|name| name == "wl_compositor"));
    assert!(sandboxed_names.iter().any(|name| name == "xdg_wm_base"));
    for privileged in PRIVILEGED {
        assert!(
            !sandboxed_names.iter().any(|name| name == privileged),
            "{privileged} visible to a sandboxed client"
        );
    }

    // Closing close_fd stops the listener: new connections are not served.
    drop(close_keep);
    std::thread::sleep(Duration::from_millis(100));
    let _ = std::fs::remove_file(&sandbox_socket);

    drop((context, manager, sandboxed));
    let server = stop_controllable_test_server(commands, server_thread);
    assert_eq!(server.state.compliance_metrics.protocol_errors_total, 0);
}

#[test]
fn a_socket_that_is_not_listening_is_rejected() {
    let socket_name = unique_socket_name();
    let server = OwnCompositorServer::bind(&socket_name).unwrap();
    let socket_path = runtime_socket_path(&socket_name);
    let (commands, server_thread) = spawn_controllable_test_server(server);
    let connection = Connection::from_socket(UnixStream::connect(&socket_path).unwrap()).unwrap();
    let (globals, mut queue) = registry_queue_init::<RegistryTestState>(&connection).unwrap();
    let qh = queue.handle();
    let manager: client_manager::WpSecurityContextManagerV1 = globals.bind(&qh, 1..=1, ()).unwrap();
    let pipe = File::open("/dev/null").unwrap();
    let (_keep, close_fd) = UnixStream::pair().unwrap();
    let _context = manager.create_listener(pipe.as_fd(), close_fd.as_fd(), &qh, ());
    connection.flush().unwrap();
    assert!(queue.roundtrip(&mut RegistryTestState::default()).is_err());
    let _ = stop_controllable_test_server(commands, server_thread);
}
