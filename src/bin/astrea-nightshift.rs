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

const REQUEST_TIMEOUT: Duration = Duration::from_secs(2);
const NEUTRAL_KELVIN: f64 = 6500.0;
/// Kelvin steps smaller than this are not worth a frame.
const KELVIN_STEP: f64 = 10.0;

static STOP: AtomicBool = AtomicBool::new(false);

#[derive(Debug, Clone, serde::Deserialize)]
#[serde(default, deny_unknown_fields)]
struct Config {
    enabled: bool,
    schedule: Schedule,
    /// Degrees north, for `sunset_sunrise`.
    latitude: Option<f64>,
    /// Degrees east, for `sunset_sunrise`.
    longitude: Option<f64>,
    /// `HH:MM` local time Night Shift starts, for `custom`.
    from: String,
    /// `HH:MM` local time Night Shift ends, for `custom`.
    to: String,
    /// Warmest color temperature reached (1900..=6500).
    kelvin: f64,
    /// Minutes each fade in and out takes.
    transition_minutes: f64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
enum Schedule {
    SunsetSunrise,
    Custom,
    Always,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            enabled: false,
            schedule: Schedule::Custom,
            latitude: None,
            longitude: None,
            from: "22:00".to_string(),
            to: "07:00".to_string(),
            kelvin: 5500.0,
            transition_minutes: 30.0,
        }
    }
}

fn config_path() -> Option<PathBuf> {
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".config")))?;
    Some(base.join("AstreaOS/typhon/night-shift.json"))
}

fn load_config() -> Result<Config, String> {
    let Some(path) = config_path() else {
        return Ok(Config::default());
    };
    match std::fs::read_to_string(&path) {
        Ok(text) => {
            serde_json::from_str(&text).map_err(|error| format!("{}: {error}", path.display()))
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Config::default()),
        Err(error) => Err(format!("{}: {error}", path.display())),
    }
}

fn parse_clock(text: &str) -> Option<f64> {
    let (hours, minutes) = text.split_once(':')?;
    let (hours, minutes): (u32, u32) = (hours.parse().ok()?, minutes.parse().ok()?);
    (hours < 24 && minutes < 60).then(|| f64::from(hours * 60 + minutes))
}

/// Local wall-clock position: minutes since midnight, 1-based day of year and
/// UTC offset in minutes.
struct LocalTime {
    minute_of_day: f64,
    day_of_year: u32,
    utc_offset_minutes: f64,
}

fn local_time() -> LocalTime {
    // SAFETY: `time` accepts a null pointer and `localtime_r` writes only to
    // the zeroed `tm` we own.
    unsafe {
        let now = libc::time(std::ptr::null_mut());
        let mut tm: libc::tm = std::mem::zeroed();
        libc::localtime_r(&now, &mut tm);
        LocalTime {
            minute_of_day: f64::from(tm.tm_hour) * 60.0
                + f64::from(tm.tm_min)
                + f64::from(tm.tm_sec) / 60.0,
            day_of_year: (tm.tm_yday + 1) as u32,
            utc_offset_minutes: tm.tm_gmtoff as f64 / 60.0,
        }
    }
}

/// Sunrise and sunset in local minutes since midnight (NOAA approximation,
/// 90.833 degree zenith). `None` during polar day or night.
fn sun_times(
    day_of_year: u32,
    latitude: f64,
    longitude: f64,
    utc_offset_minutes: f64,
) -> Option<(f64, f64)> {
    let gamma = 2.0 * std::f64::consts::PI / 365.0 * (f64::from(day_of_year) - 1.0);
    let equation_of_time = 229.18
        * (0.000075 + 0.001868 * gamma.cos()
            - 0.032077 * gamma.sin()
            - 0.014615 * (2.0 * gamma).cos()
            - 0.040849 * (2.0 * gamma).sin());
    let declination = 0.006918 - 0.399912 * gamma.cos() + 0.070257 * gamma.sin()
        - 0.006758 * (2.0 * gamma).cos()
        + 0.000907 * (2.0 * gamma).sin()
        - 0.002697 * (3.0 * gamma).cos()
        + 0.00148 * (3.0 * gamma).sin();
    let latitude = latitude.to_radians();
    let cos_hour_angle = 90.833_f64.to_radians().cos() / (latitude.cos() * declination.cos())
        - latitude.tan() * declination.tan();
    if !(-1.0..=1.0).contains(&cos_hour_angle) {
        return None;
    }
    let hour_angle = cos_hour_angle.acos().to_degrees();
    let sunrise = 720.0 - 4.0 * (longitude + hour_angle) - equation_of_time + utc_offset_minutes;
    let sunset = 720.0 - 4.0 * (longitude - hour_angle) - equation_of_time + utc_offset_minutes;
    Some((sunrise.rem_euclid(1440.0), sunset.rem_euclid(1440.0)))
}

/// Night Shift strength in `0.0..=1.0`: fades in over `transition` minutes
/// after `start`, holds until `end`, then fades out over `transition`.
fn strength(now: f64, start: f64, end: f64, transition: f64) -> f64 {
    let transition = transition.max(1.0);
    let since_start = (now - start).rem_euclid(1440.0);
    let night = (end - start).rem_euclid(1440.0);
    if since_start < night {
        (since_start / transition).min(1.0)
    } else {
        let since_end = since_start - night;
        if since_end < transition {
            1.0 - since_end / transition
        } else {
            0.0
        }
    }
}

/// Interpolate in mired (reciprocal kelvin) so the fade looks even.
fn kelvin_for(strength: f64, warmest: f64) -> f64 {
    let mired = (1.0 - strength) * (1e6 / NEUTRAL_KELVIN) + strength * (1e6 / warmest);
    let kelvin = 1e6 / mired;
    (kelvin / KELVIN_STEP).round() * KELVIN_STEP
}

/// The nightly window as local `(start, end)` minutes; `None` means always on.
fn window(config: &Config, time: &LocalTime) -> Result<Option<(f64, f64)>, String> {
    match config.schedule {
        Schedule::Always => Ok(None),
        Schedule::Custom => {
            let (Some(from), Some(to)) = (parse_clock(&config.from), parse_clock(&config.to))
            else {
                return Err("from/to must be HH:MM".to_string());
            };
            Ok(Some((from, to)))
        }
        Schedule::SunsetSunrise => {
            let (Some(latitude), Some(longitude)) = (config.latitude, config.longitude) else {
                return Err("sunset_sunrise needs latitude and longitude".to_string());
            };
            let Some((sunrise, sunset)) = sun_times(
                time.day_of_year,
                latitude,
                longitude,
                time.utc_offset_minutes,
            ) else {
                return Err("no sunrise or sunset today at this latitude".to_string());
            };
            Ok(Some((sunset, sunrise)))
        }
    }
}

/// Target kelvin for the current instant, or `None` when Night Shift is off.
fn target(config: &Config, time: &LocalTime) -> Result<Option<f64>, String> {
    if !config.enabled {
        return Ok(None);
    }
    if !(1900.0..=6500.0).contains(&config.kelvin) {
        return Err("kelvin must be between 1900 and 6500".to_string());
    }
    let level = match window(config, time)? {
        None => 1.0,
        Some((start, end)) => strength(time.minute_of_day, start, end, config.transition_minutes),
    };
    Ok((level > 0.0).then(|| kelvin_for(level, config.kelvin)))
}

/// Step between updates while fading; the target only moves in `KELVIN_STEP`
/// increments, so most steps send nothing.
const RAMP_STEP: Duration = Duration::from_secs(20);

/// How long until the target can next change, or `None` when only a config
/// change can alter it (disabled, always on, or an unusable schedule).
fn next_change(config: &Config, time: &LocalTime) -> Option<Duration> {
    if !config.enabled {
        return None;
    }
    let (start, end) = window(config, time).ok()??;
    let transition = config.transition_minutes.max(1.0);
    let since_start = (time.minute_of_day - start).rem_euclid(1440.0);
    let night = (end - start).rem_euclid(1440.0);
    let minutes = if since_start < night {
        if since_start < transition {
            return Some(RAMP_STEP);
        }
        night - since_start
    } else if since_start - night < transition {
        return Some(RAMP_STEP);
    } else {
        1440.0 - since_start
    };
    // A second of margin so the wake lands inside the new interval.
    Some(Duration::from_secs_f64(minutes * 60.0 + 1.0))
}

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
    timer: libc::c_int,
}

impl Waiter {
    fn new() -> Option<Self> {
        // SAFETY: plain syscalls; the descriptors are checked and owned by the
        // process for its whole lifetime.
        unsafe {
            let inotify = libc::inotify_init1(libc::IN_CLOEXEC | libc::IN_NONBLOCK);
            let timer =
                libc::timerfd_create(libc::CLOCK_REALTIME, libc::TFD_CLOEXEC | libc::TFD_NONBLOCK);
            if inotify >= 0 && timer >= 0 {
                Some(Self { inotify, timer })
            } else {
                if inotify >= 0 {
                    libc::close(inotify);
                }
                if timer >= 0 {
                    libc::close(timer);
                }
                None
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

    fn arm(&self, after: Option<Duration>) {
        // An absolute realtime deadline survives suspend (it fires on resume)
        // and TFD_TIMER_CANCEL_ON_SET wakes us when the clock or zone changes.
        // SAFETY: `spec` and `now` are valid for the calls.
        unsafe {
            let mut spec: libc::itimerspec = std::mem::zeroed();
            if let Some(after) = after {
                let mut now: libc::timespec = std::mem::zeroed();
                libc::clock_gettime(libc::CLOCK_REALTIME, &mut now);
                let total_ns = now.tv_nsec as u128 + u128::from(after.subsec_nanos());
                spec.it_value.tv_sec = now.tv_sec
                    + after.as_secs() as libc::time_t
                    + (total_ns / 1_000_000_000) as libc::time_t;
                spec.it_value.tv_nsec = (total_ns % 1_000_000_000) as _;
            }
            libc::timerfd_settime(
                self.timer,
                libc::TFD_TIMER_ABSTIME | libc::TFD_TIMER_CANCEL_ON_SET,
                &spec,
                std::ptr::null_mut(),
            );
        }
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
                fd: self.timer,
                events: libc::POLLIN,
                revents: 0,
            },
        ];
        // SAFETY: `fds` is a valid array of two pollfd for the call.
        unsafe { libc::poll(fds.as_mut_ptr(), 2, -1) };
        let mut buffer = [0u8; 4096];
        // SAFETY: reads into a local buffer of the stated length.
        unsafe { libc::read(self.timer, buffer.as_mut_ptr().cast(), 8) };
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
            libc::close(self.timer);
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
        waiter.arm(wait);
        let events = waiter.wait();
        if endpoints.changed(&events) {
            sent = None;
            retry = FIRST_RETRY;
        } else if !watched {
            sent = None;
        }
    }
    if let Ok(socket) = discovery::discover_socket(None, None) {
        let _ = send(&socket, None);
    }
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
            waiter.arm(Some(Duration::from_secs(1)));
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
