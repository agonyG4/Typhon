//! Optional system conditions, observed off the reactor and render threads.
//! No D-Bus, netlink or sysfs work when both policies are disabled.
//!
//! Nothing here polls. The observer sleeps in the kernel until GameMode
//! registers or drops a game, the game-mode marker is taken or released, or the
//! power supply raises a uevent, samples once, and wakes the reactor only when
//! the observed conditions changed. The 5 s fallback timer exists only while a
//! source could not be opened.
use async_io::{Async, Timer};
use futures_lite::{
    StreamExt,
    future::{or, pending},
};
use std::{
    ffi::{CString, OsString},
    fs::File,
    io,
    os::{
        fd::{AsRawFd, FromRawFd, OwnedFd, RawFd},
        unix::ffi::OsStrExt,
    },
    path::{Path, PathBuf},
    sync::{
        OnceLock,
        atomic::{AtomicU8, Ordering},
    },
    time::Duration,
};

const GAME: u8 = 1;
const BATTERY: u8 = 2;
const POWER_SUPPLY: &str = "/sys/class/power_supply";
const GAME_MODE: &str = "com.feralinteractive.GameMode";
const MARKER: &str = "astrea-game-mode";
/// The marker is locked a moment after it is opened, and a burst of uevents
/// ends in one sample.
const SETTLE: Duration = Duration::from_millis(100);
/// Only while a source could not be opened.
const FALLBACK: Duration = Duration::from_secs(5);
const ANSWER: Duration = Duration::from_millis(750);
const UEVENT_KERNEL_GROUP: u32 = 1;

static REQUESTED: AtomicU8 = AtomicU8::new(0);
static OBSERVED: AtomicU8 = AtomicU8::new(0);
/// Written by `configure` so the observer notices a changed request.
static CONFIG: OnceLock<Option<OwnedFd>> = OnceLock::new();
/// Written by the observer so the reactor notices a changed condition.
static REACTOR: OnceLock<Option<OwnedFd>> = OnceLock::new();

fn eventfd() -> io::Result<OwnedFd> {
    // SAFETY: `eventfd` has no borrowed pointers and returns a new descriptor.
    let fd = unsafe { libc::eventfd(0, libc::EFD_CLOEXEC | libc::EFD_NONBLOCK) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `eventfd` returned a new owned descriptor.
    Ok(unsafe { OwnedFd::from_raw_fd(fd) })
}

fn signal(fd: &OwnedFd) {
    let one = 1u64.to_ne_bytes();
    // SAFETY: the eventfd is open and `one` is readable for 8 bytes. A full
    // counter already means "wake", so a failed write loses nothing.
    unsafe { libc::write(fd.as_raw_fd(), one.as_ptr().cast(), one.len()) };
}

fn clear(fd: RawFd) -> io::Result<()> {
    let mut value = [0u8; 8];
    // SAFETY: the eventfd is open and `value` is writable for 8 bytes.
    let read = unsafe { libc::read(fd, value.as_mut_ptr().cast(), value.len()) };
    if read < 0 { Err(io::Error::last_os_error()) } else { Ok(()) }
}

pub(super) fn configure(game: bool, battery: bool) {
    let mask = u8::from(game) * GAME | u8::from(battery) * BATTERY;
    if REQUESTED.load(Ordering::Acquire) == mask { return; }
    REQUESTED.store(mask, Ordering::Release);
    OBSERVED.fetch_and(mask, Ordering::AcqRel);
    if mask == 0 && CONFIG.get().is_none() { return; }
    let worker = CONFIG.get_or_init(|| {
        let spawn = || -> io::Result<OwnedFd> {
            let wake = eventfd()?;
            let observer = Async::new(wake.try_clone()?)?;
            oblivion_one::native::scheduling_qos::spawn_background("wallpaper-policy", move || {
                async_io::block_on(observe(observer));
            })?;
            Ok(wake)
        };
        match spawn() {
            Ok(wake) => Some(wake),
            Err(error) => { eprintln!("wallpaper policy observer unavailable: {error}"); None }
        }
    });
    match worker {
        Some(wake) => signal(wake),
        None => REQUESTED.store(0, Ordering::Release),
    }
}

pub(super) fn current() -> (bool, bool) {
    let bits = OBSERVED.load(Ordering::Acquire) & REQUESTED.load(Ordering::Acquire);
    (bits & GAME != 0, bits & BATTERY != 0)
}

/// Becomes readable when the observed conditions changed; read by `drain`.
pub(super) fn wake_fd() -> Option<RawFd> {
    REACTOR.get_or_init(|| eventfd().ok()).as_ref().map(AsRawFd::as_raw_fd)
}

/// Whether the observed conditions changed since the last call.
pub(super) fn drain() -> bool {
    REACTOR.get().and_then(Option::as_ref).is_some_and(|wake| clear(wake.as_raw_fd()).is_ok())
}

fn publish(bits: u8) {
    let bits = bits & REQUESTED.load(Ordering::Acquire);
    if OBSERVED.swap(bits, Ordering::AcqRel) != bits
        && let Some(Some(wake)) = REACTOR.get()
    {
        signal(wake);
    }
}

enum Wake {
    Config,
    Battery(bool),
    Marker(bool),
    Game(bool),
    Fallback,
}

async fn observe(config: Async<OwnedFd>) {
    let mut battery: Option<Async<OwnedFd>> = None;
    let mut marker: Option<Marker> = None;
    let mut marker_tried = false;
    let mut bus: Option<GameBus> = None;
    loop {
        let mask = REQUESTED.load(Ordering::Acquire);
        if mask & BATTERY == 0 {
            battery = None;
        } else if battery.is_none() {
            battery = open_power_uevents().ok();
        }
        if mask & GAME == 0 {
            marker = None;
            marker_tried = false;
            bus = None;
        } else {
            if !marker_tried {
                marker_tried = true;
                marker = Marker::open().ok();
            }
            if bus.is_none() {
                bus = GameBus::open().await.ok();
            }
        }
        let mut bits = 0;
        if mask & BATTERY != 0 && on_battery(Path::new(POWER_SUPPLY)) { bits |= BATTERY; }
        if mask & GAME != 0 {
            let marked = match &marker {
                Some(marker) => marker.held(),
                None => oblivion_one::power_idle::games::session_marked(),
            };
            if marked || match &bus { Some(bus) => bus.playing().await, None => false } {
                bits |= GAME;
            }
        }
        publish(bits);
        let fallback = mask & BATTERY != 0 && battery.is_none() || mask & GAME != 0 && bus.is_none();
        let wake = or(
            or(
                or(
                    or(
                        async {
                            let _ = config.read_with(|fd| clear(fd.as_raw_fd())).await;
                            Wake::Config
                        },
                        async {
                            match battery.as_ref() {
                                Some(socket) => Wake::Battery(socket.read_with(|fd| drain_power_events(fd.as_raw_fd())).await.is_ok()),
                                None => pending().await,
                            }
                        },
                    ),
                    async {
                        match marker.as_mut() {
                            Some(marker) => Wake::Marker(marker.changed().await.is_ok()),
                            None => pending().await,
                        }
                    },
                ),
                async {
                    match bus.as_mut() {
                        Some(bus) => Wake::Game(bus.changed().await),
                        None => pending().await,
                    }
                },
            ),
            async {
                if fallback { Timer::after(FALLBACK).await; Wake::Fallback } else { pending().await }
            },
        )
        .await;
        match wake {
            Wake::Config => continue,
            Wake::Battery(true) | Wake::Marker(true) | Wake::Game(true) => {}
            Wake::Battery(false) => battery = None,
            Wake::Marker(false) => marker = None,
            Wake::Game(false) => bus = None,
            Wake::Fallback => continue,
        }
        Timer::after(SETTLE).await;
    }
}

/// Kernel uevents, for the changes of the power supply.
fn open_power_uevents() -> io::Result<Async<OwnedFd>> {
    // SAFETY: `socket` has no borrowed pointers and returns a new descriptor.
    let fd = unsafe {
        libc::socket(libc::AF_NETLINK, libc::SOCK_DGRAM | libc::SOCK_NONBLOCK | libc::SOCK_CLOEXEC, libc::NETLINK_KOBJECT_UEVENT)
    };
    if fd < 0 { return Err(io::Error::last_os_error()); }
    // SAFETY: `socket` returned a new owned descriptor.
    let socket = unsafe { OwnedFd::from_raw_fd(fd) };
    // SAFETY: all zeroes is a valid `sockaddr_nl`.
    let mut address: libc::sockaddr_nl = unsafe { std::mem::zeroed() };
    address.nl_family = libc::AF_NETLINK as libc::sa_family_t;
    address.nl_groups = UEVENT_KERNEL_GROUP;
    // SAFETY: `address` is valid for the length given.
    let bound = unsafe {
        libc::bind(socket.as_raw_fd(), (&raw const address).cast(), std::mem::size_of::<libc::sockaddr_nl>() as libc::socklen_t)
    };
    if bound < 0 { return Err(io::Error::last_os_error()); }
    Async::new(socket)
}

/// Reads what is queued; whether it ended in a datagram of the power supply
/// from the kernel. `WouldBlock` when there was nothing to read.
fn drain_power_events(fd: RawFd) -> io::Result<bool> {
    let mut buffer = [0u8; 8192];
    let mut read_any = false;
    let mut power = false;
    for _ in 0..64 {
        // SAFETY: all zeroes is a valid `sockaddr_nl`.
        let mut sender: libc::sockaddr_nl = unsafe { std::mem::zeroed() };
        let mut length = std::mem::size_of::<libc::sockaddr_nl>() as libc::socklen_t;
        // SAFETY: `buffer` and `sender` are writable for the lengths given.
        let read = unsafe {
            libc::recvfrom(fd, buffer.as_mut_ptr().cast(), buffer.len(), 0, (&raw mut sender).cast(), &raw mut length)
        };
        if read < 0 {
            let error = io::Error::last_os_error();
            match error.kind() {
                io::ErrorKind::WouldBlock => return if read_any { Ok(power) } else { Err(error) },
                io::ErrorKind::Interrupted => continue,
                // Whatever was lost, the sample sees the current state.
                _ if error.raw_os_error() == Some(libc::ENOBUFS) => { read_any = true; power = true; continue; }
                _ => return Err(error),
            }
        }
        read_any = true;
        // Only the kernel (port id 0) is a trusted source of uevents.
        if sender.nl_pid != 0 { continue; }
        let event = &buffer[..(read as usize).min(buffer.len())];
        power |= event.windows(b"SUBSYSTEM=power_supply".len()).any(|window| window == b"SUBSYSTEM=power_supply");
    }
    Ok(power || !read_any)
}

/// The game-mode marker: a file locked by whichever process holds the session.
/// A lock raises no event, but taking and releasing it opens and closes the
/// file, which does.
struct Marker {
    watch: Async<OwnedFd>,
    path: PathBuf,
    file: Option<File>,
    file_watch: i32,
}

#[derive(Default)]
struct Seen {
    relevant: bool,
    gone: bool,
}

impl Marker {
    fn open() -> io::Result<Self> {
        let directory = std::env::var_os("XDG_RUNTIME_DIR")
            .map(PathBuf::from)
            .filter(|path| path.is_absolute())
            .ok_or_else(|| io::Error::other("no runtime directory"))?;
        Self::open_in(&directory)
    }

    fn open_in(directory: &Path) -> io::Result<Self> {
        // SAFETY: `inotify_init1` has no borrowed pointers and returns a new descriptor.
        let fd = unsafe { libc::inotify_init1(libc::IN_NONBLOCK | libc::IN_CLOEXEC) };
        if fd < 0 { return Err(io::Error::last_os_error()); }
        // SAFETY: `inotify_init1` returned a new owned descriptor.
        let fd = unsafe { OwnedFd::from_raw_fd(fd) };
        // Only to learn that the file appeared.
        add_watch(&fd, directory, libc::IN_CREATE | libc::IN_MOVED_TO | libc::IN_ONLYDIR | libc::IN_DONT_FOLLOW)?;
        let mut marker = Self { watch: Async::new(fd)?, path: directory.join(MARKER), file: None, file_watch: -1 };
        marker.attach();
        Ok(marker)
    }

    /// Opens the file before it is watched, so that this process does not wake
    /// itself, and keeps it open: asking for its lock then is no event either.
    fn attach(&mut self) {
        if self.file.is_some() { return; }
        let Ok(file) = File::open(&self.path) else { return; };
        let mask = libc::IN_OPEN | libc::IN_CLOSE_WRITE | libc::IN_DELETE_SELF | libc::IN_MOVE_SELF;
        match add_watch(self.watch.get_ref(), &self.path, mask) {
            Ok(watch) => { self.file = Some(file); self.file_watch = watch; }
            Err(_) => {}
        }
    }

    /// Whether the session is held. A file that does not exist holds nothing.
    fn held(&self) -> bool {
        let Some(file) = &self.file else { return false; };
        // SAFETY: all zeroes is a valid flock: the whole file, from its start.
        let mut lock: libc::flock = unsafe { std::mem::zeroed() };
        lock.l_type = libc::F_WRLCK as libc::c_short;
        lock.l_whence = libc::SEEK_SET as libc::c_short;
        // SAFETY: `file` owns the descriptor and `lock` outlives the call. The
        // lock is only looked at, never taken.
        let asked = unsafe { libc::fcntl(file.as_raw_fd(), libc::F_OFD_GETLK, &mut lock) };
        asked == 0 && lock.l_type != libc::F_UNLCK as libc::c_short
    }

    /// Returns when the marker may have been taken, released or replaced.
    async fn changed(&mut self) -> io::Result<()> {
        let name = OsString::from(MARKER);
        loop {
            let file_watch = self.file_watch;
            let seen = self.watch.read_with(|fd| drain_inotify(fd.as_raw_fd(), name.as_bytes(), file_watch)).await?;
            if seen.gone {
                self.file = None;
                self.file_watch = -1;
            }
            self.attach();
            if seen.relevant { return Ok(()); }
        }
    }
}

fn add_watch(fd: &OwnedFd, path: &Path, mask: u32) -> io::Result<i32> {
    let path = CString::new(path.as_os_str().as_bytes()).map_err(|_| io::Error::other("invalid watch path"))?;
    // SAFETY: `path` is a valid C string for the duration of the call.
    let watch = unsafe { libc::inotify_add_watch(fd.as_raw_fd(), path.as_ptr(), mask) };
    if watch < 0 { Err(io::Error::last_os_error()) } else { Ok(watch) }
}

fn drain_inotify(fd: RawFd, name: &[u8], file_watch: i32) -> io::Result<Seen> {
    let mut seen = Seen::default();
    let mut read_any = false;
    let mut buffer = [0u8; 4096];
    loop {
        // SAFETY: `buffer` is writable for its length.
        let read = unsafe { libc::read(fd, buffer.as_mut_ptr().cast(), buffer.len()) };
        if read < 0 {
            let error = io::Error::last_os_error();
            match error.kind() {
                io::ErrorKind::WouldBlock => return if read_any { Ok(seen) } else { Err(error) },
                io::ErrorKind::Interrupted => continue,
                _ => return Err(error),
            }
        }
        if read == 0 { return Err(io::ErrorKind::UnexpectedEof.into()); }
        read_any = true;
        let (mut at, end, header) = (0, read as usize, std::mem::size_of::<libc::inotify_event>());
        while at + header <= end {
            // SAFETY: the header lies within what was read; the buffer is unaligned.
            let event = unsafe { std::ptr::read_unaligned(buffer.as_ptr().add(at).cast::<libc::inotify_event>()) };
            let label = &buffer[(at + header).min(end)..(at + header + event.len as usize).min(end)];
            let label = label.split(|byte| *byte == 0).next().unwrap_or_default();
            if event.mask & libc::IN_Q_OVERFLOW != 0 {
                seen.relevant = true;
                seen.gone = true;
            } else if event.wd == file_watch {
                seen.relevant = true;
                seen.gone |= event.mask & (libc::IN_IGNORED | libc::IN_DELETE_SELF | libc::IN_MOVE_SELF) != 0;
            } else if label == name {
                seen.relevant = true;
            }
            at += header + event.len as usize;
        }
    }
}

/// GameMode registering and dropping games, and it quitting with them.
struct GameBus {
    connection: zbus::Connection,
    registrations: zbus::MessageStream,
    owners: zbus::MessageStream,
}

impl GameBus {
    async fn open() -> zbus::Result<Self> {
        use zbus::{MatchRule, MessageStream, message::Type};
        let connection = zbus::connection::Builder::session()?.method_timeout(Duration::from_millis(500)).build().await?;
        let registrations = MatchRule::builder()
            .msg_type(Type::Signal)
            .interface(GAME_MODE)?
            .path("/com/feralinteractive/GameMode")?
            .build();
        let owners = MatchRule::builder()
            .msg_type(Type::Signal)
            .interface("org.freedesktop.DBus")?
            .member("NameOwnerChanged")?
            .arg0ns(GAME_MODE)?
            .build();
        Ok(Self {
            registrations: MessageStream::for_match_rule(registrations, &connection, Some(32)).await?,
            owners: MessageStream::for_match_rule(owners, &connection, Some(32)).await?,
            connection,
        })
    }

    /// Returns when GameMode announced a change; false if the bus went away.
    async fn changed(&mut self) -> bool {
        or(self.registrations.next(), self.owners.next()).await.is_some()
    }

    /// Whether a game is registered. GameMode is never started to ask.
    async fn playing(&self) -> bool {
        use zbus::{Proxy, proxy::MethodFlags, zvariant::OwnedValue};
        or(
            async {
                let Ok(proxy) = Proxy::new(
                    &self.connection,
                    GAME_MODE,
                    "/com/feralinteractive/GameMode",
                    "org.freedesktop.DBus.Properties",
                )
                .await
                else { return false; };
                let value: zbus::Result<Option<OwnedValue>> = proxy
                    .call_with_flags("Get", MethodFlags::NoAutoStart.into(), &(GAME_MODE, "ClientCount"))
                    .await;
                value.ok().flatten().and_then(|value| i32::try_from(value).ok()).is_some_and(|count| count > 0)
            },
            async { Timer::after(ANSWER).await; false },
        )
        .await
    }
}

fn on_battery(root: &Path) -> bool {
    let Ok(entries) = std::fs::read_dir(root) else { return false; };
    let mut battery_present = false;
    let mut discharging = false;
    let mut ac_known = false;
    let mut ac_online = false;
    for entry in entries.flatten().take(64) {
        let path = entry.path();
        let read = |key: &str| std::fs::read_to_string(path.join(key)).ok().map(|v| v.trim().to_owned());
        if read("scope").as_deref() == Some("Device") { continue; }
        match read("type").as_deref() {
            Some("Battery") if read("present").as_deref() != Some("0") => {
                battery_present = true;
                discharging |= read("status").as_deref() == Some("Discharging");
            }
            Some("Mains" | "USB" | "USB_C" | "USB_PD" | "Wireless") => {
                if let Some(v) = read("online") { ac_known = true; ac_online |= v == "1"; }
            }
            _ => {}
        }
    }
    battery_present && !ac_online && (discharging || ac_known)
}

#[cfg(test)]
#[test]
fn battery_detection_requires_system_battery_and_no_online_adapter() {
    let root = std::env::temp_dir().join(format!("typhon-wallpaper-power-{}-{}",std::process::id(),
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
    std::fs::create_dir(&root).unwrap();
    std::fs::create_dir_all(root.join("BAT0")).unwrap();
    std::fs::create_dir_all(root.join("AC")).unwrap();
    let write = |file: &str, value: &str| std::fs::write(root.join(file),value).unwrap();
    write("BAT0/type","Battery");
    write("BAT0/status","Discharging");
    write("AC/type","Mains");
    write("AC/online","0");
    assert!(on_battery(&root));
    write("AC/online","1");
    assert!(!on_battery(&root));
    write("AC/online","0");
    write("BAT0/scope","Device");
    assert!(!on_battery(&root));
    std::fs::remove_dir_all(root).unwrap();
}

#[cfg(test)]
mod marker_tests {
    use super::*;
    use futures_lite::future::block_on;
    use std::os::unix::fs::OpenOptionsExt;

    fn lock(file: &File) {
        // SAFETY: all zeroes is a valid flock: the whole file, from its start.
        let mut lock: libc::flock = unsafe { std::mem::zeroed() };
        lock.l_type = libc::F_WRLCK as libc::c_short;
        lock.l_whence = libc::SEEK_SET as libc::c_short;
        // SAFETY: `file` owns the descriptor and `lock` outlives the call.
        assert_eq!(unsafe { libc::fcntl(file.as_raw_fd(), libc::F_OFD_SETLK, &lock) }, 0);
    }

    fn within<T>(future: impl Future<Output = T>) -> T {
        block_on(or(future, async { Timer::after(Duration::from_secs(5)).await; panic!("no event") }))
    }

    #[test]
    fn the_marker_is_followed_without_polling() {
        let root = std::env::temp_dir().join(format!("typhon-policy-marker-{}-{}", std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
        std::fs::create_dir(&root).unwrap();
        let mut marker = Marker::open_in(&root).unwrap();
        assert!(!marker.held());
        // Created, then locked by the process that holds the session.
        let holder = std::fs::OpenOptions::new().create(true).truncate(false).write(true)
            .custom_flags(libc::O_CLOEXEC).open(root.join(MARKER)).unwrap();
        within(marker.changed()).unwrap();
        lock(&holder);
        assert!(marker.held());
        // Asking again opens nothing, so nothing wakes this watcher.
        assert!(marker.held());
        // Released by closing it.
        drop(holder);
        within(marker.changed()).unwrap();
        assert!(!marker.held());
        // Taken again by opening the file that is still there.
        let holder = std::fs::OpenOptions::new().write(true).open(root.join(MARKER)).unwrap();
        within(marker.changed()).unwrap();
        lock(&holder);
        assert!(marker.held());
        drop(holder);
        std::fs::remove_dir_all(root).unwrap();
    }
}
