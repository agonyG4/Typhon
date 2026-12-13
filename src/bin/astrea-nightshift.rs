//! Night Shift scheduler: warms the display on a schedule through the
//! compositor's `display.nightshift.set` control command.
//!
//! Configuration lives in
//! `${XDG_CONFIG_HOME:-$HOME/.config}/AstreaOS/typhon/night-shift.json` and is
//! re-read on every tick, so edits apply without restarting the daemon.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use oblivion_one::astreactl::{client, discovery};
#[cfg(test)]
use oblivion_one::night_shift::{
    Config, LocalTime, RAMP_STEP, Schedule, kelvin_for, strength, sun_times,
};
use oblivion_one::night_shift::{config_path, load_config, local_time, next_change, target};

const REQUEST_TIMEOUT: Duration = Duration::from_secs(2);

static STOP: AtomicBool = AtomicBool::new(false);

fn send(socket: &std::path::Path, target: Option<f64>) -> Result<(), String> {
    let args = match target {
        Some(kelvin) => serde_json::json!({ "kelvin": kelvin }),
        None => serde_json::json!({ "off": true }),
    };
    client::request_with_args(socket, "display.nightshift.set", args, REQUEST_TIMEOUT)
        .map(|_| ())
        .map_err(|error| error.to_string())
}

extern "C" fn request_stop(_: libc::c_int) {
    STOP.store(true, Ordering::Relaxed);
}

#[derive(Debug)]
struct FileEvent {
    wd: i32,
    mask: u32,
    name: Vec<u8>,
}

/// Sleeps until a deadline or a file event; never wakes otherwise.
struct Waiter {
    inotify: libc::c_int,
    timer: oblivion_one::night_shift::RealtimeTimer,
}

impl Waiter {
    fn new() -> Option<Self> {
        // SAFETY: plain syscalls; the descriptors are checked and owned by the
        // process for its whole lifetime.
        unsafe {
            let inotify = libc::inotify_init1(libc::IN_CLOEXEC | libc::IN_NONBLOCK);
            if inotify < 0 {
                return None;
            }
            match oblivion_one::night_shift::RealtimeTimer::new() {
                Ok(timer) => Some(Self { inotify, timer }),
                Err(_) => {
                    libc::close(inotify);
                    None
                }
            }
        }
    }

    /// Watch a directory; returns the watch descriptor.
    fn watch(&self, directory: &std::path::Path, mask: u32) -> Option<i32> {
        let path = std::ffi::CString::new(
            std::os::unix::ffi::OsStrExt::as_bytes(directory.as_os_str()).to_vec(),
        )
        .ok()?;
        // SAFETY: `path` is a valid NUL-terminated string for the call.
        let wd = unsafe { libc::inotify_add_watch(self.inotify, path.as_ptr(), mask) };
        (wd >= 0).then_some(wd)
    }

    fn unwatch(&self, wd: i32) {
        // SAFETY: the descriptor belongs to this waiter.
        unsafe { libc::inotify_rm_watch(self.inotify, wd) };
    }

    fn arm(&self, after: Option<Duration>) -> std::io::Result<()> {
        self.timer.arm(after)
    }

    /// Block until the timer fires or a watched directory changes. Returns the
    /// file events, including names so unrelated runtime files are ignored.
    fn wait(&self) -> Vec<FileEvent> {
        let mut fds = [
            libc::pollfd {
                fd: self.inotify,
                events: libc::POLLIN,
                revents: 0,
            },
            libc::pollfd {
                fd: self.timer.fd(),
                events: libc::POLLIN,
                revents: 0,
            },
        ];
        // SAFETY: `fds` is a valid array of two pollfd for the call.
        unsafe { libc::poll(fds.as_mut_ptr(), 2, -1) };
        let mut buffer = [0u8; 4096];
        // SAFETY: reads into a local buffer of the stated length.
        let _ = self.timer.drain();
        let mut seen = Vec::new();
        loop {
            // SAFETY: as above.
            let read =
                unsafe { libc::read(self.inotify, buffer.as_mut_ptr().cast(), buffer.len()) };
            if read <= 0 {
                return seen;
            }
            let (mut offset, read) = (0usize, read as usize);
            while offset + 16 <= read {
                let wd = i32::from_ne_bytes(buffer[offset..offset + 4].try_into().unwrap());
                let mask = u32::from_ne_bytes(buffer[offset + 4..offset + 8].try_into().unwrap());
                let len = u32::from_ne_bytes(buffer[offset + 12..offset + 16].try_into().unwrap())
                    as usize;
                let end = offset + 16 + len;
                if end > read {
                    break;
                }
                let name = &buffer[offset + 16..end];
                let name = name.split(|byte| *byte == 0).next().unwrap_or_default();
                seen.push(FileEvent {
                    wd,
                    mask,
                    name: name.to_vec(),
                });
                offset = end;
            }
        }
    }
}

impl Drop for Waiter {
    fn drop(&mut self) {
        // SAFETY: both descriptors are uniquely owned by this waiter.
        unsafe {
            libc::close(self.inotify);
        }
    }
}

const ENDPOINT_MASK: u32 = libc::IN_CREATE
    | libc::IN_MOVED_TO
    | libc::IN_DELETE
    | libc::IN_MOVED_FROM
    | libc::IN_DELETE_SELF
    | libc::IN_MOVE_SELF
    | libc::IN_ONLYDIR
    | libc::IN_DONT_FOLLOW;

#[derive(Debug, Clone, Copy)]
enum EndpointFilter {
    Child(&'static [u8]),
    InstanceDirectories,
}

#[derive(Default)]
struct EndpointWatches {
    watches: HashMap<i32, EndpointFilter>,
}

impl EndpointWatches {
    /// Watch ancestors before enumerating children or discovering the socket.
    /// This closes the startup race even when astrea/typhon/INSTANCE is absent.
    fn refresh(&mut self, waiter: &Waiter, runtime: &Path) -> bool {
        let mut next = HashMap::new();
        let mut complete = true;
        let mut watch = |path: &Path, filter| {
            if let Some(wd) = waiter.watch(path, ENDPOINT_MASK) {
                next.insert(wd, filter);
                true
            } else {
                false
            }
        };

        if !watch(runtime, EndpointFilter::Child(b"astrea")) {
            complete = false;
        }
        let astrea = runtime.join("astrea");
        if watch(&astrea, EndpointFilter::Child(b"typhon")) {
            let root = astrea.join("typhon");
            if watch(&root, EndpointFilter::InstanceDirectories) {
                match std::fs::read_dir(&root) {
                    Ok(entries) => {
                        // Match the discovery limit; the parent watch catches new instances.
                        for entry in entries.take(257) {
                            match entry {
                                Ok(entry) => match entry.file_type() {
                                    Ok(kind) if kind.is_dir() => {
                                        if !watch(
                                            &entry.path(),
                                            EndpointFilter::Child(b"control.sock"),
                                        ) {
                                            complete = false;
                                        }
                                    }
                                    Ok(_) => {}
                                    Err(_) => complete = false,
                                },
                                Err(_) => complete = false,
                            }
                        }
                    }
                    Err(_) => complete = false,
                }
            } else if root.exists() {
                complete = false;
            }
        } else if astrea.exists() {
            complete = false;
        }

        for wd in self.watches.keys().filter(|wd| !next.contains_key(wd)) {
            waiter.unwatch(*wd);
        }
        self.watches = next;
        complete
    }

    fn changed(&self, events: &[FileEvent]) -> bool {
        events.iter().any(|event| {
            if event.mask & libc::IN_Q_OVERFLOW != 0 {
                return true;
            }
            let Some(filter) = self.watches.get(&event.wd) else {
                return false;
            };
            if event.mask & (libc::IN_DELETE_SELF | libc::IN_MOVE_SELF | libc::IN_IGNORED) != 0 {
                return true;
            }
            match filter {
                EndpointFilter::Child(name) => event.name.as_slice() == *name,
                EndpointFilter::InstanceDirectories => event.mask & libc::IN_ISDIR != 0,
            }
        })
    }
}

/// Acquire an exclusive lock for the process lifetime so Settings can start
/// the daemon whenever Night Shift is enabled without ever running two.
fn acquire_instance_lock() -> Option<std::fs::File> {
    use std::os::fd::AsRawFd;
    let dir = std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .unwrap_or_else(std::env::temp_dir);
    let file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(dir.join("astrea-nightshift.lock"))
        .ok()?;
    // SAFETY: the descriptor is owned by `file`, which outlives the call.
    (unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0).then_some(file)
}

/// Retry delay while the compositor or the config is unusable.
const RETRY: Duration = Duration::from_secs(30);
const FIRST_RETRY: Duration = Duration::from_millis(100);

fn next_retry(previous: Duration) -> Duration {
    previous.saturating_mul(2).min(RETRY)
}

fn main() {
    let Some(_instance_lock) = acquire_instance_lock() else {
        return;
    };
    if let Err(error) = oblivion_one::night_shift::publish_login_source() {
        eprintln!("astrea-nightshift: login source not published: {error}");
    }
    let Some(waiter) = Waiter::new() else {
        eprintln!("astrea-nightshift: inotify/timerfd unavailable");
        return;
    };
    // SAFETY: the handler only stores to an atomic; without SA_RESTART it
    // interrupts `poll` so shutdown is prompt.
    unsafe {
        let mut action: libc::sigaction = std::mem::zeroed();
        action.sa_sigaction = request_stop as extern "C" fn(libc::c_int) as usize;
        libc::sigaction(libc::SIGTERM, &action, std::ptr::null_mut());
        libc::sigaction(libc::SIGINT, &action, std::ptr::null_mut());
    }
    let watch_flags = libc::IN_CLOSE_WRITE | libc::IN_MOVED_TO | libc::IN_CREATE | libc::IN_DELETE;
    // Config edits wake us; the directory is watched because the file is
    // replaced atomically.
    if let Some(dir) =
        config_path().and_then(|path| path.parent().map(std::path::Path::to_path_buf))
    {
        let _ = std::fs::create_dir_all(&dir);
        waiter.watch(&dir, watch_flags);
    }
    // What the compositor was last told; `None` forces the next send.
    let mut sent: Option<Option<f64>> = None;
    let runtime = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from);
    let mut endpoints = EndpointWatches::default();
    let mut last_error = String::new();
    let mut retry = FIRST_RETRY;
    while !STOP.load(Ordering::Relaxed) {
        let watched = runtime
            .as_deref()
            .is_some_and(|dir| endpoints.refresh(&waiter, dir));
        let config = load_config();
        let time = local_time();
        let mut wait = config
            .as_ref()
            .ok()
            .and_then(|config| next_change(config, &time));
        let outcome = config
            .and_then(|config| target(&config, &time))
            .and_then(|wanted| {
                let socket =
                    discovery::discover_socket(None, None).map_err(|error| error.to_string())?;
                if sent != Some(wanted) {
                    send(&socket, wanted)?;
                    sent = Some(wanted);
                }
                Ok(())
            });
        match outcome {
            Ok(()) => {
                last_error.clear();
                retry = FIRST_RETRY;
            }
            Err(error) => {
                // bind() can publish the socket just before listen(): recover
                // quickly without polling continuously during a long outage.
                wait = Some(retry);
                retry = next_retry(retry);
                if error != last_error {
                    eprintln!("astrea-nightshift: {error}");
                    last_error = error;
                }
            }
        }
        if !watched {
            wait = Some(wait.map_or(RETRY, |duration| duration.min(RETRY)));
        }
        if let Err(error) = waiter.arm(wait) {
            eprintln!("astrea-nightshift: timer arm failed: {error}");
            std::process::exit(1);
        }
        let events = waiter.wait();
        if endpoints.changed(&events) {
            sent = None;
            retry = FIRST_RETRY;
        } else if !watched {
            sent = None;
        }
    }
    // The compositor owns the last confirmed CTM. A scheduler restart is
    // not a user request to turn Night Shift off.
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retry_backs_off_to_the_idle_failure_limit() {
        let mut delay = FIRST_RETRY;
        assert_eq!(next_retry(delay), Duration::from_millis(200));
        for _ in 0..16 {
            delay = next_retry(delay);
        }
        assert_eq!(delay, RETRY);
    }

    #[test]
    fn endpoint_watches_follow_late_creation_and_replacement() {
        use std::os::unix::net::UnixListener;

        let root =
            std::env::temp_dir().join(format!("typhon-nightshift-watch-{}", std::process::id()));
        std::fs::create_dir(&root).unwrap();
        struct Cleanup(PathBuf);
        impl Drop for Cleanup {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
        let _cleanup = Cleanup(root.clone());
        let waiter = Waiter::new().unwrap();
        let mut watches = EndpointWatches::default();
        let wait_for_event = || {
            waiter.arm(Some(Duration::from_secs(1))).unwrap();
            waiter.wait()
        };

        assert!(watches.refresh(&waiter, &root));
        std::fs::write(root.join("unrelated"), b"x").unwrap();
        assert!(!watches.changed(&wait_for_event()));

        let instance = root.join("astrea/typhon/session");
        std::fs::create_dir_all(&instance).unwrap();
        assert!(watches.changed(&wait_for_event()));
        assert!(watches.refresh(&waiter, &root));
        let socket = instance.join("control.sock");
        let listener = UnixListener::bind(&socket).unwrap();
        assert!(watches.changed(&wait_for_event()));

        drop(listener);
        std::fs::remove_dir_all(&instance).unwrap();
        assert!(watches.changed(&wait_for_event()));
        assert!(watches.refresh(&waiter, &root));
        std::fs::create_dir(&instance).unwrap();
        let _listener = UnixListener::bind(&socket).unwrap();
        assert!(watches.changed(&wait_for_event()));
        assert!(watches.refresh(&waiter, &root));
        std::fs::remove_file(&socket).unwrap();
        let _replacement = UnixListener::bind(&socket).unwrap();
        assert!(watches.changed(&wait_for_event()));
    }

    #[test]
    fn fades_in_holds_and_fades_out_across_midnight() {
        // Night 22:00 -> 07:00, 30 minute fades.
        let (start, end) = (22.0 * 60.0, 7.0 * 60.0);
        assert_eq!(strength(21.0 * 60.0, start, end, 30.0), 0.0);
        assert!((strength(22.0 * 60.0 + 15.0, start, end, 30.0) - 0.5).abs() < 1e-9);
        assert_eq!(strength(23.0 * 60.0, start, end, 30.0), 1.0);
        assert_eq!(strength(3.0 * 60.0, start, end, 30.0), 1.0);
        assert!((strength(7.0 * 60.0 + 15.0, start, end, 30.0) - 0.5).abs() < 1e-9);
        assert_eq!(strength(12.0 * 60.0, start, end, 30.0), 0.0);
    }

    #[test]
    fn sleeps_until_the_next_boundary_and_steps_only_while_fading() {
        let config = Config {
            enabled: true,
            schedule: Schedule::Custom,
            from: "22:00".to_string(),
            to: "07:00".to_string(),
            ..Config::default()
        };
        let at = |hour: f64| LocalTime {
            minute_of_day: hour * 60.0,
            day_of_year: 1,
            utc_offset_minutes: 0.0,
        };
        // Midday: sleep until 22:00 (10 h), not a polling interval.
        let day = next_change(&config, &at(12.0)).unwrap();
        assert!((day.as_secs_f64() - 10.0 * 3600.0 - 1.0).abs() < 1.0);
        // Mid fade-in: step.
        assert_eq!(next_change(&config, &at(22.25)), Some(RAMP_STEP));
        // Deep night: sleep until 07:00.
        let night = next_change(&config, &at(1.0)).unwrap();
        assert!((night.as_secs_f64() - 6.0 * 3600.0 - 1.0).abs() < 1.0);
        // Fade-out after 07:00.
        assert_eq!(next_change(&config, &at(7.1)), Some(RAMP_STEP));
        // Disabled or always on: only a config change matters.
        assert_eq!(next_change(&Config::default(), &at(12.0)), None);
        let always = Config {
            enabled: true,
            schedule: Schedule::Always,
            ..Config::default()
        };
        assert_eq!(next_change(&always, &at(12.0)), None);
    }

    #[test]
    fn kelvin_fade_runs_from_neutral_to_the_warmest_target() {
        assert_eq!(kelvin_for(0.0, 3400.0), 6500.0);
        assert_eq!(kelvin_for(1.0, 3400.0), 3400.0);
        let middle = kelvin_for(0.5, 3400.0);
        assert!(middle < 6500.0 && middle > 3400.0);
    }

    #[test]
    fn sao_paulo_sunset_is_in_the_early_evening() {
        // Mid-November, UTC-3.
        let (sunrise, sunset) = sun_times(320, -23.55, -46.63, -180.0).unwrap();
        assert!(
            (5.0 * 60.0..6.5 * 60.0).contains(&sunrise),
            "sunrise {sunrise}"
        );
        assert!(
            (18.0 * 60.0..19.5 * 60.0).contains(&sunset),
            "sunset {sunset}"
        );
    }

    #[test]
    fn polar_night_has_no_sun_times() {
        assert!(sun_times(355, 80.0, 0.0, 0.0).is_none());
    }

    #[test]
    fn disabled_config_targets_nothing_and_bad_kelvin_is_an_error() {
        let time = LocalTime {
            minute_of_day: 0.0,
            day_of_year: 1,
            utc_offset_minutes: 0.0,
        };
        assert_eq!(target(&Config::default(), &time), Ok(None));
        let bad = Config {
            enabled: true,
            kelvin: 800.0,
            ..Config::default()
        };
        assert!(target(&bad, &time).is_err());
        let always = Config {
            enabled: true,
            schedule: Schedule::Always,
            ..Config::default()
        };
        assert_eq!(target(&always, &time), Ok(Some(5500.0)));
    }
}
