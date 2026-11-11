//! `oblivion-one agent view`: a window in the user's own session that shows
//! the agent workspace live, Mission-Control style. View only: it never
//! sends input to the instance, so watching cannot disturb the agent.

use std::{
    io::{self, BufRead, BufReader, Read, Write},
    os::{
        fd::{AsFd, AsRawFd, FromRawFd, OwnedFd},
        unix::net::UnixStream,
    },
    path::Path,
    time::{Duration, Instant},
};

use serde_json::{Value, json};
use wayland_client::{
    Connection, Dispatch, QueueHandle, delegate_noop,
    globals::{GlobalListContents, registry_queue_init},
    protocol::{
        wl_buffer::{self, WlBuffer},
        wl_callback::{self, WlCallback},
        wl_compositor::WlCompositor,
        wl_registry::WlRegistry,
        wl_shm::{self, WlShm},
        wl_shm_pool::WlShmPool,
        wl_surface::WlSurface,
    },
};
use wayland_protocols::xdg::{
    decoration::zv1::client::{
        zxdg_decoration_manager_v1::ZxdgDecorationManagerV1,
        zxdg_toplevel_decoration_v1::{self, ZxdgToplevelDecorationV1},
    },
    shell::client::{
        xdg_surface::{self, XdgSurface},
        xdg_toplevel::{self, XdgToplevel},
        xdg_wm_base::{self, XdgWmBase},
    },
};

/// Viewer refresh ceiling; the instance only composes when something changed.
const FRAME_INTERVAL: Duration = Duration::from_millis(33);
const DEFAULT_SIZE: (u32, u32) = (960, 540);
const TITLE: &str = "Agent workspace";
const APP_ID: &str = "typhon-agent-view";
const LETTERBOX: [u8; 4] = [0x14, 0x10, 0x0e, 0xff];

struct ShmBuffer {
    buffer: WlBuffer,
    map: *mut u8,
    len: usize,
    size: (u32, u32),
    busy: bool,
    _fd: OwnedFd,
}

impl Drop for ShmBuffer {
    fn drop(&mut self) {
        self.buffer.destroy();
        // SAFETY: `map` came from mmap with exactly `len` bytes.
        unsafe { libc::munmap(self.map.cast(), self.len) };
    }
}

#[derive(Default)]
struct State {
    configured: bool,
    closed: bool,
    frame_pending: bool,
    window: Option<(u32, u32)>,
    buffers: Vec<Option<ShmBuffer>>,
}

pub fn run_viewer(control: &Path) -> Result<(), String> {
    let stream = UnixStream::connect(control)
        .map_err(|error| format!("cannot connect to {}: {error}", control.display()))?;
    let mut writer = stream.try_clone().map_err(|error| error.to_string())?;
    let mut reader = BufReader::new(stream);

    let connection = Connection::connect_to_env()
        .map_err(|error| format!("no Wayland session to show the viewer in: {error}"))?;
    let (globals, mut queue) =
        registry_queue_init::<State>(&connection).map_err(|error| error.to_string())?;
    let qh = queue.handle();
    let compositor: WlCompositor = globals
        .bind(&qh, 4..=6, ())
        .map_err(|error| format!("wl_compositor: {error}"))?;
    let shm: WlShm = globals
        .bind(&qh, 1..=1, ())
        .map_err(|error| format!("wl_shm: {error}"))?;
    let wm_base: XdgWmBase = globals
        .bind(&qh, 1..=6, ())
        .map_err(|error| format!("xdg_wm_base: {error}"))?;
    let decorations: Option<ZxdgDecorationManagerV1> = globals.bind(&qh, 1..=1, ()).ok();

    let surface = compositor.create_surface(&qh, ());
    let xdg_surface = wm_base.get_xdg_surface(&surface, &qh, ());
    let toplevel = xdg_surface.get_toplevel(&qh, ());
    toplevel.set_title(TITLE.to_string());
    toplevel.set_app_id(APP_ID.to_string());
    let _decoration = decorations.as_ref().map(|manager| {
        let decoration = manager.get_toplevel_decoration(&toplevel, &qh, ());
        decoration.set_mode(zxdg_toplevel_decoration_v1::Mode::ServerSide);
        decoration
    });
    surface.commit();

    let mut state = State::default();
    while !state.configured {
        queue
            .blocking_dispatch(&mut state)
            .map_err(|error| error.to_string())?;
    }

    let mut shown_serial = 0u64;
    let mut shown_size = (0, 0);
    let mut next_fetch = Instant::now();
    while !state.closed {
        let window = state.window.unwrap_or(DEFAULT_SIZE);
        let now = Instant::now();
        if now >= next_fetch && !state.frame_pending {
            next_fetch = now + FRAME_INTERVAL;
            let resized = window != shown_size;
            let since = if resized { 0 } else { shown_serial };
            if let Some((serial, frame_size, pixels)) =
                request_frame(&mut writer, &mut reader, window, since)?
            {
                let index = buffer_for(&mut state, &shm, &qh, window)?;
                let buffer = state.buffers[index].as_mut().expect("buffer just chosen");
                letterbox(buffer, frame_size, &pixels);
                buffer.busy = true;
                surface.attach(Some(&buffer.buffer), 0, 0);
                surface.damage_buffer(0, 0, window.0 as i32, window.1 as i32);
                surface.frame(&qh, ());
                state.frame_pending = true;
                surface.commit();
                shown_serial = serial;
                shown_size = window;
            }
        }
        let timeout = next_fetch.saturating_duration_since(Instant::now());
        wait_for_events(&connection, &mut queue, &mut state, timeout)?;
    }
    Ok(())
}

/// Asks for a frame; `None` when the instance reports it unchanged.
fn request_frame(
    writer: &mut UnixStream,
    reader: &mut BufReader<UnixStream>,
    max: (u32, u32),
    since: u64,
) -> Result<Option<(u64, (u32, u32), Vec<u8>)>, String> {
    let request = json!({"cmd": "frame", "max_width": max.0, "max_height": max.1, "since": since});
    writer
        .write_all(format!("{request}\n").as_bytes())
        .map_err(|error| format!("agent workspace closed: {error}"))?;
    let mut line = String::new();
    if reader
        .read_line(&mut line)
        .map_err(|error| error.to_string())?
        == 0
    {
        return Err("agent workspace closed".to_string());
    }
    let header: Value = serde_json::from_str(&line).map_err(|error| error.to_string())?;
    if header["ok"] != Value::Bool(true) {
        return Err(format!("frame refused: {}", header["error"]));
    }
    let serial = header["serial"].as_u64().unwrap_or(0);
    if header["unchanged"] == Value::Bool(true) {
        return Ok(None);
    }
    let field = |name: &str| header[name].as_u64().ok_or(format!("frame without {name}"));
    let size = (field("width")? as u32, field("height")? as u32);
    let mut pixels = vec![0u8; field("bytes")? as usize];
    if pixels.len() != size.0 as usize * size.1 as usize * 4 {
        return Err("frame size does not match its byte count".to_string());
    }
    reader
        .read_exact(&mut pixels)
        .map_err(|error| error.to_string())?;
    Ok(Some((serial, size, pixels)))
}

/// A free buffer of the window size, creating or replacing one if needed.
fn buffer_for(
    state: &mut State,
    shm: &WlShm,
    qh: &QueueHandle<State>,
    size: (u32, u32),
) -> Result<usize, String> {
    // Slots keep their index (it is the wl_buffer's user data): drop idle
    // buffers of an old window size, reuse an idle one of the right size.
    for slot in &mut state.buffers {
        if slot
            .as_ref()
            .is_some_and(|buffer| !buffer.busy && buffer.size != size)
        {
            *slot = None;
        }
    }
    if let Some(index) = state
        .buffers
        .iter()
        .position(|slot| slot.as_ref().is_some_and(|buffer| !buffer.busy))
    {
        return Ok(index);
    }
    if let Some(index) = state.buffers.iter().position(Option::is_none) {
        state.buffers[index] =
            Some(create_buffer(shm, qh, size, index).map_err(|error| error.to_string())?);
        return Ok(index);
    }
    let index = state.buffers.len();
    state.buffers.push(Some(
        create_buffer(shm, qh, size, index).map_err(|error| error.to_string())?,
    ));
    Ok(index)
}

fn create_buffer(
    shm: &WlShm,
    qh: &QueueHandle<State>,
    size: (u32, u32),
    index: usize,
) -> io::Result<ShmBuffer> {
    let stride = size.0 as usize * 4;
    let len = stride * size.1 as usize;
    // SAFETY: memfd_create with a static NUL-terminated name.
    let raw = unsafe { libc::memfd_create(c"typhon-agent-view".as_ptr(), libc::MFD_CLOEXEC) };
    if raw < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `raw` is a fresh fd we own.
    let fd = unsafe { OwnedFd::from_raw_fd(raw) };
    // SAFETY: plain ftruncate/mmap on the memfd we own; length matches.
    let map = unsafe {
        if libc::ftruncate(fd.as_raw_fd(), len as libc::off_t) < 0 {
            return Err(io::Error::last_os_error());
        }
        libc::mmap(
            std::ptr::null_mut(),
            len,
            libc::PROT_READ | libc::PROT_WRITE,
            libc::MAP_SHARED,
            fd.as_raw_fd(),
            0,
        )
    };
    if map == libc::MAP_FAILED {
        return Err(io::Error::last_os_error());
    }
    let pool = shm.create_pool(fd.as_fd(), len as i32, qh, ());
    let buffer = pool.create_buffer(
        0,
        size.0 as i32,
        size.1 as i32,
        stride as i32,
        wl_shm::Format::Xrgb8888,
        qh,
        index,
    );
    pool.destroy();
    Ok(ShmBuffer {
        buffer,
        map: map.cast(),
        len,
        size,
        busy: false,
        _fd: fd,
    })
}

/// Centres the frame in the buffer and fills the bars.
fn letterbox(buffer: &mut ShmBuffer, frame: (u32, u32), pixels: &[u8]) {
    // SAFETY: the mapping is `len` bytes and only this process writes it
    // while the compositor does not hold the buffer (`busy` is false).
    let target = unsafe { std::slice::from_raw_parts_mut(buffer.map, buffer.len) };
    let (width, height) = (buffer.size.0 as usize, buffer.size.1 as usize);
    let (fw, fh) = (
        (frame.0 as usize).min(width),
        (frame.1 as usize).min(height),
    );
    let (ox, oy) = ((width - fw) / 2, (height - fh) / 2);
    for chunk in target.chunks_exact_mut(4) {
        chunk.copy_from_slice(&LETTERBOX);
    }
    for row in 0..fh {
        let source = &pixels[row * frame.0 as usize * 4..][..fw * 4];
        let start = ((oy + row) * width + ox) * 4;
        target[start..start + fw * 4].copy_from_slice(source);
    }
}

fn wait_for_events(
    connection: &Connection,
    queue: &mut wayland_client::EventQueue<State>,
    state: &mut State,
    timeout: Duration,
) -> Result<(), String> {
    queue.flush().map_err(|error| error.to_string())?;
    queue
        .dispatch_pending(state)
        .map_err(|error| error.to_string())?;
    if let Some(guard) = queue.prepare_read() {
        let mut pollfd = libc::pollfd {
            fd: guard.connection_fd().as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        let millis = timeout.as_millis().clamp(1, 1_000) as libc::c_int;
        // SAFETY: one valid pollfd for the duration of the call.
        let ready = unsafe { libc::poll(&mut pollfd, 1, millis) };
        if ready > 0 {
            let _ = guard.read();
        }
    }
    queue
        .dispatch_pending(state)
        .map_err(|error| error.to_string())?;
    let _ = connection;
    Ok(())
}

impl Dispatch<WlRegistry, GlobalListContents> for State {
    fn event(
        _: &mut Self,
        _: &WlRegistry,
        _: <WlRegistry as wayland_client::Proxy>::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<XdgWmBase, ()> for State {
    fn event(
        _: &mut Self,
        base: &XdgWmBase,
        event: xdg_wm_base::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_wm_base::Event::Ping { serial } = event {
            base.pong(serial);
        }
    }
}

impl Dispatch<XdgSurface, ()> for State {
    fn event(
        state: &mut Self,
        surface: &XdgSurface,
        event: xdg_surface::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_surface::Event::Configure { serial } = event {
            surface.ack_configure(serial);
            state.configured = true;
        }
    }
}

impl Dispatch<XdgToplevel, ()> for State {
    fn event(
        state: &mut Self,
        _: &XdgToplevel,
        event: xdg_toplevel::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            xdg_toplevel::Event::Configure { width, height, .. } if width > 0 && height > 0 => {
                state.window = Some((width as u32, height as u32));
            }
            xdg_toplevel::Event::Close => state.closed = true,
            _ => {}
        }
    }
}

impl Dispatch<WlCallback, ()> for State {
    fn event(
        state: &mut Self,
        _: &WlCallback,
        event: wl_callback::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_callback::Event::Done { .. } = event {
            state.frame_pending = false;
        }
    }
}

impl Dispatch<WlBuffer, usize> for State {
    fn event(
        state: &mut Self,
        _: &WlBuffer,
        event: wl_buffer::Event,
        index: &usize,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_buffer::Event::Release = event
            && let Some(Some(buffer)) = state.buffers.get_mut(*index)
        {
            buffer.busy = false;
        }
    }
}

impl Dispatch<ZxdgToplevelDecorationV1, ()> for State {
    fn event(
        _: &mut Self,
        _: &ZxdgToplevelDecorationV1,
        _: zxdg_toplevel_decoration_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

delegate_noop!(State: WlCompositor);
delegate_noop!(State: ignore WlSurface);
delegate_noop!(State: WlShmPool);
delegate_noop!(State: ignore WlShm);
delegate_noop!(State: ZxdgDecorationManagerV1);
