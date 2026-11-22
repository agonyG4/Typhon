//! Night Shift scheduler: warms the display on a schedule through the
//! compositor's `display.nightshift.set` control command.
//!
//! Configuration lives in
//! `${XDG_CONFIG_HOME:-$HOME/.config}/AstreaOS/typhon/night-shift.json` and is
//! re-read on every tick, so edits apply without restarting the daemon.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use oblivion_one::astreactl::{client, discovery};

const TICK: Duration = Duration::from_secs(15);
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
            schedule: Schedule::SunsetSunrise,
            latitude: None,
            longitude: None,
            from: "22:00".to_string(),
            to: "07:00".to_string(),
            kelvin: 3400.0,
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
        Ok(text) => serde_json::from_str(&text)
            .map_err(|error| format!("{}: {error}", path.display())),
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
        if since_end < transition { 1.0 - since_end / transition } else { 0.0 }
    }
}

/// Interpolate in mired (reciprocal kelvin) so the fade looks even.
fn kelvin_for(strength: f64, warmest: f64) -> f64 {
    let mired = (1.0 - strength) * (1e6 / NEUTRAL_KELVIN) + strength * (1e6 / warmest);
    let kelvin = 1e6 / mired;
    (kelvin / KELVIN_STEP).round() * KELVIN_STEP
}

/// Target kelvin for the current instant, or `None` when Night Shift is off.
fn target(config: &Config, time: &LocalTime) -> Result<Option<f64>, String> {
    if !config.enabled {
        return Ok(None);
    }
    if !(1900.0..=6500.0).contains(&config.kelvin) {
        return Err("kelvin must be between 1900 and 6500".to_string());
    }
    let level = match config.schedule {
        Schedule::Always => 1.0,
        Schedule::Custom => {
            let (Some(from), Some(to)) = (parse_clock(&config.from), parse_clock(&config.to))
            else {
                return Err("from/to must be HH:MM".to_string());
            };
            strength(time.minute_of_day, from, to, config.transition_minutes)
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
            strength(time.minute_of_day, sunset, sunrise, config.transition_minutes)
        }
    };
    Ok((level > 0.0).then(|| kelvin_for(level, config.kelvin)))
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

fn sleep_until_stopped(duration: Duration) {
    let step = Duration::from_millis(250);
    let mut remaining = duration;
    while !STOP.load(Ordering::Relaxed) && !remaining.is_zero() {
        let slice = remaining.min(step);
        std::thread::sleep(slice);
        remaining -= slice;
    }
}

/// Hold an exclusive lock for the process lifetime so Settings can start the
/// daemon whenever Night Shift is enabled without ever running two.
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

fn main() {
    let Some(_instance_lock) = acquire_instance_lock() else {
        return;
    };
    // SAFETY: the handler only stores to an atomic.
    unsafe {
        libc::signal(libc::SIGTERM, request_stop as extern "C" fn(libc::c_int) as usize);
        libc::signal(libc::SIGINT, request_stop as extern "C" fn(libc::c_int) as usize);
    }
    // What the compositor was last told; `None` forces the first send.
    let mut sent: Option<Option<f64>> = None;
    let mut last_error = String::new();
    while !STOP.load(Ordering::Relaxed) {
        let outcome = load_config()
            .and_then(|config| target(&config, &local_time()))
            .and_then(|wanted| {
                if sent == Some(wanted) {
                    return Ok(());
                }
                let socket = discovery::discover_socket(None, None)
                    .map_err(|error| error.to_string())?;
                send(&socket, wanted)?;
                sent = Some(wanted);
                Ok(())
            });
        match outcome {
            Ok(()) => last_error.clear(),
            Err(error) if error != last_error => {
                eprintln!("astrea-nightshift: {error}");
                last_error = error;
            }
            Err(_) => {}
        }
        sleep_until_stopped(TICK);
    }
    if let Ok(socket) = discovery::discover_socket(None, None) {
        let _ = send(&socket, None);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
        assert!((5.0 * 60.0..6.5 * 60.0).contains(&sunrise), "sunrise {sunrise}");
        assert!((18.0 * 60.0..19.5 * 60.0).contains(&sunset), "sunset {sunset}");
    }

    #[test]
    fn polar_night_has_no_sun_times() {
        assert!(sun_times(355, 80.0, 0.0, 0.0).is_none());
    }

    #[test]
    fn disabled_config_targets_nothing_and_bad_kelvin_is_an_error() {
        let time = LocalTime { minute_of_day: 0.0, day_of_year: 1, utc_offset_minutes: 0.0 };
        assert_eq!(target(&Config::default(), &time), Ok(None));
        let bad = Config { enabled: true, kelvin: 800.0, ..Config::default() };
        assert!(target(&bad, &time).is_err());
        let always = Config { enabled: true, schedule: Schedule::Always, ..Config::default() };
        assert_eq!(target(&always, &time), Ok(Some(3400.0)));
    }
}
