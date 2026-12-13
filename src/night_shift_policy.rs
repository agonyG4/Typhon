//! Night Shift policy contract v1. Vendored identically in Typhon and Eclipse.
//! No compositor or privileged runtime dependencies.
use std::path::{Path, PathBuf};
pub const MAX_POLICY_BYTES: usize = 4096;
pub const LOGIN_SOURCE_FILE: &str = "night-shift-source.json";
#[derive(Debug, Clone, serde::Deserialize, serde::Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    pub enabled: bool,
    pub schedule: Schedule,
    /// Degrees north, for `sunset_sunrise`.
    pub latitude: Option<f64>,
    /// Degrees east, for `sunset_sunrise`.
    pub longitude: Option<f64>,
    /// `HH:MM` local time Night Shift starts, for `custom`.
    pub from: String,
    /// `HH:MM` local time Night Shift ends, for `custom`.
    pub to: String,
    /// Warmest color temperature reached (1900..=6500).
    pub kelvin: f64,
    /// Minutes each fade in and out takes.
    pub transition_minutes: f64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Schedule {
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

pub fn config_path() -> Option<PathBuf> {
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".config")))?;
    Some(policy_path(&base))
}

pub fn parse_clock(text: &str) -> Option<f64> {
    let (hours, minutes) = text.split_once(':')?;
    let (hours, minutes): (u32, u32) = (hours.parse().ok()?, minutes.parse().ok()?);
    (hours < 24 && minutes < 60).then(|| f64::from(hours * 60 + minutes))
}

pub fn validate(config: &Config) -> Result<(), String> {
    if !(1900.0..=6500.0).contains(&config.kelvin)
        || !(1.0..=180.0).contains(&config.transition_minutes)
        || parse_clock(&config.from).is_none()
        || parse_clock(&config.to).is_none()
        || config
            .latitude
            .is_some_and(|v| !(-90.0..=90.0).contains(&v))
        || config
            .longitude
            .is_some_and(|v| !(-180.0..=180.0).contains(&v))
        || (config.enabled
            && config.schedule == Schedule::SunsetSunrise
            && (config.latitude.is_none() || config.longitude.is_none()))
    {
        return Err("invalid night shift policy".into());
    }
    Ok(())
}

#[derive(Debug, Clone, serde::Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub struct LoginSource {
    pub version: u32,
    pub config_home: PathBuf,
}

impl LoginSource {
    pub fn new(config_home: PathBuf) -> Self {
        Self {
            version: 1,
            config_home,
        }
    }
    pub fn validate(&self) -> bool {
        self.version == 1
            && self.config_home.is_absolute()
            && self.config_home.as_os_str().len() <= 4096
    }
    pub fn policy_path(&self) -> PathBuf {
        policy_path(&self.config_home)
    }
}
pub fn policy_path(base: &Path) -> PathBuf {
    base.join("AstreaOS/typhon/night-shift.json")
}
