//! zxdg_exporter/importer v1 + v2.

use super::*;
use std::sync::{Arc, Mutex};
use wayland_protocols::xdg::foreign::{zv1::client as v1, zv2::client as v2};

type Handle = Arc<Mutex<Option<String>>>;
type Flag = Arc<Mutex<bool>>;

impl Dispatch<v2::zxdg_exporter_v2::ZxdgExporterV2, ()> for RegistryTestState {
    fn event(
        _: &mut Self,
        _: &v2::zxdg_exporter_v2::ZxdgExporterV2,
        _: v2::zxdg_exporter_v2::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}
impl Dispatch<v2::zxdg_importer_v2::ZxdgImporterV2, ()> for RegistryTestState {
    fn event(
        _: &mut Self,
        _: &v2::zxdg_importer_v2::ZxdgImporterV2,
        _: v2::zxdg_importer_v2::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}
impl Dispatch<v1::zxdg_importer_v1::ZxdgImporterV1, ()> for RegistryTestState {
    fn event(
        _: &mut Self,
        _: &v1::zxdg_importer_v1::ZxdgImporterV1,
        _: v1::zxdg_importer_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}
impl Dispatch<v2::zxdg_exported_v2::ZxdgExportedV2, Handle> for RegistryTestState {
    fn event(
        _: &mut Self,
        _: &v2::zxdg_exported_v2::ZxdgExportedV2,
        event: v2::zxdg_exported_v2::Event,
        handle: &Handle,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let v2::zxdg_exported_v2::Event::Handle { handle: value } = event {
            *handle.lock().unwrap() = Some(value);
        }
    }
}
impl Dispatch<v2::zxdg_imported_v2::ZxdgImportedV2, Flag> for RegistryTestState {
    fn event(
        _: &mut Self,
        _: &v2::zxdg_imported_v2::ZxdgImportedV2,
        event: v2::zxdg_imported_v2::Event,
        destroyed: &Flag,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if matches!(event, v2::zxdg_imported_v2::Event::Destroyed) {
            *destroyed.lock().unwrap() = true;
        }
    }
}
impl Dispatch<v1::zxdg_imported_v1::ZxdgImportedV1, Flag> for RegistryTestState {
    fn event(
        _: &mut Self,
        _: &v1::zxdg_imported_v1::ZxdgImportedV1,
        event: v1::zxdg_imported_v1::Event,
        destroyed: &Flag,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if matches!(event, v1::zxdg_imported_v1::Event::Destroyed) {
            *destroyed.lock().unwrap() = true;
        }
    }
}

struct Window {
    connection: Connection,
    queue: EventQueue<RegistryTestState>,
    state: RegistryTestState,
    globals: wayland_client::globals::GlobalList,
    surface: client_wl_surface::WlSurface,
    _keep: Vec<Box<dyn std::any::Any>>,
}

impl Window {
    fn map(socket_path: &PathBuf, commands: &Sender<ServerCommand>, size: usize) -> Self {
        let connection =
            Connection::from_socket(UnixStream::connect(socket_path).unwrap()).unwrap();
        let (globals, mut queue) = registry_queue_init::<RegistryTestState>(&connection).unwrap();
        let qh = queue.handle();
        let compositor: client_wl_compositor::WlCompositor = globals.bind(&qh, 1..=6, ()).unwrap();
        let wm_base: client_xdg_wm_base::XdgWmBase = globals.bind(&qh, 1..=6, ()).unwrap();
        let shm: client_wl_shm::WlShm = globals.bind(&qh, 1..=1, ()).unwrap();
        let surface = compositor.create_surface(&qh, ());
        let xdg_surface = wm_base.get_xdg_surface(&surface, &qh, ());
        let toplevel = xdg_surface.get_toplevel(&qh, ());
        let mut state = RegistryTestState::default();
        surface.commit();
        connection.flush().unwrap();
        queue.roundtrip(&mut state).unwrap();
        commit_test_buffered_surface(&surface, &shm, &qh, size, size).unwrap();
        connection.flush().unwrap();
        wait_for_server_commands(commands);
        queue.roundtrip(&mut state).unwrap();
        Self {
            connection,
            queue,
            state,
            globals,
            surface,
            _keep: vec![
                Box::new(xdg_surface),
                Box::new(toplevel),
                Box::new(compositor),
                Box::new(wm_base),
                Box::new(shm),
            ],
        }
    }

    fn sync(&mut self) {
        self.connection.flush().unwrap();
        self.queue.roundtrip(&mut self.state).unwrap();
    }
}

fn parents(commands: &Sender<ServerCommand>) -> Vec<(u32, Option<u32>)> {
    let (reply, receiver) = std::sync::mpsc::channel();
    commands
        .send(ServerCommand::CaptureToplevelParents(reply))
        .unwrap();
    receiver.recv_timeout(Duration::from_secs(1)).unwrap()
}

fn parent_links(commands: &Sender<ServerCommand>) -> usize {
    parents(commands)
        .iter()
        .filter(|(_, parent)| parent.is_some())
        .count()
}

#[test]
fn imported_handle_parents_another_clients_toplevel_until_withdrawn() {
    let socket_name = unique_socket_name();
    let server = OwnCompositorServer::bind(&socket_name).unwrap();
    let socket_path = runtime_socket_path(&socket_name);
    let (commands, server_thread) = spawn_controllable_test_server(server);

    let mut app = Window::map(&socket_path, &commands, 64);
    let mut portal = Window::map(&socket_path, &commands, 32);
    let app_qh = app.queue.handle();
    let portal_qh = portal.queue.handle();

    let exporter: v2::zxdg_exporter_v2::ZxdgExporterV2 =
        app.globals.bind(&app_qh, 1..=1, ()).unwrap();
    let handle = Handle::default();
    let exported = exporter.export_toplevel(&app.surface, &app_qh, handle.clone());
    app.sync();
    let handle_value = handle
        .lock()
        .unwrap()
        .clone()
        .expect("export sends a handle");
    assert_eq!(handle_value.len(), 32);

    // A GTK3 portal imports with v1.
    let importer: v1::zxdg_importer_v1::ZxdgImporterV1 =
        portal.globals.bind(&portal_qh, 1..=1, ()).unwrap();
    let destroyed = Flag::default();
    let imported = importer.import(handle_value.clone(), &portal_qh, destroyed.clone());
    imported.set_parent_of(&portal.surface);
    portal.sync();
    wait_for_server_commands(&commands);
    assert_eq!(
        parent_links(&commands),
        1,
        "portal dialog is a child of the app: {:?}",
        parents(&commands)
    );

    // Destroying the import drops the link.
    imported.destroy();
    portal.sync();
    wait_for_server_commands(&commands);
    assert_eq!(parent_links(&commands), 0);

    // An unknown handle is destroyed at once.
    let importer_v2: v2::zxdg_importer_v2::ZxdgImporterV2 =
        portal.globals.bind(&portal_qh, 1..=1, ()).unwrap();
    let bogus = Flag::default();
    let _bogus = importer_v2.import_toplevel("not-a-handle".to_owned(), &portal_qh, bogus.clone());
    portal.sync();
    assert!(*bogus.lock().unwrap());

    // Withdrawing the export tells live imports and drops their links.
    let destroyed_v2 = Flag::default();
    let imported_v2 = importer_v2.import_toplevel(handle_value, &portal_qh, destroyed_v2.clone());
    imported_v2.set_parent_of(&portal.surface);
    portal.sync();
    wait_for_server_commands(&commands);
    assert_eq!(parent_links(&commands), 1);
    exported.destroy();
    app.sync();
    wait_for_server_commands(&commands);
    portal.sync();
    assert!(*destroyed_v2.lock().unwrap());
    assert_eq!(parent_links(&commands), 0);

    let server = stop_controllable_test_server(commands, server_thread);
    assert_eq!(server.state.compliance_metrics.protocol_errors_total, 0);
}
