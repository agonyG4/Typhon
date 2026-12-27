use super::*;

/// Only active, running output lifetimes have a valid presentation pipeline.
#[derive(Debug,Clone,Copy,PartialEq,Eq)]
pub(super) enum RuntimeWakeDomain { ActiveOutput, Suspended, Shutdown }

pub(super) const fn runtime_wake_domain(session_permits_output:bool,shutdown_running:bool)->RuntimeWakeDomain {
    if !shutdown_running { RuntimeWakeDomain::Shutdown }
    else if !session_permits_output { RuntimeWakeDomain::Suspended }
    else { RuntimeWakeDomain::ActiveOutput }
}

pub(super) fn active_output_scheduler_wake<T,E>(
    session_permits_output:bool,shutdown_running:bool,
    inactive:T,plan:impl FnOnce()->Result<T,E>,
)->Result<T,E>{
    if runtime_wake_domain(session_permits_output,shutdown_running)==RuntimeWakeDomain::ActiveOutput {
        plan()
    }else{Ok(inactive)}
}

#[cfg(test)]
#[test]
fn suspended_wake_never_validates_live_pipeline(){
    use super::session::NativeSessionState;
    for state in [NativeSessionState::Active,NativeSessionState::Suspending,
        NativeSessionState::Suspended,NativeSessionState::Resuming,NativeSessionState::Failed] {
        for running in [false,true]{
            let mut calls=0;
            let result=active_output_scheduler_wake(state.permits_output(),running,0,||{
                calls+=1; Err::<i32,_>("quarantined swapchain has no live arbiter owner")
            });
            if state.permits_output()&&running{assert_eq!(calls,1);assert!(result.is_err());}
            else{assert_eq!(calls,0);assert_eq!(result,Ok(0));}
        }
    }
}

pub(super) const fn scene_visual_debt_has_external_wake_owner(
    page_flip_pending: bool,
    atomic_commit_pending: bool,
    output_render_fence_pending: bool,
    render_worker_busy: bool,
) -> bool {
    page_flip_pending || atomic_commit_pending || output_render_fence_pending || render_worker_busy
}

/// Only discretionary GPU work is gated. Fence proof, drain, and lifecycle
/// commands must retain progress even under continuous primary pressure.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum RenderAuxiliaryClass {
    CursorNormalization,
    Capture,
    #[cfg(feature = "wallpaper-runtime")]
    WallpaperPointer,
    #[cfg(feature = "wallpaper-runtime")]
    WallpaperSelection,
    EffectReload,
}

impl RenderAuxiliaryClass {
    fn guard_ns(self) -> Option<u64> {
        match self {
            Self::CursorNormalization => Some(1_000_000),
            Self::Capture => Some(3_000_000),
            #[cfg(feature = "wallpaper-runtime")]
            Self::WallpaperPointer => Some(1_000_000),
            #[cfg(feature = "wallpaper-runtime")]
            Self::WallpaperSelection => Some(2_000_000),
            // Compilation has no bounded frame-scale service estimate.
            Self::EffectReload => None,
        }
    }
}

#[cfg(feature = "wallpaper-runtime")]
const WALLPAPER_AUX_RETRY_NS: u64 = 8_000_000;

fn render_auxiliary_has_headroom(
    class: RenderAuxiliaryClass,
    now_ns: u64,
    render_deadline_ns: Option<u64>,
    primary_work: bool,
) -> bool {
    if !primary_work {
        return true;
    }
    class.guard_ns().zip(render_deadline_ns).is_some_and(|(guard, deadline)| {
        deadline.saturating_sub(now_ns) > guard
    })
}

#[cfg(test)]
#[test]
fn render_auxiliary_admission_respects_primary_deadline() {
    use RenderAuxiliaryClass::*;
    for class in [CursorNormalization, Capture, EffectReload] {
        assert!(render_auxiliary_has_headroom(class, 10, None, false));
        assert!(!render_auxiliary_has_headroom(class, 10, None, true));
        assert!(!render_auxiliary_has_headroom(class, 10, Some(9), true));
    }
    assert!(!render_auxiliary_has_headroom(Capture, 10, Some(3_000_010), true));
    assert!(render_auxiliary_has_headroom(Capture, 10, Some(3_000_011), true));
    assert!(!render_auxiliary_has_headroom(EffectReload, 10, Some(u64::MAX), true));
    assert!(!render_auxiliary_has_headroom(CursorNormalization, u64::MAX, Some(u64::MAX), true));
    #[cfg(feature = "wallpaper-runtime")]
    {
        assert!(!render_auxiliary_has_headroom(WallpaperPointer, 10, Some(1_000_010), true));
        assert!(render_auxiliary_has_headroom(WallpaperPointer, 10, Some(1_000_011), true));
        assert!(!render_auxiliary_has_headroom(WallpaperSelection, 10, Some(2_000_010), true));
        assert!(render_auxiliary_has_headroom(WallpaperSelection, 10, Some(2_000_011), true));
    }
}

#[cfg(feature = "wallpaper-runtime")]
pub(super) struct WallpaperWatch {
    token: ReactorToken,
    observation: crate::egl_renderer::wallpaper::SocketObservation,
    publication: std::sync::Arc<crate::egl_renderer::wallpaper::SocketPublication>,
    registry_revision: u64,
}

/// One inotify descriptor for the runtime directory and provider socket.
/// No worker, no timer, and no filesystem query in the steady-state reactor.
#[cfg(feature = "wallpaper-runtime")]
pub(super) struct WallpaperDiscovery {
    fd: std::os::fd::OwnedFd,
    root: std::path::PathBuf,
    token: Option<ReactorToken>,
    available: bool,
    directory_watch: Option<i32>,
    root_watch: i32,
    selection_watch:Option<i32>,
}

#[cfg(feature = "wallpaper-runtime")]
impl WallpaperDiscovery {
    fn watch(&self, path: &std::path::Path) -> io::Result<i32> {
        use std::os::{fd::AsRawFd, unix::ffi::OsStrExt};
        let name = std::ffi::CString::new(path.as_os_str().as_bytes())
            .map_err(|_| io::Error::other("invalid wallpaper watch path"))?;
        let mask = libc::IN_CLOSE_WRITE | libc::IN_CREATE
            | libc::IN_DELETE
            | libc::IN_MOVED_FROM
            | libc::IN_MOVED_TO
            | libc::IN_DELETE_SELF
            | libc::IN_MOVE_SELF
            | libc::IN_ONLYDIR
            | libc::IN_DONT_FOLLOW;
        let watch = unsafe { libc::inotify_add_watch(self.fd.as_raw_fd(), name.as_ptr(), mask) };
        if watch < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(watch)
    }

    fn open(root: std::path::PathBuf) -> io::Result<Self> {
        use std::os::fd::FromRawFd;
        if !root.is_absolute() {
            return Err(io::Error::other("wallpaper runtime directory is relative"));
        }
        let fd = unsafe { libc::inotify_init1(libc::IN_NONBLOCK | libc::IN_CLOEXEC) };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        let mut monitor = Self {
            fd: unsafe { std::os::fd::OwnedFd::from_raw_fd(fd) },
            root,
            token: None,
            available: false,
            directory_watch: None,
            root_watch: -1,
            selection_watch:None,
        };
        monitor.rescan()?;
        Ok(monitor)
    }

    fn rescan(&mut self) -> io::Result<()> {
        use std::os::unix::fs::{FileTypeExt, MetadataExt};
        self.root_watch = self.watch(&self.root)?;
        use crate::egl_renderer::wallpaper::managed;
        let next=managed::registry_root().and_then(|p|self.watch(&p).ok());
        if self.selection_watch!=next{
            if let Some(old)=self.selection_watch{
                use std::os::fd::AsRawFd;
                unsafe{libc::inotify_rm_watch(self.fd.as_raw_fd(),old);}
            }
            self.selection_watch=next;
        }
        if let Err(e)=managed::reload(){eprintln!("wallpaper selection retained: {e}");}

        let dir = self.root.join("waywallen");
        let next_watch = match self.watch(&dir) {
            Ok(watch) => Some(watch),
            Err(error) if error.kind() == io::ErrorKind::NotFound => None,
            Err(error) => {eprintln!("wallpaper legacy discovery: {error}");None},
        };
        if self.directory_watch != next_watch {
            if let Some(old) = self.directory_watch {
                use std::os::fd::AsRawFd;
                // A moved-away directory can remain alive. Do not retain
                // its watch when the provider path is replaced.
                unsafe {
                    libc::inotify_rm_watch(self.fd.as_raw_fd(), old);
                }
            }
            self.directory_watch = next_watch;
        }
        self.available = std::fs::symlink_metadata(dir.join("display.sock"))
            .is_ok_and(|m| m.file_type().is_socket() && m.uid() == unsafe { libc::geteuid() });
        Ok(())
    }

    fn refresh(&mut self) -> io::Result<bool> {
        use std::os::fd::AsRawFd;
        let mut bytes = [0u8; 4096];
        let mut relevant = false;
        // Level-triggered epoll will service another bounded batch if needed.
        for _ in 0..8 {
            let n =
                unsafe { libc::read(self.fd.as_raw_fd(), bytes.as_mut_ptr().cast(), bytes.len()) };
            if n < 0 {
                let error = io::Error::last_os_error();
                if error.kind() == io::ErrorKind::WouldBlock {
                    break;
                }
                if error.kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                return Err(error);
            }
            if n == 0 {
                return Err(io::Error::other("wallpaper discovery closed"));
            }
            let mut offset = 0;
            let header = std::mem::size_of::<libc::inotify_event>();
            let received = &bytes[..n as usize];
            while offset + header <= received.len() {
                // The kernel returns complete variable-length records.
                let event = unsafe {
                    std::ptr::read_unaligned(
                        received.as_ptr().add(offset).cast::<libc::inotify_event>(),
                    )
                };
                offset += header;
                let end = offset.saturating_add(event.len as usize);
                if end > received.len() {
                    return Err(io::Error::other("truncated wallpaper discovery event"));
                }
                let name = &received[offset..end];
                let name = &name[..name.iter().position(|&b| b == 0).unwrap_or(name.len())];
                relevant |= event.mask
                    & (libc::IN_Q_OVERFLOW
                        | libc::IN_DELETE_SELF
                        | libc::IN_MOVE_SELF
                        | libc::IN_IGNORED)
                    != 0
                    || (event.wd == self.root_watch && (name == b"waywallen" || name == crate::egl_renderer::wallpaper::managed::NOTIFY_FILE.as_bytes()))
                    || (Some(event.wd)==self.selection_watch && name==b"wallpaper-selection.json")
                    || (Some(event.wd) == self.directory_watch && name == b"display.sock");
                offset = end;
            }
        }
        if !relevant {
            return Ok(false);
        }
        let previous = self.available;
        let revision=crate::egl_renderer::wallpaper::managed::revision();
        self.rescan()?;
        Ok(previous != self.available || revision!=crate::egl_renderer::wallpaper::managed::revision())
    }
}

impl NativeRuntime {
    #[cfg(feature = "wallpaper-runtime")]
    pub(super) fn init_wallpaper_discovery(&mut self) {
        use crate::egl_renderer::wallpaper;
        use std::os::fd::AsRawFd;
        if !wallpaper::runtime_enabled()
            || wallpaper::direct_backend_enabled()
        {
            return;
        }
        let Some(root) = std::env::var_os("XDG_RUNTIME_DIR").map(std::path::PathBuf::from) else {
            return;
        };
        let result = WallpaperDiscovery::open(root).and_then(|mut monitor| {
            monitor.token = Some(self.event_loop.register(
                monitor.fd.as_raw_fd(),
                NativeEventSource::WallpaperDiscovery,
            )?);
            Ok(monitor)
        });
        match result {
            Ok(monitor) => {
                wallpaper::publish_discovery_state(Some(monitor.available));
                self.wallpaper_discovery = Some(monitor);
                self.wallpaper_discovery_retry_ns=None;
            }
            Err(error) => {
                eprintln!("wallpaper discovery fallback: {error}");
                self.wallpaper_discovery_retry_ns=monotonic_now_ns().ok().map(|n|n.saturating_add(2_000_000_000));
            }
        }
    }

    #[cfg(feature = "wallpaper-runtime")]
    pub(super) fn refresh_wallpaper_discovery(&mut self) {
        // The system conditions are observed off the reactor; a change of them
        // wakes it here instead of being polled for.
        if crate::egl_renderer::wallpaper::managed::system_policy_drain() {
            self.head.wallpaper_next_tick_ns = None;
            for head in &mut self.parked_heads {
                head.wallpaper_next_tick_ns = None;
            }
        }
        let Some(monitor) = self.wallpaper_discovery.as_mut() else {
            return;
        };
        match monitor.refresh() {
            Ok(false) => {}
            Ok(true) => {
                crate::egl_renderer::wallpaper::publish_discovery_state(Some(monitor.available));
                self.head.wallpaper_next_tick_ns = None;
                for head in &mut self.parked_heads {
                    head.wallpaper_next_tick_ns = None;
                }
            }
            Err(error) => {
                eprintln!("wallpaper discovery fallback: {error}");
                if let Some(token) = monitor.token {
                    let _ = self.event_loop.unregister(token);
                }
                self.wallpaper_discovery = None;
                crate::egl_renderer::wallpaper::publish_discovery_state(None);
                self.init_wallpaper_discovery();
            }
        }
    }

    #[cfg(feature = "wallpaper-runtime")]
    fn dormant_wallpaper_provider(&self, connected: bool) -> bool {
        !crate::egl_renderer::wallpaper::managed::active()
            && !connected
            && !crate::egl_renderer::wallpaper::has_native_sessions()
            && self
                .wallpaper_discovery
                .as_ref()
                .is_some_and(|monitor| !monitor.available)
    }

    #[cfg(feature="wallpaper-runtime")]
    fn refresh_wallpaper_selection_binding(&mut self, now_ns: u64) {
        use crate::egl_renderer::wallpaper::managed::{self, FullscreenAction};
        let revision = managed::revision();
        if !managed::active() {
            self.head.wallpaper_selection_revision = revision;
            self.head.wallpaper_policy_state = 0;
            self.head.wallpaper_resume_at_ns = None;
            self.head.wallpaper_selection = None;
            return;
        }
        let prefs = managed::preferences();
        let (local, global) = self.server.wallpaper_window_conditions(self.head.output_id, &prefs.ignored_apps);
        let conditions = |[any, focused, maximized, fullscreen]: [bool; 4]| managed::WindowConditions { any, focused, maximized, fullscreen };
        let (game,battery) = managed::system_policy_conditions();
        let locked = self.server.session_content_hidden();
        let mut desired = prefs.window_action(conditions(local), conditions(global), locked);
        if locked && desired == FullscreenAction::Mute
            && !super::frame::lock_wallpaper_animation_visible(&self.server, self.head.output_id)
        {
            desired = FullscreenAction::Pause;
        }
        let desired = desired.strongest(prefs.system_action(game,battery));
        let previous = FullscreenAction::from_rank(self.head.wallpaper_policy_state);
        // Delay only relaxation, never the application of a stricter policy.
        let action = if desired.rank() < previous.rank() && prefs.resume_delay_ms != 0
            && self.head.wallpaper_selection_revision == revision {
            let until = *self.head.wallpaper_resume_at_ns.get_or_insert(
                now_ns.saturating_add(u64::from(prefs.resume_delay_ms) * 1_000_000));
            if now_ns < until { previous } else {
                self.head.wallpaper_resume_at_ns = None;
                desired
            }
        } else {
            self.head.wallpaper_resume_at_ns = None;
            desired
        };
        let transient = action.rank();
        if self.head.wallpaper_selection_revision == revision && self.head.wallpaper_policy_state == transient { return; }
        self.head.wallpaper_selection_revision = revision;
        self.head.wallpaper_policy_state = transient;
        let next = managed::bind(self.head.output_id.get(), &self.head.output_capabilities.connector_name, self.head.wallpaper_selection.as_ref(), action);
        let same = matches!((&self.head.wallpaper_selection, &next), (Some(a), Some(b)) if std::sync::Arc::ptr_eq(a,b));
        if !same {
            self.head.wallpaper_next_tick_ns = None;
            self.head.wallpaper_selection = next;
        }
    }
    /// The FPS cap and connection bootstrap cadence. Fullscreen dominance
    /// disarms the wallpaper source; the reactor observes socket readiness
    /// once connected, without continuous idle repaints.
    fn wallpaper_tick_interval(&mut self) -> Option<u64> {
        #[cfg(feature = "wallpaper-runtime")]
        if crate::egl_renderer::wallpaper::provider_may_render() {
            let locked = self.server.session_content_hidden();
            let visible = !self.head.wallpaper_selection.as_ref().is_some_and(|b|b.off())
                && self.session.permits_output()
                && !self.display_power.off()
                && self.shutdown.is_running()
                && matches!(
                    &*self.head.scanout,
                    NativeScanoutBackend::AtomicEglGbm(_) | NativeScanoutBackend::NativeEglGbm(_)
                )
                && (if locked {
                    self.head.wallpaper_policy_state < 2
                        && self.head.wallpaper_selection.as_ref().is_some_and(|b| !b.legacy())
                        && super::frame::lock_wallpaper_animation_visible(&self.server, self.head.output_id)
                } else if crate::egl_renderer::wallpaper::managed::active() {
                    self.head.wallpaper_policy_state < 2
                } else { !self.server.wallpaper_fullscreen_dominant() });
            self.publish_wallpaper_visibility(visible);
            if visible {
                return Some(self.head.wallpaper_selection.as_ref().and_then(|b|b.selection.interval_ns()).unwrap_or_else(crate::egl_renderer::wallpaper::frame_interval_ns));
            }
        }
        None
    }

    #[cfg(feature = "wallpaper-runtime")]
    fn publish_wallpaper_visibility(&mut self, visible: bool) {
        if self.head.wallpaper_visibility != Some(visible) {
            crate::egl_renderer::wallpaper::publish_visibility(self.head.output_id.get(), visible);
            self.head.wallpaper_visibility = Some(visible);
        }
    }

    #[cfg(feature = "wallpaper-runtime")]
    fn sync_wallpaper_watch(&mut self, visible: bool) -> bool {
        use crate::egl_renderer::wallpaper;
        use std::os::fd::AsRawFd;
        let watching = visible && wallpaper::event_driven_enabled();
        // Stable sessions need only one atomic interest load. Registry lookup
        // is reserved for connection changes, not pointer/Wayland traffic.
        if watching
            && let Some(watch) = self.head.wallpaper_watch.as_mut()
            && watch.registry_revision == wallpaper::socket_registry_revision()
        {
            let (writable, sample_not_before) = watch.publication.interest();
            if watch.observation.writable == writable {
                watch.observation.sample_not_before = sample_not_before;
                return true;
            }
            let mut next = watch.observation.clone();
            next.writable = writable;
            next.sample_not_before = sample_not_before;
            if self
                .event_loop
                .modify(watch.token, next.events())
                .unwrap_or(false)
            {
                watch.observation = next;
                return true;
            }
        }
        let next = watching
            .then(|| wallpaper::socket_publication(self.head.output_id.get()))
            .flatten();
        if let (Some(watch), Some((revision, publication))) =
            (&mut self.head.wallpaper_watch, next.as_ref())
        {
            if std::sync::Arc::ptr_eq(&watch.publication, publication) {
                let (writable, sample_not_before) = publication.interest();
                let mut observation = watch.observation.clone();
                observation.writable = writable;
                observation.sample_not_before = sample_not_before;
                if watch.observation.writable == writable
                    || self
                        .event_loop
                        .modify(watch.token, observation.events())
                        .unwrap_or(false)
                {
                    watch.observation = observation;
                    watch.registry_revision = *revision;
                    return true;
                }
            }
        }
        if let Some(old) = self.head.wallpaper_watch.take() {
            if let Err(error) = self.event_loop.unregister(old.token) {
                eprintln!("wallpaper reactor unregister: {error}");
            }
        }
        let Some((registry_revision, publication)) = next else {
            return false;
        };
        let next = publication.observation();
        match self.event_loop.register_with_events(
            next.fd.as_raw_fd(),
            NativeEventSource::Wallpaper,
            next.events(),
        ) {
            Ok(token) => {
                self.head.wallpaper_watch = Some(WallpaperWatch {
                    token,
                    observation: next,
                    publication,
                    registry_revision,
                });
                true
            }
            Err(error) => {
                eprintln!("wallpaper reactor register: {error}");
                false
            }
        }
    }

    #[cfg(feature = "wallpaper-runtime")]
    fn wallpaper_render_not_before_ns(&self, _now_ns: u64) -> Option<u64> {
        let deadline = self
            .head
            .wallpaper_watch
            .as_ref()
            .and_then(|watch| watch.observation.sample_not_before)
            .or_else(|| {
                crate::egl_renderer::wallpaper::retry_deadline(self.head.output_id.get())
            })?;
        let now = std::time::Instant::now();
        (deadline > now).then(|| self.event_loop.instant_deadline_ns(deadline))
    }

    /// Admission guard shared by all discretionary render commands. It is
    /// deliberately not used to delay outstanding ownership settlement.
    pub(super) fn render_auxiliary_window(
        &self, class: RenderAuxiliaryClass, now_ns: u64, primary_work: bool,
    ) -> bool {
        if !self.head.scanout.render_worker_active() {
            return true;
        }
        let deadline = [self.head.render_latch_target, self.head.scheduled_presentation_target]
            .into_iter()
            .flatten()
            .map(|target| target.render_start_deadline().get())
            .min();
        render_auxiliary_has_headroom(
            class, now_ns, deadline,
            primary_work || self.queued_redraw_requested || self.head.frame_scheduler.visual_work_queued(),
        )
    }

    pub(super) fn service_wallpaper_tick(&mut self, now_ns: u64, primary_work: bool) -> bool {
        #[cfg(not(feature = "wallpaper-runtime"))]
        let _ = primary_work;
        // The runtime mode is immutable for a compositor session. A disabled
        // backend cannot own a watch or pointer lease.
        #[cfg(feature = "wallpaper-runtime")]
        if !crate::egl_renderer::wallpaper::runtime_enabled() {
            return false;
        }
        #[cfg(feature="wallpaper-runtime")]
        {
            self.refresh_wallpaper_selection_binding(now_ns);
            if self.head.wallpaper_selection.as_ref().is_some_and(|b|b.pending()){
                // A parked/VT-inactive head cannot safely retire EGL leases.
                // Keep the desired selection pending until output ownership resumes.
                if !self.session.permits_output()||!self.shutdown.is_running(){return false;}
                if self.head.wallpaper_next_tick_ns.is_none_or(|n|n<=now_ns){
                    // The binding changed before the usual visibility tick.
                    // Publish the new visibility before the render owner
                    // decides whether it can start the replacement.
                    let _ = self.wallpaper_tick_interval();
                    // Explicit selection establishes renderer state. Unlike
                    // background pumping, preserve its ordered control path.
                    let accepted=self.head.scanout.service_wallpaper_selection(self.head.output_id.get(),None);
                    self.head.wallpaper_next_tick_ns=Some(now_ns.saturating_add(50_000_000));
                    if accepted{return true;}
                }
                return false;
            }
        }
        let interval = self.wallpaper_tick_interval();
        #[cfg(feature = "wallpaper-runtime")]
        let event_driven = self.sync_wallpaper_watch(interval.is_some());
        #[cfg(feature = "wallpaper-runtime")]
        self.service_wallpaper_pointer(now_ns, interval.is_some(), primary_work);
        let Some(interval) = interval else {
            self.head.wallpaper_next_tick_ns = None;
            return false;
        };
        #[cfg(feature = "wallpaper-runtime")]
        if self.session.permits_output() && self.shutdown.is_running()
            && crate::egl_renderer::wallpaper::snapshot_needs_pump(self.head.output_id.get()) {
            if self.head.wallpaper_next_tick_ns.is_none_or(|n| n <= now_ns) {
                self.head.wallpaper_next_tick_ns = Some(now_ns.saturating_add(16_000_000));
                return true;
            }
            return false;
        }
        #[cfg(feature = "wallpaper-runtime")]
        if self.dormant_wallpaper_provider(event_driven) {
            self.head.wallpaper_next_tick_ns = None;
            return false;
        }
        #[cfg(feature = "wallpaper-runtime")]
        if event_driven
            && self
                .head
                .wallpaper_watch
                .as_ref()
                .is_some_and(|w| !w.observation.frame_ready(w.publication.pointer_active()))
        {
            return false;
        }
        #[cfg(feature = "wallpaper-runtime")]
        if let Some(next) = self.wallpaper_render_not_before_ns(now_ns) {
            self.head.wallpaper_next_tick_ns = Some(next);
            return false;
        }
        if self
            .head
            .wallpaper_next_tick_ns
            .is_none_or(|next| next <= now_ns)
        {
            #[cfg(feature = "wallpaper-runtime")]
            if !event_driven
                && crate::egl_renderer::wallpaper::event_driven_enabled()
                && !crate::egl_renderer::wallpaper::has_native_sessions()
                && !self.head.wallpaper_selection.as_ref().is_some_and(|b|!b.off()&&!b.legacy())
            && !self.wallpaper_discovery.as_ref().map_or_else(
                    crate::egl_renderer::wallpaper::daemon_socket_available,
                    |monitor| monitor.available,
                )
            {
                self.head.wallpaper_next_tick_ns = Some(now_ns.saturating_add(
                    crate::egl_renderer::wallpaper::PROVIDER_DISCOVERY_INTERVAL.as_nanos() as u64,
                ));
                return false;
            }
            self.head.wallpaper_next_tick_ns = Some(now_ns.saturating_add(interval));
            #[cfg(feature="wallpaper-runtime")]
            if !self.server.session_content_hidden() && self.server.wallpaper_fullscreen_dominant()
                && self.head.wallpaper_policy_state < 2
                && self.head.wallpaper_selection.as_ref().is_some_and(|b| !b.off() && !b.legacy())
            {
                if !self.render_auxiliary_window(RenderAuxiliaryClass::WallpaperSelection, now_ns, primary_work) {
                    self.head.wallpaper_next_tick_ns = Some(now_ns.saturating_add(WALLPAPER_AUX_RETRY_NS));
                    return false;
                }
                let refresh = self.server.logical_output_refresh_millihz(self.head.output_id).unwrap_or(60_000);
                let metrics = (self.head.target.width,self.head.target.height,refresh);
                if !self.head.scanout.service_wallpaper_selection(self.head.output_id.get(),Some(metrics)) {
                    self.head.wallpaper_next_tick_ns = Some(now_ns.saturating_add(4_000_000));
                }
                // The wallpaper is fully occluded: service its producer
                // without forcing a scene presentation or disabling scanout.
                return false;
            }
            true
        } else {
            false
        }
    }

    fn wallpaper_frame_wake_deadline(&mut self, now_ns: u64) -> Option<u64> {
        // The runtime mode is immutable for a compositor session. A disabled
        // backend cannot own a watch or pointer lease.
        #[cfg(feature = "wallpaper-runtime")]
        if !crate::egl_renderer::wallpaper::runtime_enabled() {
            return None;
        }
        #[cfg(feature="wallpaper-runtime")]
        {
            self.refresh_wallpaper_selection_binding(now_ns);
            if self.head.wallpaper_selection.as_ref().is_some_and(|b|b.pending()){
                if !self.session.permits_output()||!self.shutdown.is_running(){return None;}
                return Some(self.head.wallpaper_next_tick_ns.unwrap_or(now_ns).max(now_ns.saturating_add(1_000_000)));
            }
        }
        let interval = self.wallpaper_tick_interval();
        #[cfg(feature = "wallpaper-runtime")]
        let event_driven = self.sync_wallpaper_watch(interval.is_some());
        let Some(interval) = interval else {
            self.head.wallpaper_next_tick_ns = None;
            #[cfg(feature = "wallpaper-runtime")]
            if let Some(deadline) = self.head.wallpaper_resume_at_ns {
                return Some(deadline.max(now_ns.saturating_add(1_000_000)));
            }
            return None;
        };
        #[cfg(feature = "wallpaper-runtime")]
        if self.session.permits_output() && self.shutdown.is_running()
            && crate::egl_renderer::wallpaper::snapshot_needs_pump(self.head.output_id.get()) {
            return Some(self.head.wallpaper_next_tick_ns.unwrap_or(now_ns).max(now_ns.saturating_add(1_000_000)));
        }
        #[cfg(feature = "wallpaper-runtime")]
        if self.dormant_wallpaper_provider(event_driven) {
            self.head.wallpaper_next_tick_ns = None;
            return None;
        }
        #[cfg(feature = "wallpaper-runtime")]
        if event_driven
            && self
                .head
                .wallpaper_watch
                .as_ref()
                .is_some_and(|w| !w.observation.frame_ready(w.publication.pointer_active()))
        {
            // Edge-triggered readiness will wake the reactor for the next
            // message. No timer or repaint while the producer is idle.
            return None;
        }
        #[cfg(feature = "wallpaper-runtime")]
        if let Some(next) = self.wallpaper_render_not_before_ns(now_ns) {
            return Some(next.max(now_ns.saturating_add(1_000_000)));
        }
        #[cfg(feature = "wallpaper-runtime")]
        let interval = if self.head.wallpaper_next_tick_ns.is_none()
            && !event_driven
            && crate::egl_renderer::wallpaper::event_driven_enabled()
            && !crate::egl_renderer::wallpaper::has_native_sessions()
            && !self.head.wallpaper_selection.as_ref().is_some_and(|b|!b.off()&&!b.legacy())
            && !self.wallpaper_discovery.as_ref().map_or_else(
                crate::egl_renderer::wallpaper::daemon_socket_available,
                |monitor| monitor.available,
            ) {
            crate::egl_renderer::wallpaper::PROVIDER_DISCOVERY_INTERVAL.as_nanos() as u64
        } else {
            interval
        };
        let next = *self
            .head
            .wallpaper_next_tick_ns
            .get_or_insert(now_ns.saturating_add(interval));
        Some(next.max(now_ns.saturating_add(1_000_000)))
    }

    #[cfg(feature = "wallpaper-runtime")]
    fn with_wallpaper_pointer_publication<R>(
        &self,
        f: impl FnOnce(&std::sync::Arc<crate::egl_renderer::wallpaper::SocketPublication>) -> R,
    ) -> Option<R> {
        use crate::egl_renderer::wallpaper;
        if !wallpaper::has_active_pointer_sessions() || self.head.wallpaper_visibility != Some(true)
            || self.server.wallpaper_fullscreen_dominant() || self.server.session_content_hidden()
        {
            return None;
        }
        if let Some(watch) = &self.head.wallpaper_watch {
            return watch
                .publication
                .pointer_active()
                .then(|| f(&watch.publication));
        }
        let (_, publication) = wallpaper::socket_publication(self.head.output_id.get())?;
        publication.pointer_active().then(|| f(&publication))
    }

    #[cfg(feature = "wallpaper-runtime")]
    fn service_wallpaper_pointer(&mut self, now_ns: u64, visible: bool, primary_work: bool) {
        if !visible || self.server.wallpaper_fullscreen_dominant() || self.server.session_content_hidden() {
            self.head.wallpaper_pointer_next_ns = None;
            return;
        }
        if !crate::egl_renderer::wallpaper::has_active_pointer_sessions() {
            self.head.wallpaper_pointer_next_ns = None;
            return;
        }
        if self
            .head
            .wallpaper_pointer_next_ns
            .is_some_and(|deadline| deadline > now_ns)
        {
            return;
        }
        // Check pending pointer demand before arming a retry: an idle
        // interactive wallpaper must not manufacture timer wakes.
        if !self.render_auxiliary_window(RenderAuxiliaryClass::WallpaperPointer, now_ns, primary_work) {
            let pending = self.with_wallpaper_pointer_publication(|publication| {
                publication.pointer_pending(|| super::frame::wallpaper_pointer_sample(
                    &self.server, &self.input_state, self.head.output_id,
                ))
            }).unwrap_or(false);
            self.head.wallpaper_pointer_next_ns = pending.then(|| now_ns.saturating_add(WALLPAPER_AUX_RETRY_NS));
            return;
        }
        let pending = self
            .with_wallpaper_pointer_publication(|publication| {
                let sample = super::frame::wallpaper_pointer_sample(
                    &self.server,
                    &self.input_state,
                    self.head.output_id,
                );
                publication
                    .pointer_pending(|| sample)
                    .then(|| (sample, publication.begin_pointer_dispatch()))
            })
            .flatten();
        if let Some((sample, dispatch)) = pending {
            let sent = dispatch.is_some_and(|dispatch| {
                self.head.scanout.service_wallpaper_pointer(
                    self.head.output_id.get(),
                    sample,
                    dispatch,
                )
            });
            self.head.wallpaper_pointer_next_ns = Some(now_ns.saturating_add(if sent {
                crate::egl_renderer::wallpaper::frame_interval_ns()
            } else {
                8_000_000
            }));
        } else {
            self.head.wallpaper_pointer_next_ns = None;
        }
    }

    fn wallpaper_wake_deadline(&mut self, now_ns: u64) -> Option<u64> {
        let frame = self.wallpaper_frame_wake_deadline(now_ns);
        #[cfg(feature = "wallpaper-runtime")]
        {
            let pointer = self
                .with_wallpaper_pointer_publication(|publication| {
                    publication
                        .pointer_pending(|| {
                            super::frame::wallpaper_pointer_sample(
                                &self.server,
                                &self.input_state,
                                self.head.output_id,
                            )
                        })
                        .then(|| {
                            self.head
                                .wallpaper_pointer_next_ns
                                .unwrap_or(now_ns)
                                .max(now_ns.saturating_add(1_000_000))
                        })
                })
                .flatten();
            return frame.into_iter().chain(pointer).chain(self.head.wallpaper_resume_at_ns.map(|at| at.max(now_ns.saturating_add(1_000_000)))).min();
        }
        #[cfg(not(feature = "wallpaper-runtime"))]
        frame
    }

    pub(super) fn suspend_wallpaper_watches(&mut self) {
        #[cfg(feature = "wallpaper-runtime")]
        {
            if !crate::egl_renderer::wallpaper::runtime_enabled() {
                return;
            }
            self.publish_wallpaper_visibility(false);
            self.sync_wallpaper_watch(false);
            self.head.wallpaper_next_tick_ns = None;
            self.head.wallpaper_pointer_next_ns = None;
            for index in 0..self.parked_head_count() {
                self.with_parked_head(index, |runtime| {
                    runtime.publish_wallpaper_visibility(false);
                    runtime.sync_wallpaper_watch(false);
                    runtime.head.wallpaper_next_tick_ns = None;
                    runtime.head.wallpaper_pointer_next_ns = None;
                });
            }
        }
    }

    pub(super) fn arm_runtime_deadline(&mut self) -> NativeResult<()> {
        match runtime_wake_domain(self.session.permits_output()&&!self.display_power.off(),self.shutdown.is_running()){
            RuntimeWakeDomain::Shutdown=>return Ok(()), // shutdown lifecycle owns its deadline
            RuntimeWakeDomain::Suspended=>return self.arm_suspended_deadline(),
            RuntimeWakeDomain::ActiveOutput=>{}
        }
        self.process_supervisor.service_security_restarts(std::time::Instant::now());
        let now_ns = monotonic_now_ns()?;
        let mut plan = self.head_runtime_wake_plan(now_ns)?;
        for index in 0..self.parked_head_count() {
            let parked =
                self.with_parked_head(index, |runtime| runtime.head_runtime_wake_plan(now_ns))?;
            plan = plan.merge(parked);
        }
        self.install_native_wake_plan(plan, now_ns)
    }

    fn service_resize_configure_lead(&mut self, now_ns: u64) -> Option<u64> {
        if !self.server.has_pending_resize_configure_lead() {
            return None;
        }
        let (next_refresh_ns, refresh_ns) = self
            .head
            .presentation_deadline
            .next_anchored_refresh_ns(MonotonicTimestampNs::new(now_ns))?;
        self.server
            .service_resize_configure_lead(now_ns, next_refresh_ns, refresh_ns)
    }

    /// Wake plan for the active head plus the global deadlines; heads are
    /// merged by `arm_runtime_deadline`.
    fn head_runtime_wake_plan(&mut self, now_ns: u64) -> NativeResult<NativeWakePlan> {
        // Before the scene debt is read: a takeover changes the scene and has
        // to be drawn even if neither the client nor the pointer moves again.
        let resize_stall_deadline_ns = self
            .server
            .service_resize_stall(std::time::Instant::now())
            .map(|deadline| self.event_loop.instant_deadline_ns(deadline));
        let pageflip_timeout_owner: NativePageflipTimeoutOwner =
            self.head.kms_commit_worker_transport.into();
        self.dmabuf_gpu_release_registry.update_retry_for_work(
            self.server.deferred_dmabuf_release_count(),
            self.server.retryable_deferred_dmabuf_release_count(),
            self.server.explicit_release_signal_retry_count(),
            DmabufReleaseRetryReason::NoGpuProofAvailable,
            now_ns,
        );
        let dmabuf_retry_deadline = self.dmabuf_gpu_release_registry.retry_deadline_ns();
        let surface_pacing_deadline = (!self.server.has_surface_pacing_readiness_pending())
            .then(|| self.server.next_surface_pacing_deadline_ns())
            .flatten();
        let control_timeout_deadline = self.control_server.next_deadline_ns();
        let system_action_transport_deadline = self.system_action_transport.next_deadline_ns();
        let scratch_deadline_now = std::time::Instant::now();
        let scratch_maintenance_deadline_ns = self
            .head
            .scanout
            .next_effect_scratch_maintenance_deadline()
            .map(|deadline| self.event_loop.instant_deadline_ns(deadline));
        let cursor_animation_deadline_ns = self
            .cursor_manager
            .next_animation_deadline()
            .map(|deadline| self.event_loop.instant_deadline_ns(deadline));
        let output_draining = self.output_draining();
        let scheduler_wake_requirement = self.current_scheduler_wake_requirement(now_ns)?;
        // The retry timer and real KMS completions own this short wait.
        // Keep watchdog deadlines, but do not spin on a blocked admission.
        let scheduler_wake_requirement = if output_draining && matches!(
            scheduler_wake_requirement, NativeSchedulerWakeRequirement::ImmediatePresentation { .. }
        ) { NativeSchedulerWakeRequirement::None } else { scheduler_wake_requirement };
        let scheduler_wake_requirement = gate_scheduler_for_output_configuration(
            self.head.pending_output_configuration.is_some(),
            scheduler_wake_requirement,
        );
        let visual_scene_debt = super::commit_timing::logical_scene_changed(
            self.head.last_rendered_scene_generation,
            self.server.scene_render_generation(),
        );
        // An in-flight render-worker job wakes the reactor through its event
        // fd when it completes. Without counting it, every cycle during a
        // render re-requested an immediate continuation and the reactor spun
        // for the whole render, up to ~1 s while a game saturated the GPU.
        let scene_visual_debt_has_external_wake_owner = scene_visual_debt_has_external_wake_owner(
            self.head.scanout.page_flip_pending(),
            self.head.atomic_commit_arbiter.atomic_commit_pending(),
            self.head.output_render_fence_token.is_some(),
            self.head.scanout.render_worker_busy(),
        );
        // A held secondary-only repaint is owned by its hold deadline (or by
        // the fullscreen owner's next commit), not an immediate continuation.
        let secondary_hold_deadline_ns = self
            .head
            .vrr_cadence
            .secondary_hold()
            .wake_deadline_ns(now_ns);
        // Interactive resize configures go out timed against the next
        // refresh; this sends one that is due and reports the next instant.
        let resize_configure_lead_deadline_ns = self
            .service_resize_configure_lead(now_ns)
            .into_iter()
            .chain(resize_stall_deadline_ns)
            .min();
        let idle_notification_deadline_ns = self
            .server
            .service_idle_notifications(scratch_deadline_now)
            .into_iter().chain(self.dpms_deadline(scratch_deadline_now))
            .chain(self.server.login_reveal_deadline())
            .map(|deadline| self.event_loop.instant_deadline_ns(deadline)).min();
        let scene_visual_debt_continuation = visual_scene_debt
            && !output_draining
            && scheduler_wake_requirement.is_none()
            && !scene_visual_debt_has_external_wake_owner
            && secondary_hold_deadline_ns.is_none();
        let wallpaper_deadline_ns = self.wallpaper_wake_deadline(now_ns);
        #[cfg(feature="wallpaper-runtime")]
        let wallpaper_deadline_ns={
            if self.wallpaper_discovery_retry_ns.is_some_and(|d|d<=now_ns){self.init_wallpaper_discovery();}
            if self.wallpaper_status_retry_ns.is_none_or(|d|d<=now_ns){
                self.wallpaper_status_retry_ns=match crate::egl_renderer::wallpaper::managed::publish_status(){
                    Ok(true)=>Some(now_ns.saturating_add(100_000_000)),
                    Ok(false)=>None,
                    Err(e)=>{eprintln!("wallpaper status: {e}");Some(now_ns.saturating_add(2_000_000_000))}
                };
            }
            wallpaper_deadline_ns.into_iter().chain(self.wallpaper_discovery_retry_ns).chain(self.wallpaper_status_retry_ns).min()
        };
        let plan = build_native_wake_plan(NativeWakePlanInputs {
            now_ns,
            primary_deadline: self.process_supervisor.next_security_restart().map(|deadline|NativeDeadline{
                owner:NativeDeadlineOwner::SecurityRestart,
                at_ns:self.event_loop.instant_deadline_ns(deadline),
            }),
            scheduler_wake_requirement,
            atomic_commit_watchdog_deadline_ns: atomic_commit_watchdog_deadline_for_timeout_owner(
                self.head.atomic_commit_arbiter.watchdog_deadline_ns(),
                pageflip_timeout_owner,
            ),
            explicit_sync_fallback_deadline_ns: self.acquire_watches.next_fallback_deadline_ns(),
            xwayland_timeout_deadline_ns: self.xwayland.next_deadline_ns(),
            cursor_response_deadline_ns: self
                .head
                .cursor_output_arbitration
                .wake_deadline_ns(now_ns),
            cursor_planning_deadline_ns: self
                .head
                .cursor_output_arbitration
                .planning_retry_wake_deadline_ns(now_ns),
            cursor_sync_admission_deadline_ns: (self.head.kms_commit_worker_transport
                == crate::native_output::kms_worker::KmsCommitWorkerTransport::Synchronous)
                .then(|| {
                    self.head
                        .cursor_output_arbitration
                        .synchronous_physical_admission_wake_deadline_ns(now_ns)
                })
                .flatten(),
            control_timeout_deadline_ns: control_timeout_deadline
                .filter(|deadline| *deadline > now_ns),
            system_action_transport_deadline_ns: system_action_transport_deadline
                .filter(|deadline| *deadline > now_ns),
            output_configuration_deadline_ns: match (
                self.head.output_configuration_transactions.deadline_ns(),
                self.head.output_reconfiguration_rearm_retry_deadline_ns,
            ) {
                (Some(transaction), Some(retry)) => Some(transaction.min(retry)),
                (transaction, retry) => transaction.or(retry),
            },
            surface_pacing_deadline_ns: surface_pacing_deadline,
            dmabuf_retry_deadline_ns: dmabuf_retry_deadline,
            keyboard_repeat_deadline_ns: self
                .shutdown
                .is_running()
                .then(|| self.input_state.keyboard_repeat_deadline_ns())
                .flatten(),
            hot_corner_deadline_ns: (self.shutdown.is_running() && self.session.permits_output())
                .then(|| self.input_state.hot_corner_deadline_ns())
                .flatten(),
            scratch_maintenance_deadline_ns,
            cursor_animation_deadline_ns,
            wallpaper_deadline_ns,
            secondary_hold_deadline_ns,
            night_shift_deadline_ns: match (self.greeter_night_shift_deadline_ns, self.pending_night_shift_deadline_ns()) {
                (Some(a), Some(b)) => Some(a.min(b)),
                (a, b) => a.or(b),
            },
            vrr_overlap_deadline_ns: (self.session.permits_output() && !self.display_power.off()
                && self.shutdown.is_running() && self.head.pending_output_configuration.is_none()
                && self.head.frame_scheduler.visual_work_queued() && !self.head.scanout.render_worker_busy())
                .then(|| self.head.scanout.explicit_output_swapchain()
                    .and_then(|swap|swap.pending_identity())
                    .and_then(|pending|self.head.vrr_cadence.overlap_wake_ns(pending.frame.transaction_id.get(),now_ns)))
                .flatten(),
            resize_configure_lead_deadline_ns,
            idle_notification_deadline_ns,
            input_backlog: self.input_epoch.backlog_pending(),
            astrea_publication: self.server.has_pending_astrea_toplevel_publication(),
            commit_timing_planning: self.server.has_pending_commit_timing_planning(),
            xwayland_continuation: self.xwayland.generation().is_some()
                && self.server.has_pending_xwayland_backend_commands(),
            control_timeout_pending: control_timeout_deadline
                .is_some_and(|deadline| deadline <= now_ns),
            scene_visual_debt_continuation,
        });
        if visual_scene_debt
            && plan.deadline.is_none()
            && !scene_visual_debt_has_external_wake_owner
            && !plan
                .continuation
                .contains(NativeContinuationReason::SceneVisualDebt)
        {
            self.wake_authority
                .note_scene_visual_debt_without_wake_owner();
        }
        if visual_scene_debt {
            let wake_owner = if let Some(deadline) = plan.deadline {
                match deadline.owner {
                    NativeDeadlineOwner::FrameScheduler => "deadline:frame_scheduler",
                    NativeDeadlineOwner::PresentationTarget => "deadline:presentation_target",
                    NativeDeadlineOwner::AtomicCommitWatchdog => "deadline:atomic_commit_watchdog",
                    NativeDeadlineOwner::ExplicitSyncFallback => "deadline:explicit_sync_fallback",
                    NativeDeadlineOwner::XwaylandTimeout => "deadline:xwayland_timeout",
                    NativeDeadlineOwner::CursorResponse => "deadline:cursor_response",
                    NativeDeadlineOwner::CursorPlanningRetry => "deadline:cursor_planning_retry",
                    NativeDeadlineOwner::CursorSynchronousAdmission => {
                        "deadline:cursor_sync_admission"
                    }
                    NativeDeadlineOwner::ControlTimeout => "deadline:control_timeout",
                    NativeDeadlineOwner::SystemActionTransport => {
                        "deadline:system_action_transport"
                    }
                    NativeDeadlineOwner::SurfacePacing => "deadline:surface_pacing",
                    NativeDeadlineOwner::DmabufRetry => "deadline:dmabuf_retry",
                    NativeDeadlineOwner::OutputConfiguration => "deadline:output_configuration",
                    NativeDeadlineOwner::KeyboardRepeat => "deadline:keyboard_repeat",
                    NativeDeadlineOwner::ScratchMaintenance => "deadline:scratch_maintenance",
                    NativeDeadlineOwner::CursorAnimation => "deadline:cursor_animation",
                    NativeDeadlineOwner::SecondaryHold => "deadline:secondary_hold",
                    NativeDeadlineOwner::VrrOverlap => "deadline:vrr_overlap",
                    NativeDeadlineOwner::NightShift => "deadline:night_shift",
                    NativeDeadlineOwner::ResizeConfigureLead => "deadline:resize_configure_lead",
                    NativeDeadlineOwner::IdleNotification => "deadline:idle_notification",
                    NativeDeadlineOwner::HotCorner => "deadline:hot_corner",
                    NativeDeadlineOwner::Wallpaper => "deadline:wallpaper",
                    NativeDeadlineOwner::SecurityRestart => "deadline:security_restart",
                }
            } else if plan
                .continuation
                .contains(NativeContinuationReason::FrameScheduler)
            {
                "continuation:frame_scheduler"
            } else if plan
                .continuation
                .contains(NativeContinuationReason::SceneVisualDebt)
            {
                "continuation:scene_visual_debt"
            } else if scene_visual_debt_has_external_wake_owner {
                if self.head.scanout.page_flip_pending() {
                    "external:pageflip"
                } else if self.head.atomic_commit_arbiter.atomic_commit_pending() {
                    "external:atomic_commit"
                } else if self.head.scanout.render_worker_busy() {
                    "external:render_worker"
                } else {
                    "external:render_fence"
                }
            } else {
                "none"
            };
            self.perf.log("native.scene_liveness", || {
                vec![
                    NativePerfField::u64(
                        "last_rendered_scene_generation",
                        self.head.last_rendered_scene_generation,
                    ),
                    NativePerfField::u64(
                        "scene_render_generation",
                        self.server.scene_render_generation(),
                    ),
                    NativePerfField::bool("visual_scene_debt", true),
                    NativePerfField::str("wake_owner", wake_owner),
                ]
            });
        }
        Ok(plan)
    }
}

fn gate_scheduler_for_output_configuration(
    configuration_pending: bool,
    scheduler: NativeSchedulerWakeRequirement,
) -> NativeSchedulerWakeRequirement {
    if configuration_pending {
        NativeSchedulerWakeRequirement::None
    } else {
        scheduler
    }
}

#[cfg(test)]
mod output_configuration_scheduler_tests {
    use super::*;

    #[test]
    fn pending_output_configuration_suppresses_scheduler_admission_wakes() {
        let scheduler = NativeSchedulerWakeRequirement::ImmediatePresentation {
            action: SchedulerDecision::Render,
        };
        assert_eq!(
            gate_scheduler_for_output_configuration(true, scheduler),
            NativeSchedulerWakeRequirement::None
        );
        assert_eq!(
            gate_scheduler_for_output_configuration(false, scheduler),
            scheduler
        );
    }
}

#[cfg(test)]
mod scene_visual_debt_wake_owner_tests {
    use super::scene_visual_debt_has_external_wake_owner;

    #[test]
    fn busy_render_worker_owns_the_scene_debt_wake() {
        assert!(scene_visual_debt_has_external_wake_owner(
            false, false, false, true
        ));
        assert!(!scene_visual_debt_has_external_wake_owner(
            false, false, false, false
        ));
        assert!(scene_visual_debt_has_external_wake_owner(
            true, false, false, false
        ));
    }
}

#[cfg(all(test, feature = "wallpaper-runtime"))]
mod wallpaper_discovery_tests {
    use super::*;
    #[test]
    fn wallpaper_discovery_observes_creation_removal_and_recreation() {
        use std::os::unix::net::UnixListener;
        let root =
            std::env::temp_dir().join(format!("typhon-wallpaper-discovery-{}", std::process::id()));
        std::fs::create_dir(&root).unwrap();
        let mut monitor = WallpaperDiscovery::open(root.clone()).unwrap();
        assert!(!monitor.available);
        let dir = root.join("waywallen");
        std::fs::create_dir(&dir).unwrap();
        let socket = dir.join("display.sock");
        let listener = UnixListener::bind(&socket).unwrap();
        assert!(monitor.refresh().unwrap());
        assert!(monitor.available);
        drop(listener);
        std::fs::remove_file(&socket).unwrap();
        std::fs::remove_dir(&dir).unwrap();
        assert!(monitor.refresh().unwrap());
        assert!(!monitor.available);
        std::fs::create_dir(&dir).unwrap();
        let listener = UnixListener::bind(&socket).unwrap();
        assert!(monitor.refresh().unwrap());
        assert!(monitor.available);
        drop(listener);
        std::fs::remove_dir_all(root).unwrap();
    }
}
