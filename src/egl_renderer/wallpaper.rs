//! Optional external wallpaper provider consumer on the owning EGL render thread.
//! One GPU blit into compositor-owned storage decouples producer buffer lifetime
//! from retained scene/effect replay. No CPU pixel transfer and no global daemon
//! state changes. The external compositor scheduler still owns render cadence.
use super::{
    EglInstance,
    native_fence::{NativeFenceFunctions, NativeRenderFence},
};
mod native;
mod protocol;
mod wire;

use ::waywallen_display as ww;
use glow::HasContext;
use khronos_egl as egl;
use std::{
    ffi::{CString, c_void},
    io,
    num::NonZeroU32,
    os::{
        fd::{AsRawFd, FromRawFd, IntoRawFd, OwnedFd},
        unix::{
            ffi::OsStrExt,
            fs::{FileTypeExt, MetadataExt},
        },
    },
    path::PathBuf,
    ptr,
    sync::atomic::{AtomicU64, Ordering},
    time::{Duration, Instant},
};

static NEXT_DISPLAY: AtomicU64 = AtomicU64::new(1);

pub(crate) fn runtime_enabled() -> bool {
    static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ENABLED.get_or_init(|| std::env::var_os("TYPHON_WALLPAPER_RUNTIME").is_none_or(|v| v != "0"))
}

// The reactor owns visibility, while the EGL render worker owns the display
// handle. The map is touched only with the opt-in backend active. Never move
// the Waywallen handle or EGL context across threads.
fn visibility_map() -> &'static std::sync::Mutex<std::collections::HashMap<u64, bool>> {
    static MAP: std::sync::OnceLock<std::sync::Mutex<std::collections::HashMap<u64, bool>>> =
        std::sync::OnceLock::new();
    MAP.get_or_init(Default::default)
}

pub(crate) fn publish_visibility(output: u64, visible: bool) {
    visibility_map()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .insert(output, visible);
}

fn published_visibility(output: u64) -> Option<bool> {
    visibility_map()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .get(&output)
        .copied()
}

/// The reactor observes readiness only. The display handle, callbacks and
/// all EGL operations remain exclusively owned by the render thread.
#[derive(Clone)]
pub(crate) struct SocketObservation {
    pub(crate) fd: std::sync::Arc<OwnedFd>,
    pub(crate) writable: bool,
    pub(crate) sample_not_before: Option<Instant>,
}

impl SocketObservation {
    pub(crate) fn ready(&self) -> bool {
        let mut p = libc::pollfd {
            fd: self.fd.as_raw_fd(),
            events: libc::POLLIN | if self.writable { libc::POLLOUT } else { 0 },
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

fn socket_map() -> &'static std::sync::Mutex<std::collections::HashMap<u64, SocketObservation>> {
    static MAP: std::sync::OnceLock<
        std::sync::Mutex<std::collections::HashMap<u64, SocketObservation>>,
    > = std::sync::OnceLock::new();
    MAP.get_or_init(Default::default)
}

pub(crate) fn socket_observation(output: u64) -> Option<SocketObservation> {
    socket_map()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .get(&output)
        .cloned()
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

pub(crate) fn daemon_socket_available() -> bool {
    socket_path().is_ok()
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
}
impl WallpaperRevision {
    pub(super) fn changed(&mut self) {
        self.current = self.current.wrapping_add(1);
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
struct CallbackState {
    raw: *mut ww::waywallen_display_t,
    generation: u64,
    slots: u32,
    size: (u32, u32),
    seq: u64,
    changed: bool,
    hidden: bool,
    failed: bool,
    pending: Option<PendingFrame>,
    retained: Option<RetainedTexture>,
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

impl PendingFrame {
    // The C callback transfers both descriptor lifetimes to the host.
    unsafe fn from_event(f: &ww::waywallen_frame_t) -> Self {
        Self {
            buffer_index: f.buffer_index,
            generation: f.buffer_generation,
            seq: f.seq,
            acquire: (f.egl_acquire_sync_fd >= 0)
                .then(|| unsafe { OwnedFd::from_raw_fd(f.egl_acquire_sync_fd) }),
            release: (f.release_syncobj_fd >= 0)
                .then(|| unsafe { OwnedFd::from_raw_fd(f.release_syncobj_fd) }),
        }
    }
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

unsafe extern "C" fn binding(user: *mut c_void, value: *const ww::waywallen_binding_t) {
    let state = unsafe { &mut *user.cast::<CallbackState>() };
    discard_pending(state);
    let t = &unsafe { &*value }.textures;
    state.generation = t.buffer_generation;
    state.slots = t.count;
    state.size = (t.tex_width, t.tex_height);
    state.seq = 0;
    if t.backend != ww::WAYWALLEN_BACKEND_EGL {
        state.failed = true;
    }
}

unsafe extern "C" fn releasing(user: *mut c_void, _: *const ww::waywallen_textures_t) {
    let state = unsafe { &mut *user.cast::<CallbackState>() };
    discard_pending(state);
    state.generation = 0;
    state.slots = 0;
}

unsafe extern "C" fn disconnected(user: *mut c_void, code: i32, _: *const libc::c_char) {
    unsafe { &mut *user.cast::<CallbackState>() }.failed = true;
    eprintln!("wallpaper runtime disconnected: {code}");
}

fn release(
    raw: *mut ww::waywallen_display_t,
    mut frame: PendingFrame,
    scope: Option<&DispatchScope<'_>>,
    sampled: bool,
) -> bool {
    drop(frame.acquire.take());
    let Some(fd) = frame.release.take() else {
        return false;
    };
    let ok = if sampled {
        let Some(scope) = scope else {
            return false;
        };
        let fence = NativeRenderFence::create(scope.egl, scope.display, scope.gl, scope.fence)
            .and_then(|mut fence| Ok(fence.take_submission_fd()?));
        // Keep a duplicate for the error path: the C API consumes both
        // descriptors even when attaching the fence fails.
        match (fence, fd.try_clone()) {
            (Ok(fence), Ok(fallback)) => {
                let rc = unsafe {
                    ww::waywallen_display_release_after_sync_file(
                        fd.into_raw_fd(),
                        fence.into_raw_fd(),
                    )
                };
                if rc == ww::WAYWALLEN_OK {
                    true
                } else {
                    unsafe {
                        scope.gl.finish();
                        ww::waywallen_display_signal_release_syncobj(fallback.into_raw_fd())
                            == ww::WAYWALLEN_OK
                    }
                }
            }
            _ => unsafe {
                scope.gl.finish();
                ww::waywallen_display_signal_release_syncobj(fd.into_raw_fd()) == ww::WAYWALLEN_OK
            },
        }
    } else {
        unsafe {
            ww::waywallen_display_signal_release_syncobj(fd.into_raw_fd()) == ww::WAYWALLEN_OK
        }
    };
    ok && unsafe {
        ww::waywallen_display_frame_release_armed(raw, frame.generation, frame.seq)
            == ww::WAYWALLEN_OK
    }
}

fn discard_pending(state: &mut CallbackState) {
    if let Some(frame) = state.pending.take() {
        if !release(state.raw, frame, None, false) {
            state.failed = true;
        }
    }
}

unsafe extern "C" fn frame(user: *mut c_void, value: *const ww::waywallen_frame_t) {
    let state = unsafe { &mut *user.cast::<CallbackState>() };
    let f = unsafe { PendingFrame::from_event(&*value) };
    let valid = !state.failed
        && f.generation == state.generation
        && f.buffer_index < state.slots
        && f.seq > state.seq
        && state.size.0 > 0
        && state.size.1 > 0
        && state.size.0 <= 8192
        && state.size.1 <= 8192
        && f.acquire.is_some()
        && f.release.is_some();
    if !valid || state.hidden {
        if valid {
            state.seq = f.seq;
        }
        if !release(state.raw, f, None, false) || !valid {
            state.failed = true;
        }
        return;
    }
    // Latest wins, with exactly one outstanding unsampled frame.
    discard_pending(state);
    state.seq = f.seq;
    state.pending = Some(f);
}

fn consume_latest(state: &mut CallbackState, scope: &DispatchScope<'_>) {
    let Some(mut f) = state.pending.take() else {
        return;
    };
    if state.failed || state.hidden || f.generation != state.generation {
        if !release(state.raw, f, None, false) {
            state.failed = true;
        }
        return;
    }
    let Some(acquire) = f.acquire.take() else {
        let _ = release(state.raw, f, None, false);
        state.failed = true;
        return;
    };
    if unsafe { ww::waywallen_display_wait_egl_acquire(state.raw, acquire.into_raw_fd()) }
        != ww::WAYWALLEN_OK
    {
        let _ = release(state.raw, f, None, false);
        state.failed = true;
        return;
    }
    let mut sampled = false;
    let mut raw = 0;
    let rc =
        unsafe { ww::waywallen_display_create_gl_texture(state.raw, f.buffer_index, &mut raw) };
    if rc == ww::WAYWALLEN_OK
        && let Some(source) = NonZeroU32::new(raw)
    {
        let result = (|| {
            if state.retained.as_ref().is_none_or(|t| t.size != state.size) {
                let next = RetainedTexture::new(scope.gl, state.size)?;
                if let Some(old) = state.retained.replace(next) {
                    old.destroy(scope.gl);
                }
            }
            sampled = true;
            state
                .retained
                .as_ref()
                .ok_or("missing retained texture")?
                .copy(scope.gl, glow::NativeTexture(source))
        })();
        if result.is_ok() {
            state.changed = true;
        } else {
            state.failed = true;
            eprintln!("wallpaper frame: {result:?}");
        }
    } else {
        state.failed = true;
    }
    if !release(state.raw, f, Some(scope), sampled) {
        state.failed = true;
    }
}

struct Session {
    raw: *mut ww::waywallen_display_t,
    native: Option<native::NativeConsumer>,
    state: Box<CallbackState>,
    connected: bool,
    deadline: Instant,
    metrics: (u32, u32),
    refresh_millihz: u32,
    gate: FrameGate,
    fence: NativeFenceFunctions,
    observer: Option<std::sync::Arc<OwnedFd>>,
    published_interest: Option<(bool, Option<Instant>)>,
    output: Option<u64>,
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

fn metrics(size: (u32, u32), refresh_millihz: u32) -> ww::waywallen_display_metrics_t {
    ww::waywallen_display_metrics_t {
        width: size.0,
        height: size.1,
        refresh_mhz: refresh_millihz.max(1_000),
    }
}

impl Session {
    fn new(
        egl: &EglInstance,
        display: egl::Display,
        size: (u32, u32),
        output: Option<u64>,
        refresh_millihz: u32,
        use_native: bool,
    ) -> Result<Self, String> {
        let path = socket_path().map_err(|e| e.to_string())?;
        let name = match output {
            Some(output) => format!("Typhon-native-{output}"),
            None => format!(
                "Typhon-test-{}-{}",
                std::process::id(),
                NEXT_DISPLAY.fetch_add(1, Ordering::Relaxed)
            ),
        };
        let fence = NativeFenceFunctions::load(egl, display).map_err(|e| e.to_string())?;
        if use_native {
            let native =
                native::NativeConsumer::new(egl, display, &path, name, size, refresh_millihz)?;
            return Ok(Self {
                raw: ptr::null_mut(),
                native: Some(native),
                state: Box::default(),
                connected: false,
                deadline: Instant::now() + Duration::from_secs(5),
                metrics: size,
                refresh_millihz,
                gate: FrameGate::default(),
                fence,
                observer: None,
                published_interest: None,
                output,
            });
        }
        let path = CString::new(path.as_os_str().as_bytes()).map_err(|e| e.to_string())?;
        let name = CString::new(name).map_err(|e| e.to_string())?;
        let mut state = Box::<CallbackState>::default();
        let cb = ww::waywallen_display_callbacks_t {
            on_binding_ready: Some(binding),
            on_textures_releasing: Some(releasing),
            on_composition_config: None,
            on_frame_ready: Some(frame),
            on_presentation_snapshot: None,
            on_presentation_state: None,
            on_disconnected: Some(disconnected),
            user_data: ptr::from_mut(&mut *state).cast(),
        };
        let raw = unsafe { ww::waywallen_display_new(&cb) };
        if raw.is_null() {
            return Err("display allocation failed".into());
        }
        state.raw = raw;
        let ctx = ww::waywallen_egl_ctx_t {
            egl_display: display.as_ptr(),
            get_proc_address: None,
        };
        let rc = unsafe { ww::waywallen_display_bind_egl(raw, &ctx) };
        let rc = if rc == ww::WAYWALLEN_OK {
            unsafe { ww::waywallen_display_set_deferred_egl_acquire(raw, true) }
        } else {
            rc
        };
        let rc = if rc == ww::WAYWALLEN_OK {
            unsafe {
                ww::waywallen_display_begin_connect(
                    raw,
                    path.as_ptr(),
                    name.as_ptr(),
                    ptr::null(),
                    &metrics(size, refresh_millihz),
                )
            }
        } else {
            rc
        };
        if rc != ww::WAYWALLEN_OK {
            unsafe {
                ww::waywallen_display_shutdown(raw);
            }
            return Err(format!("wallpaper connect: {rc}"));
        }
        Ok(Self {
            raw,
            native: None,
            state,
            connected: false,
            deadline: Instant::now() + Duration::from_secs(5),
            metrics: size,
            refresh_millihz,
            gate: FrameGate::default(),
            fence,
            observer: None,
            published_interest: None,
            output,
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
        // The borrowed scope only exists during synchronous callbacks. No
        // callback or Waywallen handle crosses to another thread.
        let scope = DispatchScope {
            egl,
            display,
            gl,
            fence: self.fence,
        };
        if let Some(native) = self.native.as_mut() {
            let result = (|| {
                if !native.ready() && Instant::now() >= self.deadline {
                    return Err("native wallpaper handshake timeout".into());
                }
                if size != self.metrics || refresh_millihz != self.refresh_millihz {
                    native
                        .metrics(size, refresh_millihz)
                        .map_err(|e| e.to_string())?;
                    self.metrics = size;
                    self.refresh_millihz = refresh_millihz;
                }
                if !self.state.failed {
                    native.pump(&mut self.state, &scope, &mut self.gate)?;
                }
                Ok::<(), String>(())
            })();
            if let Err(e) = result {
                self.state.failed = true;
                eprintln!("wallpaper runtime (Rust): {e}");
            }
            self.connected = native.ready();
            if self.connected && !self.state.failed {
                self.publish_socket();
            }
            return self.state.changed;
        }
        if !self.connected {
            if Instant::now() >= self.deadline {
                self.state.failed = true;
            } else {
                for _ in 0..8 {
                    let step = unsafe { ww::waywallen_display_advance_handshake(self.raw) };
                    if step == ww::WAYWALLEN_HS_DONE {
                        self.connected = true;
                        eprintln!("wallpaper runtime: connected display_id={}", unsafe {
                            ww::waywallen_display_get_display_id(self.raw)
                        });
                        break;
                    }
                    if step < 0 {
                        self.state.failed = true;
                        break;
                    }
                    if step != ww::WAYWALLEN_HS_PROGRESS {
                        break;
                    }
                }
            }
        }
        if self.connected && !self.state.failed {
            if size != self.metrics || refresh_millihz != self.refresh_millihz {
                self.state.failed = unsafe {
                    ww::waywallen_display_set_metrics(self.raw, &metrics(size, refresh_millihz))
                } != ww::WAYWALLEN_OK;
                self.metrics = size;
                self.refresh_millihz = refresh_millihz;
            }
            // One protocol message per dispatch. Bound the burst and
            // sample only the latest frame after dispatch.
            let started = Instant::now();
            // Other clients can request a draw at the monitor refresh rate.
            // Enforce the wallpaper cap on the actual sampling path, not
            // merely on the reactor timer. Hidden frames still get released.
            let budget = if self.state.hidden || self.gate.allows(started) {
                16
            } else {
                0
            };
            for _ in 0..budget {
                let mut poll = libc::pollfd {
                    fd: unsafe { ww::waywallen_display_get_fd(self.raw) },
                    events: libc::POLLIN,
                    revents: 0,
                };
                let count = unsafe { libc::poll(&mut poll, 1, 0) };
                if count < 0 && io::Error::last_os_error().kind() != io::ErrorKind::Interrupted {
                    self.state.failed = true;
                }
                if poll.revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL) != 0 {
                    self.state.failed = true;
                }
                if self.state.failed || poll.revents & libc::POLLIN == 0 {
                    break;
                }
                let rc = unsafe { ww::waywallen_display_dispatch(self.raw) };
                self.state.failed |= rc < 0;
                if self.state.failed || started.elapsed() >= Duration::from_millis(2) {
                    break;
                }
            }
            consume_latest(&mut self.state, &scope);
            if self.state.changed {
                self.gate
                    .sampled(Instant::now(), Duration::from_nanos(frame_interval_ns()));
            }
            if !self.state.failed && unsafe { ww::waywallen_display_wants_writable(self.raw) } {
                let rc = unsafe { ww::waywallen_display_handle_writable(self.raw) };
                self.state.failed |= rc < 0;
            }
            let rc = unsafe { ww::waywallen_display_drain(self.raw) };
            self.state.failed |= rc < 0;
        }
        if self.connected && !self.state.failed {
            self.publish_socket();
        }
        self.state.changed
    }

    fn fd(&self) -> i32 {
        if let Some(native) = self.native.as_ref() {
            native.fd()
        } else {
            unsafe { ww::waywallen_display_get_fd(self.raw) }
        }
    }
    fn wants_writable(&self) -> bool {
        if let Some(native) = self.native.as_ref() {
            native.wants_write()
        } else {
            unsafe { ww::waywallen_display_wants_writable(self.raw) }
        }
    }
    fn set_hidden(&mut self, hidden: bool) {
        self.state.hidden = hidden;
        if let Some(native) = self.native.as_mut() {
            self.state.failed |= native.window_state(hidden).is_err();
        } else {
            let flags = if hidden {
                ww::WAYWALLEN_WIN_HAS_FULLSCREEN
            } else {
                0
            };
            self.state.failed |= unsafe { ww::waywallen_display_set_window_state(self.raw, flags) }
                != ww::WAYWALLEN_OK;
        }
    }

    fn publish_socket(&mut self) {
        let Some(output) = self.output else {
            return;
        };
        if !event_driven_enabled() {
            return;
        }
        if self.observer.is_none() {
            let fd = self.fd();
            if fd < 0 {
                return;
            }
            let dup = unsafe { libc::fcntl(fd, libc::F_DUPFD_CLOEXEC, 0) };
            if dup < 0 {
                return;
            }
            self.observer = Some(std::sync::Arc::new(unsafe { OwnedFd::from_raw_fd(dup) }));
        }
        if let Some(fd) = self.observer.as_ref() {
            let writable = self.wants_writable();
            let interest = (writable, self.gate.next);
            if self.published_interest == Some(interest) {
                return;
            }
            self.published_interest = Some(interest);
            socket_map()
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .insert(
                    output,
                    SocketObservation {
                        fd: fd.clone(),
                        writable,
                        sample_not_before: self.gate.next,
                    },
                );
        }
    }

    fn destroy(mut self, egl: &EglInstance, display: egl::Display, gl: &glow::Context) {
        if let Some(native) = self.native.take() {
            native.destroy(
                &mut self.state,
                &DispatchScope {
                    egl,
                    display,
                    gl,
                    fence: self.fence,
                },
            );
        } else {
            discard_pending(&mut self.state);
        }
        if let Some(fd) = self.observer.take() {
            // A reactor duplicate must not extend a disconnected session.
            unsafe {
                libc::shutdown(fd.as_raw_fd(), libc::SHUT_RDWR);
            }
            if let Some(output) = self.output {
                let mut map = socket_map()
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if map
                    .get(&output)
                    .is_some_and(|watch| std::sync::Arc::ptr_eq(&watch.fd, &fd))
                {
                    map.remove(&output);
                }
            }
        }
        if !self.raw.is_null() {
            unsafe {
                ww::waywallen_display_shutdown(self.raw);
            }
        }
        if let Some(texture) = self.state.retained.take() {
            texture.destroy(gl);
        }
    }
}

pub(super) struct NativeWallpaper {
    enabled: bool,
    session: Option<Session>,
    retry_at: Option<Instant>,
    output: Option<u64>,
    visible: bool,
    refresh_millihz: u32,
    visibility_check_at: Option<Instant>,
    native_requested: bool,
    native_failed: bool,
}
impl NativeWallpaper {
    pub(super) fn new() -> Self {
        Self {
            enabled: runtime_enabled(),
            session: None,
            retry_at: None,
            output: None,
            visible: true,
            refresh_millihz: 60_000,
            visibility_check_at: None,
            native_requested: std::env::var_os("TYPHON_WALLPAPER_NATIVE_CLIENT")
                .is_some_and(|v| v == "1"),
            native_failed: false,
        }
    }

    pub(super) fn set_output(&mut self, output: u64, visible: bool, refresh_millihz: u32) {
        self.output = Some(output);
        self.visible = visible;
        self.refresh_millihz = refresh_millihz;
    }

    pub(super) fn pump(
        &mut self,
        egl: &EglInstance,
        display: egl::Display,
        gl: &glow::Context,
        size: (u32, u32),
    ) -> bool {
        if !self.enabled {
            return false;
        }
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
                return false;
            }
            if !self.visible {
                return false;
            }
            // Normal installations have no wallpaper provider at all. Avoid
            // loading EGL extensions or logging failed connections on static
            // desktops. The reactor polls for discovery at a bounded cadence.
            if !daemon_socket_available() {
                self.retry_at = Some(Instant::now() + PROVIDER_DISCOVERY_INTERVAL);
                publish_retry(self.output, self.retry_at);
                return false;
            }
            let use_native = self.native_requested && !self.native_failed;
            let mut session = Session::new(
                egl,
                display,
                size,
                self.output,
                self.refresh_millihz,
                use_native,
            );
            if use_native && session.is_err() {
                eprintln!(
                    "wallpaper runtime: native setup failed, reverting to pinned consumer: {}",
                    session.as_ref().err().unwrap()
                );
                self.native_failed = true;
                session =
                    Session::new(egl, display, size, self.output, self.refresh_millihz, false);
            }
            match session {
                Ok(session) => {
                    self.retry_at = None;
                    publish_retry(self.output, None);
                    self.session = Some(session);
                }
                Err(error) => {
                    eprintln!("wallpaper runtime: {error}");
                    self.retry_at = Some(Instant::now() + Duration::from_secs(5));
                    publish_retry(self.output, self.retry_at);
                    return false;
                }
            }
        }
        let Some(session) = self.session.as_mut() else {
            return false;
        };
        if session.state.hidden == self.visible {
            session.set_hidden(!self.visible);
        }
        let mut changed = session.pump(egl, display, gl, size, self.refresh_millihz);
        // Unbind without a replacement is a stop, not a valid animated frame.
        if session.state.generation == 0
            && let Some(texture) = session.state.retained.take()
        {
            texture.destroy(gl);
            changed = true;
        }
        self.visibility_check_at = (self.output.is_some()
            && (self.visible || session.wants_writable()))
        .then(|| Instant::now() + Duration::from_millis(250));
        if session.state.failed {
            if session.native.is_some() {
                self.native_failed = true;
                eprintln!("wallpaper runtime: native stream failed, reverting to pinned consumer");
            }
            let had_texture = session.state.retained.is_some();
            self.destroy(egl, display, gl);
            self.retry_at = Some(Instant::now() + Duration::from_secs(5));
            publish_retry(self.output, self.retry_at);
            return changed || had_texture;
        }
        changed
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
        if published_visibility(output).unwrap_or(self.visible) {
            self.visibility_check_at = Some(now + Duration::from_millis(250));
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
        self.session
            .as_ref()?
            .state
            .retained
            .as_ref()
            .map(|t| t.texture)
    }

    pub(super) fn destroy(&mut self, egl: &EglInstance, display: egl::Display, gl: &glow::Context) {
        self.visibility_check_at = None;
        if let Some(session) = self.session.take() {
            session.destroy(egl, display, gl);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::os::unix::net::UnixStream;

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
    fn wallpaper_socket_observation_reports_data_and_hup_but_not_idle() {
        let (reader, mut writer) = UnixStream::pair().unwrap();
        let fd = std::sync::Arc::new(OwnedFd::from(reader));
        let mut watch = SocketObservation {
            fd: fd.clone(),
            writable: false,
            sample_not_before: None,
        };
        assert!(!watch.ready());
        watch.writable = true;
        assert!(watch.ready());
        watch.writable = false;
        writer.write_all(b"x").unwrap();
        assert!(watch.ready());
        let mut reader = UnixStream::from(fd.try_clone().unwrap());
        let mut byte = [0];
        reader.read_exact(&mut byte).unwrap();
        assert!(!watch.ready());
        drop(writer);
        assert!(watch.ready());
    }
}
