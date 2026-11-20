//! Compositor-drawn drop shadows for ordinary windows. Tiled clients no longer
//! draw their own shadow, so Typhon draws one behind every window whose frame
//! it rounds. The falloff follows Hyprland's drop shadow: a rounded rectangle
//! offset downwards, fading over `range` with exponent `power`.

use crate::private_config::{PrivateConfigError, PrivateConfigFile};
use serde::{Deserialize, Serialize};
use std::sync::{LazyLock, RwLock};

const ENVIRONMENT_OVERRIDE: &str = "TYPHON_WINDOW_SHADOW";
const CONFIG_FILE: &str = "window-shadows.json";
const MAX_CONFIG_BYTES: usize = 1024;

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct WindowShadowConfiguration {
    enabled: bool,
    intensity: u8,
    range: u8,
    offset_y: u8,
}

impl Default for WindowShadowConfiguration {
    fn default() -> Self {
        Self {
            enabled: true,
            intensity: 35,
            range: 28,
            offset_y: 8,
        }
    }
}

impl WindowShadowConfiguration {
    fn valid(self) -> bool {
        self.intensity <= 100 && (4..=64).contains(&self.range) && self.offset_y <= 24
    }

    fn style(self) -> WindowShadowStyle {
        let defaults = Self::default();
        let focused_alpha = f32::from(self.intensity) / 100.0;
        WindowShadowStyle {
            range: f32::from(self.range),
            offset_y: f32::from(self.offset_y),
            focused_alpha,
            unfocused_alpha: f32::from(self.intensity) * (0.22 / f32::from(defaults.intensity)),
            power: 3.0,
        }
    }
}

#[derive(Clone, Copy, Debug, Deserialize)]
#[serde(
    tag = "field",
    content = "value",
    rename_all = "camelCase",
    deny_unknown_fields
)]
pub enum WindowShadowEdit {
    Enabled(bool),
    Intensity(u8),
    Range(u8),
    OffsetY(u8),
    Reset,
}

impl WindowShadowEdit {
    fn apply(self, mut configuration: WindowShadowConfiguration) -> WindowShadowConfiguration {
        match self {
            Self::Enabled(enabled) => configuration.enabled = enabled,
            Self::Intensity(intensity) => configuration.intensity = intensity,
            Self::Range(range) => configuration.range = range,
            Self::OffsetY(offset_y) => configuration.offset_y = offset_y,
            Self::Reset => configuration = WindowShadowConfiguration::default(),
        }
        configuration
    }
}

#[derive(Clone, Copy, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WindowShadowSnapshot {
    #[serde(flatten)]
    configuration: WindowShadowConfiguration,
    locked: bool,
}

#[derive(Clone, Copy, Debug)]
pub enum WindowShadowSetError {
    Invalid,
    Locked,
    Persistence(PrivateConfigError),
}

struct WindowShadowState {
    file: Result<PrivateConfigFile, PrivateConfigError>,
    configuration: RwLock<WindowShadowConfiguration>,
    locked: bool,
}

impl WindowShadowState {
    fn new(file: Result<PrivateConfigFile, PrivateConfigError>, locked: bool) -> Self {
        let configuration = file
            .as_ref()
            .ok()
            .and_then(|file| file.read_bytes(MAX_CONFIG_BYTES).ok())
            .and_then(|bytes| serde_json::from_slice::<WindowShadowConfiguration>(&bytes).ok())
            .filter(|configuration| configuration.valid())
            .unwrap_or_default();
        Self {
            file,
            configuration: RwLock::new(configuration),
            locked,
        }
    }

    fn snapshot(&self) -> WindowShadowSnapshot {
        let configuration = *self
            .configuration
            .read()
            .unwrap_or_else(|error| error.into_inner());
        WindowShadowSnapshot {
            configuration: WindowShadowConfiguration {
                enabled: configuration.enabled && !self.locked,
                ..configuration
            },
            locked: self.locked,
        }
    }

    fn edit(&self, edit: WindowShadowEdit) -> Result<WindowShadowSnapshot, WindowShadowSetError> {
        if self.locked {
            return Err(WindowShadowSetError::Locked);
        }
        let mut current = self
            .configuration
            .write()
            .unwrap_or_else(|error| error.into_inner());
        let next = edit.apply(*current);
        if !next.valid() {
            return Err(WindowShadowSetError::Invalid);
        }
        if *current != next {
            let bytes = serde_json::to_vec(&next)
                .map_err(|_| WindowShadowSetError::Persistence(PrivateConfigError::WriteFailed))?;
            self.file
                .as_ref()
                .map_err(|error| WindowShadowSetError::Persistence(*error))?
                .write_bytes(&bytes, MAX_CONFIG_BYTES)
                .map_err(WindowShadowSetError::Persistence)?;
            *current = next;
        }
        Ok(WindowShadowSnapshot {
            configuration: next,
            locked: false,
        })
    }
}

static STATE: LazyLock<WindowShadowState> = LazyLock::new(|| {
    let value = std::env::var(ENVIRONMENT_OVERRIDE).ok();
    WindowShadowState::new(
        PrivateConfigFile::from_environment(CONFIG_FILE),
        shadows_disabled_by_environment(value.as_deref()),
    )
});

pub fn window_shadow_snapshot() -> WindowShadowSnapshot {
    STATE.snapshot()
}

pub fn set_window_shadow_configuration(
    edit: WindowShadowEdit,
) -> Result<WindowShadowSnapshot, WindowShadowSetError> {
    STATE.edit(edit)
}

/// Shadow appearance in logical pixels and alpha.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WindowShadowStyle {
    /// Distance over which the shadow fades out, in logical pixels.
    pub range: f32,
    /// Vertical offset of the shadow below the window, in logical pixels.
    pub offset_y: f32,
    pub focused_alpha: f32,
    pub unfocused_alpha: f32,
    /// Falloff exponent; larger values concentrate the shadow near the window.
    pub power: f32,
}

impl Default for WindowShadowStyle {
    fn default() -> Self {
        WindowShadowConfiguration::default().style()
    }
}

impl WindowShadowStyle {
    pub fn signature(self) -> u64 {
        u64::from(self.range.to_bits())
            ^ (u64::from(self.offset_y.to_bits()) << 32)
            ^ (u64::from(self.premultiplied_rgba(true)[3]) << 8)
            ^ u64::from(self.premultiplied_rgba(false)[3])
    }

    /// Peak alpha of the shadow for a focused or unfocused window.
    pub fn alpha(&self, focused: bool) -> f32 {
        if focused {
            self.focused_alpha
        } else {
            self.unfocused_alpha
        }
    }

    /// Premultiplied black at the peak alpha, as the solid layer colour.
    pub fn premultiplied_rgba(&self, focused: bool) -> [u8; 4] {
        let alpha = self.alpha(focused).clamp(0.0, 1.0);
        [0, 0, 0, (alpha * 255.0).round() as u8]
    }
}

/// Effective shadow style, including the process-level disable override.
pub fn window_shadow_style() -> Option<WindowShadowStyle> {
    let config = window_shadow_snapshot().configuration;
    (config.enabled && config.intensity > 0).then(|| config.style())
}

fn shadows_disabled_by_environment(value: Option<&str>) -> bool {
    matches!(value.map(str::trim), Some("0" | "off" | "false" | "no"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn environment_switch_disables_shadows() {
        assert!(shadows_disabled_by_environment(Some("0")));
        assert!(shadows_disabled_by_environment(Some(" off ")));
        assert!(!shadows_disabled_by_environment(None));
        assert!(!shadows_disabled_by_environment(Some("1")));
    }

    #[test]
    fn shadow_edit_accepts_the_settings_wire_format() {
        let offset: WindowShadowEdit =
            serde_json::from_value(serde_json::json!({"field": "offsetY", "value": 16})).unwrap();
        assert!(matches!(offset, WindowShadowEdit::OffsetY(16)));
        let reset: WindowShadowEdit =
            serde_json::from_value(serde_json::json!({"field": "reset"})).unwrap();
        assert!(matches!(reset, WindowShadowEdit::Reset));
        let snapshot = WindowShadowSnapshot {
            configuration: offset.apply(WindowShadowConfiguration::default()),
            locked: false,
        };
        assert_eq!(
            serde_json::json!(snapshot),
            serde_json::json!({
                "enabled": true, "intensity": 35, "range": 28, "offsetY": 16, "locked": false
            })
        );
    }

    #[test]
    fn valid_shadow_edits_persist_and_invalid_edits_leave_the_current_style() {
        let file = PrivateConfigFile::from_environment(CONFIG_FILE).unwrap();
        let state = WindowShadowState::new(Ok(file.clone()), false);
        state.edit(WindowShadowEdit::Intensity(55)).unwrap();
        state.edit(WindowShadowEdit::OffsetY(16)).unwrap();
        assert!(matches!(
            state.edit(WindowShadowEdit::Range(0)),
            Err(WindowShadowSetError::Invalid)
        ));

        let restarted = WindowShadowState::new(Ok(file), false);
        let saved = restarted.snapshot().configuration;
        assert_eq!(saved.intensity, 55);
        assert_eq!(saved.offset_y, 16);
        assert_eq!(saved.range, 28);
        let reset = restarted.edit(WindowShadowEdit::Reset).unwrap();
        assert_eq!(reset.configuration, WindowShadowConfiguration::default());
    }

    #[test]
    fn focused_shadow_is_darker_and_premultiplied_black() {
        let style = WindowShadowStyle::default();
        assert!(style.alpha(true) > style.alpha(false));
        assert_eq!(style.premultiplied_rgba(true), [0, 0, 0, 89]);
        assert_eq!(style.premultiplied_rgba(false), [0, 0, 0, 56]);
    }
}
