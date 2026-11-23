//! zwp_pointer_gestures_v1 forwarding.

use super::*;
use crate::compositor::PointerGestureEvent;
use std::sync::{Arc, Mutex};
use wayland_protocols::wp::pointer_gestures::zv1::client::{
    zwp_pointer_gesture_hold_v1 as client_hold, zwp_pointer_gesture_pinch_v1 as client_pinch,
    zwp_pointer_gesture_swipe_v1 as client_swipe, zwp_pointer_gestures_v1 as client_gestures,
};

#[derive(Debug, Clone, PartialEq)]
enum Seen {
    Begin { fingers: u32, surface: u32 },
    SwipeUpdate { dx: f64, dy: f64 },
    PinchUpdate { scale: f64, rotation: f64 },
    End { cancelled: bool },
}

type Log = Arc<Mutex<Vec<Seen>>>;

impl Dispatch<client_gestures::ZwpPointerGesturesV1, ()> for RegistryTestState {
    fn event(
        _: &mut Self,
        _: &client_gestures::ZwpPointerGesturesV1,
        _: client_gestures::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<client_swipe::ZwpPointerGestureSwipeV1, Log> for RegistryTestState {
    fn event(
        _: &mut Self,
        _: &client_swipe::ZwpPointerGestureSwipeV1,
        event: client_swipe::Event,
        log: &Log,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let seen = match event {
            client_swipe::Event::Begin {
                fingers, surface, ..
            } => Seen::Begin {
                fingers,
                surface: surface.id().protocol_id(),
            },
            client_swipe::Event::Update { dx, dy, .. } => Seen::SwipeUpdate { dx, dy },
            client_swipe::Event::End { cancelled, .. } => Seen::End {
                cancelled: cancelled != 0,
            },
            _ => return,
        };
        log.lock().unwrap().push(seen);
    }
}

impl Dispatch<client_pinch::ZwpPointerGesturePinchV1, Log> for RegistryTestState {
    fn event(
        _: &mut Self,
        _: &client_pinch::ZwpPointerGesturePinchV1,
        event: client_pinch::Event,
        log: &Log,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let seen = match event {
            client_pinch::Event::Begin {
                fingers, surface, ..
            } => Seen::Begin {
                fingers,
                surface: surface.id().protocol_id(),
            },
            client_pinch::Event::Update {
                scale, rotation, ..
            } => Seen::PinchUpdate { scale, rotation },
            client_pinch::Event::End { cancelled, .. } => Seen::End {
                cancelled: cancelled != 0,
            },
            _ => return,
        };
        log.lock().unwrap().push(seen);
    }
}

impl Dispatch<client_hold::ZwpPointerGestureHoldV1, Log> for RegistryTestState {
    fn event(
        _: &mut Self,
        _: &client_hold::ZwpPointerGestureHoldV1,
        event: client_hold::Event,
        log: &Log,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let seen = match event {
            client_hold::Event::Begin {
                fingers, surface, ..
            } => Seen::Begin {
                fingers,
                surface: surface.id().protocol_id(),
            },
            client_hold::Event::End { cancelled, .. } => Seen::End {
                cancelled: cancelled != 0,
            },
            _ => return,
        };
        log.lock().unwrap().push(seen);
    }
}

struct GestureClient {
    connection: Connection,
    queue: EventQueue<RegistryTestState>,
    state: RegistryTestState,
    surface_id: u32,
    swipe: Log,
    pinch: Log,
    hold: Log,
    _keep: Vec<Box<dyn std::any::Any>>,
}

impl GestureClient {
    /// A mapped toplevel under the pointer with swipe, pinch and hold objects.
    fn connect(socket_path: &PathBuf, commands: &Sender<ServerCommand>) -> Self {
        let connection =
            Connection::from_socket(UnixStream::connect(socket_path).unwrap()).unwrap();
        let (globals, mut queue) = registry_queue_init::<RegistryTestState>(&connection).unwrap();
        let qh = queue.handle();
        let compositor: client_wl_compositor::WlCompositor = globals.bind(&qh, 1..=6, ()).unwrap();
        let wm_base: client_xdg_wm_base::XdgWmBase = globals.bind(&qh, 1..=6, ()).unwrap();
        let shm: client_wl_shm::WlShm = globals.bind(&qh, 1..=1, ()).unwrap();
        let seat: client_wl_seat::WlSeat = globals.bind(&qh, 1..=7, ()).unwrap();
        let gestures: client_gestures::ZwpPointerGesturesV1 = globals.bind(&qh, 3..=3, ()).unwrap();
        let pointer = seat.get_pointer(&qh, ());
        let (swipe, pinch, hold) = (Log::default(), Log::default(), Log::default());
        let swipe_object = gestures.get_swipe_gesture(&pointer, &qh, swipe.clone());
        let pinch_object = gestures.get_pinch_gesture(&pointer, &qh, pinch.clone());
        let hold_object = gestures.get_hold_gesture(&pointer, &qh, hold.clone());
        let surface = compositor.create_surface(&qh, ());
        let xdg_surface = wm_base.get_xdg_surface(&surface, &qh, ());
        let toplevel = xdg_surface.get_toplevel(&qh, ());
        surface.commit();
        connection.flush().unwrap();
        let mut state = RegistryTestState::default();
        queue.roundtrip(&mut state).unwrap();
        commit_test_buffered_surface(&surface, &shm, &qh, 32, 32).unwrap();
        connection.flush().unwrap();
        wait_for_server_commands(commands);
        queue.roundtrip(&mut state).unwrap();
        commands
            .send(ServerCommand::PointerMotion {
                x: f64::from(render::FIRST_SURFACE_OFFSET.0) + 10.0,
                y: f64::from(render::FIRST_SURFACE_OFFSET.1) + 10.0,
            })
            .unwrap();
        wait_for_server_commands(commands);
        queue.roundtrip(&mut state).unwrap();
        let surface_id = surface.id().protocol_id();
        Self {
            connection,
            queue,
            state,
            surface_id,
            swipe,
            pinch,
            hold,
            _keep: vec![
                Box::new(pointer),
                Box::new(swipe_object),
                Box::new(pinch_object),
                Box::new(hold_object),
                Box::new(surface),
                Box::new(xdg_surface),
                Box::new(toplevel),
                Box::new(gestures),
            ],
        }
    }

    fn send(&mut self, commands: &Sender<ServerCommand>, events: &[PointerGestureEvent]) {
        for event in events {
            commands
                .send(ServerCommand::PointerGesture(*event))
                .unwrap();
        }
        wait_for_server_commands(commands);
        self.connection.flush().unwrap();
        self.queue.roundtrip(&mut self.state).unwrap();
    }
}

fn spawn_server() -> (
    Sender<ServerCommand>,
    JoinHandle<OwnCompositorServer>,
    PathBuf,
) {
    let socket_name = unique_socket_name();
    let server = OwnCompositorServer::bind(&socket_name).unwrap();
    let socket_path = runtime_socket_path(&socket_name);
    let (commands, server_thread) = spawn_controllable_test_server(server);
    (commands, server_thread, socket_path)
}

#[test]
fn swipe_pinch_and_hold_reach_the_surface_under_the_pointer() {
    let (commands, server_thread, socket_path) = spawn_server();
    let mut client = GestureClient::connect(&socket_path, &commands);
    let surface = client.surface_id;

    client.send(
        &commands,
        &[
            PointerGestureEvent::SwipeBegin {
                timestamp_usec: 1_000,
                fingers: 3,
            },
            PointerGestureEvent::SwipeUpdate {
                timestamp_usec: 2_000,
                dx: 4.5,
                dy: -2.0,
            },
            PointerGestureEvent::SwipeEnd {
                timestamp_usec: 3_000,
                cancelled: false,
            },
            PointerGestureEvent::PinchBegin {
                timestamp_usec: 4_000,
                fingers: 2,
            },
            PointerGestureEvent::PinchUpdate {
                timestamp_usec: 5_000,
                dx: 0.0,
                dy: 0.0,
                scale: 1.5,
                rotation: 10.0,
            },
            PointerGestureEvent::PinchEnd {
                timestamp_usec: 6_000,
                cancelled: true,
            },
            PointerGestureEvent::HoldBegin {
                timestamp_usec: 7_000,
                fingers: 1,
            },
            PointerGestureEvent::HoldEnd {
                timestamp_usec: 8_000,
                cancelled: false,
            },
        ],
    );

    assert_eq!(
        *client.swipe.lock().unwrap(),
        vec![
            Seen::Begin {
                fingers: 3,
                surface
            },
            Seen::SwipeUpdate { dx: 4.5, dy: -2.0 },
            Seen::End { cancelled: false },
        ]
    );
    assert_eq!(
        *client.pinch.lock().unwrap(),
        vec![
            Seen::Begin {
                fingers: 2,
                surface
            },
            Seen::PinchUpdate {
                scale: 1.5,
                rotation: 10.0
            },
            Seen::End { cancelled: true },
        ]
    );
    assert_eq!(
        *client.hold.lock().unwrap(),
        vec![
            Seen::Begin {
                fingers: 1,
                surface
            },
            Seen::End { cancelled: false },
        ]
    );

    let server = stop_controllable_test_server(commands, server_thread);
    assert_eq!(server.state.compliance_metrics.protocol_errors_total, 0);
}

#[test]
fn a_gesture_without_a_begin_target_is_dropped() {
    let (commands, server_thread, socket_path) = spawn_server();
    let mut client = GestureClient::connect(&socket_path, &commands);
    // Move the pointer off every surface before the gesture starts.
    commands
        .send(ServerCommand::PointerMotion {
            x: 5000.0,
            y: 5000.0,
        })
        .unwrap();
    client.send(
        &commands,
        &[
            PointerGestureEvent::SwipeBegin {
                timestamp_usec: 1_000,
                fingers: 4,
            },
            PointerGestureEvent::SwipeUpdate {
                timestamp_usec: 2_000,
                dx: 1.0,
                dy: 1.0,
            },
            PointerGestureEvent::SwipeEnd {
                timestamp_usec: 3_000,
                cancelled: false,
            },
            // An update with no gesture in progress is ignored.
            PointerGestureEvent::PinchUpdate {
                timestamp_usec: 4_000,
                dx: 0.0,
                dy: 0.0,
                scale: 2.0,
                rotation: 0.0,
            },
        ],
    );
    assert!(client.swipe.lock().unwrap().is_empty());
    assert!(client.pinch.lock().unwrap().is_empty());
    let _ = stop_controllable_test_server(commands, server_thread);
}
