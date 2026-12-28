//! Validated user intent for the animation control plane.

use super::{
    AnimationRuntimeCapabilities,
    catalog::{AnimationEffect, AnimationPreset, AnimationSlot},
};
use crate::cursor_magnifier::ShakeCursorSettings;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

pub const ANIMATION_CONFIGURATION_VERSION: u32 = 1;
pub const MIN_ANIMATION_SPEED: f64 = 0.5;
pub const MAX_ANIMATION_SPEED: f64 = 2.0;
pub const MAX_ANIMATION_OVERRIDES: usize = AnimationSlot::ALL.len();
/// Per-slot speed multipliers apply on top of the global speed.
pub const MIN_SLOT_SPEED: f64 = 0.25;
pub const MAX_SLOT_SPEED: f64 = 4.0;

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, PartialEq)]
pub struct AnimationConfiguration {
    pub enabled: bool,
    pub animate_maximized_window_open: bool,
    /// The wallpaper moves with each workspace during a slide, like KWin's
    /// "Slide desktop background".
    pub slide_wallpaper: bool,
    pub click_wallpaper_reveals_desktop: bool,
    /// Moving the focused window to another workspace also switches to it.
    pub follow_moved_window: bool,
    /// While a special workspace is shown, the workspace shortcuts address the
    /// numbered specials.
    pub multiple_special_workspaces: bool,
    /// Raising a window pushes the windows that covered it out of the way and
    /// lets them settle back beneath it, like KWin's Slide Back.
    pub window_slide_back: bool,
    /// A window entering fullscreen moves to its own workspace and returns to
    /// its original one when fullscreen ends, like macOS Spaces.
    pub fullscreen_workspace: bool,
    /// Shake the pointer to find it.
    pub cursor_shake: ShakeCursorSettings,
    pub preset: AnimationPreset,
    pub speed: f64,
    pub overrides: BTreeMap<AnimationSlot, AnimationEffect>,
    pub slot_speeds: BTreeMap<AnimationSlot, f64>,
}

impl Default for AnimationConfiguration {
    fn default() -> Self {
        Self {
            enabled: true,
            animate_maximized_window_open: true,
            slide_wallpaper: false,
            click_wallpaper_reveals_desktop: true,
            follow_moved_window: true,
            multiple_special_workspaces: true,
            window_slide_back: true,
            fullscreen_workspace: true,
            cursor_shake: ShakeCursorSettings::default(),
            preset: AnimationPreset::Astrea,
            speed: 1.0,
            overrides: BTreeMap::new(),
            slot_speeds: BTreeMap::new(),
        }
    }
}

impl AnimationConfiguration {
    pub fn validate(&self) -> Result<(), AnimationConfigurationError> {
        if !self.speed.is_finite()
            || !(MIN_ANIMATION_SPEED..=MAX_ANIMATION_SPEED).contains(&self.speed)
        {
            return Err(AnimationConfigurationError::InvalidSpeed);
        }
        if !self.cursor_shake.is_valid() {
            return Err(AnimationConfigurationError::InvalidCursorShake);
        }
        if self.overrides.len() > MAX_ANIMATION_OVERRIDES {
            return Err(AnimationConfigurationError::TooManyOverrides);
        }
        for (&slot, &speed) in &self.slot_speeds {
            if !speed.is_finite() || !(MIN_SLOT_SPEED..=MAX_SLOT_SPEED).contains(&speed) {
                return Err(AnimationConfigurationError::InvalidSlotSpeed(slot));
            }
        }
        for (&slot, &effect) in &self.overrides {
            if !effect.is_available_for_slot(slot) {
                return Err(AnimationConfigurationError::PlannedEffect { slot, effect });
            }
            if !effect.compatible_with(slot) {
                return Err(AnimationConfigurationError::IncompatibleEffect { slot, effect });
            }
        }
        Ok(())
    }

    /// Global speed times the slot's own multiplier.
    pub fn speed_for(&self, slot: AnimationSlot) -> f64 {
        self.speed * self.slot_speeds.get(&slot).copied().unwrap_or(1.0)
    }

    pub fn requested_effect(&self, slot: AnimationSlot) -> (AnimationEffect, bool) {
        match self.overrides.get(&slot) {
            Some(effect) => (*effect, true),
            None => (self.preset.requested_effect(slot), false),
        }
    }

    pub fn validate_runtime_mutation(
        &self,
        current: &Self,
        runtime_capabilities: AnimationRuntimeCapabilities,
    ) -> Result<(), AnimationConfigurationError> {
        for (&slot, &effect) in &self.overrides {
            if current.overrides.get(&slot) == Some(&effect) {
                continue;
            }
            if !effect.is_available_for_slot(slot) {
                return Err(AnimationConfigurationError::PlannedEffect { slot, effect });
            }
            if !effect.is_executable_for(slot, runtime_capabilities) {
                return Err(AnimationConfigurationError::UnavailableEffect { slot, effect });
            }
        }
        Ok(())
    }

    pub fn clear_overrides(&mut self) {
        self.overrides.clear();
    }

    pub fn to_document(&self) -> AnimationConfigurationDocument {
        AnimationConfigurationDocument {
            version: ANIMATION_CONFIGURATION_VERSION,
            enabled: self.enabled,
            animate_maximized_window_open: self.animate_maximized_window_open,
            slide_wallpaper: self.slide_wallpaper,
            click_wallpaper_reveals_desktop: self.click_wallpaper_reveals_desktop,
            follow_moved_window: self.follow_moved_window,
            multiple_special_workspaces: self.multiple_special_workspaces,
            window_slide_back: self.window_slide_back,
            fullscreen_workspace: self.fullscreen_workspace,
            cursor_shake: self.cursor_shake,
            preset: self.preset.id().to_string(),
            speed: self.speed,
            overrides: self
                .overrides
                .iter()
                .map(|(slot, effect)| (slot.id().to_string(), effect.id().to_string()))
                .collect(),
            slot_speeds: self
                .slot_speeds
                .iter()
                .map(|(slot, speed)| (slot.id().to_string(), *speed))
                .collect(),
        }
    }

    pub fn from_document(
        document: AnimationConfigurationDocument,
    ) -> Result<Self, AnimationConfigurationError> {
        if document.version != ANIMATION_CONFIGURATION_VERSION {
            return Err(AnimationConfigurationError::UnsupportedVersion(
                document.version,
            ));
        }
        if document.overrides.len() > MAX_ANIMATION_OVERRIDES {
            return Err(AnimationConfigurationError::TooManyOverrides);
        }
        let preset = AnimationPreset::parse(&document.preset)
            .ok_or_else(|| AnimationConfigurationError::UnknownPreset(document.preset.clone()))?;
        let mut overrides = BTreeMap::new();
        for (slot_id, effect_id) in document.overrides {
            let slot = AnimationSlot::parse(&slot_id)
                .ok_or(AnimationConfigurationError::UnknownSlot(slot_id))?;
            let effect = AnimationEffect::parse(&effect_id)
                .ok_or(AnimationConfigurationError::UnknownEffect(effect_id))?;
            if overrides.insert(slot, effect).is_some() {
                return Err(AnimationConfigurationError::DuplicateSlot(slot));
            }
        }
        let mut slot_speeds = BTreeMap::new();
        for (slot_id, speed) in document.slot_speeds {
            let slot = AnimationSlot::parse(&slot_id)
                .ok_or(AnimationConfigurationError::UnknownSlot(slot_id))?;
            slot_speeds.insert(slot, speed);
        }
        let configuration = Self {
            enabled: document.enabled,
            animate_maximized_window_open: document.animate_maximized_window_open,
            slide_wallpaper: document.slide_wallpaper,
            click_wallpaper_reveals_desktop: document.click_wallpaper_reveals_desktop,
            follow_moved_window: document.follow_moved_window,
            multiple_special_workspaces: document.multiple_special_workspaces,
            window_slide_back: document.window_slide_back,
            fullscreen_workspace: document.fullscreen_workspace,
            cursor_shake: document.cursor_shake,
            preset,
            speed: document.speed,
            overrides,
            slot_speeds,
        };
        configuration.validate()?;
        Ok(configuration)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AnimationConfigurationDocument {
    pub version: u32,
    pub enabled: bool,
    #[serde(default = "default_true")]
    pub animate_maximized_window_open: bool,
    #[serde(default)]
    pub slide_wallpaper: bool,
    #[serde(default = "default_true")]
    pub click_wallpaper_reveals_desktop: bool,
    #[serde(default = "default_true")]
    pub follow_moved_window: bool,
    #[serde(default = "default_true")]
    pub multiple_special_workspaces: bool,
    #[serde(default = "default_true")]
    pub window_slide_back: bool,
    #[serde(default = "default_true")]
    pub fullscreen_workspace: bool,
    #[serde(default)]
    pub cursor_shake: ShakeCursorSettings,
    pub preset: String,
    pub speed: f64,
    #[serde(default)]
    pub overrides: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub slot_speeds: BTreeMap<String, f64>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum AnimationConfigurationError {
    UnsupportedVersion(u32),
    UnknownPreset(String),
    UnknownSlot(String),
    UnknownEffect(String),
    DuplicateSlot(AnimationSlot),
    InvalidSpeed,
    InvalidCursorShake,
    InvalidSlotSpeed(AnimationSlot),
    TooManyOverrides,
    PlannedEffect {
        slot: AnimationSlot,
        effect: AnimationEffect,
    },
    UnavailableEffect {
        slot: AnimationSlot,
        effect: AnimationEffect,
    },
    IncompatibleEffect {
        slot: AnimationSlot,
        effect: AnimationEffect,
    },
}

impl std::fmt::Display for AnimationConfigurationError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::UnsupportedVersion(version) => write!(formatter, "unsupported version {version}"),
            Self::UnknownPreset(value) => write!(formatter, "unknown preset {value}"),
            Self::UnknownSlot(value) => write!(formatter, "unknown slot {value}"),
            Self::UnknownEffect(value) => write!(formatter, "unknown effect {value}"),
            Self::DuplicateSlot(slot) => write!(formatter, "duplicate slot {}", slot.id()),
            Self::InvalidSpeed => formatter.write_str("animation speed is outside 0.5..=2.0"),
            Self::InvalidCursorShake => {
                formatter.write_str("cursor shake settings are out of range")
            }
            Self::InvalidSlotSpeed(slot) => write!(
                formatter,
                "speed for slot {} is outside 0.25..=4.0",
                slot.id()
            ),
            Self::TooManyOverrides => formatter.write_str("too many animation overrides"),
            Self::PlannedEffect { slot, effect } => write!(
                formatter,
                "effect {} for slot {} is planned",
                effect.id(),
                slot.id()
            ),
            Self::UnavailableEffect { slot, effect } => write!(
                formatter,
                "effect {} for slot {} is unavailable in this runtime",
                effect.id(),
                slot.id()
            ),
            Self::IncompatibleEffect { slot, effect } => write!(
                formatter,
                "effect {} is incompatible with slot {}",
                effect.id(),
                slot.id()
            ),
        }
    }
}

impl std::error::Error for AnimationConfigurationError {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clean_default_is_astrea_at_normal_speed() {
        let config = AnimationConfiguration::default();
        assert!(config.enabled);
        assert_eq!(config.preset, AnimationPreset::Astrea);
        assert_eq!(config.speed, 1.0);
        assert!(config.overrides.is_empty());
        assert!(config.animate_maximized_window_open);
    }

    #[test]
    fn slot_speed_multiplies_the_global_speed_and_round_trips() {
        let mut config = AnimationConfiguration {
            speed: 1.5,
            ..AnimationConfiguration::default()
        };
        config
            .slot_speeds
            .insert(AnimationSlot::WorkspaceSwitch, 0.5);
        assert_eq!(config.speed_for(AnimationSlot::WorkspaceSwitch), 0.75);
        assert_eq!(config.speed_for(AnimationSlot::WindowOpen), 1.5);

        let restored = AnimationConfiguration::from_document(config.to_document()).unwrap();
        assert_eq!(restored, config);

        config.slot_speeds.insert(AnimationSlot::WindowOpen, 8.0);
        assert_eq!(
            config.validate(),
            Err(AnimationConfigurationError::InvalidSlotSpeed(
                AnimationSlot::WindowOpen
            ))
        );
    }

    #[test]
    fn override_wins_and_clearing_restores_the_preset() {
        let mut config = AnimationConfiguration::default();
        config
            .overrides
            .insert(AnimationSlot::WindowMove, AnimationEffect::GeometrySpring);
        assert_eq!(
            config.requested_effect(AnimationSlot::WindowMove),
            (AnimationEffect::GeometrySpring, true)
        );
        config.clear_overrides();
        assert_eq!(
            config.requested_effect(AnimationSlot::WindowMove),
            (AnimationEffect::GeometryEase, false)
        );
    }

    #[test]
    fn invalid_speed_is_rejected_and_lamp_manual_override_is_accepted() {
        let mut document = AnimationConfiguration::default().to_document();
        document.speed = 3.0;
        assert_eq!(
            AnimationConfiguration::from_document(document),
            Err(AnimationConfigurationError::InvalidSpeed)
        );
        let mut document = AnimationConfiguration::default().to_document();
        document
            .overrides
            .insert("window.minimize".into(), "minimize.lamp".into());
        assert!(AnimationConfiguration::from_document(document).is_ok());
    }

    #[test]
    fn runtime_unavailable_lamp_override_is_rejected_only_when_newly_introduced() {
        let mut current = AnimationConfiguration::default();
        current
            .overrides
            .insert(AnimationSlot::WindowMinimize, AnimationEffect::MinimizeLamp);
        let mut candidate = current.clone();
        candidate.speed = 1.25;
        assert!(
            candidate
                .validate_runtime_mutation(
                    &current,
                    super::super::AnimationRuntimeCapabilities::default()
                )
                .is_ok()
        );

        let mut new_candidate = AnimationConfiguration::default();
        new_candidate
            .overrides
            .insert(AnimationSlot::WindowMinimize, AnimationEffect::MinimizeLamp);
        assert!(matches!(
            new_candidate.validate_runtime_mutation(
                &AnimationConfiguration::default(),
                super::super::AnimationRuntimeCapabilities::default(),
            ),
            Err(AnimationConfigurationError::UnavailableEffect { .. })
        ));

        let mut removed = current;
        removed.overrides.clear();
        assert!(
            removed
                .validate_runtime_mutation(
                    &candidate,
                    super::super::AnimationRuntimeCapabilities::default()
                )
                .is_ok()
        );
    }

    #[test]
    fn out_of_range_cursor_shake_is_rejected() {
        let mut config = AnimationConfiguration::default();
        config.cursor_shake.max_scale = 20.0;
        assert_eq!(
            AnimationConfiguration::from_document(config.to_document()),
            Err(AnimationConfigurationError::InvalidCursorShake)
        );
    }

    #[test]
    fn document_round_trips() {
        let mut config = AnimationConfiguration::default();
        config.animate_maximized_window_open = false;
        config
            .overrides
            .insert(AnimationSlot::WindowMove, AnimationEffect::GeometrySpring);
        assert_eq!(
            AnimationConfiguration::from_document(config.to_document()).unwrap(),
            config
        );
    }

    #[test]
    fn legacy_version_one_document_defaults_maximized_window_open_to_true() {
        let document: AnimationConfigurationDocument = serde_json::from_str(
            r#"{"version":1,"enabled":false,"preset":"macos","speed":1.25,"overrides":{"window.move":"geometry.macos"}}"#,
        )
        .unwrap();
        let configuration = AnimationConfiguration::from_document(document).unwrap();

        assert!(!configuration.enabled);
        assert_eq!(configuration.preset, AnimationPreset::Fluid);
        assert_eq!(configuration.speed, 1.25);
        assert_eq!(
            configuration.overrides.get(&AnimationSlot::WindowMove),
            Some(&AnimationEffect::GeometrySpring)
        );
        assert!(configuration.animate_maximized_window_open);
        assert!(configuration.window_slide_back);
        assert!(configuration.fullscreen_workspace);
        assert_eq!(configuration.cursor_shake, ShakeCursorSettings::default());
    }

    #[test]
    fn fullscreen_workspace_round_trips_when_off() {
        let mut config = AnimationConfiguration::default();
        config.fullscreen_workspace = false;
        let document = config.to_document();
        assert!(!document.fullscreen_workspace);
        assert!(
            !AnimationConfiguration::from_document(document)
                .unwrap()
                .fullscreen_workspace
        );
    }

    #[test]
    fn window_slide_back_is_on_by_default_and_round_trips_when_off() {
        let mut config = AnimationConfiguration::default();
        assert!(config.window_slide_back);
        config.window_slide_back = false;
        let document = config.to_document();
        assert!(!document.window_slide_back);
        assert_eq!(
            AnimationConfiguration::from_document(document).unwrap(),
            config
        );
    }

    #[test]
    fn open_and_close_scale_and_glide_overrides_validate() {
        let current = AnimationConfiguration::default();
        let capabilities = AnimationRuntimeCapabilities::default();
        for effect in [AnimationEffect::WindowScale, AnimationEffect::WindowGlide] {
            let mut open = current.clone();
            open.overrides.insert(AnimationSlot::WindowOpen, effect);
            assert_eq!(open.validate(), Ok(()));

            let mut close = current.clone();
            close.overrides.insert(AnimationSlot::WindowClose, effect);
            assert_eq!(close.validate(), Ok(()));
            assert_eq!(
                close.validate_runtime_mutation(&current, capabilities),
                Ok(())
            );
        }
    }
}
