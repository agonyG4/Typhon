use super::window_open_animation::window_open_animation_plan;
use super::*;
use crate::animation_control::{
    AnimationConfiguration, AnimationConfigurationStore, AnimationControlState, AnimationEffect,
    AnimationPreset, AnimationRuntimeCapabilities,
};
use crate::presentation_animation::{
    AnimationCurve, AnimationTime, EasingCurve, PresentationOpacity, PresentationRect,
    PresentationTransactionRequest,
};
use std::os::unix::fs::PermissionsExt;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

static ANIMATION_TEST_CONFIG_ID: AtomicU64 = AtomicU64::new(1);

fn rect(x: f64, y: f64, width: f64, height: f64) -> PresentationRect {
    PresentationRect::new(x, y, width, height).expect("valid presentation rectangle")
}

fn mapped_test_window() -> (CompositorState, WindowId, u32) {
    let mut state = CompositorState::new(None);
    let root_surface_id = 91;
    let window_id = state.allocate_window_id().expect("test window ID");
    state
        .insert_desktop_window(DesktopWindow::new_xdg(window_id, root_surface_id))
        .expect("test XDG window");
    let placement = state.surface_placement(root_surface_id);
    state.append_renderable_surface(super::desktop_window_tests::x11_shm_surface(
        root_surface_id,
        500,
        400,
        placement,
    ));
    state
        .surface_presentation_generations
        .insert(root_surface_id, 1);
    state.rebuild_active_scene_view();
    state.presentation_animator.set_enabled(true);
    (state, window_id, root_surface_id)
}

pub(super) fn set_window_open_preset(state: &mut CompositorState, preset: AnimationPreset) {
    set_window_open_preset_with_maximized_policy(state, preset, true);
}

pub(super) fn set_window_open_preset_with_maximized_policy(
    state: &mut CompositorState,
    preset: AnimationPreset,
    animate_maximized_window_open: bool,
) {
    let test_temp_dir = std::env::current_exe()
        .expect("Cargo test executable")
        .parent()
        .expect("Cargo test executable directory")
        .to_path_buf();
    let directory = test_temp_dir.join(format!(
        "animation-config-{}-{}",
        std::process::id(),
        ANIMATION_TEST_CONFIG_ID.fetch_add(1, Ordering::Relaxed),
    ));
    std::fs::create_dir(&directory).expect("animation test configuration directory");
    std::fs::set_permissions(&directory, std::fs::Permissions::from_mode(0o700))
        .expect("private animation test configuration directory");
    state.animation_control = AnimationControlState::from_store(
        AnimationConfigurationStore::new(directory.clone())
            .expect("animation test configuration store"),
    );
    let configuration = AnimationConfiguration {
        preset,
        animate_maximized_window_open,
        ..AnimationConfiguration::default()
    };
    state
        .animation_control
        .set_configuration(configuration, AnimationRuntimeCapabilities::default())
        .expect("animation test configuration");
    std::fs::remove_dir_all(directory).expect("remove animation test configuration");
}

#[test]
fn scale_plan_is_centered_at_eighty_six_percent_and_fades_in_ahead_of_the_growth() {
    let target = rect(100.0, 200.0, 500.0, 400.0);
    let opacity = PresentationOpacity::new(0.37).expect("canonical opacity");
    let plan = window_open_animation_plan(AnimationEffect::WindowScale, target, opacity, 1.0, None)
        .expect("scale plan");

    assert_eq!(plan.geometry_start, rect(135.0, 228.0, 430.0, 344.0));
    assert_eq!(plan.geometry_target, target);
    let fade = plan.opacity.expect("scale fades in");
    assert_eq!(fade.start, PresentationOpacity::TRANSPARENT);
    assert_eq!(fade.target, opacity);
    // The fade finishes before the growth does.
    let (
        AnimationCurve::Easing {
            duration: fade_duration,
            ..
        },
        AnimationCurve::Easing {
            duration: growth_duration,
            ..
        },
    ) = (fade.curve, plan.geometry_curve)
    else {
        panic!("scale uses easing curves");
    };
    assert!(fade_duration < growth_duration);
}

#[test]
fn glide_plan_tilts_in_from_the_top_edge_like_kwin() {
    let target = rect(100.0, 200.0, 500.0, 400.0);
    let opacity = PresentationOpacity::new(0.5).expect("canonical opacity");
    let plan = window_open_animation_plan(AnimationEffect::WindowGlide, target, opacity, 1.0, None)
        .expect("glide plan");

    let start = plan.geometry_start;
    assert_eq!(start.y(), target.y());
    assert!(start.width() < target.width() && start.width() > target.width() * 0.95);
    assert!(start.height() < start.width() * target.height() / target.width());
    assert!((start.x() + start.width() / 2.0 - (target.x() + target.width() / 2.0)).abs() < 1.0e-9);
    assert_eq!(plan.geometry_target, target);
    let opacity_transition = plan.opacity.expect("WindowGlide opacity transition");
    assert_eq!(
        opacity_transition.start,
        PresentationOpacity::new(0.2).unwrap()
    );
    assert_eq!(opacity_transition.target, opacity);
}

#[test]
fn open_plan_uses_ease_out_cubic_and_existing_speed_scaling() {
    let target = rect(10.0, 20.0, 100.0, 80.0);
    let opacity = PresentationOpacity::new(0.6).expect("canonical opacity");
    for (speed, expected_duration) in [(1.0, 240), (2.0, 120), (0.5, 480)] {
        let scale_plan =
            window_open_animation_plan(AnimationEffect::WindowScale, target, opacity, speed, None)
                .expect("scale plan");
        assert!(matches!(
            scale_plan.geometry_curve,
            AnimationCurve::Easing {
                duration,
                curve: EasingCurve::EaseOutExpo,
            } if duration == Duration::from_millis(expected_duration)
        ));

        let glide_plan =
            window_open_animation_plan(AnimationEffect::WindowGlide, target, opacity, speed, None)
                .expect("glide plan");
        let glide_duration = Duration::from_millis(160).mul_f64(1.0 / speed);
        assert!(matches!(
            glide_plan.geometry_curve,
            AnimationCurve::Easing {
                duration,
                curve: EasingCurve::QtInCurve,
            } if duration == glide_duration
        ));
        assert!(matches!(
            glide_plan
                .opacity
                .expect("WindowGlide opacity transition")
                .curve,
            AnimationCurve::Easing {
                duration,
                curve: EasingCurve::QtInCurve,
            } if duration == glide_duration
        ));
    }
}

#[test]
fn window_scale_fades_up_to_the_canonical_translucency() {
    let (mut state, window_id, root_surface_id) = mapped_test_window();
    set_window_open_preset_with_maximized_policy(&mut state, AnimationPreset::Astrea, false);
    let target_opacity = PresentationOpacity::new(0.42).expect("canonical opacity");
    state
        .window_mut(window_id)
        .expect("test window")
        .set_canonical_opacity(target_opacity);
    let canonical_geometry = state
        .current_root_window_geometry(root_surface_id)
        .expect("canonical geometry");
    let scene_node_id = state
        .scene_node_id_for_window_group(window_id)
        .expect("window group node");
    state
        .ensure_native_output_id()
        .expect("test output identity");

    assert!(state.maybe_begin_window_open_animation(root_surface_id));
    assert!(state.window_open_presentation_active(root_surface_id));
    assert_eq!(
        state.window(window_id).expect("test window").state.mode(),
        ToplevelMode::Normal
    );

    assert!(
        state
            .presentation_animator
            .has_geometry_track(scene_node_id)
    );
    assert!(state.presentation_animator.has_opacity_track(scene_node_id));
    assert_eq!(
        state
            .presentation_animator
            .opacity_track_transaction(scene_node_id),
        state.presentation_animator.track_transaction(scene_node_id)
    );
    let started_at = state
        .presentation_animator
        .track_started_at_for_scene_node(scene_node_id)
        .expect("WindowScale Geometry start time");
    assert_eq!(
        state
            .presentation_scene_sample_at(started_at)
            .opacity_for_scene_node(scene_node_id),
        PresentationOpacity::TRANSPARENT
    );
    assert_eq!(
        state
            .presentation_scene_sample_at(AnimationTime::from_nanos(u64::MAX))
            .opacity_for_scene_node(scene_node_id),
        target_opacity
    );
    assert_eq!(
        state.current_root_window_geometry(root_surface_id),
        Some(canonical_geometry)
    );
    assert_eq!(
        state
            .window(window_id)
            .expect("test window")
            .canonical_opacity(),
        target_opacity
    );
    assert_eq!(state.presentation_animator.transaction_count(), 1);
}

#[test]
fn window_scale_with_existing_geometry_owner_adds_only_its_opacity_track() {
    let (mut state, window_id, root_surface_id) = mapped_test_window();
    set_window_open_preset(&mut state, AnimationPreset::Astrea);
    let scene_node_id = state
        .scene_node_id_for_window_group(window_id)
        .expect("window group node");
    let target = state
        .current_presentation_rect_for_root(root_surface_id)
        .expect("canonical presentation rectangle");
    let now = AnimationTime::monotonic_now().expect("monotonic time");
    let geometry_start = rect(
        target.x() - 40.0,
        target.y(),
        target.width(),
        target.height(),
    );
    state
        .presentation_animator
        .commit(PresentationTransactionRequest::geometry(
            now,
            vec![
                crate::presentation_animation::PresentationGeometryMutation::new(
                    scene_node_id,
                    geometry_start,
                    target,
                    AnimationCurve::easing(Duration::from_millis(400), EasingCurve::Linear),
                ),
            ],
        ))
        .expect("existing geometry transition");
    let geometry_transaction = state
        .presentation_animator
        .track_transaction(scene_node_id)
        .expect("geometry transaction");

    assert!(state.maybe_begin_window_open_animation(root_surface_id));

    assert_eq!(
        state.presentation_animator.track_transaction(scene_node_id),
        Some(geometry_transaction)
    );
    assert!(state.presentation_animator.has_opacity_track(scene_node_id));
    assert_ne!(
        state
            .presentation_animator
            .opacity_track_transaction(scene_node_id),
        Some(geometry_transaction)
    );
    assert_eq!(state.presentation_animator.transaction_count(), 2);
    assert_eq!(
        state
            .presentation_animator
            .sample_at_transition_start_for_scene_node(scene_node_id)
            .expect("unrelated Geometry owner sample")
            .rect,
        geometry_start
    );
}

#[test]
fn window_glide_still_commits_geometry_and_opacity_together() {
    let (mut state, window_id, root_surface_id) = mapped_test_window();
    set_window_open_preset_with_maximized_policy(&mut state, AnimationPreset::Fluid, false);
    let canonical_opacity = PresentationOpacity::new(0.42).expect("canonical opacity");
    state
        .window_mut(window_id)
        .expect("test window")
        .set_canonical_opacity(canonical_opacity);
    let scene_node_id = state
        .scene_node_id_for_window_group(window_id)
        .expect("window group node");
    let target = state
        .current_presentation_rect_for_root(root_surface_id)
        .expect("canonical presentation rectangle");

    assert!(state.maybe_begin_window_open_animation(root_surface_id));

    let geometry_transaction = state
        .presentation_animator
        .track_transaction(scene_node_id)
        .expect("WindowGlide Geometry transaction");
    assert!(state.presentation_animator.has_opacity_track(scene_node_id));
    assert_eq!(
        state
            .presentation_animator
            .opacity_track_transaction(scene_node_id),
        Some(geometry_transaction)
    );
    assert_eq!(
        state
            .presentation_animator
            .sample_at_transition_start_for_scene_node(scene_node_id)
            .expect("WindowGlide Geometry start sample")
            .rect,
        super::window_open_animation::glide_rect(
            target,
            super::window_open_animation::GlideEdge::Top
        )
        .unwrap()
    );
    assert_eq!(
        state
            .presentation_animator
            .sample_opacity_for_scene_node(scene_node_id, AnimationTime::from_nanos(0))
            .expect("WindowGlide Opacity start sample")
            .0,
        PresentationOpacity::new(canonical_opacity.get() * 0.4).unwrap()
    );
    assert_eq!(
        state
            .presentation_animator
            .sample_opacity_for_scene_node(scene_node_id, AnimationTime::from_nanos(u64::MAX),)
            .expect("WindowGlide Opacity final sample")
            .0,
        canonical_opacity
    );
    assert_eq!(state.presentation_animator.transaction_count(), 1);
}

#[test]
fn window_glide_with_existing_geometry_owner_adds_only_its_opacity_track() {
    let (mut state, window_id, root_surface_id) = mapped_test_window();
    set_window_open_preset(&mut state, AnimationPreset::Fluid);
    let scene_node_id = state
        .scene_node_id_for_window_group(window_id)
        .expect("window group node");
    let target = state
        .current_presentation_rect_for_root(root_surface_id)
        .expect("canonical presentation rectangle");
    let geometry_start = rect(
        target.x() - 40.0,
        target.y(),
        target.width(),
        target.height(),
    );
    let now = AnimationTime::monotonic_now().expect("monotonic time");
    state
        .presentation_animator
        .commit(PresentationTransactionRequest::geometry(
            now,
            vec![
                crate::presentation_animation::PresentationGeometryMutation::new(
                    scene_node_id,
                    geometry_start,
                    target,
                    AnimationCurve::easing(Duration::from_millis(400), EasingCurve::Linear),
                ),
            ],
        ))
        .expect("existing geometry transition");
    let geometry_transaction = state
        .presentation_animator
        .track_transaction(scene_node_id)
        .expect("existing Geometry transaction");

    assert!(state.maybe_begin_window_open_animation(root_surface_id));
    assert!(state.window_open_presentation_active(root_surface_id));

    assert_eq!(
        state.presentation_animator.track_transaction(scene_node_id),
        Some(geometry_transaction)
    );
    assert!(state.presentation_animator.has_opacity_track(scene_node_id));
    let opacity_transaction = state
        .presentation_animator
        .opacity_track_transaction(scene_node_id)
        .expect("WindowGlide Opacity transaction");
    assert_ne!(opacity_transaction, geometry_transaction);
    assert_eq!(state.presentation_animator.transaction_count(), 2);
    assert_eq!(
        state
            .presentation_animator
            .sample_at_transition_start_for_scene_node(scene_node_id)
            .expect("unrelated Geometry owner sample")
            .rect,
        geometry_start
    );
    assert_eq!(
        state
            .presentation_animator
            .sample_opacity_for_scene_node(scene_node_id, AnimationTime::from_nanos(0))
            .expect("WindowGlide opacity-only fallback sample")
            .0,
        // KWin's Glide starts at 40% of the window's opacity.
        PresentationOpacity::new(0.4).unwrap()
    );
}

#[test]
fn minimize_or_disabled_presentation_fails_open_without_open_tracks() {
    let (mut minimized, window_id, root_surface_id) = mapped_test_window();
    minimized
        .window_mut(window_id)
        .expect("test window")
        .state
        .mark_minimized_without_surfaces();
    assert!(!minimized.maybe_begin_window_open_animation(root_surface_id));

    let (mut disabled, window_id, root_surface_id) = mapped_test_window();
    let scene_node_id = disabled
        .scene_node_id_for_window_group(window_id)
        .expect("window group node");
    disabled.presentation_animator.set_enabled(false);
    assert!(!disabled.maybe_begin_window_open_animation(root_surface_id));
    assert!(!disabled.presentation_animator.has_track(scene_node_id));
}

#[test]
fn removing_a_window_during_window_scale_cancels_geometry_ownership() {
    let (mut state, window_id, root_surface_id) = mapped_test_window();
    set_window_open_preset(&mut state, AnimationPreset::Astrea);
    let scene_node_id = state
        .scene_node_id_for_window_group(window_id)
        .expect("window group node");
    assert!(state.maybe_begin_window_open_animation(root_surface_id));
    assert!(
        state
            .presentation_animator
            .has_geometry_track(scene_node_id)
    );
    assert!(state.presentation_animator.has_opacity_track(scene_node_id));

    state
        .remove_desktop_window(window_id)
        .expect("remove window");

    assert!(
        !state
            .window_open_presentation_ownership
            .contains_key(&root_surface_id)
    );
    assert!(!state.presentation_animator.has_track(scene_node_id));
    assert_eq!(state.presentation_animator.transaction_count(), 0);
}

#[test]
fn popin_plan_grows_from_eighty_percent_with_hyprland_curves() {
    let target = rect(100.0, 200.0, 500.0, 400.0);
    let opacity = PresentationOpacity::new(0.9).expect("canonical opacity");
    let plan = window_open_animation_plan(AnimationEffect::WindowPopin, target, opacity, 1.0, None)
        .expect("popin plan");

    assert_eq!(plan.geometry_start, rect(150.0, 240.0, 400.0, 320.0));
    assert_eq!(plan.geometry_target, target);
    assert_eq!(
        plan.geometry_curve,
        AnimationCurve::easing(Duration::from_millis(250), EasingCurve::EaseOutBack)
    );
    let fade = plan.opacity.expect("popin fades in");
    assert_eq!(fade.start, PresentationOpacity::TRANSPARENT);
    assert_eq!(fade.target, opacity);
    assert_eq!(
        fade.curve,
        AnimationCurve::easing(Duration::from_millis(300), EasingCurve::EaseOutExpo)
    );
}

#[test]
fn hyprland_preset_requests_popin_windows_and_hyprland_geometry() {
    assert_eq!(
        AnimationPreset::Snappy
            .requested_effect(crate::animation_control::AnimationSlot::WindowOpen),
        AnimationEffect::WindowPopin
    );
    assert_eq!(
        AnimationPreset::Snappy
            .requested_effect(crate::animation_control::AnimationSlot::WindowClose),
        AnimationEffect::WindowPopin
    );
    assert_eq!(
        AnimationPreset::Snappy
            .requested_effect(crate::animation_control::AnimationSlot::WindowMove),
        AnimationEffect::GeometrySnap
    );
    assert_eq!(
        AnimationPreset::parse("hyprland"),
        Some(AnimationPreset::Snappy)
    );
}

#[test]
fn fade_slide_and_unfold_open_plans() {
    use crate::presentation_animation::{AnimationCurve, PresentationOpacity, PresentationRect};
    let rect = |x, y, w, h| PresentationRect::new(x, y, w, h).unwrap();
    let target = rect(40.0, 500.0, 400.0, 300.0);
    let output = Some(rect(0.0, 0.0, 1920.0, 1080.0));
    let opacity = PresentationOpacity::OPAQUE;

    let fade =
        window_open_animation_plan(AnimationEffect::WindowFade, target, opacity, 1.0, output)
            .expect("fade");
    assert_eq!(fade.geometry_start, target);
    assert_eq!(
        fade.opacity.expect("fade opacity").start,
        PresentationOpacity::TRANSPARENT
    );

    let slide =
        window_open_animation_plan(AnimationEffect::WindowSlide, target, opacity, 1.0, output)
            .expect("slide");
    // Nearest to the left edge: it enters from just off-screen, from rest.
    assert_eq!(slide.geometry_start, rect(-400.0, 500.0, 400.0, 300.0));
    assert!(matches!(slide.geometry_curve, AnimationCurve::Spring(_)));
    assert!(slide.opacity.is_none());

    let unfold =
        window_open_animation_plan(AnimationEffect::WindowUnfold, target, opacity, 1.0, output)
            .expect("unfold");
    assert_eq!(unfold.geometry_start, rect(40.0, 649.5, 400.0, 1.0));
    assert!(unfold.opacity.is_some());
}
