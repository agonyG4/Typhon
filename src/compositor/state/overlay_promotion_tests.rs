use super::desktop_window_tests::{
    install_x11_scanout_surface, x11_output_snapshot, x11_scanout_surface,
};
use super::*;
use crate::compositor::OverlayPromotionRejection as Reject;
use crate::render_backend::buffer::DrmFormat;
use crate::xwayland::XwaylandGeneration;
use std::num::NonZeroU64;

const WINDOW: (i32, i32, u32, u32) = (100, 60, 640, 480);

fn install_window(state: &mut CompositorState, root_surface_id: u32, format: DrmFormat) {
    let generation = XwaylandGeneration::new(
        NonZeroU64::new(u64::from(root_surface_id)).expect("nonzero test surface id"),
    );
    let (x, y, width, height) = WINDOW;
    let surface = x11_scanout_surface(
        root_surface_id,
        width,
        height,
        SurfacePlacement::absolute_root_at(x, y),
        format,
    );
    install_x11_scanout_surface(
        state,
        surface,
        x11_output_snapshot(generation, root_surface_id, root_surface_id),
    );
}

fn square_state() -> CompositorState {
    let mut state = CompositorState::new(None);
    state.window_corner_radius = 0.0;
    state
}

#[test]
fn an_opaque_one_to_one_window_inside_the_output_is_a_candidate() {
    let mut state = square_state();
    install_window(&mut state, 401, DrmFormat::Xrgb8888);

    let candidate = state
        .overlay_promotion_scene_decision()
        .expect("opaque unscaled window is promotable");

    let (x, y, width, height) = WINDOW;
    assert_eq!(candidate.surface_id, 401);
    assert_eq!(candidate.root_surface_id, 401);
    assert_eq!(
        candidate.target,
        SurfaceTargetRect::new(x, y, width, height)
    );
    assert_eq!(candidate.buffer_size, BufferSize::new(width, height).unwrap());
}

#[test]
fn a_format_with_alpha_is_not_promoted() {
    let mut state = square_state();
    install_window(&mut state, 402, DrmFormat::Argb8888);

    assert_eq!(
        state.overlay_promotion_scene_decision().unwrap_err(),
        Reject::FormatNotProvenOpaque
    );
}

#[test]
fn an_empty_scene_has_no_application_window() {
    let state = square_state();
    assert_eq!(
        state.overlay_promotion_scene_decision().unwrap_err(),
        Reject::NoApplicationWindow
    );
}

#[test]
fn a_rounded_window_is_promoted_inside_its_corner_arcs() {
    let mut state = CompositorState::new(None);
    state.window_corner_radius = 12.0;
    install_window(&mut state, 403, DrmFormat::Xrgb8888);

    let candidate = state
        .overlay_promotion_scene_decision()
        .expect("a rounded window keeps an interior to promote");

    let (x, y, width, height) = WINDOW;
    assert_eq!(candidate.target, SurfaceTargetRect::new(x, y, width, height));
    // 12 px radius + 2 px slack on every side.
    assert_eq!(
        candidate.promoted,
        SurfaceTargetRect::new(x + 14, y + 14, width - 28, height - 28)
    );
}


#[test]
fn independent_windows_are_both_candidates_and_bad_topmost_does_not_block_disjoint_window() {
    let mut state = square_state();
    let install = |state: &mut CompositorState, id: u32, x: i32, format: DrmFormat| {
        let generation = XwaylandGeneration::new(NonZeroU64::new(u64::from(id)).unwrap());
        let surface = x11_scanout_surface(id, 400, 300,
            SurfacePlacement::absolute_root_at(x, 100), format);
        install_x11_scanout_surface(state, surface, x11_output_snapshot(generation, id, id));
    };
    install(&mut state, 410, 30, DrmFormat::Xrgb8888);
    install(&mut state, 411, 600, DrmFormat::Xrgb8888);
    let candidates = state.overlay_promotion_scene_candidates(2).unwrap();
    assert_eq!(candidates.len(), 2);
    assert!(!candidates[0].target.intersects(candidates[1].target));
    assert_eq!(state.overlay_promotion_scene_candidates(1).unwrap().len(), 1);
    install(&mut state, 412, 600, DrmFormat::Argb8888);
    let candidates = state.overlay_promotion_scene_candidates(2).unwrap();
    assert_eq!(candidates.len(), 1);
    assert_eq!(candidates[0].surface_id, 410);
}

#[test]
fn transformed_overlay_candidate_requires_opt_in_and_opaque_full_destination() {
    use wayland_server::protocol::wl_output::Transform;
    let make = |state: &mut CompositorState, id, format| {
        let generation = XwaylandGeneration::new(NonZeroU64::new(u64::from(id)).unwrap());
        let mut surface = x11_scanout_surface(id,640,480,SurfacePlacement::absolute_root_at(100,60),format);
        surface.buffer_transform = Transform::_90;
        surface.buffer_scale = 2;
        surface.viewport_source = Some(ViewportSourceRect::new(10.0,20.0,200.0,280.0).unwrap());
        surface.viewport_destination = Some(BufferSize::new(320,400).unwrap());
        surface.width=320;
        surface.height=400;
        install_x11_scanout_surface(state,surface,x11_output_snapshot(generation,id,id));
    };
    let mut state = square_state();
    make(&mut state,420,DrmFormat::Xrgb8888);
    if crate::compositor::direct_geometry_enabled() {
        let candidate=state.overlay_promotion_scene_decision().unwrap();
        let geometry=candidate.offload_geometry.unwrap();
        assert_eq!((geometry.crtc_x,geometry.crtc_y,geometry.crtc_w,geometry.crtc_h),(100,60,320,400));
        assert_eq!((geometry.src_x,geometry.src_y,geometry.src_w,geometry.src_h),(40<<16,60<<16,560<<16,400<<16));
        assert_eq!(geometry.rotation,8);
    } else {
        assert_eq!(state.overlay_promotion_scene_decision().unwrap_err(),Reject::BufferNotOneToOne);
    }
    let mut rounded = square_state();
    rounded.window_corner_radius=12.0;
    make(&mut rounded,421,DrmFormat::Xrgb8888);
    assert_eq!(rounded.overlay_promotion_scene_decision().unwrap_err(),Reject::BufferNotOneToOne);
}
