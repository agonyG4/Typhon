//! Direct producer host for the upstream Wallframe IPC v3 / spawn v10 ABI.
//! The compatibility transport and direct transport feed the same EGL consumer.
mod cache;
mod control;
#[allow(dead_code, clippy::all)]
mod generated;
mod heartbeat;
pub(crate) mod managed;
mod media;
pub(crate) mod playback;
mod sandbox;
pub(crate) mod selection;
mod shared;
mod source;
mod system_policy;
mod target;
mod worker;

use super::{
    protocol::{
        self, Client, Composition, DisplayMetrics, Event, Frame, Pool, Presentation, Registration,
    },
    wire::Wire,
};
use generated as p;
pub(super) use source::enabled;
use std::{
    collections::VecDeque,
    io,
    os::fd::OwnedFd,
    path::{Path, PathBuf},
    sync::atomic::Ordering,
    time::{Duration, Instant},
};

fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

pub(super) enum Transport {
    Legacy(Client),
    Direct(Box<Direct>),
    Shared(Box<shared::Client>),
}
impl Transport {
    #[cfg(test)]
    pub(super) fn qualification_heartbeat_state(&self) -> Option<(bool, u64, bool)> {
        match self {
            Self::Direct(c) => Some(c.heartbeat.qualification_state()),
            _ => None,
        }
    }

    #[cfg(test)]
    pub(super) fn new(path: &Path, registration: Registration, node: PathBuf) -> io::Result<Self> {
        Self::new_selected(path, registration, node, None)
    }
    pub(super) fn new_selected(
        path: &Path,
        registration: Registration,
        node: PathBuf,
        selected: Option<std::sync::Arc<selection::Selection>>,
    ) -> io::Result<Self> {
        if let Some(source) = selected {
            return match &*source {
                selection::Selection::Off => Err(invalid("managed wallpaper disabled")),
                selection::Selection::Legacy => Ok(Self::Legacy(Client::new(
                    super::wire::connect(path)?,
                    registration,
                )?)),
                selection::Selection::Video { resolution, audio_enabled, .. }
                    if !audio_enabled.unwrap_or(false) && resolution.is_none_or(|r| r == -2)
                        && shared::allowed_selected(&registration)
                        && std::env::var_os("TYPHON_WALLPAPER_VIDEO_FIXED_RESOLUTION")
                            .is_none_or(|v| v != "1") =>
                {
                    Ok(Self::Shared(Box::new(shared::Client::connect_selected(
                        registration,
                        node,
                        Some(source),
                    )?)))
                }
                selection::Selection::Engine { .. }
                    if shared::web_allowed_selected(&registration, &source) =>
                {
                    Ok(Self::Shared(Box::new(shared::Client::connect_selected(
                        registration,
                        node,
                        Some(source),
                    )?)))
                }
                _ => Ok(Self::Direct(Box::new(Direct::new_selected(
                    registration,
                    node,
                    Some(source),
                )?))),
            };
        }
        if shared::allowed(&registration) {
            Ok(Self::Shared(Box::new(shared::Client::connect(
                registration,
                node,
            )?)))
        } else if enabled() {
            Ok(Self::Direct(Box::new(Direct::new(registration, node)?)))
        } else {
            Ok(Self::Legacy(Client::new(
                super::wire::connect(path)?,
                registration,
            )?))
        }
    }
    pub(super) fn apply_selection_patch(&mut self, old: &selection::Selection, next: &selection::Selection) -> io::Result<bool> {
        let Self::Direct(c) = self else { return Ok(false); };
        let Some(settings) = old.live_patch_with_defaults(next, &c.property_defaults) else { return Ok(false); };
        self.apply_settings(settings)
    }
    fn apply_settings(&mut self, settings: Vec<(String, String)>) -> io::Result<bool> {
        let Self::Direct(c) = self else {
            return Ok(false);
        };
        if settings.is_empty() { return Ok(true); }
        if !c.ready || (!c.interactive && !settings.iter().all(|(key, _)| matches!(key.as_str(), "volume" | "fps"))) {
            return Ok(false);
        }
        if let Some(fps) = settings
            .iter()
            .find(|(k, _)| k == "fps")
            .and_then(|(_, v)| v.parse::<u64>().ok())
        {
            c.interval_ns = 1_000_000_000u64.div_ceil(fps.clamp(1, 60));
        }
        c.queue(p::EventIn::SettingChanged { settings }, false)?;
        c.queue(p::EventIn::RequestFrame, false)?;
        c.flush()?;
        Ok(true)
    }
    pub(super) fn web_accelerated(&self) -> bool {
        matches!(self, Self::Direct(c) if c.worker.web_accelerated.load(Ordering::Acquire))
    }
    pub(super) fn is_direct(&self) -> bool {
        matches!(self, Self::Direct(_) | Self::Shared(_))
    }
    pub(super) fn is_shared(&self) -> bool {
        matches!(self, Self::Shared(_))
    }
    pub(super) fn frame_interval(&self) -> u64 {
        match self {
            Self::Direct(c) => c.interval_ns,
            Self::Shared(c) => c.frame_interval(),
            _ => super::frame_interval_ns(),
        }
    }
    pub(super) fn interactive(&self) -> bool {
        match self {
            Self::Legacy(_) => true,
            Self::Direct(c) => {
                c.interactive && c.media.as_ref().is_some_and(|m| m.pointer_allowed())
            }
            Self::Shared(_) => false,
        }
    }
    pub(super) fn watchdog_deadline(&self) -> Option<Instant> {
        match self {
            Self::Direct(c) => c.maintenance_deadline(),
            Self::Shared(_) => None,
            _ => None,
        }
    }
    pub(super) fn audio_control(&self) -> Option<std::sync::Arc<playback::AudioControl>> {
        match self { Self::Direct(c) => Some(c.worker.audio.clone()), _ => None }
    }
    pub(super) fn termination(&self) -> Option<std::sync::Arc<std::sync::atomic::AtomicU8>> {
        match self {
            Self::Direct(c) => Some(c.worker.termination.clone()),
            _ => None,
        }
    }
    pub(super) fn shutdown(&mut self) {
        if let Self::Shared(c) = self {
            c.shutdown();
            return;
        }
        if let Self::Direct(c) = self {
            if c.wire.is_some() {
                let _ = c.queue(p::EventIn::Shutdown, false);
                let _ = c.flush();
            }
        }
    }
    pub(super) fn fd(&self) -> i32 {
        match self {
            Self::Legacy(c) => c.fd(),
            Self::Direct(c) => c
                .wire
                .as_ref()
                .map_or_else(|| c.worker.startup_fd(), Wire::fd),
            Self::Shared(c) => c.fd(),
        }
    }
    pub(super) fn wants_write(&self) -> bool {
        match self {
            Self::Legacy(c) => c.wants_write(),
            Self::Direct(c) => c.wire.as_ref().is_some_and(Wire::wants_write),
            Self::Shared(_) => false,
        }
    }
    pub(super) fn ready(&self) -> bool {
        match self {
            Self::Legacy(c) => c.ready(),
            Self::Direct(c) => {
                c.ready && c.generation != 0 && (!c.awaiting_pool || c.target.is_some())
            }
            Self::Shared(c) => c.ready(),
        }
    }
    pub(super) fn display_id(&self) -> Option<u64> {
        match self {
            Self::Legacy(c) => c.display_id,
            Self::Direct(_) | Self::Shared(_) => None,
        }
    }
    pub(super) fn presentation(&self) -> Option<Presentation> {
        match self {
            Self::Legacy(c) => c.presentation,
            Self::Direct(c) => c.ready.then_some(Presentation {
                generation: 1,
                state_generation: 1,
            }),
            Self::Shared(c) => c.ready().then_some(Presentation {
                generation: 1,
                state_generation: 1,
            }),
        }
    }
    pub(super) fn set_presentation(&mut self, p: Presentation) -> io::Result<()> {
        match self {
            Self::Legacy(c) => {
                c.presentation = Some(p);
                Ok(())
            }
            Self::Direct(_) | Self::Shared(_) => {
                Err(invalid("unexpected direct presentation event"))
            }
        }
    }
    pub(super) fn flush(&mut self) -> io::Result<()> {
        match self {
            Self::Legacy(c) => c.flush(),
            Self::Direct(c) => c.flush(),
            Self::Shared(_) => Ok(()),
        }
    }
    pub(super) fn advance(&mut self) -> io::Result<Option<Option<Event>>> {
        match self {
            Self::Legacy(c) => c.advance(),
            Self::Direct(c) => c.advance(),
            Self::Shared(c) => c.advance(),
        }
    }
    pub(super) fn metrics(&mut self, metrics: DisplayMetrics) -> io::Result<()> {
        match self {
            Self::Legacy(c) => c.metrics(metrics),
            Self::Direct(c) => {
                c.registration.metrics = metrics;
                if let Some(target) = &mut c.target {
                    target.update((metrics.width, metrics.height), Instant::now())?;
                }
                Ok(())
            }
            Self::Shared(c) => c.metrics(metrics),
        }
    }
    pub(super) fn window_state(&mut self, flags: u32) -> io::Result<()> {
        match self {
            Self::Legacy(c) => c.window_state(flags),
            Self::Direct(c) => c.visibility(flags & 8 != 0),
            Self::Shared(c) => c.hidden(flags & 8 != 0),
        }
    }
    pub(super) fn pointer_motion(
        &mut self,
        x: f32,
        y: f32,
        timestamp_us: u64,
        modifiers: u32,
    ) -> io::Result<()> {
        match self {
            Self::Shared(_) => Ok(()),
            Self::Legacy(c) => c.pointer_motion(x, y, timestamp_us, modifiers),
            Self::Direct(c) => c.input(
                p::EventIn::PointerMotion {
                    event: p::PointerMotion {
                        x,
                        y,
                        timestamp_us,
                        modifiers,
                    },
                },
                true,
            ),
        }
    }
    pub(super) fn pointer_button(
        &mut self,
        x: f32,
        y: f32,
        button: u32,
        pressed: bool,
        timestamp_us: u64,
        modifiers: u32,
    ) -> io::Result<()> {
        match self {
            Self::Shared(_) => Ok(()),
            Self::Legacy(c) => c.pointer_button(x, y, button, pressed, timestamp_us, modifiers),
            Self::Direct(c) => c.input(
                p::EventIn::PointerButton {
                    event: p::PointerButton {
                        x,
                        y,
                        button,
                        state: if pressed {
                            p::PointerButtonState::Pressed
                        } else {
                            p::PointerButtonState::Released
                        },
                        timestamp_us,
                        modifiers,
                    },
                },
                false,
            ),
        }
    }
    pub(super) fn pointer_axis(
        &mut self,
        x: f32,
        y: f32,
        dx: f32,
        dy: f32,
        source: u32,
        timestamp_us: u64,
        modifiers: u32,
    ) -> io::Result<()> {
        match self {
            Self::Shared(_) => Ok(()),
            Self::Legacy(c) => c.pointer_axis(x, y, dx, dy, source, timestamp_us, modifiers),
            Self::Direct(c) => {
                let source = match source {
                    0 => p::PointerAxisSource::Wheel,
                    1 => p::PointerAxisSource::Finger,
                    2 => p::PointerAxisSource::Continuous,
                    _ => return Err(invalid("invalid pointer axis source")),
                };
                c.input(
                    p::EventIn::PointerAxis {
                        event: p::PointerAxis {
                            x,
                            y,
                            delta_x: dx,
                            delta_y: dy,
                            source,
                            timestamp_us,
                            modifiers,
                        },
                    },
                    false,
                )
            }
        }
    }
    pub(super) fn ack_unbind(&mut self, generation: u64) -> io::Result<()> {
        match self {
            Self::Legacy(c) => c.ack_unbind(generation),
            Self::Direct(_) | Self::Shared(_) => Err(invalid("unexpected direct unbind")),
        }
    }
    pub(super) fn release_armed(&mut self, generation: u64, seq: u64) -> io::Result<()> {
        match self {
            Self::Legacy(c) => c.release_armed(generation, seq),
            Self::Direct(_) | Self::Shared(_) => Err(invalid("binary release on direct transport")),
        }
    }
    pub(super) fn release_direct(&self, point: u64, fence: Option<OwnedFd>) -> io::Result<()> {
        match self {
            Self::Direct(c) => c.worker.send(worker::Work::Release { point, fence }),
            Self::Shared(c) => c.release(point, fence),
            Self::Legacy(_) => Err(invalid("timeline release on legacy transport")),
        }
    }
    pub(super) fn import_failed(&mut self, generation: u64, message: &str) -> io::Result<()> {
        match self {
            Self::Legacy(c) => c.import_failed(generation, message),
            Self::Shared(c) => c.import_failed(generation),
            Self::Direct(c) => {
                if generation != c.generation || c.candidates.is_empty() {
                    return Err(io::Error::other(format!("direct import failed: {message}")));
                }
                // Old-generation frames still arrive until the renderer drains
                // the failed pool. NativeConsumer discards those leases.
                eprintln!("wallpaper direct EGL import failed; trying alternate format");
                if let Some(target) = &mut c.target {
                    // Bind precedes the result; retry only after the current
                    // transaction is acknowledged.
                    c.retry_target_import = true;
                    if target.flight.is_none() {
                        c.retry_target()?;
                    }
                    Ok(())
                } else if c.awaiting_pool {
                    Err(invalid("import failed while awaiting another pool"))
                } else {
                    c.negotiate_next()
                }
            }
        }
    }
}

fn frame_watchdog_interval(
    ready: bool,
    hidden: bool,
    interactive: bool,
    first_frame: bool,
) -> Option<Duration> {
    if !ready || hidden {
        None
    } else if !interactive {
        Some(Duration::from_secs(5))
    } else if first_frame {
        Some(Duration::from_secs(20))
    } else {
        None
    }
}

pub(super) struct Direct {
    worker: worker::Worker,
    wire: Option<Wire>,
    registration: Registration,
    ready: bool,
    hidden: bool,
    timeline: bool,
    candidates: VecDeque<p::BufferDirective>,
    directive: Option<p::BufferDirective>,
    awaiting_pool: bool,
    generation: u64,
    slots: Vec<u64>,
    extent: (u32, u32),
    last_sequence: u64,
    interactive: bool,
    prefer_bgra: bool,
    frame_deadline: Option<Instant>,
    encode_scratch: Vec<u8>,
    target: Option<target::Target>,
    retry_target_import: bool,
    heartbeat: heartbeat::Heartbeat,
    control: Option<Box<control::Control>>,
    media: Option<Box<media::Media>>,
    interval_ns: u64,
    property_defaults: std::collections::BTreeMap<String,String>,
}
impl Direct {
    fn new(registration: Registration, node: PathBuf) -> io::Result<Self> {
        Self::new_selected(registration, node, None)
    }
    fn new_selected(
        registration: Registration,
        node: PathBuf,
        selected: Option<std::sync::Arc<selection::Selection>>,
    ) -> io::Result<Self> {
        let worker = worker::Worker::start(
            (registration.metrics.width, registration.metrics.height),
            node,
            selected,
        )?;
        Ok(Self {
            worker,
            wire: None,
            registration,
            ready: false,
            hidden: false,
            timeline: false,
            candidates: VecDeque::new(),
            directive: None,
            awaiting_pool: false,
            generation: 0,
            slots: Vec::new(),
            extent: (0, 0),
            last_sequence: 0,
            interactive: false,
            prefer_bgra: false,
            frame_deadline: None,
            encode_scratch: Vec::new(),
            target: None,
            retry_target_import: false,
            heartbeat: heartbeat::Heartbeat::default(),
            control: None,
            media: None,
            interval_ns: super::frame_interval_ns(),
            property_defaults: Default::default(),
        })
    }
    fn queue(&mut self, message: p::EventIn, latest: bool) -> io::Result<()> {
        self.encode_scratch.clear();
        message.encode(&mut self.encode_scratch);
        let body = &self.encode_scratch;
        let wire = self
            .wire
            .as_mut()
            .ok_or_else(|| invalid("direct renderer not connected"))?;
        if latest {
            wire.queue_latest(message.opcode(), body)
        } else {
            wire.queue(message.opcode(), body)
        }
    }
    fn flush(&mut self) -> io::Result<()> {
        if let Some(wire) = &mut self.wire {
            wire.flush()?;
        }
        Ok(())
    }
    fn input(&mut self, mut msg: p::EventIn, latest: bool) -> io::Result<()> {
        if self.interactive
            && self.ready
            && self.generation != 0
            && !self.hidden
            && self.media.as_ref().is_some_and(|m| m.pointer_allowed())
        {
            // Output samples are normalized by the compositor. The producer
            // protocol expects coordinates in its own texture pixel space.
            let map = |x: &mut f32, y: &mut f32| {
                if *x >= 0.0 && *y >= 0.0 {
                    *x *= self.extent.0 as f32 / self.registration.metrics.width as f32;
                    *y *= self.extent.1 as f32 / self.registration.metrics.height as f32;
                }
            };
            match &mut msg {
                p::EventIn::PointerMotion { event } => map(&mut event.x, &mut event.y),
                p::EventIn::PointerButton { event } => map(&mut event.x, &mut event.y),
                p::EventIn::PointerAxis { event } => map(&mut event.x, &mut event.y),
                _ => {}
            }
            self.queue(msg, latest)?;
        }
        Ok(())
    }
    fn visibility(&mut self, hidden: bool) -> io::Result<()> {
        self.hidden = hidden;
        self.worker.audio.visibility(hidden);
        self.heartbeat.visibility(hidden, Instant::now());
        if let Some(media) = &mut self.media {
            media.visibility(hidden)?;
        }
        self.frame_deadline = frame_watchdog_interval(
            self.ready,
            hidden,
            self.interactive,
            self.last_sequence == 0,
        )
        .map(|interval| Instant::now() + interval);
        if self.ready {
            let transition = p::ControlTransition { fade_ms: 0 };
            self.queue(
                if hidden {
                    p::EventIn::Pause { transition }
                } else {
                    p::EventIn::Play { transition }
                },
                false,
            )?;
        }
        Ok(())
    }
    fn negotiate_next(&mut self) -> io::Result<()> {
        let directive = self
            .candidates
            .pop_front()
            .ok_or_else(|| invalid("no compatible direct DMA-BUF allocation"))?;
        self.queue(p::EventIn::NegotiateBuffers { directive }, false)?;
        self.directive = Some(directive);
        self.awaiting_pool = true;
        Ok(())
    }
    fn check_frame_watchdog(&self) -> io::Result<()> {
        if self.frame_deadline.is_some_and(|d| Instant::now() >= d) {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                if self.last_sequence == 0 {
                    "wallpaper renderer did not produce its first frame"
                } else {
                    "wallpaper video stopped producing frames"
                },
            ));
        }
        Ok(())
    }

    fn maintenance_deadline(&self) -> Option<Instant> {
        let frame = self.frame_deadline;
        frame
            .into_iter()
            .chain(self.target.as_ref().and_then(|t| t.deadline(self.hidden)))
            .chain(self.heartbeat.deadline())
            .chain(self.control.as_ref().and_then(|c| c.deadline()))
            .chain(self.media.as_ref().and_then(|m| m.deadline()))
            .min()
    }
    fn retry_target(&mut self) -> io::Result<()> {
        let target = self
            .target
            .as_mut()
            .ok_or_else(|| invalid("missing automatic target"))?;
        self.directive = Some(
            self.candidates
                .pop_front()
                .ok_or_else(|| invalid("no alternate target allocation"))?,
        );
        target.retry();
        self.retry_target_import = false;
        Ok(())
    }
    fn service_target(&mut self) -> io::Result<()> {
        let Some(target) = &mut self.target else {
            return Ok(());
        };
        let now = Instant::now();
        if target.flight.is_some_and(|f| f.deadline <= now) {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "wallpaper render target request timed out",
            ));
        }
        let Some(directive) = self.directive else {
            return Ok(());
        };
        if let Some(config) = target.begin(directive, self.hidden, now)? {
            self.queue(p::EventIn::ConfigureRenderTarget { config }, false)?;
            self.awaiting_pool = true;
        }
        Ok(())
    }
    fn advance(&mut self) -> io::Result<Option<Option<Event>>> {
        if self.wire.is_none() {
            match self.worker.connected.try_recv() {
                Ok(prepared) => {
                    let (socket, prepared) = prepared?;
                    self.wire = Some(Wire::new(socket)?);
                    self.interactive = prepared.interactive;
                    self.property_defaults = prepared.property_defaults;
                    self.prefer_bgra = prepared.prefer_bgra;
                    self.interval_ns = prepared.interval_ns;
                    self.target = prepared.automatic_extent.then(|| {
                        let mut t = target::Target::default();
                        t.native_canvas = prepared.native_canvas;
                        t.canvas_area_limit = prepared.canvas_area_limit;
                        t.interactive = prepared.interactive;
                        t
                    });
                    self.control = prepared.control;
                    self.media = self
                        .interactive
                        .then(|| Box::new(media::Media::with_permissions(prepared.permissions)));
                    if let Some(media) = &mut self.media {
                        media.visibility(self.hidden)?;
                    }
                    self.queue(
                        p::EventIn::Init {
                            config: prepared.init,
                        },
                        false,
                    )?;
                    self.flush()?;
                    return Ok(Some(None));
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => return Ok(None),
                Err(_) => return Err(invalid("renderer startup failed")),
            }
        }
        self.service_target()?;
        if self.ready {
            if let Some(update) = self.control.as_mut().and_then(|c| c.take(Instant::now())) {
                if let Some(fps) = update
                    .settings
                    .iter()
                    .find(|(k, _)| k == "fps")
                    .and_then(|(_, v)| v.parse::<u64>().ok())
                {
                    self.interval_ns = 1_000_000_000u64.div_ceil(fps.clamp(1, 60));
                }
                self.queue(
                    p::EventIn::SettingChanged {
                        settings: update.settings,
                    },
                    false,
                )?;
                self.queue(p::EventIn::RequestFrame, false)?;
                self.flush()?;
            }
            // Preserve latest metadata under backpressure. Only advance
            // the retry deadline; do not consume a paused player's snapshot.
            if !self.wire.as_ref().unwrap().wants_write() {
                let events = self
                    .media
                    .as_mut()
                    .map(|m| m.take(Instant::now()))
                    .unwrap_or_default();
                for event in events {
                    match event {
                        media::Delivery::Audio { revision, body } => self
                            .wire
                            .as_mut()
                            .unwrap()
                            .queue_audio(p::opcode::event_in::AUDIO_WINDOW, &body, revision)?,
                        media::Delivery::Event(event) => self.queue(event, false)?,
                    }
                }
                self.flush()?;
            } else if let Some(media) = &mut self.media {
                media.defer(Instant::now());
            }
        }
        let Some(message) = self.wire.as_mut().unwrap().receive()? else {
            self.service_heartbeat()?;
            self.check_frame_watchdog()?;

            return Ok(None);
        };
        let event = p::Event::decode(message.opcode, &message.body)
            .map_err(|e| io::Error::other(format!("direct renderer decode: {e:?}")))?;
        let mut fds = message.fds;
        if event.expected_fds() as usize != fds.len() {
            return Err(invalid("direct renderer descriptor count mismatch"));
        }
        if !matches!(&event, p::Event::FrameReady { .. }) {
            self.check_frame_watchdog()?;
        }
        let converted = match event {
            p::Event::Ready { drm_node } if !self.ready => {
                if (drm_node.major, drm_node.minor) != self.registration.drm_node {
                    return Err(invalid("direct renderer selected a different DRM device"));
                }
                self.ready = true;
                self.visibility(self.hidden)?;
                None
            }
            p::Event::InitNack { rejection } => {
                return Err(io::Error::other(format!(
                    "renderer rejected Init: {}",
                    rejection.reason
                )));
            }
            p::Event::Error { message } => return Err(io::Error::other(message)),
            _ if !self.ready => return Err(invalid("renderer message before Ready")),
            p::Event::ReleaseSyncobj if !self.timeline => {
                self.worker
                    .send(worker::Work::Timeline(fds.pop().unwrap()))?;
                self.timeline = true;
                None
            }
            p::Event::FormatCaps { capabilities } if self.directive.is_none() => {
                self.candidates = candidates(&self.registration, &capabilities)?;
                if self.prefer_bgra {
                    prefer_bgra_candidates(&mut self.candidates);
                }
                if self.target.is_some() {
                    self.directive = self.candidates.pop_front();
                } else {
                    self.negotiate_next()?;
                }
                None
            }
            p::Event::BindFailed { failure } if self.awaiting_pool && self.target.is_none() => {
                eprintln!("wallpaper direct allocation rejected: {}", failure.message);
                self.negotiate_next()?;
                None
            }
            p::Event::BindBuffers { pool } => {
                let d = if let Some(target) = &mut self.target {
                    target.bound(pool.generation, (pool.extent.width, pool.extent.height))?
                } else {
                    self.directive
                        .ok_or_else(|| invalid("pool before negotiation"))?
                };
                validate_pool(&pool, &d, self.generation, fds.len())?;
                self.generation = pool.generation;
                self.awaiting_pool = false;
                self.slots = vec![0; pool.count as usize];
                self.extent = (pool.extent.width, pool.extent.height);
                Some(Event::Bind(Pool {
                    generation: pool.generation,
                    count: pool.count,
                    width: pool.extent.width,
                    height: pool.extent.height,
                    fourcc: pool.format.fourcc,
                    modifier: pool.format.modifier,
                    planes: pool.format.plane_count,
                    strides: pool.stride,
                    offsets: pool.plane_offset,
                    sizes: pool.size,
                    composition: Composition {
                        generation: pool.generation,
                        buffer_generation: pool.generation,
                    },
                    presentation_generation: 1,
                    fds: fds.into_vec(),
                }))
            }
            p::Event::FrameReady { frame } => {
                if !self.timeline
                    || self.generation == 0
                    || frame.sequence != frame.release_point
                    || self.last_sequence.checked_add(1) != Some(frame.sequence)
                {
                    return Err(invalid("invalid direct frame sequence/timeline"));
                }
                let slot = self
                    .slots
                    .get_mut(frame.image_index as usize)
                    .ok_or_else(|| invalid("direct frame slot out of range"))?;
                if *slot > self.worker.completed.load(Ordering::Acquire) {
                    return Err(invalid("renderer reused an unreleased slot"));
                }
                *slot = frame.release_point;
                self.last_sequence = frame.sequence;
                self.frame_deadline =
                    frame_watchdog_interval(self.ready, self.hidden, self.interactive, false)
                        .map(|interval| Instant::now() + interval);
                Some(Event::Frame(Frame {
                    generation: self.generation,
                    index: frame.image_index,
                    seq: frame.sequence,
                    acquire: fds.pop().unwrap(),
                    release: None,
                }))
            }
            p::Event::RenderTargetCapabilities { capabilities } if self.target.is_some() => {
                let target = self.target.as_mut().unwrap();
                if target.caps.is_some() {
                    return Err(invalid("duplicate native target capabilities"));
                }
                target.caps = Some(capabilities);
                target.update(
                    (
                        self.registration.metrics.width,
                        self.registration.metrics.height,
                    ),
                    Instant::now(),
                )?;
                None
            }
            p::Event::RenderTargetResult { result } if self.target.is_some() => {
                let target = self.target.as_mut().unwrap();
                let success = target.finish(&result)?;
                self.awaiting_pool = false;
                if !success && target.native_canvas && !self.retry_target_import {
                    // Older bridge rejects non-proportional extents. Retry
                    // the current format rather than blacklisting it.
                    target.native_canvas = false;
                    target.update(
                        (
                            self.registration.metrics.width,
                            self.registration.metrics.height,
                        ),
                        Instant::now(),
                    )?;
                    eprintln!("wallpaper canvas rejected native aspect; using proportional extent");
                } else if self.retry_target_import || (!success && target.applied.is_none()) {
                    self.retry_target()?;
                } else if !success {
                    // A larger pool is optional. Retain the last valid pool
                    // and retry the requested extent with three buffers.
                    if target.count() == 4 {
                        target.set_count(3, Instant::now());
                    }
                    eprintln!(
                        "wallpaper target resize rejected; retaining current pool: {}",
                        result.message
                    );
                }
                None
            }
            p::Event::ReportState { state } => {
                self.heartbeat.observe(&state.runtime_tags, Instant::now());
                None
            }
            p::Event::RenderTargetCapabilities { .. } | p::Event::RenderTargetResult { .. } => None,
            p::Event::SetEventSubscriptions { subscription } => {
                let result = if let Some(media) = &mut self.media {
                    media.apply(subscription)?
                } else {
                    p::EventSubscriptionResult {
                        revision: subscription.revision,
                        status: p::EventSubscriptionStatus::Invalid,
                        kinds: vec![],
                        reason: "not an interactive renderer".into(),
                    }
                };
                self.queue(p::EventIn::EventSubscriptionsApplied { result }, false)?;
                self.flush()?;
                None
            }
            _ => return Err(invalid("unexpected direct renderer event")),
        };
        self.service_heartbeat()?;
        Ok(Some(converted))
    }
    fn service_heartbeat(&mut self) -> io::Result<()> {
        if let Some(nonce) = self.heartbeat.probe(Instant::now())? {
            self.queue(
                p::EventIn::SettingChanged {
                    settings: vec![(heartbeat::PROBE.into(), nonce.to_string())],
                },
                false,
            )?;
            self.flush()?;
        }
        Ok(())
    }
}

fn prefer_bgra_candidates(candidates: &mut VecDeque<p::BufferDirective>) {
    candidates.make_contiguous().sort_by_key(|d| {
        let bgra = matches!(
            d.format.fourcc.to_le_bytes(),
            [b'A', b'R', b'2', b'4'] | [b'X', b'R', b'2', b'4']
        );
        (d.format.modifier == 0, !bgra)
    });
}

fn candidates(
    reg: &Registration,
    caps: &p::ProducerCapabilities,
) -> io::Result<VecDeque<p::BufferDirective>> {
    if (caps.drm_node.major, caps.drm_node.minor) != reg.drm_node
        || caps.sync_caps & reg.sync_caps & 4 == 0
        || caps.fourccs.len() != caps.mod_counts.len()
        || caps.modifiers.len() != caps.plane_counts.len()
        || caps.modifiers.len() > 1024
        || caps
            .mod_counts
            .iter()
            .try_fold(0usize, |a, &n| a.checked_add(n as usize))
            != Some(caps.modifiers.len())
    {
        return Err(invalid("unsupported direct renderer capabilities"));
    }
    let color = (caps.color_caps & 1)
        | if caps.color_caps & 32 != 0 {
            32
        } else {
            caps.color_caps & 64
        }
        | if caps.color_caps & 128 != 0 {
            128
        } else {
            caps.color_caps & 256
        };
    if color & 1 == 0 || color & (32 | 64) == 0 || color & (128 | 256) == 0 {
        return Err(invalid("unsupported direct color capabilities"));
    }
    let mut result = Vec::new();
    let mut index = 0;
    for (&fourcc, &count) in caps.fourccs.iter().zip(&caps.mod_counts) {
        for i in index..index + count as usize {
            let modifier = caps.modifiers[i];
            if caps.plane_counts[i] != 1 || !reg.formats.contains(&(fourcc, modifier)) {
                continue;
            }
            let format = p::BufferFormat {
                fourcc,
                modifier,
                plane_count: 1,
            };
            if result
                .iter()
                .any(|d: &p::BufferDirective| d.format == format)
            {
                continue;
            }
            let (path, memory_source) = if modifier == 0 {
                (
                    p::BufferPath::CompatLinear,
                    p::BufferMemorySource::GpuLinear,
                )
            } else {
                (
                    p::BufferPath::OptimizedSameDevice,
                    p::BufferMemorySource::GpuNative,
                )
            };
            result.push(p::BufferDirective {
                format,
                sync_mode: 4,
                color,
                mem_hint: caps.mem_hints & 1,
                count: 3,
                path,
                memory_source,
            });
        }
        index += count as usize;
    }
    // Prefer GPU-native tiled buffers. Preserve producer order among peers.
    result.sort_by_key(|d| d.format.modifier == 0);
    if result.is_empty() {
        return Err(invalid("no common single-plane DMA-BUF format"));
    }
    Ok(result.into())
}

fn validate_pool(
    pool: &p::BufferPool,
    d: &p::BufferDirective,
    previous: u64,
    fds: usize,
) -> io::Result<()> {
    let n = pool.count as usize;
    if pool.generation <= previous
        || pool.format != d.format
        || pool.count != d.count
        || n == 0
        || n > 16
        || n != fds
        || pool.stride.len() != n
        || pool.plane_offset.len() != n
        || pool.size.len() != n
        || pool.extent.width == 0
        || pool.extent.height == 0
        || pool.extent.width > protocol::MAX_EXTENT
        || pool.extent.height > protocol::MAX_EXTENT
        || pool.stride.contains(&0)
        || pool
            .plane_offset
            .iter()
            .zip(&pool.size)
            .any(|(&offset, &size)| u64::from(offset) >= size)
    {
        return Err(invalid("invalid direct producer buffer pool"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    fn reg() -> Registration {
        Registration {
            name: "test".into(),
            metrics: DisplayMetrics {
                width: 320,
                height: 180,
                refresh_millihz: 60_000,
            },
            formats: vec![(1, 0), (1, 42)],
            drm_node: (226, 128),
            sync_caps: 6,
            window_flags: 0,
        }
    }
    fn caps() -> p::ProducerCapabilities {
        p::ProducerCapabilities {
            fourccs: vec![1],
            mod_counts: vec![2],
            modifiers: vec![0, 42],
            plane_counts: vec![1, 1],
            device_uuid: vec![0; 4],
            driver_uuid: vec![0; 4],
            drm_node: p::DrmNode {
                major: 226,
                minor: 128,
            },
            mem_hints: 1,
            sync_caps: 4,
            color_caps: 1 | 32 | 128,
            max_extent: p::Extent {
                width: 8192,
                height: 8192,
            },
        }
    }
    #[test]
    fn initial_frame_watchdog_preserves_idle_interactive_wallpapers() {
        assert_eq!(
            frame_watchdog_interval(true, false, true, true),
            Some(Duration::from_secs(20))
        );
        assert_eq!(frame_watchdog_interval(true, false, true, false), None);
        assert_eq!(
            frame_watchdog_interval(true, false, false, false),
            Some(Duration::from_secs(5))
        );
        assert_eq!(frame_watchdog_interval(true, true, false, true), None);
        assert_eq!(frame_watchdog_interval(true, true, true, true), None);
        assert_eq!(frame_watchdog_interval(false, false, true, true), None);
    }
    #[test]
    fn cpu_web_prefers_bgra_without_sacrificing_tiling() {
        let mut r = reg();
        let a = u32::from_le_bytes(*b"AB24");
        let b = u32::from_le_bytes(*b"AR24");
        r.formats = vec![(a, 42), (b, 0), (b, 42)];
        let mut c = caps();
        c.fourccs = vec![a, b];
        c.mod_counts = vec![1, 2];
        c.modifiers = vec![42, 0, 42];
        c.plane_counts = vec![1; 3];
        let mut d = candidates(&r, &c).unwrap();
        prefer_bgra_candidates(&mut d);
        assert_eq!((d[0].format.fourcc, d[0].format.modifier), (b, 42));
        assert_eq!((d[1].format.fourcc, d[1].format.modifier), (a, 42));
    }
    #[test]
    fn negotiation_prefers_native_and_rejects_malformed_tables() {
        let mut c = caps();
        let result = candidates(&reg(), &c).unwrap();
        assert_eq!(result[0].format.modifier, 42);
        assert_eq!(result[1].format.modifier, 0);
        c.mod_counts[0] = u32::MAX;
        assert!(candidates(&reg(), &c).is_err());
        c = caps();
        c.drm_node.minor += 1;
        assert!(candidates(&reg(), &c).is_err());
    }
    #[test]
    fn rejects_wrong_pool_shape_before_import() {
        let d = candidates(&reg(), &caps()).unwrap()[0];
        let mut pool = p::BufferPool {
            generation: 1,
            flags: 0,
            count: 3,
            format: d.format,
            extent: p::Extent {
                width: 320,
                height: 180,
            },
            stride: vec![1280; 3],
            plane_offset: vec![0; 3],
            size: vec![230400; 3],
        };
        assert!(validate_pool(&pool, &d, 0, 3).is_ok());
        assert!(validate_pool(&pool, &d, 1, 3).is_err());
        assert!(validate_pool(&pool, &d, 0, 2).is_err());
        pool.stride.pop();
        assert!(validate_pool(&pool, &d, 0, 3).is_err());
    }
}
