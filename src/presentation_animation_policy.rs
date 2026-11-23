//! Presentation animation policy selection and geometry-transition curves.

use std::time::Duration;

use crate::presentation_animation::{AnimationCurve, EasingCurve, SpringSpec};

// A half-pixel residual is below the integer-compatible materialization scale.
// At 165 Hz, 8 px/s is about 0.048 px per frame; at 60 Hz it is about 0.133
// px per frame. This is a conservative perceptual threshold, not an Apple
// private WindowServer constant.
const MACOS_SETTLEMENT_DISPLACEMENT_PX: f64 = 0.5;
const MACOS_SETTLEMENT_VELOCITY_PX_PER_SEC: f64 = 8.0;

const fn geometry_spring(stiffness: f64, damping: f64) -> AnimationCurve {
    AnimationCurve::spring(SpringSpec::new(stiffness, damping).with_settlement(
        MACOS_SETTLEMENT_DISPLACEMENT_PX,
        MACOS_SETTLEMENT_VELOCITY_PX_PER_SEC,
    ))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PresentationAnimationKind {
    ProgrammaticMove,
    ProgrammaticResize,
    LayoutReflow,
    MaximizeEnter,
    MaximizeExit,
    FullscreenEnter,
    FullscreenExit,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PresentationAnimationStyle {
    Spring,
    Eased,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PresentationAnimationPolicy {
    style: PresentationAnimationStyle,
}

impl PresentationAnimationPolicy {
    pub const fn spring() -> Self {
        Self {
            style: PresentationAnimationStyle::Spring,
        }
    }

    pub const fn eased() -> Self {
        Self {
            style: PresentationAnimationStyle::Eased,
        }
    }

    pub fn from_environment() -> Self {
        Self::from_style(presentation_animation_style_from_env(
            std::env::var("OBLIVION_ONE_ANIMATION_STYLE")
                .ok()
                .as_deref(),
        ))
    }

    pub const fn from_style(style: PresentationAnimationStyle) -> Self {
        Self { style }
    }

    pub const fn style(self) -> PresentationAnimationStyle {
        self.style
    }

    pub const fn curve_for(self, kind: PresentationAnimationKind) -> AnimationCurve {
        match (self.style, kind) {
            (PresentationAnimationStyle::Spring, PresentationAnimationKind::ProgrammaticMove) => {
                geometry_spring(260.0, 34.0)
            }
            (PresentationAnimationStyle::Spring, PresentationAnimationKind::ProgrammaticResize) => {
                geometry_spring(240.0, 32.0)
            }
            (PresentationAnimationStyle::Spring, PresentationAnimationKind::LayoutReflow) => {
                geometry_spring(230.0, 30.0)
            }
            (PresentationAnimationStyle::Spring, PresentationAnimationKind::MaximizeEnter) => {
                geometry_spring(210.0, 28.0)
            }
            (PresentationAnimationStyle::Spring, PresentationAnimationKind::MaximizeExit) => {
                geometry_spring(220.0, 29.0)
            }
            (PresentationAnimationStyle::Spring, PresentationAnimationKind::FullscreenEnter) => {
                geometry_spring(205.0, 28.0)
            }
            (PresentationAnimationStyle::Spring, PresentationAnimationKind::FullscreenExit) => {
                geometry_spring(215.0, 29.0)
            }
            (PresentationAnimationStyle::Eased, PresentationAnimationKind::ProgrammaticMove) => {
                AnimationCurve::easing(Duration::from_millis(160), EasingCurve::EaseOutCubic)
            }
            (PresentationAnimationStyle::Eased, PresentationAnimationKind::ProgrammaticResize)
            | (PresentationAnimationStyle::Eased, PresentationAnimationKind::LayoutReflow) => {
                AnimationCurve::easing(Duration::from_millis(200), EasingCurve::EaseOutCubic)
            }
            (PresentationAnimationStyle::Eased, PresentationAnimationKind::MaximizeEnter)
            | (PresentationAnimationStyle::Eased, PresentationAnimationKind::MaximizeExit) => {
                AnimationCurve::easing(Duration::from_millis(250), EasingCurve::EaseOutCubic)
            }
            (PresentationAnimationStyle::Eased, PresentationAnimationKind::FullscreenEnter)
            | (PresentationAnimationStyle::Eased, PresentationAnimationKind::FullscreenExit) => {
                AnimationCurve::easing(Duration::from_millis(250), EasingCurve::EaseOutExpo)
            }
        }
    }
}

impl Default for PresentationAnimationPolicy {
    fn default() -> Self {
        Self::from_environment()
    }
}

pub fn presentation_animation_style_from_env(value: Option<&str>) -> PresentationAnimationStyle {
    match value {
        None | Some("") | Some("default") | Some("eased") | Some("classic") | Some("kde") => {
            PresentationAnimationStyle::Eased
        }
        Some("spring") | Some("fluid") | Some("macos") => PresentationAnimationStyle::Spring,
        Some(value) => {
            eprintln!(
                "oblivion-one presentation animation: unknown OBLIVION_ONE_ANIMATION_STYLE={value:?}; using eased policy"
            );
            PresentationAnimationStyle::Eased
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::presentation_animation::{
        PresentationRect, PresentationVelocity, PresentationWindowTarget,
    };

    #[test]
    fn fullscreen_follows_hyprland_windows_move_bezier() {
        for kind in [
            PresentationAnimationKind::FullscreenEnter,
            PresentationAnimationKind::FullscreenExit,
        ] {
            let curve = PresentationAnimationPolicy::eased().curve_for(kind);
            // At Bezier parameter 0.5, (0.16, 1, 0.3, 1) gives
            // time=0.2975 and distance=0.875. speed=2.5 lasts 250 ms.
            let (value, velocity, settled) = curve.sample_scalar(0.0, 1000.0, 0.0, 0.074375, false);
            assert!((value - 875.0).abs() < 1e-6, "{kind:?}: {value}");
            assert!(velocity > 0.0);
            assert!(!settled);
            assert_eq!(
                curve.sample_scalar(0.0, 1000.0, 0.0, 0.25, false),
                (1000.0, 0.0, true)
            );
        }
    }

    #[test]
    fn macos_policy_resolves_the_expected_curve_for_each_geometry_kind() {
        let expected = [
            (PresentationAnimationKind::ProgrammaticMove, 260.0, 34.0),
            (PresentationAnimationKind::ProgrammaticResize, 240.0, 32.0),
            (PresentationAnimationKind::LayoutReflow, 230.0, 30.0),
            (PresentationAnimationKind::MaximizeEnter, 210.0, 28.0),
            (PresentationAnimationKind::MaximizeExit, 220.0, 29.0),
            (PresentationAnimationKind::FullscreenEnter, 205.0, 28.0),
            (PresentationAnimationKind::FullscreenExit, 215.0, 29.0),
        ];

        let policy = PresentationAnimationPolicy::spring();
        for (kind, stiffness, damping) in expected {
            let AnimationCurve::Spring(spec) = policy.curve_for(kind) else {
                panic!("macOS policy should use spring curves for {kind:?}");
            };
            close(spec.stiffness(), stiffness);
            close(spec.damping(), damping);
            close(spec.displacement_epsilon(), 0.5);
            close(spec.velocity_epsilon(), 8.0);
        }
    }

    #[test]
    fn macos_policy_keeps_geometry_springs_near_critical_damping() {
        let kinds = [
            PresentationAnimationKind::ProgrammaticMove,
            PresentationAnimationKind::ProgrammaticResize,
            PresentationAnimationKind::LayoutReflow,
            PresentationAnimationKind::MaximizeEnter,
            PresentationAnimationKind::MaximizeExit,
            PresentationAnimationKind::FullscreenEnter,
            PresentationAnimationKind::FullscreenExit,
        ];

        for kind in kinds {
            let AnimationCurve::Spring(spec) =
                PresentationAnimationPolicy::spring().curve_for(kind)
            else {
                panic!("macOS policy should use spring curves for {kind:?}");
            };
            let damping_ratio = spec.damping() / (2.0 * spec.stiffness().sqrt());
            assert!(
                (0.90..=1.10).contains(&damping_ratio),
                "{kind:?}: {damping_ratio}"
            );
        }
    }

    #[test]
    fn macos_policy_springs_settle_a_1920_pixel_transition_within_800_ms() {
        let kinds = [
            PresentationAnimationKind::ProgrammaticMove,
            PresentationAnimationKind::ProgrammaticResize,
            PresentationAnimationKind::LayoutReflow,
            PresentationAnimationKind::MaximizeEnter,
            PresentationAnimationKind::MaximizeExit,
            PresentationAnimationKind::FullscreenEnter,
            PresentationAnimationKind::FullscreenExit,
        ];
        let start = PresentationRect::new(0.0, 0.0, 1.0, 1.0).expect("start rect");
        let target = PresentationRect::new(1_920.0, 0.0, 1.0, 1.0).expect("target rect");
        let target_window = PresentationWindowTarget::new(1, target);

        for kind in kinds {
            let mut animator = crate::presentation_animation::PresentationAnimator::enabled();
            animator
                .start(
                    1,
                    start,
                    target,
                    crate::presentation_animation::AnimationTime::from_nanos(0),
                    PresentationAnimationPolicy::spring().curve_for(kind),
                )
                .expect("transition should start");

            let initial = animator.sample_scene(
                crate::presentation_animation::AnimationTime::from_nanos(0),
                &[target_window],
            );
            assert!(
                !initial.windows[0].mathematically_settled,
                "{kind:?} settled at t=0"
            );

            let early = animator.sample_scene(
                crate::presentation_animation::AnimationTime::from_nanos(50_000_000),
                &[target_window],
            );
            assert!(
                !early.windows[0].mathematically_settled,
                "{kind:?} settled too early"
            );
            assert_ne!(early.windows[0].rect, target, "{kind:?} snapped too early");

            let settled = animator.sample_scene(
                crate::presentation_animation::AnimationTime::from_nanos(800_000_000),
                &[target_window],
            );
            assert!(
                settled.windows[0].mathematically_settled,
                "{kind:?} remained pending beyond the v1.1 ceiling"
            );
            assert_eq!(settled.windows[0].rect, target);
            assert_eq!(settled.windows[0].velocity, PresentationVelocity::default());
        }
    }

    #[test]
    fn macos_policy_settlement_envelope_is_deterministic_for_representative_displacements() {
        let kinds = [
            PresentationAnimationKind::ProgrammaticMove,
            PresentationAnimationKind::ProgrammaticResize,
            PresentationAnimationKind::LayoutReflow,
            PresentationAnimationKind::MaximizeEnter,
            PresentationAnimationKind::MaximizeExit,
            PresentationAnimationKind::FullscreenEnter,
            PresentationAnimationKind::FullscreenExit,
        ];
        let displacements = [200.0, 500.0, 1_000.0, 1_920.0];

        for kind in kinds {
            let mut envelope = Vec::new();
            for displacement in displacements {
                let start = PresentationRect::new(0.0, 0.0, 1.0, 1.0).expect("start rect");
                let target =
                    PresentationRect::new(displacement, 0.0, 1.0, 1.0).expect("target rect");
                let target_window = PresentationWindowTarget::new(1, target);
                let mut animator = crate::presentation_animation::PresentationAnimator::enabled();
                animator
                    .start(
                        1,
                        start,
                        target,
                        crate::presentation_animation::AnimationTime::from_nanos(0),
                        PresentationAnimationPolicy::spring().curve_for(kind),
                    )
                    .expect("transition should start");

                let settled_at_ms = (0u32..=800).find(|milliseconds| {
                    animator
                        .sample_scene(
                            crate::presentation_animation::AnimationTime::from_nanos(
                                u64::from(*milliseconds) * 1_000_000,
                            ),
                            &[target_window],
                        )
                        .windows[0]
                        .mathematically_settled
                });
                let settled_at_ms = settled_at_ms.unwrap_or_else(|| {
                    panic!("{kind:?} did not settle {displacement} px by 800 ms")
                });
                assert!(settled_at_ms <= 800);
                envelope.push(settled_at_ms);
            }
            eprintln!("macos settlement envelope {kind:?}: {envelope:?} ms");
        }
    }

    #[test]
    fn animation_style_aliases_resolve_to_the_intended_policy() {
        for value in [None, Some(""), Some("default"), Some("kde")] {
            assert_eq!(
                presentation_animation_style_from_env(value),
                PresentationAnimationStyle::Eased
            );
        }
        assert_eq!(
            presentation_animation_style_from_env(Some("macos")),
            PresentationAnimationStyle::Spring
        );
        assert_eq!(
            presentation_animation_style_from_env(Some("unknown")),
            PresentationAnimationStyle::Eased
        );
    }

    #[test]
    fn kde_policy_uses_the_fixed_duration_geometry_table() {
        let expected = [
            (PresentationAnimationKind::ProgrammaticMove, 160),
            (PresentationAnimationKind::ProgrammaticResize, 200),
            (PresentationAnimationKind::LayoutReflow, 200),
            (PresentationAnimationKind::MaximizeEnter, 250),
            (PresentationAnimationKind::MaximizeExit, 250),
        ];

        for (kind, duration_ms) in expected {
            assert_eq!(
                PresentationAnimationPolicy::eased().curve_for(kind),
                AnimationCurve::easing(
                    Duration::from_millis(duration_ms),
                    EasingCurve::EaseOutCubic,
                )
            );
        }
    }

    fn close(actual: f64, expected: f64) {
        assert!((actual - expected).abs() < 1e-6, "{actual} != {expected}");
    }
}
