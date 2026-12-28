//! Shared Night Shift schedule for the native bootstrap and user daemon.
use std::{path::Path, time::Duration};
const NEUTRAL_KELVIN: f64 = 6500.0;
const KELVIN_STEP: f64 = 10.0;

pub use crate::night_shift_policy::{Config, LoginSource, Schedule, config_path, parse_clock, validate};

pub fn publish_login_source() -> Result<(), String> {
    use crate::night_shift_policy::{LOGIN_SOURCE_FILE, MAX_POLICY_BYTES};
    use std::os::unix::fs::DirBuilderExt;
    let home = std::env::var_os("HOME")
        .map(std::path::PathBuf::from)
        .filter(|p| p.is_absolute())
        .ok_or("missing home")?;
    let default = home.join(".config");
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .map(std::path::PathBuf::from)
        .filter(|p| p.is_absolute())
        .unwrap_or_else(|| default.clone());
    let source = LoginSource::new(base);
    if !source.validate() {
        return Err("invalid config home".into());
    }
    let path = default.join("AstreaOS/typhon").join(LOGIN_SOURCE_FILE);
    if source.config_home == default && !path.exists() {
        return Ok(());
    }
    if !default.exists() {
        match std::fs::DirBuilder::new().mode(0o700).create(&default) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error.to_string()),
        }
    }
    let store = crate::private_config::PrivateConfigFile::new(default, LOGIN_SOURCE_FILE)
        .map_err(|error| format!("{error:?}"))?;
    let bytes = serde_json::to_vec(&source).map_err(|error| error.to_string())?;
    if store.read_bytes(MAX_POLICY_BYTES).ok().as_deref() != Some(bytes.as_slice()) {
        store
            .write_bytes(&bytes, MAX_POLICY_BYTES)
            .map_err(|error| format!("{error:?}"))?;
    }
    Ok(())
}

pub fn load_config() -> Result<Config, String> {
    let Some(path) = config_path() else {
        return Ok(Config::default());
    };
    match read_policy(&path, false) {
        Ok(config) => Ok(config),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Config::default()),
        Err(error) => Err(format!("{}: {error}", path.display())),
    }
}

/// Local wall-clock position: minutes since midnight, 1-based day of year and
/// UTC offset in minutes.
pub struct LocalTime {
    pub minute_of_day: f64,
    pub day_of_year: u32,
    pub utc_offset_minutes: f64,
}

pub fn local_time() -> LocalTime {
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
pub fn sun_times(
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
pub fn strength(now: f64, start: f64, end: f64, transition: f64) -> f64 {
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
pub fn kelvin_for(strength: f64, warmest: f64) -> f64 {
    let mired = (1.0 - strength) * (1e6 / NEUTRAL_KELVIN) + strength * (1e6 / warmest);
    let kelvin = 1e6 / mired;
    (kelvin / KELVIN_STEP).round() * KELVIN_STEP
}

/// The nightly window as local `(start, end)` minutes; `None` means always on.
pub fn window(config: &Config, time: &LocalTime) -> Result<Option<(f64, f64)>, String> {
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
pub fn target(config: &Config, time: &LocalTime) -> Result<Option<f64>, String> {
    validate(config)?;
    if !config.enabled {
        return Ok(None);
    }
    let level = match window(config, time)? {
        None => 1.0,
        Some((start, end)) => strength(time.minute_of_day, start, end, config.transition_minutes),
    };
    Ok((level > 0.0).then(|| kelvin_for(level, config.kelvin)))
}

/// Step between updates while fading; the target only moves in `KELVIN_STEP`
/// increments, so most steps send nothing.
pub const RAMP_STEP: Duration = Duration::from_secs(20);

/// How long until the target can next change, or `None` when only a config
/// change can alter it (disabled, always on, or an unusable schedule).
pub fn next_change(config: &Config, time: &LocalTime) -> Option<Duration> {
    if !config.enabled {
        return None;
    }
    let midnight = || Duration::from_secs_f64((1440.0 - time.minute_of_day).max(0.0) * 60.0 + 1.0);
    let (start, end) = match window(config, time) {
        Ok(Some(window)) => window,
        Ok(None) => return None,
        Err(_) if config.schedule == Schedule::SunsetSunrise => return Some(midnight()),
        Err(_) => return None,
    };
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
    let deadline = Duration::from_secs_f64(minutes * 60.0 + 1.0);
    Some(if config.schedule == Schedule::SunsetSunrise {
        deadline.min(midnight())
    } else {
        deadline
    })
}

/// The greeter never opens a desktop home. Only the root-published policy is
/// accepted, and optional solar coordinates are not world-readable.
pub fn load_greeter() -> Result<Config, String> {
    let path = Path::new("/etc/astrea/login/night-shift.json");
    match read_policy(path, true) {
        Ok(config) => Ok(config),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Config::default()),
        Err(error) => Err(error.to_string()),
    }
}

fn read_policy(path: &Path, greeter: bool) -> std::io::Result<Config> {
    use std::{
        fs,
        io::{self, Read},
        os::unix::fs::{MetadataExt, OpenOptionsExt},
    };
    let invalid = || {
        io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid night shift policy file",
        )
    };
    if greeter
        && !path.ancestors().skip(1).all(|dir| {
            fs::symlink_metadata(dir)
                .is_ok_and(|m| m.is_dir() && m.uid() == 0 && m.mode() & 0o022 == 0)
        })
    {
        return Err(invalid());
    }
    let file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC)
        .open(path)?;
    let meta = file.metadata()?;
    let uid = if greeter {
        0
    } else {
        unsafe { libc::geteuid() }
    };
    if !meta.is_file()
        || meta.uid() != uid
        || meta.mode() & 0o022 != 0
        || (greeter && meta.mode() & 0o007 != 0)
        || meta.len() > crate::night_shift_policy::MAX_POLICY_BYTES as u64
    {
        return Err(invalid());
    }
    let mut bytes = Vec::new();
    file.take((crate::night_shift_policy::MAX_POLICY_BYTES + 1) as u64)
        .read_to_end(&mut bytes)?;
    if bytes.len() > crate::night_shift_policy::MAX_POLICY_BYTES {
        return Err(invalid());
    }
    let config = serde_json::from_slice(&bytes).map_err(|_| invalid())?;
    validate(&config).map_err(|_| invalid())?;
    Ok(config)
}

/// An absolute wall-clock deadline, independently registered in the native
/// reactor. A discontinuous clock step wakes it with ECANCELED. No thread
/// and no periodic wake are needed outside scheduled transitions.
pub struct RealtimeTimer(std::os::fd::OwnedFd);
impl RealtimeTimer {
    pub fn new() -> std::io::Result<Self> {
        use std::os::fd::FromRawFd;
        let fd = unsafe {
            libc::timerfd_create(libc::CLOCK_REALTIME, libc::TFD_CLOEXEC | libc::TFD_NONBLOCK)
        };
        if fd < 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(Self(unsafe { std::os::fd::OwnedFd::from_raw_fd(fd) }))
    }
    pub fn fd(&self) -> std::os::fd::RawFd {
        use std::os::fd::AsRawFd;
        self.0.as_raw_fd()
    }
    pub fn arm(&self, after: Option<Duration>) -> std::io::Result<()> {
        let mut spec: libc::itimerspec = unsafe { std::mem::zeroed() };
        if let Some(after) = after {
            let mut now: libc::timespec = unsafe { std::mem::zeroed() };
            if unsafe { libc::clock_gettime(libc::CLOCK_REALTIME, &mut now) } != 0 {
                return Err(std::io::Error::last_os_error());
            }
            let nanos = now.tv_nsec as u64 + u64::from(after.subsec_nanos());
            spec.it_value.tv_sec = now.tv_sec
                + after.as_secs() as libc::time_t
                + (nanos / 1_000_000_000) as libc::time_t;
            spec.it_value.tv_nsec = (nanos % 1_000_000_000) as _;
        }
        if unsafe {
            libc::timerfd_settime(
                self.fd(),
                libc::TFD_TIMER_ABSTIME | libc::TFD_TIMER_CANCEL_ON_SET,
                &spec,
                std::ptr::null_mut(),
            )
        } != 0
        {
            return Err(std::io::Error::last_os_error());
        }
        Ok(())
    }
    pub fn drain(&self) -> std::io::Result<bool> {
        let mut count = 0u64;
        let result = unsafe { libc::read(self.fd(), (&mut count as *mut u64).cast(), 8) };
        if result == 8 {
            return Ok(true);
        }
        if result < 0 {
            let error = std::io::Error::last_os_error();
            if error.raw_os_error() == Some(libc::ECANCELED) {
                return Ok(true);
            }
            if error.kind() == std::io::ErrorKind::WouldBlock {
                return Ok(false);
            }
            return Err(error);
        }
        Err(std::io::Error::other("short Night Shift timer read"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn night_shift_policy_rejects_out_of_range_and_unknown_fields() {
        for raw in [
            r#"{"enabled":true,"kelvin":7000}"#,
            r#"{"from":"25:00"}"#,
            r#"{"transition_minutes":721}"#,
            r#"{"latitude":91}"#,
            r#"{"enabled":true,"schedule":"sunset_sunrise"}"#,
            r#"{"unexpected":true}"#,
        ] {
            assert!(
                serde_json::from_str::<Config>(raw)
                    .map_err(|e| e.to_string())
                    .and_then(|c| validate(&c))
                    .is_err(),
                "{raw}"
            );
        }
    }

    #[test]
    fn realtime_clock_wakes_once_and_disarms() {
        let clock = RealtimeTimer::new().unwrap();
        assert!(!clock.drain().unwrap());
        clock.arm(Some(Duration::from_millis(10))).unwrap();
        let mut poll = libc::pollfd {
            fd: clock.fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        assert_eq!(unsafe { libc::poll(&mut poll, 1, 1000) }, 1);
        assert!(clock.drain().unwrap());
        assert!(!clock.drain().unwrap());
        clock.arm(None).unwrap();
        assert_eq!(unsafe { libc::poll(&mut poll, 1, 10) }, 0);
    }

    #[test]
    fn login_source_contract_is_absolute_and_versioned() {
        use crate::night_shift_policy::LoginSource;
        let source = LoginSource::new("/home/test/custom-config".into());
        assert!(source.validate());
        assert_eq!(
            source.policy_path(),
            Path::new("/home/test/custom-config/AstreaOS/typhon/night-shift.json")
        );
        assert!(!LoginSource::new("relative".into()).validate());
        let source: LoginSource =
            serde_json::from_str(r#"{"version":2,"config_home":"/home/test"}"#).unwrap();
        assert!(!source.validate());
    }

    #[test]
    fn boot_uses_current_time_not_last_applied_temperature() {
        let config = Config {
            enabled: true,
            kelvin: 4904.0,
            ..Config::default()
        };
        let at = |minute_of_day| LocalTime {
            minute_of_day,
            day_of_year: 345,
            utc_offset_minutes: -180.0,
        };
        assert_eq!(target(&config, &at(23.0 * 60.0)), Ok(Some(4900.0)));
        assert_eq!(target(&config, &at(3.0 * 60.0)), Ok(Some(4900.0)));
        assert_eq!(target(&config, &at(12.0 * 60.0)), Ok(None));
        let partial = target(&config, &at(22.0 * 60.0 + 15.0)).unwrap().unwrap();
        assert!(partial > 4900.0 && partial < 6500.0);
    }
}
