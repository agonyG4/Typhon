//! ext-foreign-toplevel-list-v1 and toplevel image capture sources.

use super::*;
use std::sync::{Arc, Mutex};
use wayland_protocols::ext::foreign_toplevel_list::v1::client::{
    ext_foreign_toplevel_handle_v1 as client_handle, ext_foreign_toplevel_list_v1 as client_list,
};
use wayland_protocols::ext::image_capture_source::v1::client::ext_foreign_toplevel_image_capture_source_manager_v1 as client_toplevel_sources;
use wayland_protocols::ext::image_copy_capture::v1::client::{
    ext_image_copy_capture_frame_v1 as client_frame,
    ext_image_copy_capture_manager_v1 as client_manager,
    ext_image_copy_capture_session_v1 as client_session,
};

#[derive(Debug, Default)]
struct HandleLog {
    title: Option<String>,
    app_id: Option<String>,
    identifier: Option<String>,
    done: usize,
    closed: bool,
}

#[derive(Debug, Default)]
struct ListLog {
    finished: bool,
}

#[derive(Debug, Default)]
struct SessionLog {
    buffer_size: Option<(u32, u32)>,
    dmabuf_formats: usize,
    done: usize,
    stopped: bool,
}

#[derive(Debug, Default)]
struct FrameLog {
    ready: bool,
    failed: Option<u32>,
}

type Shared<T> = Arc<Mutex<T>>;

impl Dispatch<client_list::ExtForeignToplevelListV1, Shared<ListLog>> for RegistryTestState {
    fn event(
        _: &mut Self,
        _: &client_list::ExtForeignToplevelListV1,
        event: client_list::Event,
        log: &Shared<ListLog>,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let client_list::Event::Finished = event {
            log.lock().unwrap().finished = true;
        }
    }

    wayland_client::event_created_child!(RegistryTestState, client_list::ExtForeignToplevelListV1, [
        client_list::EVT_TOPLEVEL_OPCODE => (client_handle::ExtForeignToplevelHandleV1, Shared::<HandleLog>::default()),
    ]);
}

impl Dispatch<client_handle::ExtForeignToplevelHandleV1, Shared<HandleLog>> for RegistryTestState {
    fn event(
        state: &mut Self,
        handle: &client_handle::ExtForeignToplevelHandleV1,
        event: client_handle::Event,
        log: &Shared<HandleLog>,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if !state
            .ext_toplevel_handles
            .iter()
            .any(|(id, _)| *id == handle.id())
        {
            state.ext_toplevel_handles.push((
                handle.id(),
                log.clone() as Arc<dyn std::any::Any + Send + Sync>,
            ));
        }
        let mut log = log.lock().unwrap();
        match event {
            client_handle::Event::Title { title } => log.title = Some(title),
            client_handle::Event::AppId { app_id } => log.app_id = Some(app_id),
            client_handle::Event::Identifier { identifier } => log.identifier = Some(identifier),
            client_handle::Event::Done => log.done += 1,
            client_handle::Event::Closed => log.closed = true,
            _ => {}
        }
    }
}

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

noop_dispatch!(client_toplevel_sources::ExtForeignToplevelImageCaptureSourceManagerV1);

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
            client_session::Event::DmabufFormat { .. } => log.dmabuf_formats += 1,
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
            client_frame::Event::Ready => log.ready = true,
            client_frame::Event::Failed { reason } => log.failed = Some(u32::from(reason)),
            _ => {}
        }
    }
}

struct Client {
    connection: Connection,
    queue: EventQueue<RegistryTestState>,
    qh: QueueHandle<RegistryTestState>,
    state: RegistryTestState,
    globals: wayland_client::globals::GlobalList,
}

impl Client {
    fn connect(socket_path: &PathBuf) -> Self {
        let connection =
            Connection::from_socket(UnixStream::connect(socket_path).unwrap()).unwrap();
        let (globals, queue) = registry_queue_init::<RegistryTestState>(&connection).unwrap();
        let qh = queue.handle();
        Self {
            connection,
            queue,
            qh,
            state: RegistryTestState::default(),
            globals,
        }
    }

    fn roundtrips(&mut self, count: usize) {
        for _ in 0..count {
            self.connection.flush().unwrap();
            self.queue.roundtrip(&mut self.state).unwrap();
            thread::sleep(Duration::from_millis(3));
        }
    }
}

/// A mapped xdg toplevel kept alive by its own connection.
struct Window {
    client: Client,
    toplevel: client_xdg_toplevel::XdgToplevel,
    _surface: client_wl_surface::WlSurface,
    _buffer: TestShmBuffer,
}

impl Window {
    fn map(socket_path: &PathBuf, title: &str) -> Self {
        let mut client = Client::connect(socket_path);
        let compositor: client_wl_compositor::WlCompositor =
            client.globals.bind(&client.qh, 1..=6, ()).unwrap();
        let wm_base: client_xdg_wm_base::XdgWmBase =
            client.globals.bind(&client.qh, 1..=6, ()).unwrap();
        let shm: client_wl_shm::WlShm = client.globals.bind(&client.qh, 1..=1, ()).unwrap();
        let surface = compositor.create_surface(&client.qh, ());
        let xdg_surface = wm_base.get_xdg_surface(&surface, &client.qh, ());
        let toplevel = xdg_surface.get_toplevel(&client.qh, ());
        toplevel.set_title(title.to_string());
        toplevel.set_app_id("typhon.ext-toplevel-test".to_string());
        surface.commit();
        client.roundtrips(2);
        let buffer = TestShmBuffer::new(&shm, &client.qh, 64, 48).unwrap();
        buffer.attach(&surface, 64, 48);
        surface.commit();
        client.roundtrips(3);
        Self {
            client,
            toplevel,
            _surface: surface,
            _buffer: buffer,
        }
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

fn bind_list(client: &mut Client) -> (client_list::ExtForeignToplevelListV1, Shared<ListLog>) {
    let log = Shared::<ListLog>::default();
    let list: client_list::ExtForeignToplevelListV1 =
        client.globals.bind(&client.qh, 1..=1, log.clone()).unwrap();
    client.roundtrips(3);
    (list, log)
}

/// Every handle the client received, with its log.
fn handle_logs(
    client: &Client,
) -> Vec<(client_handle::ExtForeignToplevelHandleV1, Shared<HandleLog>)> {
    client
        .state
        .ext_toplevel_handles
        .iter()
        .filter_map(|(id, log)| {
            let log = log.clone().downcast::<Mutex<HandleLog>>().ok()?;
            let handle =
                client_handle::ExtForeignToplevelHandleV1::from_id(&client.connection, id.clone())
                    .ok()?;
            Some((handle, log))
        })
        .collect()
}

fn titled(
    client: &Client,
    title: &str,
) -> (client_handle::ExtForeignToplevelHandleV1, Shared<HandleLog>) {
    handle_logs(client)
        .into_iter()
        .find(|(_, log)| log.lock().unwrap().title.as_deref() == Some(title))
        .unwrap_or_else(|| panic!("toplevel {title:?} is listed"))
}

#[test]
fn list_announces_toplevels_with_identifier_title_and_app_id() {
    let (commands, server_thread, socket_path) = spawn_server();
    let window = Window::map(&socket_path, "first window");
    let mut observer = Client::connect(&socket_path);
    let (_list, _log) = bind_list(&mut observer);

    let first = titled(&observer, "first window");
    {
        let log = first.1.lock().unwrap();
        assert_eq!(log.app_id.as_deref(), Some("typhon.ext-toplevel-test"));
        assert!(log.identifier.as_deref().is_some_and(|id| !id.is_empty()));
        assert!(log.done >= 1);
    }

    window.toplevel.set_title("renamed".to_string());
    let mut window = window;
    window.client.roundtrips(2);
    observer.roundtrips(4);
    assert_eq!(first.1.lock().unwrap().title.as_deref(), Some("renamed"));

    drop(window);
    observer.roundtrips(6);
    assert!(first.1.lock().unwrap().closed);

    let server = stop_controllable_test_server(commands, server_thread);
    assert_eq!(server.state.compliance_metrics.protocol_errors_total, 0);
}

#[test]
fn identifiers_are_unique_per_toplevel_and_shared_across_clients() {
    let (commands, server_thread, socket_path) = spawn_server();
    let _a = Window::map(&socket_path, "a");
    let _b = Window::map(&socket_path, "b");
    let mut first = Client::connect(&socket_path);
    let mut second = Client::connect(&socket_path);
    let _l1 = bind_list(&mut first);
    let _l2 = bind_list(&mut second);

    let ids = |client: &Client| {
        let mut ids: Vec<(String, String)> = handle_logs(client)
            .iter()
            .filter_map(|(_, log)| {
                let log = log.lock().unwrap();
                Some((log.title.clone()?, log.identifier.clone()?))
            })
            .collect();
        ids.sort();
        ids
    };
    let first_ids = ids(&first);
    assert_eq!(first_ids.len(), 2);
    assert_ne!(first_ids[0].1, first_ids[1].1);
    assert_eq!(first_ids, ids(&second));

    let _ = stop_controllable_test_server(commands, server_thread);
}

#[test]
fn stop_sends_finished() {
    let (commands, server_thread, socket_path) = spawn_server();
    let mut client = Client::connect(&socket_path);
    let (list, log) = bind_list(&mut client);
    list.stop();
    client.roundtrips(2);
    assert!(log.lock().unwrap().finished);
    let _ = stop_controllable_test_server(commands, server_thread);
}

#[test]
fn toplevel_capture_session_advertises_the_window_size_and_shm_only() {
    exercise_toplevel_capture_buffers(false);
}

#[test]
fn toplevel_capture_dmabuf_is_routed_to_isolated_capture_not_output_blit() {
    exercise_toplevel_capture_buffers(true);
}

fn exercise_toplevel_capture_buffers(gpu: bool) {
    let socket_name = unique_socket_name();
    let mut server = OwnCompositorServer::bind(&socket_name).unwrap();
    if gpu {
        server.set_window_capture_dmabuf_formats(vec![
            crate::compositor::gpu_protocol_capabilities::GpuFormat::new(
                DrmFormat::XRGB8888_FOURCC, 0),
        ]);
    }
    let socket_path = runtime_socket_path(&socket_name);
    let (commands, server_thread) = spawn_controllable_test_server(server);
    let window = Window::map(&socket_path, "captured");
    let mut client = Client::connect(&socket_path);
    let _list = bind_list(&mut client);
    let handle = titled(&client, "captured").0;
    let sources: client_toplevel_sources::ExtForeignToplevelImageCaptureSourceManagerV1 =
        client.globals.bind(&client.qh, 1..=1, ()).unwrap();
    let manager: client_manager::ExtImageCopyCaptureManagerV1 =
        client.globals.bind(&client.qh, 1..=1, ()).unwrap();
    let source = sources.create_source(&handle, &client.qh, ());
    let session_log = Shared::<SessionLog>::default();
    let session = manager.create_session(
        &source,
        client_manager::Options::empty(),
        &client.qh,
        session_log.clone(),
    );
    client.roundtrips(3);
    {
        let log = session_log.lock().unwrap();
        let (width, height) = log.buffer_size.expect("constraints for a mapped window");
        assert!(width > 0 && height > 0);
        assert_eq!(log.dmabuf_formats, usize::from(gpu));
        assert_eq!(log.done, 1);
    }

    // Only a qualified backend permits a DMA-BUF of the advertised format.
    let (width, height) = session_log.lock().unwrap().buffer_size.unwrap();
    let dmabuf: client_zwp_linux_dmabuf_v1::ZwpLinuxDmabufV1 =
        client.globals.bind(&client.qh, 3..=4, ()).unwrap();
    let pixels = vec![0_u32; (width * height) as usize];
    let file = create_test_shm_file(&pixels).unwrap();
    let params = dmabuf.create_params(&client.qh, ());
    params.add(file.as_fd(), 0, 0, width * 4, 0, 0);
    let buffer = params.create_immed(
        width as i32,
        height as i32,
        DrmFormat::XRGB8888_FOURCC,
        client_zwp_linux_buffer_params_v1::Flags::empty(),
        &client.qh,
        (),
    );
    let frame_log = Shared::<FrameLog>::default();
    let frame = session.create_frame(&client.qh, frame_log.clone());
    frame.attach_buffer(&buffer);
    frame.capture();
    client.roundtrips(2);
    assert_eq!(
        frame_log.lock().unwrap().failed,
        (!gpu).then_some(client_frame::FailureReason::BufferConstraints as u32)
    );
    if gpu {
        let (reply, receiver) = mpsc::channel();
        commands.send(ServerCommand::CapturePendingGpuScreencopy(reply)).unwrap();
        assert_eq!(receiver.recv_timeout(Duration::from_secs(1)).unwrap(), (true, false),
            "window capture must never enter the output framebuffer blit queue");
    }

    // A wl_shm buffer of the window size is queued for the re-render path.
    frame.destroy();
    let shm: client_wl_shm::WlShm = client.globals.bind(&client.qh, 1..=1, ()).unwrap();
    let shm_buffer = TestShmBuffer::new(&shm, &client.qh, width as usize, height as usize).unwrap();
    let shm_log = Shared::<FrameLog>::default();
    let shm_frame = session.create_frame(&client.qh, shm_log.clone());
    shm_frame.attach_buffer(shm_buffer.wl_buffer());
    shm_frame.capture();
    client.roundtrips(2);
    assert_eq!(shm_log.lock().unwrap().failed, None);
    let (reply, receiver) = mpsc::channel();
    commands
        .send(ServerCommand::CapturePendingAstreaScreenCapture(reply))
        .unwrap();
    wait_for_server_commands(&commands);
    assert!(receiver.recv_timeout(Duration::from_secs(1)).unwrap());

    // Closing the window stops the session.
    drop(window);
    for _ in 0..10 {
        client.roundtrips(1);
        if session_log.lock().unwrap().stopped {
            break;
        }
    }
    assert!(session_log.lock().unwrap().stopped);

    let server = stop_controllable_test_server(commands, server_thread);
    assert_eq!(server.state.compliance_metrics.protocol_errors_total, 0);
}
