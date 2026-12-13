//! Native Wallframe consumer. The producer owns its pool; the compositor
//! retains imported GPU views and a leased slot, or an independent fallback texture.
use super::{
    ActiveFrame, DispatchScope, FrameGate, PendingFrame, RetainedTexture, StreamState,
    direct::Transport,
    protocol::{DisplayMetrics, Event, Pool, Registration},
};
use crate::egl_renderer::{
    EglInstance,
    dmabuf::{query_egl_main_device, query_wallpaper_formats},
    native_fence::{NativeRenderFence, wait_native_acquire},
    resources::WallpaperImportedImage,
};
use glow::HasContext;
use khronos_egl as egl;
use oblivion_one::{
    render_backend::buffer::{
        BufferSize, DmabufBufferHandle, DmabufPlane, DmabufPlaneDescriptor, DrmFormat, DrmModifier,
    },
    syncobj::release_binary_syncobj,
};
use std::{
    fs::{File, OpenOptions},
    io,
    os::fd::AsFd,
    os::unix::fs::MetadataExt,
    path::Path,
    time::{Duration, Instant},
};

pub(super) struct NativeConsumer {
    client: Transport,
    drm: File,
    formats: Vec<(u32, u64)>,
    pool: Vec<WallpaperImportedImage>,
    deferred_pool: Option<Pool>,
    last_generation: u64,
    last_composition: u64,
    failed_generation: Option<u64>,
    zero_copy: bool,
    #[cfg(test)]
    release_counts: [u64; 3], // attached, finish fallback, unsampled
}

fn metrics(size: (u32, u32), refresh: u32) -> DisplayMetrics {
    DisplayMetrics {
        width: size.0,
        height: size.1,
        refresh_millihz: refresh.max(1000),
    }
}
fn invalid(s: &str) -> String {
    format!("Wallframe: {s}")
}

impl NativeConsumer {
    pub(super) fn new(
        egl: &EglInstance,
        display: egl::Display,
        path: &Path,
        name: String,
        size: (u32, u32),
        refresh: u32,
        selected: Option<std::sync::Arc<super::direct::selection::Selection>>,
    ) -> Result<Self, String> {
        let formats = query_wallpaper_formats(egl, display);
        if formats.is_empty() {
            return Err(invalid("no negotiated EGL RGBA DMA-BUF formats"));
        }
        let (node, identity) = query_egl_main_device(egl, display)
            .ok_or_else(|| invalid("EGL DRM device unavailable"))?;
        let drm = OpenOptions::new()
            .read(true)
            .write(true)
            .open(&node)
            .map_err(|e| e.to_string())?;
        if drm.metadata().map_err(|e| e.to_string())?.rdev() != identity {
            return Err(invalid("DRM device identity changed"));
        }
        let cap = |c: u32| {
            drm_ffi::get_capability(drm.as_fd(), u64::from(c))
                .map(|c| c.value != 0)
                .unwrap_or(false)
        };
        if !cap(drm_sys::DRM_CAP_SYNCOBJ) {
            return Err(invalid("DRM binary syncobj unavailable"));
        }
        let sync_caps = 2 | if cap(drm_sys::DRM_CAP_SYNCOBJ_TIMELINE) {
            4
        } else {
            0
        };
        let registration = Registration {
            name,
            metrics: metrics(size, refresh),
            formats: formats.clone(),
            drm_node: (libc::major(identity), libc::minor(identity)),
            sync_caps,
            window_flags: 0,
        };
        let client = Transport::new_selected(path, registration, node.into(), selected)
            .map_err(|e| e.to_string())?;
        Ok(Self {
            client,
            drm,
            formats,
            pool: Vec::new(),
            deferred_pool: None,
            last_generation: 0,
            last_composition: 0,
            failed_generation: None,
            zero_copy: std::env::var_os("TYPHON_WALLPAPER_ZERO_COPY").is_none_or(|v| v != "0"),
            #[cfg(test)]
            release_counts: [0; 3],
        })
    }
    pub(super) fn web_accelerated(&self) -> bool {
        self.client.web_accelerated()
    }
    pub(super) fn audio_control(&self) -> Option<std::sync::Arc<super::direct::playback::AudioControl>> {
        self.client.audio_control()
    }
    pub(super) fn termination(&self) -> Option<std::sync::Arc<std::sync::atomic::AtomicU8>> {
        self.client.termination()
    }
    pub(super) fn apply_selection_patch(&mut self, old: &super::direct::selection::Selection, next: &super::direct::selection::Selection) -> io::Result<bool> {
        self.client.apply_selection_patch(old, next)
    }
    pub(super) fn ready(&self) -> bool {
        self.client.ready()
    }
    pub(super) fn interactive(&self) -> bool {
        self.client.interactive()
    }
    pub(super) fn watchdog_deadline(&self) -> Option<Instant> {
        self.client.watchdog_deadline()
    }
    pub(super) fn fd(&self) -> i32 {
        self.client.fd()
    }
    pub(super) fn wants_write(&self) -> bool {
        self.client.wants_write()
    }
    pub(super) fn window_state(&mut self, hidden: bool) -> io::Result<()> {
        self.client.window_state(if hidden { 8 } else { 0 })
    }
    pub(super) fn pointer_motion(
        &mut self,
        x: f32,
        y: f32,
        timestamp_us: u64,
        modifiers: u32,
    ) -> io::Result<()> {
        self.client.pointer_motion(x, y, timestamp_us, modifiers)
    }
    pub(super) fn pointer_event(
        &mut self,
        event: super::PointerEvent,
        size: (u32, u32),
        timestamp: u64,
    ) -> io::Result<()> {
        let (x, y, modifiers) = event.sample.pixels(size);
        // Scene engines use the last motion position for click scripts.
        self.client.pointer_motion(x, y, timestamp, modifiers)?;
        match event.kind {
            super::PointerEventKind::Button { button, pressed } => self
                .client
                .pointer_button(x, y, button, pressed, timestamp, modifiers)?,
            super::PointerEventKind::Axis { dx, dy, source } => self
                .client
                .pointer_axis(x, y, dx, dy, source, timestamp, modifiers)?,
        }
        Ok(())
    }
    pub(super) fn flush_pointer(&mut self) -> io::Result<()> {
        self.client.flush()
    }
    pub(super) fn metrics(&mut self, size: (u32, u32), refresh: u32) -> io::Result<()> {
        self.client.metrics(metrics(size, refresh))
    }

    fn release(
        &mut self,
        mut frame: PendingFrame,
        scope: Option<&DispatchScope<'_>>,
        sampled: bool,
    ) -> Result<(), String> {
        drop(frame.acquire.take());
        if self.client.is_direct() {
            let fence = if sampled {
                let scope = scope.ok_or_else(|| invalid("missing GPU release scope"))?;
                match NativeRenderFence::export_submission_fd(
                    scope.egl,
                    scope.display,
                    scope.gl,
                    scope.fence,
                ) {
                    Ok(fence) => {
                        #[cfg(test)]
                        {
                            self.release_counts[0] += 1;
                        }
                        Some(fence)
                    }
                    Err(error) => {
                        // Fail closed: never release a sampled buffer without
                        // a completion fence. Tear down the producer session
                        // instead of blocking the compositor with glFinish.
                        #[cfg(test)]
                        {
                            self.release_counts[1] += 1;
                        }
                        return Err(format!("direct wallpaper release fence: {error}"));
                    }
                }
            } else {
                #[cfg(test)]
                {
                    self.release_counts[2] += 1;
                }
                None
            };
            return self
                .client
                .release_direct(frame.seq, fence)
                .map_err(|e| e.to_string());
        }
        let fd = frame
            .release
            .take()
            .ok_or_else(|| invalid("missing release syncobj"))?;
        let drm = self.drm.as_fd();
        if sampled {
            let scope = scope.ok_or_else(|| invalid("missing GPU release scope"))?;
            let fence = NativeRenderFence::export_submission_fd(
                scope.egl,
                scope.display,
                scope.gl,
                scope.fence,
            );
            let attached = fence
                .ok()
                .is_some_and(|f| release_binary_syncobj(drm, fd.as_fd(), Some(f.as_fd())).is_ok());
            #[cfg(test)]
            {
                self.release_counts[usize::from(!attached)] += 1;
            }
            if !attached {
                unsafe {
                    scope.gl.finish();
                }
                release_binary_syncobj(drm, fd.as_fd(), None).map_err(|e| e.to_string())?;
            }
        } else {
            #[cfg(test)]
            {
                self.release_counts[2] += 1;
            }
            release_binary_syncobj(drm, fd.as_fd(), None).map_err(|e| e.to_string())?;
        }
        self.client
            .release_armed(frame.generation, frame.seq)
            .map_err(|e| e.to_string())
    }
    fn discard_pending(&mut self, state: &mut StreamState) -> Result<(), String> {
        if let Some(frame) = state.pending.take() {
            self.release(frame, None, false)?;
        }
        Ok(())
    }
    /// Retire only on the render context. The exported fence covers all
    /// sampling submitted before this point, including repeated scene draws.
    pub(super) fn retire_active(
        &mut self,
        state: &mut StreamState,
        scope: &DispatchScope<'_>,
        preserve: bool,
    ) -> Result<(), String> {
        let Some(active) = state.active.take() else {
            return Ok(());
        };
        // Preserve a still image across hiding/pausing. This is a one-time
        // copy on transition, never a per-frame copy on the direct path.
        let copied = if preserve {
            (|| {
                let next = RetainedTexture::new(scope.gl, state.size)?;
                if let Err(error) = next.copy(scope.gl, active.texture) {
                    next.destroy(scope.gl);
                    return Err(error);
                }
                if let Some(old) = state.retained.replace(next) {
                    old.destroy(scope.gl);
                }
                Ok(())
            })()
        } else {
            Ok(())
        };
        state.changed = true;
        let released = self.release(active.lease, Some(scope), true);
        copied.and(released)
    }

    fn destroy_pool(&mut self, scope: &DispatchScope<'_>) {
        for image in self.pool.drain(..) {
            image.destroy(scope.egl, scope.display, scope.gl);
        }
    }
    fn import_pool(
        &self,
        pool: Pool,
        scope: &DispatchScope<'_>,
    ) -> Result<Vec<WallpaperImportedImage>, String> {
        // The consumer advertised single-plane RGBA only. Never import
        // unnegotiated formats or use guessed buffer layouts.
        if pool.planes != 1
            || pool.count > 16
            || !self.formats.contains(&(pool.fourcc, pool.modifier))
        {
            return Err(invalid("unnegotiated buffer layout"));
        }
        let size = BufferSize::new(pool.width, pool.height)
            .ok_or_else(|| invalid("invalid buffer extent"))?;
        let mut result = Vec::with_capacity(pool.count as usize);
        let imported = (|| {
            for (i, fd) in pool.fds.into_iter().enumerate() {
                if pool.modifier == 0 {
                    let stride = u64::from(pool.strides[i]);
                    let row = u64::from(pool.width) * 4;
                    let end =
                        u64::from(pool.offsets[i]) + stride * u64::from(pool.height - 1) + row;
                    if stride < row || end > pool.sizes[i] {
                        return Err(invalid("undersized linear buffer"));
                    }
                }
                let plane = DmabufPlane::new(
                    fd,
                    DmabufPlaneDescriptor {
                        plane_index: 0,
                        offset: pool.offsets[i],
                        stride: pool.strides[i],
                        modifier: DrmModifier(pool.modifier),
                    },
                );
                let handle =
                    DmabufBufferHandle::new(size, DrmFormat::from_fourcc(pool.fourcc), vec![plane])
                        .map_err(|e| format!("Wallframe DMA-BUF: {e:?}"))?;
                result.push(
                    WallpaperImportedImage::import(scope.egl, scope.display, scope.gl, &handle)
                        .map_err(|e| e.to_string())?,
                );
            }
            Ok(())
        })();
        if let Err(e) = imported {
            for image in result.drain(..) {
                image.destroy(scope.egl, scope.display, scope.gl);
            }
            return Err(e);
        }
        Ok(result)
    }
    fn event(
        &mut self,
        event: Event,
        state: &mut StreamState,
        scope: &DispatchScope<'_>,
    ) -> Result<(), String> {
        match event {
            Event::Bind(pool) => {
                if self.client.is_shared() && state.hidden {
                    if pool.generation <= self.last_generation
                        || self
                            .deferred_pool
                            .as_ref()
                            .is_some_and(|old| pool.generation <= old.generation)
                        || pool.composition.generation <= self.last_composition
                        || self
                            .client
                            .presentation()
                            .is_none_or(|p| p.generation != pool.presentation_generation)
                    {
                        return Err(invalid("non-monotonic deferred shared pool"));
                    }
                    self.discard_pending(state)?;
                    self.retire_active(state, scope, true)?;
                    self.destroy_pool(scope);
                    // Keep the independent retained still. Do not import a
                    // new generation until the output is actually visible.
                    // The broker owns the current pool; this holds only FDs.
                    self.deferred_pool = Some(pool);
                    state.slots = 0;
                    return Ok(());
                }
                if pool.generation <= self.last_generation
                    || pool.composition.generation <= self.last_composition
                    || self
                        .client
                        .presentation()
                        .is_none_or(|p| p.generation != pool.presentation_generation)
                {
                    return Err(invalid("non-monotonic or inconsistent pool generation"));
                }
                let generation = pool.generation;
                let composition = pool.composition.generation;
                let size = (pool.width, pool.height);
                let slots = pool.count;
                self.last_generation = generation;
                let candidate = match self.import_pool(pool, scope) {
                    Ok(v) => v,
                    Err(e) => {
                        eprintln!("wallpaper native import failed: {e}");
                        self.failed_generation = Some(generation);
                        self.client
                            .import_failed(generation, "Typhon EGL DMA-BUF import failed")
                            .map_err(|e| e.to_string())?;
                        return Ok(());
                    }
                };
                if let Err(e) = self
                    .discard_pending(state)
                    .and_then(|_| self.retire_active(state, scope, false))
                {
                    for image in candidate {
                        image.destroy(scope.egl, scope.display, scope.gl);
                    }
                    return Err(e);
                }
                self.destroy_pool(scope);
                self.pool = candidate;
                if state
                    .retained
                    .as_ref()
                    .is_some_and(|texture| texture.size != size)
                {
                    if let Some(texture) = state.retained.take() {
                        texture.destroy(scope.gl);
                    }
                    state.changed = true;
                }
                self.last_composition = composition;
                self.failed_generation = None;
                state.generation = generation;
                state.size = size;
                state.slots = slots;
                state.seq = 0;
            }
            Event::Composition(c) => {
                if c.buffer_generation != state.generation || c.generation <= self.last_composition
                {
                    return Err(invalid("invalid composition generation"));
                }
                self.last_composition = c.generation;
            }
            Event::Frame(f) => {
                let frame = PendingFrame {
                    buffer_index: f.index,
                    generation: f.generation,
                    seq: f.seq,
                    acquire: Some(f.acquire),
                    release: f.release,
                };
                if state.hidden && self.client.is_shared() {
                    return self.release(frame, None, false);
                }
                if f.generation != state.generation || state.generation == 0 {
                    self.release(frame, None, false)?;
                    if f.generation > self.last_generation {
                        return Err(invalid("frame references a future generation"));
                    }
                } else if state.active.as_ref().is_some_and(|active| {
                    active.lease.generation == f.generation && active.lease.buffer_index == f.index
                }) {
                    // The producer must not send a leased slot again. Do not
                    // acknowledge a conflicting lease as safely reusable.
                    return Err(invalid("producer reused an active wallpaper slot"));
                } else if f.index >= state.slots || f.seq <= state.seq {
                    self.release(frame, None, false)?;
                    return Err(invalid("invalid frame index or sequence"));
                } else {
                    if let Err(error) = self.discard_pending(state) {
                        let _ = self.release(frame, None, false);
                        return Err(error);
                    }
                    state.seq = f.seq;
                    if state.hidden {
                        self.release(frame, None, false)?;
                    } else {
                        state.pending = Some(frame);
                    }
                }
            }
            Event::Unbind(generation) => {
                if self.failed_generation == Some(generation) {
                    self.failed_generation = None;
                } else if generation != 0 && generation == state.generation {
                    self.discard_pending(state)?;
                    self.retire_active(state, scope, false)?;
                    self.destroy_pool(scope);
                    state.generation = 0;
                    state.slots = 0;
                } else {
                    return Err(invalid("unbind generation mismatch"));
                }
                self.client
                    .ack_unbind(generation)
                    .map_err(|e| e.to_string())?;
            }
            Event::Presentation(p) => {
                if self.client.presentation().is_none_or(|old| {
                    p.generation <= old.generation || p.state_generation <= old.state_generation
                }) {
                    return Err(invalid("invalid presentation snapshot generation"));
                }
                self.client.set_presentation(p).map_err(|e| e.to_string())?;
            }
            Event::PresentationState(state_generation, config_generation) => {
                let mut p = self
                    .client
                    .presentation()
                    .ok_or_else(|| invalid("missing presentation snapshot"))?;
                if config_generation != p.generation || state_generation <= p.state_generation {
                    return Err(invalid("invalid presentation state generation"));
                }
                p.state_generation = state_generation;
                self.client.set_presentation(p).map_err(|e| e.to_string())?;
            }
            _ => return Err(invalid("unexpected post-handshake event")),
        }
        Ok(())
    }
    fn consume(
        &mut self,
        state: &mut StreamState,
        scope: &DispatchScope<'_>,
    ) -> Result<(), String> {
        let Some(mut frame) = state.pending.take() else {
            return Ok(());
        };
        if state.hidden || state.failed || frame.generation != state.generation {
            return self.release(frame, None, false);
        }
        // With a one-slot pool, retaining it would stall the producer.
        // Keep the existing independent-copy path in that case.
        if self.zero_copy && state.slots >= 2 {
            let texture = self
                .pool
                .get(frame.buffer_index as usize)
                .ok_or_else(|| invalid("missing imported texture"));
            let texture = match texture {
                Ok(image) => image.texture(),
                Err(error) => {
                    let _ = self.release(frame, None, false);
                    return Err(error);
                }
            };
            let Some(acquire) = frame.acquire.take() else {
                let _ = self.release(frame, None, false);
                return Err(invalid("missing acquire fence"));
            };
            if let Err(error) = wait_native_acquire(scope.egl, scope.display, acquire) {
                let _ = self.release(frame, None, false);
                return Err(error.to_string());
            }
            if let Err(error) = self.retire_active(state, scope, false) {
                let _ = self.release(frame, None, false);
                return Err(error);
            }
            if let Some(old) = state.retained.take() {
                old.destroy(scope.gl);
            }
            state.active = Some(ActiveFrame {
                lease: frame,
                texture,
                // No indefinite lease: a producer can drain its pool before
                // switching content without sending an unbind first.
                expires_at: Instant::now()
                    + Duration::from_nanos(self.client.frame_interval().saturating_mul(3))
                        .max(Duration::from_millis(250)),
            });
            state.changed = true;
            return Ok(());
        }
        let mut sampled = false;
        let result = (|| {
            let texture = self
                .pool
                .get(frame.buffer_index as usize)
                .ok_or_else(|| invalid("missing imported texture"))?
                .texture();
            let acquire = frame
                .acquire
                .take()
                .ok_or_else(|| invalid("missing acquire fence"))?;
            wait_native_acquire(scope.egl, scope.display, acquire).map_err(|e| e.to_string())?;
            if state.retained.as_ref().is_none_or(|t| t.size != state.size) {
                let next = RetainedTexture::new(scope.gl, state.size)?;
                if let Some(old) = state.retained.replace(next) {
                    old.destroy(scope.gl);
                }
            }
            sampled = true;
            state.retained.as_ref().unwrap().copy(scope.gl, texture)?;
            state.changed = true;
            Ok(())
        })();
        let released = self.release(frame, Some(scope), sampled);
        result.and(released)
    }
    pub(super) fn pump(
        &mut self,
        state: &mut StreamState,
        scope: &DispatchScope<'_>,
        gate: &mut FrameGate,
    ) -> Result<(), String> {
        if state.hidden {
            self.retire_active(state, scope, true)?;
        } else if let Some(pool) = self.deferred_pool.take() {
            self.event(Event::Bind(pool), state, scope)?;
        }
        self.client.flush().map_err(|e| e.to_string())?;
        let started = Instant::now();
        let was_ready = self.ready();
        let maintenance_due = self
            .client
            .watchdog_deadline()
            .is_some_and(|d| d <= started);
        let budget = if !was_ready || state.hidden || maintenance_due || gate.allows(started) {
            16
        } else {
            0
        };
        for _ in 0..budget {
            // recvmsg is already nonblocking. Do not issue a separate poll
            // before every message; handshake progress and EAGAIN differ.
            match self.client.advance().map_err(|e| e.to_string())? {
                Some(Some(event)) => self.event(event, state, scope)?,
                Some(None) => {}
                None => break,
            }
            if started.elapsed() >= Duration::from_millis(2) {
                break;
            }
        }
        if !was_ready && self.ready() {
            eprintln!(
                "wallpaper runtime (Rust): connected display_id={}",
                self.client.display_id().unwrap_or_default()
            );
        }
        if state.hidden || gate.allows(started) {
            self.consume(state, scope)?;
        }
        if state
            .active
            .as_ref()
            .is_some_and(|f| f.expires_at <= Instant::now())
        {
            self.retire_active(state, scope, true)?;
        }
        if state.changed {
            gate.sampled(
                Instant::now(),
                Duration::from_nanos(self.client.frame_interval()),
            );
        }
        self.client.flush().map_err(|e| e.to_string())
    }
    pub(super) fn destroy(mut self, state: &mut StreamState, scope: &DispatchScope<'_>) {
        let _ = self.retire_active(state, scope, false);
        let _ = self.discard_pending(state);
        let _ = self.client.flush();
        self.client.shutdown();
        self.destroy_pool(scope);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gbm::AsRaw;
    use std::{os::fd::OwnedFd, process::Command};

    // Explicit opt-in: registers a uniquely named test output and selects a
    // wallpaper for that output ID only. No physical KMS output is modified.
    #[test]
    #[ignore = "requires a real GBM/EGL GPU and either a direct renderer or a test provider"]
    fn native_wallframe_gpu_stream() {
        let direct_backend = super::super::direct_backend_enabled();
        let switch = std::env::var_os("TYPHON_WALLPAPER_TEST_SWITCH");
        let wallpaper = std::env::var("TYPHON_WALLPAPER_TEST_WALLPAPER_ID").ok();
        let rebind = if direct_backend {
            None
        } else {
            std::env::var("TYPHON_WALLPAPER_TEST_REBIND_ID").ok()
        };
        let node = std::env::var_os("TYPHON_WALLPAPER_RENDER_NODE")
            .unwrap_or_else(|| "/dev/dri/renderD128".into());
        let device = gbm::Device::new(OwnedFd::from(
            OpenOptions::new()
                .read(true)
                .write(true)
                .open(node)
                .unwrap(),
        ))
        .unwrap();
        let egl = unsafe { EglInstance::load_required() }.unwrap();
        let display = unsafe {
            egl.get_platform_display(
                0x31d7,
                device.as_raw_mut() as egl::NativeDisplayType,
                &[egl::ATTRIB_NONE],
            )
        }
        .unwrap();
        egl.initialize(display).unwrap();
        egl.bind_api(egl::OPENGL_ES_API).unwrap();
        let attrs = [
            egl::SURFACE_TYPE,
            0,
            egl::RENDERABLE_TYPE,
            egl::OPENGL_ES3_BIT,
            egl::NONE,
        ];
        let mut configs = Vec::with_capacity(egl.matching_config_count(display, &attrs).unwrap());
        egl.choose_config(display, &attrs, &mut configs).unwrap();
        let context = egl
            .create_context(
                display,
                configs[0],
                None,
                &[egl::CONTEXT_CLIENT_VERSION, 3, egl::NONE],
            )
            .unwrap();
        egl.make_current(display, None, None, Some(context))
            .unwrap();
        let gl = unsafe {
            glow::Context::from_loader_function(|name| {
                egl.get_proc_address(name)
                    .map_or(std::ptr::null(), |f| f as *const _)
            })
        };
        eprintln!("native wallpaper GL: {}", unsafe {
            gl.get_parameter_string(glow::RENDERER)
        });
        // Exercise the same session owner used by the renderer (no C path
        // and no opt-in flag), not only the low-level consumer.
        let mut session =
            super::super::Session::new(&egl, display, (320, 180), None, 60_000).unwrap();
        let result = (|| -> Result<(), String> {
            let deadline =
                Instant::now() + Duration::from_secs(if direct_backend { 15 } else { 5 });
            while !session.native.ready() {
                if Instant::now() >= deadline {
                    return Err(invalid("test handshake timeout"));
                }
                session.pump(&egl, display, &gl, (320, 180), 60_000);
                if session.state.failed {
                    return Err(invalid("session handshake failed"));
                }
                std::thread::sleep(Duration::from_millis(2));
            }
            let id = session.native.client.display_id().map(|id| id.to_string());
            if !direct_backend {
                let output = Command::new(switch.as_ref().expect("test switch executable"))
                    .args([
                        "wallpaper",
                        "apply",
                        wallpaper.as_deref().expect("test wallpaper ID"),
                        "--display",
                        id.as_deref().unwrap(),
                    ])
                    .output()
                    .map_err(|e| e.to_string())?;
                if !output.status.success() {
                    return Err(String::from_utf8_lossy(&output.stderr).into_owned());
                }
            }
            let mut sampled = 0;
            let mut generations = Vec::new();
            let mut hashes = Vec::new();
            let release_probe = || -> Result<(), String> {
                let drm = session.native.drm.as_fd();
                let handle = drm_ffi::syncobj::create(drm, false)
                    .map_err(|e| e.to_string())?
                    .handle;
                let result = (|| {
                    let exported = drm_ffi::syncobj::handle_to_fd(drm, handle, false)
                        .map_err(|e| e.to_string())?;
                    use std::os::fd::FromRawFd;
                    let exported = unsafe { OwnedFd::from_raw_fd(exported.fd) };
                    let mut fence = NativeRenderFence::create(&egl, display, &gl, session.fence)
                        .map_err(|e| e.to_string())?;
                    let submission = fence.take_submission_fd().map_err(|e| e.to_string())?;
                    release_binary_syncobj(drm, exported.as_fd(), Some(submission.as_fd()))
                        .map_err(|e| e.to_string())?;
                    unsafe {
                        gl.finish();
                    }
                    let mut now: libc::timespec = unsafe { std::mem::zeroed() };
                    if unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut now) } != 0 {
                        return Err(io::Error::last_os_error().to_string());
                    }
                    let deadline = now.tv_sec * 1_000_000_000 + now.tv_nsec + 1_000_000_000;
                    drm_ffi::syncobj::wait(drm, &[handle], deadline, true, true)
                        .map_err(|e| e.to_string())?;
                    Ok(())
                })();
                let _ = drm_ffi::syncobj::destroy(drm, handle);
                result
            };
            release_probe()?;
            eprintln!("native release sync-file attachment verified");
            let deadline = Instant::now() + Duration::from_secs(25);
            let mut size = (320, 180);
            let mut last_sample = None;
            while sampled < 40 && Instant::now() < deadline {
                let changed = session.pump(&egl, display, &gl, size, 60_000);
                if session.state.failed {
                    return Err(invalid("native session failed during streaming"));
                }
                let identity = (session.state.generation, session.state.seq);
                if changed
                    && identity.1 != 0
                    && session.state.texture().is_some()
                    && last_sample != Some(identity)
                {
                    last_sample = Some(identity);
                    sampled += 1;
                    if generations.last() != Some(&session.state.generation) {
                        generations.push(session.state.generation);
                    }
                    if sampled == 1 || sampled == 15 || sampled == 30 || sampled == 40 {
                        let (w, h) = session.state.size;
                        let texture = session.state.texture().unwrap();
                        let mut bytes = vec![0; w as usize * h as usize * 4];
                        unsafe {
                            let previous =
                                gl.get_parameter_framebuffer(glow::READ_FRAMEBUFFER_BINDING);
                            let read = gl.create_framebuffer()?;
                            gl.bind_framebuffer(glow::READ_FRAMEBUFFER, Some(read));
                            gl.framebuffer_texture_2d(
                                glow::READ_FRAMEBUFFER,
                                glow::COLOR_ATTACHMENT0,
                                glow::TEXTURE_2D,
                                Some(texture),
                                0,
                            );
                            gl.read_pixels(
                                0,
                                0,
                                w as i32,
                                h as i32,
                                glow::RGBA,
                                glow::UNSIGNED_BYTE,
                                glow::PixelPackData::Slice(Some(&mut bytes)),
                            );
                            let error = gl.get_error();
                            gl.bind_framebuffer(glow::READ_FRAMEBUFFER, previous);
                            gl.delete_framebuffer(read);
                            if error != glow::NO_ERROR {
                                return Err(format!("test readback GL error {error:#x}"));
                            }
                        }
                        if !bytes.chunks_exact(4).any(|p| p[..3] != [0, 0, 0]) {
                            return Err(invalid("black wallpaper image"));
                        }
                        let hash = bytes.iter().fold(0xcbf29ce484222325u64, |h, &b| {
                            (h ^ u64::from(b)).wrapping_mul(0x100000001b3)
                        });
                        hashes.push(hash);
                    }
                    if sampled == 20 {
                        size = (400, 240);

                        if let Some(rebind) = rebind.as_ref() {
                            let output = Command::new(switch.as_ref().unwrap())
                                .args([
                                    "wallpaper",
                                    "apply",
                                    rebind,
                                    "--display",
                                    id.as_deref().unwrap(),
                                ])
                                .output()
                                .map_err(|e| e.to_string())?;
                            if !output.status.success() {
                                return Err(String::from_utf8_lossy(&output.stderr).into_owned());
                            }
                        }
                    }
                }
                std::thread::sleep(Duration::from_millis(3));
            }
            if sampled != 40 {
                return Err(format!("native stream timed out after {sampled} frames"));
            }
            let direct = session.native.zero_copy;
            let pending = u64::from(session.state.active.is_some());
            if session.native.release_counts[0] + pending != 40
                || session.native.release_counts[1] != 0
            {
                return Err(format!(
                    "unexpected release counts {:?}",
                    session.native.release_counts
                ));
            }
            if direct && (session.state.active.is_none() || session.state.retained.is_some()) {
                return Err(invalid(
                    "zero-copy did not retain the producer slot directly",
                ));
            }
            if direct {
                // Hidden transition preserves pixels in one independent image,
                // retires the active lease, and must not keep a producer slot.
                session.set_hidden(true);
                session.pump(&egl, display, &gl, size, 60_000);
                if session.state.failed
                    || session.state.active.is_some()
                    || session.native.release_counts[0] != 40
                {
                    return Err(invalid("zero-copy visibility retirement failed"));
                }
            }
            if rebind.is_some() && generations.len() < 2 {
                return Err(invalid("test did not observe a new pool"));
            }
            if !hashes.windows(2).any(|pair| pair[0] != pair[1]) {
                return Err(invalid("test wallpaper did not animate"));
            }
            eprintln!(
                "native stream zero_copy={direct} sampled={sampled}, generations={generations:?}, hashes={hashes:?}, releases={:?}",
                session.native.release_counts
            );
            Ok(())
        })();
        session.destroy(&egl, display, &gl);
        egl.make_current(display, None, None, None).unwrap();
        egl.destroy_context(display, context).unwrap();
        egl.terminate(display).unwrap();
        result.unwrap();
    }
}
