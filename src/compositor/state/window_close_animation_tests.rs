use super::window_close_animation::window_close_animation_plan;
use crate::animation_control::AnimationEffect;
use crate::presentation_animation::{
    AnimationCurve, EasingCurve, PresentationOpacity, PresentationRect,
};
use std::time::Duration;

fn rect(x: f64, y: f64, width: f64, height: f64) -> PresentationRect {
    PresentationRect::new(x, y, width, height).expect("valid presentation rectangle")
}

#[test]
fn scale_close_uses_physical_source_and_centered_ninety_four_percent_target() {
    let source = rect(100.0, 200.0, 500.0, 400.0);
    let source_opacity = PresentationOpacity::new(0.37).expect("presented opacity");
    let plan = window_close_animation_plan(
        AnimationEffect::WindowScale,
        source,
        source_opacity,
        1.0,
        None,
    )
    .expect("scale close plan");

    assert_eq!(plan.geometry_start, source);
    assert_eq!(plan.geometry_target, rect(115.0, 212.0, 470.0, 376.0));
    assert_eq!(plan.opacity_start, source_opacity);
    assert_eq!(plan.opacity_target, PresentationOpacity::TRANSPARENT);
}

#[test]
fn glide_close_recedes_about_the_bottom_edge_like_kwin() {
    let source = rect(33.0, 71.0, 511.0, 297.0);
    let source_opacity = PresentationOpacity::new(0.63).expect("presented opacity");
    let plan = window_close_animation_plan(
        AnimationEffect::WindowGlide,
        source,
        source_opacity,
        1.0,
        None,
    )
    .expect("glide close plan");

    assert_eq!(plan.geometry_start, source);
    let target = plan.geometry_target;
    // Pushed back to about 97% and anchored at the bottom, centered.
    assert!(target.width() < source.width() && target.width() > source.width() * 0.95);
    assert!((target.y() + target.height() - (source.y() + source.height())).abs() < 1.0e-9);
    assert!(
        (target.x() + target.width() / 2.0 - (source.x() + source.width() / 2.0)).abs() < 1.0e-9
    );
    assert_eq!(plan.opacity_start, source_opacity);
    assert_eq!(plan.opacity_target, PresentationOpacity::TRANSPARENT);
    assert!(matches!(
        plan.opacity_curve,
        AnimationCurve::Easing {
            duration,
            curve: EasingCurve::QtOutCurve,
        } if duration == Duration::from_millis(160)
    ));
}

#[test]
fn scale_close_separates_motion_from_fade_and_respects_speed_scaling() {
    let source = rect(10.0, 20.0, 100.0, 80.0);
    let opacity = PresentationOpacity::new(0.6).expect("presented opacity");

    for (speed, expected_duration) in [(1.0, 200), (2.0, 100), (0.5, 400)] {
        let plan =
            window_close_animation_plan(AnimationEffect::WindowScale, source, opacity, speed, None)
                .expect("scale close plan");
        let AnimationCurve::Easing {
            duration,
            curve: motion,
        } = plan.geometry_curve
        else {
            panic!("scale motion must use easing");
        };
        let AnimationCurve::Easing {
            duration: fade_duration,
            curve: fade,
        } = plan.opacity_curve
        else {
            panic!("scale fade must use easing");
        };
        assert_eq!(duration, Duration::from_millis(expected_duration));
        assert_eq!(fade_duration, duration);
        // Motion is already visible while the body and shadow remain mostly opaque.
        assert!(motion.evaluate(0.25).0 > 0.5);
        assert!(fade.evaluate(0.25).0 < 0.1);
        assert_eq!(motion.evaluate(1.0).0, 1.0);
        assert_eq!(fade.evaluate(1.0), (1.0, 0.0));
    }
}

#[test]
fn close_planner_rejects_non_window_effects_and_invalid_speed() {
    let source = rect(0.0, 0.0, 100.0, 100.0);
    for (effect, speed) in [
        (AnimationEffect::None, 1.0),
        (AnimationEffect::MinimizeLamp, 1.0),
        (AnimationEffect::WindowScale, f64::NAN),
    ] {
        assert!(
            window_close_animation_plan(effect, source, PresentationOpacity::OPAQUE, speed, None)
                .is_none()
        );
    }
}

#[test]
fn popin_close_shrinks_to_the_five_pixel_minimum_and_fades_quickly() {
    let source = rect(100.0, 200.0, 500.0, 400.0);
    let source_opacity = PresentationOpacity::new(0.8).expect("presented opacity");
    let plan = window_close_animation_plan(
        AnimationEffect::WindowPopin,
        source,
        source_opacity,
        1.0,
        None,
    )
    .expect("popin close plan");

    assert_eq!(plan.geometry_start, source);
    assert_eq!(plan.geometry_target, rect(347.5, 397.5, 5.0, 5.0));
    assert_eq!(plan.opacity_start, source_opacity);
    assert_eq!(plan.opacity_target, PresentationOpacity::TRANSPARENT);
    assert_eq!(
        plan.geometry_curve,
        AnimationCurve::easing(Duration::from_millis(250), EasingCurve::EaseOutExpo)
    );
    assert_eq!(
        plan.opacity_curve,
        AnimationCurve::easing(Duration::from_millis(150), EasingCurve::Quick)
    );
}

#[test]
fn slide_close_leaves_through_the_nearest_output_edge() {
    let output = Some(rect(0.0, 0.0, 1920.0, 1080.0));
    let opaque = PresentationOpacity::OPAQUE;
    // Nearest to the right edge.
    let right = rect(1500.0, 300.0, 400.0, 300.0);
    let plan =
        window_close_animation_plan(AnimationEffect::WindowSlide, right, opaque, 1.0, output)
            .expect("slide close plan");
    assert_eq!(plan.geometry_target, rect(1920.0, 300.0, 400.0, 300.0));
    assert_eq!(plan.opacity_target, PresentationOpacity::TRANSPARENT);
    // Nearest to the top edge.
    let top = rect(700.0, 10.0, 400.0, 300.0);
    let plan = window_close_animation_plan(AnimationEffect::WindowSlide, top, opaque, 1.0, output)
        .expect("slide close plan");
    assert_eq!(plan.geometry_target, rect(700.0, -300.0, 400.0, 300.0));
}

#[test]
fn fade_close_is_an_opacity_fade_with_an_imperceptible_settle() {
    let source = rect(100.0, 100.0, 400.0, 200.0);
    let plan = window_close_animation_plan(
        AnimationEffect::WindowFade,
        source,
        PresentationOpacity::OPAQUE,
        1.0,
        None,
    )
    .expect("fade close plan");
    assert_eq!(plan.opacity_target, PresentationOpacity::TRANSPARENT);
    assert!(plan.geometry_target.width() >= source.width() * 0.98);
    assert!(plan.geometry_target.height() >= source.height() * 0.98);
}

#[test]
fn unfold_close_folds_into_a_full_width_middle_line() {
    let source = rect(100.0, 100.0, 400.0, 201.0);
    let plan = window_close_animation_plan(
        AnimationEffect::WindowUnfold,
        source,
        PresentationOpacity::OPAQUE,
        1.0,
        None,
    )
    .expect("unfold close plan");
    assert_eq!(plan.geometry_target, rect(100.0, 200.0, 400.0, 1.0));
}
