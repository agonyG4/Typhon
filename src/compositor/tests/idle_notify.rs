//! ext-idle-notify-v1 protocol behaviour.

use super::*;
use std::sync::{Arc, Mutex};
use wayland_client::globals::GlobalList;
use wayland_protocols::ext::idle_notify::v1::client::{
    ext_idle_notification_v1 as client_idle_notification,
    ext_idle_notifier_v1 as client_idle_notifier,
};

#[derive(Debug, Default, Clone, PartialEq, Eq)]
enum IdleEvent {
    #[default]
    Idled,
    Resumed,
}

type EventLog = Arc<Mutex<Vec<IdleEvent>>>;

impl Dispatch<client_idle_notifier::ExtIdleNotifierV1, ()> for RegistryTestState {
    fn event(
        _: &mut Self,
        _: &client_idle_notifier::ExtIdleNotifierV1,
        _: client_idle_notifier::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<client_idle_notification::ExtIdleNotificationV1, EventLog> for RegistryTestState {
    fn event(
        _: &mut Self,
        _: &client_idle_notification::ExtIdleNotificationV1,
        event: client_idle_notification::Event,
        log: &EventLog,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let event = match event {
            client_idle_notification::Event::Idled => IdleEvent::Idled,
            client_idle_notification::Event::Resumed => IdleEvent::Resumed,
            _ => return,
        };
        log.lock().unwrap().push(event);
    }
}

struct IdleClient {
    connection: Connection,
    queue: EventQueue<RegistryTestState>,
    qh: QueueHandle<RegistryTestState>,
    state: RegistryTestState,
    globals: GlobalList,
    seat: client_wl_seat::WlSeat,
    notifier: client_idle_notifier::ExtIdleNotifierV1,
}

impl IdleClient {
    fn connect(socket_path: &PathBuf) -> Self {
        let connection =
            Connection::from_socket(UnixStream::connect(socket_path).unwrap()).unwrap();
        let (globals, queue) = registry_queue_init::<RegistryTestState>(&connection).unwrap();
        let qh = queue.handle();
        let seat = globals.bind(&qh, 1..=1, ()).unwrap();
        let notifier = globals.bind(&qh, 2..=2, ()).unwrap();
        Self {
            connection,
            queue,
            qh,
            state: RegistryTestState::default(),
            globals,
            seat,
            notifier,
        }
    }

    fn roundtrips(&mut self, count: usize) {
        for _ in 0..count {
            self.connection.flush().unwrap();
            self.queue.roundtrip(&mut self.state).unwrap();
            thread::sleep(Duration::from_millis(3));
        }
    }

    fn notification(
        &self,
        timeout_ms: u32,
        input_only: bool,
    ) -> (client_idle_notification::ExtIdleNotificationV1, EventLog) {
        let log = EventLog::default();
        let notification = if input_only {
            self.notifier
                .get_input_idle_notification(timeout_ms, &self.seat, &self.qh, log.clone())
        } else {
            self.notifier
                .get_idle_notification(timeout_ms, &self.seat, &self.qh, log.clone())
        };
        (notification, log)
    }
}

fn events(log: &EventLog) -> Vec<IdleEvent> {
    log.lock().unwrap().clone()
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

#[test]
fn zero_timeout_goes_idle_and_resumes_on_activity() {
    let (commands, server_thread, socket_path) = spawn_server();
    let mut client = IdleClient::connect(&socket_path);
    let (_notification, log) = client.notification(0, false);
    client.roundtrips(4);
    assert_eq!(events(&log), vec![IdleEvent::Idled]);

    commands.send(ServerCommand::NotifyUserActivity).unwrap();
    client.roundtrips(4);
    let seen = events(&log);
    assert_eq!(seen[..2], [IdleEvent::Idled, IdleEvent::Resumed]);
    // A zero timeout goes idle again as soon as activity stops.
    assert!(seen.len() <= 3);

    let server = stop_controllable_test_server(commands, server_thread);
    assert_eq!(server.state.compliance_metrics.protocol_errors_total, 0);
}

#[test]
fn timeout_waits_for_the_requested_duration() {
    let (commands, server_thread, socket_path) = spawn_server();
    let mut client = IdleClient::connect(&socket_path);
    let (_long, long_log) = client.notification(60_000, false);
    let (_short, short_log) = client.notification(80, true);
    client.roundtrips(2);
    assert!(
        events(&short_log).is_empty(),
        "the timer starts at creation"
    );

    thread::sleep(Duration::from_millis(120));
    client.roundtrips(3);
    assert_eq!(events(&short_log), vec![IdleEvent::Idled]);
    assert!(events(&long_log).is_empty());

    let _ = stop_controllable_test_server(commands, server_thread);
}

#[test]
fn idle_inhibitor_holds_regular_notifications_but_not_input_ones() {
    let socket_name = unique_socket_name();
    let capabilities = InputProtocolCapabilities {
        idle_inhibit: true,
        ..InputProtocolCapabilities::desktop_baseline()
    };
    let server =
        OwnCompositorServer::bind_with_input_capabilities(&socket_name, capabilities).unwrap();
    let socket_path = runtime_socket_path(&socket_name);
    let (commands, server_thread) = spawn_controllable_test_server(server);
    let mut client = IdleClient::connect(&socket_path);
    let compositor: client_wl_compositor::WlCompositor =
        client.globals.bind(&client.qh, 1..=6, ()).unwrap();
    let shm: client_wl_shm::WlShm = client.globals.bind(&client.qh, 1..=1, ()).unwrap();
    let inhibit_manager: client_zwp_idle_inhibit_manager_v1::ZwpIdleInhibitManagerV1 =
        client.globals.bind(&client.qh, 1..=1, ()).unwrap();
    let surface = compositor.create_surface(&client.qh, ());
    let _buffer = attach_test_buffered_surface(&surface, &shm, &client.qh, 2, 2).unwrap();
    let inhibitor = inhibit_manager.create_inhibitor(&surface, &client.qh, ());
    surface.commit();
    client.roundtrips(2);

    let (_regular, regular_log) = client.notification(0, false);
    let (_input, input_log) = client.notification(0, true);
    client.roundtrips(4);
    assert!(
        events(&regular_log).is_empty(),
        "an effective idle inhibitor keeps get_idle_notification objects active"
    );
    assert_eq!(events(&input_log), vec![IdleEvent::Idled]);

    inhibitor.destroy();
    client.roundtrips(4);
    assert_eq!(events(&regular_log), vec![IdleEvent::Idled]);

    let server = stop_controllable_test_server(commands, server_thread);
    assert_eq!(server.state.compliance_metrics.protocol_errors_total, 0);
}

#[test]
fn destroyed_notifications_stop_receiving_events() {
    let (commands, server_thread, socket_path) = spawn_server();
    let mut client = IdleClient::connect(&socket_path);
    let (notification, log) = client.notification(50, false);
    notification.destroy();
    client.roundtrips(2);
    thread::sleep(Duration::from_millis(80));
    client.roundtrips(3);
    assert!(events(&log).is_empty());

    let server = stop_controllable_test_server(commands, server_thread);
    assert!(server.state.idle_notify.is_empty());
}
