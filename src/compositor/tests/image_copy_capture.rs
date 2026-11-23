//! ext-image-capture-source-v1 + ext-image-copy-capture-v1 behaviour.

use super::*;
use std::sync::{Arc, Mutex};
use wayland_protocols::ext::image_capture_source::v1::client::{
    ext_image_capture_source_v1 as client_source,
    ext_output_image_capture_source_manager_v1 as client_output_source_manager,
};
use wayland_protocols::ext::image_copy_capture::v1::client::{
    ext_image_copy_capture_cursor_session_v1 as client_cursor_session,
    ext_image_copy_capture_frame_v1 as client_frame,
    ext_image_copy_capture_manager_v1 as client_manager,
    ext_image_copy_capture_session_v1 as client_session,
};

#[derive(Debug, Default)]
struct SessionLog {
    buffer_size: Option<(u32, u32)>,
    shm_formats: Vec<u32>,
    done: usize,
    stopped: bool,
}

#[derive(Debug, Default)]
struct FrameLog {
    transform: bool,
    damage: Vec<(i32, i32, i32, i32)>,
    presentation_time: bool,
    ready: bool,
    failed: Option<u32>,
}

#[derive(Debug, Default)]
struct CursorLog {
    enter: usize,
    leave: usize,
    positions: Vec<(i32, i32)>,
}

type Shared<T> = Arc<Mutex<T>>;

macro_rules! noop_dispatch {
    ($proxy:ty) => {
        impl Dispatch<$proxy, ()> for RegistryTestState {
            fn event(
                _: &mut Self,
                _: &$proxy,
                _: <$proxy as Proxy>::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }
    };
}

noop_dispatch!(client_output_source_manager::ExtOutputImageCaptureSourceManagerV1);
noop_dispatch!(client_source::ExtImageCaptureSourceV1);
noop_dispatch!(client_manager::ExtImageCopyCaptureManagerV1);

impl Dispatch<client_session::ExtImageCopyCaptureSessionV1, Shared<SessionLog>>
    for RegistryTestState
{
    fn event(
        _: &mut Self,
        _: &client_session::ExtImageCopyCaptureSessionV1,
        event: client_session::Event,
        log: &Shared<SessionLog>,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let mut log = log.lock().unwrap();
        match event {
            client_session::Event::BufferSize { width, height } => {
                log.buffer_size = Some((width, height));
            }
            client_session::Event::ShmFormat { format } => {
                log.shm_formats.push(u32::from(format));
            }
            client_session::Event::Done => log.done += 1,
            client_session::Event::Stopped => log.stopped = true,
            _ => {}
        }
    }
}

impl Dispatch<client_frame::ExtImageCopyCaptureFrameV1, Shared<FrameLog>> for RegistryTestState {
    fn event(
        _: &mut Self,
        _: &client_frame::ExtImageCopyCaptureFrameV1,
        event: client_frame::Event,
        log: &Shared<FrameLog>,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let mut log = log.lock().unwrap();
        match event {
            client_frame::Event::Transform { .. } => log.transform = true,
            client_frame::Event::Damage {
                x,
                y,
                width,
                height,
            } => log.damage.push((x, y, width, height)),
            client_frame::Event::PresentationTime { .. } => log.presentation_time = true,
            client_frame::Event::Ready => log.ready = true,
            client_frame::Event::Failed { reason } => log.failed = Some(u32::from(reason)),
            _ => {}
        }
    }
}

impl Dispatch<client_cursor_session::ExtImageCopyCaptureCursorSessionV1, Shared<CursorLog>>
    for RegistryTestState
{
    fn event(
        _: &mut Self,
        _: &client_cursor_session::ExtImageCopyCaptureCursorSessionV1,
        event: client_cursor_session::Event,
        log: &Shared<CursorLog>,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let mut log = log.lock().unwrap();
        match event {
            client_cursor_session::Event::Enter => log.enter += 1,
            client_cursor_session::Event::Leave => log.leave += 1,
            client_cursor_session::Event::Position { x, y } => log.positions.push((x, y)),
            _ => {}
        }
    }
}

struct CaptureClient {
    connection: Connection,
    queue: EventQueue<RegistryTestState>,
    qh: QueueHandle<RegistryTestState>,
    state: RegistryTestState,
    globals: wayland_client::globals::GlobalList,
    manager: client_manager::ExtImageCopyCaptureManagerV1,
    source: client_source::ExtImageCaptureSourceV1,
}

impl CaptureClient {
    fn connect(socket_path: &PathBuf) -> Self {
        let connection =
            Connection::from_socket(UnixStream::connect(socket_path).unwrap()).unwrap();
        let (globals, queue) = registry_queue_init::<RegistryTestState>(&connection).unwrap();
        let qh = queue.handle();
        let output: client_wl_output::WlOutput = globals.bind(&qh, 1..=4, ()).unwrap();
        let sources: client_output_source_manager::ExtOutputImageCaptureSourceManagerV1 =
            globals.bind(&qh, 1..=1, ()).unwrap();
        let manager = globals.bind(&qh, 1..=1, ()).unwrap();
        let source = sources.create_source(&output, &qh, ());
        Self {
            connection,
            queue,
            qh,
            state: RegistryTestState::default(),
            globals,
            manager,
            source,
        }
    }

    fn roundtrip(&mut self) {
        self.connection.flush().unwrap();
        self.queue.roundtrip(&mut self.state).unwrap();
    }

    fn session(
        &mut self,
        paint_cursors: bool,
    ) -> (
        client_session::ExtImageCopyCaptureSessionV1,
        Shared<SessionLog>,
    ) {
        let log = Shared::<SessionLog>::default();
        let options = if paint_cursors {
            client_manager::Options::PaintCursors
        } else {
            client_manager::Options::empty()
        };
        let session = self
            .manager
            .create_session(&self.source, options, &self.qh, log.clone());
        self.roundtrip();
        (session, log)
    }

    fn frame(
        &self,
        session: &client_session::ExtImageCopyCaptureSessionV1,
    ) -> (client_frame::ExtImageCopyCaptureFrameV1, Shared<FrameLog>) {
        let log = Shared::<FrameLog>::default();
        let frame = session.create_frame(&self.qh, log.clone());
        (frame, log)
    }

    fn dmabuf_buffer(&self, width: u32, height: u32) -> client_wl_buffer::WlBuffer {
        let dmabuf: client_zwp_linux_dmabuf_v1::ZwpLinuxDmabufV1 =
            self.globals.bind(&self.qh, 3..=4, ()).unwrap();
        let pixels = vec![0_u32; (width * height) as usize];
        let file = create_test_shm_file(&pixels).unwrap();
        let params = dmabuf.create_params(&self.qh, ());
        params.add(file.as_fd(), 0, 0, width * 4, 0, 0);
        params.create_immed(
            width as i32,
            height as i32,
            DrmFormat::XRGB8888_FOURCC,
            client_zwp_linux_buffer_params_v1::Flags::empty(),
            &self.qh,
            (),
        )
    }

    fn expect_error(&self, interface: &str, code: u32) {
        self.connection.flush().unwrap();
        assert!(self.connection.roundtrip().is_err());
        let error = self.connection.protocol_error().unwrap();
        assert_eq!(error.object_interface, interface);
        assert_eq!(error.code, code);
    }
}

fn gpu_screencopy_state(commands: &Sender<ServerCommand>) -> (bool, bool) {
    let (reply, receiver) = mpsc::channel();
    commands
        .send(ServerCommand::CapturePendingGpuScreencopy(reply))
        .unwrap();
    wait_for_server_commands(commands);
    receiver.recv_timeout(Duration::from_secs(1)).unwrap()
}

fn settle_gpu_screencopies(commands: &Sender<ServerCommand>, deliver: bool) -> usize {
    let (reply, receiver) = mpsc::channel();
    commands
        .send(ServerCommand::SettleGpuScreencopies { deliver, reply })
        .unwrap();
    wait_for_server_commands(commands);
    receiver.recv_timeout(Duration::from_secs(1)).unwrap()
}

fn spawn_gpu_server() -> (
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
fn session_advertises_buffer_constraints_then_done() {
    let (commands, server_thread, socket_path) = spawn_gpu_server();
    let mut client = CaptureClient::connect(&socket_path);
    let (_session, log) = client.session(false);

    let log = log.lock().unwrap();
    let (width, height) = log.buffer_size.expect("buffer_size is mandatory");
    assert!(width > 0 && height > 0);
    assert!(
        log.shm_formats
            .contains(&(client_wl_shm::Format::Xrgb8888 as u32))
    );
    assert_eq!(log.done, 1);
    assert!(!log.stopped);

    let server = stop_controllable_test_server(commands, server_thread);
    assert_eq!(server.state.compliance_metrics.protocol_errors_total, 0);
}

#[test]
fn dmabuf_capture_is_a_gpu_copy_and_reports_metadata_then_ready() {
    let (commands, server_thread, socket_path) = spawn_gpu_server();
    let mut client = CaptureClient::connect(&socket_path);
    let (session, session_log) = client.session(false);
    let (width, height) = session_log.lock().unwrap().buffer_size.unwrap();

    let buffer = client.dmabuf_buffer(width, height);
    let (frame, log) = client.frame(&session);
    frame.attach_buffer(&buffer);
    frame.damage_buffer(0, 0, width as i32, height as i32);
    frame.capture();
    client.roundtrip();
    wait_for_server_commands(&commands);

    assert_eq!(gpu_screencopy_state(&commands), (false, true));
    assert_eq!(settle_gpu_screencopies(&commands, true), 1);
    client.roundtrip();
    {
        let log = log.lock().unwrap();
        assert!(log.ready && log.transform && log.presentation_time);
        assert_eq!(log.damage, vec![(0, 0, width as i32, height as i32)]);
        assert_eq!(log.failed, None);
    }

    // The next frame of the session waits for damage.
    frame.destroy();
    let (second, second_log) = client.frame(&session);
    second.attach_buffer(&buffer);
    second.capture();
    client.roundtrip();
    assert_eq!(gpu_screencopy_state(&commands), (false, false));
    assert!(!second_log.lock().unwrap().ready);

    let server = stop_controllable_test_server(commands, server_thread);
    assert_eq!(server.state.compliance_metrics.protocol_errors_total, 0);
}

#[test]
fn a_buffer_off_the_constraints_fails_with_buffer_constraints() {
    let (commands, server_thread, socket_path) = spawn_gpu_server();
    let mut client = CaptureClient::connect(&socket_path);
    let (session, _) = client.session(false);
    let buffer = client.dmabuf_buffer(2, 2);
    let (frame, log) = client.frame(&session);
    frame.attach_buffer(&buffer);
    frame.capture();
    client.roundtrip();

    assert_eq!(
        log.lock().unwrap().failed,
        Some(client_frame::FailureReason::BufferConstraints as u32)
    );
    assert_eq!(gpu_screencopy_state(&commands), (false, false));
    let _ = stop_controllable_test_server(commands, server_thread);
}

#[test]
fn capture_without_a_buffer_is_a_no_buffer_error() {
    let (commands, server_thread, socket_path) = spawn_gpu_server();
    let mut client = CaptureClient::connect(&socket_path);
    let (session, _) = client.session(false);
    let (frame, _) = client.frame(&session);
    frame.capture();
    client.expect_error(
        "ext_image_copy_capture_frame_v1",
        client_frame::Error::NoBuffer as u32,
    );
    let _ = stop_controllable_test_server(commands, server_thread);
}

#[test]
fn capturing_twice_is_an_already_captured_error() {
    let (commands, server_thread, socket_path) = spawn_gpu_server();
    let mut client = CaptureClient::connect(&socket_path);
    let (session, _) = client.session(false);
    let buffer = client.dmabuf_buffer(2, 2);
    let (frame, _) = client.frame(&session);
    frame.attach_buffer(&buffer);
    frame.capture();
    frame.capture();
    client.expect_error(
        "ext_image_copy_capture_frame_v1",
        client_frame::Error::AlreadyCaptured as u32,
    );
    let _ = stop_controllable_test_server(commands, server_thread);
}

#[test]
fn negative_damage_is_an_invalid_buffer_damage_error() {
    let (commands, server_thread, socket_path) = spawn_gpu_server();
    let mut client = CaptureClient::connect(&socket_path);
    let (session, _) = client.session(false);
    let (frame, _) = client.frame(&session);
    frame.damage_buffer(-1, 0, 4, 4);
    client.expect_error(
        "ext_image_copy_capture_frame_v1",
        client_frame::Error::InvalidBufferDamage as u32,
    );
    let _ = stop_controllable_test_server(commands, server_thread);
}

#[test]
fn a_second_live_frame_is_a_duplicate_frame_error() {
    let (commands, server_thread, socket_path) = spawn_gpu_server();
    let mut client = CaptureClient::connect(&socket_path);
    let (session, _) = client.session(false);
    let _first = client.frame(&session);
    let _second = client.frame(&session);
    client.expect_error(
        "ext_image_copy_capture_session_v1",
        client_session::Error::DuplicateFrame as u32,
    );
    let _ = stop_controllable_test_server(commands, server_thread);
}

#[test]
fn withdrawing_the_output_stops_the_session_and_its_pending_frame() {
    let (commands, server_thread, socket_path) = spawn_gpu_server();
    let mut client = CaptureClient::connect(&socket_path);
    let (session, session_log) = client.session(false);
    let (width, height) = session_log.lock().unwrap().buffer_size.unwrap();
    let buffer = client.dmabuf_buffer(width, height);
    let (frame, log) = client.frame(&session);
    frame.attach_buffer(&buffer);
    frame.capture();
    client.roundtrip();
    assert_eq!(gpu_screencopy_state(&commands), (false, true));

    commands.send(ServerCommand::WithdrawLogicalOutput).unwrap();
    wait_for_server_commands(&commands);
    client.roundtrip();

    assert!(session_log.lock().unwrap().stopped);
    assert_eq!(
        log.lock().unwrap().failed,
        Some(client_frame::FailureReason::Stopped as u32)
    );
    let _ = stop_controllable_test_server(commands, server_thread);
}

#[test]
fn cursor_session_reports_position_and_stops_its_image_session() {
    let (commands, server_thread, socket_path) = spawn_gpu_server();
    let mut client = CaptureClient::connect(&socket_path);
    let seat: client_wl_seat::WlSeat = client.globals.bind(&client.qh, 1..=7, ()).unwrap();
    let pointer = seat.get_pointer(&client.qh, ());
    let cursor_log = Shared::<CursorLog>::default();
    let cursor = client.manager.create_pointer_cursor_session(
        &client.source,
        &pointer,
        &client.qh,
        cursor_log.clone(),
    );
    let image_log = Shared::<SessionLog>::default();
    let _image = cursor.get_capture_session(&client.qh, image_log.clone());
    client.roundtrip();

    commands
        .send(ServerCommand::PointerMotion { x: 10.0, y: 20.0 })
        .unwrap();
    wait_for_server_commands(&commands);
    client.roundtrip();

    {
        let log = cursor_log.lock().unwrap();
        assert_eq!(log.enter, 1);
        assert_eq!(log.leave, 0);
        assert!(!log.positions.is_empty());
    }
    assert!(image_log.lock().unwrap().stopped);

    let _again = cursor.get_capture_session(&client.qh, Shared::<SessionLog>::default());
    client.expect_error(
        "ext_image_copy_capture_cursor_session_v1",
        client_cursor_session::Error::DuplicateSession as u32,
    );
    let _ = stop_controllable_test_server(commands, server_thread);
}
