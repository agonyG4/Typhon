//! Fail-closed outer sandbox for signed OWE packages. The CEF-internal
//! sandbox is unavailable in the upstream minimal distribution.
use std::{
    io,
    io::Read,
    os::fd::{AsRawFd, FromRawFd, OwnedFd},
    os::unix::process::CommandExt,
    path::{Path, PathBuf},
    process::Command,
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};
#[derive(Clone, Debug)]
pub(super) struct Profile {
    pub root: PathBuf,
    pub project: PathBuf,
    pub assets: Option<PathBuf>,
    pub network: bool,
    pub audio_playback: bool,
    pub scene_cache: bool,
    pub cache_permissions: Option<super::selection::Permissions>,
}
// Admission is process-local; at most two heavy engines may be alive,
// including during startup and cleanup. No allocations when unused.
static ACTIVE: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
pub(super) struct Admission;
impl Admission {
    pub fn acquire(cancelled: &AtomicBool, cancel_fd: &OwnedFd) -> io::Result<Self> {
        if cancelled.load(Ordering::Acquire) {
            return Err(io::Error::new(
                io::ErrorKind::Interrupted,
                "wallpaper admission cancelled",
            ));
        }
        retry_quarantines();
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            if cancelled.load(Ordering::Acquire) {
                return Err(io::Error::new(
                    io::ErrorKind::Interrupted,
                    "wallpaper admission cancelled",
                ));
            }
            if ACTIVE
                .fetch_update(Ordering::AcqRel, Ordering::Acquire, |n| {
                    (n < 2).then_some(n + 1)
                })
                .is_ok()
            {
                return Ok(Self);
            }
            if Instant::now() >= deadline {
                return Err(io::Error::other(
                    "wallpaper engine resource budget exhausted",
                ));
            }
            // Bounded only during contention, never an idle polling worker.
            let mut fd = libc::pollfd {
                fd: cancel_fd.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            };
            let rc = unsafe { libc::poll(&mut fd, 1, 10) };
            if rc < 0 && io::Error::last_os_error().kind() != io::ErrorKind::Interrupted {
                return Err(io::Error::last_os_error());
            }
            if fd.revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL) != 0 {
                return Err(io::Error::other("wallpaper admission wake fd failed"));
            }
        }
    }
}
impl Drop for Admission {
    fn drop(&mut self) {
        ACTIVE.fetch_sub(1, Ordering::Release);
    }
}
pub(super) struct Scope {
    unit: String,
    armed: bool,
    playback: Option<super::playback::Supervisor>,
    // Field drop order matters: do not admit a replacement until the
    // previous scope has relinquished its writable cache and generation.
    cache: Option<super::cache::CacheLease>,
    lease: Option<std::sync::Arc<std::fs::File>>,
    admission: Option<Admission>,
    termination: Option<std::sync::Arc<std::sync::atomic::AtomicU8>>,
}
impl Scope {
    pub(super) fn retain(
        &mut self,
        lease: Option<std::sync::Arc<std::fs::File>>,
        admission: Admission,
        termination: std::sync::Arc<std::sync::atomic::AtomicU8>,
    ) {
        self.lease = lease;
        self.admission = Some(admission);
        self.termination = Some(termination);
    }
    pub(super) fn arm(&mut self) {
        self.armed = true;
    }

    fn new() -> Self {
        static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        Self {
            armed: false,
            playback: None,
            lease: None,
            admission: None,
            cache: None,
            termination: None,
            unit: format!(
                "astrea-wallpaper-{}-{}.scope",
                std::process::id(),
                SEQ.fetch_add(1, Ordering::Relaxed)
            ),
        }
    }
}
impl Drop for Scope {
    fn drop(&mut self) {
        self.playback.take();
        if !self.armed {
            return;
        }
        if !cleanup_scope(&self.unit) {
            if let Some(t) = &self.termination {
                t.store(2, Ordering::Release);
            }
            // Preserve both guards after an uncertain stop. A later engine
            // admission can retry the cleanup, without an idle polling thread.
            let pending = Quarantine {
                unit: self.unit.clone(),
                _lease: self.lease.take(),
                _admission: self.admission.take(),
                _cache: self.cache.take(),
                termination: self.termination.take(),
            };
            QUARANTINES
                .get_or_init(Default::default)
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push(pending);
            eprintln!(
                "wallpaper scope cleanup unconfirmed; generation quarantined: {}",
                self.unit
            );
        }
    }
}
struct Quarantine {
    unit: String,
    _cache: Option<super::cache::CacheLease>,
    _lease: Option<std::sync::Arc<std::fs::File>>,
    _admission: Option<Admission>,
    termination: Option<std::sync::Arc<std::sync::atomic::AtomicU8>>,
}
static QUARANTINES: std::sync::OnceLock<std::sync::Mutex<Vec<Quarantine>>> =
    std::sync::OnceLock::new();
fn retry_quarantines() {
    let Some(queue) = QUARANTINES.get() else {
        return;
    };
    let pending = std::mem::take(&mut *queue.lock().unwrap_or_else(|e| e.into_inner()));
    for item in pending {
        if cleanup_scope(&item.unit) {
            if let Some(t) = &item.termination {
                t.store(1, Ordering::Release);
            }
        } else {
            queue.lock().unwrap_or_else(|e| e.into_inner()).push(item);
        }
    }
}
fn cleanup_scope(unit: &str) -> bool {
    // Explicitly stop the whole cgroup, not only the original process
    // group. A CEF descendant may have called setsid().
    let result = Command::new("/usr/bin/timeout")
        .args([
            "-k",
            "1s",
            "4s",
            "/usr/bin/systemctl",
            "--user",
            "stop",
            unit,
        ])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status();
    // A successfully collected unit is also reported as not-found.
    let confirmed = result.is_ok_and(|s| s.success())
        || Command::new("/usr/bin/timeout")
            .args([
                "2s",
                "/usr/bin/systemctl",
                "--user",
                "show",
                unit,
                "-p",
                "LoadState",
                "-p",
                "ActiveState",
                "-p",
                "ControlGroup",
            ])
            .output()
            .is_ok_and(|o| {
                let v = String::from_utf8_lossy(&o.stdout);
                v.lines().any(|l| l == "LoadState=not-found")
                    || (o.status.success()
                        && v.lines().any(|l| l == "ActiveState=inactive")
                        && v.lines().any(|l| l == "ControlGroup="))
            });
    confirmed
}
pub(super) struct Identity {
    read: OwnedFd,
    write: OwnedFd,
}
impl Identity {
    fn new() -> io::Result<Self> {
        let mut fds = [-1; 2];
        if unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC | libc::O_NONBLOCK) } != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Self {
            read: unsafe { OwnedFd::from_raw_fd(fds[0]) },
            write: unsafe { OwnedFd::from_raw_fd(fds[1]) },
        })
    }
    pub fn child_pid(self, cancelled: &AtomicBool, cancel_fd: &OwnedFd) -> io::Result<i32> {
        drop(self.write);
        let mut file = std::fs::File::from(self.read);
        let deadline = Instant::now() + Duration::from_secs(8);
        let mut bytes = Vec::new();
        let mut buf = [0u8; 1024];
        loop {
            if cancelled.load(Ordering::Acquire) || Instant::now() >= deadline {
                return Err(super::invalid("sandbox identity timeout"));
            }
            match file.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    bytes.extend_from_slice(&buf[..n]);
                    if bytes.len() > 4096 {
                        return Err(super::invalid("sandbox identity exceeds limit"));
                    }
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                    let mut fds = [
                        libc::pollfd {
                            fd: file.as_raw_fd(),
                            events: libc::POLLIN,
                            revents: 0,
                        },
                        libc::pollfd {
                            fd: cancel_fd.as_raw_fd(),
                            events: libc::POLLIN,
                            revents: 0,
                        },
                    ];
                    let ms = deadline
                        .saturating_duration_since(Instant::now())
                        .as_millis()
                        .clamp(1, 8000) as i32;
                    let rc = unsafe { libc::poll(fds.as_mut_ptr(), 2, ms) };
                    if rc < 0 && io::Error::last_os_error().kind() != io::ErrorKind::Interrupted {
                        return Err(io::Error::last_os_error());
                    }
                    if fds[1].revents != 0 {
                        return Err(super::invalid("sandbox startup cancelled"));
                    }
                }
                Err(e) => return Err(e),
            }
        }
        let data: serde_json::Value = serde_json::from_slice(&bytes).map_err(io::Error::other)?;
        data.get("child-pid")
            .and_then(|v| v.as_i64())
            .and_then(|v| i32::try_from(v).ok())
            .filter(|v| *v > 1)
            .ok_or_else(|| super::invalid("missing sandbox child PID"))
    }
}
fn bind(c: &mut Command, kind: &str, path: &Path) {
    c.arg(kind).arg(path).arg(path);
}
pub(super) fn command(
    profile: &Profile,
    exe: &Path,
    node: &Path,
    socket_dir: &Path,
    library_path: Option<&Path>,
    cancelled: &AtomicBool,
    audio: std::sync::Arc<super::playback::AudioControl>,
) -> io::Result<(Command, Identity, Scope)> {
    let identity = Identity::new()?;
    let mut scope = Scope::new();
    // A transient user scope limits the entire process tree, including CEF
    // subprocesses. Fail closed if the user manager cannot create the scope.
    let mut c = Command::new("/usr/bin/systemd-run");
    c.args([
        "--user",
        "--scope",
        "--quiet",
        "--collect",
        "--unit",
        &scope.unit,
        "--property=TimeoutStopSec=2s",
        "--property=MemoryMax=4G",
        "--property=MemorySwapMax=512M",
        "--property=TasksMax=256",
        "--property=CPUQuota=400%",
        "--",
        "/usr/bin/bwrap",
    ]);
    c.args([
        "--unshare-all",
        "--as-pid-1",
        "--die-with-parent",
        "--cap-drop",
        "ALL",
        "--clearenv",
        "--proc",
        "/proc",
        "--dev",
        "/dev",
        "--tmpfs",
        "/tmp",
        "--tmpfs",
        "/dev/shm",
        "--dir",
        "/tmp/home",
        "--dir",
        "/tmp/runtime",
        "--setenv",
        "HOME",
        "/tmp/home",
        "--setenv",
        "XDG_RUNTIME_DIR",
        "/tmp/runtime",
        "--setenv",
        "XDG_CACHE_HOME",
        "/tmp/home/cache",
        "--setenv",
        "XDG_CONFIG_HOME",
        "/tmp/home/config",
        "--setenv",
        "PATH",
        "/usr/bin",
        "--setenv",
        "LANG",
        "C.UTF-8",
        "--setenv",
        "OWE_WINDOW_BACKEND",
        "headless",
    ]);
    if profile.audio_playback {
        use super::playback::{AudioState, Playback, Supervisor};
        audio.set(AudioState::Starting);
        match Playback::start_private(socket_dir, cancelled) {
            Ok(playback) => {
                let socket = playback.socket();
                match Supervisor::start(playback, audio.clone()) {
                    Ok(supervisor) => {
                        c.args(["--dir", "/tmp/runtime/pulse", "--ro-bind"])
                            .arg(socket).arg("/tmp/runtime/pulse/native")
                            .args(["--setenv", "PULSE_SERVER", "unix:/tmp/runtime/pulse/native"]);
                        scope.playback = Some(supervisor);
                    }
                    Err(error) => {
                        audio.set(AudioState::Unavailable);
                        eprintln!("wallpaper audio supervisor unavailable: {error}");
                    }
                }
            }
            Err(error) => {
                audio.set(AudioState::Unavailable);
                eprintln!("wallpaper isolated playback unavailable: {error}");
            }
        }
    }
    if profile.network {
        c.arg("--share-net");
    }
    if profile.scene_cache
        && let Ok(cache) = super::cache::CacheLease::acquire(profile, node)
    {
        c.arg("--bind").arg(cache.path()).arg("/tmp/home/cache");
        // NVIDIA's Vulkan pipeline cache can use the same private domain.
        c.args(["--setenv", "__GL_SHADER_DISK_CACHE_PATH", "/tmp/home/cache"]);
        c.args(["--setenv", "ASTREA_SCENE_PIPELINE_CACHE", "1"]);
        scope.cache = Some(cache);
    }
    bind(&mut c, "--ro-bind", Path::new("/usr"));
    for path in [
        "/lib",
        "/lib64",
        "/bin",
        "/sbin",
        "/sys",
        "/etc/ld.so.cache",
        "/etc/ld.so.conf",
        "/etc/fonts",
        "/etc/vulkan",
        "/etc/drirc",
        "/etc/ssl/certs",
        "/etc/localtime",
        "/etc/nsswitch.conf",
        "/etc/resolv.conf",
        "/etc/hosts",
    ] {
        bind(&mut c, "--ro-bind-try", Path::new(path));
    }
    for path in [&profile.root, &profile.project] {
        bind(&mut c, "--ro-bind", path);
    }
    if let Some(assets) = &profile.assets {
        bind(&mut c, "--ro-bind", assets);
    }
    bind(&mut c, "--ro-bind", socket_dir);
    bind(&mut c, "--dev-bind", node);
    // NVIDIA's userspace Vulkan driver also opens its private character
    // devices. Expose GPU devices only, never input, cameras or host IPC.
    for entry in std::fs::read_dir("/dev")? {
        let entry = entry?;
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if matches!(
            name.as_ref(),
            "nvidiactl" | "nvidia-uvm" | "nvidia-uvm-tools"
        ) || name
            .strip_prefix("nvidia")
            .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
        {
            use std::os::unix::fs::FileTypeExt;
            if entry.file_type()?.is_char_device() {
                bind(&mut c, "--dev-bind", &entry.path());
            }
        }
    }
    if let Some(path) = library_path {
        c.arg("--setenv").arg("LD_LIBRARY_PATH").arg(path);
    }
    let fd = identity.write.as_raw_fd();
    c.arg("--info-fd").arg(fd.to_string()).arg("--").arg(exe);
    unsafe {
        c.pre_exec(move || {
            if libc::fcntl(fd, libc::F_SETFD, 0) < 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        });
    }
    Ok((c, identity, scope))
}

#[cfg(test)]
mod admission_tests {
    use super::*;
    use std::sync::Arc;

    #[test]
    fn admission_waits_for_cleanup_and_cancels_without_leaking() {
        let fd = unsafe { libc::eventfd(0, libc::EFD_CLOEXEC | libc::EFD_NONBLOCK) };
        assert!(fd >= 0);
        let fd = unsafe { OwnedFd::from_raw_fd(fd) };
        let cancelled = AtomicBool::new(true);
        let start = Instant::now();
        assert!(
            matches!(Admission::acquire(&cancelled, &fd), Err(e) if e.kind() == io::ErrorKind::Interrupted)
        );
        assert!(start.elapsed() < Duration::from_secs(1));
        cancelled.store(false, Ordering::Release);
        let first = Admission::acquire(&cancelled, &fd).unwrap();
        let second = Admission::acquire(&cancelled, &fd).unwrap();
        std::thread::scope(|s| {
            s.spawn(move || {
                std::thread::sleep(Duration::from_millis(30));
                drop(second);
            });
            let start = Instant::now();
            let replacement = Admission::acquire(&cancelled, &fd).unwrap();
            assert!(start.elapsed() >= Duration::from_millis(20));
            drop(replacement);
        });
        let second = Admission::acquire(&cancelled, &fd).unwrap();
        let cancel = Arc::new(AtomicBool::new(false));
        std::thread::scope(|s| {
            let signal = cancel.clone();
            let raw = fd.as_raw_fd();
            s.spawn(move || {
                std::thread::sleep(Duration::from_millis(20));
                signal.store(true, Ordering::Release);
                let one = 1u64;
                unsafe { libc::write(raw, (&one as *const u64).cast(), 8) };
            });
            assert!(
                matches!(Admission::acquire(&cancel, &fd), Err(e) if e.kind() == io::ErrorKind::Interrupted)
            );
        });
        drop((first, second));
        assert_eq!(ACTIVE.load(Ordering::Acquire), 0);
    }
}
