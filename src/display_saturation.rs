//! Persisted display saturation for `display.saturation.*`.
//!
//! The factor multiplies into the CRTC CTM next to the white point and Night
//! Shift (see `native::kms::color`). A missing or invalid file means 1.0.

use crate::native::kms::color::SATURATION_RANGE;
use crate::private_config::{PrivateConfigError, PrivateConfigFile};
use serde::{Deserialize, Serialize};

const CONFIG_FILE: &str = "display-saturation.json";
const MAX_CONFIG_BYTES: usize = 128;

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct DisplaySaturationDocument {
    saturation: f64,
}

/// A wire or saved factor, or `None` outside 0..=2 (or not finite).
pub fn valid_saturation(value: f64) -> Option<f64> {
    (value.is_finite() && SATURATION_RANGE.contains(&value)).then_some(value)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DisplaySaturationStore {
    file: Result<PrivateConfigFile, PrivateConfigError>,
}

impl DisplaySaturationStore {
    pub fn from_environment() -> Self {
        Self {
            file: PrivateConfigFile::from_environment(CONFIG_FILE),
        }
    }

    #[cfg(test)]
    fn in_config_home(config_home: std::path::PathBuf) -> Self {
        Self {
            file: PrivateConfigFile::new(config_home, CONFIG_FILE),
        }
    }

    /// The saved factor, or `None` when the file is missing or invalid.
    pub fn load(&self) -> Option<f64> {
        let bytes = self.file.as_ref().ok()?.read_bytes(MAX_CONFIG_BYTES).ok()?;
        let document: DisplaySaturationDocument = serde_json::from_slice(&bytes).ok()?;
        valid_saturation(document.saturation)
    }

    /// The greeter uses a root-published numeric profile, never a desktop home.
    pub fn load_greeter() -> Option<f64> {
        use std::{fs::{self, OpenOptions}, io::Read, os::unix::fs::{MetadataExt, OpenOptionsExt}, path::Path};
        let path = Path::new("/etc/astrea/login/display-saturation.json");
        if path.canonicalize().ok()?.as_path() != path
            || !path.ancestors().skip(1).all(|dir| fs::symlink_metadata(dir)
                .is_ok_and(|m| m.is_dir() && m.uid() == 0 && m.mode() & 0o022 == 0))
        {
            return None;
        }
        let file = OpenOptions::new().read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC)
            .open(path).ok()?;
        let meta = file.metadata().ok()?;
        if !meta.is_file() || meta.uid() != 0 || meta.mode() & 0o022 != 0
            || meta.len() > MAX_CONFIG_BYTES as u64
        {
            return None;
        }
        let mut bytes = Vec::new();
        file.take((MAX_CONFIG_BYTES + 1) as u64).read_to_end(&mut bytes).ok()?;
        if bytes.len() > MAX_CONFIG_BYTES { return None; }
        let document: DisplaySaturationDocument = serde_json::from_slice(&bytes).ok()?;
        valid_saturation(document.saturation)
    }

    /// A greeter or staged desktop handoff owns its color baseline, including
    /// explicit identity when no preference exists. Normal desktop launches
    /// without a preference continue to leave driver color untouched.
    pub fn startup_value(greeter: bool) -> Option<f64> {
        if greeter {
            Some(Self::load_greeter().unwrap_or(1.0))
        } else {
            Self::from_environment().load().or_else(|| {
                (std::env::var_os("ASTREA_SESSION_HANDOFF").as_deref()
                    == Some(std::ffi::OsStr::new("1"))).then_some(1.0)
            })
        }
    }

    pub fn save(&self, saturation: f64) -> Result<(), PrivateConfigError> {
        let bytes = serde_json::to_vec(&DisplaySaturationDocument { saturation })
            .map_err(|_| PrivateConfigError::WriteFailed)?;
        self.file
            .as_ref()
            .map_err(|error| *error)?
            .write_bytes(&bytes, MAX_CONFIG_BYTES)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, os::unix::fs::PermissionsExt};

    #[test]
    fn range_is_zero_to_two() {
        assert_eq!(valid_saturation(0.0), Some(0.0));
        assert_eq!(valid_saturation(2.0), Some(2.0));
        assert!(valid_saturation(2.01).is_none());
        assert!(valid_saturation(-0.1).is_none());
        assert!(valid_saturation(f64::NAN).is_none());
    }

    #[test]
    fn saved_factor_round_trips() {
        let directory = std::env::temp_dir().join(format!(
            "typhon-display-saturation-{}",
            std::process::id()
        ));
        fs::create_dir_all(&directory).unwrap();
        fs::set_permissions(&directory, fs::Permissions::from_mode(0o700)).unwrap();
        let store = DisplaySaturationStore::in_config_home(directory.clone());
        assert_eq!(store.load(), None);
        store.save(1.35).unwrap();
        assert_eq!(
            DisplaySaturationStore::in_config_home(directory.clone()).load(),
            Some(1.35)
        );
        fs::remove_dir_all(directory).unwrap();
    }
}
