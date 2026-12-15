//! Optional external wallpaper provider consumer on the owning EGL render thread.
//! Direct DMA-BUF sampling retains a producer lease until GPU completion.
//! Snapshot fallback decouples idle presentation from the producer. No global daemon
//! state changes. The external compositor scheduler still owns render cadence.
use super::{EglInstance, native_fence::NativeFenceFunctions};
mod direct;
pub(crate) use direct::managed;
mod native;
pub(crate) mod preview;
mod protocol;
mod wire;

use glow::HasContext;
use khronos_egl as egl;
use std::{
    io,
    os::{
        fd::{AsRawFd, FromRawFd, OwnedFd},
        unix::fs::{FileTypeExt, MetadataExt},
    },
    path::PathBuf,
    sync::atomic::{AtomicU64, Ordering},
    time::{Duration, Instant},
};

static NEXT_DISPLAY: AtomicU64 = AtomicU64::new(1);

// Unknown preserves bounded discovery on platforms where the watch failed.
// Only the native reactor publishes this state. Existing sessions keep the
// render path admitted until their owned GPU resources have been retired.
static DISCOVERY_STATE: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);
static NATIVE_SESSIONS: AtomicU64 = AtomicU64::new(0);
static ACTIVE_POINTER_SESSIONS: AtomicU64 = AtomicU64::new(0);

pub(crate) fn has_active_pointer_sessions() -> bool {
    ACTIVE_POINTER_SESSIONS.load(Ordering::Acquire) != 0
}

#[derive(Default)]
struct PointerPresence(bool);
impl PointerPresence {
    fn set(&mut self, active: bool) {
        if self.0 == active {
            return;
        }
        self.0 = active;
        if active {
            ACTIVE_POINTER_SESSIONS.fetch_add(1, Ordering::Release);
        } else {
            ACTIVE_POINTER_SESSIONS.fetch_sub(1, Ordering::Release);
        }
    }
}
impl Drop for PointerPresence {
    fn drop(&mut self) {
        self.set(false);
    }
}

/// A bounded, output-addressed one-shot PNG export.
struct SnapshotRequest {
    path: PathBuf,
    output: Option<u64>,
    expires: Instant,
}
static SNAPSHOT_REQUEST: std::sync::Mutex<Option<SnapshotRequest>> = std::sync::Mutex::new(None);
static SNAPSHOT_WAKE: std::sync::Mutex<Option<(Option<u64>, Instant)>> = std::sync::Mutex::new(None);
static SNAPSHOT_WAKE_ACTIVE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static SNAPSHOT_PENDING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub(crate) fn request_snapshot(path: PathBuf, output: Option<u64>) -> bool {
    if !has_native_sessions() { return false; }
    let mut request = SNAPSHOT_REQUEST.lock().unwrap_or_else(|e| e.into_inner());
    let expires = Instant::now() + Duration::from_secs(3);
    *request = Some(SnapshotRequest { path, output, expires });
    *SNAPSHOT_WAKE.lock().unwrap_or_else(|e| e.into_inner()) = Some((output, expires));
    SNAPSHOT_WAKE_ACTIVE.store(true, Ordering::Release);
    SNAPSHOT_PENDING.store(true, Ordering::Release);
    true
}

pub(crate) fn snapshot_needs_pump(output: u64) -> bool {
    if !SNAPSHOT_WAKE_ACTIVE.load(Ordering::Acquire) { return false; }
    let mut wake = SNAPSHOT_WAKE.lock().unwrap_or_else(|e| e.into_inner());
    if wake.as_ref().is_some_and(|(_, until)| *until <= Instant::now()) {
        *wake = None;
        SNAPSHOT_WAKE_ACTIVE.store(false, Ordering::Release);
    }
    wake.as_ref().is_some_and(|(target, _)| target.is_none_or(|id| id == output))
}

fn finish_snapshot(expires: Instant) {
    let mut wake = SNAPSHOT_WAKE.lock().unwrap_or_else(|e| e.into_inner());
    if wake.as_ref().is_some_and(|(_, until)| *until == expires) {
        *wake = None;
        SNAPSHOT_WAKE_ACTIVE.store(false, Ordering::Release);
    }
}

fn take_snapshot_request(output: Option<u64>) -> Option<SnapshotRequest> {
    if !SNAPSHOT_PENDING.load(Ordering::Acquire) { return None; }
    let mut request = SNAPSHOT_REQUEST.lock().unwrap_or_else(|e| e.into_inner());
    if request.as_ref().is_some_and(|r| r.expires <= Instant::now()) {
        *request = None;
        SNAPSHOT_PENDING.store(false, Ordering::Release);
        return None;
    }
    if request.as_ref().is_some_and(|r| r.output.is_some() && r.output != output) { return None; }
    let result = request.take();
    SNAPSHOT_PENDING.store(false, Ordering::Release);
    result
}

#[derive(Default)]
struct SnapshotReadback {
    pending: Option<(glow::Buffer, glow::Fence, (u32, u32), SnapshotRequest)>,
}
impl SnapshotReadback {
    fn destroy(&mut self, gl: &glow::Context) {
        if let Some((buffer, fence, _, request)) = self.pending.take() {
            finish_snapshot(request.expires);
            unsafe { gl.delete_sync(fence); gl.delete_buffer(buffer); }
        }
    }

    fn pump(&mut self, gl: &glow::Context, output: Option<u64>, texture: glow::Texture, size: (u32, u32)) {
        if let Some((buffer, fence, size, request)) = self.pending.take() {
            let status = unsafe { gl.client_wait_sync(fence, 0, 0) };
            if status == glow::TIMEOUT_EXPIRED && request.expires > Instant::now() {
                self.pending = Some((buffer, fence, size, request));
                return;
            }
            let pixels = if matches!(status, glow::ALREADY_SIGNALED | glow::CONDITION_SATISFIED)
                && request.expires > Instant::now() {
                unsafe {
                    let previous = gl.get_parameter_buffer(glow::PIXEL_PACK_BUFFER_BINDING);
                    gl.bind_buffer(glow::PIXEL_PACK_BUFFER, Some(buffer));
                    let len = size.0 as usize * size.1 as usize * 4;
                    let ptr = gl.map_buffer_range(glow::PIXEL_PACK_BUFFER, 0, len as i32, glow::MAP_READ_BIT);
                    let pixels = if ptr.is_null() { None } else {
                        let pixels = std::slice::from_raw_parts(ptr, len).to_vec();
                        gl.unmap_buffer(glow::PIXEL_PACK_BUFFER);
                        Some(pixels)
                    };
                    gl.bind_buffer(glow::PIXEL_PACK_BUFFER, previous);
                    pixels
                }
            } else { None };
            unsafe { gl.delete_sync(fence); gl.delete_buffer(buffer); }
            finish_snapshot(request.expires);
            if let Some(pixels) = pixels {
                if let Err(error) = encode_snapshot(pixels, size, request.path) {
                    eprintln!("wallpaper snapshot: {error}");
                }
            }
        }
        let Some(request) = take_snapshot_request(output) else { return; };
        let (w, h) = size;
        if w == 0 || h == 0 || w > 8192 || h > 8192 || u64::from(w)*u64::from(h) > 16_777_216 { finish_snapshot(request.expires); return; }
        unsafe {
            let Ok(buffer) = gl.create_buffer() else { finish_snapshot(request.expires); return; };
            let Ok(fbo) = gl.create_framebuffer() else { gl.delete_buffer(buffer); finish_snapshot(request.expires); return; };
            let previous = gl.get_parameter_framebuffer(glow::READ_FRAMEBUFFER_BINDING);
            let pack = gl.get_parameter_buffer(glow::PIXEL_PACK_BUFFER_BINDING);
            let alignment = gl.get_parameter_i32(glow::PACK_ALIGNMENT);
            gl.bind_framebuffer(glow::READ_FRAMEBUFFER, Some(fbo));
            gl.framebuffer_texture_2d(glow::READ_FRAMEBUFFER, glow::COLOR_ATTACHMENT0, glow::TEXTURE_2D, Some(texture), 0);
            let fence = if gl.check_framebuffer_status(glow::READ_FRAMEBUFFER) == glow::FRAMEBUFFER_COMPLETE {
                gl.bind_buffer(glow::PIXEL_PACK_BUFFER, Some(buffer));
                gl.buffer_data_size(glow::PIXEL_PACK_BUFFER, (w*h*4) as i32, glow::STREAM_READ);
                gl.pixel_store_i32(glow::PACK_ALIGNMENT, 4);
                gl.read_pixels(0, 0, w as i32, h as i32, glow::RGBA, glow::UNSIGNED_BYTE, glow::PixelPackData::BufferOffset(0));
                let fence = gl.fence_sync(glow::SYNC_GPU_COMMANDS_COMPLETE, 0).ok();
                gl.flush();
                fence
            } else { None };
            gl.bind_buffer(glow::PIXEL_PACK_BUFFER, pack);
            gl.pixel_store_i32(glow::PACK_ALIGNMENT, alignment);
            gl.bind_framebuffer(glow::READ_FRAMEBUFFER, previous);
            gl.delete_framebuffer(fbo);
            if let Some(fence) = fence { self.pending = Some((buffer, fence, size, request)); }
            else { gl.delete_buffer(buffer); finish_snapshot(request.expires); }
        }
    }
}

fn encode_snapshot(mut pixels: Vec<u8>, size: (u32, u32), path: PathBuf) -> Result<(), String> {
    let (width, height) = size;
    std::thread::Builder::new()
        .name("wallpaper-snapshot".into())
        .spawn(move || {
            // XRGB producers leave alpha undefined; a wallpaper is opaque.
            for pixel in pixels.chunks_exact_mut(4) {
                pixel[3] = 255;
            }
            let temporary = path.with_extension("png.partial");
            let result = (|| -> Result<(), String> {
                let file = std::fs::File::create(&temporary).map_err(|e| e.to_string())?;
                let mut encoder = png::Encoder::new(std::io::BufWriter::new(file), width, height);
                encoder.set_color(png::ColorType::Rgba);
                encoder.set_depth(png::BitDepth::Eight);
                encoder.set_compression(png::Compression::Fast);
                let mut writer = encoder.write_header().map_err(|e| e.to_string())?;
                writer
                    .write_image_data(&pixels)
                    .map_err(|e| e.to_string())?;
                writer.finish().map_err(|e| e.to_string())?;
                std::fs::rename(&temporary, &path).map_err(|e| e.to_string())
            })();
            if let Err(error) = result {
                let _ = std::fs::remove_file(&temporary);
                eprintln!("wallpaper snapshot: {error}");
            }
        })
        .map(|_| ())
        .map_err(|e| e.to_string())
}

pub(crate) fn publish_discovery_state(available: Option<bool>) {
    DISCOVERY_STATE.store(
        available.map_or(0, |v| if v { 2 } else { 1 }),
        Ordering::Release,
    );
}

pub(crate) fn has_native_sessions() -> bool {
    NATIVE_SESSIONS.load(Ordering::Acquire) != 0
}

pub(crate) fn provider_may_render() -> bool {
    runtime_enabled() && (managed::active() || DISCOVERY_STATE.load(Ordering::Acquire) != 1 || has_native_sessions())
}

struct NativeSessionPresence(bool);
impl NativeSessionPresence {
    fn new(native_output: bool) -> Self {
        if native_output {
            NATIVE_SESSIONS.fetch_add(1, Ordering::Release);
        }
        Self(native_output)
    }
}
impl Drop for NativeSessionPresence {
    fn drop(&mut self) {
        if self.0 {
            NATIVE_SESSIONS.fetch_sub(1, Ordering::Release);
        }
    }
}

pub(crate) fn runtime_enabled() -> bool {
    static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ENABLED.get_or_init(|| {
        let requested = std::env::var_os("TYPHON_WALLPAPER_RUNTIME");
        runtime_policy(
            requested.as_deref().and_then(std::ffi::OsStr::to_str),
            || provider_installed() || managed::exists() || daemon_socket_available(),
        )
    })
}

fn runtime_policy(requested: Option<&str>, available: impl FnOnce() -> bool) -> bool {
    match requested {
        Some("0") => false,
        Some("1") => true,
        _ => available(),
    }
}

/// Evaluate once per compositor process, never on the hot rendering path.
/// Explicit opt-in permits a provider to be installed/started during a session.
fn provider_installed() -> bool {
    let data_home = std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".local/share")));
    data_home.is_some_and(|root| {
        root.join("astrea/plugins/org.astrea.wallpaper.provider/state.json")
            .is_file()
            || root.join("astrea/plugins/org.astrea.wallpaper-engine/manifest.json")
                .is_file()
    })
}

// The reactor owns visibility, while the EGL render worker owns the display
// stream. The map is touched only with the wallpaper backend active. Never
// move the consumer or EGL context across threads.
fn visibility_map() -> &'static std::sync::Mutex<std::collections::HashMap<u64, bool>> {
    static MAP: std::sync::OnceLock<std::sync::Mutex<std::collections::HashMap<u64, bool>>> =
        std::sync::OnceLock::new();
    MAP.get_or_init(Default::default)
}

pub(crate) fn publish_visibility(output: u64, visible: bool) {
    let mut visibility = visibility_map()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    visibility.insert(output, visible);
    if let Some((_, publication)) = socket_publication(output) {
        publication.visible.store(visible, Ordering::Release);
        if !visible {
            publication.visibility_epoch.fetch_add(1, Ordering::Release);
            let _ = publication.take_events();
        }
    }
}

pub(super) fn published_visibility(output: u64) -> Option<bool> {
    visibility_map()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .get(&output)
        .copied()
}

/// The reactor observes readiness only. The stream state and
/// all EGL operations remain exclusively owned by the render thread.
#[derive(Clone)]
pub(crate) struct SocketObservation {
    pub(crate) fd: std::sync::Arc<OwnedFd>,
    pub(crate) writable: bool,
    pub(crate) sample_not_before: Option<Instant>,
}

impl SocketObservation {
    pub(crate) fn frame_ready(&self, pointer_active: bool) -> bool {
        let mut p = libc::pollfd {
            fd: self.fd.as_raw_fd(),
            events: libc::POLLIN
                | if self.writable && !pointer_active {
                    libc::POLLOUT
                } else {
                    0
                },
            revents: 0,
        };
        (unsafe { libc::poll(&mut p, 1, 0) }) > 0
    }
    pub(crate) fn events(&self) -> u32 {
        (libc::EPOLLIN
            | libc::EPOLLERR
            | libc::EPOLLHUP
            | libc::EPOLLRDHUP
            | libc::EPOLLET
            | if self.writable { libc::EPOLLOUT } else { 0 }) as u32
    }
}

/// Packed output-relative pointer; zero means leave, including outside the output.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) struct PointerSample(u64);
impl PointerSample {
    pub(crate) fn from_logical(
        position: (f64, f64),
        rect: (i32, i32, i32, i32),
        modifiers: u32,
    ) -> Self {
        let (x, y) = (
            position.0 - f64::from(rect.0),
            position.1 - f64::from(rect.1),
        );
        let (w, h) = (f64::from(rect.2), f64::from(rect.3));
        if !(x >= 0.0 && y >= 0.0 && x < w && y < h) {
            return Self::default();
        }
        let quantize = |v: f64, extent: f64| ((v / extent * 65536.0).floor() as u64).min(65535);
        Self(
            (1 << 36) | (u64::from(modifiers & 15) << 32) | (quantize(y, h) << 16) | quantize(x, w),
        )
    }
    pub(crate) fn with_focus(mut self, focused: bool) -> Self {
        if focused && self.0 != 0 {
            self.0 |= 1 << 37;
        }
        self
    }
    fn focused(self) -> bool {
        self.0 & (1 << 37) != 0
    }
    fn pixels(self, size: (u32, u32)) -> (f32, f32, u32) {
        if self.0 == 0 {
            return (-1.0, -1.0, 0);
        }
        let x = (self.0 & 65535) as f32 * size.0 as f32 / 65536.0;
        let y = ((self.0 >> 16) & 65535) as f32 * size.1 as f32 / 65536.0;
        (x, y, ((self.0 >> 32) & 15) as u32)
    }
}
const POINTER_INACTIVE: u64 = u64::MAX;
const POINTER_UNSENT: u64 = u64::MAX - 1;

#[derive(Debug, Clone, Copy)]
pub(crate) enum PointerEventKind {
    Button { button: u32, pressed: bool },
    Axis { dx: f32, dy: f32, source: u32 },
}
#[derive(Debug, Clone, Copy)]
pub(crate) struct PointerEvent {
    pub(crate) sample: PointerSample,
    pub(crate) kind: PointerEventKind,
}
#[derive(Default)]
struct PointerEvents {
    generation: u64,
    events: smallvec::SmallVec<[PointerEvent; 32]>,
    overflow: bool,
}

pub(crate) fn enqueue_pointer_event(output: u64, event: PointerEvent) {
    if !event.sample.focused() {
        return;
    }
    if let Some((_, publication)) = socket_publication(output) {
        publication.enqueue_event(event);
    }
}
fn pointer_timestamp() -> u64 {
    let mut ts = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    if unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut ts) } == 0 {
        ts.tv_sec as u64 * 1_000_000 + ts.tv_nsec as u64 / 1000
    } else {
        0
    }
}

/// Session-local publication: only connection/disconnection takes the registry
/// mutex on the render thread. A single atomic word publishes coherent
/// write interest and the sampling gate without allocating per frame.
pub(crate) struct SocketPublication {
    fd: std::sync::Arc<OwnedFd>,
    epoch: Instant,
    interest: AtomicU64,
    pointer: AtomicU64,
    pointer_generation: AtomicU64,
    pointer_events: std::sync::Mutex<PointerEvents>,
    events_pending: std::sync::atomic::AtomicBool,
    dispatch_pending: std::sync::atomic::AtomicBool,
    visible: std::sync::atomic::AtomicBool,
    visibility_epoch: AtomicU64,
}
impl SocketPublication {
    fn new(fd: OwnedFd) -> Self {
        Self {
            fd: std::sync::Arc::new(fd),
            epoch: Instant::now(),
            interest: AtomicU64::new(0),
            pointer: AtomicU64::new(POINTER_INACTIVE),
            pointer_generation: AtomicU64::new(0),
            pointer_events: Default::default(),
            events_pending: std::sync::atomic::AtomicBool::new(false),
            dispatch_pending: std::sync::atomic::AtomicBool::new(false),
            visible: std::sync::atomic::AtomicBool::new(true),
            visibility_epoch: AtomicU64::new(0),
        }
    }
    fn publish(&self, writable: bool, deadline: Option<Instant>) {
        let ticks = deadline.map_or(0, |deadline| {
            (deadline
                .saturating_duration_since(self.epoch)
                .as_nanos()
                .min(u128::from((u64::MAX >> 1) - 1)) as u64)
                + 1
        });
        self.interest
            .store((ticks << 1) | u64::from(writable), Ordering::Release);
    }
    pub(crate) fn interest(&self) -> (bool, Option<Instant>) {
        let interest = self.interest.load(Ordering::Acquire);
        let ticks = interest >> 1;
        (
            interest & 1 != 0,
            (ticks != 0).then(|| self.epoch + Duration::from_nanos(ticks - 1)),
        )
    }
    pub(crate) fn begin_pointer_dispatch(self: &std::sync::Arc<Self>) -> Option<PointerDispatch> {
        if !self.pointer_active() || !self.visible.load(Ordering::Acquire) {
            return None;
        }
        self.dispatch_pending
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .ok()?;
        Some(PointerDispatch(
            self.clone(),
            self.visibility_epoch.load(Ordering::Acquire),
        ))
    }
    pub(crate) fn pointer_active(&self) -> bool {
        self.visible.load(Ordering::Acquire)
            && self.pointer.load(Ordering::Acquire) != POINTER_INACTIVE
    }
    pub(crate) fn pointer_pending(&self, sample: impl FnOnce() -> PointerSample) -> bool {
        let sent = self.pointer.load(Ordering::Acquire);
        if sent == POINTER_INACTIVE || !self.visible.load(Ordering::Acquire) {
            return false;
        }
        self.events_pending.load(Ordering::Acquire)
            || sent != sample().0
            || self.pointer_write_ready()
    }
    fn pointer_write_ready(&self) -> bool {
        if self.interest.load(Ordering::Acquire) & 1 == 0 {
            return false;
        }
        let mut poll = libc::pollfd {
            fd: self.fd.as_raw_fd(),
            events: libc::POLLOUT,
            revents: 0,
        };
        (unsafe { libc::poll(&mut poll, 1, 0) }) > 0 && poll.revents & libc::POLLOUT != 0
    }
    fn enqueue_event(&self, event: PointerEvent) {
        let generation = self.pointer_generation.load(Ordering::Acquire);
        if generation == 0 || !self.visible.load(Ordering::Acquire) {
            return;
        }
        let mut queue = self
            .pointer_events
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if self.pointer_generation.load(Ordering::Acquire) != generation
            || !self.visible.load(Ordering::Acquire)
        {
            return;
        }
        if queue.generation != generation {
            *queue = PointerEvents {
                generation,
                ..Default::default()
            };
        }
        // No unbounded input backlog. Overflow cancels held buttons on the
        // render owner, rather than risking an unmatched press.
        if queue.events.len() >= 32 {
            queue.events.clear();
            queue.overflow = true;
        }
        if !queue.overflow {
            queue.events.push(event);
        }
        self.events_pending.store(true, Ordering::Release);
    }
    fn take_events(&self) -> Option<PointerEvents> {
        if !self.events_pending.load(Ordering::Acquire) {
            return None;
        }
        let mut queue = self
            .pointer_events
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let events = std::mem::take(&mut *queue);
        self.events_pending.store(false, Ordering::Release);
        Some(events)
    }
    pub(crate) fn observation(&self) -> SocketObservation {
        let (writable, sample_not_before) = self.interest();
        SocketObservation {
            fd: self.fd.clone(),
            writable,
            sample_not_before,
        }
    }
}

/// A single optional input command may be queued alongside the ordinary
/// render command. Dropping the permit (including on rejected sends) reopens it.
pub(crate) struct PointerDispatch(std::sync::Arc<SocketPublication>, u64);
impl Drop for PointerDispatch {
    fn drop(&mut self) {
        self.0.dispatch_pending.store(false, Ordering::Release);
    }
}
impl PointerDispatch {
    fn matches(&self, publication: &SocketPublication) -> bool {
        std::ptr::eq(self.0.as_ref(), publication)
            && self.1 == publication.visibility_epoch.load(Ordering::Acquire)
    }
}

static SOCKET_REGISTRY_REVISION: AtomicU64 = AtomicU64::new(0);

pub(crate) fn socket_registry_revision() -> u64 {
    SOCKET_REGISTRY_REVISION.load(Ordering::Acquire)
}

fn socket_map()
-> &'static std::sync::Mutex<std::collections::HashMap<u64, std::sync::Arc<SocketPublication>>> {
    static MAP: std::sync::OnceLock<
        std::sync::Mutex<std::collections::HashMap<u64, std::sync::Arc<SocketPublication>>>,
    > = std::sync::OnceLock::new();
    MAP.get_or_init(Default::default)
}

pub(crate) fn socket_publication(output: u64) -> Option<(u64, std::sync::Arc<SocketPublication>)> {
    let registry = socket_map()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    Some((socket_registry_revision(), registry.get(&output)?.clone()))
}

fn retry_map() -> &'static std::sync::Mutex<std::collections::HashMap<u64, Instant>> {
    static MAP: std::sync::OnceLock<std::sync::Mutex<std::collections::HashMap<u64, Instant>>> =
        std::sync::OnceLock::new();
    MAP.get_or_init(Default::default)
}

pub(crate) fn retry_deadline(output: u64) -> Option<Instant> {
    retry_map()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .get(&output)
        .copied()
}

fn publish_retry(output: Option<u64>, deadline: Option<Instant>) {
    if let Some(output) = output {
        let mut map = retry_map()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(deadline) = deadline {
            map.insert(output, deadline);
        } else {
            map.remove(&output);
        }
    }
}

pub(crate) fn event_driven_enabled() -> bool {
    static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ENABLED
        .get_or_init(|| std::env::var_os("TYPHON_WALLPAPER_EVENT_DRIVEN").is_none_or(|v| v != "0"))
}

pub(crate) const PROVIDER_DISCOVERY_INTERVAL: Duration = Duration::from_secs(1);

pub(crate) fn direct_backend_enabled() -> bool {
    direct::enabled()
}

pub(crate) fn daemon_socket_available() -> bool {
    direct_backend_enabled() || socket_path().is_ok()
}

pub(crate) fn frame_interval_ns() -> u64 {
    static INTERVAL: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *INTERVAL.get_or_init(|| {
        let fps = std::env::var("TYPHON_WALLPAPER_FPS")
            .ok()
            .and_then(|v| v.parse::<u64>().ok())
            .unwrap_or(30)
            .clamp(1, 60);
        1_000_000_000u64.div_ceil(fps)
    })
}

/// Native pixels are not represented by Wayland surface commit sequences.
/// Keep their presentation debt until the exact rendered revision flips.
#[derive(Default)]
pub(super) struct WallpaperRevision {
    current: u64,
    presented: u64,
    // A texture replacement is not a source replacement. If the layer
    // changes (or native pixels appear/disappear), the old contribution
    // must be repaired even outside the current layer's exposed region.
    source_change_pending: bool,
}
impl WallpaperRevision {
    pub(super) fn changed(&mut self) {
        self.current = self.current.wrapping_add(1);
    }
    pub(super) fn source_changed(&mut self) {
        self.changed();
        self.source_change_pending = true;
    }
    pub(super) fn needs_full_damage(&self) -> bool {
        self.source_change_pending
    }
    pub(super) fn current(&self) -> u64 {
        self.current
    }
    pub(super) fn needs_damage(&self) -> bool {
        self.current != self.presented
    }
    /// Returns whether this physical transition changed wallpaper pixels.
    pub(super) fn commit_presented(&mut self, revision: u64) -> bool {
        let changed = self.presented != revision;
        self.presented = revision;
        if revision == self.current {
            self.source_change_pending = false;
        }
        changed
    }
}

#[derive(Default)]
struct FrameGate {
    next: Option<Instant>,
}
impl FrameGate {
    fn allows(&self, now: Instant) -> bool {
        self.next.is_none_or(|next| now >= next)
    }
    fn sampled(&mut self, now: Instant, interval: Duration) {
        self.next = Some(now + interval);
    }
}

#[derive(Default)]
struct StreamState {
    generation: u64,
    slots: u32,
    size: (u32, u32),
    seq: u64,
    changed: bool,
    hidden: bool,
    failed: bool,
    pending: Option<PendingFrame>,
    retained: Option<RetainedTexture>,
    active: Option<ActiveFrame>,
}

impl StreamState {
    fn texture(&self) -> Option<glow::Texture> {
        self.active
            .as_ref()
            .map(|f| f.texture)
            .or_else(|| self.retained.as_ref().map(|t| t.texture))
    }
}

/// A producer slot remains leased until all prior draws on the owning EGL
/// context have completed. Never acknowledge it merely because it was drawn.
struct ActiveFrame {
    lease: PendingFrame,
    texture: glow::Texture,
    expires_at: Instant,
}

/// One owned, unsampled producer frame. Newer frames supersede this
/// lease without an EGL acquire wait or GPU copy.
struct PendingFrame {
    buffer_index: u32,
    generation: u64,
    seq: u64,
    acquire: Option<OwnedFd>,
    release: Option<OwnedFd>,
}

struct DispatchScope<'a> {
    egl: &'a EglInstance,
    display: egl::Display,
    gl: &'a glow::Context,
    fence: NativeFenceFunctions,
}

struct RetainedTexture {
    texture: glow::Texture,
    read: glow::Framebuffer,
    draw: glow::Framebuffer,
    size: (u32, u32),
}

impl RetainedTexture {
    fn new(gl: &glow::Context, size: (u32, u32)) -> Result<Self, String> {
        unsafe {
            let texture = gl.create_texture()?;
            let read = match gl.create_framebuffer() {
                Ok(value) => value,
                Err(error) => {
                    gl.delete_texture(texture);
                    return Err(error);
                }
            };
            let draw = match gl.create_framebuffer() {
                Ok(value) => value,
                Err(error) => {
                    gl.delete_framebuffer(read);
                    gl.delete_texture(texture);
                    return Err(error);
                }
            };
            let previous = gl.get_parameter_texture(glow::TEXTURE_BINDING_2D);
            gl.bind_texture(glow::TEXTURE_2D, Some(texture));
            for (parameter, value) in [
                (glow::TEXTURE_MIN_FILTER, glow::LINEAR),
                (glow::TEXTURE_MAG_FILTER, glow::LINEAR),
                (glow::TEXTURE_WRAP_S, glow::CLAMP_TO_EDGE),
                (glow::TEXTURE_WRAP_T, glow::CLAMP_TO_EDGE),
            ] {
                gl.tex_parameter_i32(glow::TEXTURE_2D, parameter, value as i32);
            }
            gl.tex_image_2d(
                glow::TEXTURE_2D,
                0,
                glow::RGBA8 as i32,
                size.0 as i32,
                size.1 as i32,
                0,
                glow::RGBA,
                glow::UNSIGNED_BYTE,
                glow::PixelUnpackData::Slice(None),
            );
            gl.bind_texture(glow::TEXTURE_2D, previous);
            Ok(Self {
                texture,
                read,
                draw,
                size,
            })
        }
    }

    fn copy(&self, gl: &glow::Context, source: glow::Texture) -> Result<(), String> {
        unsafe {
            let read = gl.get_parameter_framebuffer(glow::READ_FRAMEBUFFER_BINDING);
            let draw = gl.get_parameter_framebuffer(glow::DRAW_FRAMEBUFFER_BINDING);
            let scissor = gl.is_enabled(glow::SCISSOR_TEST);
            gl.disable(glow::SCISSOR_TEST);
            gl.bind_framebuffer(glow::READ_FRAMEBUFFER, Some(self.read));
            gl.framebuffer_texture_2d(
                glow::READ_FRAMEBUFFER,
                glow::COLOR_ATTACHMENT0,
                glow::TEXTURE_2D,
                Some(source),
                0,
            );
            gl.bind_framebuffer(glow::DRAW_FRAMEBUFFER, Some(self.draw));
            gl.framebuffer_texture_2d(
                glow::DRAW_FRAMEBUFFER,
                glow::COLOR_ATTACHMENT0,
                glow::TEXTURE_2D,
                Some(self.texture),
                0,
            );
            let complete = gl.check_framebuffer_status(glow::READ_FRAMEBUFFER)
                == glow::FRAMEBUFFER_COMPLETE
                && gl.check_framebuffer_status(glow::DRAW_FRAMEBUFFER)
                    == glow::FRAMEBUFFER_COMPLETE;
            if complete {
                let (w, h) = (self.size.0 as i32, self.size.1 as i32);
                gl.blit_framebuffer(
                    0,
                    0,
                    w,
                    h,
                    0,
                    0,
                    w,
                    h,
                    glow::COLOR_BUFFER_BIT,
                    glow::NEAREST,
                );
            }
            let error = gl.get_error();
            // Do not keep a producer image attached past its release.
            gl.framebuffer_texture_2d(
                glow::READ_FRAMEBUFFER,
                glow::COLOR_ATTACHMENT0,
                glow::TEXTURE_2D,
                None,
                0,
            );
            gl.bind_framebuffer(glow::READ_FRAMEBUFFER, read);
            gl.bind_framebuffer(glow::DRAW_FRAMEBUFFER, draw);
            if scissor {
                gl.enable(glow::SCISSOR_TEST);
            }
            if !complete || error != glow::NO_ERROR {
                return Err(format!(
                    "wallpaper blit failed (complete={complete}, GL={error:#x})"
                ));
            }
            Ok(())
        }
    }

    fn destroy(self, gl: &glow::Context) {
        unsafe {
            gl.delete_framebuffer(self.read);
            gl.delete_framebuffer(self.draw);
            gl.delete_texture(self.texture);
        }
    }
}

struct Session {
    native: native::NativeConsumer,
    state: StreamState,
    deadline: Instant,
    metrics: (u32, u32),
    refresh_millihz: u32,
    gate: FrameGate,
    fence: NativeFenceFunctions,
    observer: Option<std::sync::Arc<SocketPublication>>,
    observer_fd:i32,
    published_interest: Option<(bool, Option<Instant>)>,
    output: Option<u64>,
    _presence: NativeSessionPresence,
    pointer: Option<(u64, PointerSample, (u32, u32))>,
    pointer_presence: PointerPresence,
    held_buttons: [Option<PointerSample>; 8],
    pointer_generation: u64,
    preview: preview::Readback,
    snapshot: SnapshotReadback,
}

fn socket_path() -> io::Result<PathBuf> {
    let path = PathBuf::from(
        std::env::var_os("XDG_RUNTIME_DIR")
            .ok_or_else(|| io::Error::other("XDG_RUNTIME_DIR missing"))?,
    );
    if !path.is_absolute() {
        return Err(io::Error::other("runtime directory is not absolute"));
    }
    let path = path.join("waywallen/display.sock");
    let meta = std::fs::symlink_metadata(&path)?;
    if !meta.file_type().is_socket() || meta.uid() != unsafe { libc::geteuid() } {
        return Err(io::Error::other("invalid Waywallen socket owner/type"));
    }
    Ok(path)
}

impl Session {
    #[cfg(test)]
    fn new(
        egl: &EglInstance,
        display: egl::Display,
        size: (u32, u32),
        output: Option<u64>,
        refresh_millihz: u32,
    ) -> Result<Self, String> {
        Self::new_selected(egl,display,size,output,refresh_millihz,None)
    }
    fn new_selected(egl:&EglInstance,display:egl::Display,size:(u32,u32),output:Option<u64>,refresh_millihz:u32,selected:Option<std::sync::Arc<direct::selection::Selection>>)->Result<Self,String>{
        let is_direct=selected.as_ref().map_or_else(direct_backend_enabled,|v|!matches!(**v,direct::selection::Selection::Legacy));
        let is_engine=selected.as_ref().is_some_and(|v|matches!(**v,direct::selection::Selection::Engine{..}))
            || selected.is_none()&&std::env::var_os("TYPHON_WALLPAPER_ENGINE_PROJECT").is_some();
        let path = if is_direct {
            PathBuf::new()
        } else {
            socket_path().map_err(|e| e.to_string())?
        };
        let name = match output {
            Some(output) => format!("Typhon-native-{output}"),
            None => format!(
                "Typhon-test-{}-{}",
                std::process::id(),
                NEXT_DISPLAY.fetch_add(1, Ordering::Relaxed)
            ),
        };
        let fence = NativeFenceFunctions::load(egl, display).map_err(|e| e.to_string())?;
        let native = native::NativeConsumer::new(egl, display, &path, name, size, refresh_millihz,selected)?;
        Ok(Self {
            native,
            state: StreamState::default(),
            deadline: Instant::now() + Duration::from_secs(if is_engine { 60 } else if is_direct { 15 } else { 5 }),
            metrics: size,
            refresh_millihz,
            gate: FrameGate::default(),
            fence,
            observer: None,
            observer_fd:-1,
            published_interest: None,
            output,
            _presence: NativeSessionPresence::new(output.is_some()),
            pointer: None,
            pointer_presence: PointerPresence::default(),
            held_buttons: [None; 8],
            pointer_generation: 0,
            preview: Default::default(),
            snapshot: Default::default(),
        })
    }

    fn pump(
        &mut self,
        egl: &EglInstance,
        display: egl::Display,
        gl: &glow::Context,
        size: (u32, u32),
        refresh_millihz: u32,
    ) -> bool {
        self.state.changed = false;
        let scope = DispatchScope {
            egl,
            display,
            gl,
            fence: self.fence,
        };
        let result = (|| {
            if !self.native.ready() && Instant::now() >= self.deadline {
                return Err("wallpaper handshake timeout".into());
            }
            if size != self.metrics || refresh_millihz != self.refresh_millihz {
                // A producer may wait for all leases before reallocating.
                self.native.retire_active(&mut self.state, &scope, true)?;
                self.native
                    .metrics(size, refresh_millihz)
                    .map_err(|e| e.to_string())?;
                if size != self.metrics && self.pointer_presence.0 {
                    self.pointer = None;
                    if let Some(publication) = &self.observer {
                        publication.pointer.store(POINTER_UNSENT, Ordering::Release);
                    }
                }
                self.metrics = size;
                self.refresh_millihz = refresh_millihz;
            }
            if !self.state.failed {
                self.native.pump(&mut self.state, &scope, &mut self.gate)?;
            }
            Ok::<(), String>(())
        })();
        if let Err(error) = result {
            self.state.failed = true;
            eprintln!("wallpaper runtime: {error}");
        }
        if !self.state.failed {
            self.publish_socket();
        }
        if self.native.ready() && !self.state.failed {
            if let Some(texture) = self.state.texture() {
                self.preview
                    .pump(gl, self.output, texture, self.state.size, self.state.seq);
            }
            if let Some(texture) = self.state.texture() {
                self.snapshot.pump(gl, self.output, texture, self.state.size);
            }
        }
        self.state.changed
    }

    fn release_pointer_buttons(&mut self) -> io::Result<()> {
        for (index, held) in self.held_buttons.iter_mut().enumerate() {
            if let Some(sample) = held.take() {
                self.native.pointer_event(
                    PointerEvent {
                        sample,
                        kind: PointerEventKind::Button {
                            button: 0x110 + index as u32,
                            pressed: false,
                        },
                    },
                    self.metrics,
                    pointer_timestamp(),
                )?;
            }
        }
        Ok(())
    }
    fn forward_pointer_events(&mut self, sample: PointerSample, active: bool) -> io::Result<bool> {
        let generation = if active { self.state.generation } else { 0 };
        if self.pointer_generation != generation {
            if self.pointer_generation == self.state.generation {
                self.release_pointer_buttons()?;
            }
            self.held_buttons = [None; 8];
            self.pointer_generation = generation;
            if let Some(publication) = &self.observer {
                publication
                    .pointer_generation
                    .store(generation, Ordering::Release);
            }
        }
        let events = self.observer.as_ref().and_then(|p| p.take_events());
        let mut changed = false;
        if active
            && let Some(events) = events
            && events.generation == generation
        {
            if events.overflow {
                self.release_pointer_buttons()?;
                changed = true;
            }
            for event in events.events {
                if let PointerEventKind::Button { button, pressed } = event.kind {
                    let Some(index) = button.checked_sub(0x110).filter(|i| *i < 8) else {
                        continue;
                    };
                    let slot = &mut self.held_buttons[index as usize];
                    if pressed == slot.is_some() {
                        continue;
                    }
                    *slot = pressed.then_some(event.sample);
                }
                self.native
                    .pointer_event(event, self.metrics, pointer_timestamp())?;
                changed = true;
            }
        }
        if !sample.focused() && self.held_buttons.iter().any(Option::is_some) {
            self.release_pointer_buttons()?;
            changed = true;
        }
        Ok(changed)
    }

    fn sync_pointer_presence(&mut self, active: bool) {
        if self.pointer_presence.0 == active
            && (!active || self.pointer_generation == self.state.generation)
        {
            return;
        }
        // The generation is published only after the old state is retired.
        if self.pointer_presence.0 {
            let same_pool = self.pointer_generation == self.state.generation;
            if same_pool {
                let result = self.forward_pointer(PointerSample::default(), false);
                if let Err(error) = result {
                    self.fail_pointer(error);
                }
            } else {
                self.held_buttons = [None; 8];
                if let Some(p) = &self.observer {
                    let _ = p.take_events();
                }
            }
        }
        self.pointer = None;
        self.pointer_generation = if active { self.state.generation } else { 0 };
        self.pointer_presence.set(active);
        if let Some(p) = &self.observer {
            p.pointer_generation
                .store(self.pointer_generation, Ordering::Release);
            p.pointer.store(
                if active {
                    POINTER_UNSENT
                } else {
                    POINTER_INACTIVE
                },
                Ordering::Release,
            );
        }
    }

    fn fail_pointer(&mut self, error: io::Error) {
        self.state.failed = true;
        self.pointer_presence.set(false);
        if let Some(p) = &self.observer {
            p.pointer_generation.store(0, Ordering::Release);
            p.pointer.store(POINTER_INACTIVE, Ordering::Release);
        }
        // Wake the normal connection recovery path even without a frame.
        unsafe {
            libc::shutdown(self.native.fd(), libc::SHUT_RDWR);
        }
        eprintln!("wallpaper pointer: {error}");
    }

    fn forward_pointer(&mut self, sample: PointerSample, active: bool) -> io::Result<()> {
        let changed = self.forward_pointer_events(sample, active)?;
        if changed {
            self.pointer = None;
        }
        let next = (self.state.generation, sample, self.metrics);
        if self.native.ready() && (changed || self.pointer != Some(next)) {
            let (x, y, modifiers) = sample.pixels(self.metrics);
            self.native
                .pointer_motion(x, y, pointer_timestamp(), modifiers)?;
            self.pointer = Some(next);
            if let Some(p) = &self.observer {
                p.pointer.store(
                    if active { sample.0 } else { POINTER_INACTIVE },
                    Ordering::Release,
                );
            }
        }
        self.native.flush_pointer()?;
        self.publish_socket();
        Ok(())
    }

    fn wants_writable(&self) -> bool {
        self.native.wants_write()
    }
    fn set_hidden(&mut self, hidden: bool) {
        // Release any held buttons while the direct transport still permits
        // pointer delivery. Once paused it deliberately drops pointer events.
        if hidden && !self.state.hidden && self.pointer_presence.0 {
            self.sync_pointer_presence(false);
        }
        self.state.hidden = hidden;
        self.state.failed |= self.native.window_state(hidden).is_err();
    }

    fn publish_socket(&mut self) {
        let Some(output) = self.output else {
            return;
        };
        let fd=self.native.fd();
        if fd<0{return;}
        if self.observer_fd!=fd{
            // Switch from startup eventfd to the connected wire without
            // leaving the reactor observing a permanently readable eventfd.
            self.observer=None;
            self.published_interest=None;
            self.observer_fd=-1;
        }
        if self.observer.is_none() {
            let dup = unsafe { libc::fcntl(fd, libc::F_DUPFD_CLOEXEC, 0) };
            if dup < 0 {
                return;
            }
            let publication =
                std::sync::Arc::new(SocketPublication::new(unsafe { OwnedFd::from_raw_fd(dup) }));
            publication.publish(self.wants_writable(), self.gate.next);

            publication
                .pointer_generation
                .store(self.pointer_generation, Ordering::Release);
            if self.pointer_presence.0 {
                publication.pointer.store(POINTER_UNSENT, Ordering::Release);
            }
            {
                // Lock order matches publish_visibility; no stale visible
                // state can escape registration racing a lock/VT transition.
                let visibility = visibility_map()
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                publication.visible.store(
                    visibility
                        .get(&output)
                        .copied()
                        .unwrap_or(!self.state.hidden),
                    Ordering::Release,
                );
                let mut map = socket_map()
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                map.insert(output, publication.clone());
                SOCKET_REGISTRY_REVISION.fetch_add(1, Ordering::Release);
            }
            self.published_interest = Some((self.wants_writable(), self.gate.next));
            self.observer = Some(publication);
            self.observer_fd=fd;
        }
        if let Some(publication) = self.observer.as_ref() {
            let interest = (self.wants_writable(), self.gate.next);
            if self.published_interest != Some(interest) {
                publication.publish(interest.0, interest.1);
                self.published_interest = Some(interest);
            }
        }
    }

    fn destroy(mut self, egl: &EglInstance, display: egl::Display, gl: &glow::Context) {
        self.preview.destroy(gl);
        self.snapshot.destroy(gl);
        self.native.destroy(
            &mut self.state,
            &DispatchScope {
                egl,
                display,
                gl,
                fence: self.fence,
            },
        );
        if let Some(fd) = self.observer.take() {
            fd.visible.store(false, Ordering::Release);
            fd.pointer_generation.store(0, Ordering::Release);
            fd.pointer.store(POINTER_INACTIVE, Ordering::Release);
            // A reactor duplicate must not extend a disconnected session.
            unsafe {
                libc::shutdown(fd.fd.as_raw_fd(), libc::SHUT_RDWR);
            }
            if let Some(output) = self.output {
                let mut map = socket_map()
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if map
                    .get(&output)
                    .is_some_and(|watch| std::sync::Arc::ptr_eq(watch, &fd))
                {
                    map.remove(&output);
                    SOCKET_REGISTRY_REVISION.fetch_add(1, Ordering::Release);
                }
            }
        }
        if let Some(texture) = self.state.retained.take() {
            texture.destroy(gl);
        }
    }
}

pub(super) struct NativeWallpaper {
    selection_revision:u64,
    selection_min_seq:Option<u64>,
    selection:Option<std::sync::Arc<managed::Binding>>,
    enabled: bool,
    session: Option<Box<Session>>,
    transition: Option<(u64, RetainedTexture)>,
    last_metrics: Option<(u64, (u32, u32))>,
    retry_at: Option<Instant>,
    direct_failures:u8,
    web_cpu_fallback: bool,
    stable_since:Option<Instant>,
    output: Option<u64>,
    visible: bool,
    background: bool,
    refresh_millihz: u32,
    visibility_check_at: Option<Instant>,
    hidden_drain_until: Option<Instant>,
}
impl NativeWallpaper {
    pub(super) fn new() -> Self {
        Self {
            enabled: runtime_enabled(),
            selection_revision:0,
            selection_min_seq:None,
            selection:None,
            session: None,
            transition: None,
            last_metrics: None,
            retry_at: None,
            direct_failures:0,
            web_cpu_fallback:false,
            stable_since:None,
            output: None,
            visible: true,
            background: false,
            refresh_millihz: 60_000,
            visibility_check_at: None,
            hidden_drain_until: None,
        }
    }

    fn schedule_failure(&mut self, fast_fallback: bool){
        self.selection_min_seq=None;
        if let Some(b)=&self.selection{b.set_phase(managed::Phase::Failed);}
        let delay=if fast_fallback {
            // Only the first accelerated-to-CPU transition uses this path.
            // Ordinary failures retain exponential backoff.
            Duration::from_millis(100)
        }else if self.selection.as_ref().map_or_else(direct_backend_enabled,|b|!b.legacy()){
            let seconds=(5u64<<self.direct_failures.min(4)).min(60);
            self.direct_failures=self.direct_failures.saturating_add(1);
            Duration::from_secs(seconds)
        }else{Duration::from_secs(5)};
        self.stable_since=None;
        self.retry_at=Some(Instant::now()+delay);
        publish_retry(self.output,self.retry_at);
    }

    pub(super) fn set_background(&mut self, background: bool) {
        self.background = background;
    }

    pub(super) fn set_output(&mut self, output: u64, visible: bool, refresh_millihz: u32) {
        if self.output!=Some(output){self.selection_revision=0;}
        self.output = Some(output);
        self.visible = visible;
        self.refresh_millihz = refresh_millihz;
    }

    // Reconfiguration runs on the EGL owner. Destroy the previous stream,
    // retire fences and release the generation lease via worker teardown.
    // A failed launch never silently reconnects to a different source.
    pub(super) fn apply_selection(&mut self,egl:&EglInstance,display:egl::Display,gl:&glow::Context,output:u64)->bool{
        if !self.enabled||!managed::active(){return false;}
        let revision=managed::binding_revision();
        if self.output==Some(output)&&self.selection_revision==revision{return false;}
        let next=managed::binding(output);
        self.selection_revision=revision;
        let same=matches!((&self.selection,&next),(Some(a),Some(b)) if std::sync::Arc::ptr_eq(a,b));
        if same && self.output==Some(output){return false;}
        // Compare against the actually applied selection, not the previous
        // reactor revision (which may have been coalesced while EGL was busy).
        if self.output==Some(output)
            && let (Some(old),Some(next_binding),Some(session))=(&self.selection,&next,self.session.as_mut())
            && session.output == Some(output)
            && !session.state.failed
            && session.native.apply_selection_patch(&old.selection,&next_binding.selection).unwrap_or(false)
        {
            session.gate.next=None;
            self.selection_min_seq=Some(session.state.seq);
            self.selection=next;
            if let Some(b)=&self.selection{b.set_audio_control(session.native.audio_control());b.set_phase(managed::Phase::Starting);b.acknowledge();}
            return false;
        }
        let had_texture = self.transition.is_some()
            || self.session.as_ref().is_some_and(|s| s.state.texture().is_some());
        if let Some(session)=self.session.as_mut(){session.sync_pointer_presence(false);}
        let previous=self.output;
        let termination=self.session.as_ref().and_then(|s|s.native.termination());
        if let Some(b)=&self.selection{b.set_phase(managed::Phase::Stopping);}
        // Keep one owned copy of the previously displayed pixels while
        // the replacement starts. Copy precedes the producer release fence.
        // Never retain across output changes or an explicit Off.
        if next.as_ref().is_some_and(|binding| !binding.off()) {
            self.freeze_transition(egl, display, gl, output);
            self.destroy_session(egl, display, gl);
        } else {
            self.destroy_session(egl, display, gl);
            self.clear_transition(gl);
        }
        publish_retry(previous,None);
        self.output=Some(output);
        self.retry_at=None;self.direct_failures=0;self.stable_since=None;
        self.web_cpu_fallback=false;
        self.selection=next;
        self.selection_min_seq=None;
        if let Some(b)=&self.selection{
            if b.off(){
                if let Some(t)=termination{b.stopping(t);}else{b.set_phase(managed::Phase::Stopped);}
            }else{b.set_phase(managed::Phase::Starting);}
            b.acknowledge();
        }
        // Start the cancelable worker on the selection command, instead of
        // waiting for a later draw. Reuse only metrics of this output.
        // Do not prewarm speculative or hidden wallpapers.
        if self.selection.as_ref().is_some_and(|b| !b.off() && !b.legacy())
            && let Some((_, size)) = self.last_metrics.filter(|(id, _)| *id == output)
        {
            self.visible = published_visibility(output).unwrap_or(self.visible);
            if self.visible {
                self.start_session(egl, display, size);
            }
        }
        had_texture
    }

    fn start_session(&mut self, egl: &EglInstance, display: egl::Display, size: (u32, u32)) {
        if self.session.is_some() { return; }
        if let Some(b) = &self.selection { b.set_phase(managed::Phase::Starting); }
        let launch_selection = self.selection.as_ref().map(|b| {
            if self.web_cpu_fallback {
                b.selection.with_web_cpu_fallback().map(std::sync::Arc::new)
                    .unwrap_or_else(|| b.selection.clone())
            } else { b.selection.clone() }
        });
        match Session::new_selected(egl, display, size, self.output, self.refresh_millihz, launch_selection) {
            Ok(mut session) => {
                self.retry_at = None;
                publish_retry(self.output, None);
                // Wake the normal owner when the worker connects even if
                // no unrelated frame has been requested meanwhile.
                session.publish_socket();
                if let Some(b)=&self.selection { b.set_audio_control(session.native.audio_control()); }
                self.visibility_check_at = Some(session.deadline.min(Instant::now()+Duration::from_millis(250)));
                self.session = Some(Box::new(session));
            }
            Err(error) => {
                eprintln!("wallpaper runtime: {error}");
                self.schedule_failure(false);
            }
        }
    }

    pub(super) fn pump(
        &mut self,
        egl: &EglInstance,
        display: egl::Display,
        gl: &glow::Context,
        size: (u32, u32),
    ) -> bool {
        if !self.enabled {return false;}
        let mut source_changed=false;
        if let Some(output)=self.output{
            self.last_metrics = Some((output, size));
            source_changed=self.apply_selection(egl,display,gl,output);
        }
        if managed::active() && self.output.is_some() && self.selection.is_none(){return source_changed;}
        if self.selection.as_ref().is_some_and(|b|b.off()){return source_changed;}
        if self
            .session
            .as_ref()
            .is_some_and(|session| session.output != self.output)
        {
            self.destroy(egl, display, gl);
            self.retry_at = None;
        }
        if self.session.is_none() {
            if self.retry_at.is_some_and(|retry| retry > Instant::now()) {
                return source_changed;
            }
            if !self.visible {
                return source_changed;
            }
            // Normal installations have no wallpaper provider at all. Avoid
            // loading EGL extensions or logging failed connections on static
            // desktops. The reactor polls for discovery at a bounded cadence.
            let available=self.selection.as_ref().map_or_else(daemon_socket_available,|b|!b.legacy()||socket_path().is_ok());
            if !available {
                self.retry_at = Some(Instant::now() + PROVIDER_DISCOVERY_INTERVAL);
                publish_retry(self.output, self.retry_at);
                return source_changed;
            }
            self.start_session(egl, display, size);
        }
        let Some(session) = self.session.as_mut() else {
            return source_changed;
        };
        if session.state.hidden == self.visible {
            session.set_hidden(!self.visible);
            // Stop-on-fullscreen can asynchronously unbind its producer pool.
            // Drain that transition promptly, but do not poll forever if a
            // user's policy is pause and keeps the pool bound.
            self.hidden_drain_until =
                (!self.visible).then(|| Instant::now() + Duration::from_secs(2));
        }
        let mut changed = session.pump(egl, display, gl, size, self.refresh_millihz);
        if !session.state.failed && session.state.texture().is_some()
            && self.selection_min_seq.is_none_or(|seq|session.state.seq!=seq)
            && let Some(b)=&self.selection
            && b.phase()==managed::Phase::Starting{
            b.set_phase(managed::Phase::FrameReady);
            self.selection_min_seq=None;
        }
        // Only a valid new frame may replace the frozen previous wallpaper.
        if !session.state.failed && session.state.texture().is_some()
            && let Some((_, old)) = self.transition.take()
        {
            old.destroy(gl);
            changed = true;
        }
        if self.direct_failures!=0 && !session.state.failed && session.native.ready(){
            let now=Instant::now();
            let since=*self.stable_since.get_or_insert(now);
            if now.saturating_duration_since(since)>=Duration::from_secs(30){
                self.direct_failures=0;
                self.stable_since=None;
            }
        }
        if !session.state.failed {
            let active = session.native.interactive()
                && session.native.ready()
                && session.state.generation != 0
                && !session.state.hidden
                && !self.background
                && session
                    .observer
                    .as_ref()
                    .is_some_and(|p| p.visible.load(Ordering::Acquire))
                && self.output.is_some();
            session.sync_pointer_presence(active);
        }
        // Unbind without a replacement is a stop, not a valid animated frame.
        if session.state.generation == 0
            && let Some(texture) = session.state.retained.take()
        {
            texture.destroy(gl);
            changed = true;
        }
        let draining = session.state.generation != 0
            && self
                .hidden_drain_until
                .is_some_and(|until| until > Instant::now());
        self.visibility_check_at = (self.output.is_some()
            && (self.visible || session.wants_writable() || draining || session.native.watchdog_deadline().is_some()))
            .then(|| {
                let check = Instant::now() + Duration::from_millis(if draining { 25 } else { 250 });
                Some(check).into_iter()
                    .chain(session.state.active.as_ref().map(|f| f.expires_at))
                    .chain(session.native.watchdog_deadline())
                    .chain((!session.native.ready()).then_some(session.deadline))
                    .min().unwrap_or(check)
            });
        if session.state.failed {
            let fast_fallback = !self.web_cpu_fallback && session.native.web_accelerated()
                && self.selection.as_ref().is_some_and(|b|b.selection.with_web_cpu_fallback().is_some());
            if fast_fallback {
                self.web_cpu_fallback=true;
                eprintln!("wallpaper Web acceleration failed: retrying this selection with CPU paint");
            }
            let had_texture = session.state.texture().is_some();
            self.destroy_session(egl, display, gl);
            self.schedule_failure(fast_fallback);
            return changed || had_texture || source_changed;
        }
        changed || source_changed
    }

    /// Called on the existing render owner, without activating EGL or sampling a frame.
    pub(super) fn service_pointer(
        &mut self,
        output: u64,
        sample: PointerSample,
        dispatch: PointerDispatch,
    ) {
        if self.output != Some(output) {
            return;
        }
        let Some(session) = self.session.as_mut() else {
            return;
        };
        if !session.pointer_presence.0 || session.state.failed {
            return;
        }
        let Some(publication) = session.observer.as_ref() else {
            return;
        };
        if !dispatch.matches(publication) {
            return;
        }
        if !publication.visible.load(Ordering::Acquire) {
            session.sync_pointer_presence(false);
            return;
        }
        if let Err(error) = session.forward_pointer(sample, true) {
            session.fail_pointer(error);
        }
    }

    pub(super) fn commit_presented(&self){
        if self.session.as_ref().is_some_and(|s| s.output == self.output
            && s.state.texture().is_some() && !s.state.failed)
            && let Some(b)=&self.selection && b.phase()==managed::Phase::FrameReady{
            b.set_phase(managed::Phase::Running);
        }
    }
    pub(super) fn visibility_deadline(&self) -> Option<Instant> {
        self.visibility_check_at
    }

    /// The last visible draw arms a one-shot owner-thread maintenance check.
    /// If direct scanout bypasses composition, this still informs the daemon
    /// of fullscreen coverage. While already hidden no periodic work remains,
    /// except to retry a pending outbound message. Ordinary scene work resumes it.
    pub(super) fn maintain_visibility(
        &mut self,
        egl: &EglInstance,
        display: egl::Display,
        gl: &glow::Context,
        now: Instant,
    ) -> bool {
        if self
            .visibility_check_at
            .is_none_or(|deadline| deadline > now)
        {
            return false;
        }
        let Some(output) = self.output else {
            self.visibility_check_at = None;
            return false;
        };
        let Some(session) = self.session.as_ref() else {
            self.visibility_check_at = None;
            return false;
        };
        let visible = published_visibility(output).unwrap_or(self.visible);
        if visible && !self.visible {
            let size = session.metrics;
            self.visible = true;
            return self.pump(egl, display, gl, size);
        }
        if visible {
            if (!session.native.ready()&&session.deadline<=now)
                || session.native.watchdog_deadline().is_some_and(|d| d <= now)
                || session.state.active.as_ref().is_some_and(|f| f.expires_at <= now)
            {
                // An idle producer may be waiting for the last slot to drain.
                // Service that lease even when no socket event triggers a draw.
                let size = session.metrics;
                return self.pump(egl, display, gl, size);
            }
            let check = now + Duration::from_millis(250);
            self.visibility_check_at = Some(check).into_iter()
                .chain(session.state.active.as_ref().map(|f| f.expires_at))
                .chain(session.native.watchdog_deadline())
                .chain((!session.native.ready()).then_some(session.deadline))
                .min();
            return false;
        }
        let size = session.metrics;
        self.visible = false;
        self.pump(egl, display, gl, size)
    }

    #[cfg(test)]
    pub(super) fn enable_for_test(&mut self) {
        self.enabled = true;
    }

    pub(super) fn texture(&self) -> Option<glow::Texture> {
        self.session.as_ref().filter(|s| s.output == self.output).and_then(|s| s.state.texture())
            .or_else(|| self.transition.as_ref().filter(|(output, _)| self.output == Some(*output)).map(|(_, texture)| texture.texture))
    }

    pub(super) fn lock_texture(&self) -> Option<glow::Texture> {
        self.selection
            .as_ref()
            .filter(|binding| !binding.off() && !binding.legacy())?;
        let session = self.session.as_ref().filter(|session| {
            session.output == self.output && !session.state.failed && !session.state.hidden
        })?;
        session.state.texture()
    }

    fn clear_transition(&mut self, gl: &glow::Context) {
        if let Some((_, texture)) = self.transition.take() {
            texture.destroy(gl);
        }
    }

    fn freeze_transition(&mut self, egl: &EglInstance, display: egl::Display, gl: &glow::Context, output: u64) {
        if self.transition.as_ref().is_some_and(|(old, _)| *old != output) {
            self.clear_transition(gl);
        }
        let Some(session) = self.session.as_mut().filter(|s| s.output == Some(output) && !s.state.failed) else {
            return;
        };
        let scope = DispatchScope { egl, display, gl, fence: session.fence };
        if let Err(error) = session.native.retire_active(&mut session.state, &scope, true) {
            eprintln!("wallpaper transition copy: {error}");
            return;
        }
        if let Some(texture) = session.state.retained.take() {
            if let Some((_, old)) = self.transition.replace((output, texture)) {
                old.destroy(gl);
            }
        }
    }

    fn destroy_session(&mut self, egl: &EglInstance, display: egl::Display, gl: &glow::Context) {
        self.visibility_check_at = None;
        self.hidden_drain_until = None;
        if let Some(session) = self.session.take() {
            session.destroy(egl, display, gl);
        }
    }

    pub(super) fn destroy(&mut self, egl: &EglInstance, display: egl::Display, gl: &glow::Context) {
        self.destroy_session(egl, display, gl);
        self.clear_transition(gl);
        self.last_metrics = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::os::unix::net::UnixStream;

    #[test]
    fn transition_texture_is_owned_and_output_scoped() {
        let harness = super::super::tests::GlesEffectTestHarness::new(4, 4);
        let gl = &harness.gl;
        let source = unsafe { gl.create_texture().unwrap() };
        let pixels = [41u8, 92, 143, 255].repeat(4);
        unsafe {
            gl.bind_texture(glow::TEXTURE_2D, Some(source));
            gl.tex_image_2d(glow::TEXTURE_2D, 0, glow::RGBA8 as i32, 2, 2, 0,
                glow::RGBA, glow::UNSIGNED_BYTE, glow::PixelUnpackData::Slice(Some(&pixels)));
            gl.bind_texture(glow::TEXTURE_2D, None);
        }
        let frozen = RetainedTexture::new(gl, (2, 2)).unwrap();
        frozen.copy(gl, source).unwrap();
        unsafe { gl.delete_texture(source); }
        let mut wallpaper = NativeWallpaper::new();
        wallpaper.set_output(1, true, 60_000);
        let expected = frozen.texture;
        wallpaper.transition = Some((1, frozen));
        assert_eq!(wallpaper.texture(), Some(expected));
        // Repeated requests on the same output preserve the independent copy.
        wallpaper.freeze_transition(&harness.egl, harness.display, gl, 1);
        assert_eq!(wallpaper.texture(), Some(expected));
        let previous = unsafe { gl.get_parameter_framebuffer(glow::READ_FRAMEBUFFER_BINDING) };
        let mut actual = [0u8;16];
        unsafe {
            gl.bind_framebuffer(glow::READ_FRAMEBUFFER, Some(wallpaper.transition.as_ref().unwrap().1.draw));
            gl.read_pixels(0, 0, 2, 2, glow::RGBA, glow::UNSIGNED_BYTE,
                glow::PixelPackData::Slice(Some(&mut actual)));
            gl.bind_framebuffer(glow::READ_FRAMEBUFFER, previous);
        }
        assert_eq!(&actual[..], &pixels[..]);
        // An output change must not expose another monitor's frozen pixels.
        wallpaper.set_output(2, true, 60_000);
        assert_eq!(wallpaper.texture(), None);
        wallpaper.freeze_transition(&harness.egl, harness.display, gl, 2);
        assert!(wallpaper.transition.is_none());
        wallpaper.destroy(&harness.egl, harness.display, gl);
    }

    #[test]
    fn writable_only_socket_is_control_work_not_a_frame() {
        let (socket, _peer) = UnixStream::pair().unwrap();
        let publication = SocketPublication::new(socket.into());
        publication.pointer.store(0, Ordering::Release);
        publication.publish(true, None);
        assert!(publication.observation().frame_ready(false));
        assert!(!publication.observation().frame_ready(true));
        assert!(publication.pointer_pending(PointerSample::default));
    }

    #[test]
    fn inactive_pointer_never_samples_and_dispatch_has_one_permit() {
        let (socket, _peer) = UnixStream::pair().unwrap();
        let publication = std::sync::Arc::new(SocketPublication::new(socket.into()));
        assert!(!publication.pointer_pending(|| panic!("inactive sampled")));
        assert!(publication.begin_pointer_dispatch().is_none());
        publication.pointer.store(POINTER_UNSENT, Ordering::Release);
        let dispatch = publication.begin_pointer_dispatch().unwrap();
        assert!(publication.begin_pointer_dispatch().is_none());
        assert!(dispatch.matches(&publication));
        publication.visibility_epoch.fetch_add(1, Ordering::Release);
        assert!(!dispatch.matches(&publication));
        drop(dispatch);
        assert!(publication.begin_pointer_dispatch().is_some());
        publication.visible.store(false, Ordering::Release);
        assert!(publication.begin_pointer_dispatch().is_none());
    }

    #[test]
    fn desktop_pointer_event_queue_is_bounded_and_generation_scoped() {
        let (socket, _peer) = UnixStream::pair().unwrap();
        let publication = SocketPublication::new(socket.into());
        let event = PointerEvent {
            sample: PointerSample::from_logical((10.0, 20.0), (0, 0, 100, 100), 0).with_focus(true),
            kind: PointerEventKind::Button {
                button: 0x110,
                pressed: true,
            },
        };
        publication.enqueue_event(event);
        assert!(!publication.pointer_pending(|| event.sample));
        publication.pointer_generation.store(7, Ordering::Release);
        publication.pointer.store(event.sample.0, Ordering::Release);
        publication.enqueue_event(event);
        assert!(publication.pointer_pending(|| event.sample));
        let queued = publication.take_events().unwrap();
        assert_eq!(queued.generation, 7);
        assert_eq!(queued.events.len(), 1);
        assert!(!queued.events.spilled());
        assert!(!queued.overflow);
        assert!(!publication.pointer_pending(|| event.sample));
        for _ in 0..40 {
            publication.enqueue_event(event);
        }
        let queued = publication.take_events().unwrap();
        assert!(queued.overflow);
        assert!(queued.events.is_empty());
        publication.enqueue_event(event);
        publication.pointer_generation.store(8, Ordering::Release);
        publication.enqueue_event(event);
        let queued = publication.take_events().unwrap();
        assert_eq!(queued.generation, 8);
        assert_eq!(queued.events.len(), 1);
    }

    #[test]
    fn pointer_sample_maps_fractional_output_and_leave() {
        let rect = (-1920, 120, 1280, 720);
        let sample = PointerSample::from_logical((-1280.0, 480.0), rect, 5);
        assert_eq!(sample.pixels((1920, 1080)), (960.0, 540.0, 5));
        assert_eq!(
            PointerSample::from_logical((-1920.0, 120.0), rect, 0).pixels((1920, 1080)),
            (0.0, 0.0, 0)
        );
        for pos in [
            (-1920.1, 120.0),
            (-640.0, 120.0),
            (-1920.0, 840.0),
            (f64::NAN, 120.0),
        ] {
            assert_eq!(
                PointerSample::from_logical(pos, rect, 15).pixels((1920, 1080)),
                (-1.0, -1.0, 0)
            );
        }
    }

    #[test]
    fn wallpaper_policy_dormant_without_provider_and_explicit_override() {
        assert!(!runtime_policy(None, || false));
        assert!(runtime_policy(None, || true));
        assert!(!runtime_policy(Some("0"), || panic!(
            "disabled must not probe"
        )));
        assert!(runtime_policy(Some("1"), || panic!(
            "explicit opt-in must not probe"
        )));
    }

    #[test]
    fn wallpaper_revision_tracks_exact_presented_transition() {
        let mut revision = WallpaperRevision::default();
        assert!(!revision.needs_damage());
        revision.changed();
        let older = revision.current();
        revision.changed();
        let newer = revision.current();
        assert!(revision.needs_damage());
        assert!(revision.commit_presented(older));
        assert!(revision.needs_damage()); // a later rendered frame is not yet presented
        assert!(revision.commit_presented(newer));
        assert!(!revision.needs_damage());
        assert!(!revision.commit_presented(newer)); // unrelated repaint
        revision.changed(); // discarded candidate never acknowledges its revision
        assert!(revision.needs_damage());
    }

    #[test]
    fn wallpaper_source_change_debt_survives_older_presentations() {
        let mut revision = WallpaperRevision::default();
        revision.changed();
        let before = revision.current();
        revision.source_changed();
        let changed_source = revision.current();
        revision.changed();
        let current = revision.current();
        assert!(revision.needs_full_damage());
        revision.commit_presented(before);
        assert!(revision.needs_full_damage());
        revision.commit_presented(changed_source);
        assert!(revision.needs_full_damage());
        revision.commit_presented(current);
        assert!(!revision.needs_full_damage());
        revision.changed();
        assert!(!revision.needs_full_damage());
    }

    #[test]
    fn wallpaper_frame_gate_caps_sampling_even_for_unrelated_draws() {
        let start = Instant::now();
        let interval = Duration::from_nanos(33_333_334);
        let mut gate = FrameGate::default();
        assert!(gate.allows(start));
        gate.sampled(start, interval);
        assert!(!gate.allows(start + Duration::from_millis(6)));
        assert!(!gate.allows(start + interval - Duration::from_nanos(1)));
        assert!(gate.allows(start + interval));
        gate.sampled(start + interval, interval);
        assert!(!gate.allows(start + interval + Duration::from_millis(6)));
    }

    #[test]
    fn wallpaper_socket_publication_keeps_interest_coherent() {
        let (reader, _writer) = UnixStream::pair().unwrap();
        let shared = SocketPublication::new(OwnedFd::from(reader));
        let before = shared.observation();
        assert!(!before.writable);
        assert!(before.sample_not_before.is_none());
        let deadline = shared.epoch + Duration::from_millis(33);
        shared.publish(true, Some(deadline));
        let next = shared.observation();
        assert!(std::sync::Arc::ptr_eq(&before.fd, &next.fd));
        assert!(next.writable);
        assert_eq!(next.sample_not_before, Some(deadline));
        shared.publish(false, None);
        assert!(shared.observation().sample_not_before.is_none());
        assert!(!shared.observation().writable);
    }

    #[test]
    fn wallpaper_socket_observation_reports_data_and_hup_but_not_idle() {
        let (reader, mut writer) = UnixStream::pair().unwrap();
        let fd = std::sync::Arc::new(OwnedFd::from(reader));
        let mut watch = SocketObservation {
            fd: fd.clone(),
            writable: false,
            sample_not_before: None,
        };
        assert!(!watch.frame_ready(false));
        watch.writable = true;
        assert!(watch.frame_ready(false));
        watch.writable = false;
        writer.write_all(b"x").unwrap();
        assert!(watch.frame_ready(false));
        let mut reader = UnixStream::from(fd.try_clone().unwrap());
        let mut byte = [0];
        reader.read_exact(&mut byte).unwrap();
        assert!(!watch.frame_ready(false));
        drop(writer);
        assert!(watch.frame_ready(false));
    }
}
