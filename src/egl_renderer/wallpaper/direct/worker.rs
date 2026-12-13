//! The control worker owns process startup, child reaping and ordered timeline
//! completion. None of these operations block the owning EGL render thread.
use super::source::Source;
use std::{
    fs::{self, File, OpenOptions},
    io,
    os::{
        fd::{AsFd, AsRawFd, FromRawFd, OwnedFd},
        unix::{
            fs::{DirBuilderExt, MetadataExt},
            net::{UnixListener, UnixStream},
            process::CommandExt,
        },
    },
    path::PathBuf,
    process::{Child, Command, Stdio},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering},
        mpsc::{self, Receiver, SyncSender},
    },
    time::{Duration, Instant},
};

const MAX_PENDING: usize = 16;
const RELEASE_TIMEOUT: Duration = Duration::from_secs(5);
static NEXT_SOCKET: AtomicU64 = AtomicU64::new(1);

fn wake_fd() -> io::Result<OwnedFd> {
    let fd = unsafe { libc::eventfd(0, libc::EFD_CLOEXEC | libc::EFD_NONBLOCK) };
    if fd < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(unsafe { OwnedFd::from_raw_fd(fd) })
    }
}
fn wake(fd: &OwnedFd) {
    let value = 1u64;
    loop {
        if unsafe { libc::write(fd.as_raw_fd(), (&value as *const u64).cast(), 8) } == 8 {
            return;
        }
        if io::Error::last_os_error().kind() != io::ErrorKind::Interrupted {
            return;
        }
    }
}
fn pidfd(pid: u32) -> Option<OwnedFd> {
    let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, pid, 0) };
    (fd >= 0).then(|| unsafe { OwnedFd::from_raw_fd(fd as i32) })
}
pub(super) enum Work {
    Timeline(OwnedFd),
    Release {
        point: u64,
        fence: Option<OwnedFd>,
    },
    ReleaseShared {
        point: u64,
        fences: smallvec::SmallVec<[OwnedFd; 4]>,
    },
}

pub(super) struct Prepared {
    pub init: super::p::RendererInit,
    pub property_defaults: std::collections::BTreeMap<String, String>,
    pub interactive: bool,
    pub prefer_bgra: bool,
    pub automatic_extent: bool,
    pub native_canvas: bool,
    pub canvas_area_limit: bool,
    pub permissions: Option<super::selection::Permissions>,
    pub interval_ns: u64,
    pub control: Option<Box<super::control::Control>>,
}
fn prepare(
    output: (u32, u32),
    node: &std::path::Path,
    selected: Option<&super::selection::Selection>,
    cancel: &Arc<AtomicBool>,
) -> io::Result<(Source, Prepared)> {
    let mut source = super::source::load_selected(output, selected, cancel)?;
    source
        .settings
        .retain(|(k, _)| k != "render_node" && k != super::heartbeat::ENABLE);
    source.settings.push((
        "render_node".into(),
        node.to_str()
            .ok_or_else(|| super::invalid("DRM path is not UTF-8"))?
            .into(),
    ));
    if source.interactive {
        source
            .settings
            .push((super::heartbeat::ENABLE.into(), "1".into()));
    }
    let interval_ns = source
        .settings
        .iter()
        .find(|(k, _)| k == "fps")
        .and_then(|(_, v)| v.parse::<u64>().ok())
        .map(|fps| 1_000_000_000u64.div_ceil(fps.clamp(1, 60)))
        .unwrap_or_else(super::super::frame_interval_ns);
    // CPU CEF paint is BGRA. Keep tiled memory first, then avoid CPU swizzle
    // when both channel orders are supported. Accelerated CEF can vary by GPU.
    let prefer_bgra = source
        .settings
        .iter()
        .any(|(k, v)| k == "shared_texture_enabled" && matches!(v.as_str(), "false" | "0"));
    let prepared = Prepared {
        init: super::p::RendererInit {
            protocol_version: super::p::PROTOCOL_VERSION,
            spawn_version: 10,
            settings: std::mem::take(&mut source.settings),
            user_properties: std::mem::take(&mut source.properties),
        },
        property_defaults: std::mem::take(&mut source.property_defaults),
        interactive: source.interactive,
        prefer_bgra,
        automatic_extent: source.automatic_extent,
        native_canvas: source.native_canvas,
        canvas_area_limit: source.canvas_area_limit,
        permissions: source.permissions.clone(),
        interval_ns,
        control: if source.interactive && selected.is_none() {
            super::control::Control::open()?.map(Box::new)
        } else {
            None
        },
    };
    Ok((source, prepared))
}
struct Exit(Arc<AtomicU8>);
impl Drop for Exit {
    fn drop(&mut self) {
        let _ = self
            .0
            .compare_exchange(0, 1, Ordering::AcqRel, Ordering::Acquire);
    }
}
pub(super) struct Worker {
    pub termination: Arc<AtomicU8>,
    pub web_accelerated: Arc<AtomicBool>,
    pub audio: Arc<super::playback::AudioControl>,
    pub connected: Receiver<io::Result<(UnixStream, Prepared)>>,
    pub completed: Arc<AtomicU64>,
    tx: SyncSender<Work>,
    cancelled: Arc<AtomicBool>,
    startup: Arc<OwnedFd>,
    cancel_wake: Arc<OwnedFd>,
}
impl Worker {
    pub(super) fn start(
        output: (u32, u32),
        node: PathBuf,
        selected: Option<Arc<super::selection::Selection>>,
    ) -> io::Result<Self> {
        let (connected_tx, connected) = mpsc::sync_channel(1);
        let (tx, rx) = mpsc::sync_channel(32);
        let cancelled = Arc::new(AtomicBool::new(false));
        let completed = Arc::new(AtomicU64::new(0));
        let web_accelerated = Arc::new(AtomicBool::new(false));
        let worker_web_accelerated = web_accelerated.clone();
        let audio = Arc::new(super::playback::AudioControl::new());
        let worker_audio = audio.clone();
        let cancel = cancelled.clone();
        let termination = Arc::new(AtomicU8::new(0));
        let terminated = termination.clone();
        let watermark = completed.clone();
        let startup = Arc::new(wake_fd()?);
        let cancel_wake = Arc::new(wake_fd()?);
        let startup_notify = startup.clone();
        let cancel_fd = cancel_wake.clone();
        // A lazy launch can originate on the RR render owner. Retire its
        // current promotion before creating an ordinary background helper;
        // normal frame admission can promote it again at the next frame.
        use oblivion_one::native::scheduling_qos;
        scheduling_qos::inhibit_render_worker_rt(scheduling_qos::render_rt_worker(unsafe {
            libc::gettid()
        }));
        scheduling_qos::spawn_background("typhon-wallpaper-host", move || {
            let _exit = Exit(terminated.clone());
            let startup_started = Instant::now();
            let (source, prepared) = match prepare(output, &node, selected.as_deref(), &cancel) {
                Ok(v) => v,
                Err(e) => {
                    let _ = connected_tx.send(Err(e));
                    wake(&startup_notify);
                    return;
                }
            };
            let prepared_at = Instant::now();
            worker_web_accelerated.store(source.web_accelerated, Ordering::Release);
            if cancel.load(Ordering::Acquire) {
                return;
            }
            if source.sandbox.is_none() && prepared.init.settings.iter().any(|(k,v)| k == "enable_audio" && matches!(v.as_str(),"true"|"1")) {
                worker_audio.set(super::playback::AudioState::Unverified);
            }
            let (socket, _scope, _child, drm) =
                match launch(source, node, &cancel, &cancel_fd, &terminated, worker_audio.clone()) {
                    Ok(v) => v,
                    Err(e) => {
                        let _ = connected_tx.send(Err(e));
                        wake(&startup_notify);
                        return;
                    }
                };
            eprintln!(
                "wallpaper startup: prepare_ms={} launch_connect_ms={}",
                prepared_at.duration_since(startup_started).as_millis(),
                prepared_at.elapsed().as_millis()
            );
            let guard = match socket.try_clone() {
                Ok(v) => v,
                Err(e) => {
                    let _ = connected_tx.send(Err(e));
                    wake(&startup_notify);
                    return;
                }
            };
            if connected_tx.send(Ok((socket, prepared))).is_err() {
                return;
            }
            wake(&startup_notify);
            if let Err(e) = releases(drm, rx, &cancel, &watermark)
                && !cancel.load(Ordering::Acquire)
            {
                eprintln!("wallpaper direct release worker: {e}");
            }
            let _ = guard.shutdown(std::net::Shutdown::Both);
        })?;
        Ok(Self {
            termination,
            web_accelerated,
            audio,
            connected,
            completed,
            tx,
            cancelled,
            startup,
            cancel_wake,
        })
    }
    pub(super) fn startup_fd(&self) -> i32 {
        self.startup.as_raw_fd()
    }
    pub(super) fn send(&self, work: Work) -> io::Result<()> {
        self.tx
            .try_send(work)
            .map_err(|_| io::Error::other("wallpaper host control queue closed or full"))
    }
}
impl Drop for Worker {
    fn drop(&mut self) {
        self.cancelled.store(true, Ordering::Release);
        wake(&self.cancel_wake);
    }
}

struct SocketDir(PathBuf);
impl Drop for SocketDir {
    fn drop(&mut self) {
        let _ = fs::remove_file(self.0.join("renderer.sock"));
        let _ = fs::remove_dir(&self.0);
    }
}
struct ChildGuard(Child);
impl Drop for ChildGuard {
    fn drop(&mut self) {
        // Keep the child unreaped while killing its private process group.
        // CEF may have descendants. Never target the compositor's group.
        let pid = self.0.id() as i32;
        // Give the renderer a bounded opportunity to close its GPU/CEF
        // resources. Keep the leader unreaped until the final group kill.
        unsafe {
            libc::kill(-pid, libc::SIGTERM);
        }
        let deadline = Instant::now() + Duration::from_millis(150);
        while Instant::now() < deadline && !child_exited(pid).unwrap_or(true) {
            std::thread::sleep(Duration::from_millis(10));
        }
        unsafe {
            libc::kill(-pid, libc::SIGKILL);
        }
        let _ = self.0.wait();
    }
}
// WNOWAIT preserves the process-group leader's PID until ChildGuard reaps it.
fn child_exited(pid: i32) -> io::Result<bool> {
    let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
    let rc = unsafe {
        libc::waitid(
            libc::P_PID,
            pid as libc::id_t,
            &mut info,
            libc::WEXITED | libc::WNOHANG | libc::WNOWAIT,
        )
    };
    if rc != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(unsafe { info.si_pid() } != 0)
}

fn launch(
    source: Source,
    node: PathBuf,
    cancelled: &AtomicBool,
    cancel_wake: &OwnedFd,
    terminated: &Arc<AtomicU8>,
    audio: Arc<super::playback::AudioControl>,
) -> io::Result<(UnixStream, Option<super::sandbox::Scope>, ChildGuard, File)> {
    let root = PathBuf::from(
        std::env::var_os("XDG_RUNTIME_DIR")
            .ok_or_else(|| io::Error::other("XDG_RUNTIME_DIR missing"))?,
    );
    let meta = fs::symlink_metadata(&root)?;
    if !root.is_absolute()
        || !meta.is_dir()
        || meta.uid() != unsafe { libc::geteuid() }
        || meta.mode() & 0o022 != 0
    {
        return Err(io::Error::other("unsafe wallpaper runtime directory"));
    }
    let path = root.join(format!(
        "typhon-wall-{}-{}",
        std::process::id(),
        NEXT_SOCKET.fetch_add(1, Ordering::Relaxed)
    ));
    fs::DirBuilder::new().mode(0o700).create(&path)?;
    let dir = SocketDir(path);
    let socket_path = dir.0.join("renderer.sock");
    let listener = UnixListener::bind(&socket_path)?;
    listener.set_nonblocking(true)?;
    let drm = OpenOptions::new().read(true).write(true).open(&node)?;
    let (mut cmd, identity, mut scope) = if let Some(profile) = &source.sandbox {
        let admission = super::sandbox::Admission::acquire(cancelled, cancel_wake)?;
        let (cmd, identity, mut scope) = super::sandbox::command(
            profile,
            &source.executable,
            &node,
            &dir.0,
            source.library_path.as_deref(),
            cancelled,
            audio,
        )?;
        scope.retain(source.lease.clone(), admission, terminated.clone());
        (cmd, Some(identity), Some(scope))
    } else {
        let mut cmd = Command::new(&source.executable);
        if let Some(path) = &source.library_path {
            cmd.env("LD_LIBRARY_PATH", path);
        }
        (cmd, None, None)
    };
    cmd.args(source.arguments)
        .arg("--ipc")
        .arg(&socket_path)
        .stdin(Stdio::null())
        .process_group(0);
    oblivion_one::process::prepare_child_signal_mask(&mut cmd);
    oblivion_one::native::scheduling_qos::prepare_child_scheduling(&mut cmd);
    let parent = std::process::id() as libc::pid_t;
    // The renderer must not outlive a crashed compositor/owner thread.
    // The post-fork hook uses only async-signal-safe syscalls.
    unsafe {
        cmd.pre_exec(move || {
            if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL, 0, 0, 0) != 0 {
                return Err(io::Error::last_os_error());
            }
            if libc::getppid() != parent {
                return Err(io::Error::other("wallpaper parent exited before exec"));
            }
            Ok(())
        });
    }
    if cancelled.load(Ordering::Acquire) {
        return Err(io::Error::new(
            io::ErrorKind::Interrupted,
            "wallpaper launch cancelled",
        ));
    }
    let child = ChildGuard(cmd.spawn()?);
    if let Some(scope) = &mut scope {
        scope.arm();
    }
    let deadline = Instant::now() + Duration::from_secs(8);
    let expected_pid = if let Some(identity) = identity {
        identity.child_pid(cancelled, cancel_wake)?
    } else {
        child.0.id() as i32
    };
    let pidfd = pidfd(child.0.id());
    while !cancelled.load(Ordering::Acquire) && Instant::now() < deadline {
        match listener.accept() {
            Ok((stream, _)) => {
                let mut cred: libc::ucred = unsafe { std::mem::zeroed() };
                let mut len = std::mem::size_of_val(&cred) as libc::socklen_t;
                if unsafe {
                    libc::getsockopt(
                        stream.as_raw_fd(),
                        libc::SOL_SOCKET,
                        libc::SO_PEERCRED,
                        (&mut cred as *mut libc::ucred).cast(),
                        &mut len,
                    )
                } != 0
                {
                    return Err(io::Error::last_os_error());
                }
                // The worker wrapper must exec the renderer, preserving PID.
                if cred.uid != unsafe { libc::geteuid() } || cred.pid != expected_pid {
                    continue;
                }
                return Ok((stream, scope, child, drm));
            }
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                if child_exited(child.0.id() as i32)? {
                    return Err(io::Error::other(
                        "wallpaper renderer exited before connection",
                    ));
                }
                let mut polls = [
                    libc::pollfd {
                        fd: listener.as_raw_fd(),
                        events: libc::POLLIN,
                        revents: 0,
                    },
                    libc::pollfd {
                        fd: cancel_wake.as_raw_fd(),
                        events: libc::POLLIN,
                        revents: 0,
                    },
                    libc::pollfd {
                        fd: pidfd.as_ref().map_or(-1, AsRawFd::as_raw_fd),
                        events: libc::POLLIN,
                        revents: 0,
                    },
                ];
                let ms = deadline
                    .saturating_duration_since(Instant::now())
                    .as_millis()
                    .clamp(1, 8000) as i32;
                let timeout = if pidfd.is_some() { ms } else { ms.min(100) };
                let rc =
                    unsafe { libc::poll(polls.as_mut_ptr(), polls.len() as libc::nfds_t, timeout) };
                if rc < 0 {
                    let e = io::Error::last_os_error();
                    if e.kind() != io::ErrorKind::Interrupted {
                        return Err(e);
                    }
                }
            }
            Err(e) => return Err(e),
        }
    }
    Err(io::Error::new(
        io::ErrorKind::TimedOut,
        "wallpaper renderer connect timeout",
    ))
}

#[derive(Default)]
struct Frontier<T> {
    completed: u64,
    pending: [Option<(u64, T)>; MAX_PENDING],
}
impl<T> Frontier<T> {
    fn insert(&mut self, point: u64, value: T) -> io::Result<()> {
        if point <= self.completed
            || point - self.completed > MAX_PENDING as u64
            || self.pending[point as usize % MAX_PENDING].is_some()
        {
            return Err(io::Error::other("invalid wallpaper release point"));
        }
        self.pending[point as usize % MAX_PENDING] = Some((point, value));
        Ok(())
    }
    fn next(&mut self) -> Option<(u64, T)> {
        let point = self.completed.checked_add(1)?;
        let entry = &mut self.pending[point as usize % MAX_PENDING];
        if entry.as_ref().is_some_and(|(p, _)| *p == point) {
            entry.take()
        } else {
            None
        }
    }
    fn commit(&mut self, point: u64) {
        self.completed = point;
    }
}

#[cfg(test)]
fn wait_fence(fd: &OwnedFd, cancelled: &AtomicBool) -> io::Result<()> {
    wait_fence_until(fd, cancelled, Instant::now() + RELEASE_TIMEOUT)
}
fn wait_fence_until(fd: &OwnedFd, cancelled: &AtomicBool, deadline: Instant) -> io::Result<()> {
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "wallpaper GPU release fence timed out",
            ));
        }
        if cancelled.load(Ordering::Acquire) {
            return Err(io::Error::new(
                io::ErrorKind::Interrupted,
                "wallpaper host cancelled",
            ));
        }
        let mut p = libc::pollfd {
            fd: fd.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        match unsafe { libc::poll(&mut p, 1, remaining.as_millis().clamp(1, 100) as i32) } {
            n if n > 0
                && p.revents & libc::POLLIN != 0
                && p.revents & (libc::POLLERR | libc::POLLNVAL) == 0 =>
            {
                return Ok(());
            }
            0 => {}
            n if n < 0 => {
                let e = io::Error::last_os_error();
                if e.kind() != io::ErrorKind::Interrupted {
                    return Err(e);
                }
            }
            _ => return Err(io::Error::other("invalid wallpaper GPU release fence")),
        }
    }
}

// Poll all owners' fences together. The already-signaled common case needs
// one syscall, not one syscall per output. No allocation for <=4 outputs.
fn wait_shared_fences(
    fences: &[OwnedFd],
    cancelled: &AtomicBool,
    deadline: Instant,
) -> io::Result<()> {
    match fences {
        [] => return Ok(()),
        [fd] => return wait_fence_until(fd, cancelled, deadline),
        _ => {}
    }
    let mut pending: smallvec::SmallVec<[libc::pollfd; 4]> = fences
        .iter()
        .map(|f| libc::pollfd {
            fd: f.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        })
        .collect();
    let mut remaining = pending.len();
    while remaining != 0 {
        if cancelled.load(Ordering::Acquire) {
            return Err(io::Error::new(
                io::ErrorKind::Interrupted,
                "wallpaper host cancelled",
            ));
        }
        let time = deadline.saturating_duration_since(Instant::now());
        if time.is_zero() {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "shared wallpaper GPU release fence timed out",
            ));
        }
        let rc = unsafe {
            libc::poll(
                pending.as_mut_ptr(),
                pending.len() as libc::nfds_t,
                time.as_millis().clamp(1, 100) as i32,
            )
        };
        if rc < 0 {
            let error = io::Error::last_os_error();
            if error.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(error);
        }
        if rc == 0 {
            continue;
        }
        for p in &mut pending {
            if p.fd < 0 || p.revents == 0 {
                continue;
            }
            if p.revents & libc::POLLIN == 0 || p.revents & (libc::POLLERR | libc::POLLNVAL) != 0 {
                return Err(io::Error::other(
                    "invalid shared wallpaper GPU release fence",
                ));
            }
            p.fd = -1;
            remaining -= 1;
        }
    }
    Ok(())
}

type ReleaseFences = smallvec::SmallVec<[OwnedFd; 4]>;

fn ready_without_wait(fences: &[OwnedFd]) -> io::Result<bool> {
    if fences.is_empty() {
        return Ok(true);
    }
    let mut polls: smallvec::SmallVec<[libc::pollfd; 4]> = fences
        .iter()
        .map(|fd| libc::pollfd {
            fd: fd.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        })
        .collect();
    let rc = unsafe { libc::poll(polls.as_mut_ptr(), polls.len() as libc::nfds_t, 0) };
    if rc < 0 {
        let e = io::Error::last_os_error();
        if e.kind() == io::ErrorKind::Interrupted {
            return Ok(false);
        }
        return Err(e);
    }
    if polls.iter().any(|p| {
        p.revents & (libc::POLLERR | libc::POLLNVAL) != 0
            || p.revents != 0 && p.revents & libc::POLLIN == 0
    }) {
        return Err(io::Error::other("invalid wallpaper GPU release fence"));
    }
    Ok(polls.iter().all(|p| p.revents & libc::POLLIN != 0))
}

// The initial point has already completed. Extend only over contiguous
// releases whose fences are ready now; never delay the initial signal to
// build a larger batch, and never skip a pending lease.
fn extend_ready_prefix(frontier: &mut Frontier<ReleaseFences>, first: u64) -> io::Result<u64> {
    frontier.commit(first);
    let mut last = first;
    while let Some((point, fences)) = frontier.next() {
        if !ready_without_wait(&fences)? {
            frontier.insert(point, fences)?;
            break;
        }
        frontier.commit(point);
        last = point;
    }
    Ok(last)
}

fn releases(
    drm: File,
    rx: Receiver<Work>,
    cancelled: &AtomicBool,
    completed: &AtomicU64,
) -> io::Result<()> {
    // Import into a dedicated DRM file; no handle alias with EGL's DRM file.
    let mut timeline = None;
    let mut frontier = Frontier::<ReleaseFences>::default();
    while let Ok(work) = rx.recv() {
        if cancelled.load(Ordering::Acquire) {
            break;
        }
        match work {
            Work::Timeline(fd) => {
                if timeline.is_some() {
                    return Err(io::Error::other("duplicate producer timeline"));
                }
                timeline =
                    Some(drm_ffi::syncobj::fd_to_handle(drm.as_fd(), fd.as_fd(), false)?.handle);
            }
            work => {
                let (point, fences) = match work {
                    Work::Release { point, fence } => (point, fence.into_iter().collect()),
                    Work::ReleaseShared { point, fences } => (point, fences),
                    Work::Timeline(_) => unreachable!(),
                };
                let handle = timeline.ok_or_else(|| io::Error::other("release before timeline"))?;
                frontier.insert(point, fences)?;
                while let Some((point, fences)) = frontier.next() {
                    // All render owners must finish before the producer may
                    // overwrite this slot. One absolute deadline for the group.
                    let deadline = Instant::now() + RELEASE_TIMEOUT;
                    wait_shared_fences(&fences, cancelled, deadline)?;
                    // A completed prefix is safe to signal; no CPU wait on EGL.
                    // GPU completion is established *before* publishing this
                    // watermark. Publish before the kernel wakes the producer:
                    // the producer may send a reused slot immediately after
                    // timeline_signal, even before that ioctl returns.
                    // On ioctl failure the session is shut down, not retried.
                    let through = extend_ready_prefix(&mut frontier, point)?;
                    if cancelled.load(Ordering::Acquire) {
                        return Ok(());
                    }
                    completed.store(through, Ordering::Release);
                    drm_ffi::syncobj::timeline_signal(drm.as_fd(), &[handle], &[through])?;
                }
            }
        }
    }
    // Closing the dedicated DRM file destroys its imported handle.
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn frontier_never_skips_live_lease() {
        let mut f = Frontier::default();
        f.insert(2, "second").unwrap();
        assert!(f.next().is_none());
        f.insert(1, "first").unwrap();
        assert!(f.insert(2, "duplicate").is_err());
        assert_eq!(f.next(), Some((1, "first")));
        f.commit(1);
        assert_eq!(f.next(), Some((2, "second")));
        f.commit(2);
        assert!(f.insert(1, "stale").is_err());
        assert!(f.insert(19, "too far").is_err());
        for point in 3..100 {
            f.insert(point, "wrap").unwrap();
            assert_eq!(f.next(), Some((point, "wrap")));
            f.commit(point);
        }
    }
    #[test]
    fn batch_stops_at_first_unsignaled_or_missing_point() {
        use std::os::fd::FromRawFd;
        let make = |value| {
            let fd = unsafe { libc::eventfd(value, libc::EFD_CLOEXEC | libc::EFD_NONBLOCK) };
            assert!(fd >= 0);
            unsafe { OwnedFd::from_raw_fd(fd) }
        };
        let mut f = Frontier::<ReleaseFences>::default();
        f.insert(2, smallvec::smallvec![make(1), make(1)]).unwrap();
        let blocked = make(0);
        let signal = blocked.try_clone().unwrap();
        f.insert(3, smallvec::smallvec![blocked]).unwrap();
        f.insert(4, ReleaseFences::new()).unwrap();
        f.insert(6, ReleaseFences::new()).unwrap();
        assert_eq!(extend_ready_prefix(&mut f, 1).unwrap(), 2);
        let value = 1u64;
        assert_eq!(
            unsafe { libc::write(signal.as_raw_fd(), (&value as *const u64).cast(), 8) },
            8
        );
        let (point, fences) = f.next().unwrap();
        assert_eq!(point, 3);
        assert!(ready_without_wait(&fences).unwrap());
        assert_eq!(extend_ready_prefix(&mut f, point).unwrap(), 4);
        assert!(f.next().is_none());
    }
    #[test]
    fn shared_wait_requires_every_fence() {
        use std::os::fd::FromRawFd;
        let fences: Vec<_> = [1, 0]
            .into_iter()
            .map(|value| {
                let fd = unsafe { libc::eventfd(value, libc::EFD_CLOEXEC | libc::EFD_NONBLOCK) };
                assert!(fd >= 0);
                unsafe { OwnedFd::from_raw_fd(fd) }
            })
            .collect();
        let cancel = AtomicBool::new(false);
        let deadline = Instant::now() + Duration::from_millis(10);
        assert_eq!(
            wait_shared_fences(&fences, &cancel, deadline)
                .unwrap_err()
                .kind(),
            io::ErrorKind::TimedOut
        );
        let value = 1u64;
        assert_eq!(
            unsafe { libc::write(fences[1].as_raw_fd(), (&value as *const u64).cast(), 8) },
            8
        );
        assert!(
            wait_shared_fences(&fences, &cancel, Instant::now() + Duration::from_secs(1)).is_ok()
        );
    }
    #[test]
    fn fence_deadline_and_cancel_are_bounded() {
        use std::os::fd::FromRawFd;
        let raw = unsafe { libc::eventfd(0, libc::EFD_CLOEXEC) };
        assert!(raw >= 0);
        let fd = unsafe { OwnedFd::from_raw_fd(raw) };
        let cancel = AtomicBool::new(false);
        let result = wait_fence_until(&fd, &cancel, Instant::now() + Duration::from_millis(10));
        assert_eq!(result.unwrap_err().kind(), io::ErrorKind::TimedOut);
        cancel.store(true, Ordering::Release);
        assert_eq!(
            wait_fence(&fd, &cancel).unwrap_err().kind(),
            io::ErrorKind::Interrupted
        );
    }
}
