#![allow(unused_imports)]
use super::super::*;
use super::{
    client_setup::*, clipboard_dmabuf::*, input_client::*, locked_relative::*, output_bindings::*,
    registry_state::*, server_runtime::*, subsurface_client::*, window_ops::*,
};
use crate::render_backend::buffer::DrmFormat;
use std::cell::RefCell;

type ExplicitBatchReleaseTrace = ((u32, u32, u32), Vec<u32>, Vec<u32>);

pub(in crate::compositor::tests) struct TestShmBuffer {
    _file: File,
    pool: client_wl_shm_pool::WlShmPool,
    buffer: client_wl_buffer::WlBuffer,
}

impl TestShmBuffer {
    pub(in crate::compositor::tests) fn new(
        shm: &client_wl_shm::WlShm,
        qh: &QueueHandle<RegistryTestState>,
        width: usize,
        height: usize,
    ) -> Result<Self, Box<dyn std::error::Error>> {
        let pixels = vec![0xff20_3040; width * height];
        let file = create_test_shm_file(&pixels)?;
        let pool = shm.create_pool(file.as_fd(), (pixels.len() * 4) as i32, qh, ());
        let buffer = pool.create_buffer(
            0,
            width as i32,
            height as i32,
            (width * 4) as i32,
            client_wl_shm::Format::Argb8888,
            qh,
            (),
        );
        Ok(Self {
            _file: file,
            pool,
            buffer,
        })
    }

    pub(in crate::compositor::tests) fn attach(
        &self,
        surface: &client_wl_surface::WlSurface,
        width: usize,
        height: usize,
    ) {
        self.attach_with_damage(surface, 0, 0, width, height);
    }

    pub(in crate::compositor::tests) fn wl_buffer(&self) -> &client_wl_buffer::WlBuffer {
        &self.buffer
    }

    pub(in crate::compositor::tests) fn attach_without_damage(
        &self,
        surface: &client_wl_surface::WlSurface,
    ) {
        surface.attach(Some(&self.buffer), 0, 0);
    }

    fn attach_with_damage(
        &self,
        surface: &client_wl_surface::WlSurface,
        x: i32,
        y: i32,
        width: usize,
        height: usize,
    ) {
        surface.attach(Some(&self.buffer), 0, 0);
        surface.damage_buffer(x, y, width as i32, height as i32);
    }

    pub(in crate::compositor::tests) fn write_pixels(
        &mut self,
        pixels: &[u32],
    ) -> Result<(), Box<dyn std::error::Error>> {
        self._file.seek(SeekFrom::Start(0))?;
        for pixel in pixels {
            self._file.write_all(&pixel.to_ne_bytes())?;
        }
        self._file.flush()?;
        Ok(())
    }

    pub(in crate::compositor::tests) fn truncate_backing(
        &mut self,
    ) -> Result<(), Box<dyn std::error::Error>> {
        self._file.set_len(0)?;
        Ok(())
    }
}

impl Drop for TestShmBuffer {
    fn drop(&mut self) {
        // The commit request is queued before this owner is dropped, so the
        // buffer can be destroyed before its backing pool.
        if self.buffer.is_alive() {
            self.buffer.destroy();
        }
        if self.pool.is_alive() {
            self.pool.destroy();
        }
    }
}

type InitialXdgTestBuffer = (
    wayland_client::backend::Backend,
    wayland_client::backend::ObjectId,
    client_wl_surface::WlSurface,
    TestShmBuffer,
    i32,
    i32,
);

thread_local! {
    static INITIAL_XDG_TEST_BUFFERS: RefCell<Vec<InitialXdgTestBuffer>> =
        const { RefCell::new(Vec::new()) };
}

fn register_initial_xdg_test_buffer(
    xdg_surface: &client_xdg_surface::XdgSurface,
    surface: &client_wl_surface::WlSurface,
    buffer: TestShmBuffer,
    width: i32,
    height: i32,
) {
    let Some(backend) = xdg_surface.backend().upgrade() else {
        return;
    };
    INITIAL_XDG_TEST_BUFFERS.with(|buffers| {
        buffers.borrow_mut().push((
            backend,
            xdg_surface.id(),
            surface.clone(),
            buffer,
            width,
            height,
        ));
    });
}

pub(in crate::compositor::tests) fn commit_registered_initial_xdg_test_buffer(
    xdg_surface: &client_xdg_surface::XdgSurface,
) {
    let Some(backend) = xdg_surface.backend().upgrade() else {
        return;
    };
    let xdg_surface_id = xdg_surface.id();
    let pending = INITIAL_XDG_TEST_BUFFERS.with(|buffers| {
        let mut buffers = buffers.borrow_mut();
        buffers
            .iter()
            .position(|(candidate_backend, candidate, _, _, _, _)| {
                candidate_backend == &backend && candidate == &xdg_surface_id
            })
            .map(|index| buffers.remove(index))
    });
    let Some((_, _, surface, buffer, width, height)) = pending else {
        return;
    };
    buffer.attach(&surface, width as usize, height as usize);
    surface.commit();
    drop(buffer);
}

pub(in crate::compositor::tests) fn assign_test_toplevel(
    globals: &wayland_client::globals::GlobalList,
    qh: &QueueHandle<RegistryTestState>,
    surface: &client_wl_surface::WlSurface,
) -> Result<(), Box<dyn std::error::Error>> {
    let wm_base: client_xdg_wm_base::XdgWmBase = globals.bind(qh, 1..=6, ())?;
    let xdg_surface = wm_base.get_xdg_surface(surface, qh, ());
    let _toplevel = xdg_surface.get_toplevel(qh, ());
    Ok(())
}

fn commit_initial_xdg_handshake(
    surface: &client_wl_surface::WlSurface,
    connection: &Connection,
    queue: &mut EventQueue<RegistryTestState>,
) -> Result<(), Box<dyn std::error::Error>> {
    surface.commit();
    connection.flush()?;
    queue.roundtrip(&mut RegistryTestState::default())?;
    Ok(())
}
pub(in crate::compositor::tests) fn create_surface_with_frame_callback(
    socket_path: &PathBuf,
) -> Result<RegistryTestState, Box<dyn std::error::Error>> {
    let stream = UnixStream::connect(socket_path)?;
    let connection = Connection::from_socket(stream)?;
    let (globals, mut queue) = registry_queue_init::<RegistryTestState>(&connection)?;
    let qh = queue.handle();

    let compositor: client_wl_compositor::WlCompositor = globals.bind(&qh, 1..=6, ())?;
    let surface = compositor.create_surface(&qh, ());
    let _callback = surface.frame(&qh, ());
    surface.commit();
    connection.flush()?;

    let mut state = RegistryTestState::default();
    queue.roundtrip(&mut state)?;
    Ok(state)
}

pub(in crate::compositor::tests) fn create_surface_with_buffer_frame_callback(
    socket_path: &PathBuf,
    commands: &Sender<ServerCommand>,
) -> Result<RegistryTestState, Box<dyn std::error::Error>> {
    create_surface_with_delayed_buffer_frame_callback(socket_path, commands, Duration::ZERO)
}

pub(in crate::compositor::tests) fn create_surface_with_unpresented_buffer_frame_callback(
    socket_path: &PathBuf,
) -> Result<(), Box<dyn std::error::Error>> {
    let stream = UnixStream::connect(socket_path)?;
    let connection = Connection::from_socket(stream)?;
    let (globals, mut queue) = registry_queue_init::<RegistryTestState>(&connection)?;
    let qh = queue.handle();

    let compositor: client_wl_compositor::WlCompositor = globals.bind(&qh, 1..=6, ())?;
    let shm: client_wl_shm::WlShm = globals.bind(&qh, 1..=1, ())?;
    let file = create_test_shm_file(&[0xffff_0000, 0xff00_ff00, 0xff00_00ff, 0xffff_ffff])?;
    let pool = shm.create_pool(file.as_fd(), 16, &qh, ());
    let buffer = pool.create_buffer(0, 2, 2, 8, client_wl_shm::Format::Argb8888, &qh, ());
    let surface = compositor.create_surface(&qh, ());
    assign_test_toplevel(&globals, &qh, &surface)?;
    commit_initial_xdg_handshake(&surface, &connection, &mut queue)?;
    let _callback = surface.frame(&qh, ());
    surface.attach(Some(&buffer), 0, 0);
    surface.damage_buffer(0, 0, 2, 2);
    surface.commit();
    connection.flush()?;
    queue.roundtrip(&mut RegistryTestState::default())?;

    Ok(())
}

pub(in crate::compositor::tests) fn create_live_surface_with_unpresented_buffer_frame_callback(
    socket_path: &PathBuf,
) -> Result<(), Box<dyn std::error::Error>> {
    let stream = UnixStream::connect(socket_path)?;
    let connection = Connection::from_socket(stream)?;
    let (globals, mut queue) = registry_queue_init::<RegistryTestState>(&connection)?;
    let qh = queue.handle();
    let compositor: client_wl_compositor::WlCompositor = globals.bind(&qh, 1..=6, ())?;
    let shm: client_wl_shm::WlShm = globals.bind(&qh, 1..=1, ())?;
    let file = create_test_shm_file(&[0xffff_0000, 0xff00_ff00, 0xff00_00ff, 0xffff_ffff])?;
    let pool = shm.create_pool(file.as_fd(), 16, &qh, ());
    let buffer = pool.create_buffer(0, 2, 2, 8, client_wl_shm::Format::Argb8888, &qh, ());
    let surface = compositor.create_surface(&qh, ());
    assign_test_toplevel(&globals, &qh, &surface)?;
    commit_initial_xdg_handshake(&surface, &connection, &mut queue)?;
    let _callback = surface.frame(&qh, ());
    surface.attach(Some(&buffer), 0, 0);
    surface.damage_buffer(0, 0, 2, 2);
    surface.commit();
    connection.flush()?;
    queue.roundtrip(&mut RegistryTestState::default())?;
    retain_live_test_connection(connection);
    Ok(())
}

pub(in crate::compositor::tests) fn exercise_uncommitted_frame_callback_ownership(
    socket_path: &PathBuf,
    commands: &Sender<ServerCommand>,
) -> Result<(bool, bool), Box<dyn std::error::Error>> {
    let stream = UnixStream::connect(socket_path)?;
    let connection = Connection::from_socket(stream)?;
    let (globals, mut queue) = registry_queue_init::<RegistryTestState>(&connection)?;
    let qh = queue.handle();
    let compositor: client_wl_compositor::WlCompositor = globals.bind(&qh, 1..=6, ())?;
    let wm_base: client_xdg_wm_base::XdgWmBase = globals.bind(&qh, 1..=6, ())?;
    let shm: client_wl_shm::WlShm = globals.bind(&qh, 1..=1, ())?;

    let callback_surface = compositor.create_surface(&qh, ());
    let _callback = callback_surface.frame(&qh, ());

    let (render_surface, _xdg_surface, _toplevel) =
        create_test_buffered_toplevel(&compositor, &wm_base, &shm, &qh, 32, 32)?;
    render_surface.commit();
    connection.flush()?;
    let mut state = RegistryTestState::default();
    queue.roundtrip(&mut state)?;
    commands.send(ServerCommand::PresentFrame)?;
    wait_for_server_commands(commands);
    queue.roundtrip(&mut state)?;
    let before_commit = state.frame_done;

    callback_surface.commit();
    connection.flush()?;
    queue.roundtrip(&mut state)?;
    commands.send(ServerCommand::PresentFrame)?;
    wait_for_server_commands(commands);
    queue.roundtrip(&mut state)?;

    Ok((before_commit, state.frame_done))
}

pub(in crate::compositor::tests) fn exercise_committed_frame_callback_order(
    socket_path: &PathBuf,
    commands: &Sender<ServerCommand>,
) -> Result<(Vec<u32>, Vec<u32>), Box<dyn std::error::Error>> {
    let stream = UnixStream::connect(socket_path)?;
    let connection = Connection::from_socket(stream)?;
    let (globals, mut queue) = registry_queue_init::<RegistryTestState>(&connection)?;
    let qh = queue.handle();
    let compositor: client_wl_compositor::WlCompositor = globals.bind(&qh, 1..=6, ())?;
    let wm_base: client_xdg_wm_base::XdgWmBase = globals.bind(&qh, 1..=6, ())?;
    let shm: client_wl_shm::WlShm = globals.bind(&qh, 1..=1, ())?;
    let (surface, _xdg_surface, _toplevel) =
        create_test_buffered_toplevel(&compositor, &wm_base, &shm, &qh, 32, 32)?;

    let a = surface.frame(&qh, ());
    let b = surface.frame(&qh, ());
    let expected_a = a.id().protocol_id();
    let expected_b = b.id().protocol_id();
    surface.commit();
    connection.flush()?;
    let mut state = RegistryTestState::default();
    queue.roundtrip(&mut state)?;

    let c = surface.frame(&qh, ());
    let expected_c = c.id().protocol_id();
    surface.damage_buffer(0, 0, 1, 1);
    surface.commit();
    connection.flush()?;
    queue.roundtrip(&mut state)?;
    commands.send(ServerCommand::PresentFrame)?;
    wait_for_server_commands(commands);
    queue.roundtrip(&mut state)?;

    Ok((
        vec![expected_a, expected_b, expected_c],
        state.frame_done_callbacks,
    ))
}

pub(in crate::compositor::tests) fn exercise_legacy_skipped_frame_late_callback(
    socket_path: &PathBuf,
    commands: &Sender<ServerCommand>,
) -> Result<
    (
        RegistryTestState,
        FrameCallbackMetrics,
        FrameCallbackMetrics,
        FrameCallbackMetrics,
    ),
    Box<dyn std::error::Error>,
> {
    let stream = UnixStream::connect(socket_path)?;
    let connection = Connection::from_socket(stream)?;
    let (globals, mut queue) = registry_queue_init::<RegistryTestState>(&connection)?;
    let qh = queue.handle();
    let compositor: client_wl_compositor::WlCompositor = globals.bind(&qh, 1..=6, ())?;
    let wm_base: client_xdg_wm_base::XdgWmBase = globals.bind(&qh, 1..=6, ())?;
    let shm: client_wl_shm::WlShm = globals.bind(&qh, 1..=1, ())?;
    let (surface, _xdg_surface, _toplevel) =
        create_test_buffered_toplevel(&compositor, &wm_base, &shm, &qh, 32, 32)?;
    surface.commit();
    connection.flush()?;
    let mut state = RegistryTestState::default();
    queue.roundtrip(&mut state)?;
    let file = create_test_shm_file(&[0xffff_0000; 32 * 32])?;
    let pool = shm.create_pool(file.as_fd(), 32 * 32 * 4, &qh, ());
    let buffer = pool.create_buffer(0, 32, 32, 32 * 4, client_wl_shm::Format::Argb8888, &qh, ());

    surface.attach(Some(&buffer), 0, 0);
    surface.damage_buffer(0, 0, 32, 32);
    surface.commit();
    connection.flush()?;
    queue.roundtrip(&mut state)?;

    commands.send(ServerCommand::CaptureLegacyPreparedFrame)?;
    wait_for_server_commands(commands);

    let callback = surface.frame(&qh, ());
    let callback_id = callback.id().protocol_id();
    surface.damage_buffer(0, 0, 1, 1);
    surface.commit();
    connection.flush()?;
    queue.roundtrip(&mut state)?;
    let before_first_settlement = capture_frame_callback_metrics(commands);

    commands.send(ServerCommand::FinishPreparedFrame)?;
    wait_for_server_commands(commands);
    queue.roundtrip(&mut state)?;
    let after_first_settlement = capture_frame_callback_metrics(commands);
    assert!(!state.frame_done_callbacks.contains(&callback_id));

    commands.send(ServerCommand::CaptureLegacyPreparedFrame)?;
    wait_for_server_commands(commands);
    commands.send(ServerCommand::FinishPreparedFrame)?;
    wait_for_server_commands(commands);
    queue.roundtrip(&mut state)?;
    assert!(state.frame_done_callbacks.contains(&callback_id));
    let after_second_settlement = capture_frame_callback_metrics(commands);

    Ok((
        state,
        before_first_settlement,
        after_first_settlement,
        after_second_settlement,
    ))
}

pub(in crate::compositor::tests) fn create_visible_surface_frame_callback_commit_and_present(
    socket_path: &PathBuf,
    commands: &Sender<ServerCommand>,
) -> Result<RegistryTestState, Box<dyn std::error::Error>> {
    let stream = UnixStream::connect(socket_path)?;
    let connection = Connection::from_socket(stream)?;
    let (globals, mut queue) = registry_queue_init::<RegistryTestState>(&connection)?;
    let qh = queue.handle();

    let compositor: client_wl_compositor::WlCompositor = globals.bind(&qh, 1..=6, ())?;
    let shm: client_wl_shm::WlShm = globals.bind(&qh, 1..=1, ())?;
    let file = create_test_shm_file(&[0xffff_0000, 0xff00_ff00, 0xff00_00ff, 0xffff_ffff])?;
    let pool = shm.create_pool(file.as_fd(), 16, &qh, ());
    let buffer = pool.create_buffer(0, 2, 2, 8, client_wl_shm::Format::Argb8888, &qh, ());
    let surface = compositor.create_surface(&qh, ());
    assign_test_toplevel(&globals, &qh, &surface)?;
    commit_initial_xdg_handshake(&surface, &connection, &mut queue)?;
    surface.attach(Some(&buffer), 0, 0);
    surface.damage_buffer(0, 0, 2, 2);
    surface.commit();
    connection.flush()?;

    let mut state = RegistryTestState::default();
    queue.roundtrip(&mut state)?;
    commands.send(ServerCommand::PresentFrame)?;
    queue.roundtrip(&mut state)?;

    let _callback = surface.frame(&qh, ());
    surface.commit();
    connection.flush()?;
    queue.roundtrip(&mut state)?;
    assert!(!state.frame_done);

    commands.send(ServerCommand::PresentFrame)?;
    queue.roundtrip(&mut state)?;
    Ok(state)
}

pub(in crate::compositor::tests) fn create_visible_surface_frame_callback_without_commit_and_capture_protocol_only(
    socket_path: &PathBuf,
    commands: &Sender<ServerCommand>,
) -> Result<bool, Box<dyn std::error::Error>> {
    let stream = UnixStream::connect(socket_path)?;
    let connection = Connection::from_socket(stream)?;
    let (globals, mut queue) = registry_queue_init::<RegistryTestState>(&connection)?;
    let qh = queue.handle();

    let compositor: client_wl_compositor::WlCompositor = globals.bind(&qh, 1..=6, ())?;
    let shm: client_wl_shm::WlShm = globals.bind(&qh, 1..=1, ())?;
    let file = create_test_shm_file(&[0xffff_0000, 0xff00_ff00, 0xff00_00ff, 0xffff_ffff])?;
    let pool = shm.create_pool(file.as_fd(), 16, &qh, ());
    let buffer = pool.create_buffer(0, 2, 2, 8, client_wl_shm::Format::Argb8888, &qh, ());
    let surface = compositor.create_surface(&qh, ());
    assign_test_toplevel(&globals, &qh, &surface)?;
    commit_initial_xdg_handshake(&surface, &connection, &mut queue)?;
    surface.attach(Some(&buffer), 0, 0);
    surface.damage_buffer(0, 0, 2, 2);
    surface.commit();
    connection.flush()?;

    let mut state = RegistryTestState::default();
    queue.roundtrip(&mut state)?;
    commands.send(ServerCommand::PresentFrame)?;
    wait_for_server_commands(commands);
    queue.roundtrip(&mut state)?;

    let _callback = surface.frame(&qh, ());
    connection.flush()?;
    queue.roundtrip(&mut state)?;
    assert!(!state.frame_done);

    Ok(capture_only_pending_surface_frame_callbacks(commands))
}

pub(in crate::compositor::tests) fn create_surface_with_delayed_buffer_frame_callback(
    socket_path: &PathBuf,
    commands: &Sender<ServerCommand>,
    before_present_delay: Duration,
) -> Result<RegistryTestState, Box<dyn std::error::Error>> {
    let stream = UnixStream::connect(socket_path)?;
    let connection = Connection::from_socket(stream)?;
    let (globals, mut queue) = registry_queue_init::<RegistryTestState>(&connection)?;
    let qh = queue.handle();

    let compositor: client_wl_compositor::WlCompositor = globals.bind(&qh, 1..=6, ())?;
    let shm: client_wl_shm::WlShm = globals.bind(&qh, 1..=1, ())?;
    let file = create_test_shm_file(&[0xffff_0000, 0xff00_ff00, 0xff00_00ff, 0xffff_ffff])?;
    let pool = shm.create_pool(file.as_fd(), 16, &qh, ());
    let buffer = pool.create_buffer(0, 2, 2, 8, client_wl_shm::Format::Argb8888, &qh, ());
    let surface = compositor.create_surface(&qh, ());
    assign_test_toplevel(&globals, &qh, &surface)?;
    commit_initial_xdg_handshake(&surface, &connection, &mut queue)?;
    let _callback = surface.frame(&qh, ());
    surface.attach(Some(&buffer), 0, 0);
    surface.damage_buffer(0, 0, 2, 2);
    surface.commit();
    connection.flush()?;

    let mut state = RegistryTestState::default();
    queue.roundtrip(&mut state)?;
    assert!(!state.frame_done);

    thread::sleep(before_present_delay);
    commands.send(ServerCommand::PresentFrame)?;
    queue.roundtrip(&mut state)?;
    Ok(state)
}

pub(in crate::compositor::tests) fn create_surface_with_buffer_release(
    socket_path: &PathBuf,
    commands: &Sender<ServerCommand>,
) -> Result<RegistryTestState, Box<dyn std::error::Error>> {
    let stream = UnixStream::connect(socket_path)?;
    let connection = Connection::from_socket(stream)?;
    let (globals, mut queue) = registry_queue_init::<RegistryTestState>(&connection)?;
    let qh = queue.handle();

    let compositor: client_wl_compositor::WlCompositor = globals.bind(&qh, 1..=6, ())?;
    let shm: client_wl_shm::WlShm = globals.bind(&qh, 1..=1, ())?;
    let file = create_test_shm_file(&[0xffff_0000, 0xff00_ff00, 0xff00_00ff, 0xffff_ffff])?;
    let pool = shm.create_pool(file.as_fd(), 16, &qh, ());
    let buffer = pool.create_buffer(0, 2, 2, 8, client_wl_shm::Format::Argb8888, &qh, ());
    let surface = compositor.create_surface(&qh, ());
    assign_test_toplevel(&globals, &qh, &surface)?;
    commit_initial_xdg_handshake(&surface, &connection, &mut queue)?;
    surface.attach(Some(&buffer), 0, 0);
    surface.damage_buffer(0, 0, 2, 2);
    surface.commit();
    connection.flush()?;

    let mut state = RegistryTestState::default();
    queue.roundtrip(&mut state)?;
    assert_eq!(state.buffer_release_count, 1);

    commands.send(ServerCommand::PresentFrame)?;
    queue.roundtrip(&mut state)?;
    assert_eq!(state.buffer_release_count, 1);
    Ok(state)
}

pub(in crate::compositor::tests) fn exercise_explicit_frame_batch_shm_release_late_commit(
    socket_path: &PathBuf,
    commands: &Sender<ServerCommand>,
) -> Result<ExplicitBatchReleaseTrace, Box<dyn std::error::Error>> {
    let stream = UnixStream::connect(socket_path)?;
    let connection = Connection::from_socket(stream)?;
    let (globals, mut queue) = registry_queue_init::<RegistryTestState>(&connection)?;
    let qh = queue.handle();
    let compositor: client_wl_compositor::WlCompositor = globals.bind(&qh, 1..=6, ())?;
    let shm: client_wl_shm::WlShm = globals.bind(&qh, 1..=1, ())?;
    let pixels = vec![0xff11_1111; 12];
    let file = create_test_shm_file(&pixels)?;
    let pool = shm.create_pool(file.as_fd(), 48, &qh, ());
    let buffer_a = pool.create_buffer(0, 2, 2, 8, client_wl_shm::Format::Argb8888, &qh, ());
    let buffer_b = pool.create_buffer(16, 2, 2, 8, client_wl_shm::Format::Argb8888, &qh, ());
    let buffer_c = pool.create_buffer(32, 2, 2, 8, client_wl_shm::Format::Argb8888, &qh, ());
    let surface = compositor.create_surface(&qh, ());

    surface.attach(Some(&buffer_a), 0, 0);
    surface.damage_buffer(0, 0, 2, 2);
    surface.commit();
    connection.flush()?;
    let mut state = RegistryTestState::default();
    queue.roundtrip(&mut state)?;
    commands.send(ServerCommand::PresentFrame)?;
    wait_for_server_commands(commands);
    queue.roundtrip(&mut state)?;

    surface.attach(Some(&buffer_b), 0, 0);
    surface.damage_buffer(0, 0, 2, 2);
    surface.commit();
    connection.flush()?;
    queue.roundtrip(&mut state)?;

    let (batch_reply, batch_receiver) = mpsc::channel();
    commands.send(ServerCommand::CaptureFrameBatch {
        frame_id: 2,
        reply: batch_reply,
    })?;
    let batch_id = batch_receiver.recv_timeout(Duration::from_secs(1))?;

    surface.attach(Some(&buffer_c), 0, 0);
    surface.damage_buffer(0, 0, 2, 2);
    surface.commit();
    connection.flush()?;
    queue.roundtrip(&mut state)?;

    commands.send(ServerCommand::CompleteFrameBatchNow {
        frame_id: 2,
        batch_id,
    })?;
    wait_for_server_commands(commands);
    queue.roundtrip(&mut state)?;
    let after_frame_a = state.buffer_release_ids.clone();

    let (next_batch_reply, next_batch_receiver) = mpsc::channel();
    commands.send(ServerCommand::CaptureFrameBatch {
        frame_id: 3,
        reply: next_batch_reply,
    })?;
    let next_batch_id = next_batch_receiver.recv_timeout(Duration::from_secs(1))?;
    commands.send(ServerCommand::CompleteFrameBatchNow {
        frame_id: 3,
        batch_id: next_batch_id,
    })?;
    wait_for_server_commands(commands);
    queue.roundtrip(&mut state)?;

    Ok((
        (
            buffer_a.id().protocol_id(),
            buffer_b.id().protocol_id(),
            buffer_c.id().protocol_id(),
        ),
        after_frame_a,
        state.buffer_release_ids,
    ))
}

pub(in crate::compositor::tests) fn exercise_destroyed_client_release_states(
    socket_path: &PathBuf,
    commands: &Sender<ServerCommand>,
) -> Result<(), Box<dyn std::error::Error>> {
    for state in ["pending", "captured", "retired"] {
        let stream = UnixStream::connect(socket_path)?;
        let connection = Connection::from_socket(stream)?;
        let (globals, mut queue) = registry_queue_init::<RegistryTestState>(&connection)?;
        let qh = queue.handle();
        let compositor: client_wl_compositor::WlCompositor = globals.bind(&qh, 1..=6, ())?;
        let shm: client_wl_shm::WlShm = globals.bind(&qh, 1..=1, ())?;
        let file = create_test_shm_file(&[0xff11_1111; 8])?;
        let pool = shm.create_pool(file.as_fd(), 32, &qh, ());
        let buffer_a = pool.create_buffer(0, 2, 2, 8, client_wl_shm::Format::Argb8888, &qh, ());
        let buffer_b = pool.create_buffer(16, 2, 2, 8, client_wl_shm::Format::Argb8888, &qh, ());
        let surface = compositor.create_surface(&qh, ());

        surface.attach(Some(&buffer_a), 0, 0);
        surface.damage_buffer(0, 0, 2, 2);
        surface.commit();
        connection.flush()?;
        let mut client_state = RegistryTestState::default();
        queue.roundtrip(&mut client_state)?;
        surface.attach(Some(&buffer_b), 0, 0);
        surface.damage_buffer(0, 0, 2, 2);
        surface.commit();
        connection.flush()?;
        queue.roundtrip(&mut client_state)?;

        let batch_id = if state == "pending" {
            None
        } else {
            let (reply, receiver) = mpsc::channel();
            commands.send(ServerCommand::CaptureFrameBatch {
                frame_id: state.len() as u64,
                reply,
            })?;
            Some(receiver.recv_timeout(Duration::from_secs(1))?)
        };
        if state == "retired" {
            commands.send(ServerCommand::DiscardFrameBatch {
                batch_id: batch_id.expect("retired state captured a batch"),
                reason: FrameBatchDiscardReason::FatalOutputFailure,
            })?;
            wait_for_server_commands(commands);
        }

        drop(connection);
        wait_for_server_commands(commands);
    }
    Ok(())
}

pub(in crate::compositor::tests) fn create_dmabuf_surface_then_replace_buffer(
    socket_path: &PathBuf,
    commands: &Sender<ServerCommand>,
) -> Result<RegistryTestState, Box<dyn std::error::Error>> {
    create_dmabuf_surface_then_replace_buffer_inner(socket_path, commands, false)
}

pub(in crate::compositor::tests) fn create_dmabuf_surface_then_replace_buffer_and_present_twice(
    socket_path: &PathBuf,
    commands: &Sender<ServerCommand>,
) -> Result<RegistryTestState, Box<dyn std::error::Error>> {
    create_dmabuf_surface_then_replace_buffer_inner(socket_path, commands, true)
}

pub(in crate::compositor::tests) fn create_dmabuf_surface_then_replace_buffer_inner(
    socket_path: &PathBuf,
    commands: &Sender<ServerCommand>,
    extra_present: bool,
) -> Result<RegistryTestState, Box<dyn std::error::Error>> {
    let stream = UnixStream::connect(socket_path)?;
    let connection = Connection::from_socket(stream)?;
    let (globals, mut queue) = registry_queue_init::<RegistryTestState>(&connection)?;
    let qh = queue.handle();

    let compositor: client_wl_compositor::WlCompositor = globals.bind(&qh, 1..=6, ())?;
    let dmabuf: client_zwp_linux_dmabuf_v1::ZwpLinuxDmabufV1 = globals.bind(&qh, 3..=3, ())?;
    let first_buffer = create_test_dmabuf_buffer(&dmabuf, &qh, 0xff11_1111)?;
    let second_buffer = create_test_dmabuf_buffer(&dmabuf, &qh, 0xff22_2222)?;

    let surface = compositor.create_surface(&qh, ());
    assign_test_toplevel(&globals, &qh, &surface)?;
    commit_initial_xdg_handshake(&surface, &connection, &mut queue)?;
    surface.attach(Some(&first_buffer), 0, 0);
    surface.damage_buffer(0, 0, 2, 2);
    surface.commit();
    connection.flush()?;

    let mut state = RegistryTestState::default();
    queue.roundtrip(&mut state)?;
    commands.send(ServerCommand::PresentFrame)?;
    queue.roundtrip(&mut state)?;
    assert_eq!(state.buffer_release_count, 0);

    surface.attach(Some(&second_buffer), 0, 0);
    surface.damage_buffer(0, 0, 2, 2);
    let _callback = surface.frame(&qh, ());
    state.tracked_frame_callback_id = Some(_callback.id().protocol_id());
    surface.commit();
    connection.flush()?;
    queue.roundtrip(&mut state)?;
    wait_for_server_commands(commands);
    assert_eq!(state.frame_completion_event_log, Vec::<&'static str>::new());
    commands.send(ServerCommand::PresentFrame)?;
    queue.roundtrip(&mut state)?;
    assert_eq!(state.buffer_release_count, 1);
    if extra_present {
        commands.send(ServerCommand::PresentFrame)?;
        queue.roundtrip(&mut state)?;
        assert_eq!(state.buffer_release_count, 1);
    }
    Ok(state)
}

/// Widths the scene shows for a dmabuf toplevel at each step of a partial
/// frame presented into a fresh buffer: after the partial commit, after its
/// full replacement, and after a lone partial commit outlives its hold.
pub(in crate::compositor::tests) fn partial_present_in_fresh_dmabuf_widths(
    socket_path: &PathBuf,
    commands: &Sender<ServerCommand>,
    fifo_barriers: bool,
) -> Result<[Option<u32>; 3], Box<dyn std::error::Error>> {
    let stream = UnixStream::connect(socket_path)?;
    let connection = Connection::from_socket(stream)?;
    let (globals, mut queue) = registry_queue_init::<RegistryTestState>(&connection)?;
    let qh = queue.handle();

    let compositor: client_wl_compositor::WlCompositor = globals.bind(&qh, 1..=6, ())?;
    let dmabuf: client_zwp_linux_dmabuf_v1::ZwpLinuxDmabufV1 = globals.bind(&qh, 3..=3, ())?;
    let surface = compositor.create_surface(&qh, ());
    assign_test_toplevel(&globals, &qh, &surface)?;
    commit_initial_xdg_handshake(&surface, &connection, &mut queue)?;
    // Firefox sets a FIFO barrier on every commit, which keeps each
    // content update in its own transaction.
    let fifo = if fifo_barriers {
        let manager: client_wp_fifo_manager_v1::WpFifoManagerV1 = globals.bind(&qh, 1..=1, ())?;
        Some(manager.get_fifo(&surface, &qh, ()))
    } else {
        None
    };
    let mut state = RegistryTestState::default();
    let commit = |buffer: &client_wl_buffer::WlBuffer,
                  damage: (i32, i32, i32, i32),
                  queue: &mut wayland_client::EventQueue<RegistryTestState>,
                  state: &mut RegistryTestState|
     -> Result<Option<u32>, Box<dyn std::error::Error>> {
        surface.attach(Some(buffer), 0, 0);
        surface.damage_buffer(damage.0, damage.1, damage.2, damage.3);
        if let Some(fifo) = fifo.as_ref() {
            fifo.set_barrier();
        }
        surface.commit();
        connection.flush()?;
        queue.roundtrip(state)?;
        wait_for_server_commands(commands);
        Ok(capture_renderable_surface_snapshot(commands)
            .iter()
            .find(|snapshot| snapshot.parent_surface_id.is_none())
            .map(|snapshot| snapshot.width))
    };

    let first = create_test_dmabuf_buffer_with_size(&dmabuf, &qh, 0xff11_1111, 20, 20)?;
    commit(&first, (0, 0, 20, 20), &mut queue, &mut state)?;
    commands.send(ServerCommand::PresentFrame)?;
    queue.roundtrip(&mut state)?;

    let partial = create_test_dmabuf_buffer_with_size(&dmabuf, &qh, 0xff22_2222, 30, 30)?;
    let after_partial = commit(&partial, (25, 4, 4, 4), &mut queue, &mut state)?;
    let full = create_test_dmabuf_buffer_with_size(&dmabuf, &qh, 0xff33_3333, 30, 30)?;
    let after_full = commit(&full, (0, 0, 30, 30), &mut queue, &mut state)?;
    commands.send(ServerCommand::PresentFrame)?;
    queue.roundtrip(&mut state)?;

    let lone = create_test_dmabuf_buffer_with_size(&dmabuf, &qh, 0xff44_4444, 40, 40)?;
    commit(&lone, (1, 1, 4, 4), &mut queue, &mut state)?;
    std::thread::sleep(Duration::from_millis(80));
    commands.send(ServerCommand::PresentFrame)?;
    queue.roundtrip(&mut state)?;
    wait_for_server_commands(commands);
    let after_deadline = capture_renderable_surface_snapshot(commands)
        .iter()
        .find(|snapshot| snapshot.parent_surface_id.is_none())
        .map(|snapshot| snapshot.width);
    Ok([after_partial, after_full, after_deadline])
}

pub(in crate::compositor::tests) fn create_syncobj_dmabuf_surface_and_present(
    socket_path: &PathBuf,
    commands: &Sender<ServerCommand>,
    acquire_timeline: &DrmSyncobjTimeline,
    release_timeline: &DrmSyncobjTimeline,
) -> Result<RegistryTestState, Box<dyn std::error::Error>> {
    let stream = UnixStream::connect(socket_path)?;
    let connection = Connection::from_socket(stream)?;
    let (globals, mut queue) = registry_queue_init::<RegistryTestState>(&connection)?;
    let qh = queue.handle();

    let compositor: client_wl_compositor::WlCompositor = globals.bind(&qh, 1..=6, ())?;
    let dmabuf: client_zwp_linux_dmabuf_v1::ZwpLinuxDmabufV1 = globals.bind(&qh, 3..=3, ())?;
    let syncobj: client_wp_linux_drm_syncobj_manager_v1::WpLinuxDrmSyncobjManagerV1 =
        globals.bind(&qh, 1..=1, ())?;

    let surface = compositor.create_surface(&qh, ());
    let sync_surface = syncobj.get_surface(&surface, &qh, ());
    let acquire_timeline_fd = acquire_timeline.export_timeline_fd()?;
    let release_timeline_fd = release_timeline.export_timeline_fd()?;
    let sync_acquire_timeline = syncobj.import_timeline(acquire_timeline_fd.as_fd(), &qh, ());
    let sync_release_timeline = syncobj.import_timeline(release_timeline_fd.as_fd(), &qh, ());
    let first_buffer = create_test_dmabuf_buffer(&dmabuf, &qh, 0xff44_4444)?;
    let second_buffer = create_test_dmabuf_buffer(&dmabuf, &qh, 0xff55_5555)?;

    acquire_timeline.signal_point(1)?;
    sync_surface.set_acquire_point(&sync_acquire_timeline, 0, 1);
    sync_surface.set_release_point(&sync_release_timeline, 0, 2);
    surface.attach(Some(&first_buffer), 0, 0);
    surface.damage_buffer(0, 0, 2, 2);
    surface.commit();
    connection.flush()?;

    let mut state = RegistryTestState::default();
    queue.roundtrip(&mut state)?;
    assert!(!release_timeline.point_signaled(2)?);

    commands.send(ServerCommand::PresentFrame)?;
    queue.roundtrip(&mut state)?;

    acquire_timeline.signal_point(3)?;
    sync_surface.set_acquire_point(&sync_acquire_timeline, 0, 3);
    sync_surface.set_release_point(&sync_release_timeline, 0, 4);
    surface.attach(Some(&second_buffer), 0, 0);
    surface.damage_buffer(0, 0, 2, 2);
    surface.commit();
    connection.flush()?;
    queue.roundtrip(&mut state)?;
    commands.send(ServerCommand::PresentFrame)?;
    queue.roundtrip(&mut state)?;
    assert!(release_timeline.point_signaled(2)?);
    Ok(state)
}

pub(in crate::compositor::tests) fn capture_syncobj_resize_window_geometry_snapshots(
    socket_path: &PathBuf,
    commands: &Sender<ServerCommand>,
    acquire_timeline: &DrmSyncobjTimeline,
    release_timeline: &DrmSyncobjTimeline,
) -> Result<ExplicitSyncWindowGeometrySnapshots, Box<dyn std::error::Error>> {
    let stream = UnixStream::connect(socket_path)?;
    let connection = Connection::from_socket(stream)?;
    let (globals, mut queue) = registry_queue_init::<RegistryTestState>(&connection)?;
    let qh = queue.handle();

    let compositor: client_wl_compositor::WlCompositor = globals.bind(&qh, 1..=6, ())?;
    let wm_base: client_xdg_wm_base::XdgWmBase = globals.bind(&qh, 1..=6, ())?;
    let dmabuf: client_zwp_linux_dmabuf_v1::ZwpLinuxDmabufV1 = globals.bind(&qh, 3..=3, ())?;
    let syncobj: client_wp_linux_drm_syncobj_manager_v1::WpLinuxDrmSyncobjManagerV1 =
        globals.bind(&qh, 1..=1, ())?;

    let surface = compositor.create_surface(&qh, ());
    let xdg_surface = wm_base.get_xdg_surface(&surface, &qh, ());
    let _toplevel = xdg_surface.get_toplevel(&qh, ());
    let sync_surface = syncobj.get_surface(&surface, &qh, ());
    let acquire_timeline_fd = acquire_timeline.export_timeline_fd()?;
    let release_timeline_fd = release_timeline.export_timeline_fd()?;
    let sync_acquire_timeline = syncobj.import_timeline(acquire_timeline_fd.as_fd(), &qh, ());
    let sync_release_timeline = syncobj.import_timeline(release_timeline_fd.as_fd(), &qh, ());
    let first_buffer = create_test_dmabuf_buffer_with_size(&dmabuf, &qh, 0xff44_4444, 332, 242)?;
    let second_buffer = create_test_dmabuf_buffer_with_size(&dmabuf, &qh, 0xff55_5555, 372, 272)?;

    surface.commit();
    connection.flush()?;
    queue.roundtrip(&mut RegistryTestState::default())?;
    acquire_timeline.signal_point(1)?;
    xdg_surface.set_window_geometry(16, 10, 300, 200);
    sync_surface.set_acquire_point(&sync_acquire_timeline, 0, 1);
    sync_surface.set_release_point(&sync_release_timeline, 0, 2);
    surface.attach(Some(&first_buffer), 0, 0);
    surface.damage_buffer(0, 0, 332, 242);
    surface.commit();
    connection.flush()?;

    let mut state = RegistryTestState::default();
    queue.roundtrip(&mut state)?;
    commands.send(ServerCommand::BeginResize {
        x: f64::from(render::FIRST_SURFACE_OFFSET.0) + 200.0,
        y: f64::from(render::FIRST_SURFACE_OFFSET.1) + 120.0,
    })?;
    commands.send(ServerCommand::UpdateInteraction {
        x: f64::from(render::FIRST_SURFACE_OFFSET.0) + 240.0,
        y: f64::from(render::FIRST_SURFACE_OFFSET.1) + 150.0,
    })?;
    commands.send(ServerCommand::PresentFrame)?;
    wait_for_server_commands(commands);
    queue.roundtrip(&mut state)?;
    let before_blocked_commit = capture_renderable_surface_snapshot(commands);
    let before_blocked_geometry = capture_committed_window_geometry(commands);

    xdg_surface.set_window_geometry(16, 30, 1_000, 800);
    sync_surface.set_acquire_point(&sync_acquire_timeline, 0, 3);
    sync_surface.set_release_point(&sync_release_timeline, 0, 4);
    surface.attach(Some(&second_buffer), 0, 0);
    surface.damage_buffer(0, 0, 372, 272);
    surface.commit();
    connection.flush()?;
    queue.roundtrip(&mut state)?;
    commands.send(ServerCommand::UpdateInteraction {
        x: f64::from(render::FIRST_SURFACE_OFFSET.0) + 260.0,
        y: f64::from(render::FIRST_SURFACE_OFFSET.1) + 165.0,
    })?;
    wait_for_server_commands(commands);
    let while_acquire_blocked = capture_renderable_surface_snapshot(commands);
    let blocked_geometry = capture_committed_window_geometry(commands);

    acquire_timeline.signal_point(3)?;
    commands.send(ServerCommand::PresentFrame)?;
    wait_for_server_commands(commands);
    let after_acquire_ready = capture_renderable_surface_snapshot(commands);
    let after_acquire_geometry = capture_committed_window_geometry(commands);

    commands.send(ServerCommand::EndInteraction)?;
    wait_for_server_commands(commands);
    Ok(ExplicitSyncWindowGeometrySnapshots {
        before_blocked_commit,
        before_blocked_geometry,
        while_acquire_blocked,
        blocked_geometry,
        after_acquire_ready,
        after_acquire_geometry,
    })
}

pub(in crate::compositor::tests) fn create_test_dmabuf_buffer(
    dmabuf: &client_zwp_linux_dmabuf_v1::ZwpLinuxDmabufV1,
    qh: &QueueHandle<RegistryTestState>,
    pixel: u32,
) -> Result<client_wl_buffer::WlBuffer, Box<dyn std::error::Error>> {
    create_test_dmabuf_buffer_with_size(dmabuf, qh, pixel, 2, 2)
}

pub(in crate::compositor::tests) fn create_test_dmabuf_buffer_with_size(
    dmabuf: &client_zwp_linux_dmabuf_v1::ZwpLinuxDmabufV1,
    qh: &QueueHandle<RegistryTestState>,
    pixel: u32,
    width: i32,
    height: i32,
) -> Result<client_wl_buffer::WlBuffer, Box<dyn std::error::Error>> {
    create_test_dmabuf_buffer_with_format(
        dmabuf,
        qh,
        pixel,
        width,
        height,
        DrmFormat::ARGB8888_FOURCC,
    )
}

fn create_test_dmabuf_buffer_with_format(
    dmabuf: &client_zwp_linux_dmabuf_v1::ZwpLinuxDmabufV1,
    qh: &QueueHandle<RegistryTestState>,
    pixel: u32,
    width: i32,
    height: i32,
    format: u32,
) -> Result<client_wl_buffer::WlBuffer, Box<dyn std::error::Error>> {
    let pixels = vec![pixel; usize::try_from(width.saturating_mul(height))?];
    let file = create_test_shm_file(&pixels)?;
    let stride = u32::try_from(width.saturating_mul(4))?;
    let params = dmabuf.create_params(qh, ());
    params.add(file.as_fd(), 0, 0, stride, 0, 0);
    Ok(params.create_immed(
        width,
        height,
        format,
        client_zwp_linux_buffer_params_v1::Flags::empty(),
        qh,
        (),
    ))
}

pub(in crate::compositor::tests) fn create_test_xrgb_dmabuf_buffer_with_size(
    dmabuf: &client_zwp_linux_dmabuf_v1::ZwpLinuxDmabufV1,
    qh: &QueueHandle<RegistryTestState>,
    pixel: u32,
    width: i32,
    height: i32,
) -> Result<client_wl_buffer::WlBuffer, Box<dyn std::error::Error>> {
    create_test_dmabuf_buffer_with_format(
        dmabuf,
        qh,
        pixel,
        width,
        height,
        DrmFormat::XRGB8888_FOURCC,
    )
}

pub(in crate::compositor::tests) fn create_test_xbgr_dmabuf_buffer_with_size(
    dmabuf: &client_zwp_linux_dmabuf_v1::ZwpLinuxDmabufV1,
    qh: &QueueHandle<RegistryTestState>,
    pixel: u32,
    width: i32,
    height: i32,
) -> Result<client_wl_buffer::WlBuffer, Box<dyn std::error::Error>> {
    create_test_dmabuf_buffer_with_format(
        dmabuf,
        qh,
        pixel,
        width,
        height,
        DrmFormat::XBGR8888_FOURCC,
    )
}

pub(in crate::compositor::tests) fn create_fullscreen_identity_viewport_xrgb_dmabuf(
    socket_path: &PathBuf,
    commands: &Sender<ServerCommand>,
) -> Result<RegistryTestState, Box<dyn std::error::Error>> {
    create_viewport_dmabuf(
        socket_path,
        commands,
        Some((0.0, 0.0, 1280.0, 800.0)),
        Some((1280, 800)),
        true,
        DrmFormat::XRGB8888_FOURCC,
    )
}

pub(in crate::compositor::tests) fn create_fullscreen_identity_viewport_argb_dmabuf(
    socket_path: &PathBuf,
    commands: &Sender<ServerCommand>,
) -> Result<RegistryTestState, Box<dyn std::error::Error>> {
    create_viewport_dmabuf(
        socket_path,
        commands,
        Some((0.0, 0.0, 1280.0, 800.0)),
        Some((1280, 800)),
        true,
        DrmFormat::ARGB8888_FOURCC,
    )
}

pub(in crate::compositor::tests) fn create_fullscreen_dmabuf_subsurface_scanout_source(
    socket_path: &PathBuf,
    commands: &Sender<ServerCommand>,
) -> Result<(RegistryTestState, u32, u32), Box<dyn std::error::Error>> {
    let stream = UnixStream::connect(socket_path)?;
    let connection = Connection::from_socket(stream)?;
    let (globals, mut queue) = registry_queue_init::<RegistryTestState>(&connection)?;
    let qh = queue.handle();
    let compositor: client_wl_compositor::WlCompositor = globals.bind(&qh, 1..=6, ())?;
    let wm_base: client_xdg_wm_base::XdgWmBase = globals.bind(&qh, 1..=6, ())?;
    let dmabuf: client_zwp_linux_dmabuf_v1::ZwpLinuxDmabufV1 = globals.bind(&qh, 3..=3, ())?;
    let subcompositor: client_wl_subcompositor::WlSubcompositor = globals.bind(&qh, 1..=1, ())?;
    let viewporter: client_wp_viewporter::WpViewporter = globals.bind(&qh, 1..=1, ())?;
    let width = 1280;
    let height = 800;
    let root = compositor.create_surface(&qh, ());
    let xdg_surface = wm_base.get_xdg_surface(&root, &qh, ());
    let toplevel = xdg_surface.get_toplevel(&qh, ());
    let child = compositor.create_surface(&qh, ());
    let subsurface = subcompositor.get_subsurface(&child, &root, &qh, ());
    subsurface.set_position(0, 0);
    let root_viewport = viewporter.get_viewport(&root, &qh, ());
    root_viewport.set_source(0.0, 0.0, f64::from(width), f64::from(height));
    root_viewport.set_destination(width, height);
    let child_viewport = viewporter.get_viewport(&child, &qh, ());
    child_viewport.set_source(0.0, 0.0, f64::from(width), f64::from(height));
    child_viewport.set_destination(width, height);
    toplevel.set_app_id("oblivion.fullscreen-subsurface-scanout-test".to_string());
    toplevel.set_fullscreen(None);
    root.commit();
    connection.flush()?;
    let mut state = RegistryTestState::default();
    queue.roundtrip(&mut state)?;

    let root_buffer = create_test_dmabuf_buffer_with_format(
        &dmabuf,
        &qh,
        0xff22_4466,
        width,
        height,
        DrmFormat::XRGB8888_FOURCC,
    )?;
    let child_buffer = create_test_dmabuf_buffer_with_format(
        &dmabuf,
        &qh,
        0xff66_4422,
        width,
        height,
        DrmFormat::XRGB8888_FOURCC,
    )?;
    root.attach(Some(&root_buffer), 0, 0);
    root.damage_buffer(0, 0, width, height);
    child.attach(Some(&child_buffer), 0, 0);
    child.damage_buffer(0, 0, width, height);
    child.commit();
    root.commit();
    connection.flush()?;
    queue.roundtrip(&mut state)?;
    wait_for_server_commands(commands);

    let snapshots = super::server_runtime::capture_renderable_surface_snapshot(commands);
    let root_surface_id = snapshots
        .iter()
        .find(|surface| {
            surface.parent_surface_id.is_none()
                && surface.width == width as u32
                && surface.height == height as u32
        })
        .expect("server should publish the fullscreen root surface")
        .surface_id;
    let child_surface_id = snapshots
        .iter()
        .find(|surface| {
            surface.parent_surface_id == Some(root_surface_id)
                && surface.width == width as u32
                && surface.height == height as u32
        })
        .expect("server should publish the DMABUF child surface")
        .surface_id;
    commands.send(ServerCommand::CancelRootPresentationProperties { root_surface_id })?;
    wait_for_server_commands(commands);
    retain_live_test_connection(connection);
    Ok((state, root_surface_id, child_surface_id))
}

pub(in crate::compositor::tests) fn create_normal_identity_viewport_xrgb_dmabuf(
    socket_path: &PathBuf,
    commands: &Sender<ServerCommand>,
) -> Result<RegistryTestState, Box<dyn std::error::Error>> {
    create_viewport_dmabuf(
        socket_path,
        commands,
        Some((0.0, 0.0, 1280.0, 800.0)),
        Some((1280, 800)),
        false,
        DrmFormat::XRGB8888_FOURCC,
    )
}

pub(in crate::compositor::tests) fn create_normal_identity_viewport_argb_dmabuf(
    socket_path: &PathBuf,
    commands: &Sender<ServerCommand>,
) -> Result<RegistryTestState, Box<dyn std::error::Error>> {
    create_viewport_dmabuf(
        socket_path,
        commands,
        Some((0.0, 0.0, 1280.0, 800.0)),
        Some((1280, 800)),
        false,
        DrmFormat::ARGB8888_FOURCC,
    )
}

pub(in crate::compositor::tests) fn create_fullscreen_viewport_xrgb_dmabuf(
    socket_path: &PathBuf,
    commands: &Sender<ServerCommand>,
    source: Option<(f64, f64, f64, f64)>,
    destination: Option<(i32, i32)>,
) -> Result<RegistryTestState, Box<dyn std::error::Error>> {
    create_viewport_dmabuf(
        socket_path,
        commands,
        source,
        destination,
        true,
        DrmFormat::XRGB8888_FOURCC,
    )
}

pub(in crate::compositor::tests) fn create_fullscreen_identity_viewport_xbgr_dmabuf(
    socket_path: &PathBuf,
    commands: &Sender<ServerCommand>,
) -> Result<RegistryTestState, Box<dyn std::error::Error>> {
    create_viewport_dmabuf(
        socket_path,
        commands,
        Some((0.0, 0.0, 1280.0, 800.0)),
        Some((1280, 800)),
        true,
        DrmFormat::XBGR8888_FOURCC,
    )
}

fn create_viewport_dmabuf(
    socket_path: &PathBuf,
    commands: &Sender<ServerCommand>,
    source: Option<(f64, f64, f64, f64)>,
    destination: Option<(i32, i32)>,
    fullscreen: bool,
    format: u32,
) -> Result<RegistryTestState, Box<dyn std::error::Error>> {
    let stream = UnixStream::connect(socket_path)?;
    let connection = Connection::from_socket(stream)?;
    let (globals, mut queue) = registry_queue_init::<RegistryTestState>(&connection)?;
    let qh = queue.handle();
    let compositor: client_wl_compositor::WlCompositor = globals.bind(&qh, 1..=6, ())?;
    let wm_base: client_xdg_wm_base::XdgWmBase = globals.bind(&qh, 1..=6, ())?;
    let dmabuf: client_zwp_linux_dmabuf_v1::ZwpLinuxDmabufV1 = globals.bind(&qh, 3..=3, ())?;
    let viewporter: client_wp_viewporter::WpViewporter = globals.bind(&qh, 1..=1, ())?;
    let width = 1280;
    let height = 800;
    let surface = compositor.create_surface(&qh, ());
    let xdg_surface = wm_base.get_xdg_surface(&surface, &qh, ());
    let toplevel = xdg_surface.get_toplevel(&qh, ());
    let viewport = viewporter.get_viewport(&surface, &qh, ());
    if let Some((x, y, width, height)) = source {
        viewport.set_source(x, y, width, height);
    }
    if let Some((width, height)) = destination {
        viewport.set_destination(width, height);
    }
    toplevel.set_app_id("oblivion.identity-viewport-test".to_string());
    if fullscreen {
        toplevel.set_fullscreen(None);
    }
    surface.commit();
    connection.flush()?;
    let mut state = RegistryTestState::default();
    queue.roundtrip(&mut state)?;

    let buffer =
        create_test_dmabuf_buffer_with_format(&dmabuf, &qh, 0xff22_4466, width, height, format)?;
    surface.attach(Some(&buffer), 0, 0);
    surface.damage_buffer(0, 0, width, height);
    surface.commit();
    connection.flush()?;
    queue.roundtrip(&mut state)?;
    wait_for_server_commands(commands);
    commands.send(ServerCommand::CancelRootPresentationProperties {
        root_surface_id: surface.id().protocol_id(),
    })?;
    wait_for_server_commands(commands);
    retain_live_test_connection(connection);
    Ok(state)
}

pub(in crate::compositor::tests) fn test_syncobj_device() -> Option<DrmSyncobjDevice> {
    DrmSyncobjDevice::open_available()
}

pub(in crate::compositor::tests) fn create_client_toplevel_with_shm_buffer(
    socket_path: &PathBuf,
) -> Result<(), Box<dyn std::error::Error>> {
    let stream = UnixStream::connect(socket_path)?;
    let connection = Connection::from_socket(stream)?;
    let (globals, mut queue) = registry_queue_init::<RegistryTestState>(&connection)?;
    let qh = queue.handle();

    let compositor: client_wl_compositor::WlCompositor = globals.bind(&qh, 1..=6, ())?;
    let wm_base: client_xdg_wm_base::XdgWmBase = globals.bind(&qh, 1..=6, ())?;
    let shm: client_wl_shm::WlShm = globals.bind(&qh, 1..=1, ())?;
    let file = create_test_shm_file(&[0xffff_0000, 0xff00_ff00, 0xff00_00ff, 0xffff_ffff])?;
    let pool = shm.create_pool(file.as_fd(), 16, &qh, ());
    let buffer = pool.create_buffer(0, 2, 2, 8, client_wl_shm::Format::Argb8888, &qh, ());
    let surface = compositor.create_surface(&qh, ());
    let xdg_surface = wm_base.get_xdg_surface(&surface, &qh, ());
    let toplevel = xdg_surface.get_toplevel(&qh, ());

    toplevel.set_app_id("oblivion.buffer-test".to_string());
    commit_initial_xdg_handshake(&surface, &connection, &mut queue)?;
    surface.attach(Some(&buffer), 0, 0);
    surface.damage_buffer(0, 0, 2, 2);
    surface.commit();
    connection.flush()?;
    queue.roundtrip(&mut RegistryTestState::default())?;
    Ok(())
}

pub(in crate::compositor::tests) fn create_client_toplevel_with_shm_damage_only_update(
    socket_path: &PathBuf,
) -> Result<(), Box<dyn std::error::Error>> {
    create_client_toplevel_with_repeated_shm_damage_only_updates(socket_path, 1)
}

pub(in crate::compositor::tests) fn create_client_toplevel_with_reused_shm_buffer(
    socket_path: &PathBuf,
) -> Result<RegistryTestState, Box<dyn std::error::Error>> {
    let stream = UnixStream::connect(socket_path)?;
    let connection = Connection::from_socket(stream)?;
    let (globals, mut queue) = registry_queue_init::<RegistryTestState>(&connection)?;
    let qh = queue.handle();

    let compositor: client_wl_compositor::WlCompositor = globals.bind(&qh, 1..=6, ())?;
    let wm_base: client_xdg_wm_base::XdgWmBase = globals.bind(&qh, 1..=6, ())?;
    let shm: client_wl_shm::WlShm = globals.bind(&qh, 1..=1, ())?;
    let mut buffer = TestShmBuffer::new(&shm, &qh, 2, 2)?;
    let surface = compositor.create_surface(&qh, ());
    let xdg_surface = wm_base.get_xdg_surface(&surface, &qh, ());
    let _toplevel = xdg_surface.get_toplevel(&qh, ());

    commit_initial_xdg_handshake(&surface, &connection, &mut queue)?;
    buffer.attach(&surface, 2, 2);
    surface.commit();
    connection.flush()?;
    let mut state = RegistryTestState::default();
    queue.roundtrip(&mut state)?;
    assert_eq!(state.buffer_release_count, 1);

    buffer.write_pixels(&[0xffaa_0000, 0xff00_aa00, 0xff00_00aa, 0xffaa_aa00])?;
    buffer.attach(&surface, 2, 2);
    surface.commit();
    connection.flush()?;
    queue.roundtrip(&mut state)?;
    Ok(state)
}

pub(in crate::compositor::tests) fn create_client_toplevel_with_invalid_shm_buffer(
    socket_path: &PathBuf,
) -> Result<RegistryTestState, Box<dyn std::error::Error>> {
    let stream = UnixStream::connect(socket_path)?;
    let connection = Connection::from_socket(stream)?;
    let (globals, mut queue) = registry_queue_init::<RegistryTestState>(&connection)?;
    let qh = queue.handle();

    let compositor: client_wl_compositor::WlCompositor = globals.bind(&qh, 1..=6, ())?;
    let wm_base: client_xdg_wm_base::XdgWmBase = globals.bind(&qh, 1..=6, ())?;
    let shm: client_wl_shm::WlShm = globals.bind(&qh, 1..=1, ())?;
    let mut buffer = TestShmBuffer::new(&shm, &qh, 2, 2)?;
    let surface = compositor.create_surface(&qh, ());
    let xdg_surface = wm_base.get_xdg_surface(&surface, &qh, ());
    let _toplevel = xdg_surface.get_toplevel(&qh, ());

    commit_initial_xdg_handshake(&surface, &connection, &mut queue)?;
    buffer.truncate_backing()?;
    buffer.attach(&surface, 2, 2);
    surface.commit();
    connection.flush()?;
    let mut state = RegistryTestState::default();
    queue.roundtrip(&mut state)?;
    Ok(state)
}

pub(in crate::compositor::tests) fn create_unassigned_shm_surface_then_adopt_toplevel(
    socket_path: &PathBuf,
) -> Result<RegistryTestState, Box<dyn std::error::Error>> {
    let stream = UnixStream::connect(socket_path)?;
    let connection = Connection::from_socket(stream)?;
    let (globals, mut queue) = registry_queue_init::<RegistryTestState>(&connection)?;
    let qh = queue.handle();

    let compositor: client_wl_compositor::WlCompositor = globals.bind(&qh, 1..=6, ())?;
    let wm_base: client_xdg_wm_base::XdgWmBase = globals.bind(&qh, 1..=6, ())?;
    let subcompositor: client_wl_subcompositor::WlSubcompositor = globals.bind(&qh, 1..=1, ())?;
    let shm: client_wl_shm::WlShm = globals.bind(&qh, 1..=1, ())?;
    let parent = compositor.create_surface(&qh, ());
    let parent_xdg_surface = wm_base.get_xdg_surface(&parent, &qh, ());
    let _parent_toplevel = parent_xdg_surface.get_toplevel(&qh, ());
    commit_initial_xdg_handshake(&parent, &connection, &mut queue)?;
    commit_test_buffered_surface(&parent, &shm, &qh, 2, 2)?;
    connection.flush()?;
    queue.roundtrip(&mut RegistryTestState::default())?;

    let buffer = TestShmBuffer::new(&shm, &qh, 2, 2)?;
    let surface = compositor.create_surface(&qh, ());

    buffer.attach(&surface, 2, 2);
    surface.commit();
    connection.flush()?;
    let mut state = RegistryTestState::default();
    queue.roundtrip(&mut state)?;
    assert_eq!(state.buffer_release_count, 0);

    let _subsurface = subcompositor.get_subsurface(&surface, &parent, &qh, ());
    connection.flush()?;
    queue.roundtrip(&mut state)?;
    assert_eq!(state.buffer_release_count, 0);
    parent.commit();
    connection.flush()?;
    queue.roundtrip(&mut state)?;
    assert_eq!(state.buffer_release_count, 1);
    drop(buffer);
    Ok(state)
}

pub(in crate::compositor::tests) fn create_unassigned_shm_surface_for_shutdown(
    socket_path: &PathBuf,
) -> Result<(Connection, TestShmBuffer), Box<dyn std::error::Error>> {
    let stream = UnixStream::connect(socket_path)?;
    let connection = Connection::from_socket(stream)?;
    let (globals, mut queue) = registry_queue_init::<RegistryTestState>(&connection)?;
    let qh = queue.handle();
    let compositor: client_wl_compositor::WlCompositor = globals.bind(&qh, 1..=6, ())?;
    let shm: client_wl_shm::WlShm = globals.bind(&qh, 1..=1, ())?;
    let buffer = TestShmBuffer::new(&shm, &qh, 2, 2)?;
    let surface = compositor.create_surface(&qh, ());

    buffer.attach(&surface, 2, 2);
    surface.commit();
    connection.flush()?;
    queue.roundtrip(&mut RegistryTestState::default())?;
    Ok((connection, buffer))
}

pub(in crate::compositor::tests) fn create_client_toplevel_with_repeated_shm_damage_only_updates(
    socket_path: &PathBuf,
    repeats: usize,
) -> Result<(), Box<dyn std::error::Error>> {
    let stream = UnixStream::connect(socket_path)?;
    let connection = Connection::from_socket(stream)?;
    let (globals, mut queue) = registry_queue_init::<RegistryTestState>(&connection)?;
    let qh = queue.handle();

    let compositor: client_wl_compositor::WlCompositor = globals.bind(&qh, 1..=6, ())?;
    let wm_base: client_xdg_wm_base::XdgWmBase = globals.bind(&qh, 1..=6, ())?;
    let shm: client_wl_shm::WlShm = globals.bind(&qh, 1..=1, ())?;
    let mut file = create_test_shm_file(&[0xff11_1111, 0xff22_2222, 0xff33_3333, 0xff44_4444])?;
    let pool = shm.create_pool(file.as_fd(), 16, &qh, ());
    let buffer = pool.create_buffer(0, 2, 2, 8, client_wl_shm::Format::Argb8888, &qh, ());
    let surface = compositor.create_surface(&qh, ());
    let xdg_surface = wm_base.get_xdg_surface(&surface, &qh, ());
    let toplevel = xdg_surface.get_toplevel(&qh, ());

    toplevel.set_app_id("oblivion.damage-only-test".to_string());
    commit_initial_xdg_handshake(&surface, &connection, &mut queue)?;
    surface.attach(Some(&buffer), 0, 0);
    surface.damage_buffer(0, 0, 2, 2);
    surface.commit();
    connection.flush()?;
    queue.roundtrip(&mut RegistryTestState::default())?;

    for _ in 0..repeats {
        file.seek(SeekFrom::Start(0))?;
        for pixel in [0xffaa_0000_u32, 0xff00_aa00, 0xff00_00aa, 0xffaa_aa00] {
            file.write_all(&pixel.to_ne_bytes())?;
        }
        file.flush()?;
        surface.damage_buffer(0, 0, 2, 2);
        surface.commit();
        connection.flush()?;
        queue.roundtrip(&mut RegistryTestState::default())?;
    }
    Ok(())
}

pub(in crate::compositor::tests) fn create_client_toplevel_with_repeated_shm_buffer_commits(
    socket_path: &PathBuf,
    repeats: usize,
) -> Result<(), Box<dyn std::error::Error>> {
    let stream = UnixStream::connect(socket_path)?;
    let connection = Connection::from_socket(stream)?;
    let (globals, mut queue) = registry_queue_init::<RegistryTestState>(&connection)?;
    let qh = queue.handle();
    let compositor: client_wl_compositor::WlCompositor = globals.bind(&qh, 1..=6, ())?;
    let wm_base: client_xdg_wm_base::XdgWmBase = globals.bind(&qh, 1..=6, ())?;
    let shm: client_wl_shm::WlShm = globals.bind(&qh, 1..=1, ())?;
    let buffers = [
        TestShmBuffer::new(&shm, &qh, 4, 4)?,
        TestShmBuffer::new(&shm, &qh, 4, 4)?,
        TestShmBuffer::new(&shm, &qh, 4, 4)?,
    ];
    let surface = compositor.create_surface(&qh, ());
    let xdg_surface = wm_base.get_xdg_surface(&surface, &qh, ());
    let _toplevel = xdg_surface.get_toplevel(&qh, ());

    commit_initial_xdg_handshake(&surface, &connection, &mut queue)?;
    xdg_surface.set_window_geometry(0, 0, 4, 4);
    buffers[0].attach_with_damage(&surface, 0, 0, 1, 1);
    surface.commit();
    connection.flush()?;
    queue.roundtrip(&mut RegistryTestState::default())?;

    for index in 0..repeats {
        xdg_surface.set_window_geometry(0, 0, 4, 4);
        buffers[index % buffers.len()].attach_with_damage(&surface, 0, 0, 1, 1);
        surface.commit();
        connection.flush()?;
        queue.roundtrip(&mut RegistryTestState::default())?;
    }
    Ok(())
}

pub(in crate::compositor::tests) fn create_client_toplevel_with_dmabuf_buffer(
    socket_path: &PathBuf,
) -> Result<(), Box<dyn std::error::Error>> {
    let stream = UnixStream::connect(socket_path)?;
    let connection = Connection::from_socket(stream)?;
    let (globals, mut queue) = registry_queue_init::<RegistryTestState>(&connection)?;
    let qh = queue.handle();

    let compositor: client_wl_compositor::WlCompositor = globals.bind(&qh, 1..=6, ())?;
    let wm_base: client_xdg_wm_base::XdgWmBase = globals.bind(&qh, 1..=6, ())?;
    let dmabuf: client_zwp_linux_dmabuf_v1::ZwpLinuxDmabufV1 = globals.bind(&qh, 3..=3, ())?;
    let file = create_test_shm_file(&[0xffff_0000, 0xff00_ff00, 0xff00_00ff, 0xffff_ffff])?;
    let params = dmabuf.create_params(&qh, ());
    params.add(file.as_fd(), 0, 0, 8, 0, 0);
    let buffer = params.create_immed(
        2,
        2,
        DRM_FORMAT_ARGB8888,
        client_zwp_linux_buffer_params_v1::Flags::empty(),
        &qh,
        (),
    );
    let surface = compositor.create_surface(&qh, ());
    let xdg_surface = wm_base.get_xdg_surface(&surface, &qh, ());
    let toplevel = xdg_surface.get_toplevel(&qh, ());

    toplevel.set_app_id("oblivion.dmabuf-test".to_string());
    commit_initial_xdg_handshake(&surface, &connection, &mut queue)?;
    surface.attach(Some(&buffer), 0, 0);
    surface.damage_buffer(0, 0, 2, 2);
    surface.commit();
    connection.flush()?;
    queue.roundtrip(&mut RegistryTestState::default())?;
    Ok(())
}

pub(in crate::compositor::tests) fn create_toplevel_with_resized_shm_pool_buffer(
    socket_path: &PathBuf,
    resized_pool_size: i32,
    buffer_offset: i32,
) -> Result<(), Box<dyn std::error::Error>> {
    let stream = UnixStream::connect(socket_path)?;
    let connection = Connection::from_socket(stream)?;
    let (globals, mut queue) = registry_queue_init::<RegistryTestState>(&connection)?;
    let qh = queue.handle();

    let compositor: client_wl_compositor::WlCompositor = globals.bind(&qh, 1..=6, ())?;
    let wm_base: client_xdg_wm_base::XdgWmBase = globals.bind(&qh, 1..=6, ())?;
    let shm: client_wl_shm::WlShm = globals.bind(&qh, 1..=1, ())?;
    let file = create_test_shm_file(&[
        0xffff_0000,
        0xff00_ff00,
        0xff00_00ff,
        0xffff_ffff,
        0xff55_0000,
        0xff00_5500,
        0xff00_0055,
        0xff55_5555,
    ])?;
    let pool = shm.create_pool(file.as_fd(), 16, &qh, ());
    pool.resize(resized_pool_size);
    let buffer = pool.create_buffer(
        buffer_offset,
        2,
        2,
        8,
        client_wl_shm::Format::Argb8888,
        &qh,
        (),
    );
    let surface = compositor.create_surface(&qh, ());
    let xdg_surface = wm_base.get_xdg_surface(&surface, &qh, ());
    let toplevel = xdg_surface.get_toplevel(&qh, ());

    toplevel.set_app_id("oblivion.shm-resize-test".to_string());
    commit_initial_xdg_handshake(&surface, &connection, &mut queue)?;
    surface.attach(Some(&buffer), 0, 0);
    surface.damage_buffer(0, 0, 2, 2);
    surface.commit();
    connection.flush()?;
    queue.roundtrip(&mut RegistryTestState::default())?;
    Ok(())
}

pub(in crate::compositor::tests) fn resize_shm_pool_to_invalid_size(
    socket_path: &PathBuf,
    resized_pool_size: i32,
) -> Result<(), Box<dyn std::error::Error>> {
    let stream = UnixStream::connect(socket_path)?;
    let connection = Connection::from_socket(stream)?;
    let (globals, queue) = registry_queue_init::<RegistryTestState>(&connection)?;
    let qh = queue.handle();

    let shm: client_wl_shm::WlShm = globals.bind(&qh, 1..=1, ())?;
    let file = create_test_shm_file(&[0xffff_0000, 0xff00_ff00, 0xff00_00ff, 0xffff_ffff])?;
    let pool = shm.create_pool(file.as_fd(), 16, &qh, ());
    pool.resize(resized_pool_size);
    connection.flush()?;
    connection.roundtrip()?;
    Ok(())
}

pub(in crate::compositor::tests) fn create_shm_pool_with_invalid_size(
    socket_path: &PathBuf,
    pool_size: i32,
) -> Result<(), Box<dyn std::error::Error>> {
    let stream = UnixStream::connect(socket_path)?;
    let connection = Connection::from_socket(stream)?;
    let (globals, queue) = registry_queue_init::<RegistryTestState>(&connection)?;
    let qh = queue.handle();

    let shm: client_wl_shm::WlShm = globals.bind(&qh, 1..=1, ())?;
    let file = create_test_shm_file(&[0xffff_0000])?;
    let _pool = shm.create_pool(file.as_fd(), pool_size, &qh, ());
    connection.flush()?;
    connection.roundtrip()?;
    Ok(())
}

pub(in crate::compositor::tests) fn create_client_toplevel_with_shm_then_dmabuf_buffer(
    socket_path: &PathBuf,
) -> Result<(), Box<dyn std::error::Error>> {
    let stream = UnixStream::connect(socket_path)?;
    let connection = Connection::from_socket(stream)?;
    let (globals, mut queue) = registry_queue_init::<RegistryTestState>(&connection)?;
    let qh = queue.handle();

    let compositor: client_wl_compositor::WlCompositor = globals.bind(&qh, 1..=6, ())?;
    let wm_base: client_xdg_wm_base::XdgWmBase = globals.bind(&qh, 1..=6, ())?;
    let shm: client_wl_shm::WlShm = globals.bind(&qh, 1..=1, ())?;
    let dmabuf: client_zwp_linux_dmabuf_v1::ZwpLinuxDmabufV1 = globals.bind(&qh, 3..=3, ())?;

    let shm_file = create_test_shm_file(&[0xffff_0000, 0xff00_ff00, 0xff00_00ff, 0xffff_ffff])?;
    let pool = shm.create_pool(shm_file.as_fd(), 16, &qh, ());
    let shm_buffer = pool.create_buffer(0, 2, 2, 8, client_wl_shm::Format::Argb8888, &qh, ());

    let dmabuf_file = create_test_shm_file(&[0xff11_1111, 0xff22_2222, 0xff33_3333, 0xff44_4444])?;
    let params = dmabuf.create_params(&qh, ());
    params.add(dmabuf_file.as_fd(), 0, 0, 8, 0, 0);
    let dmabuf_buffer = params.create_immed(
        2,
        2,
        DRM_FORMAT_ARGB8888,
        client_zwp_linux_buffer_params_v1::Flags::empty(),
        &qh,
        (),
    );

    let surface = compositor.create_surface(&qh, ());
    let xdg_surface = wm_base.get_xdg_surface(&surface, &qh, ());
    let toplevel = xdg_surface.get_toplevel(&qh, ());
    toplevel.set_app_id("oblivion.dmabuf-switch-test".to_string());

    commit_initial_xdg_handshake(&surface, &connection, &mut queue)?;
    surface.attach(Some(&shm_buffer), 0, 0);
    surface.damage_buffer(0, 0, 2, 2);
    surface.commit();
    connection.flush()?;
    queue.roundtrip(&mut RegistryTestState::default())?;

    surface.attach(Some(&dmabuf_buffer), 0, 0);
    surface.damage_buffer(0, 0, 2, 2);
    surface.commit();
    connection.flush()?;
    queue.roundtrip(&mut RegistryTestState::default())?;
    Ok(())
}

pub(in crate::compositor::tests) fn create_client_toplevel_with_dmabuf_then_shm_and_remove(
    socket_path: &PathBuf,
    commands: &Sender<ServerCommand>,
) -> Result<RegistryTestState, Box<dyn std::error::Error>> {
    let stream = UnixStream::connect(socket_path)?;
    let connection = Connection::from_socket(stream)?;
    let (globals, mut queue) = registry_queue_init::<RegistryTestState>(&connection)?;
    let qh = queue.handle();

    let compositor: client_wl_compositor::WlCompositor = globals.bind(&qh, 1..=6, ())?;
    let wm_base: client_xdg_wm_base::XdgWmBase = globals.bind(&qh, 1..=6, ())?;
    let shm: client_wl_shm::WlShm = globals.bind(&qh, 1..=1, ())?;
    let dmabuf: client_zwp_linux_dmabuf_v1::ZwpLinuxDmabufV1 = globals.bind(&qh, 3..=3, ())?;
    let mut shm_buffer = TestShmBuffer::new(&shm, &qh, 2, 2)?;
    let dmabuf_buffer = create_test_dmabuf_buffer(&dmabuf, &qh, 0xff55_6677)?;
    let surface = compositor.create_surface(&qh, ());
    let xdg_surface = wm_base.get_xdg_surface(&surface, &qh, ());
    let _toplevel = xdg_surface.get_toplevel(&qh, ());

    commit_initial_xdg_handshake(&surface, &connection, &mut queue)?;
    shm_buffer.attach(&surface, 2, 2);
    surface.commit();
    connection.flush()?;
    let mut state = RegistryTestState::default();
    queue.roundtrip(&mut state)?;
    assert_eq!(state.buffer_release_count, 1);

    surface.attach(Some(&dmabuf_buffer), 0, 0);
    surface.damage_buffer(0, 0, 2, 2);
    surface.commit();
    connection.flush()?;
    queue.roundtrip(&mut state)?;
    commands.send(ServerCommand::PresentFrame)?;
    queue.roundtrip(&mut state)?;
    assert_eq!(state.buffer_release_count, 1);

    shm_buffer.write_pixels(&[0xff11_2233, 0xff22_3344, 0xff33_4455, 0xff44_5566])?;
    shm_buffer.attach(&surface, 2, 2);
    surface.commit();
    connection.flush()?;
    queue.roundtrip(&mut state)?;
    wait_for_server_commands(commands);
    commands.send(ServerCommand::PresentFrame)?;
    queue.roundtrip(&mut state)?;
    assert_eq!(state.buffer_release_count, 3);

    surface.attach(None, 0, 0);
    surface.commit();
    connection.flush()?;
    queue.roundtrip(&mut state)?;
    assert_eq!(state.buffer_release_count, 3);
    Ok(state)
}

type TwoBufferShmExerciseResult =
    Result<(RegistryTestState, (usize, usize, usize)), Box<dyn std::error::Error>>;

pub(in crate::compositor::tests) fn exercise_two_buffer_shm_with_pending_and_ready_batches(
    socket_path: &PathBuf,
    commands: &Sender<ServerCommand>,
) -> TwoBufferShmExerciseResult {
    let stream = UnixStream::connect(socket_path)?;
    let connection = Connection::from_socket(stream)?;
    let (globals, mut queue) = registry_queue_init::<RegistryTestState>(&connection)?;
    let qh = queue.handle();

    let compositor: client_wl_compositor::WlCompositor = globals.bind(&qh, 1..=6, ())?;
    let wm_base: client_xdg_wm_base::XdgWmBase = globals.bind(&qh, 1..=6, ())?;
    let shm: client_wl_shm::WlShm = globals.bind(&qh, 1..=1, ())?;
    let mut buffers = [
        TestShmBuffer::new(&shm, &qh, 2, 2)?,
        TestShmBuffer::new(&shm, &qh, 2, 2)?,
    ];
    let surface = compositor.create_surface(&qh, ());
    let xdg_surface = wm_base.get_xdg_surface(&surface, &qh, ());
    let _toplevel = xdg_surface.get_toplevel(&qh, ());
    commit_initial_xdg_handshake(&surface, &connection, &mut queue)?;

    buffers[0].attach(&surface, 2, 2);
    surface.commit();
    connection.flush()?;
    let mut state = RegistryTestState::default();
    queue.roundtrip(&mut state)?;
    assert_eq!(state.buffer_release_count, 1);

    wait_for_server_commands(commands);
    let (first_reply, first_receiver) = mpsc::channel();
    commands.send(ServerCommand::CaptureFrameBatch {
        frame_id: 1,
        reply: first_reply,
    })?;
    let _pending_batch = first_receiver.recv_timeout(Duration::from_secs(1))?;

    buffers[1].write_pixels(&[0xff11_2233, 0xff22_3344, 0xff33_4455, 0xff44_5566])?;
    buffers[1].attach(&surface, 2, 2);
    surface.commit();
    connection.flush()?;
    queue.roundtrip(&mut state)?;
    assert_eq!(state.buffer_release_count, 2);

    wait_for_server_commands(commands);
    let (second_reply, second_receiver) = mpsc::channel();
    commands.send(ServerCommand::CaptureFrameBatch {
        frame_id: 2,
        reply: second_reply,
    })?;
    let _ready_batch = second_receiver.recv_timeout(Duration::from_secs(1))?;
    let resource_counts = capture_shm_resource_counts(commands);
    assert_eq!(resource_counts.2, 2);

    buffers[0].write_pixels(&[0xffaa_0000, 0xff00_aa00, 0xff00_00aa, 0xffaa_aa00])?;
    buffers[0].attach(&surface, 2, 2);
    surface.commit();
    connection.flush()?;
    queue.roundtrip(&mut state)?;
    assert_eq!(state.buffer_release_count, 3);

    Ok((state, resource_counts))
}

pub(in crate::compositor::tests) fn create_client_toplevel_with_rotating_shm_buffers(
    socket_path: &PathBuf,
    commands: &Sender<ServerCommand>,
    initial_commit_has_damage: bool,
    rotate_buffers: bool,
    final_commit_has_damage: bool,
    additional_content_commits: usize,
) -> Result<(), Box<dyn std::error::Error>> {
    let stream = UnixStream::connect(socket_path)?;
    let connection = Connection::from_socket(stream)?;
    let (globals, mut queue) = registry_queue_init::<RegistryTestState>(&connection)?;
    let qh = queue.handle();

    let compositor: client_wl_compositor::WlCompositor = globals.bind(&qh, 1..=6, ())?;
    let wm_base: client_xdg_wm_base::XdgWmBase = globals.bind(&qh, 1..=6, ())?;
    let shm: client_wl_shm::WlShm = globals.bind(&qh, 1..=1, ())?;
    let buffers = [
        TestShmBuffer::new(&shm, &qh, 4, 4)?,
        TestShmBuffer::new(&shm, &qh, 4, 4)?,
        TestShmBuffer::new(&shm, &qh, 4, 4)?,
    ];
    let surface = compositor.create_surface(&qh, ());
    let xdg_surface = wm_base.get_xdg_surface(&surface, &qh, ());
    let _toplevel = xdg_surface.get_toplevel(&qh, ());

    commit_initial_xdg_handshake(&surface, &connection, &mut queue)?;
    xdg_surface.set_window_geometry(0, 0, 4, 4);
    if initial_commit_has_damage {
        buffers[0].attach(&surface, 4, 4);
    } else {
        surface.attach(Some(&buffers[0].buffer), 0, 0);
    }
    surface.commit();
    connection.flush()?;
    queue.roundtrip(&mut RegistryTestState::default())?;

    if !rotate_buffers {
        retain_live_test_connection(connection);
        return Ok(());
    }

    commands.send(ServerCommand::MarkRenderDamagePresented)?;
    wait_for_server_commands(commands);

    xdg_surface.set_window_geometry(0, 0, 4, 4);
    buffers[1].attach_with_damage(&surface, 0, 0, 1, 1);
    surface.commit();
    connection.flush()?;
    queue.roundtrip(&mut RegistryTestState::default())?;
    commands.send(ServerCommand::MarkRenderDamagePresented)?;
    wait_for_server_commands(commands);

    xdg_surface.set_window_geometry(0, 0, 4, 4);
    buffers[2].attach_with_damage(&surface, 0, 0, 1, 1);
    surface.commit();
    connection.flush()?;
    queue.roundtrip(&mut RegistryTestState::default())?;
    commands.send(ServerCommand::MarkRenderDamagePresented)?;
    wait_for_server_commands(commands);

    xdg_surface.set_window_geometry(0, 0, 4, 4);
    surface.attach(Some(&buffers[0].buffer), 0, 0);
    if final_commit_has_damage {
        surface.damage_buffer(0, 0, 1, 1);
    }
    surface.commit();
    connection.flush()?;
    queue.roundtrip(&mut RegistryTestState::default())?;
    for index in 0..additional_content_commits {
        xdg_surface.set_window_geometry(0, 0, 4, 4);
        buffers[index % buffers.len()].attach_with_damage(&surface, 0, 0, 1, 1);
        surface.commit();
        connection.flush()?;
        queue.roundtrip(&mut RegistryTestState::default())?;
        commands.send(ServerCommand::MarkRenderDamagePresented)?;
        wait_for_server_commands(commands);
    }
    retain_live_test_connection(connection);
    Ok(())
}

pub(in crate::compositor::tests) fn create_client_popup_with_rotating_shm_buffers(
    socket_path: &PathBuf,
    commands: &Sender<ServerCommand>,
    content_commits: usize,
) -> Result<(), Box<dyn std::error::Error>> {
    let stream = UnixStream::connect(socket_path)?;
    let connection = Connection::from_socket(stream)?;
    let (globals, mut queue) = registry_queue_init::<RegistryTestState>(&connection)?;
    let qh = queue.handle();
    let compositor: client_wl_compositor::WlCompositor = globals.bind(&qh, 1..=6, ())?;
    let wm_base: client_xdg_wm_base::XdgWmBase = globals.bind(&qh, 1..=6, ())?;
    let shm: client_wl_shm::WlShm = globals.bind(&qh, 1..=1, ())?;
    let mut state = RegistryTestState::default();

    let parent = compositor.create_surface(&qh, ());
    let parent_xdg_surface = wm_base.get_xdg_surface(&parent, &qh, ());
    let _parent_toplevel = parent_xdg_surface.get_toplevel(&qh, ());
    parent_xdg_surface.set_window_geometry(0, 0, 120, 90);
    parent.commit();
    connection.flush()?;
    queue.roundtrip(&mut state)?;
    let parent_buffer = TestShmBuffer::new(&shm, &qh, 120, 90)?;
    parent_buffer.attach(&parent, 120, 90);
    parent.commit();
    connection.flush()?;
    queue.roundtrip(&mut state)?;
    commands.send(ServerCommand::MarkRenderDamagePresented)?;
    wait_for_server_commands(commands);

    let popup_surface = compositor.create_surface(&qh, ());
    let popup_xdg_surface = wm_base.get_xdg_surface(&popup_surface, &qh, ());
    let positioner = wm_base.create_positioner(&qh, ());
    positioner.set_size(40, 30);
    positioner.set_anchor_rect(10, 20, 1, 1);
    positioner.set_anchor(client_xdg_positioner::Anchor::TopLeft);
    positioner.set_gravity(client_xdg_positioner::Gravity::BottomRight);
    let _popup = popup_xdg_surface.get_popup(Some(&parent_xdg_surface), &positioner, &qh, ());
    popup_surface.commit();
    connection.flush()?;
    queue.roundtrip(&mut state)?;
    popup_xdg_surface.set_window_geometry(0, 0, 40, 30);

    let buffers = [
        TestShmBuffer::new(&shm, &qh, 40, 30)?,
        TestShmBuffer::new(&shm, &qh, 40, 30)?,
        TestShmBuffer::new(&shm, &qh, 40, 30)?,
    ];
    buffers[0].attach(&popup_surface, 40, 30);
    popup_surface.commit();
    connection.flush()?;
    queue.roundtrip(&mut state)?;
    commands.send(ServerCommand::MarkRenderDamagePresented)?;
    wait_for_server_commands(commands);

    for index in 0..content_commits {
        popup_xdg_surface.set_window_geometry(0, 0, 40, 30);
        buffers[index % buffers.len()].attach_with_damage(&popup_surface, 0, 0, 1, 1);
        popup_surface.commit();
        connection.flush()?;
        queue.roundtrip(&mut state)?;
        commands.send(ServerCommand::MarkRenderDamagePresented)?;
        wait_for_server_commands(commands);
    }
    retain_live_test_connection(connection);
    Ok(())
}

pub(in crate::compositor::tests) fn create_client_toplevel_with_sized_shm_buffer(
    socket_path: &PathBuf,
    width: usize,
    height: usize,
) -> Result<(), Box<dyn std::error::Error>> {
    create_client_toplevel_with_app_id_and_sized_shm_buffer(
        socket_path,
        "oblivion.buffer-test",
        width,
        height,
    )
}

pub(in crate::compositor::tests) fn create_client_toplevel_with_app_id_and_sized_shm_buffer(
    socket_path: &PathBuf,
    app_id: &str,
    width: usize,
    height: usize,
) -> Result<(), Box<dyn std::error::Error>> {
    let stream = UnixStream::connect(socket_path)?;
    let connection = Connection::from_socket(stream)?;
    let (globals, mut queue) = registry_queue_init::<RegistryTestState>(&connection)?;
    let qh = queue.handle();

    let compositor: client_wl_compositor::WlCompositor = globals.bind(&qh, 1..=6, ())?;
    let wm_base: client_xdg_wm_base::XdgWmBase = globals.bind(&qh, 1..=6, ())?;
    let shm: client_wl_shm::WlShm = globals.bind(&qh, 1..=1, ())?;
    let (surface, _xdg_surface, toplevel) =
        create_test_buffered_toplevel(&compositor, &wm_base, &shm, &qh, width, height)?;

    toplevel.set_app_id(app_id.to_string());
    surface.commit();
    connection.flush()?;
    queue.roundtrip(&mut RegistryTestState::default())?;
    retain_live_test_connection(connection);
    Ok(())
}

pub(in crate::compositor::tests) fn create_two_live_client_toplevels_and_capture_surface_count(
    socket_path: &PathBuf,
    commands: &Sender<ServerCommand>,
) -> Result<usize, Box<dyn std::error::Error>> {
    let mut first = LiveTestClient::connect(socket_path)?;
    first.create_toplevel("oblivion.client-one", 2, 2)?;
    let mut second = LiveTestClient::connect(socket_path)?;
    second.create_toplevel("oblivion.client-two", 3, 2)?;
    wait_for_server_commands(commands);
    let count = capture_renderable_surface_count(commands);
    drop((first, second));
    Ok(count)
}

pub(in crate::compositor::tests) struct LiveTestClient {
    connection: Connection,
    queue: wayland_client::EventQueue<RegistryTestState>,
    compositor: client_wl_compositor::WlCompositor,
    wm_base: client_xdg_wm_base::XdgWmBase,
    shm: client_wl_shm::WlShm,
}

impl LiveTestClient {
    pub(in crate::compositor::tests) fn connect(
        socket_path: &PathBuf,
    ) -> Result<Self, Box<dyn std::error::Error>> {
        let stream = UnixStream::connect(socket_path)?;
        let connection = Connection::from_socket(stream)?;
        let (globals, queue) = registry_queue_init::<RegistryTestState>(&connection)?;
        let qh = queue.handle();
        let compositor: client_wl_compositor::WlCompositor = globals.bind(&qh, 1..=6, ())?;
        let wm_base: client_xdg_wm_base::XdgWmBase = globals.bind(&qh, 1..=6, ())?;
        let shm: client_wl_shm::WlShm = globals.bind(&qh, 1..=1, ())?;
        Ok(Self {
            connection,
            queue,
            compositor,
            wm_base,
            shm,
        })
    }

    fn create_toplevel(
        &mut self,
        app_id: &str,
        width: usize,
        height: usize,
    ) -> Result<(), Box<dyn std::error::Error>> {
        let _surface = self.create_toplevel_surface(app_id, width, height)?;
        Ok(())
    }

    pub(in crate::compositor::tests) fn create_toplevel_surface(
        &mut self,
        app_id: &str,
        width: usize,
        height: usize,
    ) -> Result<client_wl_surface::WlSurface, Box<dyn std::error::Error>> {
        let qh = self.queue.handle();
        let (surface, _xdg_surface, toplevel) = create_test_buffered_toplevel(
            &self.compositor,
            &self.wm_base,
            &self.shm,
            &qh,
            width,
            height,
        )?;
        toplevel.set_app_id(app_id.to_string());
        surface.commit();
        self.connection.flush()?;
        self.queue.roundtrip(&mut RegistryTestState::default())?;
        Ok(surface)
    }

    pub(in crate::compositor::tests) fn commit_surface(
        &self,
        surface: &client_wl_surface::WlSurface,
        width: usize,
        height: usize,
    ) -> Result<(), Box<dyn std::error::Error>> {
        let qh = self.queue.handle();
        commit_test_buffered_surface(surface, &self.shm, &qh, width, height)?;
        self.connection.flush()?;
        self.connection.roundtrip()?;
        Ok(())
    }

    pub(in crate::compositor::tests) fn unmap_surface(
        &self,
        surface: &client_wl_surface::WlSurface,
    ) -> Result<(), Box<dyn std::error::Error>> {
        surface.attach(None, 0, 0);
        surface.commit();
        self.connection.flush()?;
        self.connection.roundtrip()?;
        Ok(())
    }
}

pub(in crate::compositor::tests) fn create_test_buffered_toplevel(
    compositor: &client_wl_compositor::WlCompositor,
    wm_base: &client_xdg_wm_base::XdgWmBase,
    shm: &client_wl_shm::WlShm,
    qh: &QueueHandle<RegistryTestState>,
    width: usize,
    height: usize,
) -> Result<
    (
        client_wl_surface::WlSurface,
        client_xdg_surface::XdgSurface,
        client_xdg_toplevel::XdgToplevel,
    ),
    Box<dyn std::error::Error>,
> {
    let surface = compositor.create_surface(qh, ());
    let xdg_surface = wm_base.get_xdg_surface(&surface, qh, ());
    let toplevel = xdg_surface.get_toplevel(qh, ());
    let buffer = TestShmBuffer::new(shm, qh, width, height)?;
    register_initial_xdg_test_buffer(&xdg_surface, &surface, buffer, width as i32, height as i32);
    Ok((surface, xdg_surface, toplevel))
}

pub(in crate::compositor::tests) fn commit_test_buffered_surface(
    surface: &client_wl_surface::WlSurface,
    shm: &client_wl_shm::WlShm,
    qh: &QueueHandle<RegistryTestState>,
    width: usize,
    height: usize,
) -> Result<(), Box<dyn std::error::Error>> {
    let buffer = attach_test_buffered_surface(surface, shm, qh, width, height)?;
    surface.commit();
    drop(buffer);
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub(in crate::compositor::tests) fn commit_test_buffered_surface_after_initial_configure(
    surface: &client_wl_surface::WlSurface,
    shm: &client_wl_shm::WlShm,
    qh: &QueueHandle<RegistryTestState>,
    connection: &Connection,
    queue: &mut EventQueue<RegistryTestState>,
    state: &mut RegistryTestState,
    width: usize,
    height: usize,
) -> Result<(), Box<dyn std::error::Error>> {
    surface.commit();
    connection.flush()?;
    queue.roundtrip(state)?;
    commit_test_buffered_surface(surface, shm, qh, width, height)
}

#[allow(clippy::too_many_arguments)]
pub(in crate::compositor::tests) fn commit_test_buffered_surface_after_configure(
    surface: &client_wl_surface::WlSurface,
    shm: &client_wl_shm::WlShm,
    qh: &QueueHandle<RegistryTestState>,
    connection: &Connection,
    queue: &mut EventQueue<RegistryTestState>,
    state: &mut RegistryTestState,
    width: usize,
    height: usize,
) -> Result<(), Box<dyn std::error::Error>> {
    connection.flush()?;
    queue.roundtrip(state)?;
    commit_test_buffered_surface(surface, shm, qh, width, height)
}

pub(in crate::compositor::tests) fn attach_test_buffered_surface(
    surface: &client_wl_surface::WlSurface,
    shm: &client_wl_shm::WlShm,
    qh: &QueueHandle<RegistryTestState>,
    width: usize,
    height: usize,
) -> Result<TestShmBuffer, Box<dyn std::error::Error>> {
    let buffer = TestShmBuffer::new(shm, qh, width, height)?;
    buffer.attach(surface, width, height);
    Ok(buffer)
}

pub(in crate::compositor::tests) fn create_client_toplevel_with_positioned_subsurface_buffer(
    socket_path: &PathBuf,
) -> Result<(), Box<dyn std::error::Error>> {
    let stream = UnixStream::connect(socket_path)?;
    let connection = Connection::from_socket(stream)?;
    let (globals, mut queue) = registry_queue_init::<RegistryTestState>(&connection)?;
    let qh = queue.handle();

    let compositor: client_wl_compositor::WlCompositor = globals.bind(&qh, 1..=6, ())?;
    let wm_base: client_xdg_wm_base::XdgWmBase = globals.bind(&qh, 1..=6, ())?;
    let subcompositor: client_wl_subcompositor::WlSubcompositor = globals.bind(&qh, 1..=1, ())?;
    let shm: client_wl_shm::WlShm = globals.bind(&qh, 1..=1, ())?;

    let parent_file = create_test_shm_file(&[0xffff_0000, 0xff00_ff00, 0xff00_00ff, 0xffff_ffff])?;
    let parent_pool = shm.create_pool(parent_file.as_fd(), 16, &qh, ());
    let parent_buffer =
        parent_pool.create_buffer(0, 2, 2, 8, client_wl_shm::Format::Argb8888, &qh, ());

    let child_file = create_test_shm_file(&[0xffff_ffff])?;
    let child_pool = shm.create_pool(child_file.as_fd(), 4, &qh, ());
    let child_buffer =
        child_pool.create_buffer(0, 1, 1, 4, client_wl_shm::Format::Argb8888, &qh, ());

    let parent = compositor.create_surface(&qh, ());
    let xdg_surface = wm_base.get_xdg_surface(&parent, &qh, ());
    let _toplevel = xdg_surface.get_toplevel(&qh, ());
    let child = compositor.create_surface(&qh, ());
    let subsurface = subcompositor.get_subsurface(&child, &parent, &qh, ());

    subsurface.set_position(10, 12);
    parent.commit();
    connection.flush()?;
    queue.roundtrip(&mut RegistryTestState::default())?;
    parent.attach(Some(&parent_buffer), 0, 0);
    parent.damage_buffer(0, 0, 2, 2);
    child.attach(Some(&child_buffer), 0, 0);
    child.damage_buffer(0, 0, 1, 1);
    child.commit();
    parent.commit();
    connection.flush()?;
    connection.roundtrip()?;
    retain_live_test_connection(connection);
    Ok(())
}

pub(in crate::compositor::tests) fn create_subsurface_buffer_before_parent_buffer(
    socket_path: &PathBuf,
) -> Result<(), Box<dyn std::error::Error>> {
    let stream = UnixStream::connect(socket_path)?;
    let connection = Connection::from_socket(stream)?;
    let (globals, mut queue) = registry_queue_init::<RegistryTestState>(&connection)?;
    let qh = queue.handle();

    let compositor: client_wl_compositor::WlCompositor = globals.bind(&qh, 1..=6, ())?;
    let wm_base: client_xdg_wm_base::XdgWmBase = globals.bind(&qh, 1..=6, ())?;
    let subcompositor: client_wl_subcompositor::WlSubcompositor = globals.bind(&qh, 1..=1, ())?;
    let shm: client_wl_shm::WlShm = globals.bind(&qh, 1..=1, ())?;

    let parent = compositor.create_surface(&qh, ());
    let xdg_surface = wm_base.get_xdg_surface(&parent, &qh, ());
    let _toplevel = xdg_surface.get_toplevel(&qh, ());
    let child = compositor.create_surface(&qh, ());
    let subsurface = subcompositor.get_subsurface(&child, &parent, &qh, ());

    subsurface.set_position(0, 0);
    parent.commit();
    connection.flush()?;
    queue.roundtrip(&mut RegistryTestState::default())?;
    commit_test_buffered_surface(&child, &shm, &qh, 1, 1)?;
    commit_test_buffered_surface(&parent, &shm, &qh, 2, 2)?;
    connection.flush()?;
    connection.roundtrip()?;
    Ok(())
}

pub(in crate::compositor::tests) fn capture_default_synchronized_child_before_and_after_parent_commit(
    socket_path: &PathBuf,
    commands: &Sender<ServerCommand>,
) -> Result<SynchronizedCommitSnapshots, Box<dyn std::error::Error>> {
    let stream = UnixStream::connect(socket_path)?;
    let connection = Connection::from_socket(stream)?;
    let (globals, mut queue) = registry_queue_init::<RegistryTestState>(&connection)?;
    let qh = queue.handle();

    let compositor: client_wl_compositor::WlCompositor = globals.bind(&qh, 1..=6, ())?;
    let wm_base: client_xdg_wm_base::XdgWmBase = globals.bind(&qh, 1..=6, ())?;
    let subcompositor: client_wl_subcompositor::WlSubcompositor = globals.bind(&qh, 1..=1, ())?;
    let shm: client_wl_shm::WlShm = globals.bind(&qh, 1..=1, ())?;

    let parent = compositor.create_surface(&qh, ());
    let xdg_surface = wm_base.get_xdg_surface(&parent, &qh, ());
    let _toplevel = xdg_surface.get_toplevel(&qh, ());
    let child = compositor.create_surface(&qh, ());
    let _subsurface = subcompositor.get_subsurface(&child, &parent, &qh, ());

    parent.commit();
    connection.flush()?;
    queue.roundtrip(&mut RegistryTestState::default())?;
    let before_child_generation = capture_render_generation(commands);
    commit_test_buffered_surface(&child, &shm, &qh, 11, 7)?;
    connection.flush()?;
    queue.roundtrip(&mut RegistryTestState::default())?;
    let before_parent = capture_renderable_surface_snapshot(commands);
    let after_child_generation = capture_render_generation(commands);

    commit_test_buffered_surface(&parent, &shm, &qh, 20, 15)?;
    connection.flush()?;
    queue.roundtrip(&mut RegistryTestState::default())?;
    let after_parent = capture_renderable_surface_snapshot(commands);
    let after_parent_generation = capture_render_generation(commands);

    Ok(SynchronizedCommitSnapshots {
        before_parent,
        after_parent,
        before_child_generation,
        after_child_generation,
        after_parent_generation,
    })
}

pub(in crate::compositor::tests) fn capture_subsurface_position_before_and_after_parent_commit(
    socket_path: &PathBuf,
    commands: &Sender<ServerCommand>,
) -> Result<
    (
        Vec<RenderableSurfaceSnapshot>,
        Vec<RenderableSurfaceSnapshot>,
    ),
    Box<dyn std::error::Error>,
> {
    let stream = UnixStream::connect(socket_path)?;
    let connection = Connection::from_socket(stream)?;
    let (globals, mut queue) = registry_queue_init::<RegistryTestState>(&connection)?;
    let qh = queue.handle();
    let compositor: client_wl_compositor::WlCompositor = globals.bind(&qh, 1..=6, ())?;
    let wm_base: client_xdg_wm_base::XdgWmBase = globals.bind(&qh, 1..=6, ())?;
    let subcompositor: client_wl_subcompositor::WlSubcompositor = globals.bind(&qh, 1..=1, ())?;
    let shm: client_wl_shm::WlShm = globals.bind(&qh, 1..=1, ())?;

    let parent = compositor.create_surface(&qh, ());
    let xdg_surface = wm_base.get_xdg_surface(&parent, &qh, ());
    let _toplevel = xdg_surface.get_toplevel(&qh, ());
    let child = compositor.create_surface(&qh, ());
    let subsurface = subcompositor.get_subsurface(&child, &parent, &qh, ());
    parent.commit();
    connection.flush()?;
    queue.roundtrip(&mut RegistryTestState::default())?;
    commit_test_buffered_surface(&child, &shm, &qh, 11, 7)?;
    commit_test_buffered_surface(&parent, &shm, &qh, 20, 15)?;
    connection.flush()?;
    queue.roundtrip(&mut RegistryTestState::default())?;

    subsurface.set_position(30, 40);
    connection.flush()?;
    queue.roundtrip(&mut RegistryTestState::default())?;
    let before_parent = capture_renderable_surface_snapshot(commands);

    parent.commit();
    connection.flush()?;
    queue.roundtrip(&mut RegistryTestState::default())?;
    let after_parent = capture_renderable_surface_snapshot(commands);
    Ok((before_parent, after_parent))
}

pub(in crate::compositor::tests) fn capture_delayed_parent_position_snapshot(
    socket_path: &PathBuf,
    commands: &Sender<ServerCommand>,
) -> Result<
    (
        Vec<RenderableSurfaceSnapshot>,
        Vec<RenderableSurfaceSnapshot>,
    ),
    Box<dyn std::error::Error>,
> {
    let stream = UnixStream::connect(socket_path)?;
    let connection = Connection::from_socket(stream)?;
    let (globals, mut queue) = registry_queue_init::<RegistryTestState>(&connection)?;
    let qh = queue.handle();
    let compositor: client_wl_compositor::WlCompositor = globals.bind(&qh, 1..=6, ())?;
    let wm_base: client_xdg_wm_base::XdgWmBase = globals.bind(&qh, 1..=6, ())?;
    let subcompositor: client_wl_subcompositor::WlSubcompositor = globals.bind(&qh, 1..=1, ())?;
    let shm: client_wl_shm::WlShm = globals.bind(&qh, 1..=1, ())?;
    let timing: client_wp_commit_timing_manager_v1::WpCommitTimingManagerV1 =
        globals.bind(&qh, 1..=1, ())?;

    let parent = compositor.create_surface(&qh, ());
    let xdg_surface = wm_base.get_xdg_surface(&parent, &qh, ());
    let _toplevel = xdg_surface.get_toplevel(&qh, ());
    let child = compositor.create_surface(&qh, ());
    let subsurface = subcompositor.get_subsurface(&child, &parent, &qh, ());
    parent.commit();
    connection.flush()?;
    queue.roundtrip(&mut RegistryTestState::default())?;
    commit_test_buffered_surface(&child, &shm, &qh, 5, 5)?;
    commit_test_buffered_surface(&parent, &shm, &qh, 20, 15)?;
    connection.flush()?;
    queue.roundtrip(&mut RegistryTestState::default())?;

    subsurface.set_position(10, 10);
    commit_test_buffered_surface(&child, &shm, &qh, 7, 7)?;
    let timer = timing.get_timer(&parent, &qh, ());
    let now = PresentationTimestamp::from_clock(PresentationClock::Monotonic)?;
    let (seconds_hi, seconds_lo) = now.protocol_seconds();
    timer.set_timestamp(seconds_hi, seconds_lo.saturating_add(1), now.nanoseconds());
    parent.commit();
    connection.flush()?;
    queue.roundtrip(&mut RegistryTestState::default())?;

    subsurface.set_position(20, 20);
    connection.flush()?;
    queue.roundtrip(&mut RegistryTestState::default())?;
    std::thread::sleep(std::time::Duration::from_millis(1_100));
    queue.roundtrip(&mut RegistryTestState::default())?;
    let after_delayed_parent = capture_renderable_surface_snapshot(commands);

    parent.commit();
    connection.flush()?;
    queue.roundtrip(&mut RegistryTestState::default())?;
    let after_next_parent = capture_renderable_surface_snapshot(commands);
    Ok((after_delayed_parent, after_next_parent))
}

pub(in crate::compositor::tests) fn capture_delayed_parent_restack_snapshots(
    socket_path: &PathBuf,
    commands: &Sender<ServerCommand>,
) -> Result<
    (
        Vec<RenderableSurfaceSnapshot>,
        Vec<RenderableSurfaceSnapshot>,
    ),
    Box<dyn std::error::Error>,
> {
    let stream = UnixStream::connect(socket_path)?;
    let connection = Connection::from_socket(stream)?;
    let (globals, mut queue) = registry_queue_init::<RegistryTestState>(&connection)?;
    let qh = queue.handle();
    let compositor: client_wl_compositor::WlCompositor = globals.bind(&qh, 1..=6, ())?;
    let wm_base: client_xdg_wm_base::XdgWmBase = globals.bind(&qh, 1..=6, ())?;
    let subcompositor: client_wl_subcompositor::WlSubcompositor = globals.bind(&qh, 1..=1, ())?;
    let shm: client_wl_shm::WlShm = globals.bind(&qh, 1..=1, ())?;
    let timing: client_wp_commit_timing_manager_v1::WpCommitTimingManagerV1 =
        globals.bind(&qh, 1..=1, ())?;

    let parent = compositor.create_surface(&qh, ());
    let xdg_surface = wm_base.get_xdg_surface(&parent, &qh, ());
    let _toplevel = xdg_surface.get_toplevel(&qh, ());
    let first = compositor.create_surface(&qh, ());
    let first_subsurface = subcompositor.get_subsurface(&first, &parent, &qh, ());
    let second = compositor.create_surface(&qh, ());
    let second_subsurface = subcompositor.get_subsurface(&second, &parent, &qh, ());
    parent.commit();
    connection.flush()?;
    queue.roundtrip(&mut RegistryTestState::default())?;
    commit_test_buffered_surface(&first, &shm, &qh, 6, 6)?;
    commit_test_buffered_surface(&second, &shm, &qh, 7, 7)?;
    commit_test_buffered_surface(&parent, &shm, &qh, 20, 15)?;
    connection.flush()?;
    queue.roundtrip(&mut RegistryTestState::default())?;

    first_subsurface.place_above(&second);
    let timer = timing.get_timer(&parent, &qh, ());
    let now = PresentationTimestamp::from_clock(PresentationClock::Monotonic)?;
    let (seconds_hi, seconds_lo) = now.protocol_seconds();
    timer.set_timestamp(seconds_hi, seconds_lo.saturating_add(1), now.nanoseconds());
    parent.commit();
    connection.flush()?;
    queue.roundtrip(&mut RegistryTestState::default())?;

    second_subsurface.place_above(&first);
    connection.flush()?;
    queue.roundtrip(&mut RegistryTestState::default())?;
    std::thread::sleep(std::time::Duration::from_millis(1_100));
    queue.roundtrip(&mut RegistryTestState::default())?;
    let after_first_parent_commit = capture_renderable_surface_snapshot(commands);

    parent.commit();
    connection.flush()?;
    queue.roundtrip(&mut RegistryTestState::default())?;
    let after_second_parent_commit = capture_renderable_surface_snapshot(commands);
    Ok((after_first_parent_commit, after_second_parent_commit))
}

pub(in crate::compositor::tests) fn capture_pending_restack_survives_new_subsurface(
    socket_path: &PathBuf,
    commands: &Sender<ServerCommand>,
) -> Result<Vec<RenderableSurfaceSnapshot>, Box<dyn std::error::Error>> {
    let stream = UnixStream::connect(socket_path)?;
    let connection = Connection::from_socket(stream)?;
    let (globals, mut queue) = registry_queue_init::<RegistryTestState>(&connection)?;
    let qh = queue.handle();
    let compositor: client_wl_compositor::WlCompositor = globals.bind(&qh, 1..=6, ())?;
    let wm_base: client_xdg_wm_base::XdgWmBase = globals.bind(&qh, 1..=6, ())?;
    let subcompositor: client_wl_subcompositor::WlSubcompositor = globals.bind(&qh, 1..=1, ())?;
    let shm: client_wl_shm::WlShm = globals.bind(&qh, 1..=1, ())?;

    let (parent, _xdg_surface, _toplevel) =
        create_test_buffered_toplevel(&compositor, &wm_base, &shm, &qh, 20, 15)?;
    parent.commit();

    let first = compositor.create_surface(&qh, ());
    let first_subsurface = subcompositor.get_subsurface(&first, &parent, &qh, ());
    commit_test_buffered_surface(&first, &shm, &qh, 6, 6)?;
    let second = compositor.create_surface(&qh, ());
    let _second_subsurface = subcompositor.get_subsurface(&second, &parent, &qh, ());
    commit_test_buffered_surface(&second, &shm, &qh, 7, 7)?;
    parent.commit();
    connection.flush()?;
    queue.roundtrip(&mut RegistryTestState::default())?;

    first_subsurface.place_above(&second);
    let third = compositor.create_surface(&qh, ());
    let _third_subsurface = subcompositor.get_subsurface(&third, &parent, &qh, ());
    commit_test_buffered_surface(&third, &shm, &qh, 8, 8)?;
    parent.commit();
    connection.flush()?;
    queue.roundtrip(&mut RegistryTestState::default())?;
    wait_for_server_commands(commands);
    Ok(capture_renderable_surface_snapshot(commands))
}

pub(in crate::compositor::tests) fn capture_delayed_parent_restack_with_new_subsurface_stack_states(
    socket_path: &PathBuf,
    commands: &Sender<ServerCommand>,
) -> Result<DelayedParentSubsurfaceStackSnapshots, Box<dyn std::error::Error>> {
    let stream = UnixStream::connect(socket_path)?;
    let connection = Connection::from_socket(stream)?;
    let (globals, mut queue) = registry_queue_init::<RegistryTestState>(&connection)?;
    let qh = queue.handle();
    let compositor: client_wl_compositor::WlCompositor = globals.bind(&qh, 1..=6, ())?;
    let wm_base: client_xdg_wm_base::XdgWmBase = globals.bind(&qh, 1..=6, ())?;
    let subcompositor: client_wl_subcompositor::WlSubcompositor = globals.bind(&qh, 1..=1, ())?;
    let shm: client_wl_shm::WlShm = globals.bind(&qh, 1..=1, ())?;
    let timing: client_wp_commit_timing_manager_v1::WpCommitTimingManagerV1 =
        globals.bind(&qh, 1..=1, ())?;

    let parent = compositor.create_surface(&qh, ());
    let xdg_surface = wm_base.get_xdg_surface(&parent, &qh, ());
    let _toplevel = xdg_surface.get_toplevel(&qh, ());
    let first = compositor.create_surface(&qh, ());
    let first_subsurface = subcompositor.get_subsurface(&first, &parent, &qh, ());
    let second = compositor.create_surface(&qh, ());
    let second_subsurface = subcompositor.get_subsurface(&second, &parent, &qh, ());
    parent.commit();
    connection.flush()?;
    queue.roundtrip(&mut RegistryTestState::default())?;
    commit_test_buffered_surface(&first, &shm, &qh, 6, 6)?;
    commit_test_buffered_surface(&second, &shm, &qh, 7, 7)?;
    commit_test_buffered_surface(&parent, &shm, &qh, 20, 15)?;
    connection.flush()?;
    queue.roundtrip(&mut RegistryTestState::default())?;
    let parent_id = capture_renderable_surface_snapshot(commands)
        .into_iter()
        .find(|surface| surface.parent_surface_id.is_none())
        .map(|surface| surface.surface_id)
        .expect("parent should be renderable before delayed stack capture");

    first_subsurface.place_above(&second);
    let timer = timing.get_timer(&parent, &qh, ());
    let now = PresentationTimestamp::from_clock(PresentationClock::Monotonic)?;
    let (seconds_hi, seconds_lo) = now.protocol_seconds();
    timer.set_timestamp(seconds_hi, seconds_lo.saturating_add(1), now.nanoseconds());
    parent.commit();
    connection.flush()?;
    queue.roundtrip(&mut RegistryTestState::default())?;
    let after_first_parent_commit = capture_subsurface_stack_state(commands, parent_id);

    let third = compositor.create_surface(&qh, ());
    let _third_subsurface = subcompositor.get_subsurface(&third, &parent, &qh, ());
    connection.flush()?;
    queue.roundtrip(&mut RegistryTestState::default())?;
    let after_child_creation = capture_subsurface_stack_state(commands, parent_id);

    second_subsurface.place_above(&first);
    connection.flush()?;
    queue.roundtrip(&mut RegistryTestState::default())?;
    let after_second_restack = capture_subsurface_stack_state(commands, parent_id);

    std::thread::sleep(std::time::Duration::from_millis(1_100));
    queue.roundtrip(&mut RegistryTestState::default())?;
    let after_first_publication = capture_subsurface_stack_state(commands, parent_id);

    parent.commit();
    connection.flush()?;
    queue.roundtrip(&mut RegistryTestState::default())?;
    let after_second_publication = capture_subsurface_stack_state(commands, parent_id);

    Ok(DelayedParentSubsurfaceStackSnapshots {
        after_first_parent_commit,
        after_child_creation,
        after_second_restack,
        after_first_publication,
        after_second_publication,
    })
}

pub(in crate::compositor::tests) fn capture_multiple_new_subsurface_stack_states(
    socket_path: &PathBuf,
    commands: &Sender<ServerCommand>,
) -> Result<
    (
        u32,
        SubsurfaceStackStateSnapshot,
        SubsurfaceStackStateSnapshot,
        SubsurfaceStackStateSnapshot,
    ),
    Box<dyn std::error::Error>,
> {
    let stream = UnixStream::connect(socket_path)?;
    let connection = Connection::from_socket(stream)?;
    let (globals, mut queue) = registry_queue_init::<RegistryTestState>(&connection)?;
    let qh = queue.handle();
    let compositor: client_wl_compositor::WlCompositor = globals.bind(&qh, 1..=6, ())?;
    let wm_base: client_xdg_wm_base::XdgWmBase = globals.bind(&qh, 1..=6, ())?;
    let subcompositor: client_wl_subcompositor::WlSubcompositor = globals.bind(&qh, 1..=1, ())?;
    let shm: client_wl_shm::WlShm = globals.bind(&qh, 1..=1, ())?;

    let parent = compositor.create_surface(&qh, ());
    let xdg_surface = wm_base.get_xdg_surface(&parent, &qh, ());
    let _toplevel = xdg_surface.get_toplevel(&qh, ());
    let first = compositor.create_surface(&qh, ());
    let _first_subsurface = subcompositor.get_subsurface(&first, &parent, &qh, ());
    let second = compositor.create_surface(&qh, ());
    let _second_subsurface = subcompositor.get_subsurface(&second, &parent, &qh, ());
    parent.commit();
    connection.flush()?;
    queue.roundtrip(&mut RegistryTestState::default())?;
    commit_test_buffered_surface(&first, &shm, &qh, 6, 6)?;
    commit_test_buffered_surface(&second, &shm, &qh, 7, 7)?;
    commit_test_buffered_surface(&parent, &shm, &qh, 20, 15)?;
    connection.flush()?;
    queue.roundtrip(&mut RegistryTestState::default())?;
    let parent_id = capture_renderable_surface_snapshot(commands)
        .into_iter()
        .find(|surface| surface.parent_surface_id.is_none())
        .map(|surface| surface.surface_id)
        .expect("parent should be renderable");

    let before = capture_subsurface_stack_state(commands, parent_id);
    let third = compositor.create_surface(&qh, ());
    let _third_subsurface = subcompositor.get_subsurface(&third, &parent, &qh, ());
    let fourth = compositor.create_surface(&qh, ());
    let _fourth_subsurface = subcompositor.get_subsurface(&fourth, &parent, &qh, ());
    connection.flush()?;
    queue.roundtrip(&mut RegistryTestState::default())?;
    let after_creation = capture_subsurface_stack_state(commands, parent_id);
    parent.commit();
    connection.flush()?;
    queue.roundtrip(&mut RegistryTestState::default())?;
    let after_commit = capture_subsurface_stack_state(commands, parent_id);
    Ok((parent_id, before, after_creation, after_commit))
}

pub(in crate::compositor::tests) fn capture_destroyed_new_subsurface_stack_states(
    socket_path: &PathBuf,
    commands: &Sender<ServerCommand>,
) -> Result<
    (
        u32,
        SubsurfaceStackStateSnapshot,
        SubsurfaceStackStateSnapshot,
        SubsurfaceStackStateSnapshot,
    ),
    Box<dyn std::error::Error>,
> {
    let stream = UnixStream::connect(socket_path)?;
    let connection = Connection::from_socket(stream)?;
    let (globals, mut queue) = registry_queue_init::<RegistryTestState>(&connection)?;
    let qh = queue.handle();
    let compositor: client_wl_compositor::WlCompositor = globals.bind(&qh, 1..=6, ())?;
    let wm_base: client_xdg_wm_base::XdgWmBase = globals.bind(&qh, 1..=6, ())?;
    let subcompositor: client_wl_subcompositor::WlSubcompositor = globals.bind(&qh, 1..=1, ())?;
    let shm: client_wl_shm::WlShm = globals.bind(&qh, 1..=1, ())?;

    let parent = compositor.create_surface(&qh, ());
    let xdg_surface = wm_base.get_xdg_surface(&parent, &qh, ());
    let _toplevel = xdg_surface.get_toplevel(&qh, ());
    let first = compositor.create_surface(&qh, ());
    let _first_subsurface = subcompositor.get_subsurface(&first, &parent, &qh, ());
    let second = compositor.create_surface(&qh, ());
    let _second_subsurface = subcompositor.get_subsurface(&second, &parent, &qh, ());
    parent.commit();
    connection.flush()?;
    queue.roundtrip(&mut RegistryTestState::default())?;
    commit_test_buffered_surface(&first, &shm, &qh, 6, 6)?;
    commit_test_buffered_surface(&second, &shm, &qh, 7, 7)?;
    commit_test_buffered_surface(&parent, &shm, &qh, 20, 15)?;
    connection.flush()?;
    queue.roundtrip(&mut RegistryTestState::default())?;
    let parent_id = capture_renderable_surface_snapshot(commands)
        .into_iter()
        .find(|surface| surface.parent_surface_id.is_none())
        .map(|surface| surface.surface_id)
        .expect("parent should be renderable");

    let third = compositor.create_surface(&qh, ());
    let third_subsurface = subcompositor.get_subsurface(&third, &parent, &qh, ());
    connection.flush()?;
    queue.roundtrip(&mut RegistryTestState::default())?;
    let before_destroy = capture_subsurface_stack_state(commands, parent_id);
    third_subsurface.destroy();
    connection.flush()?;
    queue.roundtrip(&mut RegistryTestState::default())?;
    let after_destroy = capture_subsurface_stack_state(commands, parent_id);
    parent.commit();
    connection.flush()?;
    queue.roundtrip(&mut RegistryTestState::default())?;
    let after_commit = capture_subsurface_stack_state(commands, parent_id);
    Ok((parent_id, before_destroy, after_destroy, after_commit))
}

pub(in crate::compositor::tests) fn capture_multiple_synchronized_child_commits(
    socket_path: &PathBuf,
    commands: &Sender<ServerCommand>,
) -> Result<MultipleSynchronizedCommitSnapshots, Box<dyn std::error::Error>> {
    let stream = UnixStream::connect(socket_path)?;
    let connection = Connection::from_socket(stream)?;
    let (globals, mut queue) = registry_queue_init::<RegistryTestState>(&connection)?;
    let qh = queue.handle();
    let compositor: client_wl_compositor::WlCompositor = globals.bind(&qh, 1..=6, ())?;
    let wm_base: client_xdg_wm_base::XdgWmBase = globals.bind(&qh, 1..=6, ())?;
    let subcompositor: client_wl_subcompositor::WlSubcompositor = globals.bind(&qh, 1..=1, ())?;
    let shm: client_wl_shm::WlShm = globals.bind(&qh, 1..=1, ())?;

    let parent = compositor.create_surface(&qh, ());
    let xdg_surface = wm_base.get_xdg_surface(&parent, &qh, ());
    let _toplevel = xdg_surface.get_toplevel(&qh, ());
    let child = compositor.create_surface(&qh, ());
    let _subsurface = subcompositor.get_subsurface(&child, &parent, &qh, ());
    parent.commit();
    connection.flush()?;
    queue.roundtrip(&mut RegistryTestState::default())?;
    let child_initial = attach_test_buffered_surface(&child, &shm, &qh, 5, 5)?;
    child.commit();
    let parent_initial = attach_test_buffered_surface(&parent, &shm, &qh, 20, 15)?;
    parent.commit();
    connection.flush()?;
    let mut state = RegistryTestState::default();
    queue.roundtrip(&mut state)?;
    let initial_buffer_release_count = state.buffer_release_count;

    let child_update_a = attach_test_buffered_surface(&child, &shm, &qh, 11, 7)?;
    child.commit();
    let child_update_b = attach_test_buffered_surface(&child, &shm, &qh, 13, 9)?;
    child.commit();
    connection.flush()?;
    queue.roundtrip(&mut state)?;
    let before_parent = capture_renderable_surface_snapshot(commands);
    let superseded_buffer_releases = state
        .buffer_release_count
        .saturating_sub(initial_buffer_release_count);
    parent.commit();
    connection.flush()?;
    queue.roundtrip(&mut state)?;
    let after_parent = capture_renderable_surface_snapshot(commands);
    drop(child_update_b);
    drop(child_update_a);
    drop(child_initial);
    drop(parent_initial);
    Ok(MultipleSynchronizedCommitSnapshots {
        before_parent,
        after_parent,
        superseded_buffer_releases,
    })
}

pub(in crate::compositor::tests) fn capture_cached_child_before_and_after_set_desync(
    socket_path: &PathBuf,
    commands: &Sender<ServerCommand>,
) -> Result<
    (
        Vec<RenderableSurfaceSnapshot>,
        Vec<RenderableSurfaceSnapshot>,
    ),
    Box<dyn std::error::Error>,
> {
    let stream = UnixStream::connect(socket_path)?;
    let connection = Connection::from_socket(stream)?;
    let (globals, mut queue) = registry_queue_init::<RegistryTestState>(&connection)?;
    let qh = queue.handle();
    let compositor: client_wl_compositor::WlCompositor = globals.bind(&qh, 1..=6, ())?;
    let wm_base: client_xdg_wm_base::XdgWmBase = globals.bind(&qh, 1..=6, ())?;
    let subcompositor: client_wl_subcompositor::WlSubcompositor = globals.bind(&qh, 1..=1, ())?;
    let shm: client_wl_shm::WlShm = globals.bind(&qh, 1..=1, ())?;

    let parent = compositor.create_surface(&qh, ());
    let xdg_surface = wm_base.get_xdg_surface(&parent, &qh, ());
    let _toplevel = xdg_surface.get_toplevel(&qh, ());
    let child = compositor.create_surface(&qh, ());
    let subsurface = subcompositor.get_subsurface(&child, &parent, &qh, ());
    parent.commit();
    connection.flush()?;
    queue.roundtrip(&mut RegistryTestState::default())?;
    commit_test_buffered_surface(&child, &shm, &qh, 5, 5)?;
    commit_test_buffered_surface(&parent, &shm, &qh, 20, 15)?;
    connection.flush()?;
    queue.roundtrip(&mut RegistryTestState::default())?;

    commit_test_buffered_surface(&child, &shm, &qh, 9, 7)?;
    connection.flush()?;
    queue.roundtrip(&mut RegistryTestState::default())?;
    let before_desync = capture_renderable_surface_snapshot(commands);
    subsurface.set_desync();
    connection.flush()?;
    queue.roundtrip(&mut RegistryTestState::default())?;
    let after_desync = capture_renderable_surface_snapshot(commands);
    Ok((before_desync, after_desync))
}

pub(in crate::compositor::tests) fn capture_effectively_synchronized_grandchild_update(
    socket_path: &PathBuf,
    commands: &Sender<ServerCommand>,
) -> Result<
    (
        Vec<RenderableSurfaceSnapshot>,
        Vec<RenderableSurfaceSnapshot>,
    ),
    Box<dyn std::error::Error>,
> {
    let stream = UnixStream::connect(socket_path)?;
    let connection = Connection::from_socket(stream)?;
    let (globals, mut queue) = registry_queue_init::<RegistryTestState>(&connection)?;
    let qh = queue.handle();
    let compositor: client_wl_compositor::WlCompositor = globals.bind(&qh, 1..=6, ())?;
    let wm_base: client_xdg_wm_base::XdgWmBase = globals.bind(&qh, 1..=6, ())?;
    let subcompositor: client_wl_subcompositor::WlSubcompositor = globals.bind(&qh, 1..=1, ())?;
    let shm: client_wl_shm::WlShm = globals.bind(&qh, 1..=1, ())?;

    let root = compositor.create_surface(&qh, ());
    let xdg_surface = wm_base.get_xdg_surface(&root, &qh, ());
    let _toplevel = xdg_surface.get_toplevel(&qh, ());
    let child = compositor.create_surface(&qh, ());
    let _child_role = subcompositor.get_subsurface(&child, &root, &qh, ());
    let grandchild = compositor.create_surface(&qh, ());
    let grandchild_role = subcompositor.get_subsurface(&grandchild, &child, &qh, ());
    grandchild_role.set_desync();

    root.commit();
    connection.flush()?;
    queue.roundtrip(&mut RegistryTestState::default())?;
    commit_test_buffered_surface(&grandchild, &shm, &qh, 3, 3)?;
    commit_test_buffered_surface(&child, &shm, &qh, 7, 7)?;
    commit_test_buffered_surface(&root, &shm, &qh, 20, 15)?;
    connection.flush()?;
    queue.roundtrip(&mut RegistryTestState::default())?;
    commit_test_buffered_surface(&grandchild, &shm, &qh, 9, 5)?;
    connection.flush()?;
    queue.roundtrip(&mut RegistryTestState::default())?;
    let before_root = capture_renderable_surface_snapshot(commands);
    root.commit();
    connection.flush()?;
    queue.roundtrip(&mut RegistryTestState::default())?;
    let after_root = capture_renderable_surface_snapshot(commands);
    Ok((before_root, after_root))
}

pub(in crate::compositor::tests) fn capture_decorated_tree_during_root_resize_commit(
    socket_path: &PathBuf,
    commands: &Sender<ServerCommand>,
) -> Result<
    (
        Vec<RenderableSurfaceSnapshot>,
        Vec<RenderableSurfaceSnapshot>,
    ),
    Box<dyn std::error::Error>,
> {
    let stream = UnixStream::connect(socket_path)?;
    let connection = Connection::from_socket(stream)?;
    let (globals, mut queue) = registry_queue_init::<RegistryTestState>(&connection)?;
    let qh = queue.handle();
    let compositor: client_wl_compositor::WlCompositor = globals.bind(&qh, 1..=6, ())?;
    let wm_base: client_xdg_wm_base::XdgWmBase = globals.bind(&qh, 1..=6, ())?;
    let subcompositor: client_wl_subcompositor::WlSubcompositor = globals.bind(&qh, 1..=1, ())?;
    let shm: client_wl_shm::WlShm = globals.bind(&qh, 1..=1, ())?;

    let root = compositor.create_surface(&qh, ());
    let xdg_surface = wm_base.get_xdg_surface(&root, &qh, ());
    let _toplevel = xdg_surface.get_toplevel(&qh, ());
    let titlebar = compositor.create_surface(&qh, ());
    let titlebar_role = subcompositor.get_subsurface(&titlebar, &root, &qh, ());
    titlebar_role.set_position(0, 0);
    let border = compositor.create_surface(&qh, ());
    let border_role = subcompositor.get_subsurface(&border, &root, &qh, ());
    border_role.set_position(0, 20);

    root.commit();
    connection.flush()?;
    queue.roundtrip(&mut RegistryTestState::default())?;
    commit_test_buffered_surface(&titlebar, &shm, &qh, 300, 20)?;
    commit_test_buffered_surface(&border, &shm, &qh, 10, 180)?;
    commit_test_buffered_surface(&root, &shm, &qh, 300, 200)?;
    connection.flush()?;
    let mut state = RegistryTestState::default();
    queue.roundtrip(&mut state)?;

    commands.send(ServerCommand::BeginFrameAction {
        x: f64::from(render::FIRST_SURFACE_OFFSET.0) + 304.0,
        y: f64::from(render::FIRST_SURFACE_OFFSET.1) + 204.0,
    })?;
    commands.send(ServerCommand::UpdateInteraction {
        x: f64::from(render::FIRST_SURFACE_OFFSET.0) + 344.0,
        y: f64::from(render::FIRST_SURFACE_OFFSET.1) + 234.0,
    })?;
    commands.send(ServerCommand::PresentFrame)?;
    wait_for_server_commands(commands);
    queue.roundtrip(&mut state)?;

    let resized_width = usize::try_from(state.toplevel_width)?;
    let resized_height = usize::try_from(state.toplevel_height)?;
    commit_test_buffered_surface(&titlebar, &shm, &qh, resized_width, 20)?;
    commit_test_buffered_surface(&border, &shm, &qh, 10, resized_height - 20)?;
    connection.flush()?;
    queue.roundtrip(&mut state)?;
    let before_root = capture_renderable_surface_snapshot(commands);

    commit_test_buffered_surface(&root, &shm, &qh, resized_width, resized_height)?;
    connection.flush()?;
    queue.roundtrip(&mut state)?;
    let after_root = capture_renderable_surface_snapshot(commands);
    commands.send(ServerCommand::EndInteraction)?;
    wait_for_server_commands(commands);
    Ok((before_root, after_root))
}

pub(in crate::compositor::tests) fn capture_synchronized_child_frame_callback_lifecycle(
    socket_path: &PathBuf,
    commands: &Sender<ServerCommand>,
) -> Result<(bool, bool), Box<dyn std::error::Error>> {
    let stream = UnixStream::connect(socket_path)?;
    let connection = Connection::from_socket(stream)?;
    let (globals, mut queue) = registry_queue_init::<RegistryTestState>(&connection)?;
    let qh = queue.handle();
    let compositor: client_wl_compositor::WlCompositor = globals.bind(&qh, 1..=6, ())?;
    let subcompositor: client_wl_subcompositor::WlSubcompositor = globals.bind(&qh, 1..=1, ())?;
    let shm: client_wl_shm::WlShm = globals.bind(&qh, 1..=1, ())?;

    let parent = compositor.create_surface(&qh, ());
    let child = compositor.create_surface(&qh, ());
    let _subsurface = subcompositor.get_subsurface(&child, &parent, &qh, ());
    commit_test_buffered_surface(&child, &shm, &qh, 5, 5)?;
    commit_test_buffered_surface(&parent, &shm, &qh, 20, 15)?;
    connection.flush()?;
    let mut state = RegistryTestState::default();
    queue.roundtrip(&mut state)?;

    let _callback = child.frame(&qh, ());
    child.commit();
    connection.flush()?;
    queue.roundtrip(&mut state)?;
    commands.send(ServerCommand::PresentFrame)?;
    wait_for_server_commands(commands);
    queue.roundtrip(&mut state)?;
    let before_parent = state.frame_done;

    parent.commit();
    connection.flush()?;
    queue.roundtrip(&mut state)?;
    commands.send(ServerCommand::PresentFrame)?;
    wait_for_server_commands(commands);
    queue.roundtrip(&mut state)?;
    Ok((before_parent, state.frame_done))
}

pub(in crate::compositor::tests) fn capture_root_commit_before_synchronized_child_update(
    socket_path: &PathBuf,
    commands: &Sender<ServerCommand>,
) -> Result<RootBeforeChildSnapshots, Box<dyn std::error::Error>> {
    let stream = UnixStream::connect(socket_path)?;
    let connection = Connection::from_socket(stream)?;
    let (globals, mut queue) = registry_queue_init::<RegistryTestState>(&connection)?;
    let qh = queue.handle();
    let compositor: client_wl_compositor::WlCompositor = globals.bind(&qh, 1..=6, ())?;
    let subcompositor: client_wl_subcompositor::WlSubcompositor = globals.bind(&qh, 1..=1, ())?;
    let wm_base: client_xdg_wm_base::XdgWmBase = globals.bind(&qh, 1..=6, ())?;
    let shm: client_wl_shm::WlShm = globals.bind(&qh, 1..=1, ())?;

    let root = compositor.create_surface(&qh, ());
    let xdg_surface = wm_base.get_xdg_surface(&root, &qh, ());
    let _toplevel = xdg_surface.get_toplevel(&qh, ());
    let child = compositor.create_surface(&qh, ());
    let _subsurface = subcompositor.get_subsurface(&child, &root, &qh, ());
    root.commit();
    connection.flush()?;
    let mut state = RegistryTestState::default();
    queue.roundtrip(&mut state)?;
    commit_test_buffered_surface(&child, &shm, &qh, 5, 5)?;
    commit_test_buffered_surface(&root, &shm, &qh, 20, 15)?;
    connection.flush()?;
    queue.roundtrip(&mut state)?;

    commit_test_buffered_surface(&root, &shm, &qh, 30, 25)?;
    connection.flush()?;
    queue.roundtrip(&mut state)?;
    let after_root = capture_renderable_surface_snapshot(commands);
    commit_test_buffered_surface(&child, &shm, &qh, 9, 7)?;
    connection.flush()?;
    queue.roundtrip(&mut state)?;
    let after_child_without_parent = capture_renderable_surface_snapshot(commands);
    root.commit();
    connection.flush()?;
    queue.roundtrip(&mut state)?;
    let after_next_parent = capture_renderable_surface_snapshot(commands);
    Ok(RootBeforeChildSnapshots {
        after_root,
        after_child_without_parent,
        after_next_parent,
    })
}

pub(in crate::compositor::tests) fn create_toplevel_then_attach_null_buffer(
    socket_path: &PathBuf,
) -> Result<(), Box<dyn std::error::Error>> {
    let stream = UnixStream::connect(socket_path)?;
    let connection = Connection::from_socket(stream)?;
    let (globals, mut queue) = registry_queue_init::<RegistryTestState>(&connection)?;
    let qh = queue.handle();

    let compositor: client_wl_compositor::WlCompositor = globals.bind(&qh, 1..=6, ())?;
    let wm_base: client_xdg_wm_base::XdgWmBase = globals.bind(&qh, 1..=6, ())?;
    let shm: client_wl_shm::WlShm = globals.bind(&qh, 1..=1, ())?;

    let surface = compositor.create_surface(&qh, ());
    let xdg_surface = wm_base.get_xdg_surface(&surface, &qh, ());
    let _toplevel = xdg_surface.get_toplevel(&qh, ());
    surface.commit();
    connection.flush()?;
    queue.roundtrip(&mut RegistryTestState::default())?;
    commit_test_buffered_surface(&surface, &shm, &qh, 2, 2)?;
    surface.attach(None, 0, 0);
    surface.commit();
    connection.flush()?;
    queue.roundtrip(&mut RegistryTestState::default())?;
    Ok(())
}

pub(in crate::compositor::tests) fn create_toplevel_with_nested_subsurfaces_then_attach_null_buffer(
    socket_path: &PathBuf,
) -> Result<(), Box<dyn std::error::Error>> {
    let stream = UnixStream::connect(socket_path)?;
    let connection = Connection::from_socket(stream)?;
    let (globals, mut queue) = registry_queue_init::<RegistryTestState>(&connection)?;
    let qh = queue.handle();

    let compositor: client_wl_compositor::WlCompositor = globals.bind(&qh, 1..=6, ())?;
    let wm_base: client_xdg_wm_base::XdgWmBase = globals.bind(&qh, 1..=6, ())?;
    let subcompositor: client_wl_subcompositor::WlSubcompositor = globals.bind(&qh, 1..=1, ())?;
    let shm: client_wl_shm::WlShm = globals.bind(&qh, 1..=1, ())?;

    let parent = compositor.create_surface(&qh, ());
    let xdg_surface = wm_base.get_xdg_surface(&parent, &qh, ());
    let _toplevel = xdg_surface.get_toplevel(&qh, ());
    let child = compositor.create_surface(&qh, ());
    let grandchild = compositor.create_surface(&qh, ());
    let child_subsurface = subcompositor.get_subsurface(&child, &parent, &qh, ());
    let grandchild_subsurface = subcompositor.get_subsurface(&grandchild, &child, &qh, ());

    child_subsurface.set_position(10, 12);
    grandchild_subsurface.set_position(3, 4);
    parent.commit();
    connection.flush()?;
    queue.roundtrip(&mut RegistryTestState::default())?;
    commit_test_buffered_surface(&grandchild, &shm, &qh, 1, 1)?;
    commit_test_buffered_surface(&child, &shm, &qh, 1, 1)?;
    commit_test_buffered_surface(&parent, &shm, &qh, 2, 2)?;
    parent.attach(None, 0, 0);
    parent.commit();
    connection.flush()?;
    queue.roundtrip(&mut RegistryTestState::default())?;
    Ok(())
}

pub(in crate::compositor::tests) fn capture_pending_subsurface_activation_across_parent_null(
    socket_path: &PathBuf,
    commands: &Sender<ServerCommand>,
) -> Result<Vec<RenderableSurfaceSnapshot>, Box<dyn std::error::Error>> {
    let stream = UnixStream::connect(socket_path)?;
    let connection = Connection::from_socket(stream)?;
    let (globals, mut queue) = registry_queue_init::<RegistryTestState>(&connection)?;
    let qh = queue.handle();
    let compositor: client_wl_compositor::WlCompositor = globals.bind(&qh, 1..=6, ())?;
    let wm_base: client_xdg_wm_base::XdgWmBase = globals.bind(&qh, 1..=6, ())?;
    let subcompositor: client_wl_subcompositor::WlSubcompositor = globals.bind(&qh, 1..=1, ())?;
    let shm: client_wl_shm::WlShm = globals.bind(&qh, 1..=1, ())?;

    let (parent, _xdg_surface, _toplevel) =
        create_test_buffered_toplevel(&compositor, &wm_base, &shm, &qh, 20, 15)?;
    parent.commit();
    connection.flush()?;
    queue.roundtrip(&mut RegistryTestState::default())?;
    commit_test_buffered_surface(&parent, &shm, &qh, 20, 15)?;
    connection.flush()?;
    queue.roundtrip(&mut RegistryTestState::default())?;

    let child = compositor.create_surface(&qh, ());
    let child_subsurface = subcompositor.get_subsurface(&child, &parent, &qh, ());
    child_subsurface.set_desync();
    commit_test_buffered_surface(&child, &shm, &qh, 5, 5)?;
    connection.flush()?;
    queue.roundtrip(&mut RegistryTestState::default())?;

    parent.attach(None, 0, 0);
    parent.commit();
    connection.flush()?;
    queue.roundtrip(&mut RegistryTestState::default())?;

    commit_test_buffered_surface(&parent, &shm, &qh, 20, 15)?;
    connection.flush()?;
    queue.roundtrip(&mut RegistryTestState::default())?;
    wait_for_server_commands(commands);
    Ok(capture_renderable_surface_snapshot(commands))
}
