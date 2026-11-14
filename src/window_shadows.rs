//! Compositor-drawn drop shadows for ordinary windows. Tiled clients no longer
//! draw their own shadow, so Typhon draws one behind every window whose frame
//! it rounds. The falloff follows Hyprland's drop shadow: a rounded rectangle
//! offset downwards, fading over `range` with exponent `power`.

use std::sync::OnceLock;

const ENVIRONMENT_OVERRIDE: &str = "TYPHON_WINDOW_SHADOW";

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
        Self {
            range: 28.0,
            offset_y: 8.0,
            focused_alpha: 0.35,
            unfocused_alpha: 0.22,
            power: 3.0,
        }
    }
}

impl WindowShadowStyle {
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

/// The shadow style in effect, or `None` when shadows are disabled with
/// `TYPHON_WINDOW_SHADOW=0`. Read once per process.
pub fn window_shadow_style() -> Option<WindowShadowStyle> {
    static STYLE: OnceLock<Option<WindowShadowStyle>> = OnceLock::new();
    *STYLE
        .get_or_init(|| style_from_environment(std::env::var(ENVIRONMENT_OVERRIDE).ok().as_deref()))
}

fn style_from_environment(value: Option<&str>) -> Option<WindowShadowStyle> {
    match value.map(str::trim) {
        Some("0" | "off" | "false" | "no") => None,
        _ => Some(WindowShadowStyle::default()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn environment_switch_disables_shadows() {
        assert_eq!(style_from_environment(Some("0")), None);
        assert_eq!(style_from_environment(Some(" off ")), None);
        assert_eq!(
            style_from_environment(None),
            Some(WindowShadowStyle::default())
        );
        assert_eq!(
            style_from_environment(Some("1")),
            Some(WindowShadowStyle::default())
        );
    }

    #[test]
    fn focused_shadow_is_darker_and_premultiplied_black() {
        let style = WindowShadowStyle::default();
        assert!(style.alpha(true) > style.alpha(false));
        assert_eq!(style.premultiplied_rgba(true), [0, 0, 0, 89]);
        assert_eq!(style.premultiplied_rgba(false), [0, 0, 0, 56]);
    }
}
