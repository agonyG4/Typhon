//! Rounded window corners: user-adjustable radius and the per-window mask the
//! renderer applies. Maximized and fullscreen windows always use radius zero.

use crate::private_config::PrivateConfigFile;
use serde::{Deserialize, Serialize};

const CONFIGURATION_FILE: &str = "window-corners.json";
const MAX_DOCUMENT_BYTES: usize = 4 * 1024;
const ENVIRONMENT_OVERRIDE: &str = "TYPHON_WINDOW_CORNER_RADIUS";

/// Largest accepted radius in logical pixels.
pub const MAX_WINDOW_CORNER_RADIUS: f32 = 64.0;
/// Radius used when no configuration exists.
pub const DEFAULT_WINDOW_CORNER_RADIUS: f32 = 12.0;

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WindowCornerConfig {
    pub version: u32,
    pub radius: f32,
}

impl Default for WindowCornerConfig {
    fn default() -> Self {
        Self {
            version: 1,
            radius: DEFAULT_WINDOW_CORNER_RADIUS,
        }
    }
}

impl WindowCornerConfig {
    /// Clamp a requested radius to the supported range; non-finite is zero.
    pub fn sanitize_radius(radius: f32) -> f32 {
        if radius.is_finite() {
            radius.clamp(0.0, MAX_WINDOW_CORNER_RADIUS)
        } else {
            0.0
        }
    }

    /// Environment override, then the config file, then the default.
    pub fn load() -> Self {
        if let Some(radius) = std::env::var(ENVIRONMENT_OVERRIDE)
            .ok()
            .and_then(|value| value.trim().parse::<f32>().ok())
        {
            return Self {
                version: 1,
                radius: Self::sanitize_radius(radius),
            };
        }
        let Ok(file) = PrivateConfigFile::from_environment(CONFIGURATION_FILE) else {
            return Self::default();
        };
        let Ok(bytes) = file.read_bytes(MAX_DOCUMENT_BYTES) else {
            return Self::default();
        };
        match serde_json::from_slice::<Self>(&bytes) {
            Ok(config) if config.version == 1 => Self {
                version: 1,
                radius: Self::sanitize_radius(config.radius),
            },
            _ => Self::default(),
        }
    }

    pub fn save(&self) -> Result<(), String> {
        let file = PrivateConfigFile::from_environment(CONFIGURATION_FILE)
            .map_err(|error| format!("window corner config unavailable: {error:?}"))?;
        let bytes = serde_json::to_vec_pretty(self).map_err(|error| error.to_string())?;
        file.write_bytes(&bytes, MAX_DOCUMENT_BYTES)
            .map_err(|error| format!("window corner config not saved: {error:?}"))
    }
}

/// Rounded-corner mask for one toplevel window, keyed by its root surface.
///
/// `insets` are the logical distances from the root surface rectangle to the
/// window geometry (left, top, right, bottom); they exclude client-drawn
/// shadows. Windows with a server-side decoration use the decoration frame
/// instead.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WindowCornerMask {
    pub root_surface_id: u32,
    pub radius: f32,
    pub insets: [f32; 4],
    /// Whether this window holds keyboard focus; picks its shadow strength.
    pub focused: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn radius_is_clamped_and_non_finite_is_square() {
        assert_eq!(WindowCornerConfig::sanitize_radius(-3.0), 0.0);
        assert_eq!(WindowCornerConfig::sanitize_radius(200.0), 64.0);
        assert_eq!(WindowCornerConfig::sanitize_radius(f32::NAN), 0.0);
        assert_eq!(WindowCornerConfig::sanitize_radius(9.5), 9.5);
    }

    #[test]
    fn document_round_trips() {
        let json = br#"{"version":1,"radius":8.0}"#;
        let config: WindowCornerConfig = serde_json::from_slice(json).unwrap();
        assert_eq!(config.radius, 8.0);
        assert!(
            serde_json::from_slice::<WindowCornerConfig>(br#"{"version":1,"radius":1,"x":2}"#)
                .is_err()
        );
    }
}
