use super::*;
use crate::core::SceneNodeId;
use std::time::Duration;

fn rect(x: f64, y: f64, width: f64, height: f64) -> PresentationRect {
    PresentationRect::new(x, y, width, height).expect("valid presentation rect")
}

fn close(actual: f64, expected: f64) {
    assert!((actual - expected).abs() < 1.0e-6, "{actual} != {expected}");
}

#[test]
fn presentation_clip_rect_accepts_finite_zero_area_and_clip_has_explicit_identity() {
    assert!(PresentationClipRect::new(1.0, -2.0, 0.0, 4.0).is_some());
    assert!(PresentationClipRect::new(1.0, -2.0, 3.0, 0.0).is_some());
    assert!(PresentationClipRect::new(f64::NAN, 0.0, 1.0, 1.0).is_none());
    assert!(PresentationClipRect::new(0.0, 0.0, -1.0, 1.0).is_none());
    assert!(PresentationClipRect::new(0.0, 0.0, 1.0, f64::INFINITY).is_none());
    assert_eq!(PresentationClip::default(), PresentationClip::Unbounded);
}

#[test]
fn easing_has_exact_start_and_end_samples() {
    let transition = PresentationTransition::new(
        rect(0.0, 10.0, 100.0, 80.0),
        rect(100.0, 50.0, 200.0, 160.0),
        AnimationTime::from_nanos(1_000),
        AnimationCurve::easing(Duration::from_nanos(1_000), EasingCurve::Linear),
    );
    assert_eq!(
        transition.sample(AnimationTime::from_nanos(1_000)).rect,
        rect(0.0, 10.0, 100.0, 80.0)
    );
    let end = transition.sample(AnimationTime::from_nanos(2_000));
    assert_eq!(end.rect, rect(100.0, 50.0, 200.0, 160.0));
    assert!(end.mathematically_settled);
}

#[test]
fn analytical_springs_settle_without_per_frame_integration() {
    for spec in [
        SpringSpec::new(100.0, 10.0),
        SpringSpec::new(100.0, 20.0),
        SpringSpec::new(100.0, 30.0),
    ] {
        let transition = PresentationTransition::new(
            rect(0.0, 0.0, 10.0, 10.0),
            rect(100.0, 0.0, 10.0, 10.0),
            AnimationTime::from_nanos(0),
            AnimationCurve::spring(spec),
        );
        let sample = transition.sample(AnimationTime::from_nanos(3_000_000_000));
        assert!(sample.mathematically_settled);
        assert_eq!(sample.rect, rect(100.0, 0.0, 10.0, 10.0));
        assert_eq!(sample.velocity, PresentationVelocity::default());
    }
}

#[test]
fn absolute_sampling_is_repeatable_after_a_long_gap() {
    let transition = PresentationTransition::new(
        rect(0.0, 0.0, 10.0, 10.0),
        rect(10.0, 10.0, 20.0, 20.0),
        AnimationTime::from_nanos(100),
        AnimationCurve::spring(SpringSpec::new(90.0, 12.0)),
    );
    let at = AnimationTime::from_nanos(40_000_000);
    assert_eq!(transition.sample(at), transition.sample(at));
}

#[test]
fn easing_retarget_restarts_its_curve_from_the_current_value() {
    // Hyprland's bezier variables: a new goal begins at the current value,
    // with the configured curve and full duration, and no inherited velocity.
    let mut engine = PresentationEngine::enabled();
    let curve = AnimationCurve::easing(Duration::from_secs(1), EasingCurve::EaseOut);
    engine.start(
        8,
        rect(0.0, 0.0, 100.0, 100.0),
        rect(100.0, 0.0, 100.0, 100.0),
        AnimationTime::from_nanos(0),
        curve,
    );
    let at = AnimationTime::from_nanos(300_000_000);
    let before = engine.sample_compat(8, at).expect("active sample");
    let target = rect(0.0, 80.0, 120.0, 90.0);
    engine.retarget(8, target, at, curve);
    let after = engine.sample_compat(8, at).expect("retargeted sample");
    assert_eq!(after.rect, before.rect);
    // EaseOut starts at twice the average speed toward the new target.
    close(after.velocity.x(), 2.0 * (target.x() - before.rect.x()));
    close(after.velocity.y(), 2.0 * (target.y() - before.rect.y()));
    let half = engine
        .sample_compat(8, AnimationTime::from_nanos(800_000_000))
        .expect("mid sample");
    close(
        half.rect.x(),
        before.rect.x() + (target.x() - before.rect.x()) * 0.75,
    );
}

#[test]
fn spring_retarget_preserves_start_velocity() {
    let mut engine = PresentationEngine::enabled();
    let curve = AnimationCurve::spring(SpringSpec::new(100.0, 16.0));
    engine.start(
        9,
        rect(0.0, 0.0, 100.0, 100.0),
        rect(100.0, 0.0, 100.0, 100.0),
        AnimationTime::from_nanos(0),
        curve,
    );
    let at = AnimationTime::from_nanos(100_000_000);
    let before = engine.sample_compat(9, at).expect("active sample");
    engine.retarget(9, rect(0.0, 80.0, 120.0, 90.0), at, curve);
    let after = engine.sample_compat(9, at).expect("retargeted sample");
    assert_eq!(after.rect, before.rect);
    close(after.velocity.x(), before.velocity.x());
    close(after.velocity.y(), before.velocity.y());
}

#[test]
fn presentation_damage_rounds_outward() {
    assert_eq!(
        presentation_damage(rect(1.1, 2.2, 10.1, 8.1), rect(10.9, 12.8, 10.1, 8.1)),
        PresentationDamageRect::new(1, 2, 20, 19)
    );
}

#[test]
fn geometry_transform_maps_and_inverts_fractional_rectangles() {
    let transform = PresentationGeometryTransform::new(
        rect(10.0, 20.0, 100.0, 80.0),
        rect(12.5, 24.25, 125.0, 100.0),
    );
    let mapped = transform
        .map_rect(rect(20.0, 30.0, 10.0, 8.0))
        .expect("mapped rect");
    assert_eq!(mapped, rect(25.0, 36.75, 12.5, 10.0));
    let canonical = transform
        .inverse_map_point_unbounded((31.25, 44.25))
        .expect("inverse point");
    close(canonical.0, 25.0);
    close(canonical.1, 36.0);
}

#[test]
fn invalid_geometry_never_enters_the_engine() {
    let mut engine = PresentationEngine::enabled();
    let invalid = PresentationRect::from_raw_for_test(0.0, 0.0, f64::NAN, 10.0);
    assert_eq!(
        engine.commit(PresentationTransactionRequest::geometry(
            AnimationTime::from_nanos(0),
            vec![PresentationGeometryMutation::new(
                SceneNodeId::from_raw(71).expect("node"),
                invalid,
                rect(10.0, 0.0, 10.0, 10.0),
                AnimationCurve::easing(Duration::from_millis(1), EasingCurve::Linear),
            )],
        )),
        Err(PresentationTransactionError::InvalidGeometry)
    );
    assert_eq!(engine.active_count(), 0);
}

#[test]
fn hyprland_bezier_curves_match_their_control_points() {
    for curve in [
        EasingCurve::EaseOutExpo,
        EasingCurve::EaseOutBack,
        EasingCurve::Quick,
    ] {
        close(curve.evaluate(0.0).0, 0.0);
        close(curve.evaluate(1.0).0, 1.0);
    }
    // easeOutExpo's Y control points are both 1, so Y(t) = 1 - (1 - t)^3.
    let (value, _) = EasingCurve::EaseOutExpo.evaluate(0.5);
    assert!(value > 0.9 && value < 1.0, "{value}");
    // easeOutBack overshoots past the target before settling.
    let peak = (1..100)
        .map(|step| EasingCurve::EaseOutBack.evaluate(f64::from(step) / 100.0).0)
        .fold(f64::MIN, f64::max);
    assert!(peak > 1.05 && peak < 1.2, "{peak}");
    // quick starts slow, then rises steeply, and never overshoots.
    assert!(EasingCurve::Quick.evaluate(0.1).0 < 0.2);
    let mut previous = 0.0;
    for step in 1..=100 {
        let (value, _) = EasingCurve::Quick.evaluate(f64::from(step) / 100.0);
        assert!(value >= previous - 1.0e-9 && value <= 1.0 + 1.0e-9);
        previous = value;
    }
}

#[test]
fn qt_in_and_out_curves_match_qeasingcurve() {
    for curve in [EasingCurve::QtInCurve, EasingCurve::QtOutCurve] {
        close(curve.evaluate(0.0).0, 0.0);
        close(curve.evaluate(1.0).0, 1.0);
        let mut previous = 0.0;
        for step in 1..100 {
            let progress = f64::from(step) / 100.0;
            let (value, velocity) = curve.evaluate(progress);
            assert!(value >= previous, "{curve:?} decreases at {progress}");
            previous = value;
            // The analytic velocity matches a central difference away from
            // the mix factor's kinks.
            let h = 1.0e-5;
            let numeric =
                (curve.evaluate(progress + h).0 - curve.evaluate(progress - h).0) / (2.0 * h);
            let kink = [0.15, 0.35, 0.65, 0.85]
                .iter()
                .any(|kink| (progress - kink).abs() < 0.02);
            if !kink {
                assert!(
                    (velocity - numeric).abs() < 1.0e-3,
                    "{curve:?} at {progress}"
                );
            }
        }
    }
    // InCurve starts on the sine (slow) and ends linear; OutCurve mirrors it.
    assert!(EasingCurve::QtInCurve.evaluate(0.1).0 < 0.05);
    close(EasingCurve::QtInCurve.evaluate(0.8).0, 0.8);
    close(EasingCurve::QtOutCurve.evaluate(0.2).0, 0.2);
    assert!(EasingCurve::QtOutCurve.evaluate(0.9).0 > 0.95);
}
