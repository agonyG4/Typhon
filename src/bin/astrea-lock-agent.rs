//! Session-local logind bridge for a qualified ext-session-lock client.
//! No passwords, privileged operations, or unlock command in the agent.
use async_io::{Async, Timer};
use futures_lite::{
    StreamExt,
    future::{block_on, race},
};
use std::{
    io,
    os::{
        fd::{AsRawFd, FromRawFd, OwnedFd},
        unix::{
            fs::MetadataExt,
            net::UnixStream,
            process::CommandExt,
        },
    },
    path::{Path, PathBuf},
    process::{Child, Command, ExitStatus, Stdio},
    time::{Duration, Instant},
};
use zbus::{Proxy, zvariant::OwnedObjectPath};
type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
fn trusted(p: &Path, executable: bool) -> bool {
    p.canonicalize().is_ok_and(|c| c == p)
        && p.ancestors().enumerate().all(|(i, a)| {
            std::fs::symlink_metadata(a).is_ok_and(|m| {
                m.uid() == 0
                    && m.mode() & 0o022 == 0
                    && if i == 0 {
                        m.is_file()
                            && (!executable || (m.mode() & 0o111 != 0 && m.mode() & 0o6000 == 0))
                    } else {
                        m.is_dir()
                    }
            })
        })
}
fn locker_program() -> Result<PathBuf> {
    let own = std::env::current_exe()?;
    let native = own.with_file_name("astrea-lock");
    let backend = own.with_file_name("astrea-login-backend");
    if trusted(&native, true)
        && trusted(&backend, true)
        && trusted(Path::new("/etc/pam.d/astrea-lock"), false)
    {
        return Ok(native);
    }
    Err(io::Error::other("trusted native astrea-lock, authentication backend or PAM policy unavailable").into())
}
use oblivion_one::lock_intent::LockIntent;
fn memory_allows_prewarm() -> bool {
    let Ok(info) = std::fs::read_to_string("/proc/meminfo") else { return false; };
    let get = |key: &str| info.lines().find_map(|line| line.strip_prefix(key)
        .and_then(|v| v.split_whitespace().next()?.parse::<u64>().ok()));
    get("MemAvailable:").zip(get("MemTotal:"))
        .is_some_and(|(available,total)| available > (total / 20).clamp(256 * 1024,1024 * 1024))
}

struct Locker {
    child: Child,
    exit: Async<OwnedFd>,
    ready: Async<UnixStream>,
    program: PathBuf,
    executable: std::fs::File,
    sdk: Vec<(PathBuf, std::fs::File)>,
    warm_ready: bool,
    warm_deadline: Instant,
}
impl Locker {
    fn spawn(software_renderer: bool, prewarm: bool) -> Result<Self> {
        let program = locker_program()?;
        let (a, b) = UnixStream::pair()?;
        let fd = b.as_raw_fd();
        let ready = Async::new(a)?;
        // The agent opens the Wayland connection itself. The compositor sees
        // the supervised agent's peer credentials, not an arbitrary client.
        // Only the locker inherits the connected endpoint; no public path is
        // passed to the native frontend.
        let display = std::env::var_os("WAYLAND_DISPLAY")
            .ok_or_else(|| io::Error::other("missing Wayland display"))?;
        let display = PathBuf::from(display);
        let socket = if display.is_absolute() { display }
            else { oblivion_one::xdg_runtime_dir()?.join(display) };
        let wayland = UnixStream::connect(socket)?;
        let wayland_fd = wayland.as_raw_fd();
        let executable = std::fs::File::open(&program)?;
        let mut sdk = Vec::new();
        if let Some(prefix) = program.parent().and_then(Path::parent) {
            for name in ["libAstreaSDKCore.so", "libAstreaSDKSystem.so"] {
                let path = prefix.join("lib").join(name);
                if let Ok(file) = std::fs::File::open(&path) { sdk.push((path, file)); }
            }
        }
        let mut cmd = Command::new(&program);
        cmd.args(["--ready-fd", &fd.to_string()])
            .env("WAYLAND_SOCKET", wayland_fd.to_string())
            .env("ASTREA_LOCK_AGENT_WAYLAND", "1")
            .env_remove("WAYLAND_DISPLAY")
            .env_remove("DISPLAY")
            .env_remove("QT_PLUGIN_PATH")
            .env_remove("QML_IMPORT_PATH")
            .env_remove("QML2_IMPORT_PATH")
            .env_remove("LD_PRELOAD")
            .env_remove("LD_LIBRARY_PATH")
            .env_remove("WAYLAND_DEBUG")
            .stdin(Stdio::null());
        cmd.env("ASTREA_LOCK_WATCHDOG", "1");
        if software_renderer {
            cmd.arg("--software-renderer");
        } else if prewarm {
            cmd.arg("--prewarm");
        }
        let parent = std::process::id();
        unsafe {
            cmd.pre_exec(move || {
                if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL, 0, 0, 0) != 0
                    || libc::getppid() != parent as i32
                    || libc::fcntl(fd, libc::F_SETFD, 0) < 0
                    || libc::fcntl(wayland_fd, libc::F_SETFD, 0) < 0
                {
                    return Err(io::Error::last_os_error());
                }
                Ok(())
            });
        }
        let mut child = cmd.spawn()?;
        drop(b);
        drop(wayland);
        let raw = unsafe { libc::syscall(libc::SYS_pidfd_open, child.id() as libc::pid_t, 0u32) };
        if raw < 0 {
            let error = io::Error::last_os_error();
            let _ = child.kill();
            let _ = child.wait();
            return Err(error.into());
        }
        let exit = match Async::new(unsafe { OwnedFd::from_raw_fd(raw as i32) }) {
            Ok(fd) => fd,
            Err(error) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(error.into());
            }
        };
        Ok(Self { child, exit, ready, program, executable, sdk,
            warm_ready: false, warm_deadline: Instant::now() + Duration::from_secs(4) })
    }
    fn current_version(&self) -> bool {
        fn matches(path: &Path, file: &std::fs::File) -> bool {
            std::fs::metadata(path).ok().zip(file.metadata().ok())
                .is_some_and(|(a,b)| a.dev()==b.dev() && a.ino()==b.ino())
        }
        matches(&self.program, &self.executable)
            && self.sdk.iter().all(|(path,file)| matches(path,file))
    }
    async fn read_status(&self) -> io::Result<u8> {
        use std::io::Read;
        let mut byte = [0u8;1];
        let count = self.ready.read_with(|mut socket| socket.read(&mut byte)).await?;
        if count != 1 { return Err(io::ErrorKind::UnexpectedEof.into()); }
        Ok(byte[0])
    }
    async fn warm_status(&self) -> bool {
        let remaining = self.warm_deadline.saturating_duration_since(Instant::now());
        race(async { self.read_status().await.ok()==Some(b'W') },
             async { Timer::after(remaining).await; false }).await
    }
    async fn activate(&self) -> Result<()> {
        use std::io::Write;
        let count = self.ready.write_with(|mut socket| socket.write(b"L")).await?;
        if count != 1 { return Err(io::Error::other("warm locker activation failed").into()); }
        Ok(())
    }
    async fn confirmed(&self) -> Result<Option<bool>> {
        let wait = async {
            let mut watchdog = false;
            loop {
                match self.read_status().await? {
                    b'H' if !watchdog => watchdog = true,
                    b'\n' => return Ok::<Option<bool>,io::Error>(Some(watchdog)),
                    _ => return Ok(None),
                }
            }
        };
        Ok(race(wait, async {
            Timer::after(Duration::from_secs(10)).await;
            Ok(None)
        }).await?)
    }
    async fn watchdog(&self) -> io::Result<()> {
        monitor_status(&self.ready, Duration::from_secs(5), Duration::from_secs(8)).await
    }
    async fn wait(&mut self) -> Result<ExitStatus> {
        self.exit.readable().await?;
        Ok(self.child.wait()?)
    }
}
async fn monitor_status(socket: &Async<UnixStream>, first: Duration, heartbeat: Duration) -> io::Result<()> {
        // Protocol confirmation proves the desktop is hidden, not that the
        // GUI drew a frame. Require both GUI responsiveness and first frame.
        use std::io::Read;
        let first_frame_deadline = Instant::now() + first;
        let mut frame = false;
        loop {
            let timeout = if frame { heartbeat }
                else { heartbeat.min(first_frame_deadline.saturating_duration_since(Instant::now())) };
            let status = race(async {
                let mut byte = [0u8;1];
                let n = socket.read_with(|mut s| s.read(&mut byte)).await?;
                if n == 1 { Ok::<u8,io::Error>(byte[0]) } else { Err(io::ErrorKind::UnexpectedEof.into()) }
            }, async {
                Timer::after(timeout).await;
                Err(io::ErrorKind::TimedOut.into())
            }).await?;
            match status {
                b'F' | b'N' => frame = true,
                b'P' => {},
                _ => return Err(io::Error::other("invalid lock watchdog status")),
            }
            if !frame && Instant::now() >= first_frame_deadline {
                return Err(io::Error::other("first lock frame timed out"));
            }
        }
}
impl Drop for Locker {
    fn drop(&mut self) {
        if self.child.try_wait().ok().flatten().is_none() {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}
async fn set_hint(session: &Proxy<'_>, locked: bool) -> Result<()> {
    session.call_method("SetLockedHint", &(locked,)).await?;
    Ok(())
}
async fn sleep_delay(manager: &Proxy<'_>) -> Result<zbus::zvariant::OwnedFd> {
    // A delay inhibitor is bounded by logind's InhibitDelayMaxSec.
    // It is not a permanent sleep prohibition.
    Ok(manager
        .call(
            "Inhibit",
            &(
                "sleep",
                "Astrea",
                "Wait for safe lock presentation",
                "delay",
            ),
        )
        .await?)
}
async fn run() -> Result<()> {
    if unsafe { libc::geteuid() } == 0 || std::env::var_os("WAYLAND_DISPLAY").is_none() {
        return Err(io::Error::other("requires an unprivileged Wayland session").into());
    }
    let connection = zbus::connection::Builder::system()?
        .method_timeout(Duration::from_secs(3))
        .build()
        .await?;
    let manager:Proxy<'_>=zbus::proxy::Builder::new(&connection)
        .destination("org.freedesktop.login1")?
        .path("/org/freedesktop/login1")?
        .interface("org.freedesktop.login1.Manager")?
        .cache_properties(zbus::proxy::CacheProperties::No)
        .build().await?;
    let path: OwnedObjectPath = manager
        .call("GetSessionByPID", &(std::process::id(),))
        .await?;
    let session = Proxy::new(
        &connection,
        "org.freedesktop.login1",
        path,
        "org.freedesktop.login1.Session",
    )
    .await?;
    let (uid, _): (u32, OwnedObjectPath) = session.get_property("User").await?;
    if uid != unsafe { libc::geteuid() }
        || session.get_property::<String>("Class").await? != "user"
        || session.get_property::<String>("Type").await? != "wayland"
        || session.get_property::<bool>("Remote").await?
    {
        return Err(io::Error::other("not the current local desktop session").into());
    }
    let mut locks = session.receive_signal("Lock").await?;
    let mut sleeps = manager.receive_signal("PrepareForSleep").await?;
    let mut inhibitor = sleep_delay(&manager).await.ok();
    if inhibitor.is_none() {
        eprintln!("astrea-lock-agent: sleep delay inhibitor unavailable");
    }
    let session_id: String = session.get_property("Id").await?;
    let intent = LockIntent::new(&session_id)?;
    let watch = intent.watch()?;
    intent.retire_ready()?;
    let mut pending = intent.pending() || session.get_property::<bool>("LockedHint").await?;
    // Reconnect after a bus failure even if the sleep signal was missed.
    let mut sleeping = manager
        .get_property::<bool>("PreparingForSleep")
        .await
        .unwrap_or(true);
    pending |= sleeping;
    enum Event {
        Lock(bool),
        Local(io::Result<()>),
        WarmStart,
        WarmReady(bool),
        WarmExit,
        WatchdogFailed,
        Sleep(Option<zbus::Message>),
        Exit,
    }
    macro_rules! retry_wait {
        ($attempt:expr) => {{
            let mut timer = std::pin::pin!(Timer::after(Duration::from_secs(if $attempt < 3 {
                1
            } else {
                15
            })));
            loop {
                enum RetryEvent {
                    Elapsed,
                    Sleep(Option<zbus::Message>),
                    Lock(bool),
                }
                match race(
                    async {
                        timer.as_mut().await;
                        RetryEvent::Elapsed
                    },
                    race(async { RetryEvent::Sleep(sleeps.next().await) }, async {
                        RetryEvent::Lock(locks.next().await.is_some())
                    }),
                )
                .await
                {
                    RetryEvent::Elapsed => break,
                    RetryEvent::Sleep(Some(message)) => {
                        sleeping = message.body().deserialize::<bool>()?;
                        if !sleeping {
                            inhibitor = sleep_delay(&manager).await.ok();
                        }
                        // Attempt immediately when sleep preparation starts.
                        if sleeping {
                            break;
                        }
                    }
                    RetryEvent::Lock(true) => {}
                    _ => return Err(io::Error::other("logind signal stream closed").into()),
                }
            }
        }};
    }
    // One idle process at most; defer warmup so desktop login wins CPU/GPU.
    // It owns no lock role or surface, and is consumed by exactly one lock.
    let mut warm: Option<Locker> = None;
    let mut warm_enabled = std::env::var_os("ASTREA_LOCK_PREWARM").as_deref()
        != Some(std::ffi::OsStr::new("0"));
    loop {
        if !pending {
            intent.publish_ready()?;
            let event = race(
                race(async { Event::Local(intent.wait(&watch).await) },
                    race(async { Event::Lock(locks.next().await.is_some()) },
                         async { Event::Sleep(sleeps.next().await) })),
                async {
                    if let Some(locker) = warm.as_mut() {
                        if !locker.warm_ready {
                            Event::WarmReady(locker.warm_status().await)
                        } else {
                            // Refresh stale executables/libs and release idle
                            // memory periodically without polling every second.
                            race(async { let _ = locker.wait().await; Event::WarmExit },
                                 async { Timer::after(Duration::from_secs(30)).await; Event::WarmStart }).await
                        }
                    } else if warm_enabled {
                        Timer::after(Duration::from_secs(5)).await;
                        Event::WarmStart
                    } else {
                        std::future::pending::<Event>().await
                    }
                }
            ).await;
            intent.retire_ready()?;
            match event {
                Event::Local(result) => { result?; pending = true; }
                Event::WarmStart => {
                    if !memory_allows_prewarm() {
                        warm.take();
                        // Do not repeatedly spawn under pressure. Cold GPU
                        // remains available for the actual lock request.
                        warm_enabled = false;
                        continue;
                    }
                    if warm.as_ref().is_some_and(|locker| locker.current_version()) { continue; }
                    warm.take();
                    match Locker::spawn(false, true) {
                        Ok(locker) => warm = Some(locker),
                        Err(error) => {
                            eprintln!("astrea-lock-agent: prewarm unavailable: {error}");
                            warm_enabled = false;
                        }
                    }
                }
                Event::WarmReady(ok) => {
                    if ok {
                        if let Some(locker) = warm.as_mut() { locker.warm_ready = true; }
                    } else {
                        warm.take();
                        warm_enabled = false;
                        eprintln!("astrea-lock-agent: prewarm did not become ready; using cold start");
                    }
                }
                Event::WarmExit => {
                    warm.take();
                    warm_enabled = false;
                    eprintln!("astrea-lock-agent: idle prewarm exited; using cold start");
                }
                Event::Lock(true) => pending = true,
                Event::Sleep(Some(message)) => {
                    sleeping = message.body().deserialize::<bool>()?;
                    if sleeping {
                        pending = true;
                    } else {
                        inhibitor = sleep_delay(&manager).await.ok();
                    }
                }
                _ => return Err(io::Error::other("logind signal stream closed").into()),
            }
            if !pending {
                continue;
            }
        }
        // Keep the request pending even when the client dies before readiness.
        // A failed attempt may already have left the compositor abandoned.
        intent.set()?;
        let mut attempt = 0u32;
        loop {
            attempt = attempt.saturating_add(1);
            // A fresh lock starts on the GPU; every retry is software.
            // Failure cannot authorize an unlock or clear lock intent.
            let software_renderer = attempt > 1;
            let mut used_warm = false;
            let start = if attempt == 1 {
                if let Some(locker) = warm.take() {
                    if locker.warm_ready && locker.current_version() && locker.activate().await.is_ok() {
                        used_warm = true;
                        Ok(locker)
                    } else {
                        drop(locker);
                        Locker::spawn(false, false)
                    }
                } else { Locker::spawn(false, false) }
            } else { Locker::spawn(software_renderer, false) };
            let mut locker = match start {
                Ok(l) => l,
                Err(e) => {
                    eprintln!("astrea-lock-agent: locker start failed: {e}");
                    if software_renderer { retry_wait!(attempt); }
                    continue;
                }
            };
            enum Confirmation {
                Ready(Option<bool>),
                Sleep(Option<zbus::Message>),
                Lock(bool),
            }
            // Process sleep signals even while waiting for presentation.
            // One absolute deadline, never extended by duplicate requests.
            let ready = {
                let mut confirmed = std::pin::pin!(locker.confirmed());
                loop {
                    match race(
                        async { Confirmation::Ready(confirmed.as_mut().await.unwrap_or(None)) },
                        race(async { Confirmation::Sleep(sleeps.next().await) }, async {
                            Confirmation::Lock(locks.next().await.is_some())
                        }),
                    )
                    .await
                    {
                        Confirmation::Ready(ready) => break ready,
                        Confirmation::Sleep(Some(message)) => {
                            sleeping = message.body().deserialize::<bool>()?;
                            if !sleeping {
                                inhibitor = sleep_delay(&manager).await.ok();
                            }
                        }
                        Confirmation::Lock(true) => {}
                        _ => return Err(io::Error::other("logind signal stream closed").into()),
                    }
                }
            };
            let Some(watchdog) = ready else {
                eprintln!("astrea-lock-agent: no lock confirmation; retry {attempt}");
                drop(locker);
                if used_warm {
                    warm_enabled = false;
                    attempt = 0; // Try a fresh accelerated process first.
                }
                if software_renderer { retry_wait!(attempt); }
                continue;
            };
            if sleeping {
                inhibitor.take();
            }
            if let Err(e) = set_hint(&session, true).await {
                eprintln!("astrea-lock-agent: locked hint: {e}");
            }
            let status = {
                // Keep one watchdog future alive across DBus events so its
                // deadlines cannot be postponed by repeated lock signals.
                let watched = async {
                    if watchdog {
                        let _ = locker.watchdog().await;
                        Event::WatchdogFailed
                    } else { std::future::pending::<Event>().await }
                };
                let mut watched = std::pin::pin!(watched);
                loop {
                    match race(
                        async { watched.as_mut().await },
                        race(async { let _ = locker.exit.readable().await; Event::Exit },
                            race(async { Event::Lock(locks.next().await.is_some()) }, async {
                                Event::Sleep(sleeps.next().await)
                            })),
                    ).await {
                        Event::Exit => break true,
                        Event::WatchdogFailed => break false,
                    Event::Lock(true) => {}
                    Event::Sleep(Some(message)) => {
                        sleeping = message.body().deserialize::<bool>()?;
                        if sleeping {
                            inhibitor.take();
                        } else {
                            inhibitor = sleep_delay(&manager).await.ok();
                        }
                    }
                    _ => return Err(io::Error::other("logind signal stream closed").into()),
                    }
                }
            };
            let status = if status {
                Some(locker.wait().await?)
            } else {
                // EOF can precede a successful process exit. Allow its
                // normal teardown briefly; never clear intent on timeout.
                race(async { locker.wait().await.ok() },
                    async { Timer::after(Duration::from_millis(500)).await; None }).await
            };
            if status.is_none() {
                eprintln!("astrea-lock-agent: lock UI watchdog expired; recovering");
                drop(locker);
                if software_renderer { retry_wait!(attempt); }
                continue;
            }
            if status.is_some_and(|s| s.success()) {
                if let Err(e) = set_hint(&session, false).await {
                    eprintln!("astrea-lock-agent: clear locked hint: {e}");
                }
                // Refresh the authoritative state: exit and PrepareForSleep
                // can become ready in the same async dispatch.
                sleeping = manager
                    .get_property::<bool>("PreparingForSleep")
                    .await
                    .unwrap_or(true);
                if !sleeping && inhibitor.is_none() {
                    inhibitor = sleep_delay(&manager).await.ok();
                }
                pending = sleeping;
                if !pending {
                    intent.clear()?;
                }
                break;
            }
            eprintln!("astrea-lock-agent: confirmed locker failed, retry {attempt}");
            if software_renderer { retry_wait!(attempt); }
        }
    }
}
fn main() {
    // Configuration errors remain visible; transient bus failures must not
    // exhaust the compositor's generic three-restart crash budget.
    if unsafe { libc::geteuid() } == 0 || std::env::var_os("WAYLAND_DISPLAY").is_none() {
        eprintln!("astrea-lock-agent: requires an unprivileged Wayland session");
        std::process::exit(1);
    }
    loop {
        if let Err(e) = block_on(run()) {
            eprintln!("astrea-lock-agent: {e}; reconnecting");
        }
        std::thread::sleep(Duration::from_secs(15));
    }
}


#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    #[test]
    fn heartbeat_cannot_replace_first_frame() {
        let (a, mut b) = UnixStream::pair().unwrap();
        let socket = Async::new(a).unwrap();
        b.write_all(b"PPP").unwrap();
        let result = block_on(monitor_status(&socket,Duration::from_millis(30),Duration::from_secs(1)));
        assert!(result.is_err());
    }
    #[test]
    fn first_frame_then_missing_heartbeat_expires() {
        let (a, mut b) = UnixStream::pair().unwrap();
        let socket = Async::new(a).unwrap();
        b.write_all(b"FP").unwrap();
        let result = block_on(monitor_status(&socket,Duration::from_secs(1),Duration::from_millis(30)));
        assert_eq!(result.unwrap_err().kind(),io::ErrorKind::TimedOut);
    }
    #[test]
    fn no_output_is_valid_but_invalid_status_is_not() {
        let (a, mut b) = UnixStream::pair().unwrap();
        let socket = Async::new(a).unwrap();
        b.write_all(b"NPX").unwrap();
        let result = block_on(monitor_status(&socket,Duration::from_secs(1),Duration::from_secs(1)));
        assert!(result.unwrap_err().to_string().contains("invalid lock watchdog status"));
    }
}
