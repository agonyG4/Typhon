//! Bounded, deterministic control-socket representation of animation state.

use super::{catalog::*, config::AnimationConfiguration};
use crate::cursor_magnifier::ShakeCursorSettings;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AnimationConfigurationSnapshot {
    pub enabled: bool,
    #[serde(default = "default_true")]
    pub animate_maximized_window_open: bool,
    #[serde(default)]
    pub slide_wallpaper: bool,
    #[serde(default = "default_true")]
    pub click_wallpaper_reveals_desktop: bool,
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
    pub overrides: BTreeMap<String, String>,
    #[serde(default)]
    pub slot_speeds: BTreeMap<String, f64>,
}

impl From<&AnimationConfiguration> for AnimationConfigurationSnapshot {
    fn from(configuration: &AnimationConfiguration) -> Self {
        Self {
            enabled: configuration.enabled,
            animate_maximized_window_open: configuration.animate_maximized_window_open,
            slide_wallpaper: configuration.slide_wallpaper,
            click_wallpaper_reveals_desktop: configuration.click_wallpaper_reveals_desktop,
            follow_moved_window: configuration.follow_moved_window,
            multiple_special_workspaces: configuration.multiple_special_workspaces,
            window_slide_back: configuration.window_slide_back,
            fullscreen_workspace: configuration.fullscreen_workspace,
            cursor_shake: configuration.cursor_shake,
            preset: configuration.preset.id().to_string(),
            speed: configuration.speed,
            overrides: configuration
                .overrides
                .iter()
                .map(|(slot, effect)| (slot.id().to_string(), effect.id().to_string()))
                .collect(),
            slot_speeds: configuration
                .slot_speeds
                .iter()
                .map(|(slot, speed)| (slot.id().to_string(), *speed))
                .collect(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AnimationPresetCapability {
    pub id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AnimationSlotCapability {
    pub id: String,
    pub compatible_effects: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AnimationEffectCapability {
    pub id: String,
    pub availability: String,
    pub compatible_slots: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AnimationCatalogSnapshot {
    pub presets: Vec<AnimationPresetCapability>,
    pub slots: Vec<AnimationSlotCapability>,
    pub effects: Vec<AnimationEffectCapability>,
}

impl Default for AnimationCatalogSnapshot {
    fn default() -> Self {
        Self::for_runtime_capabilities(
            super::super::animation_control::AnimationRuntimeCapabilities::default(),
        )
    }
}

impl AnimationCatalogSnapshot {
    pub fn for_runtime_capabilities(
        runtime_capabilities: super::super::animation_control::AnimationRuntimeCapabilities,
    ) -> Self {
        Self {
            presets: AnimationPreset::ALL
                .into_iter()
                .map(|preset| AnimationPresetCapability {
                    id: preset.id().to_string(),
                })
                .collect(),
            slots: AnimationSlot::ALL
                .into_iter()
                .map(|slot| AnimationSlotCapability {
                    id: slot.id().to_string(),
                    compatible_effects: AnimationEffect::ALL
                        .into_iter()
                        .filter(|effect| effect.compatible_with(slot))
                        .map(|effect| effect.id().to_string())
                        .collect(),
                })
                .collect(),
            effects: AnimationEffect::ALL
                .into_iter()
                .map(|effect| AnimationEffectCapability {
                    id: effect.id().to_string(),
                    availability: effect
                        .availability_for_runtime(runtime_capabilities)
                        .to_string(),
                    compatible_slots: AnimationSlot::ALL
                        .into_iter()
                        .filter(|slot| effect.compatible_with(*slot))
                        .map(|slot| slot.id().to_string())
                        .collect(),
                })
                .collect(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AnimationControlSnapshot {
    pub generation: u64,
    pub source: String,
    pub startup_override: bool,
    pub config: AnimationConfigurationSnapshot,
    pub effective: BTreeMap<String, String>,
    pub requested: BTreeMap<String, String>,
    pub catalog: AnimationCatalogSnapshot,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::animation_control::{AnimationRuntimeCapabilities, catalog::effect_for_request};

    #[test]
    fn snapshot_reports_astrea_lamp_as_requested_and_effective() {
        let configuration = AnimationConfiguration::default();
        let mut requested = BTreeMap::new();
        let mut effective = BTreeMap::new();
        for slot in AnimationSlot::ALL {
            let effect = configuration.requested_effect(slot).0;
            requested.insert(slot.id().to_string(), effect.id().to_string());
            effective.insert(
                slot.id().to_string(),
                effect_for_request(
                    slot,
                    effect,
                    configuration.enabled,
                    AnimationRuntimeCapabilities {
                        lamp_renderer: true,
                        squash_renderer: true,
                    },
                )
                .id()
                .to_string(),
            );
        }
        let snapshot = AnimationControlSnapshot {
            generation: 0,
            source: "default".into(),
            startup_override: false,
            config: (&configuration).into(),
            requested,
            effective,
            catalog: AnimationCatalogSnapshot::for_runtime_capabilities(
                AnimationRuntimeCapabilities {
                    lamp_renderer: true,
                    squash_renderer: true,
                },
            ),
        };
        assert_eq!(snapshot.requested["window.minimize"], "minimize.lamp");
        assert_eq!(snapshot.effective["window.minimize"], "minimize.lamp");
        assert_eq!(snapshot.requested["window.restore"], "minimize.lamp");
        assert_eq!(snapshot.effective["window.restore"], "minimize.lamp");
        assert!(serde_json::to_vec(&snapshot).unwrap().len() < 16 * 1024);
    }

    #[test]
    fn disabled_maximized_open_policy_does_not_rewrite_window_open_effect() {
        let configuration = AnimationConfiguration {
            animate_maximized_window_open: false,
            ..AnimationConfiguration::default()
        };
        let mut snapshot = AnimationControlSnapshot {
            generation: 0,
            source: "default".into(),
            startup_override: false,
            config: (&configuration).into(),
            effective: BTreeMap::new(),
            requested: BTreeMap::new(),
            catalog: AnimationCatalogSnapshot::default(),
        };
        let window_open_effect = configuration.requested_effect(AnimationSlot::WindowOpen).0;
        snapshot.effective.insert(
            AnimationSlot::WindowOpen.id().into(),
            window_open_effect.id().into(),
        );

        assert!(!snapshot.config.animate_maximized_window_open);
        assert_eq!(window_open_effect, AnimationEffect::WindowScale);
        assert_eq!(snapshot.effective["window.open"], "window.scale");
        assert_eq!(
            serde_json::to_value(&snapshot).unwrap()["config"]["animateMaximizedWindowOpen"],
            false
        );
    }
}
