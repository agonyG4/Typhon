//! Linux readiness waiting for the native compositor runtime.

use std::{
    io,
    os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd},
};

const MAX_READY_EVENTS: usize = 64;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NativeEventSource {
    Drm,
    KmsCommitWorker,
    RenderWorker,
    CursorIoWorker,
    KeyboardPersistenceWorker,
    OutputConfigurationPersistenceWorker,
    Seat,
    WaylandListener,
    WaylandClients,
    Input(u16),
    ControllerMonitor,
    ControllerDevice(u32),
    DrmHotplug,
    Wallpaper,
    WallpaperDiscovery,
    NightShiftClock,
    Timer,
    ExplicitSyncAcquire,
    OutputRenderFence,
    DmabufGpuRelease,
    ChildSignal,
    XwaylandListen,
    XwaylandDisplayReady,
    XwaylandXwm,
    XwaylandStderr,
    ControlListener,
    ControlClient,
    SystemActionListener,
    SystemActionPeer,
    RuntimeContinuation,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ReactorToken(u64);

impl ReactorToken {
    fn new(slot_index: usize, generation: u32) -> io::Result<Self> {
        let slot = u32::try_from(slot_index)
            .ok()
            .and_then(|slot| slot.checked_add(1))
            .ok_or_else(|| io::Error::other("native reactor token slots exhausted"))?;
        if generation == 0 {
            return Err(io::Error::other(
                "native reactor token generation must be nonzero",
            ));
        }
        Ok(Self((u64::from(generation) << 32) | u64::from(slot)))
    }

    fn decode(self) -> Option<(usize, u32)> {
        let slot = self.0 as u32;
        let generation = (self.0 >> 32) as u32;
        if slot == 0 || generation == 0 {
            return None;
        }
        Some(((slot - 1) as usize, generation))
    }

    pub const fn raw(self) -> u64 {
        self.0
    }

    const fn from_raw(raw: u64) -> Self {
        Self(raw)
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct WakeReasons(u32);

impl WakeReasons {
    #[doc(hidden)]
    pub const fn from_bits(bits: u32) -> Self {
        Self(bits)
    }

    const DRM: u32 = 1 << 0;
    const KMS_COMMIT_WORKER: u32 = 1 << 13;
    const CURSOR_IO_WORKER: u32 = 1 << 15;
    const KEYBOARD_PERSISTENCE_WORKER: u32 = 1 << 18;
    const OUTPUT_CONFIGURATION_PERSISTENCE_WORKER: u32 = 1 << 19;
    const CONTROLLER: u32 = 1 << 20;
    const SEAT: u32 = 1 << 7;
    const WAYLAND_LISTENER: u32 = 1 << 1;
    const WAYLAND_CLIENTS: u32 = 1 << 2;
    const INPUT: u32 = 1 << 3;
    const TIMER: u32 = 1 << 4;
    const EXPLICIT_SYNC_ACQUIRE: u32 = 1 << 5;
    const CHILD_SIGNAL: u32 = 1 << 6;
    const OUTPUT_RENDER_FENCE: u32 = 1 << 8;
    const DMABUF_GPU_RELEASE: u32 = 1 << 16;
    const RUNTIME_CONTINUATION: u32 = 1 << 17;
    const XWAYLAND_LISTEN: u32 = 1 << 9;
    const XWAYLAND_DISPLAY_READY: u32 = 1 << 10;
    const XWAYLAND_XWM: u32 = 1 << 11;
    const XWAYLAND_STDERR: u32 = 1 << 12;
    const CONTROL: u32 = 1 << 14;
    const SYSTEM_ACTION: u32 = 1 << 21;
    const RENDER_WORKER: u32 = 1 << 22;
    const DRM_HOTPLUG: u32 = 1 << 23;
    const WALLPAPER: u32 = 1 << 24;
    const WALLPAPER_DISCOVERY: u32 = 1 << 25;
    const NIGHT_SHIFT_CLOCK: u32 = 1 << 26;

    pub const fn drm(self) -> bool {
        self.0 & Self::DRM != 0
    }

    pub const fn kms_commit_worker(self) -> bool {
        self.0 & Self::KMS_COMMIT_WORKER != 0
    }

    pub const fn render_worker(self) -> bool {
        self.0 & Self::RENDER_WORKER != 0
    }

    pub const fn cursor_io_worker(self) -> bool {
        self.0 & Self::CURSOR_IO_WORKER != 0
    }

    pub const fn keyboard_persistence_worker(self) -> bool {
        self.0 & Self::KEYBOARD_PERSISTENCE_WORKER != 0
    }

    pub const fn output_configuration_persistence_worker(self) -> bool {
        self.0 & Self::OUTPUT_CONFIGURATION_PERSISTENCE_WORKER != 0
    }

    pub const fn controller(self) -> bool {
        self.0 & Self::CONTROLLER != 0
    }

    pub const fn night_shift_clock(self) -> bool {
        self.0 & Self::NIGHT_SHIFT_CLOCK != 0
    }

    pub const fn wallpaper_discovery(self) -> bool {
        self.0 & Self::WALLPAPER_DISCOVERY != 0
    }

    pub const fn wallpaper(self) -> bool {
        self.0 & (Self::WALLPAPER | Self::WALLPAPER_DISCOVERY) != 0
    }

    pub const fn drm_hotplug(self) -> bool {
        self.0 & Self::DRM_HOTPLUG != 0
    }

    pub const fn seat(self) -> bool {
        self.0 & Self::SEAT != 0
    }

    pub const fn wayland_listener(self) -> bool {
        self.0 & Self::WAYLAND_LISTENER != 0
    }

    pub const fn wayland_clients(self) -> bool {
        self.0 & Self::WAYLAND_CLIENTS != 0
    }

    pub const fn input(self) -> bool {
        self.0 & Self::INPUT != 0
    }

    pub const fn timer(self) -> bool {
        self.0 & Self::TIMER != 0
    }

    pub const fn explicit_sync_acquire(self) -> bool {
        self.0 & Self::EXPLICIT_SYNC_ACQUIRE != 0
    }

    pub const fn child_signal(self) -> bool {
        self.0 & Self::CHILD_SIGNAL != 0
    }

    pub const fn output_render_fence(self) -> bool {
        self.0 & Self::OUTPUT_RENDER_FENCE != 0
    }

    pub const fn dmabuf_gpu_release(self) -> bool {
        self.0 & Self::DMABUF_GPU_RELEASE != 0
    }

    pub const fn xwayland_listen(self) -> bool {
        self.0 & Self::XWAYLAND_LISTEN != 0
    }

    pub const fn xwayland_display_ready(self) -> bool {
        self.0 & Self::XWAYLAND_DISPLAY_READY != 0
    }

    pub const fn xwayland_xwm(self) -> bool {
        self.0 & Self::XWAYLAND_XWM != 0
    }

    pub const fn xwayland_stderr(self) -> bool {
        self.0 & Self::XWAYLAND_STDERR != 0
    }

    pub const fn control(self) -> bool {
        self.0 & Self::CONTROL != 0
    }

    pub const fn system_action_transport(self) -> bool {
        self.0 & Self::SYSTEM_ACTION != 0
    }

    #[doc(hidden)]
    pub fn mark_system_action_transport(&mut self) {
        self.0 |= Self::SYSTEM_ACTION;
    }

    pub const fn bits(self) -> u32 {
        self.0
    }

    fn insert(&mut self, source: NativeEventSource) {
        self.0 |= match source {
            NativeEventSource::Drm => Self::DRM,
            NativeEventSource::KmsCommitWorker => Self::KMS_COMMIT_WORKER,
            NativeEventSource::RenderWorker => Self::RENDER_WORKER,
            NativeEventSource::CursorIoWorker => Self::CURSOR_IO_WORKER,
            NativeEventSource::KeyboardPersistenceWorker => Self::KEYBOARD_PERSISTENCE_WORKER,
            NativeEventSource::OutputConfigurationPersistenceWorker => {
                Self::OUTPUT_CONFIGURATION_PERSISTENCE_WORKER
            }
            NativeEventSource::Seat => Self::SEAT,
            NativeEventSource::WaylandListener => Self::WAYLAND_LISTENER,
            NativeEventSource::WaylandClients => Self::WAYLAND_CLIENTS,
            NativeEventSource::Input(_) => Self::INPUT,
            NativeEventSource::ControllerMonitor | NativeEventSource::ControllerDevice(_) => {
                Self::CONTROLLER
            }
            NativeEventSource::DrmHotplug => Self::DRM_HOTPLUG,
            NativeEventSource::Wallpaper => Self::WALLPAPER,
            NativeEventSource::WallpaperDiscovery => Self::WALLPAPER_DISCOVERY,
            NativeEventSource::NightShiftClock => Self::NIGHT_SHIFT_CLOCK,
            NativeEventSource::Timer => Self::TIMER,
            NativeEventSource::ExplicitSyncAcquire => Self::EXPLICIT_SYNC_ACQUIRE,
            NativeEventSource::OutputRenderFence => Self::OUTPUT_RENDER_FENCE,
            NativeEventSource::DmabufGpuRelease => Self::DMABUF_GPU_RELEASE,
            NativeEventSource::ChildSignal => Self::CHILD_SIGNAL,
            NativeEventSource::XwaylandListen => Self::XWAYLAND_LISTEN,
            NativeEventSource::XwaylandDisplayReady => Self::XWAYLAND_DISPLAY_READY,
            NativeEventSource::XwaylandXwm => Self::XWAYLAND_XWM,
            NativeEventSource::XwaylandStderr => Self::XWAYLAND_STDERR,
            NativeEventSource::ControlListener | NativeEventSource::ControlClient => Self::CONTROL,
            NativeEventSource::SystemActionListener | NativeEventSource::SystemActionPeer => {
                Self::SYSTEM_ACTION
            }
            NativeEventSource::RuntimeContinuation => Self::RUNTIME_CONTINUATION,
        };
    }

    pub const fn runtime_continuation(self) -> bool {
        self.0 & Self::RUNTIME_CONTINUATION != 0
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct XwaylandReadyEvent {
    pub token: ReactorToken,
    pub flags: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ControlReadyEvent {
    pub token: ReactorToken,
    pub flags: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SystemActionReadyEvent {
    pub token: ReactorToken,
    pub flags: u32,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SystemActionReadyEvents {
    events: [Option<SystemActionReadyEvent>; 2],
    len: u8,
}

impl SystemActionReadyEvents {
    fn push(&mut self, event: SystemActionReadyEvent) {
        let index = usize::from(self.len);
        if index < self.events.len() {
            self.events[index] = Some(event);
            self.len += 1;
        }
    }

    pub fn iter(&self) -> impl Iterator<Item = &SystemActionReadyEvent> {
        self.events[..usize::from(self.len)].iter().flatten()
    }

    pub const fn is_empty(&self) -> bool {
        self.len == 0
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CursorIoReadyEvent {
    pub token: ReactorToken,
    pub flags: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KeyboardPersistenceReadyEvent {
    pub token: ReactorToken,
    pub flags: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NativeWakeup {
    pub reasons: WakeReasons,
    pub continuation: NativeContinuationReasons,
    pub ready_sources: usize,
    pub blocked_ns: u64,
    pub timer_lateness_ns: Option<u64>,
    pub explicit_sync_acquire_tokens: Vec<ReactorToken>,
    pub dmabuf_gpu_release_tokens: Vec<ReactorToken>,
    pub xwayland_events: Vec<XwaylandReadyEvent>,
    pub control_events: Vec<ControlReadyEvent>,
    pub system_action_events: SystemActionReadyEvents,
    pub cursor_io_events: Vec<CursorIoReadyEvent>,
    pub keyboard_persistence_events: Vec<KeyboardPersistenceReadyEvent>,
    pub controller_monitor_ready: bool,
    pub controller_device_events: Vec<ControllerDeviceReadyEvent>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ControllerDeviceReadyEvent {
    pub device_id: u32,
    pub token: ReactorToken,
    pub flags: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NativeContinuationReason {
    InputBacklog,
    AstreaPublication,
    CommitTimingPlanning,
    XwaylandContinuation,
    ControlTimeout,
    SceneVisualDebt,
    FrameScheduler,
    ControllerBacklog,
    ProcessLaunchBacklog,
    ScreenCaptureBacklog,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct NativeContinuationReasons(u32);

impl NativeContinuationReasons {
    const INPUT_BACKLOG: u32 = 1 << 0;
    const ASTREA_PUBLICATION: u32 = 1 << 1;
    const COMMIT_TIMING_PLANNING: u32 = 1 << 2;
    const XWAYLAND_CONTINUATION: u32 = 1 << 3;
    const CONTROL_TIMEOUT: u32 = 1 << 4;
    const SCENE_VISUAL_DEBT: u32 = 1 << 5;
    const FRAME_SCHEDULER: u32 = 1 << 6;
    const CONTROLLER_BACKLOG: u32 = 1 << 7;
    const PROCESS_LAUNCH_BACKLOG: u32 = 1 << 8;
    const SCREEN_CAPTURE_BACKLOG: u32 = 1 << 9;

    pub const fn contains(self, reason: NativeContinuationReason) -> bool {
        self.0 & reason.bit() != 0
    }

    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }

    pub const fn bits(self) -> u32 {
        self.0
    }

    pub const fn from_bits(bits: u32) -> Self {
        Self(bits)
    }

    pub const fn union(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }

    pub const fn insert(mut self, reason: NativeContinuationReason) -> Self {
        self.0 |= reason.bit();
        self
    }
}

impl NativeContinuationReason {
    const fn bit(self) -> u32 {
        match self {
            Self::InputBacklog => NativeContinuationReasons::INPUT_BACKLOG,
            Self::AstreaPublication => NativeContinuationReasons::ASTREA_PUBLICATION,
            Self::CommitTimingPlanning => NativeContinuationReasons::COMMIT_TIMING_PLANNING,
            Self::XwaylandContinuation => NativeContinuationReasons::XWAYLAND_CONTINUATION,
            Self::ControlTimeout => NativeContinuationReasons::CONTROL_TIMEOUT,
            Self::SceneVisualDebt => NativeContinuationReasons::SCENE_VISUAL_DEBT,
            Self::FrameScheduler => NativeContinuationReasons::FRAME_SCHEDULER,
            Self::ControllerBacklog => NativeContinuationReasons::CONTROLLER_BACKLOG,
            Self::ProcessLaunchBacklog => NativeContinuationReasons::PROCESS_LAUNCH_BACKLOG,
            Self::ScreenCaptureBacklog => NativeContinuationReasons::SCREEN_CAPTURE_BACKLOG,
        }
    }
}

#[derive(Debug)]
struct Registration {
    fd: RawFd,
    source: NativeEventSource,
    identity_fd: OwnedFd,
}

#[derive(Debug)]
struct RegistrationSlot {
    generation: u32,
    registration: Option<Registration>,
}

#[derive(Debug)]
pub struct NativeEventLoop {
    epoll: OwnedFd,
    timer: OwnedFd,
    continuation: OwnedFd,
    registrations: Vec<RegistrationSlot>,
    free_registration_slots: Vec<usize>,
    events: Vec<libc::epoll_event>,
    armed_deadline_ns: Option<u64>,
    instant_clock_anchor: (std::time::Instant, u64),
    timer_settime_calls: u64,
    timer_unchanged_skips: u64,
    fired_deadline_ns: Option<u64>,
    continuation_reasons: NativeContinuationReasons,
    continuation_signaled: bool,
    continuation_requests: u64,
    continuation_coalesced: u64,
    continuation_wakes: u64,
    benign_unregistration_count: u64,
    stale_unregistration_count: u64,
}

impl NativeEventLoop {
    pub fn new() -> io::Result<Self> {
        // Linux Instant and timerfd both use CLOCK_MONOTONIC. Capture a
        // single bracketed mapping instead of re-estimating it every wake.
        let before = monotonic_now_ns()?;
        let instant = std::time::Instant::now();
        let after = monotonic_now_ns()?;
        let instant_clock_anchor = (instant, before + (after - before) / 2);
        let epoll_fd = unsafe { libc::epoll_create1(libc::EPOLL_CLOEXEC) };
        if epoll_fd < 0 {
            return Err(io::Error::last_os_error());
        }
        let timer_fd = unsafe {
            libc::timerfd_create(
                libc::CLOCK_MONOTONIC,
                libc::TFD_CLOEXEC | libc::TFD_NONBLOCK,
            )
        };
        if timer_fd < 0 {
            let error = io::Error::last_os_error();
            unsafe { libc::close(epoll_fd) };
            return Err(error);
        }
        let continuation_fd = unsafe { libc::eventfd(0, libc::EFD_CLOEXEC | libc::EFD_NONBLOCK) };
        if continuation_fd < 0 {
            let error = io::Error::last_os_error();
            unsafe {
                libc::close(epoll_fd);
                libc::close(timer_fd);
            }
            return Err(error);
        }

        let mut event_loop = Self {
            epoll: unsafe { OwnedFd::from_raw_fd(epoll_fd) },
            timer: unsafe { OwnedFd::from_raw_fd(timer_fd) },
            continuation: unsafe { OwnedFd::from_raw_fd(continuation_fd) },
            registrations: Vec::new(),
            free_registration_slots: Vec::new(),
            events: vec![libc::epoll_event { events: 0, u64: 0 }; MAX_READY_EVENTS],
            armed_deadline_ns: None,
            instant_clock_anchor,
            timer_settime_calls: 0,
            timer_unchanged_skips: 0,
            fired_deadline_ns: None,
            continuation_reasons: NativeContinuationReasons::default(),
            continuation_signaled: false,
            continuation_requests: 0,
            continuation_coalesced: 0,
            continuation_wakes: 0,
            benign_unregistration_count: 0,
            stale_unregistration_count: 0,
        };
        event_loop.register_raw(timer_fd, NativeEventSource::Timer)?;
        event_loop.register_raw(continuation_fd, NativeEventSource::RuntimeContinuation)?;
        Ok(event_loop)
    }

    pub fn register(&mut self, fd: RawFd, source: NativeEventSource) -> io::Result<ReactorToken> {
        if matches!(
            source,
            NativeEventSource::Timer | NativeEventSource::RuntimeContinuation
        ) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "the timer and continuation sources are owned by the event loop",
            ));
        }
        self.register_raw(fd, source)
    }

    pub fn unregister(&mut self, token: ReactorToken) -> io::Result<bool> {
        let Some((slot_index, generation)) = token.decode() else {
            self.stale_unregistration_count = self.stale_unregistration_count.saturating_add(1);
            return Ok(false);
        };
        let Some(slot) = self.registrations.get(slot_index) else {
            self.stale_unregistration_count = self.stale_unregistration_count.saturating_add(1);
            return Ok(false);
        };
        if slot.generation != generation {
            self.stale_unregistration_count = self.stale_unregistration_count.saturating_add(1);
            return Ok(false);
        }
        let Some(registration) = slot.registration.as_ref() else {
            self.stale_unregistration_count = self.stale_unregistration_count.saturating_add(1);
            return Ok(false);
        };
        match same_open_file(registration.fd, registration.identity_fd.as_raw_fd()) {
            Ok(true) => {
                // Some anonymous kernel objects intentionally share the
                // fstat tuple.  A best-effort kcmp result is diagnostic only;
                // teardown still uses the owned identity descriptor below.
                if diagnostic_same_open_file(registration.fd, registration.identity_fd.as_raw_fd())
                    == Some(false)
                {
                    self.stale_unregistration_count =
                        self.stale_unregistration_count.saturating_add(1);
                }
            }
            Ok(false) => {
                self.stale_unregistration_count = self.stale_unregistration_count.saturating_add(1);
                // The numeric descriptor may already name a replacement
                // open file.  Delete using the stable duplicate so the old
                // epoll entry is retired without touching that replacement.
                let _ = unsafe {
                    libc::epoll_ctl(
                        self.epoll.as_raw_fd(),
                        libc::EPOLL_CTL_DEL,
                        registration.identity_fd.as_raw_fd(),
                        std::ptr::null_mut(),
                    )
                };
                self.retire_registration_slot(slot_index);
                return Ok(true);
            }
            Err(error) if error.raw_os_error() == Some(libc::EBADF) => {
                if is_xwayland_source(registration.source)
                    || is_optional_controller_source(registration.source)
                {
                    self.benign_unregistration_count =
                        self.benign_unregistration_count.saturating_add(1);
                    let _ = unsafe {
                        libc::epoll_ctl(
                            self.epoll.as_raw_fd(),
                            libc::EPOLL_CTL_DEL,
                            registration.identity_fd.as_raw_fd(),
                            std::ptr::null_mut(),
                        )
                    };
                    self.retire_registration_slot(slot_index);
                    return Ok(true);
                }
                return Err(error);
            }
            Err(error) => return Err(error),
        }
        let result = unsafe {
            libc::epoll_ctl(
                self.epoll.as_raw_fd(),
                libc::EPOLL_CTL_DEL,
                registration.identity_fd.as_raw_fd(),
                std::ptr::null_mut(),
            )
        };
        if result < 0 {
            let error = io::Error::last_os_error();
            if (is_xwayland_source(registration.source)
                || is_optional_controller_source(registration.source))
                && matches!(error.raw_os_error(), Some(libc::EBADF | libc::ENOENT))
            {
                self.benign_unregistration_count =
                    self.benign_unregistration_count.saturating_add(1);
                self.retire_registration_slot(slot_index);
                return Ok(true);
            }
            return Err(error);
        }
        self.retire_registration_slot(slot_index);
        Ok(true)
    }

    pub fn benign_unregistration_count(&self) -> u64 {
        self.benign_unregistration_count
    }

    pub fn stale_unregistration_count(&self) -> u64 {
        self.stale_unregistration_count
    }

    fn retire_registration_slot(&mut self, slot_index: usize) {
        let slot = &mut self.registrations[slot_index];
        slot.registration = None;
        if slot.generation != u32::MAX {
            slot.generation += 1;
            self.free_registration_slots.push(slot_index);
        }
    }

    #[doc(hidden)]
    pub fn source_for_token(&self, token: ReactorToken) -> Option<NativeEventSource> {
        let (slot_index, generation) = token.decode()?;
        let slot = self.registrations.get(slot_index)?;
        (slot.generation == generation).then_some(slot.registration.as_ref()?.source)
    }

    /// Stable conversion for a Linux monotonic Instant over this reactor's
    /// lifetime. Preserve the exact identity of past as well as future dates.
    pub fn instant_deadline_ns(&self, deadline: std::time::Instant) -> u64 {
        let (anchor, ns) = self.instant_clock_anchor;
        let converted = if deadline >= anchor {
            ns.saturating_add(
                u64::try_from(deadline.duration_since(anchor).as_nanos()).unwrap_or(u64::MAX),
            )
        } else {
            ns.saturating_sub(
                u64::try_from(anchor.duration_since(deadline).as_nanos()).unwrap_or(u64::MAX),
            )
        };
        // Zero disarms timerfd; a deadline must never become a disarm.
        converted.max(1)
    }

    pub const fn timer_settime_calls(&self) -> u64 {
        self.timer_settime_calls
    }
    pub const fn timer_unchanged_skips(&self) -> u64 {
        self.timer_unchanged_skips
    }

    pub fn arm_deadline(&mut self, deadline_ns: Option<u64>) -> io::Result<()> {
        let deadline_ns = deadline_ns.map(|ns| ns.max(1));
        // wait() clears the cached identity after consuming an expiration.
        // Do not reset an already armed timer (including an unread expiration).
        if self.armed_deadline_ns == deadline_ns {
            self.timer_unchanged_skips = self.timer_unchanged_skips.saturating_add(1);
            return Ok(());
        }
        let value = deadline_ns.unwrap_or(0);
        let timer_spec = libc::itimerspec {
            it_interval: libc::timespec {
                tv_sec: 0,
                tv_nsec: 0,
            },
            it_value: libc::timespec {
                tv_sec: (value / 1_000_000_000) as libc::time_t,
                tv_nsec: (value % 1_000_000_000) as libc::c_long,
            },
        };
        self.timer_settime_calls = self.timer_settime_calls.saturating_add(1);
        let result = unsafe {
            libc::timerfd_settime(
                self.timer.as_raw_fd(),
                libc::TFD_TIMER_ABSTIME,
                &timer_spec,
                std::ptr::null_mut(),
            )
        };
        if result < 0 {
            return Err(io::Error::last_os_error());
        }
        self.armed_deadline_ns = deadline_ns;
        Ok(())
    }

    pub fn request_continuation(&mut self, reason: NativeContinuationReason) -> io::Result<()> {
        self.continuation_reasons = self.continuation_reasons.insert(reason);
        self.continuation_requests = self.continuation_requests.saturating_add(1);
        if self.continuation_signaled {
            self.continuation_coalesced = self.continuation_coalesced.saturating_add(1);
            return Ok(());
        }
        let value = 1u64;
        let written = unsafe {
            libc::write(
                self.continuation.as_raw_fd(),
                (&value as *const u64).cast(),
                std::mem::size_of::<u64>(),
            )
        };
        if written == std::mem::size_of::<u64>() as isize {
            self.continuation_signaled = true;
            return Ok(());
        }
        let error = io::Error::last_os_error();
        if error.kind() == io::ErrorKind::WouldBlock {
            self.continuation_signaled = true;
            self.continuation_coalesced = self.continuation_coalesced.saturating_add(1);
            Ok(())
        } else if written < 0 {
            Err(error)
        } else {
            Err(io::Error::other(
                "short write to native continuation eventfd",
            ))
        }
    }

    pub const fn armed_deadline_ns(&self) -> Option<u64> {
        self.armed_deadline_ns
    }

    pub const fn fired_deadline_ns(&self) -> Option<u64> {
        self.fired_deadline_ns
    }

    pub fn take_fired_deadline_ns(&mut self) -> Option<u64> {
        self.fired_deadline_ns.take()
    }

    pub const fn continuation_requests(&self) -> u64 {
        self.continuation_requests
    }

    pub const fn continuation_coalesced(&self) -> u64 {
        self.continuation_coalesced
    }

    pub const fn continuation_wakes(&self) -> u64 {
        self.continuation_wakes
    }

    pub fn wait(&mut self) -> io::Result<NativeWakeup> {
        let wait_started_ns = monotonic_now_ns()?;
        let ready = retry_interrupted(|| {
            let result = unsafe {
                libc::epoll_wait(
                    self.epoll.as_raw_fd(),
                    self.events.as_mut_ptr(),
                    self.events.len() as libc::c_int,
                    -1,
                )
            };
            if result < 0 {
                Err(io::Error::last_os_error())
            } else {
                Ok(result as usize)
            }
        })?;
        let observed_ns = monotonic_now_ns()?;
        let mut reasons = WakeReasons::default();
        let mut explicit_sync_acquire_tokens = Vec::new();
        let mut dmabuf_gpu_release_tokens = Vec::new();
        let mut xwayland_events = Vec::new();
        let mut control_events = Vec::new();
        let mut system_action_events = SystemActionReadyEvents::default();
        let mut cursor_io_events = Vec::new();
        let mut keyboard_persistence_events = Vec::new();
        let mut controller_monitor_ready = false;
        let mut controller_device_events = Vec::new();

        for index in 0..ready {
            let event = self.events[index];
            let event_flags = event.events;
            let token = ReactorToken::from_raw(event.u64);
            let Some((registration_index, generation)) = token.decode() else {
                continue;
            };
            let Some(slot) = self.registrations.get(registration_index) else {
                continue;
            };
            if slot.generation != generation {
                continue;
            }
            let Some(registration) = slot.registration.as_ref() else {
                continue;
            };
            let registration_source = registration.source;
            let registration_fd = registration.fd;
            let error_events =
                libc::EPOLLERR as u32 | libc::EPOLLHUP as u32 | libc::EPOLLRDHUP as u32;
            if event_flags & error_events != 0 {
                // A netlink receive-buffer overrun raises EPOLLERR. The runtime
                // drains the socket and rescans connectors, so the overrun is
                // a hotplug wake rather than a fatal reactor error.
                if matches!(
                    registration_source,
                    NativeEventSource::DrmHotplug
                        | NativeEventSource::Wallpaper
                        | NativeEventSource::WallpaperDiscovery
                        | NativeEventSource::NightShiftClock
                ) {
                    reasons.insert(registration_source);
                    continue;
                }
                if is_optional_controller_source(registration_source) {
                    reasons.insert(registration_source);
                    match registration_source {
                        NativeEventSource::ControllerMonitor => controller_monitor_ready = true,
                        NativeEventSource::ControllerDevice(device_id) => {
                            controller_device_events.push(ControllerDeviceReadyEvent {
                                device_id,
                                token,
                                flags: event_flags,
                            });
                        }
                        _ => unreachable!("only controller sources are optional here"),
                    }
                    continue;
                }
                if is_xwayland_source(registration_source)
                    || is_control_source(registration_source)
                    || is_system_action_source(registration_source)
                    || registration_source == NativeEventSource::CursorIoWorker
                    || registration_source == NativeEventSource::KeyboardPersistenceWorker
                    || registration_source
                        == NativeEventSource::OutputConfigurationPersistenceWorker
                    || registration_source == NativeEventSource::DmabufGpuRelease
                {
                    reasons.insert(registration_source);
                    if is_xwayland_source(registration_source) {
                        xwayland_events.push(XwaylandReadyEvent {
                            token,
                            flags: event_flags,
                        });
                    } else if registration_source == NativeEventSource::CursorIoWorker {
                        cursor_io_events.push(CursorIoReadyEvent {
                            token,
                            flags: event_flags,
                        });
                    } else if registration_source == NativeEventSource::KeyboardPersistenceWorker {
                        keyboard_persistence_events.push(KeyboardPersistenceReadyEvent {
                            token,
                            flags: event_flags,
                        });
                    } else if registration_source
                        == NativeEventSource::OutputConfigurationPersistenceWorker
                    {
                        // The output persistence worker has one bounded job
                        // and is serviced from the dedicated wake reason.
                    } else if registration_source == NativeEventSource::DmabufGpuRelease {
                        dmabuf_gpu_release_tokens.push(token);
                    } else if is_system_action_source(registration_source) {
                        system_action_events.push(SystemActionReadyEvent {
                            token,
                            flags: event_flags,
                        });
                    } else {
                        control_events.push(ControlReadyEvent {
                            token,
                            flags: event_flags,
                        });
                    }
                    continue;
                }
                let _ = self.unregister(token);
                return Err(io::Error::other(format!(
                    "native event source {:?} fd {} reported readiness error 0x{:x}",
                    registration_source, registration_fd, event_flags
                )));
            }
            if event_flags & (libc::EPOLLIN | libc::EPOLLOUT) as u32 != 0 {
                reasons.insert(registration_source);
                match registration_source {
                    NativeEventSource::ControllerMonitor => controller_monitor_ready = true,
                    NativeEventSource::ControllerDevice(device_id) => {
                        controller_device_events.push(ControllerDeviceReadyEvent {
                            device_id,
                            token,
                            flags: event_flags,
                        });
                    }
                    NativeEventSource::ExplicitSyncAcquire => {
                        explicit_sync_acquire_tokens.push(token);
                    }
                    NativeEventSource::DmabufGpuRelease => {
                        dmabuf_gpu_release_tokens.push(token);
                    }
                    NativeEventSource::XwaylandListen
                    | NativeEventSource::XwaylandDisplayReady
                    | NativeEventSource::XwaylandXwm
                    | NativeEventSource::XwaylandStderr => {
                        xwayland_events.push(XwaylandReadyEvent {
                            token,
                            flags: event_flags,
                        });
                    }
                    NativeEventSource::ControlListener | NativeEventSource::ControlClient => {
                        control_events.push(ControlReadyEvent {
                            token,
                            flags: event_flags,
                        });
                    }
                    NativeEventSource::SystemActionListener
                    | NativeEventSource::SystemActionPeer => {
                        system_action_events.push(SystemActionReadyEvent {
                            token,
                            flags: event_flags,
                        });
                    }
                    NativeEventSource::CursorIoWorker => {
                        cursor_io_events.push(CursorIoReadyEvent {
                            token,
                            flags: event_flags,
                        });
                    }
                    NativeEventSource::KeyboardPersistenceWorker => {
                        keyboard_persistence_events.push(KeyboardPersistenceReadyEvent {
                            token,
                            flags: event_flags,
                        });
                    }
                    NativeEventSource::OutputConfigurationPersistenceWorker => {}
                    _ => {}
                }
            }
        }

        let continuation = if reasons.runtime_continuation() {
            self.drain_continuation()?
        } else {
            NativeContinuationReasons::default()
        };
        let fired_deadline_ns = self.armed_deadline_ns;
        if reasons.timer() {
            self.drain_timer()?;
            self.armed_deadline_ns = None;
            self.fired_deadline_ns = fired_deadline_ns;
        } else {
            self.fired_deadline_ns = None;
        }
        let timer_lateness_ns = reasons
            .timer()
            .then(|| fired_deadline_ns.map(|deadline| observed_ns.saturating_sub(deadline)))
            .flatten();
        Ok(NativeWakeup {
            reasons,
            continuation,
            ready_sources: ready,
            blocked_ns: observed_ns.saturating_sub(wait_started_ns),
            timer_lateness_ns,
            explicit_sync_acquire_tokens,
            dmabuf_gpu_release_tokens,
            xwayland_events,
            control_events,
            system_action_events,
            cursor_io_events,
            keyboard_persistence_events,
            controller_monitor_ready,
            controller_device_events,
        })
    }

    fn register_raw(&mut self, fd: RawFd, source: NativeEventSource) -> io::Result<ReactorToken> {
        self.register_raw_with_events(
            fd,
            source,
            (libc::EPOLLIN | libc::EPOLLERR | libc::EPOLLHUP | libc::EPOLLRDHUP) as u32,
        )
    }

    pub fn register_with_events(
        &mut self,
        fd: RawFd,
        source: NativeEventSource,
        events: u32,
    ) -> io::Result<ReactorToken> {
        if matches!(
            source,
            NativeEventSource::Timer | NativeEventSource::RuntimeContinuation
        ) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "the timer and continuation sources are owned by the event loop",
            ));
        }
        self.register_raw_with_events(fd, source, events)
    }

    fn register_raw_with_events(
        &mut self,
        fd: RawFd,
        source: NativeEventSource,
        events: u32,
    ) -> io::Result<ReactorToken> {
        if fd < 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("cannot register invalid fd {fd}"),
            ));
        }
        let (slot_index, generation, reusing_slot) =
            if let Some(slot_index) = self.free_registration_slots.last().copied() {
                (slot_index, self.registrations[slot_index].generation, true)
            } else {
                (self.registrations.len(), 1, false)
            };
        let token = ReactorToken::new(slot_index, generation)?;
        let mut event = libc::epoll_event {
            events,
            u64: token.raw(),
        };
        let identity_fd = duplicate_fd(fd)?;
        let result = unsafe {
            libc::epoll_ctl(
                self.epoll.as_raw_fd(),
                libc::EPOLL_CTL_ADD,
                identity_fd.as_raw_fd(),
                &mut event,
            )
        };
        if result < 0 {
            return Err(io::Error::last_os_error());
        }
        let registration = Registration {
            fd,
            source,
            identity_fd,
        };
        if reusing_slot {
            self.free_registration_slots.pop();
            self.registrations[slot_index].registration = Some(registration);
        } else {
            self.registrations.push(RegistrationSlot {
                generation,
                registration: Some(registration),
            });
        }
        Ok(token)
    }

    pub fn modify(&mut self, token: ReactorToken, events: u32) -> io::Result<bool> {
        let Some((slot_index, generation)) = token.decode() else {
            self.stale_unregistration_count = self.stale_unregistration_count.saturating_add(1);
            return Ok(false);
        };
        let Some(slot) = self.registrations.get_mut(slot_index) else {
            self.stale_unregistration_count = self.stale_unregistration_count.saturating_add(1);
            return Ok(false);
        };
        if slot.generation != generation {
            self.stale_unregistration_count = self.stale_unregistration_count.saturating_add(1);
            return Ok(false);
        }
        let Some(registration) = slot.registration.as_ref() else {
            self.stale_unregistration_count = self.stale_unregistration_count.saturating_add(1);
            return Ok(false);
        };
        let mut event = libc::epoll_event {
            events,
            u64: token.raw(),
        };
        // SAFETY: the registration owns a valid descriptor and the event is
        // initialized for this token.
        let result = unsafe {
            libc::epoll_ctl(
                self.epoll.as_raw_fd(),
                libc::EPOLL_CTL_MOD,
                registration.identity_fd.as_raw_fd(),
                &mut event,
            )
        };
        if result < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(true)
    }

    fn drain_timer(&self) -> io::Result<()> {
        let mut expirations = 0u64;
        let read = unsafe {
            libc::read(
                self.timer.as_raw_fd(),
                (&mut expirations as *mut u64).cast(),
                std::mem::size_of::<u64>(),
            )
        };
        if read < 0 {
            let error = io::Error::last_os_error();
            if error.kind() != io::ErrorKind::WouldBlock {
                return Err(error);
            }
        }
        Ok(())
    }

    fn drain_continuation(&mut self) -> io::Result<NativeContinuationReasons> {
        let mut units = 0u64;
        let read = unsafe {
            libc::read(
                self.continuation.as_raw_fd(),
                (&mut units as *mut u64).cast(),
                std::mem::size_of::<u64>(),
            )
        };
        if read < 0 {
            let error = io::Error::last_os_error();
            if error.kind() != io::ErrorKind::WouldBlock {
                return Err(error);
            }
        }
        self.continuation_signaled = false;
        self.continuation_wakes = self.continuation_wakes.saturating_add(1);
        Ok(std::mem::take(&mut self.continuation_reasons))
    }
}

impl Drop for NativeEventLoop {
    fn drop(&mut self) {
        for registration in self
            .registrations
            .iter()
            .filter_map(|slot| slot.registration.as_ref())
        {
            unsafe {
                libc::epoll_ctl(
                    self.epoll.as_raw_fd(),
                    libc::EPOLL_CTL_DEL,
                    registration.fd,
                    std::ptr::null_mut(),
                );
            }
        }
    }
}

pub fn monotonic_now_ns() -> io::Result<u64> {
    let mut time = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    if unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut time) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok((time.tv_sec as u64)
        .saturating_mul(1_000_000_000)
        .saturating_add(time.tv_nsec as u64))
}

fn is_xwayland_source(source: NativeEventSource) -> bool {
    matches!(
        source,
        NativeEventSource::XwaylandListen
            | NativeEventSource::XwaylandDisplayReady
            | NativeEventSource::XwaylandXwm
            | NativeEventSource::XwaylandStderr
    )
}

fn is_optional_controller_source(source: NativeEventSource) -> bool {
    matches!(
        source,
        NativeEventSource::ControllerMonitor | NativeEventSource::ControllerDevice(_)
    )
}

fn is_control_source(source: NativeEventSource) -> bool {
    matches!(
        source,
        NativeEventSource::ControlListener | NativeEventSource::ControlClient
    )
}

fn is_system_action_source(source: NativeEventSource) -> bool {
    matches!(
        source,
        NativeEventSource::SystemActionListener | NativeEventSource::SystemActionPeer
    )
}

fn duplicate_fd(fd: RawFd) -> io::Result<OwnedFd> {
    let duplicate = unsafe { libc::fcntl(fd, libc::F_DUPFD_CLOEXEC, 100) };
    if duplicate < 0 {
        Err(io::Error::last_os_error())
    } else {
        // SAFETY: `F_DUPFD_CLOEXEC` returned a new owned descriptor.
        Ok(unsafe { OwnedFd::from_raw_fd(duplicate) })
    }
}

fn same_open_file(fd: RawFd, identity_fd: RawFd) -> io::Result<bool> {
    let mut first = unsafe { std::mem::zeroed::<libc::stat>() };
    let mut second = unsafe { std::mem::zeroed::<libc::stat>() };
    // SAFETY: both descriptors are borrowed for the duration of the identity
    // check and point to caller-owned open files.
    let first_result = unsafe { libc::fstat(fd, &mut first) };
    let second_result = unsafe { libc::fstat(identity_fd, &mut second) };
    if first_result < 0 {
        return Err(io::Error::last_os_error());
    }
    if second_result < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(first.st_dev == second.st_dev
        && first.st_ino == second.st_ino
        && first.st_mode == second.st_mode
        && first.st_rdev == second.st_rdev)
}

fn diagnostic_same_open_file(fd: RawFd, identity_fd: RawFd) -> Option<bool> {
    // SAFETY: kcmp only compares descriptors owned by this process.  Its
    // result is diagnostic and never gates registration retirement.
    let result = unsafe {
        libc::syscall(
            libc::SYS_kcmp,
            libc::getpid(),
            libc::getpid(),
            0,
            fd,
            identity_fd,
        )
    };
    if result < 0 { None } else { Some(result == 0) }
}

fn retry_interrupted<T>(mut operation: impl FnMut() -> io::Result<T>) -> io::Result<T> {
    loop {
        match operation() {
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            result => return result,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::os::fd::AsRawFd;

    use crate::native::scheduler::{NativeFrameScheduler, SchedulerDecision};

    use super::*;

    fn event_fd() -> OwnedFd {
        let fd = unsafe { libc::eventfd(0, libc::EFD_CLOEXEC | libc::EFD_NONBLOCK) };
        assert!(fd >= 0);
        unsafe { OwnedFd::from_raw_fd(fd) }
    }

    fn signal(fd: RawFd) {
        let value = 1u64;
        let written = unsafe {
            libc::write(
                fd,
                (&value as *const u64).cast(),
                std::mem::size_of::<u64>(),
            )
        };
        assert_eq!(written as usize, std::mem::size_of::<u64>());
    }

    fn bounded_global_batch_contains_input(sources: &[NativeEventSource]) -> bool {
        sources
            .iter()
            .take(MAX_READY_EVENTS)
            .any(|source| matches!(source, NativeEventSource::Input(_)))
    }

    #[test]
    fn bounded_global_batch_cannot_answer_targeted_input_readiness() {
        // Linux epoll may return a bounded prefix of a larger ready set and
        // round-robin omitted registrations on the next wait.  This is a
        // proof of insufficiency for a semantic input query, not a readiness
        // ordering assertion about one particular kernel run.
        let mut sources = vec![NativeEventSource::Drm; MAX_READY_EVENTS];
        sources.push(NativeEventSource::Input(0));

        assert!(!bounded_global_batch_contains_input(&sources));
        assert!(
            sources
                .iter()
                .any(|source| matches!(source, NativeEventSource::Input(_)))
        );
    }

    #[test]
    fn input_readiness_wakes_before_future_refresh_deadline() {
        let input = event_fd();
        let mut event_loop = NativeEventLoop::new().unwrap();
        event_loop
            .register(input.as_raw_fd(), NativeEventSource::Input(0))
            .unwrap();
        event_loop
            .arm_deadline(Some(monotonic_now_ns().unwrap() + 1_000_000_000))
            .unwrap();

        signal(input.as_raw_fd());
        let wakeup = event_loop.wait().unwrap();

        assert!(wakeup.reasons.input());
        assert!(!wakeup.reasons.timer());
    }

    #[test]
    fn controller_monitor_and_device_wakes_have_dedicated_readiness() {
        let monitor = event_fd();
        let device = event_fd();
        let mut event_loop = NativeEventLoop::new().unwrap();
        let token = event_loop
            .register(monitor.as_raw_fd(), NativeEventSource::ControllerMonitor)
            .unwrap();
        let device_token = event_loop
            .register(device.as_raw_fd(), NativeEventSource::ControllerDevice(41))
            .unwrap();

        signal(monitor.as_raw_fd());
        signal(device.as_raw_fd());
        let wakeup = event_loop.wait().unwrap();

        assert!(wakeup.reasons.controller());
        assert!(wakeup.controller_monitor_ready);
        assert_eq!(wakeup.controller_device_events.len(), 1);
        assert_eq!(wakeup.controller_device_events[0].device_id, 41);
        assert_eq!(wakeup.controller_device_events[0].token, device_token);
        assert_eq!(
            event_loop.source_for_token(token),
            Some(NativeEventSource::ControllerMonitor)
        );
    }

    #[test]
    fn controller_device_hup_is_optional_and_token_can_be_retired() {
        let mut pipe = [0; 2];
        assert_eq!(
            unsafe { libc::pipe2(pipe.as_mut_ptr(), libc::O_CLOEXEC | libc::O_NONBLOCK) },
            0
        );
        let read = unsafe { OwnedFd::from_raw_fd(pipe[0]) };
        let write = unsafe { OwnedFd::from_raw_fd(pipe[1]) };
        let mut event_loop = NativeEventLoop::new().unwrap();
        let token = event_loop
            .register(read.as_raw_fd(), NativeEventSource::ControllerDevice(73))
            .unwrap();
        drop(write);

        let wakeup = event_loop.wait().unwrap();

        assert!(wakeup.reasons.controller());
        assert_eq!(wakeup.controller_device_events[0].device_id, 73);
        assert_ne!(
            wakeup.controller_device_events[0].flags & libc::EPOLLHUP as u32,
            0
        );
        assert!(event_loop.unregister(token).unwrap());
        event_loop
            .arm_deadline(Some(monotonic_now_ns().unwrap()))
            .unwrap();
        let next = event_loop.wait().unwrap();
        assert!(next.reasons.timer());
        assert!(!next.reasons.controller());
    }

    #[test]
    fn controller_registration_slot_reuse_keeps_a_new_generation() {
        let first = event_fd();
        let second = event_fd();
        let mut event_loop = NativeEventLoop::new().unwrap();
        let old_token = event_loop
            .register(first.as_raw_fd(), NativeEventSource::ControllerDevice(1))
            .unwrap();
        assert!(event_loop.unregister(old_token).unwrap());
        let new_token = event_loop
            .register(second.as_raw_fd(), NativeEventSource::ControllerDevice(2))
            .unwrap();

        signal(second.as_raw_fd());
        let wakeup = event_loop.wait().unwrap();

        assert_ne!(old_token, new_token);
        assert_eq!(event_loop.source_for_token(old_token), None);
        assert_eq!(wakeup.controller_device_events.len(), 1);
        assert_eq!(wakeup.controller_device_events[0].device_id, 2);
        assert_eq!(wakeup.controller_device_events[0].token, new_token);
    }

    #[test]
    fn kms_worker_eventfd_sets_dedicated_wakeup_reason() {
        let worker = event_fd();
        let mut event_loop = NativeEventLoop::new().unwrap();
        let token = event_loop
            .register(worker.as_raw_fd(), NativeEventSource::KmsCommitWorker)
            .unwrap();
        assert_eq!(
            event_loop.source_for_token(token),
            Some(NativeEventSource::KmsCommitWorker)
        );

        signal(worker.as_raw_fd());
        let wakeup = event_loop.wait().unwrap();

        assert!(wakeup.reasons.kms_commit_worker());
        assert!(!wakeup.reasons.drm());
    }

    #[test]
    fn render_worker_eventfd_sets_dedicated_wakeup_reason() {
        let worker = event_fd();
        let mut event_loop = NativeEventLoop::new().unwrap();
        let token = event_loop
            .register(worker.as_raw_fd(), NativeEventSource::RenderWorker)
            .unwrap();
        assert_eq!(
            event_loop.source_for_token(token),
            Some(NativeEventSource::RenderWorker)
        );

        signal(worker.as_raw_fd());
        let wakeup = event_loop.wait().unwrap();

        assert!(wakeup.reasons.render_worker());
        assert!(!wakeup.reasons.drm());
        assert!(!wakeup.reasons.kms_commit_worker());
    }

    #[test]
    fn wallpaper_socket_readability_and_disconnect_are_nonfatal() {
        use std::io::{Read, Write};
        use std::os::unix::net::UnixStream;
        let (mut receiver, mut sender) = UnixStream::pair().unwrap();
        receiver.set_nonblocking(true).unwrap();
        let mut event_loop = NativeEventLoop::new().unwrap();
        let token = event_loop
            .register_with_events(
                receiver.as_raw_fd(),
                NativeEventSource::Wallpaper,
                (libc::EPOLLIN | libc::EPOLLRDHUP | libc::EPOLLET) as u32,
            )
            .unwrap();
        sender.write_all(b"x").unwrap();
        assert!(event_loop.wait().unwrap().reasons.wallpaper());
        let mut byte = [0];
        receiver.read_exact(&mut byte).unwrap();
        assert_eq!(byte, [b'x']);
        drop(sender);
        assert!(event_loop.wait().unwrap().reasons.wallpaper());
        assert!(event_loop.unregister(token).unwrap());
    }

    #[test]
    fn cursor_worker_readiness_is_dedicated_and_never_a_control_event() {
        let worker = event_fd();
        let mut event_loop = NativeEventLoop::new().unwrap();
        let token = event_loop
            .register(worker.as_raw_fd(), NativeEventSource::CursorIoWorker)
            .unwrap();

        signal(worker.as_raw_fd());
        let wakeup = event_loop.wait().unwrap();

        assert!(wakeup.reasons.cursor_io_worker());
        assert!(wakeup.control_events.is_empty());
        assert_eq!(wakeup.cursor_io_events.len(), 1);
        assert_eq!(wakeup.cursor_io_events[0].token, token);
        assert_ne!(wakeup.cursor_io_events[0].flags & libc::EPOLLIN as u32, 0);
    }

    #[test]
    fn cursor_worker_terminal_readiness_is_not_fatal_or_a_control_event() {
        let mut pipe = [0; 2];
        assert_eq!(
            unsafe {
                // SAFETY: `pipe` points to two writable integer slots and the
                // requested flags are valid for `pipe2`.
                libc::pipe2(pipe.as_mut_ptr(), libc::O_CLOEXEC | libc::O_NONBLOCK)
            },
            0
        );
        let read = unsafe {
            // SAFETY: `pipe[0]` is the owned read end returned by `pipe2`.
            OwnedFd::from_raw_fd(pipe[0])
        };
        let write = unsafe {
            // SAFETY: `pipe[1]` is the owned write end returned by `pipe2`.
            OwnedFd::from_raw_fd(pipe[1])
        };
        let mut event_loop = NativeEventLoop::new().unwrap();
        let token = event_loop
            .register(read.as_raw_fd(), NativeEventSource::CursorIoWorker)
            .unwrap();
        drop(write);

        let wakeup = event_loop.wait().unwrap();

        assert!(wakeup.reasons.cursor_io_worker());
        assert!(wakeup.control_events.is_empty());
        assert_eq!(wakeup.cursor_io_events[0].token, token);
        assert_ne!(wakeup.cursor_io_events[0].flags & libc::EPOLLHUP as u32, 0);
    }

    #[test]
    fn stale_cursor_worker_token_is_ignored_without_control_diagnostics() {
        let worker = event_fd();
        let mut event_loop = NativeEventLoop::new().unwrap();
        let token = event_loop
            .register(worker.as_raw_fd(), NativeEventSource::CursorIoWorker)
            .unwrap();
        assert!(event_loop.unregister(token).unwrap());
        signal(worker.as_raw_fd());
        event_loop
            .arm_deadline(Some(monotonic_now_ns().unwrap()))
            .unwrap();

        let wakeup = event_loop.wait().unwrap();

        assert!(wakeup.reasons.timer());
        assert!(!wakeup.reasons.cursor_io_worker());
        assert!(wakeup.cursor_io_events.is_empty());
        assert!(wakeup.control_events.is_empty());
    }

    #[test]
    fn terminal_cursor_worker_readiness_can_be_unregistered_without_a_busy_loop() {
        let mut pipe = [0; 2];
        assert_eq!(
            unsafe {
                // SAFETY: `pipe` points to two writable integer slots and the
                // requested flags are valid for `pipe2`.
                libc::pipe2(pipe.as_mut_ptr(), libc::O_CLOEXEC | libc::O_NONBLOCK)
            },
            0
        );
        let read = unsafe {
            // SAFETY: `pipe[0]` is the owned read end returned by `pipe2`.
            OwnedFd::from_raw_fd(pipe[0])
        };
        let write = unsafe {
            // SAFETY: `pipe[1]` is the owned write end returned by `pipe2`.
            OwnedFd::from_raw_fd(pipe[1])
        };
        let mut event_loop = NativeEventLoop::new().unwrap();
        let token = event_loop
            .register(read.as_raw_fd(), NativeEventSource::CursorIoWorker)
            .unwrap();
        drop(write);
        let wakeup = event_loop.wait().unwrap();
        assert!(!wakeup.cursor_io_events.is_empty());
        assert!(event_loop.unregister(token).unwrap());
        event_loop
            .arm_deadline(Some(monotonic_now_ns().unwrap()))
            .unwrap();

        let next_wakeup = event_loop.wait().unwrap();

        assert!(next_wakeup.reasons.timer());
        assert!(!next_wakeup.reasons.cursor_io_worker());
        assert!(next_wakeup.cursor_io_events.is_empty());
        assert!(next_wakeup.control_events.is_empty());
    }

    #[test]
    fn seat_readiness_sets_dedicated_wakeup_reason() {
        let seat = event_fd();
        let mut event_loop = NativeEventLoop::new().unwrap();
        let token = event_loop
            .register(seat.as_raw_fd(), NativeEventSource::Seat)
            .unwrap();
        assert_eq!(
            event_loop.source_for_token(token),
            Some(NativeEventSource::Seat)
        );
        signal(seat.as_raw_fd());
        let wakeup = event_loop.wait().unwrap();
        assert!(wakeup.reasons.seat());
        assert!(!wakeup.reasons.input());
    }

    #[test]
    fn seat_fd_is_registered_as_native_reactor_source() {
        let seat = event_fd();
        let mut event_loop = NativeEventLoop::new().unwrap();
        let token = event_loop
            .register(seat.as_raw_fd(), NativeEventSource::Seat)
            .unwrap();

        assert_eq!(
            event_loop.source_for_token(token),
            Some(NativeEventSource::Seat)
        );
    }

    #[test]
    fn listener_readiness_requests_client_acceptance() {
        let listener = event_fd();
        let mut event_loop = NativeEventLoop::new().unwrap();
        event_loop
            .register(listener.as_raw_fd(), NativeEventSource::WaylandListener)
            .unwrap();

        signal(listener.as_raw_fd());

        assert!(event_loop.wait().unwrap().reasons.wayland_listener());
    }

    #[test]
    fn client_readiness_requests_wayland_dispatch() {
        let clients = event_fd();
        let mut event_loop = NativeEventLoop::new().unwrap();
        event_loop
            .register(clients.as_raw_fd(), NativeEventSource::WaylandClients)
            .unwrap();

        signal(clients.as_raw_fd());

        assert!(event_loop.wait().unwrap().reasons.wayland_clients());
    }

    #[test]
    fn consumed_wayland_readiness_does_not_repeat_while_suspended() {
        let clients = event_fd();
        let mut event_loop = NativeEventLoop::new().unwrap();
        event_loop
            .register(clients.as_raw_fd(), NativeEventSource::WaylandClients)
            .unwrap();
        signal(clients.as_raw_fd());
        assert!(event_loop.wait().unwrap().reasons.wayland_clients());
        let mut counter = 0u64;
        assert_eq!(
            unsafe {
                libc::read(
                    clients.as_raw_fd(),
                    (&mut counter as *mut u64).cast(),
                    std::mem::size_of::<u64>(),
                )
            },
            std::mem::size_of::<u64>() as isize
        );
        event_loop
            .arm_deadline(Some(monotonic_now_ns().unwrap() + 1_000_000))
            .unwrap();

        let wakeup = event_loop.wait().unwrap();

        assert!(wakeup.reasons.timer());
        assert!(!wakeup.reasons.wayland_clients());
    }

    #[test]
    fn client_readiness_wakes_while_page_flip_is_pending() {
        let clients = event_fd();
        let mut event_loop = NativeEventLoop::new().unwrap();
        event_loop
            .register(clients.as_raw_fd(), NativeEventSource::WaylandClients)
            .unwrap();
        let mut scheduler = NativeFrameScheduler::new(60, 0);
        scheduler.queue_visual_work();
        scheduler.note_async_submission(41, 1).unwrap();

        signal(clients.as_raw_fd());
        let wakeup = event_loop.wait().unwrap();

        assert!(wakeup.reasons.wayland_clients());
        assert_eq!(scheduler.decision(2), SchedulerDecision::WaitForPageFlip);
    }

    #[test]
    fn drm_completion_is_observed_before_next_render_decision() {
        let drm = event_fd();
        let mut event_loop = NativeEventLoop::new().unwrap();
        event_loop
            .register(drm.as_raw_fd(), NativeEventSource::Drm)
            .unwrap();
        let mut scheduler = NativeFrameScheduler::new(60, 0);
        scheduler.queue_visual_work();
        scheduler.note_async_submission(41, 1).unwrap();
        scheduler.queue_visual_work();

        signal(drm.as_raw_fd());
        assert!(event_loop.wait().unwrap().reasons.drm());
        assert_eq!(
            scheduler.note_page_flip_completion(41, 2),
            crate::native::scheduler::PageFlipCompletionResult::Completed { submitted_at_ns: 1 }
        );

        assert_eq!(scheduler.decision(2), SchedulerDecision::Render);
    }

    #[test]
    fn simultaneous_sources_are_returned_in_one_wakeup() {
        let drm = event_fd();
        let input = event_fd();
        let clients = event_fd();
        let mut event_loop = NativeEventLoop::new().unwrap();
        event_loop
            .register(drm.as_raw_fd(), NativeEventSource::Drm)
            .unwrap();
        event_loop
            .register(input.as_raw_fd(), NativeEventSource::Input(0))
            .unwrap();
        event_loop
            .register(clients.as_raw_fd(), NativeEventSource::WaylandClients)
            .unwrap();

        signal(drm.as_raw_fd());
        signal(input.as_raw_fd());
        signal(clients.as_raw_fd());
        let wakeup = event_loop.wait().unwrap();

        assert!(wakeup.reasons.drm());
        assert!(wakeup.reasons.input());
        assert!(wakeup.reasons.wayland_clients());
        assert_eq!(wakeup.ready_sources, 3);
    }

    #[test]
    fn interrupted_wait_operation_is_retried() {
        let mut calls = 0;
        let result = retry_interrupted(|| {
            calls += 1;
            if calls == 1 {
                Err(io::Error::from(io::ErrorKind::Interrupted))
            } else {
                Ok(7)
            }
        });

        assert_eq!(result.unwrap(), 7);
        assert_eq!(calls, 2);
    }

    #[test]
    fn hup_source_is_disabled_and_returns_error() {
        let mut pipe = [0; 2];
        assert_eq!(
            unsafe { libc::pipe2(pipe.as_mut_ptr(), libc::O_CLOEXEC | libc::O_NONBLOCK) },
            0
        );
        let read = unsafe { OwnedFd::from_raw_fd(pipe[0]) };
        let write = unsafe { OwnedFd::from_raw_fd(pipe[1]) };
        let mut event_loop = NativeEventLoop::new().unwrap();
        event_loop
            .register(read.as_raw_fd(), NativeEventSource::Input(0))
            .unwrap();

        drop(write);
        let error = event_loop.wait().unwrap_err();

        assert!(error.to_string().contains("readiness error"));
    }

    #[test]
    fn absolute_timer_reports_lateness() {
        let mut event_loop = NativeEventLoop::new().unwrap();
        event_loop
            .arm_deadline(Some(monotonic_now_ns().unwrap() + 1_000_000))
            .unwrap();

        let wakeup = event_loop.wait().unwrap();

        assert!(wakeup.reasons.timer());
        assert!(wakeup.timer_lateness_ns.is_some());
    }

    #[test]
    fn explicit_sync_readiness_returns_its_registration_token() {
        let acquire = event_fd();
        let mut event_loop = NativeEventLoop::new().unwrap();
        let token = event_loop
            .register(acquire.as_raw_fd(), NativeEventSource::ExplicitSyncAcquire)
            .unwrap();

        signal(acquire.as_raw_fd());
        let wakeup = event_loop.wait().unwrap();

        assert!(wakeup.reasons.explicit_sync_acquire());
        assert_eq!(wakeup.explicit_sync_acquire_tokens, vec![token]);
    }

    #[test]
    fn xwayland_readiness_preserves_exact_token_and_epoll_flags() {
        let listen = event_fd();
        let mut event_loop = NativeEventLoop::new().unwrap();
        let token = event_loop
            .register(listen.as_raw_fd(), NativeEventSource::XwaylandListen)
            .unwrap();

        signal(listen.as_raw_fd());
        let wakeup = event_loop.wait().unwrap();

        assert!(wakeup.reasons.xwayland_listen());
        assert_eq!(wakeup.xwayland_events.len(), 1);
        assert_eq!(wakeup.xwayland_events[0].token, token);
        assert_ne!(wakeup.xwayland_events[0].flags & libc::EPOLLIN as u32, 0);
    }

    #[test]
    fn xwayland_displayfd_hup_is_routed_without_fatal_native_error() {
        let mut pipe = [0; 2];
        assert_eq!(
            unsafe { libc::pipe2(pipe.as_mut_ptr(), libc::O_CLOEXEC | libc::O_NONBLOCK) },
            0
        );
        let read = unsafe { OwnedFd::from_raw_fd(pipe[0]) };
        let write = unsafe { OwnedFd::from_raw_fd(pipe[1]) };
        let mut event_loop = NativeEventLoop::new().unwrap();
        let token = event_loop
            .register(read.as_raw_fd(), NativeEventSource::XwaylandDisplayReady)
            .unwrap();

        drop(write);
        let wakeup = event_loop.wait().unwrap();

        assert!(wakeup.reasons.xwayland_display_ready());
        assert_eq!(wakeup.xwayland_events[0].token, token);
        assert_ne!(wakeup.xwayland_events[0].flags & libc::EPOLLHUP as u32, 0);
    }

    #[test]
    fn xwayland_xwm_readiness_preserves_exact_token_and_flags() {
        let xwm_fd = event_fd();
        let mut event_loop = NativeEventLoop::new().unwrap();
        let token = event_loop
            .register(xwm_fd.as_raw_fd(), NativeEventSource::XwaylandXwm)
            .unwrap();

        signal(xwm_fd.as_raw_fd());
        let wakeup = event_loop.wait().unwrap();

        assert!(wakeup.reasons.xwayland_xwm());
        assert_eq!(wakeup.xwayland_events[0].token, token);
        assert_ne!(wakeup.xwayland_events[0].flags & libc::EPOLLIN as u32, 0);
    }

    #[test]
    fn child_signal_readiness_requests_reap() {
        let signal_fd = event_fd();
        let mut event_loop = NativeEventLoop::new().unwrap();
        event_loop
            .register(signal_fd.as_raw_fd(), NativeEventSource::ChildSignal)
            .unwrap();

        signal(signal_fd.as_raw_fd());
        let wakeup = event_loop.wait().unwrap();

        assert!(wakeup.reasons.child_signal());
    }

    #[test]
    fn removed_registration_token_is_stale() {
        let acquire = event_fd();
        let mut event_loop = NativeEventLoop::new().unwrap();
        let token = event_loop
            .register(acquire.as_raw_fd(), NativeEventSource::ExplicitSyncAcquire)
            .unwrap();

        assert!(event_loop.unregister(token).unwrap());
        assert!(!event_loop.unregister(token).unwrap());
        assert_eq!(event_loop.source_for_token(token), None);
        assert_eq!(event_loop.stale_unregistration_count(), 1);
    }

    #[test]
    fn xwayland_retiring_registration_tolerates_closed_fd_and_counts_it() {
        let source = event_fd();
        let mut event_loop = NativeEventLoop::new().unwrap();
        let token = event_loop
            .register(source.as_raw_fd(), NativeEventSource::XwaylandDisplayReady)
            .unwrap();

        drop(source);

        assert!(event_loop.unregister(token).unwrap());
        assert_eq!(event_loop.benign_unregistration_count(), 1);
        assert_eq!(event_loop.source_for_token(token), None);
    }

    #[test]
    fn non_xwayland_closed_registration_still_surfaces_ebadf() {
        let source = event_fd();
        let mut event_loop = NativeEventLoop::new().unwrap();
        let token = event_loop
            .register(source.as_raw_fd(), NativeEventSource::ExplicitSyncAcquire)
            .unwrap();

        drop(source);

        assert_eq!(
            event_loop.unregister(token).unwrap_err().raw_os_error(),
            Some(libc::EBADF)
        );
    }

    #[test]
    fn reused_registration_slot_changes_generation() {
        let first = event_fd();
        let second = event_fd();
        let mut event_loop = NativeEventLoop::new().unwrap();
        let first_token = event_loop
            .register(first.as_raw_fd(), NativeEventSource::ExplicitSyncAcquire)
            .unwrap();
        event_loop.unregister(first_token).unwrap();

        let second_token = event_loop
            .register(second.as_raw_fd(), NativeEventSource::ExplicitSyncAcquire)
            .unwrap();

        assert_ne!(first_token, second_token);
        assert_eq!(event_loop.source_for_token(first_token), None);
        assert_eq!(
            event_loop.source_for_token(second_token),
            Some(NativeEventSource::ExplicitSyncAcquire)
        );
    }

    #[test]
    fn numeric_fd_reuse_does_not_reuse_registration_identity() {
        let first = event_fd();
        let reused_fd_number = first.as_raw_fd();
        let mut event_loop = NativeEventLoop::new().unwrap();
        let first_token = event_loop
            .register(reused_fd_number, NativeEventSource::ExplicitSyncAcquire)
            .unwrap();
        event_loop.unregister(first_token).unwrap();
        drop(first);

        let replacement = event_fd();
        let replacement_token = event_loop
            .register(
                replacement.as_raw_fd(),
                NativeEventSource::ExplicitSyncAcquire,
            )
            .unwrap();

        assert_ne!(first_token, replacement_token);
        assert_eq!(event_loop.source_for_token(first_token), None);
    }

    #[test]
    fn stale_xwayland_unregister_cannot_remove_reused_fd_registration() {
        let first = event_fd();
        let reused_fd_number = first.as_raw_fd();
        let mut event_loop = NativeEventLoop::new().unwrap();
        let first_token = event_loop
            .register(reused_fd_number, NativeEventSource::XwaylandDisplayReady)
            .unwrap();

        drop(first);
        let replacement_source = event_fd();
        let replacement = if replacement_source.as_raw_fd() == reused_fd_number {
            replacement_source
        } else {
            let result = unsafe {
                // SAFETY: `reused_fd_number` was closed above and the source
                // descriptor is live, so this creates the replacement open
                // file description at the exact reused number.
                libc::dup2(replacement_source.as_raw_fd(), reused_fd_number)
            };
            assert_eq!(result, reused_fd_number);
            drop(replacement_source);
            // SAFETY: `dup2` returned the owned replacement descriptor.
            unsafe { OwnedFd::from_raw_fd(reused_fd_number) }
        };
        let replacement_token = event_loop
            .register(
                replacement.as_raw_fd(),
                NativeEventSource::XwaylandDisplayReady,
            )
            .unwrap();

        assert!(event_loop.unregister(first_token).unwrap());
        signal(replacement.as_raw_fd());
        let wakeup = event_loop.wait().unwrap();
        assert_eq!(wakeup.xwayland_events[0].token, replacement_token);
        assert_eq!(event_loop.stale_unregistration_count(), 1);
    }

    #[test]
    fn continuation_reasons_coalesce_into_one_eventfd_wake() {
        let mut event_loop = NativeEventLoop::new().unwrap();

        event_loop
            .request_continuation(NativeContinuationReason::InputBacklog)
            .unwrap();
        event_loop
            .request_continuation(NativeContinuationReason::AstreaPublication)
            .unwrap();
        event_loop
            .request_continuation(NativeContinuationReason::CommitTimingPlanning)
            .unwrap();
        event_loop
            .request_continuation(NativeContinuationReason::XwaylandContinuation)
            .unwrap();
        event_loop
            .request_continuation(NativeContinuationReason::FrameScheduler)
            .unwrap();
        event_loop
            .request_continuation(NativeContinuationReason::ProcessLaunchBacklog)
            .unwrap();
        event_loop
            .request_continuation(NativeContinuationReason::ScreenCaptureBacklog)
            .unwrap();
        event_loop
            .request_continuation(NativeContinuationReason::FrameScheduler)
            .unwrap();

        let wakeup = event_loop.wait().unwrap();
        assert!(wakeup.reasons.runtime_continuation());
        assert!(
            wakeup
                .continuation
                .contains(NativeContinuationReason::InputBacklog)
        );
        assert!(
            wakeup
                .continuation
                .contains(NativeContinuationReason::ProcessLaunchBacklog)
        );
        assert!(
            wakeup
                .continuation
                .contains(NativeContinuationReason::ScreenCaptureBacklog)
        );
        assert!(
            wakeup
                .continuation
                .contains(NativeContinuationReason::AstreaPublication)
        );
        assert!(
            wakeup
                .continuation
                .contains(NativeContinuationReason::CommitTimingPlanning)
        );
        assert!(
            wakeup
                .continuation
                .contains(NativeContinuationReason::XwaylandContinuation)
        );
        assert!(
            wakeup
                .continuation
                .contains(NativeContinuationReason::FrameScheduler)
        );
        assert_eq!(event_loop.continuation_requests(), 8);
        assert_eq!(event_loop.continuation_coalesced(), 7);
        assert_eq!(event_loop.continuation_wakes(), 1);
    }

    #[test]
    fn controller_backlog_continuation_is_dedicated() {
        let mut event_loop = NativeEventLoop::new().unwrap();
        event_loop
            .request_continuation(NativeContinuationReason::ControllerBacklog)
            .unwrap();

        let wakeup = event_loop.wait().unwrap();

        assert!(wakeup.reasons.runtime_continuation());
        assert!(
            wakeup
                .continuation
                .contains(NativeContinuationReason::ControllerBacklog)
        );
        assert!(
            !wakeup
                .continuation
                .contains(NativeContinuationReason::InputBacklog)
        );
    }

    #[test]
    fn continuation_and_real_fd_readiness_share_one_epoll_turn() {
        let input = event_fd();
        let mut event_loop = NativeEventLoop::new().unwrap();
        event_loop
            .register(input.as_raw_fd(), NativeEventSource::Input(0))
            .unwrap();
        event_loop
            .request_continuation(NativeContinuationReason::InputBacklog)
            .unwrap();
        signal(input.as_raw_fd());

        let wakeup = event_loop.wait().unwrap();
        assert!(wakeup.reasons.runtime_continuation());
        assert!(wakeup.reasons.input());
        assert_eq!(wakeup.ready_sources, 2);
        assert!(
            wakeup
                .continuation
                .contains(NativeContinuationReason::InputBacklog)
        );
    }

    #[test]
    fn stable_instant_conversion_avoids_rearming_identical_deadlines() {
        let mut event_loop = NativeEventLoop::new().unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(1);
        let first = event_loop.instant_deadline_ns(deadline);
        event_loop.arm_deadline(Some(first)).unwrap();
        for _ in 0..64 {
            assert_eq!(event_loop.instant_deadline_ns(deadline), first);
            event_loop
                .arm_deadline(Some(event_loop.instant_deadline_ns(deadline)))
                .unwrap();
        }
        assert_eq!(event_loop.timer_settime_calls(), 1);
        assert_eq!(event_loop.timer_unchanged_skips(), 64);
        let past = deadline - std::time::Duration::from_secs(2);
        assert_eq!(
            event_loop.instant_deadline_ns(past),
            first.saturating_sub(2_000_000_000).max(1)
        );
        event_loop.arm_deadline(Some(0)).unwrap();
        assert_eq!(event_loop.armed_deadline_ns(), Some(1));
        assert!(event_loop.wait().unwrap().reasons.timer());
        assert_eq!(event_loop.timer_settime_calls(), 2);
    }

    #[test]
    fn consumed_timer_is_not_still_armed() {
        let mut event_loop = NativeEventLoop::new().unwrap();
        event_loop
            .arm_deadline(Some(monotonic_now_ns().unwrap()))
            .unwrap();
        let wakeup = event_loop.wait().unwrap();

        assert!(wakeup.reasons.timer());
        assert!(wakeup.timer_lateness_ns.is_some());
        assert_eq!(event_loop.armed_deadline_ns(), None);
    }

    #[test]
    fn unchanged_deadline_preserves_pending_expiration_and_can_rearm_after_read() {
        let mut event_loop = NativeEventLoop::new().unwrap();
        let deadline = monotonic_now_ns().unwrap();
        event_loop.arm_deadline(Some(deadline)).unwrap();
        event_loop.arm_deadline(Some(deadline)).unwrap();
        assert!(event_loop.wait().unwrap().reasons.timer());
        assert_eq!(event_loop.armed_deadline_ns(), None);
        event_loop.arm_deadline(Some(deadline)).unwrap();
        assert!(event_loop.wait().unwrap().reasons.timer());
        assert_eq!(event_loop.fired_deadline_ns(), Some(deadline));
        event_loop.arm_deadline(None).unwrap();
        assert_eq!(event_loop.armed_deadline_ns(), None);
    }

    #[test]
    fn fired_timer_identity_survives_consumption() {
        let mut event_loop = NativeEventLoop::new().unwrap();
        let deadline_ns = monotonic_now_ns().unwrap();
        event_loop.arm_deadline(Some(deadline_ns)).unwrap();

        let wakeup = event_loop.wait().unwrap();

        assert!(wakeup.reasons.timer());
        assert_eq!(event_loop.armed_deadline_ns(), None);
        assert_eq!(event_loop.fired_deadline_ns(), Some(deadline_ns));
    }

    #[test]
    fn external_registration_cannot_impersonate_continuation_source() {
        let source = event_fd();
        let mut event_loop = NativeEventLoop::new().unwrap();
        let error = event_loop
            .register(source.as_raw_fd(), NativeEventSource::RuntimeContinuation)
            .unwrap_err();

        assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
    }
}
