//! ext-session-lock-v1 protocol behaviour.

use super::*;
use crate::compositor::session_lock::SessionLockPhase;
use std::sync::{Arc, Mutex};
use wayland_protocols::ext::session_lock::v1::client::{
    ext_session_lock_manager_v1 as client_lock_manager,
    ext_session_lock_surface_v1 as client_lock_surface, ext_session_lock_v1 as client_lock,
};

#[derive(Debug, Default)]
struct LockLog {
    locked: bool,
    finished: bool,
    configures: Vec<(u32, u32, u32)>,
}

type SharedLog = Arc<Mutex<LockLog>>;

impl Dispatch<client_lock_manager::ExtSessionLockManagerV1, ()> for RegistryTestState {
    fn event(
        _: &mut Self,
        _: &client_lock_manager::ExtSessionLockManagerV1,
        _: client_lock_manager::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<client_lock::ExtSessionLockV1, SharedLog> for RegistryTestState {
    fn event(
        _: &mut Self,
        _: &client_lock::ExtSessionLockV1,
        event: client_lock::Event,
        log: &SharedLog,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let mut log = log.lock().unwrap();
        match event {
            client_lock::Event::Locked => log.locked = true,
            client_lock::Event::Finished => log.finished = true,
            _ => {}
        }
    }
}

impl Dispatch<client_lock_surface::ExtSessionLockSurfaceV1, SharedLog> for RegistryTestState {
    fn event(
        _: &mut Self,
        _: &client_lock_surface::ExtSessionLockSurfaceV1,
        event: client_lock_surface::Event,
        log: &SharedLog,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let client_lock_surface::Event::Configure {
            serial,
            width,
            height,
        } = event
        {
            log.lock().unwrap().configures.push((serial, width, height));
        }
    }
}

struct LockClient {
    connection: Connection,
    queue: EventQueue<RegistryTestState>,
    qh: QueueHandle<RegistryTestState>,
    state: RegistryTestState,
    compositor: client_wl_compositor::WlCompositor,
    shm: client_wl_shm::WlShm,
    output: client_wl_output::WlOutput,
    manager: client_lock_manager::ExtSessionLockManagerV1,
}

impl LockClient {
    fn connect(socket_path: &PathBuf) -> Self {
        let connection =
            Connection::from_socket(UnixStream::connect(socket_path).unwrap()).unwrap();
        let (globals, queue) = registry_queue_init::<RegistryTestState>(&connection).unwrap();
        let qh = queue.handle();
        let compositor = globals.bind(&qh, 1..=7, ()).unwrap();
        let shm = globals.bind(&qh, 1..=3, ()).unwrap();
        let output = globals.bind(&qh, 1..=4, ()).unwrap();
        let manager = globals.bind(&qh, 1..=1, ()).unwrap();
        Self {
            connection,
            queue,
            qh,
            state: RegistryTestState::default(),
            compositor,
            shm,
            output,
            manager,
        }
    }

    fn lock(&self) -> (client_lock::ExtSessionLockV1, SharedLog) {
        let log = SharedLog::default();
        let lock = self.manager.lock(&self.qh, log.clone());
        (lock, log)
    }

    fn roundtrip(&mut self) {
        self.connection.flush().unwrap();
        self.queue.roundtrip(&mut self.state).unwrap();
    }

    fn lock_surface(
        &self,
        lock: &client_lock::ExtSessionLockV1,
        log: &SharedLog,
    ) -> (
        client_wl_surface::WlSurface,
        client_lock_surface::ExtSessionLockSurfaceV1,
    ) {
        let surface = self.compositor.create_surface(&self.qh, ());
        let lock_surface = lock.get_lock_surface(&surface, &self.output, &self.qh, log.clone());
        (surface, lock_surface)
    }
}

fn wait_for_locked(
    client: &mut LockClient,
    commands: &Sender<ServerCommand>,
    log: &SharedLog,
) -> bool {
    for _ in 0..20 {
        commands.send(ServerCommand::PresentFrame).unwrap();
        client.roundtrip();
        if log.lock().unwrap().locked {
            return true;
        }
        thread::sleep(Duration::from_millis(5));
    }
    false
}

fn spawn_server() -> (
    Sender<ServerCommand>,
    JoinHandle<OwnCompositorServer>,
    PathBuf,
) {
    let socket_name = unique_socket_name();
    let server = OwnCompositorServer::bind_cpu_composition(&socket_name).unwrap();
    let socket_path = runtime_socket_path(&socket_name);
    let (commands, server_thread) = spawn_controllable_test_server(server);
    (commands, server_thread, socket_path)
}

fn map_lock_surface(
    client: &mut LockClient,
    lock: &client_lock::ExtSessionLockV1,
    log: &SharedLog,
) -> (
    client_wl_surface::WlSurface,
    client_lock_surface::ExtSessionLockSurfaceV1,
    TestShmBuffer,
) {
    let (surface, lock_surface) = client.lock_surface(lock, log);
    client.roundtrip();
    let (serial, width, height) = *log
        .lock()
        .unwrap()
        .configures
        .last()
        .expect("a lock surface is configured on creation");
    assert!(width > 0 && height > 0, "lock surfaces cover the output");
    lock_surface.ack_configure(serial);
    let buffer =
        TestShmBuffer::new(&client.shm, &client.qh, width as usize, height as usize).unwrap();
    buffer.attach(&surface, width as usize, height as usize);
    surface.commit();
    client.roundtrip();
    (surface, lock_surface, buffer)
}

#[test]
fn local_pending_lock_revokes_capture_and_rejects_an_untrusted_claim() {
    let socket_name = unique_socket_name();
    let mut server = OwnCompositorServer::bind_cpu_composition(&socket_name).unwrap();
    let socket_path = runtime_socket_path(&socket_name);
    let ticket = server.state.session_lock.capture_ticket();
    assert!(server.begin_local_session_lock());
    assert!(!ticket.is_current());
    assert!(server.session_content_hidden());
    assert!(!server.begin_local_session_lock());
    let (commands, server_thread) = spawn_controllable_test_server(server);
    let mut rival = LockClient::connect(&socket_path);
    let (lock, log) = rival.lock();
    rival.roundtrip();
    assert!(log.lock().unwrap().finished);
    assert!(!log.lock().unwrap().locked);
    lock.destroy();
    rival.roundtrip();
    let server = stop_controllable_test_server(commands, server_thread);
    assert_eq!(server.state.session_lock.phase(), SessionLockPhase::Pending);
    assert!(server.session_content_hidden());
}

#[test]
fn lock_sends_locked_after_a_presented_frame_and_unlocks() {
    let (commands, server_thread, socket_path) = spawn_server();
    let mut client = LockClient::connect(&socket_path);

    let (lock, log) = client.lock();
    client.roundtrip();
    let (_surface, lock_surface, buffer) = map_lock_surface(&mut client, &lock, &log);
    assert!(
        wait_for_locked(&mut client, &commands, &log),
        "locked must follow a presented frame"
    );
    assert!(!log.lock().unwrap().finished);

    lock_surface.destroy();
    lock.unlock_and_destroy();
    client.roundtrip();

    drop(buffer);
    let server = stop_controllable_test_server(commands, server_thread);
    assert_eq!(
        server.state.session_lock.phase(),
        SessionLockPhase::Unlocked
    );
    assert!(!server.state.session_lock.hides_content());
    assert_eq!(server.state.compliance_metrics.protocol_errors_total, 0);
}

#[test]
fn a_second_lock_while_locked_is_finished() {
    let (commands, server_thread, socket_path) = spawn_server();
    let mut owner = LockClient::connect(&socket_path);
    let mut rival = LockClient::connect(&socket_path);

    let (_lock, owner_log) = owner.lock();
    owner.roundtrip();
    let (_second, rival_log) = rival.lock();
    rival.roundtrip();

    assert!(rival_log.lock().unwrap().finished);
    assert!(!rival_log.lock().unwrap().locked);
    assert!(!owner_log.lock().unwrap().finished);

    let server = stop_controllable_test_server(commands, server_thread);
    assert_eq!(server.state.session_lock.phase(), SessionLockPhase::Locked);
}

#[test]
fn unlock_before_locked_is_an_invalid_unlock_error() {
    let (commands, server_thread, socket_path) = spawn_server();
    let client = LockClient::connect(&socket_path);

    let (lock, _log) = client.lock();
    lock.unlock_and_destroy();
    client.connection.flush().unwrap();

    assert!(client.connection.roundtrip().is_err());
    let error = client.connection.protocol_error().unwrap();
    assert_eq!(error.object_interface, "ext_session_lock_v1");
    assert_eq!(error.code, client_lock::Error::InvalidUnlock as u32);

    let server = stop_controllable_test_server(commands, server_thread);
    assert!(
        server.state.session_lock.hides_content(),
        "a lock client killed by a protocol error leaves the session locked"
    );
}

#[test]
fn committing_a_lock_surface_before_ack_is_an_error() {
    let (commands, server_thread, socket_path) = spawn_server();
    let mut client = LockClient::connect(&socket_path);

    let (lock, log) = client.lock();
    let (surface, _lock_surface) = client.lock_surface(&lock, &log);
    client.roundtrip();
    let buffer = TestShmBuffer::new(&client.shm, &client.qh, 8, 8).unwrap();
    buffer.attach(&surface, 8, 8);
    surface.commit();
    client.connection.flush().unwrap();

    assert!(client.connection.roundtrip().is_err());
    let error = client.connection.protocol_error().unwrap();
    assert_eq!(error.object_interface, "ext_session_lock_surface_v1");
    assert_eq!(
        error.code,
        client_lock_surface::Error::CommitBeforeFirstAck as u32
    );

    drop(buffer);
    let _ = stop_controllable_test_server(commands, server_thread);
}

#[test]
fn a_lock_surface_buffer_of_the_wrong_size_is_rejected() {
    let (commands, server_thread, socket_path) = spawn_server();
    let mut client = LockClient::connect(&socket_path);

    let (lock, log) = client.lock();
    let (surface, lock_surface) = client.lock_surface(&lock, &log);
    client.roundtrip();
    let (serial, _, _) = log.lock().unwrap().configures[0];
    lock_surface.ack_configure(serial);
    let buffer = TestShmBuffer::new(&client.shm, &client.qh, 8, 8).unwrap();
    buffer.attach(&surface, 8, 8);
    surface.commit();
    client.connection.flush().unwrap();

    assert!(client.connection.roundtrip().is_err());
    let error = client.connection.protocol_error().unwrap();
    assert_eq!(error.object_interface, "ext_session_lock_surface_v1");
    assert_eq!(
        error.code,
        client_lock_surface::Error::DimensionsMismatch as u32
    );

    drop(buffer);
    let _ = stop_controllable_test_server(commands, server_thread);
}

#[test]
fn two_lock_surfaces_for_one_output_are_a_duplicate_output_error() {
    let (commands, server_thread, socket_path) = spawn_server();
    let client = LockClient::connect(&socket_path);

    let (lock, log) = client.lock();
    let _first = client.lock_surface(&lock, &log);
    let _second = client.lock_surface(&lock, &log);
    client.connection.flush().unwrap();

    assert!(client.connection.roundtrip().is_err());
    let error = client.connection.protocol_error().unwrap();
    assert_eq!(error.object_interface, "ext_session_lock_v1");
    assert_eq!(error.code, client_lock::Error::DuplicateOutput as u32);

    let _ = stop_controllable_test_server(commands, server_thread);
}

#[test]
fn a_dead_lock_client_keeps_the_session_locked_until_a_new_client_unlocks() {
    let (commands, server_thread, socket_path) = spawn_server();
    let mut client = LockClient::connect(&socket_path);
    let (lock, log) = client.lock();
    client.roundtrip();
    let (_surface, _lock_surface, buffer) = map_lock_surface(&mut client, &lock, &log);
    assert!(wait_for_locked(&mut client, &commands, &log));
    drop(buffer);
    drop(client);

    let mut successor = LockClient::connect(&socket_path);
    for _ in 0..10 {
        successor.roundtrip();
    }
    let (lock, log) = successor.lock();
    successor.roundtrip();
    assert!(
        !log.lock().unwrap().finished,
        "an abandoned lock must accept a new lock client"
    );
    let (_surface, lock_surface, buffer) = map_lock_surface(&mut successor, &lock, &log);
    assert!(wait_for_locked(&mut successor, &commands, &log));
    lock_surface.destroy();
    lock.unlock_and_destroy();
    successor.roundtrip();

    drop(buffer);
    let server = stop_controllable_test_server(commands, server_thread);
    assert_eq!(
        server.state.session_lock.phase(),
        SessionLockPhase::Unlocked
    );
}

#[test]
fn a_dead_lock_client_leaves_the_session_abandoned() {
    let (commands, server_thread, socket_path) = spawn_server();
    let mut client = LockClient::connect(&socket_path);
    let (lock, log) = client.lock();
    client.roundtrip();
    let (_surface, _lock_surface, buffer) = map_lock_surface(&mut client, &lock, &log);
    assert!(wait_for_locked(&mut client, &commands, &log));
    drop(buffer);
    drop(client);

    let mut observer = LockClient::connect(&socket_path);
    for _ in 0..10 {
        observer.roundtrip();
    }
    let server = stop_controllable_test_server(commands, server_thread);
    assert_eq!(
        server.state.session_lock.phase(),
        SessionLockPhase::Abandoned
    );
    assert!(server.state.session_lock.hides_content());
}
