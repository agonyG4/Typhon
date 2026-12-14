//! Pointer (mouse) preferences: user intent persisted in `pointer.json` and
//! applied by the native input backend to every libinput pointer device that
//! is not a touchpad.

use crate::private_config::{PrivateConfigError, PrivateConfigFile};
use serde::{Deserialize, Serialize};

const CONFIGURATION_FILE: &str = "pointer.json";
const VERSION: u32 = 1;
pub const MAX_DOCUMENT_BYTES: usize = 4 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PointerConfiguration {
    /// libinput acceleration speed, -1 (slowest) to 1 (fastest).
    pub speed: f64,
    /// Adaptive acceleration when true; a flat profile when false.
    pub acceleration: bool,
    /// Content follows the wheel, like a touch screen.
    pub natural_scroll: bool,
    /// The right button is the primary one.
    pub left_handed: bool,
}

impl Default for PointerConfiguration {
    fn default() -> Self {
        Self {
            speed: 0.0,
            acceleration: true,
            natural_scroll: false,
            left_handed: false,
        }
    }
}

impl PointerConfiguration {
    pub fn validate(self) -> Result<Self, &'static str> {
        if !self.speed.is_finite() || !(-1.0..=1.0).contains(&self.speed) {
            return Err("speed must be between -1 and 1");
        }
        Ok(self)
    }
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Document {
    version: u32,
    speed: f64,
    acceleration: bool,
    natural_scroll: bool,
    left_handed: bool,
}

impl Document {
    fn new(c: PointerConfiguration) -> Self {
        Self {
            version: VERSION,
            speed: c.speed,
            acceleration: c.acceleration,
            natural_scroll: c.natural_scroll,
            left_handed: c.left_handed,
        }
    }
    fn configuration(&self) -> PointerConfiguration {
        PointerConfiguration {
            speed: self.speed,
            acceleration: self.acceleration,
            natural_scroll: self.natural_scroll,
            left_handed: self.left_handed,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PointerPersistenceError {
    Unavailable,
    WriteFailed,
}

impl std::fmt::Display for PointerPersistenceError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(match self {
            Self::Unavailable => "pointer configuration persistence is unavailable",
            Self::WriteFailed => "pointer configuration could not be saved",
        })
    }
}
impl std::error::Error for PointerPersistenceError {}

#[derive(Debug)]
pub struct PointerControlState {
    file: Option<PrivateConfigFile>,
    configuration: PointerConfiguration,
}

impl PointerControlState {
    pub fn from_environment() -> Self {
        Self::from_file(PrivateConfigFile::from_environment(CONFIGURATION_FILE).ok())
    }

    fn from_file(file: Option<PrivateConfigFile>) -> Self {
        // A missing, unreadable or invalid file means the defaults.
        let configuration = file
            .as_ref()
            .and_then(|file| file.read_bytes(MAX_DOCUMENT_BYTES).ok())
            .and_then(|bytes| serde_json::from_slice::<Document>(&bytes).ok())
            .filter(|document| document.version == VERSION)
            .and_then(|document| document.configuration().validate().ok())
            .unwrap_or_default();
        Self {
            file,
            configuration,
        }
    }

    pub fn configuration(&self) -> PointerConfiguration {
        self.configuration
    }

    /// Persists first; the running configuration changes only once saved.
    pub fn set_configuration(
        &mut self,
        configuration: PointerConfiguration,
    ) -> Result<PointerConfiguration, PointerPersistenceError> {
        let file = self
            .file
            .as_ref()
            .ok_or(PointerPersistenceError::Unavailable)?;
        let bytes = serde_json::to_vec_pretty(&Document::new(configuration))
            .map_err(|_| PointerPersistenceError::WriteFailed)?;
        file.write_bytes(&bytes, MAX_DOCUMENT_BYTES)
            .map_err(|error| match error {
                PrivateConfigError::Insecure => PointerPersistenceError::Unavailable,
                _ => PointerPersistenceError::WriteFailed,
            })?;
        self.configuration = configuration;
        Ok(configuration)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_and_rejects_out_of_range_speed() {
        let mut state = PointerControlState::from_environment();
        assert_eq!(state.configuration(), PointerConfiguration::default());
        let wanted = PointerConfiguration {
            speed: -0.4,
            acceleration: false,
            natural_scroll: true,
            left_handed: true,
        };
        state.set_configuration(wanted).unwrap();
        let reread = PointerControlState::from_file(state.file.clone());
        assert_eq!(reread.configuration(), wanted);
        assert!(
            PointerConfiguration {
                speed: 1.5,
                ..wanted
            }
            .validate()
            .is_err()
        );
    }
}
